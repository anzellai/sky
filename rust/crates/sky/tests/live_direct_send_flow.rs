//! End-to-end leg for the Sky.Live direct-send allowlist (`App.withDirectSend`).
//!
//! A POST to `/_sky/event` with a `Msg` name and no handler id is a
//! direct-send (`window.__sky_send("Name", args)` from the page's own
//! JavaScript). The server builds the `Msg` from the client-supplied name and
//! JSON arguments, so it must accept only the constructors the app declares.
//!
//! The app below declares `AuthChanged` only. Against the real compiled binary:
//!
//!   1. `Saved "forged"` (a real constructor, not declared) is refused with 403,
//!      the body names the fix, and the view does not change.
//!   2. `AuthChanged "tok"` (declared) reaches `update`.
//!   3. The button's handler-id event reaches `update` with no declaration.
//!   4. `__skySessionPing` stays a 204 no-op.
//!   5. An unknown name stays a 400.
//!   6. The server log names `Saved` once and never its argument.
//!
//! The per-commit legs are `runtime-go/rt/live_direct_send_test.go` (the
//! runtime) and the `std_app_direct_send_*` synthesis test in
//! `rust/crates/sky/src/main.rs`. Needs a `go` toolchain + `curl`.

#![cfg(unix)]

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

#[path = "support/child_group.rs"]
mod child_group;
use child_group::ChildGroup;

const SKY: &str = env!("CARGO_BIN_EXE_sky");
const SKY_LIMIT: Duration = Duration::from_secs(420);

const APP_SRC: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.String as String
import Sky.Core.Error exposing (Error)
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)


type alias Model =
    { auth : String, saved : String, count : Int }


type Msg
    = AuthChanged String
    | Saved String
    | Increment


init : a -> ( Model, Cmd Msg )
init _ =
    ( { auth = "none", saved = "none", count = 0 }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        AuthChanged token ->
            ( { model | auth = token }, Cmd.none )

        Saved value ->
            ( { model | saved = value }, Cmd.none )

        Increment ->
            ( { model | count = model.count + 1 }, Cmd.none )


view : Model -> Element Msg
view model =
    Ui.column
        []
        [ Ui.text ("AUTH=" ++ model.auth ++ ";SAVED=" ++ model.saved ++ ";COUNT=" ++ String.fromInt model.count ++ ";")
        , Ui.button [] { onPress = Just Increment, label = Ui.text "inc" }
        ]


main : Task Error ()
main =
    App.run
        (App.app { init = init, update = update, view = view, subscriptions = \_ -> Sub.none }
            |> App.withNotFound ()
            |> App.withDirectSend [ "AuthChanged" ]
        )
"#;

fn have(tool: &str, arg: &str) -> bool {
    Command::new(tool)
        .arg(arg)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn unique(tag: &str) -> String {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!(
        "sky-{tag}-{}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

fn run_bounded(cmd: &mut Command, what: &str) -> Output {
    let out_path = std::env::temp_dir().join(unique("ds-cmd-out"));
    let err_path = std::env::temp_dir().join(unique("ds-cmd-err"));
    let mut child = ChildGroup::spawn(
        cmd.stdin(Stdio::null())
            .stdout(Stdio::from(std::fs::File::create(&out_path).unwrap()))
            .stderr(Stdio::from(std::fs::File::create(&err_path).unwrap())),
    )
    .unwrap_or_else(|e| panic!("failed to run `{what}`: {e}"));
    let deadline = Instant::now() + SKY_LIMIT;
    let status = loop {
        match child.child().try_wait().unwrap() {
            Some(s) => break s,
            None if Instant::now() >= deadline => {
                child.kill();
                panic!("`{what}` did not finish within {}s", SKY_LIMIT.as_secs());
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    let out = Output {
        status,
        stdout: std::fs::read(&out_path).unwrap_or_default(),
        stderr: std::fs::read(&err_path).unwrap_or_default(),
    };
    let _ = std::fs::remove_file(&out_path);
    let _ = std::fs::remove_file(&err_path);
    out
}

struct Server {
    child: ChildGroup,
    port: u16,
    log_path: PathBuf,
}

impl Server {
    fn launch(project: &Path, app_bin: &Path, port: u16) -> Server {
        let log_path = std::env::temp_dir().join(unique("ds-log"));
        let log = std::fs::File::create(&log_path).unwrap();
        let child = ChildGroup::spawn(
            Command::new(app_bin)
                .current_dir(project)
                .env("SKY_LIVE_PORT", port.to_string())
                .env_remove("SKY_LIVE_STORE")
                .stdin(Stdio::null())
                .stdout(log.try_clone().unwrap())
                .stderr(log),
        )
        .unwrap_or_else(|e| panic!("failed to spawn server on :{port}: {e}"));
        let mut s = Server {
            child,
            port,
            log_path,
        };
        let needle = format!("Sky.Live listening on :{port}");
        for _ in 0..240 {
            if let Ok(Some(status)) = s.child.child().try_wait() {
                panic!("server exited early ({status})\nlog:\n{}", s.read_log());
            }
            if s.read_log().contains(&needle) {
                return s;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        panic!(
            "server never reported listening on :{port}\nlog:\n{}",
            s.read_log()
        );
    }

    fn read_log(&self) -> String {
        let mut buf = String::new();
        let _ = std::fs::File::open(&self.log_path).and_then(|mut f| f.read_to_string(&mut buf));
        buf
    }

    fn stop(mut self) {
        self.child.kill();
        let _ = std::fs::remove_file(&self.log_path);
    }
}

fn cookie_from_jar(jar: &Path, name: &str) -> Option<String> {
    let text = std::fs::read_to_string(jar).ok()?;
    text.lines()
        .filter_map(|line| {
            let cols: Vec<&str> = line.split('\t').collect();
            (cols.len() >= 7 && cols[5] == name).then(|| cols[6].to_string())
        })
        .last()
}

fn button_handler_id(body: &str) -> Option<String> {
    let key = "data-sky-hid=\"";
    let rest = &body[body.find(key)? + key.len()..];
    Some(rest[..rest.find('"')?].to_string())
}

/// GET a page with the cookie jar; returns the body.
fn get(port: u16, jar: &Path) -> String {
    let out = Command::new("curl")
        .args(["-s", "--max-time", "30", "-b"])
        .arg(jar)
        .arg("-c")
        .arg(jar)
        .arg(format!("http://127.0.0.1:{port}/"))
        .output()
        .expect("run curl GET");
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// POST one event; returns (status, body).
fn post(port: u16, jar: &Path, csrf: &str, body: &str) -> (String, String) {
    let out = Command::new("curl")
        .args(["-s", "--max-time", "30", "-w", "\n%{http_code}", "-b"])
        .arg(jar)
        .args([
            "-H",
            "Content-Type: application/json",
            "-H",
            &format!("X-Sky-Csrf: {csrf}"),
            "-X",
            "POST",
            &format!("http://127.0.0.1:{port}/_sky/event"),
            "-d",
            body,
        ])
        .output()
        .expect("run curl POST");
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let (body, status) = text.rsplit_once('\n').unwrap_or(("", text.as_str()));
    (status.trim().to_string(), body.to_string())
}

/// Write `src` as `src/Main.sky` of a fresh project, `sky build` it, and return
/// the project directory and the binary.
fn build_app(tag: &str, src: &str) -> (PathBuf, PathBuf) {
    let project = std::env::temp_dir().join(unique(tag));
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(
        project.join("sky.toml"),
        format!("name = \"{tag}\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n"),
    )
    .unwrap();
    std::fs::write(project.join("src").join("Main.sky"), src).unwrap();
    let build = run_bounded(
        Command::new(SKY)
            .args(["build", "src/Main.sky"])
            .current_dir(&project),
        "sky build src/Main.sky",
    );
    assert!(
        build.status.success(),
        "build of {tag} failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let app_bin = project.join("sky-out").join("app");
    (project, app_bin)
}

#[test]
// A real `go build` plus one server process. Heavy for the per-commit tier,
// like the other compiled Sky.Live HTTP legs.
#[ignore = "heavy go-build+run e2e leg; runs nightly and in the release suite (--ignored). Per-commit leg: runtime-go/rt/live_direct_send_test.go"]
fn direct_send_accepts_only_the_constructors_the_app_declares() {
    if !have("go", "version") {
        required(Need::Go, false);
        return;
    }
    assert!(
        have("curl", "--version"),
        "curl is required to drive the Sky.Live HTTP flow"
    );

    let project = std::env::temp_dir().join(unique("dsend"));
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(
        project.join("sky.toml"),
        "name = \"dsend\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    std::fs::write(project.join("src").join("Main.sky"), APP_SRC).unwrap();
    let build = run_bounded(
        Command::new(SKY)
            .args(["build", "src/Main.sky"])
            .current_dir(&project),
        "sky build src/Main.sky",
    );
    assert!(
        build.status.success(),
        "build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let app_bin = project.join("sky-out").join("app");

    let server = Server::launch(&project, &app_bin, 8851);
    let jar = std::env::temp_dir().join(unique("ds-jar"));
    let page = get(server.port, &jar);
    assert!(page.contains("AUTH=none;SAVED=none;COUNT=0;"), "{page}");
    let csrf = cookie_from_jar(&jar, "__sky_csrf").expect("no __sky_csrf cookie");
    let hid = button_handler_id(&page).expect("no data-sky-hid on the button");

    // 1. A real constructor the app does not declare.
    let (status, body) = post(
        server.port,
        &jar,
        &csrf,
        r#"{"sessionId":"","msg":"Saved","args":["forged-value"]}"#,
    );
    assert_eq!(
        status,
        "403",
        "undeclared Saved: {body}\nlog:\n{}",
        server.read_log()
    );
    assert!(
        body.contains(r#"App.withDirectSend [ "Saved" ]"#),
        "the refusal names the fix: {body}"
    );
    let (status, _) = post(
        server.port,
        &jar,
        &csrf,
        r#"{"sessionId":"","msg":"Saved","args":["forged-value"]}"#,
    );
    assert_eq!(status, "403");
    assert!(
        get(server.port, &jar).contains("SAVED=none;"),
        "a refused direct-send changed the model"
    );

    // 2. The declared constructor.
    let (status, body) = post(
        server.port,
        &jar,
        &csrf,
        r#"{"sessionId":"","msg":"AuthChanged","args":["tok"]}"#,
    );
    assert_eq!(
        status,
        "200",
        "declared AuthChanged: {body}\nlog:\n{}",
        server.read_log()
    );
    assert!(get(server.port, &jar).contains("AUTH=tok;"));

    // 3. A handler-id event needs no declaration.
    let (status, body) = post(
        server.port,
        &jar,
        &csrf,
        &format!(r#"{{"sessionId":"","msg":"","args":[],"handlerId":"{hid}"}}"#),
    );
    assert_eq!(status, "200", "handler-id event: {body}");
    assert!(get(server.port, &jar).contains("COUNT=1;"));

    // 4. The runtime's own sentinel.
    let (status, _) = post(
        server.port,
        &jar,
        &csrf,
        r#"{"sessionId":"","msg":"__skySessionPing","args":[]}"#,
    );
    assert_eq!(status, "204");

    // 5. An unknown name keeps its 400.
    let (status, body) = post(
        server.port,
        &jar,
        &csrf,
        r#"{"sessionId":"","msg":"NoSuchMsg","args":[]}"#,
    );
    assert_eq!(status, "400", "{body}");

    // 6. The log names the refused constructor once, without its argument.
    let log = server.read_log();
    assert_eq!(
        log.matches(r#"Msg constructor "Saved" refused"#).count(),
        1,
        "the refusal is logged once:\n{log}"
    );
    assert!(
        !log.contains("forged-value"),
        "the log holds an argument:\n{log}"
    );

    server.stop();
    let _ = std::fs::remove_dir_all(&project);
    let _ = std::fs::remove_file(&jar);
}

/// A page whose only control is a script: the view binds no Sky event, and
/// `init` returns `Cmd.none`. So nothing the server makes names the `Msg` type
/// before the first direct-send, and the runtime must know it from the
/// compiler. `Saved` is a real constructor the app does not declare.
/// `AuthChangd` is a declared name that is not a constructor (a typo).
const NO_HANDLER_APP_SRC: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error exposing (Error)
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)


type alias Model =
    { auth : String, saved : String }


type Msg
    = AuthChanged String
    | Saved String


init : a -> ( Model, Cmd Msg )
init _ =
    ( { auth = "none", saved = "none" }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        AuthChanged token ->
            ( { model | auth = token }, Cmd.none )

        Saved value ->
            ( { model | saved = value }, Cmd.none )


view : Model -> Element Msg
view model =
    Ui.text ("AUTH=" ++ model.auth ++ ";SAVED=" ++ model.saved ++ ";")


main : Task Error ()
main =
    App.run
        (App.app { init = init, update = update, view = view, subscriptions = \_ -> Sub.none }
            |> App.withNotFound ()
            |> App.withDirectSend [ "AuthChanged", "AuthChangd" ]
        )
"#;

/// The same page as a raw `Live.config` app.
const NO_HANDLER_LIVE_SRC: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error exposing (Error)
import Std.Cmd as Cmd
import Std.Html as Html exposing (Html)
import Std.Live as Live
import Std.Sub as Sub


type alias Model =
    { auth : String, saved : String }


type Msg
    = AuthChanged String
    | Saved String


type Page
    = Home


init : a -> ( Model, Cmd Msg )
init _ =
    ( { auth = "none", saved = "none" }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        AuthChanged token ->
            ( { model | auth = token }, Cmd.none )

        Saved value ->
            ( { model | saved = value }, Cmd.none )


view : Model -> Html Msg
view model =
    Html.text ("AUTH=" ++ model.auth ++ ";SAVED=" ++ model.saved ++ ";")


main : Task Error ()
main =
    Live.app
        (Live.config
            { init = init
            , update = update
            , view = view
            , subscriptions = \_ -> Sub.none
            , routes = []
            , notFound = Home
            }
            |> Live.withDirectSendAllowed [ "AuthChanged", "AuthChangd" ]
        )
"#;

/// Drive one no-handler app: the first event after start is a direct-send.
fn check_known_at_boot(tag: &str, src: &str, port: u16) {
    let (project, app_bin) = build_app(tag, src);
    let server = Server::launch(&project, &app_bin, port);
    // Fix 2: the boot check names the declared name that is not a
    // constructor, at start, before any request.
    let boot = server.read_log();
    assert!(
        boot.contains(r#"App.withDirectSend names "AuthChangd""#),
        "{tag}: no boot warning for the declared non-constructor:\n{boot}"
    );
    assert!(
        !boot.contains(r#"names "AuthChanged""#),
        "{tag}: a real constructor was warned about:\n{boot}"
    );
    let jar = std::env::temp_dir().join(unique("ds-jar"));
    let page = get(server.port, &jar);
    assert!(page.contains("AUTH=none;SAVED=none;"), "{tag}: {page}");
    assert!(
        !page.contains("data-sky-hid"),
        "{tag}: the view must bind no Sky event: {page}"
    );
    let csrf = cookie_from_jar(&jar, "__sky_csrf").expect("no __sky_csrf cookie");

    // The first event after start: a declared direct-send.
    let (status, body) = post(
        server.port,
        &jar,
        &csrf,
        r#"{"sessionId":"","msg":"AuthChanged","args":["tok"]}"#,
    );
    assert_eq!(
        status,
        "200",
        "{tag}: declared AuthChanged as the first event: {body}\nlog:\n{}",
        server.read_log()
    );
    assert!(
        get(server.port, &jar).contains("AUTH=tok;"),
        "{tag}: update did not run"
    );

    // An undeclared real constructor.
    let (status, body) = post(
        server.port,
        &jar,
        &csrf,
        r#"{"sessionId":"","msg":"Saved","args":["forged"]}"#,
    );
    assert_eq!(status, "403", "{tag}: undeclared Saved: {body}");
    assert!(get(server.port, &jar).contains("SAVED=none;"));

    server.stop();
    let _ = std::fs::remove_dir_all(&project);
    let _ = std::fs::remove_file(&jar);
}

#[test]
#[ignore = "heavy go-build+run e2e leg; runs nightly and in the release suite (--ignored). Per-commit leg: runtime-go/rt/live_direct_send_test.go"]
fn direct_send_msg_type_is_known_at_boot_in_every_app_shape() {
    if !have("go", "version") {
        required(Need::Go, false);
        return;
    }
    assert!(
        have("curl", "--version"),
        "curl is required to drive the Sky.Live HTTP flow"
    );
    check_known_at_boot("dsboot-app", NO_HANDLER_APP_SRC, 8852);
    check_known_at_boot("dsboot-live", NO_HANDLER_LIVE_SRC, 8853);
}
