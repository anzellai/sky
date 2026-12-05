//! v0.32.6 P10a: a Sky.Spa backend redacts the text of an internal `Error`
//! before it reaches the client in production.
//!
//! The user decision: in production (`ENV` set, and not a dev spelling) an
//! `Io`, `Network`, `Ffi`, `Decode`, `Timeout`, `Unavailable` or `Unexpected`
//! error reaches the client as `internal error (ref <id>)`, with its kind, its
//! domain failure (domain, code, retryable flag, retry delay) kept, and the
//! server log gets the full text under the same `<id>`. `NotFound`,
//! `PermissionDenied`, `InvalidInput` and `Conflict` keep the message the app
//! wrote. Development keeps the full text, and `App.withRpcErrorDetail` opts a
//! production app in to it. A guard refusal goes through the same function
//! (`Error.redactForClient`, sky-stdlib/Sky/Core/Error.sky).
//!
//! The generated code is checked first (no Go needed); the run-time legs build
//! the app for `web:app`, run its backend with `ENV=production` and with
//! `ENV=dev`, and POST to its `/_rpc/<Msg>` routes with curl. They need Go.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

#[path = "support/child_group.rs"]
mod child_group;
use child_group::ChildGroup;

const SKY: &str = env!("CARGO_BIN_EXE_sky");

/// The two `web:app` builds each run `go build` twice: one at a time.
static BUILD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The secret text an internal error carries. It must never reach a
/// production client.
const SECRET: &str = "db password hunter2 at 10.0.0.5";
const GUARD_SECRET: &str = "guard table spa_admins unreachable";

fn main_sky(detail: bool) -> String {
    let detail_line = if detail {
        "\n            |> App.withRpcErrorDetail"
    } else {
        ""
    };
    format!(
        r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error as Error exposing (Error)
import Sky.Core.File as File
import Sky.Core.Task as Task
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)


type alias Model =
    {{ outcome : String
    }}


type Msg
    = Load
    | Got (Result Error String)
    | Denied
    | Blocked


init : () -> ( Model, Cmd Msg )
init _ =
    ( {{ outcome = "" }}, Cmd.none )


internalFailure : Error
internalFailure =
    Error.failure "myapp.store" "Boom"
        |> Error.withRetryable True
        |> Error.withRetryAfter 1500
        |> Error.fromDomain Error.Io "{SECRET}"


-- A server task (a File effect) that fails with an internal error.
failing : Task Error String
failing =
    File.writeFile "p10a.txt" "x"
        |> Task.andThen (\_ -> Task.fail internalFailure)


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Load ->
            ( model, Cmd.perform failing Got )

        Got r ->
            case r of
                Ok s ->
                    ( {{ model | outcome = s }}, Cmd.none )

                Err e ->
                    ( {{ model | outcome = Error.toString e }}, Cmd.none )

        Denied ->
            let
                _ =
                    Task.run (File.writeFile "denied.txt" "ran")
            in
            ( {{ model | outcome = "denied ran" }}, Cmd.none )

        Blocked ->
            let
                _ =
                    Task.run (File.writeFile "blocked.txt" "ran")
            in
            ( {{ model | outcome = "blocked ran" }}, Cmd.none )


guard : Msg -> Model -> Result Error ()
guard msg _ =
    case msg of
        Denied ->
            Err (Error.Error Error.Io {{ message = "{GUARD_SECRET}", details = Nothing }})

        Blocked ->
            Err (Error.Error Error.PermissionDenied {{ message = "admins only", details = Nothing }})

        _ ->
            Ok ()


view : Model -> Element Msg
view model =
    Ui.column [] [ Ui.text model.outcome ]


main : Task Error ()
main =
    App.run
        (App.app
            {{ init = init
            , update = update
            , view = view
            , subscriptions = \_ -> Sub.none
            }}
            |> App.withNotFound ()
            |> App.withGuard guard{detail_line}
        )
"#
    )
}

fn scratch(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "sky-p10a-redact-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ))
}

fn project(tag: &str, detail: bool) -> PathBuf {
    let dir = scratch(tag);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        format!(
            "name = \"{tag}\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n[source]\nroot = \"src\"\n"
        ),
    )
    .unwrap();
    std::fs::write(dir.join("src/Main.sky"), main_sky(detail)).unwrap();
    dir
}

fn have(tool: &str, arg: &str) -> bool {
    Command::new(tool)
        .arg(arg)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// The generated code passes every encoded `Error` and the guard refusal
/// through `Error.redactForClient`. No Go needed.
#[test]
fn the_split_redacts_every_error_it_sends_to_the_client() {
    let dir = project("gen", false);
    let out = dir.join("split-out");
    let o = Command::new(SKY)
        .current_dir(&dir)
        .args([
            "spa-split",
            dir.join("src/Main.sky").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("run sky spa-split");
    assert!(
        o.status.success(),
        "spa-split failed:\n{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    let shared = std::fs::read_to_string(out.join("shared/Shared.sky")).unwrap();
    let back = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();
    assert!(
        shared.contains(
            "SpaCodec_.map (\\spaErr_ -> spaErr_) SpaError_.redactForClient SpaCodec_.error"
        ),
        "an `Error` on the wire is encoded through Error.redactForClient:\n{shared}"
    );
    assert!(
        !shared.contains("(SpaCodec_.result SpaCodec_.error "),
        "no bare Codec.error is left on the wire:\n{shared}"
    );
    assert!(
        back.contains("forbidden (SpaError_.toString (SpaError_.redactForClient ge))"),
        "a guard refusal goes through Error.redactForClient:\n{back}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

struct Backend {
    _child: ChildGroup,
    port: u16,
    log: PathBuf,
    wire: String,
}

fn build(dir: &Path) -> (PathBuf, String) {
    let o = Command::new(SKY)
        .current_dir(dir)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .output()
        .expect("run sky build --target web:app");
    assert!(
        o.status.success(),
        "web:app build failed:\n{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    let backend_dir = dir.join(".skyapp/web-app/.split/backend");
    let src = std::fs::read_to_string(backend_dir.join("src/Main.sky")).unwrap();
    // The wire hash the client would send (`<meta name="sky-wire" …>`).
    let key = "sky-wire\\\" content=\\\"";
    let at = src.find(key).expect("the backend writes the wire hash") + key.len();
    let wire = src[at..].split('\\').next().unwrap().to_string();
    (backend_dir, wire)
}

fn start(backend_dir: &Path, wire: &str, port: u16, env: &str, tag: &str) -> Backend {
    let log = backend_dir.join(format!("server-{tag}.log"));
    let f = std::fs::File::create(&log).unwrap();
    let child = ChildGroup::spawn(
        Command::new(backend_dir.join("sky-out/app"))
            .current_dir(backend_dir)
            .env("PORT", port.to_string())
            .env("ENV", env)
            .env("SKY_CONSOLE_AUTH", "off")
            .env(
                "SKY_SPA_SESSION_SECRET",
                "0123456789abcdef0123456789abcdef0123456789",
            )
            .stdout(f.try_clone().unwrap())
            .stderr(f),
    )
    .expect("spawn the backend");
    for _ in 0..120 {
        if std::fs::read_to_string(&log)
            .unwrap_or_default()
            .contains("Sky server listening")
        {
            return Backend {
                _child: child,
                port,
                log,
                wire: wire.to_string(),
            };
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    panic!(
        "the backend never listened ({env}):\n{}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
}

/// POST `{}` to `/_rpc/<msg>` as the wasm client does: same-origin JSON with
/// the wire hash. `(status, body)`.
fn rpc(b: &Backend, msg: &str) -> (u32, String) {
    let out = Command::new("curl")
        .args([
            "-s",
            "-o",
            "-",
            "-w",
            "\n%{http_code}",
            "-X",
            "POST",
            "-H",
            "Content-Type: application/json",
            "-H",
            "Sec-Fetch-Site: same-origin",
            "-H",
            &format!("X-Sky-Wire: {}", b.wire),
            "-d",
            "{}",
            &format!("http://127.0.0.1:{}/_rpc/{msg}", b.port),
        ])
        .output()
        .expect("run curl");
    let s = String::from_utf8_lossy(&out.stdout).to_string();
    let (body, code) = s.rsplit_once('\n').unwrap_or((&s, "0"));
    (code.trim().parse().unwrap_or(0), body.to_string())
}

/// The reference id in `internal error (ref <id>)`.
fn reference(body: &str) -> Option<String> {
    let at = body.find("internal error (ref ")? + "internal error (ref ".len();
    Some(body[at..].split(')').next()?.to_string())
}

#[test]
fn production_redacts_internal_errors_and_dev_keeps_the_text() {
    let _lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if !required(Need::Go, have("go", "version")) {
        return;
    }
    let dir = project("prod", false);
    let (backend_dir, wire) = build(&dir);

    // ── production ──
    let b = start(&backend_dir, &wire, 8961, "production", "prod");
    let (code, body) = rpc(&b, "Load");
    assert_eq!(code, 200, "Load answers 200: {body}");
    assert!(
        !body.contains("hunter2"),
        "the internal error's text must not reach a production client: {body}"
    );
    let r = reference(&body).unwrap_or_else(|| panic!("the client gets a reference: {body}"));
    assert!(body.contains("\"Io\""), "the kind is kept: {body}");
    assert!(
        body.contains("myapp.store") && body.contains("Boom"),
        "the domain and code are kept: {body}"
    );
    assert!(
        body.contains("\"retryable\":true") && body.contains("\"retryAfterMs\":1500"),
        "the retryable flag and the retry delay are kept: {body}"
    );
    std::thread::sleep(Duration::from_millis(300));
    let log = std::fs::read_to_string(&b.log).unwrap_or_default();
    assert!(
        log.lines().any(|l| l.contains(&r) && l.contains("hunter2")),
        "the server log has the full text under the same reference `{r}`:\n{log}"
    );

    // The guard refusal goes through the same function.
    let (code, body) = rpc(&b, "Denied");
    assert_eq!(code, 403, "the guard refuses Denied: {body}");
    assert!(
        !body.contains("spa_admins") && body.contains("internal error (ref "),
        "an internal guard error is redacted in production: {body}"
    );
    assert!(
        !backend_dir.join("denied.txt").exists(),
        "a refused Msg never runs its effect"
    );
    // A user-facing kind keeps the message the app wrote.
    let (code, body) = rpc(&b, "Blocked");
    assert_eq!(code, 403, "the guard refuses Blocked: {body}");
    assert!(
        body.contains("admins only"),
        "PermissionDenied keeps its message: {body}"
    );
    drop(b);

    // ── development: the full text ──
    let b = start(&backend_dir, &wire, 8962, "dev", "dev");
    let (code, body) = rpc(&b, "Load");
    assert_eq!(code, 200, "Load answers 200: {body}");
    assert!(
        body.contains("hunter2"),
        "development keeps the full text: {body}"
    );
    let (_, body) = rpc(&b, "Denied");
    assert!(
        body.contains("spa_admins"),
        "development keeps the guard's text: {body}"
    );
    drop(b);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn with_rpc_error_detail_sends_the_full_text_in_production() {
    let _lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if !required(Need::Go, have("go", "version")) {
        return;
    }
    let dir = project("detail", true);
    let (backend_dir, wire) = build(&dir);
    let b = start(&backend_dir, &wire, 8963, "production", "detail");
    let (code, body) = rpc(&b, "Load");
    assert_eq!(code, 200, "Load answers 200: {body}");
    assert!(
        body.contains("hunter2") && !body.contains("internal error (ref "),
        "App.withRpcErrorDetail sends the full text in production: {body}"
    );
    let (_, body) = rpc(&b, "Denied");
    assert!(body.contains("spa_admins"), "and the guard's text: {body}");
    drop(b);
    let _ = std::fs::remove_dir_all(&dir);
}

/// v0.32.6: the first-paint model seed and an auto-derived record codec were
/// `Codec.auto`, whose reflective encoder wrote an `Error`'s text as it was.
/// A model field `lastError : Maybe Error` that `init` set on the server put
/// the internal text into the page HTML in production, and so did an `Error`
/// inside a record an RPC answered with. Both now go through
/// `Error.redactAllForClient`.
fn seed_main_sky() -> String {
    format!(
        r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error as Error exposing (Error)
import Sky.Core.System as System
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)


type alias Report =
    {{ failure : Maybe Error
    , note : String
    }}


type alias Model =
    {{ lastError : Maybe Error
    , report : Report
    }}


type Msg
    = Fetch


internalFailure : String -> Error
internalFailure where_ =
    Error.failure "myapp.store" "Boom"
        |> Error.fromDomain Error.Io ("{SECRET} " ++ where_)


init : () -> ( Model, Cmd Msg )
init _ =
    ( {{ lastError = Just (internalFailure "seed")
      , report = {{ failure = Nothing, note = "" }}
      }}
    , Cmd.none
    )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Fetch ->
            ( {{ model | report = {{ failure = Just (internalFailure "report"), note = System.getenvOr "NOTE" "n" }} }}
            , Cmd.none
            )


view : Model -> Element Msg
view model =
    Ui.column [] [ Ui.text model.report.note ]


main : Task Error ()
main =
    App.run
        (App.app
            {{ init = init
            , update = update
            , view = view
            , subscriptions = \_ -> Sub.none
            }}
            |> App.withNotFound ()
            |> App.withPublicRpc [ "Fetch" ]
        )
"#
    )
}

fn get_page(b: &Backend) -> String {
    let out = Command::new("curl")
        .args(["-s", &format!("http://127.0.0.1:{}/", b.port)])
        .output()
        .expect("run curl");
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
fn the_first_paint_seed_and_a_record_answer_redact_an_error_in_production() {
    let _lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if !required(Need::Go, have("go", "version")) {
        return;
    }
    let dir = project("seed", false);
    std::fs::write(dir.join("src/Main.sky"), seed_main_sky()).unwrap();
    let (backend_dir, wire) = build(&dir);

    // ── production ──
    let b = start(&backend_dir, &wire, 8964, "production", "seed-prod");
    let page = get_page(&b);
    assert!(
        page.contains("myapp.store"),
        "the page carries the seeded model: {page}"
    );
    assert!(
        !page.contains("hunter2"),
        "the first-paint model must not carry an internal error's text: {page}"
    );
    assert!(
        page.contains("internal error (ref "),
        "the seeded error is redacted to a reference: {page}"
    );
    let (code, body) = rpc(&b, "Fetch");
    assert_eq!(code, 200, "Fetch answers 200: {body}");
    assert!(
        body.contains("myapp.store") && !body.contains("hunter2"),
        "an Error inside an answered record is redacted: {body}"
    );
    drop(b);

    // ── development: the full text ──
    let b = start(&backend_dir, &wire, 8965, "dev", "seed-dev");
    let page = get_page(&b);
    assert!(
        page.contains("hunter2 at 10.0.0.5 seed"),
        "development keeps the full text in the page: {page}"
    );
    let (_, body) = rpc(&b, "Fetch");
    assert!(
        body.contains("hunter2 at 10.0.0.5 report"),
        "development keeps the full text in the answer: {body}"
    );
    drop(b);
    let _ = std::fs::remove_dir_all(&dir);
}
