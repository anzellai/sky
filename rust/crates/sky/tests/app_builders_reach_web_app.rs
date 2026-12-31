//! v0.33.0: every `Std.App` security builder reaches the server it configures.
//!
//! A `Std.App` fixture sets all seventeen builders (`withMaxBody`,
//! `withMaxUpload`, `withTrustedProxies`, `withTrustedProxyHops`, `withHsts`,
//! `withCsp`, `withFrameAncestors`, `withConsoleEmbedOrigin`, `withSession`,
//! `withPublicRpc`, `withClientInput`, `withRpcErrorDetail`, `withEventRate`,
//! `withMaxSessions`, `withRecursionLimit`, `withPublicEgress`,
//! `withServerTimeouts`), each with a value no default has. `withPublicEgress` is the process-wide public-only
//! outbound HTTP check: the runtime test `runtime-go/rt/http_egress_test.go`
//! proves the installed setting refuses a private address. `withPublicRpc` and `withClientInput` are deprecated no-ops since
//! v0.33.0 (`[W1105]`): the test checks that they install nothing. It is built twice with the test-only runtime file
//! `runtime-go/rt/app_security_config_dump.go` (build tag `sky_security_dump`,
//! passed through `GOFLAGS`, which `sky build` keeps): once for `--target
//! web` (Sky.Live) and once for `--target web:app` (the Sky.Spa split, whose
//! backend is generated). Each server writes the settings it installed at
//! boot to `SKYTEST_SECURITY_DUMP` and exits before it listens; the test reads
//! that JSON and checks every value.
//!
//! The `web:app` leg also checks the per-Msg request limits the split writes
//! on each `/_rpc/<Msg>` route: the Msg a `Ui.onFile` fills takes the
//! app's upload limit, the other one the 3,000,000-byte body limit.
//!
//! Needs a `go` toolchain.

#![cfg(unix)]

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
const LIMIT: Duration = Duration::from_secs(900);

// The two legs each run a full `go build` (the web:app one two of them):
// one at a time.
static BUILD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

const MAIN_SKY: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.File as File
import Sky.Core.Task as Task
import Std.App as App
import Std.Cmd as Cmd
import Std.Csp as Csp
import Std.Hsts as Hsts
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)


type alias Model =
    { user : Maybe String
    , note : String
    , photo : String
    }


type Msg
    = Save String
    | Picked String


init : () -> ( Model, Cmd Msg )
init _ =
    ( { user = Nothing, note = "", photo = "" }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Save s ->
            let
                _ =
                    Task.run (File.writeFile "note.txt" s)
            in
            ( { model | note = s }, Cmd.none )

        Picked data ->
            let
                _ =
                    Task.run (File.writeFile "photo.txt" data)
            in
            ( { model | photo = data }, Cmd.none )


view : Model -> Element Msg
view model =
    Ui.column []
        [ Ui.text model.note
        , Ui.button [] { onPress = Just (Save "a"), label = Ui.text "save" }
        , Ui.el [ Ui.onFile Picked ] (Ui.text "photo")
        ]


main : Task Error ()
main =
    App.run
        (App.app
            { init = init
            , update = update
            , view = view
            , subscriptions = \_ -> Sub.none
            }
            |> App.withNotFound ()
            |> App.withMaxBody 2000001
            |> App.withMaxUpload 30000001
            |> App.withTrustedProxies [ "10.0.0.0/8", "127.0.0.1" ]
            |> App.withTrustedProxyHops 2
            |> App.withHsts (Hsts.on 600 |> Hsts.subdomains)
            |> App.withCsp (Csp.policy |> Csp.allowImages [ "https://img.example.com" ])
            |> App.withFrameAncestors [ "'self'", "https://portal.example.com" ]
            |> App.withConsoleEmbedOrigin "https://ops.example.com"
            |> App.withSession "user"
            |> App.withPublicRpc [ "Save", "Picked" ]
            |> App.withClientInput [ "Save", "Picked" ]
            |> App.withRpcErrorDetail
            |> App.withEventRate { perSecond = 21, burst = 61 }
            |> App.withMaxSessions 1234
            |> App.withRecursionLimit 65
            |> App.withPublicEgress
            |> App.withOriginsOnly
            |> App.withServerTimeouts { readHeader = 11001, read = 31001, write = 600001, idle = 121001 }
        )
"#;

fn have_go() -> bool {
    Command::new("go")
        .arg("version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn unique(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "sky-{tag}-{}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn project() -> PathBuf {
    let dir = unique("app-sec");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"appsec\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n[source]\nroot = \"src\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src/Main.sky"), MAIN_SKY).unwrap();
    dir
}

/// Run `cmd` to completion under a deadline; output goes to files so a
/// chatty child cannot block on a full pipe.
fn run_bounded(cmd: &mut Command, what: &str) -> Output {
    let out_path = unique("app-sec-out");
    let err_path = unique("app-sec-err");
    let mut child = ChildGroup::spawn(
        cmd.stdin(Stdio::null())
            .stdout(Stdio::from(std::fs::File::create(&out_path).unwrap()))
            .stderr(Stdio::from(std::fs::File::create(&err_path).unwrap())),
    )
    .unwrap_or_else(|e| panic!("failed to run `{what}`: {e}"));
    let deadline = Instant::now() + LIMIT;
    let status = loop {
        match child.child().try_wait().unwrap() {
            Some(s) => break s,
            None if Instant::now() >= deadline => {
                child.kill();
                panic!("`{what}` did not finish within {}s", LIMIT.as_secs());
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

fn both(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// Build `dir` for `target` with the dump tag, run `binary`, and return the
/// settings JSON it wrote.
fn installed_settings(dir: &Path, target: &str, binary: &Path) -> String {
    let build = run_bounded(
        Command::new(SKY)
            .args(["build", "--target", target, "src/Main.sky"])
            .current_dir(dir)
            .env("GOFLAGS", "-tags=sky_security_dump"),
        "sky build",
    );
    assert!(
        build.status.success(),
        "sky build --target {target} failed:\n{}",
        both(&build)
    );
    assert!(binary.is_file(), "no binary at {}", binary.display());
    let dump = unique("app-sec-dump");
    let run = run_bounded(
        Command::new(binary)
            .current_dir(dir)
            .env("SKYTEST_SECURITY_DUMP", &dump)
            .env("SKY_LIVE_PORT", "0")
            .env("PORT", "0")
            .env_remove("ENV")
            .env_remove("SKY_ENV"),
        "the built server",
    );
    let json = std::fs::read_to_string(&dump).unwrap_or_default();
    let _ = std::fs::remove_file(&dump);
    assert!(
        run.status.success() && !json.is_empty(),
        "the --target {target} server installed no settings (exit {:?}):\n{}",
        run.status.code(),
        both(&run)
    );
    json
}

/// Every builder's value, as the runtime's AppSecurity JSON writes it.
fn assert_every_builder(json: &str, target: &str) {
    for want in [
        r#""MaxBody": 2000001"#,
        r#""MaxUpload": 30000001"#,
        r#""TrustedProxies": [
    "10.0.0.0/8",
    "127.0.0.1"
  ]"#,
        r#""TrustedProxyHops": 2"#,
        r#""Hsts": "max-age=600; includeSubDomains""#,
        "img-src 'self' data: blob: https://img.example.com",
        r#""FrameAncestors": [
    "'self'",
    "https://portal.example.com"
  ]"#,
        r#""ConsoleEmbedOrigin": "https://ops.example.com""#,
        r#""Session": "user""#,
        r#""SessionSet": true"#,
        // Deprecated no-ops since v0.33.0 (W1105): the fixture still calls
        // them, and they install nothing.
        r#""PublicRpcSet": false"#,
        r#""ClientInputSet": false"#,
        r#""RpcErrorDetail": true"#,
        r#""EventRatePerSecond": 21"#,
        r#""EventRateBurst": 61"#,
        r#""MaxSessions": 1234"#,
        r#""RecursionLimit": 65"#,
        r#""PublicEgress": true"#,
        r#""OriginsOnly": true"#,
        r#""ServerReadHeaderTimeoutMs": 11001"#,
        r#""ServerReadTimeoutMs": 31001"#,
        r#""ServerWriteTimeoutMs": 600001"#,
        r#""ServerIdleTimeoutMs": 121001"#,
        r#""ServerTimeoutsSet": true"#,
    ] {
        assert!(
            json.contains(want),
            "--target {target}: the installed settings miss {want:?}:\n{json}"
        );
    }
}

#[test]
fn every_app_builder_reaches_the_sky_live_server() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = project();
    let json = installed_settings(&dir, "web", &dir.join(".skyapp/web/sky-out/app"));
    let _ = std::fs::remove_dir_all(&dir);
    assert_every_builder(&json, "web");
}

#[test]
fn every_app_builder_reaches_the_web_app_backend() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = project();
    let split = dir.join(".skyapp/web-app/.split");
    let json = installed_settings(&dir, "web:app", &split.join("backend/sky-out/app"));
    let backend = std::fs::read_to_string(split.join("backend/src/Main.sky")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    assert_every_builder(&json, "web:app");
    // The per-Msg request limits (config only; the request-limit phase
    // enforces them).
    assert!(
        backend.contains(r#"SpaServer_.rpc "POST /_rpc/Picked""#)
            && backend.lines().any(|l| l.contains("/_rpc/Picked")
                && l.contains("SpaServer_.withMaxUpload (spaMaxUpload_)")),
        "the onFile Msg's route must take the app's upload limit:\n{backend}"
    );
    assert!(
        backend
            .lines()
            .any(|l| l.contains("/_rpc/Save") && l.contains("SpaServer_.withMaxBody 3000000")),
        "a plain Msg's route must take the 3,000,000-byte body limit:\n{backend}"
    );
}
