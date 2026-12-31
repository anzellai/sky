//! v0.35.8 (#552): `App.withOriginsOnly` applies on a `terminal:cli` app.
//!
//! The terminal and desktop backends (`runCli`, `runTui`, `runWebview` in
//! `sky-stdlib/Std/App.sky`) installed none of the security builders, so an
//! outbound builder (`withOriginsOnly`, `withPublicEgress`) did nothing there
//! while `sky check --security` treated it as on. This builds a `terminal:cli`
//! app whose `init` makes a plain `Http.get` and runs it: the request must be
//! refused by strict mode.

use std::process::Command;
use std::time::Duration;

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

const SKY: &str = env!("CARGO_BIN_EXE_sky");

fn have_go() -> bool {
    Command::new("go")
        .arg("version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

const MAIN: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error as Error
import Sky.Core.Http as Http
import Sky.Core.System as System
import Sky.Core.Task as Task
import Std.App as App
import Std.Cmd as Cmd
import Std.Log exposing (println)
import Std.Sub as Sub
import Std.Ui as Ui


type Msg
    = Done ()


probe : Task Error ()
probe =
    Http.get "http://127.0.0.1:9/"
        |> Task.toResult
        |> Task.andThen
               (\r ->
                   case r of
                       Ok _ ->
                           println "PROBE: sent"

                       Err e ->
                           println ("PROBE: " ++ Error.toString e))
        |> Task.andThen (\_ -> Task.lazy (\_ -> System.exit 0))


init : () -> ( (), Cmd Msg )
init _ =
    ( (), Cmd.perform probe (\_ -> Done ()) )


main =
    App.app
        { init = init
        , update = \_ m -> ( m, Cmd.none )
        , view = \_ -> Ui.text ""
        , subscriptions = \_ -> Sub.none
        }
        |> App.withOriginsOnly
        |> App.run
"#;

#[test]
fn origins_only_refuses_a_plain_request_on_terminal_cli() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = std::env::temp_dir().join(format!("sky-origins-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"origins-cli\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n[source]\nroot = \"src\"\n\n[app]\ntarget = \"terminal:cli\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src/Main.sky"), MAIN).unwrap();
    let built = Command::new(SKY)
        .current_dir(&dir)
        .arg("build")
        .arg("src/Main.sky")
        .output()
        .expect("sky build");
    assert!(
        built.status.success(),
        "build:\n{}\n{}",
        String::from_utf8_lossy(&built.stdout),
        String::from_utf8_lossy(&built.stderr)
    );
    let mut child = Command::new(dir.join("sky-out/app"))
        .current_dir(&dir)
        .env("SKY_HTTP_EGRESS", "")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("run app");
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            panic!("the cli app did not finish in 60 s");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let out = child.wait_with_output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        text.contains("PROBE:") && text.contains("App.withOriginsOnly"),
        "a plain request on terminal:cli must be refused by strict mode:\n{text}"
    );
}
