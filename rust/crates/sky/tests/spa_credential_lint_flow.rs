//! `[E2021]` (a credential held as a `String`) on a Sky.Spa entry.
//!
//! A `web:app` build checks the app's own source, then builds only the two
//! legs the split generates, and the lint skips a generated leg. Before
//! v0.33.0 the warning was therefore never printed for a Sky.Spa app. Now
//! `sky check` and `sky build` print it once per finding, at the user's own
//! line (`src/…`), for a direct `Spa.app` entry and for a `Std.App` entry
//! built with `--target web:app`, as they do for a Sky.Live build.
//!
//! Needs a `go` toolchain (both verbs build the legs).

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

const SKY: &str = env!("CARGO_BIN_EXE_sky");

// Each run builds two legs with `go build`: one at a time.
static BUILD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn have_go() -> bool {
    Command::new("go")
        .arg("version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// A module of the app with one credential field and one credential
/// parameter, neither of which reaches the client.
const MAIL_SKY: &str = r#"module Mail exposing (Outbound, describe)

import Sky.Core.Prelude exposing (..)


type alias Outbound =
    { host : String
    , apiKey : String
    }


describe : String -> String -> String
describe host token =
    host ++ ":" ++ String.fromInt (String.length token)
"#;

const STD_APP_MAIN: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.String as String
import Std.App as App
import Std.Sub as Sub
import Std.Cmd as Cmd
import Std.Ui as Ui exposing (Element)
import Mail


type alias Model =
    { count : Int }


type Msg
    = Increment


init : () -> ( Model, Cmd Msg )
init _ =
    ( { count = 0 }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Increment ->
            ( { model | count = model.count + 1 }, Cmd.none )


view : Model -> Element Msg
view model =
    Ui.column []
        [ Ui.text (Mail.describe "smtp" (String.fromInt model.count))
        , Ui.button [] { onPress = Just Increment, label = Ui.text "+" }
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
        )
"#;

const DIRECT_MAIN: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.String as String
import Std.Spa as Spa
import Std.Html as Html
import Std.Html.Events as Events
import Mail


type alias Model =
    { count : Int }


type Msg
    = Increment


init : () -> ( Model, Cmd Msg )
init _ =
    ( { count = 0 }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Increment ->
            ( { model | count = model.count + 1 }, Cmd.none )


view : Model -> Html.Html Msg
view model =
    Html.div
        []
        [ Html.text (Mail.describe "smtp" (String.fromInt model.count))
        , Html.button [ Events.onClick Increment ] [ Html.text "+" ]
        ]


subscriptions : Model -> Sub Msg
subscriptions _ =
    Sub.none


main : Task Error ()
main =
    Spa.app
        (Spa.config
            { init = init
            , update = update
            , view = view
            , subscriptions = subscriptions
            })
"#;

fn project(tag: &str, main: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "sky-spa-credlint-{tag}-{}-{}",
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        format!("name = \"credlint-{tag}\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n"),
    )
    .unwrap();
    std::fs::write(dir.join("src/Main.sky"), main).unwrap();
    std::fs::write(dir.join("src/Mail.sky"), MAIL_SKY).unwrap();
    dir
}

fn sky(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(SKY)
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run sky");
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

/// The `[E2021]` warning lines of a run.
fn credential_lines(log: &str) -> Vec<String> {
    log.lines()
        .filter(|l| l.starts_with("warning: ") && l.contains("[E2021]"))
        .map(str::to_string)
        .collect()
}

fn assert_two_at_the_users_source(what: &str, ok: bool, log: &str) {
    assert!(ok, "{what} failed:\n{log}");
    let lines = credential_lines(log);
    assert_eq!(
        lines.len(),
        2,
        "{what}: expected the two [E2021] warnings once each:\n{log}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("src/Mail.sky") && l.contains("`apiKey : String`")),
        "{what}: no warning for the field at src/Mail.sky:\n{log}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("src/Mail.sky") && l.contains("`token : String`")),
        "{what}: no warning for the parameter at src/Mail.sky:\n{log}"
    );
    assert!(
        !lines
            .iter()
            .any(|l| l.contains(".split") || l.contains(".skyapp")),
        "{what}: a warning names a generated project:\n{log}"
    );
}

#[test]
fn a_std_app_web_app_entry_prints_its_credential_warnings_once() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _g = BUILD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for verb in ["check", "build"] {
        let dir = project(&format!("stdapp-{verb}"), STD_APP_MAIN);
        let (ok, log) = sky(&dir, &[verb, "--target", "web:app", "src/Main.sky"]);
        assert_two_at_the_users_source(&format!("sky {verb} --target web:app"), ok, &log);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn a_direct_spa_entry_prints_its_credential_warnings_once() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _g = BUILD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for verb in ["check", "build"] {
        let dir = project(&format!("direct-{verb}"), DIRECT_MAIN);
        let (ok, log) = sky(&dir, &[verb, "src/Main.sky"]);
        assert_two_at_the_users_source(&format!("sky {verb} (Spa.app)"), ok, &log);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
