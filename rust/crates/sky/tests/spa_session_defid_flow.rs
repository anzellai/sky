//! v0.33.0 P10a: the Sky.Spa split finds the signed-in session by declaration
//! identity, never by a record's field set.
//!
//! * `App.withSession "<field>"` names the model field that holds the session.
//!   Its type may be any type (`user : Maybe User`): the backend signs it into
//!   the session cookie and every RPC reads it from the verified cookie
//!   (`verifiedUser_`).
//! * Without the builder, a model field whose DECLARED type is `Session` /
//!   `Maybe Session` (the declaration the resolver binds) is the session, and
//!   the build prints a note naming it.
//! * Before v0.33.0 the split matched a solved record row back to an alias by
//!   its field names. Two aliases with the same fields (`Session` and
//!   `Zprofile = { name : String }`) were one shape to it, so the
//!   `profile : Maybe Zprofile` field was signed as a second session.
//!
//! The tests run `sky spa-split` only (no `go build`), so they need no Go
//! toolchain.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const SKY: &str = env!("CARGO_BIN_EXE_sky");

fn scratch(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "sky-p10a-session-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ))
}

fn project(tag: &str, main_sky: &str) -> PathBuf {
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
    std::fs::write(dir.join("src/Main.sky"), main_sky).unwrap();
    dir
}

fn split(dir: &Path) -> (Output, PathBuf) {
    let out = dir.join("split-out");
    let o = Command::new(SKY)
        .current_dir(dir)
        .args([
            "spa-split",
            dir.join("src/Main.sky").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("run sky spa-split");
    (o, out)
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

const HEAD: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Task as Task
import Sky.Core.File as File
import Std.Cmd as Cmd
import Std.Sub as Sub
"#;

fn persist() -> &'static str {
    r#"
persist : String -> Task Error String
persist s =
    File.writeFile "p.txt" s |> Task.map (\_ -> "ok")
"#
}

/// An `App.app` whose session is `user : Maybe User`, named with
/// `App.withSession "user"`. `builders` are the app's builder lines after
/// `withNotFound`. Both arms write a server file, so since v0.33.0 each test
/// names who may call them (`App.withGuard` or `App.withPublicRpc`,
/// docs/migration/v0.33.md#spa-trust-gate).
fn user_app(builders: &str) -> String {
    format!(
        r#"{HEAD}import Sky.Core.Error as Error exposing (Error)
import Std.App as App
import Std.Ui as Ui exposing (Element)


type alias User =
    {{ id : String
    , role : String
    }}


type alias Model =
    {{ user : Maybe User
    , note : String
    }}


type Msg
    = LogIn
    | Save String
{persist}

init : () -> ( Model, Cmd Msg )
init _ =
    ( {{ user = Nothing, note = "" }}, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        LogIn ->
            let
                _ =
                    Task.run (persist "in")
            in
            ( {{ model | user = Just {{ id = "u1", role = "admin" }} }}, Cmd.none )

        Save s ->
            let
                _ =
                    Task.run (persist s)
            in
            ( {{ model | note = s }}, Cmd.none )


-- The guard runs before every server arm: `LogIn` is open to anyone, every
-- other Msg needs a signed-in session.
guard : Msg -> Model -> Result Error ()
guard msg model =
    case ( msg, model.user ) of
        ( LogIn, _ ) ->
            Ok ()

        ( _, Just _ ) ->
            Ok ()

        ( _, Nothing ) ->
            Err Error.permissionDenied


view : Model -> Element Msg
view model =
    Ui.column [] [ Ui.text model.note ]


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
            {builders}
        )
"#,
        persist = persist()
    )
}

#[test]
fn with_session_names_a_user_typed_identity() {
    let dir = project(
        "user",
        &user_app("|> App.withSession \"user\"\n            |> App.withGuard guard"),
    );
    let (o, out) = split(&dir);
    assert!(o.status.success(), "spa-split failed:\n{}", text(&o));
    let back = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();
    assert!(
        back.contains("verifiedUser_"),
        "`App.withSession \"user\"` must make `user` the signed session field \
         (the backend reads it from the verified cookie):\n{back}"
    );
    assert!(
        !back.contains("verifiedNote_"),
        "only the named field is the session:\n{back}"
    );
}

#[test]
fn without_with_session_a_user_typed_field_is_not_a_session() {
    // No session here, so no guard can check one: both Msgs are public.
    let dir = project(
        "nouser",
        &user_app("|> App.withPublicRpc [ \"LogIn\", \"Save\" ]"),
    );
    let (o, out) = split(&dir);
    assert!(o.status.success(), "spa-split failed:\n{}", text(&o));
    let back = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();
    assert!(
        !back.contains("verifiedUser_"),
        "a field of type `Maybe User` is not a session unless `App.withSession` names it:\n{back}"
    );
}

#[test]
fn with_session_naming_a_missing_field_fails_the_build() {
    let dir = project("missing", &user_app("|> App.withSession \"account\""));
    let (o, _) = split(&dir);
    let t = text(&o);
    assert!(
        !o.status.success(),
        "a withSession field the model lacks must fail:\n{t}"
    );
    assert!(
        t.contains("App.withSession \\\"account\\\"") || t.contains("App.withSession \"account\""),
        "the error names the builder and the field:\n{t}"
    );
    assert!(
        t.contains("user, note") || t.contains("note"),
        "the error lists the model's fields:\n{t}"
    );
}

/// Two aliases with the same field names: only the field DECLARED `Session` is
/// the session. Before v0.33.0 `profile : Maybe Zprofile` was signed too.
const SAME_FIELDS: &str = r#"
import Std.Spa as Spa
import Std.Ui as Ui
import Std.Html exposing (Html)


type alias Session =
    { name : String
    }


type alias Zprofile =
    { name : String
    }


type alias Model =
    { session : Maybe Session
    , profile : Maybe Zprofile
    , note : String
    }


type Msg
    = LogIn
    | Save String
PERSIST

init : () -> ( Model, Cmd Msg )
init _ =
    ( { session = Nothing, profile = Nothing, note = "" }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        LogIn ->
            let
                _ =
                    Task.run (persist "in")
            in
            ( { model | session = Just { name = "u1" }, profile = Just { name = "shown" } }, Cmd.none )

        Save s ->
            let
                _ =
                    Task.run (persist s)
            in
            ( { model | note = s }, Cmd.none )


view : Model -> Html Msg
view model =
    Ui.layout [] (Ui.column [] [ Ui.text model.note ])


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
            }
        )
"#;

#[test]
fn same_field_aliases_are_not_confused() {
    let src = format!("{HEAD}{}", SAME_FIELDS.replace("PERSIST", persist()));
    let dir = project("samefields", &src);
    let (o, out) = split(&dir);
    let t = text(&o);
    assert!(o.status.success(), "spa-split failed:\n{t}");
    let back = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();
    assert!(
        back.contains("verifiedSession_"),
        "the field declared `Maybe Session` is the session:\n{back}"
    );
    assert!(
        !back.contains("verifiedProfile_"),
        "`profile : Maybe Zprofile` has the same fields as `Session` but is not the session:\n{back}"
    );
    assert!(
        t.contains("session: the model field(s) `session` hold the signed-in session"),
        "the build notes the field it found by its declared type:\n{t}"
    );
}

/// The same app with the aliases' names swapped in sort order: the field set
/// used to pick the first alias by name, so the session was MISSED here.
#[test]
fn the_session_is_found_whatever_the_other_alias_is_called() {
    let src = format!(
        "{HEAD}{}",
        SAME_FIELDS
            .replace("PERSIST", persist())
            .replace("Zprofile", "Aprofile")
    );
    let dir = project("samefields2", &src);
    let (o, out) = split(&dir);
    assert!(o.status.success(), "spa-split failed:\n{}", text(&o));
    let back = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();
    assert!(
        back.contains("verifiedSession_") && !back.contains("verifiedProfile_"),
        "only the field declared `Maybe Session` is the session:\n{back}"
    );
}
