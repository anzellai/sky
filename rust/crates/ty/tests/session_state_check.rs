//! **`[E2020]` — `Std.Session` state rules (#374).**
//!
//! The state is declared once, used through its own handle, and never sits
//! in the model, a Msg payload or a topic payload (the model and every Msg
//! reach the browser on a client target). Every reject is paired with the
//! working program beside it.

use hir::SourceDb;
use std::path::PathBuf;
use ty::reject_corpus as rc;

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() {
            return dir;
        }
        if !dir.pop() {
            panic!("could not locate repo root (no sky-stdlib ancestor)");
        }
    }
}

fn check(src: &str) -> ty::CheckOutput {
    let mut db = SourceDb::new();
    for (name, parse) in rc::load_stdlib(&repo_root()) {
        db.add_module(&name, parse);
    }
    let id = db.add_module("Main", syntax::parse(src, base::FileId(0)));
    ty::check_modules(&db, &[id])
}

fn e2020(out: &ty::CheckOutput) -> Vec<String> {
    out.diagnostics
        .iter()
        .filter(|d| d.code.0 == "E2020")
        .map(|d| d.message.clone())
        .collect()
}

fn errors(out: &ty::CheckOutput) -> Vec<String> {
    out.diagnostics
        .iter()
        .filter(|d| d.severity == diagnostics::Severity::Error)
        .map(|d| format!("[{}] {}", d.code.0, d.message))
        .collect()
}

/// A Std.App app with session state. `MODEL_EXTRA`, `MSG_EXTRA`, `BUILDERS`
/// and `EXTRA` vary per case.
fn app(model_extra: &str, msg_extra: &str, builders: &str, extra: &str) -> String {
    format!(
        "module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Std.App as App
import Std.Codec as Codec exposing (Codec)
import Std.Session as Session
import Std.Ui as Ui exposing (Element)
import Sky.Core.Task as Task


type alias Basket =
    {{ items : List String, coupon : String }}


basketCodec : Codec Basket
basketCodec =
    Codec.auto {{ items = [], coupon = \"\" }}


basket : Session.State Basket
basket =
    Session.state basketCodec {{ items = [], coupon = \"\" }}


type alias Model =
    {{ count : Int{model_extra} }}


type Msg
    = Add String
    | Added (Result Error Int){msg_extra}


init : () -> ( Model, Cmd Msg )
init () =
    ( initModel, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Add sku ->
            ( model
            , Cmd.perform
                (Session.update (\\b -> {{ b | items = sku :: b.items }}) basket
                    |> Task.map (\\b -> List.length b.items)
                )
                Added
            )

        _ ->
            ( model, Cmd.none )


view : Model -> Element Msg
view model =
    Ui.text (String.fromInt model.count)

{extra}

main =
    App.run
        (App.app
            {{ init = init
            , update = update
            , view = view
            , subscriptions = \\_ -> Sub.none
            }}
            |> App.withSessionState basket{builders}
            |> App.withNotFound \"missing\")
"
    )
}

const INIT_PLAIN: &str = "
initModel : Model
initModel =
    { count = 0 }
";

#[test]
fn declared_state_used_from_a_server_branch_is_accepted() {
    let out = check(&app("", "", "", INIT_PLAIN));
    assert!(errors(&out).is_empty(), "{:?}", errors(&out));
}

#[test]
fn the_state_type_in_the_model_is_refused() {
    let src = app(
        ", cart : Basket",
        "",
        "",
        "
initModel : Model
initModel =
    { count = 0, cart = { items = [], coupon = \"\" } }
",
    );
    let out = check(&src);
    let es = e2020(&out);
    assert_eq!(es.len(), 1, "{:?}", errors(&out));
    assert!(
        es[0].contains("the model holds the session state"),
        "{}",
        es[0]
    );
    assert!(es[0].contains("E2020-session-state.md"), "{}", es[0]);
}

#[test]
fn the_state_record_written_out_in_the_model_is_refused() {
    // Aliases are expanded: the same record written structurally is the state.
    let src = app(
        ", cart : Maybe { items : List String, coupon : String }",
        "",
        "",
        "
initModel : Model
initModel =
    { count = 0, cart = Nothing }
",
    );
    let es = e2020(&check(&src));
    assert_eq!(es.len(), 1, "{es:?}");
}

#[test]
fn the_handle_in_the_model_is_refused() {
    let src = app(
        ", handle : Session.State Basket",
        "",
        "",
        "
initModel : Model
initModel =
    { count = 0, handle = basket }
",
    );
    let es = e2020(&check(&src));
    assert_eq!(es.len(), 1, "{es:?}");
    assert!(
        es[0].contains("Session.State") || es[0].contains("State"),
        "{}",
        es[0]
    );
}

#[test]
fn a_msg_payload_with_the_state_is_refused() {
    let src = app("", "\n    | Loaded (Result Error Basket)", "", INIT_PLAIN);
    let es = e2020(&check(&src));
    assert_eq!(es.len(), 1, "{es:?}");
    assert!(es[0].contains("`Loaded`"), "{}", es[0]);
}

#[test]
fn a_msg_payload_with_the_state_inside_a_union_is_refused() {
    let src = app(
        "",
        "\n    | Loaded Wrapped",
        "",
        &format!("{INIT_PLAIN}\n\ntype Wrapped\n    = Wrapped Basket\n"),
    );
    let es = e2020(&check(&src));
    assert_eq!(es.len(), 1, "{es:?}");
}

#[test]
fn a_second_declaration_is_refused() {
    let src = app(
        "",
        "",
        "\n            |> App.withSessionState basket",
        INIT_PLAIN,
    );
    let es = e2020(&check(&src));
    assert_eq!(es.len(), 1, "{es:?}");
    assert!(es[0].contains("more than once"), "{}", es[0]);
}

#[test]
fn a_call_on_another_handle_is_refused() {
    let src = app(
        "",
        "\n    | Peek",
        "",
        &format!(
            "{INIT_PLAIN}
other : Session.State Basket
other =
    Session.state basketCodec {{ items = [ \"x\" ], coupon = \"\" }}


peek : Task Error Int
peek =
    Session.get other |> Task.map (\\b -> List.length b.items)
"
        ),
    );
    let es = e2020(&check(&src));
    assert_eq!(es.len(), 1, "{es:?}");
    assert!(
        es[0].contains("`other`") && es[0].contains("`basket`"),
        "{}",
        es[0]
    );
}

#[test]
fn a_session_call_with_no_declaration_is_refused() {
    let src = "module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Std.Codec as Codec exposing (Codec)
import Std.Session as Session
import Sky.Core.Task as Task
import Std.Log exposing (println)


counter : Session.State Int
counter =
    Session.state Codec.int 0


main =
    Task.run (Session.get counter |> Task.map (\\_ -> ()))
";
    let es = e2020(&check(src));
    assert_eq!(es.len(), 1, "{es:?}");
    assert!(es[0].contains("declares no session state"), "{}", es[0]);
}

#[test]
fn a_plain_state_type_does_not_refuse_the_same_type_in_the_model() {
    // An `Int` state says nothing about an `Int` model field.
    let src = "module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Std.App as App
import Std.Codec as Codec exposing (Codec)
import Std.Session as Session
import Std.Ui as Ui exposing (Element)


visits : Session.State Int
visits =
    Session.state Codec.int 0


type alias Model =
    { count : Int }


type Msg
    = Noop


init : () -> ( Model, Cmd Msg )
init () =
    ( { count = 0 }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update _ model =
    ( model, Cmd.none )


view : Model -> Element Msg
view model =
    Ui.text (String.fromInt model.count)


main =
    App.run
        (App.app
            { init = init
            , update = update
            , view = view
            , subscriptions = \\_ -> Sub.none
            }
            |> App.withSessionState visits
            |> App.withNotFound \"missing\")
";
    let out = check(src);
    assert!(errors(&out).is_empty(), "{:?}", errors(&out));
}

#[test]
fn a_live_app_with_the_state_in_its_model_is_refused() {
    let src = "module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Std.Live as Live
import Std.Codec as Codec exposing (Codec)
import Std.Session as Session
import Std.Html as Html exposing (Html)


type alias Basket =
    { items : List String }


basket : Session.State Basket
basket =
    Session.state (Codec.auto { items = [] }) { items = [] }


type alias Model =
    { cart : Basket }


type Msg
    = Noop


init : () -> ( Model, Cmd Msg )
init _ =
    ( { cart = { items = [] } }, Cmd.none )


main =
    Live.app
        (Live.config
            { init = init
            , update = \\_ m -> ( m, Cmd.none )
            , view = \\_ -> Html.text \"x\"
            , subscriptions = \\_ -> Sub.none
            , routes = []
            , notFound = ()
            }
            |> Live.withSessionState basket)
";
    let out = check(src);
    let es = e2020(&out);
    // The Live config shape may differ; the rule must still see the model
    // when the program type-checks.
    if errors(&out).iter().all(|e| e.starts_with("[E2020]")) {
        assert_eq!(es.len(), 1, "{:?}", errors(&out));
    } else {
        panic!("fixture does not type-check: {:?}", errors(&out));
    }
}

#[test]
fn a_topic_payload_with_the_state_is_refused() {
    let src = app(
        "",
        "",
        "",
        &format!(
            "{INIT_PLAIN}
announce : Basket -> Cmd Msg
announce b =
    Cmd.publish \"baskets\" b
"
        ),
    );
    let es = e2020(&check(&src));
    assert_eq!(es.len(), 1, "{es:?}");
    assert!(es[0].contains("pub/sub topic"), "{}", es[0]);
}

// #374 P6: more shapes that carry the state into the model or a Msg. Each one
// is refused once, whatever wraps it.

#[test]
fn the_state_in_a_list_in_the_model_is_refused() {
    let src = app(
        ", carts : List Basket",
        "",
        "",
        "
initModel : Model
initModel =
    { count = 0, carts = [] }
",
    );
    let es = e2020(&check(&src));
    assert_eq!(es.len(), 1, "{es:?}");
}

#[test]
fn the_state_in_a_tuple_in_the_model_is_refused() {
    let src = app(
        ", pair : ( Int, Basket )",
        "",
        "",
        "
initModel : Model
initModel =
    { count = 0, pair = ( 0, { items = [], coupon = \"\" } ) }
",
    );
    let es = e2020(&check(&src));
    assert_eq!(es.len(), 1, "{es:?}");
}

#[test]
fn the_state_through_an_alias_chain_in_the_model_is_refused() {
    let src = app(
        ", cart : Cart",
        "",
        "",
        "
type alias Cart =
    Basket


initModel : Model
initModel =
    { count = 0, cart = { items = [], coupon = \"\" } }
",
    );
    let es = e2020(&check(&src));
    assert_eq!(es.len(), 1, "{es:?}");
}

#[test]
fn the_state_in_a_nested_record_of_the_model_is_refused() {
    let src = app(
        ", inner : Inner",
        "",
        "",
        "
type alias Inner =
    { cart : Basket, n : Int }


initModel : Model
initModel =
    { count = 0, inner = { cart = { items = [], coupon = \"\" }, n = 0 } }
",
    );
    let es = e2020(&check(&src));
    assert_eq!(es.len(), 1, "{es:?}");
}

#[test]
fn a_msg_payload_record_with_the_state_is_refused() {
    let src = app("", "\n    | Got { cart : Basket, n : Int }", "", INIT_PLAIN);
    let es = e2020(&check(&src));
    assert_eq!(es.len(), 1, "{es:?}");
    assert!(es[0].contains("`Got`"), "{}", es[0]);
}
