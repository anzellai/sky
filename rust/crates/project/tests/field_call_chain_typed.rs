//! #344 (v0.32.2): an `andThen` chain whose first step calls a function held
//! in a parameter (a record field `steps.insert a b`, a nested field, a
//! function parameter, a partial application of a field) lowers at the types
//! the def's annotation gives that parameter.
//!
//! The lowering view infers a def from its body alone (`ty::db`
//! `compute_body_types_elaborated`). A parameter whose type the body never
//! pins kept a free variable there: in `steps.insert 1 2 |> Task.andThen k`
//! the error type of `insert` is pinned only by the annotation `steps :
//! Steps`, so the call, the continuation and the chain were typed with an
//! erased error (`rt.SkyTask[any, int]`, `rt.SkyResult[any, int]`). The chain
//! then took the erased `Sky.Core.Result.andThen` (doc 14 R12, surfacing as
//! R1 at the caller: `rt.ResultCoerce[any, any]` on the argument and a
//! `primitive join` on the result) instead of the typed twin
//! `rt.Result_andThenT` (lever §5.3, `and_then_plan`), and a Task chain
//! narrowed its result twice (`rt.TaskCoerceT[any, int]`, then
//! `rt.TaskCoerceT[Error, int]`). The field's Go type is in the record's
//! struct declaration and the slot's in the signature, so both shapes are
//! known at emit time (doc 14 §1). A field whose annotated type keeps a
//! variable stays on the erased path.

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
    let dir =
        std::env::temp_dir().join(format!("sky-field-call-emit-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"field-call-emit\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src").join("Main.sky"), main).unwrap();
    let out = emit_example_source(&repo_root(), &dir);
    let _ = std::fs::remove_dir_all(&dir);
    out.unwrap_or_else(|e| panic!("emit failed: {e}"))
}

fn func_body<'a>(src: &'a str, name: &str) -> &'a str {
    // A polymorphic def is a Go generic since #229 (`func F[T1 any](`).
    let start = src
        .find(&format!("func {name}("))
        .or_else(|| src.find(&format!("func {name}[")))
        .unwrap_or_else(|| panic!("{name} is emitted:\n{src}"));
    let rest = &src[start..];
    let end = rest[1..]
        .find("\nfunc ")
        .map(|i| i + 1)
        .unwrap_or(rest.len());
    &rest[..end]
}

const SRC: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Task as Task
import Sky.Core.Result as Result
import Sky.Core.String as String
import Sky.Core.Error as Error exposing (Error)
import Std.Log exposing (println)


type alias Steps =
    { insert : Int -> Int -> Task Error Int
    , parse : String -> Result Error Int
    }


type alias Config =
    { steps : Steps, name : String }


insertTop : Int -> Int -> Task Error Int
insertTop a b =
    Task.succeed (a + b)


parseTop : String -> Result Error Int
parseTop s =
    Result.fromMaybe (Error.invalidInput "x") (String.toInt s)


taskField : Steps -> Task Error Int
taskField steps =
    steps.insert 1 2
        |> Task.andThen (\x -> Task.succeed (x * 2))


taskBind : Steps -> Task Error Int
taskBind steps =
    let
        x <- steps.insert 1 2
        y <- steps.insert x 3
    in
    Task.succeed (x + y)


resultField : Steps -> Result Error Int
resultField steps =
    steps.parse "1"
        |> Result.andThen (\x -> Ok (x + 1))


resultBind : Steps -> Result Error Int
resultBind steps =
    let
        x <- steps.parse "1"
        y <- steps.parse "2"
    in
    Ok (x + y)


nestedField : Config -> Result Error Int
nestedField cfg =
    cfg.steps.parse cfg.name
        |> Result.andThen (\x -> Ok (x + 1))


fnParam : (String -> Result Error Int) -> Result Error Int
fnParam parse =
    parse "1"
        |> Result.andThen (\x -> Ok (x + 1))


partialField : Steps -> Task Error Int
partialField steps =
    let
        addTo =
            steps.insert 1
    in
    addTo 2
        |> Task.andThen (\x -> Task.succeed (x * 2))


rowPoly : { r | parse : String -> Result e Int } -> Result e Int
rowPoly steps =
    steps.parse "1"
        |> Result.andThen (\x -> Ok (x + 1))


polyField : { parse : String -> Result e Int } -> Result e Int
polyField steps =
    steps.parse "1"
        |> Result.andThen (\x -> Ok (x + 1))


unannotated steps =
    steps.parse "1"
        |> Result.andThen (\x -> Ok (x + 1))


steps0 : Steps
steps0 =
    { insert = insertTop, parse = parseTop }


main =
    let
        _ =
            Task.run (taskField steps0)

        _ =
            Task.run (taskBind steps0)

        _ =
            Task.run (partialField steps0)

        n =
            Result.withDefault 0 (resultField steps0)
                + Result.withDefault 0 (resultBind steps0)
                + Result.withDefault 0 (nestedField { steps = steps0, name = "4" })
                + Result.withDefault 0 (fnParam parseTop)
                + Result.withDefault 0 (rowPoly steps0)
                + Result.withDefault 0 (polyField { parse = parseTop })
                + Result.withDefault 0 (unannotated steps0)
    in
    println (String.fromInt n)
"#;

/// A Result chain through a record field, a nested field and a function
/// parameter goes to the typed twin, with no narrowing of the argument.
#[test]
fn a_result_chain_through_a_field_call_lowers_to_the_typed_twin() {
    let go = emit("result", SRC);
    for (f, twins) in [
        ("Main_resultField", 1),
        ("Main_resultBind", 2),
        ("Main_nestedField", 1),
        ("Main_fnParam", 1),
    ] {
        let body = func_body(&go, f);
        assert_eq!(
            body.matches("rt.Result_andThenT[Sky_Core_Error_Error, int, int](")
                .count(),
            twins,
            "{f}:\n{body}"
        );
        for erased in [
            "Sky_Core_Result_andThen(",
            "rt.ResultCoerce",
            "rt.AsInt(",
            "SkyResult[any",
            "primitive join",
        ] {
            assert!(!body.contains(erased), "{f}: {erased} in:\n{body}");
        }
    }
}

/// A Task chain (hand-written, bind lines, or through a partial application
/// of the field) types its continuation and its result at the annotation's
/// error type: one result narrowing, not two, and no `any` error.
#[test]
fn a_task_chain_through_a_field_call_keeps_its_error_type() {
    let go = emit("task", SRC);
    for f in ["Main_taskField", "Main_taskBind", "Main_partialField"] {
        let body = func_body(&go, f);
        assert!(
            body.contains("rt.SkyTask[Sky_Core_Error_Error, int] {"),
            "{f}: the continuation is not typed at the annotation's error type:\n{body}"
        );
        for erased in ["SkyTask[any", "TaskCoerceT[any", "primitive join"] {
            assert!(!body.contains(erased), "{f}: {erased} in:\n{body}");
        }
    }
}

/// A field whose annotated type keeps a variable (an open row, a polymorphic
/// error) and an unannotated def keep the erased call: their error type is
/// not known at emit time.
#[test]
fn a_polymorphic_or_unannotated_field_call_keeps_the_erased_path() {
    let go = emit("poly", SRC);
    for f in ["Main_rowPoly", "Main_polyField", "Main_unannotated"] {
        let body = func_body(&go, f);
        assert!(
            !body.contains("rt.Result_andThenT[Sky_Core_Error_Error"),
            "{f}: a variable error type was typed as `Error`:\n{body}"
        );
    }
}

/// A record literal passed to a polymorphic def's record argument
/// (`Ui.button [] { onPress = Just msg, … }`, whose slot erases `msg` to
/// `rt.SkyMaybe[any]`, doc 14 R12) is built AT that slot (lever §5.2), and its
/// `Just` too: no struct adapter and no `rt.MaybeCoerce[any]`. With the
/// parameter types above, `msg` is now `Main_Msg` in the lowering view, so
/// this is the shape that would otherwise gain a narrowing.
const BUTTON_SRC: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Dict as Dict exposing (Dict)
import Std.App as App
import Std.Ui as Ui exposing (Element)


type Msg
    = Clicked
    | Other


btn : String -> Msg -> Element Msg
btn label msg =
    Ui.button [] { onPress = Just msg, label = Ui.text label }


btnFixed : String -> Element Msg
btnFixed label =
    Ui.button [] { onPress = Just Clicked, label = Ui.text label }


total : Dict String Int -> Int
total counts =
    Dict.foldl (\_ c acc -> acc + c) 0 counts


view : Int -> Element Msg
view n =
    Ui.column [] [ btn "a" Clicked, btnFixed "b", Ui.text (String.fromInt (n + total Dict.empty)) ]


update : Msg -> Int -> ( Int, Cmd Msg )
update _ m =
    ( m, Cmd.none )


main =
    App.run
        (App.app { init = \_ -> ( 0, Cmd.none ), update = update, view = view, subscriptions = \_ -> Sub.none }
            |> App.withNotFound (\_ -> Ui.text "nf")
        )
"#;

#[test]
fn a_record_literal_in_an_erased_struct_slot_is_built_at_the_slot() {
    let go = emit("button", BUTTON_SRC);
    for f in ["Main_btn", "Main_btnFixed"] {
        let body = func_body(&go, f);
        assert!(body.contains("OnPress: rt.Just[any]("), "{f}:\n{body}");
        for erased in ["primitive join", "rt.MaybeCoerce", "rt.Coerce["] {
            assert!(!body.contains(erased), "{f}: {erased} in:\n{body}");
        }
    }
}

/// A discarded parameter of a func literal boxed into the erased kernel ABI
/// (`Dict.foldl (\_ c acc -> …)`) is not narrowed: no code reads it.
#[test]
fn a_discarded_lambda_parameter_is_not_narrowed() {
    let go = emit("wildcard", BUTTON_SRC);
    let body = func_body(&go, "Main_total");
    assert!(body.contains("func(_ any, "), "{body}");
    assert!(!body.contains("rt.AsString("), "{body}");
}
