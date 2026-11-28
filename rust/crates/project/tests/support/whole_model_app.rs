//! The synthetic Sky.Spa app of the issue #350 gates: a wide Model and many
//! server branches that each write the whole Model, with the returned-scroll
//! wire on. Shared by `project/tests/spa_whole_model_response.rs` (generated
//! size) and `sky/tests/spa_whole_model_compile_peak.rs` (Go compile peak).

/// The synthetic app: `fields` String fields, `branches` server branches that
/// each write the whole Model (the Model flows through `List.foldl`, which the
/// split cannot prove field-preserving), and a reachable scroll, which turns
/// on the returned-scroll wire.
pub fn source(fields: usize, branches: usize, nonce: &str) -> String {
    let mut s = String::from(
        "module Main exposing (main)\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.Task as Task\n\
         import Sky.Core.File as File\n\
         import Sky.Core.List as List\n\
         import Std.Spa as Spa\n\
         import Std.Html as Html\n\
         import Std.Nav as Nav\n\n",
    );
    let names: Vec<String> = (0..fields).map(|i| format!("f{i}")).collect();
    s.push_str(&format!(
        "type alias Model =\n    {{ {} }}\n\n",
        names
            .iter()
            .map(|n| format!("{n} : String"))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    let msgs: Vec<String> = (0..branches).map(|i| format!("Save{i}")).collect();
    s.push_str(&format!("type Msg = Top | {}\n\n", msgs.join(" | ")));
    s.push_str(&format!(
        "init : () -> ( Model, Cmd Msg )\ninit _ =\n    ( {{ {} }}, Cmd.none )\n\n",
        names
            .iter()
            .map(|n| format!("{n} = \"\""))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    s.push_str(
        "update : Msg -> Model -> ( Model, Cmd Msg )\nupdate msg model =\n    case msg of\n        Top ->\n            ( model, Nav.scrollToTop )\n\n",
    );
    for i in 0..branches {
        let f = i % fields;
        s.push_str(&format!(
            "        Save{i} ->\n            ( List.foldl (\\t m -> {{ m | f{f} = t }}) model [ Result.withDefault \"\" (Task.run (File.readFile \"d{i}{nonce}.txt\")) ], Cmd.none )\n\n"
        ));
    }
    // `nonce` (in the server reads above and in the view) makes both legs'
    // emitted Go differ from every earlier build, so Go compiles package
    // `main` rather than taking it from its cache.
    s.push_str(&format!(
        "view : Model -> Html.Html Msg\nview model =\n    Html.div [] [ Html.text model.f0, Html.text \"{nonce}\" ]\n\n\
         subscriptions : Model -> Sub Msg\nsubscriptions _ =\n    Sub.none\n\n\
         main : Task Error ()\nmain =\n    Spa.app (Spa.config {{ init = init, update = update, view = view, subscriptions = subscriptions }})\n",
    ));
    s
}
