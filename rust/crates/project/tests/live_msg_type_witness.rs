//! v0.32.3: the compiler hands a Sky.Live app's `Msg` type to the runtime at
//! config time, so a direct-send resolves on the first event after start.
//!
//! A direct-send names a `Msg` constructor with a client string, and the
//! runtime resolves it only within the app's own `Msg` ADT
//! (`runtime-go/rt/live_direct_send.go`). It read that ADT from `update`'s Go
//! signature, but `App.app` / `Live.config` store `update` in a slot typed
//! `msg -> model -> …`, so the runtime held an `any`-typed adapter and knew
//! the ADT only after a `Msg` had been dispatched. At these calls the `msg`
//! type is concrete, so the lowering emits `rt.LiveMsgTypeOf[Main_Msg]()`
//! (`lower.rs`, `live_msg_type_of_tea` / `tag_app_msg_type`). The compiled
//! end-to-end leg is `rust/crates/sky/tests/live_direct_send_flow.rs`
//! (`direct_send_msg_type_is_known_at_boot_in_every_app_shape`).

use project::emit_example_source;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() {
            return dir;
        }
        assert!(dir.pop(), "could not locate repo root");
    }
}

fn emit(tag: &str, main: &str) -> String {
    let dir = std::env::temp_dir().join(format!("sky-live-msg-type-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"live-msg-type\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src").join("Main.sky"), main).unwrap();
    let out = emit_example_source(&repo_root(), &dir);
    let _ = std::fs::remove_dir_all(&dir);
    out.unwrap_or_else(|e| panic!("emit failed: {e}"))
}

const COMMON: &str = r#"
type alias Model =
    { auth : String }


type Msg
    = AuthChanged String
    | Saved String


init : a -> ( Model, Cmd Msg )
init _ =
    ( { auth = "none" }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        AuthChanged t ->
            ( { model | auth = t }, Cmd.none )

        Saved _ ->
            ( model, Cmd.none )
"#;

#[test]
fn an_app_with_a_concrete_msg_type_carries_its_witness() {
    let src = format!(
        r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error exposing (Error)
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)

{COMMON}

view : Model -> Element Msg
view model =
    Ui.text model.auth


main : Task Error ()
main =
    App.runLive
        (App.app {{ init = init, update = update, view = view, subscriptions = \_ -> Sub.none }}
            |> App.withNotFound ()
            |> App.withDirectSend [ "AuthChanged" ]
        )
"#
    );
    let go = emit("app", &src);
    assert!(
        // `App.app` is a Go generic since #229 (doc 14 R12); a record
        // literal argument proves no type argument, so it is `[any, any]`.
        go.contains("rt.AppWithLiveMsgType(Std_App_app[any, any](")
            && go.contains("rt.LiveMsgTypeOf[Main_Msg]()"),
        "App.app must carry the Msg type witness:\n{go}"
    );
    // Std.App's own generic code has no concrete `msg`, so it makes no witness:
    // the one in the program is the user's.
    assert_eq!(go.matches("rt.LiveMsgTypeOf[").count(), 1, "{go}");
    // The App field is `any` all the way through: no narrowing is added.
    assert!(
        !go.contains("](_m.LiveMsgType)"),
        "the liveMsgType field must not be narrowed:\n{go}"
    );
    assert!(
        go.contains("rt.Std_App_liveWithMsgType("),
        "Std.App must pass the witness into its Live config:\n{go}"
    );
}

/// The pipe forms `{ … } |> App.app` and `App.app <| { … }` (and the same for
/// `App.web`) lower through `lower_pipe`, not the `Expr::Call` arm. They must
/// carry the witness too: the witness is added in `lower_call`, which every
/// call form reaches.
#[test]
fn every_pipe_form_of_app_and_web_carries_its_witness() {
    let tea = "{ init = init, update = update, view = view, subscriptions = \\_ -> Sub.none }";
    for (ctor, view_import, view_ty, view_body) in [
        (
            "app",
            "import Std.Ui as Ui exposing (Element)",
            "Element Msg",
            "Ui.text model.auth",
        ),
        (
            "web",
            "import Std.Html as Html exposing (Html)",
            "Html Msg",
            "Html.text model.auth",
        ),
    ] {
        for (form, built) in [
            ("forward", format!("({tea} |> App.{ctor})")),
            ("backward", format!("(App.{ctor} <| {tea})")),
        ] {
            let src = format!(
                r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error exposing (Error)
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
{view_import}

{COMMON}

view : Model -> {view_ty}
view model =
    {view_body}


main : Task Error ()
main =
    App.runLive
        ({built}
            |> App.withNotFound ()
            |> App.withDirectSend [ "AuthChanged" ]
        )
"#
            );
            let go = emit(&format!("pipe-{ctor}-{form}"), &src);
            assert!(
                go.contains(&format!("rt.AppWithLiveMsgType(Std_App_{ctor}[any, any]("))
                    && go.contains("rt.LiveMsgTypeOf[Main_Msg]()"),
                "App.{ctor} in the {form} pipe form must carry the Msg type witness:\n{go}"
            );
            assert_eq!(go.matches("rt.LiveMsgTypeOf[").count(), 1, "{go}");
        }
    }
}

#[test]
fn a_live_config_with_a_concrete_msg_type_carries_its_witness() {
    let src = format!(
        r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error exposing (Error)
import Std.Cmd as Cmd
import Std.Html as Html exposing (Html)
import Std.Live as Live
import Std.Sub as Sub

{COMMON}

type Page
    = Home


view : Model -> Html Msg
view model =
    Html.text model.auth


main : Task Error ()
main =
    Live.app
        (Live.config
            {{ init = init
            , update = update
            , view = view
            , subscriptions = \_ -> Sub.none
            , routes = []
            , notFound = Home
            }}
        )
"#
    );
    let go = emit("live", &src);
    assert!(
        go.contains("rt.Std_App_liveWithMsgType(rt.LiveMsgTypeOf[Main_Msg](), rt.Live_config("),
        "Live.config must carry the Msg type witness:\n{go}"
    );
}

#[test]
fn an_app_built_in_a_helper_generic_in_msg_has_no_witness() {
    let src = format!(
        r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error exposing (Error)
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)

{COMMON}

view : Model -> Element Msg
view model =
    Ui.text model.auth


mk : (msg -> Model -> ( Model, Cmd msg )) -> (Model -> Element msg) -> App.App App.NoFallback () page Model msg key
mk u v =
    App.app {{ init = \_ -> ( {{ auth = "none" }}, Cmd.none ), update = u, view = v, subscriptions = \_ -> Sub.none }}


main : Task Error ()
main =
    App.run (mk update view |> App.withNotFound ())
"#
    );
    let go = emit("generic", &src);
    assert!(
        !go.contains("rt.LiveMsgTypeOf["),
        "a generic `msg` has no Go type to name:\n{go}"
    );
}
