//! #229: typed instantiation of a polymorphic Sky def (doc 14 origin R12,
//! lever §5.5, Go generics).
//!
//! A qualifying annotated polymorphic def is emitted once as a Go generic
//! function (`func Main_count[T1 any](v_0 []T1) int`) and a call site whose
//! arguments prove the type arguments instantiates it (`Main_count[Main_Item_R]
//! (items)`), so the caller no longer rebuilds its typed slice as `[]any`
//! (`rt.AsListT[any]`, R12 surfacing as R1). A def whose generic body would
//! narrow or widen a type-parameter value (the B3 check in
//! `lower.rs::generic_body_refused`), a constrained def (`number`,
//! `comparable`, `appendable`), a row-polymorphic def and a def with hidden
//! numeric parameters stay erased. Every non-call reference (a partial
//! application, a value reference, a cross-module reference) names the
//! instantiation `F[any, …]`, which has the erased signature.
//!
//! Every case here must `go build` and run with the expected output: the
//! failure mode of this lever is a build error, and a fallback to the erased
//! form is always allowed.

use project::{build_example, BuildOptions};
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() {
            return dir;
        }
        assert!(
            dir.pop(),
            "could not locate repo root (no sky-stdlib ancestor)"
        );
    }
}

/// A throwaway project with the given modules (`(file name, source)`).
fn scratch_project(tag: &str, modules: &[(&str, &str)]) -> PathBuf {
    let uniq = format!(
        "sky-generic-def-{tag}-{}-{}",
        (u64::from(std::process::id()) << 32) | {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        },
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(uniq);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"generic-def\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    for (file, src) in modules {
        std::fs::write(dir.join("src").join(file), src).unwrap();
    }
    dir
}

fn opts_for(repo: &Path, project: &Path, out: &Path) -> BuildOptions {
    BuildOptions {
        repo_root: repo.to_path_buf(),
        example_dir: project.to_path_buf(),
        out_dir_name: "sky-out-test".to_string(),
        out_dir_abs: Some(out.to_path_buf()),
        run: true,
        stdin: None,
        entry_module: None,
        progress: false,
        embed_bundle: None,
        wasm: false,
    }
}

/// Build and run the project; assert it builds, runs and prints `expected`.
/// Returns the emitted `main.go`.
fn build_run(tag: &str, modules: &[(&str, &str)], expected: &[&str]) -> String {
    let repo = repo_root();
    let project = scratch_project(tag, modules);
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));
    let main_go = std::fs::read_to_string(out.join("main.go")).unwrap_or_default();
    let stdout = report.run_stdout.clone().unwrap_or_default();
    let ok = report.go_build_ok && report.run_ok == Some(true);
    let _ = std::fs::remove_dir_all(&project);
    assert!(
        ok,
        "[{tag}] must go build and run; note: {}\ngo build stderr: {}\nrun stderr: {:?}\n{main_go}",
        report.note, report.go_build_stderr, report.run_stderr
    );
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        expected,
        "[{tag}] wrong output"
    );
    main_go
}

/// The emitted Go function `name` (generic or not), from its `func` line to
/// the next top-level declaration.
fn func_body<'a>(src: &'a str, name: &str) -> &'a str {
    let start = src
        .find(&format!("func {name}("))
        .or_else(|| src.find(&format!("func {name}[")))
        .unwrap_or_else(|| panic!("{name} is emitted:\n{src}"));
    let rest = &src[start..];
    let end = rest[1..]
        .find("\nfunc ")
        .or_else(|| rest[1..].find("\nvar "))
        .or_else(|| rest[1..].find("\ntype "))
        .map(|i| i + 1)
        .unwrap_or(rest.len());
    &rest[..end]
}

const HEADER: &str = "module Main exposing (main)\n\n\
import Sky.Core.Prelude exposing (..)\n\
import Sky.Core.List as List\n\
import Sky.Core.Maybe as Maybe\n\
import Std.Log exposing (println)\n\n\n\
type alias Item =\n    { name : String, qty : Int }\n\n\n";

fn program(body: &str) -> String {
    format!("{HEADER}{body}")
}

/// The headline case: `count : List a -> Int` is a Go generic, the call with a
/// typed record list instantiates it, and the caller rebuilds no slice.
/// `count` is recursive, so it carries `rt.StackGuard()` (a generic function
/// has no depth twin, `rec_depth.rs::guard_recursion`).
#[test]
fn annotated_list_def_is_generic_and_the_call_is_typed() {
    let src = program(
        "count : List a -> Int\n\
count xs =\n    \
case xs of\n        \
[] ->\n            0\n\n        \
_ :: rest ->\n            1 + count rest\n\n\n\
firstOr : a -> List a -> a\n\
firstOr d xs =\n    \
case xs of\n        \
[] ->\n            d\n\n        \
x :: _ ->\n            x\n\n\n\
pair : a -> b -> ( a, b )\n\
pair x y =\n    ( x, y )\n\n\n\
main =\n    \
let\n        \
items =\n            [ { name = \"a\", qty = 1 }, { name = \"b\", qty = 2 } ]\n\n        \
it =\n            firstOr { name = \"z\", qty = 0 } items\n    \
in\n    \
println (String.fromInt (count items) ++ it.name ++ Tuple.first (pair \"p\" 3))\n",
    );
    let go = build_run("headline", &[("Main.sky", &src)], &["2ap"]);
    let count = func_body(&go, "Main_count");
    assert!(
        count.starts_with("func Main_count[T1 any]("),
        "count is a Go generic:\n{count}"
    );
    assert!(
        count.contains("rt.StackGuard()"),
        "a recursive generic def is stack-guarded:\n{count}"
    );
    let main = func_body(&go, "main");
    assert!(
        main.contains("Main_count[Main_Item_R](items_"),
        "the call instantiates count at the record type:\n{main}"
    );
    assert!(
        main.contains("Main_firstOr[Main_Item_R]("),
        "the call instantiates firstOr at the record type:\n{main}"
    );
    assert!(
        !main.contains("rt.AsListT[any](items_"),
        "the caller rebuilds no slice as []any:\n{main}"
    );
}

/// Partial application and a value reference name the `any` instantiation.
#[test]
fn partial_application_and_value_reference() {
    let src = program(
        "count : List a -> Int\n\
count xs =\n    List.length xs\n\n\n\
firstOr : a -> List a -> a\n\
firstOr d xs =\n    \
case xs of\n        \
[] ->\n            d\n\n        \
x :: _ ->\n            x\n\n\n\
main =\n    \
let\n        \
lists =\n            [ [ 1, 2 ], [], [ 3 ] ]\n\n        \
counts =\n            List.map count lists\n\n        \
firsts =\n            List.map (firstOr 0) lists\n    \
in\n    \
println (String.join \",\" (List.map String.fromInt (counts ++ firsts)))\n",
    );
    build_run("partial", &[("Main.sky", &src)], &["2,0,1,1,0,3"]);
}

/// A generic pair of mutually recursive defs.
#[test]
fn mutually_recursive_generic_pair() {
    let src = program(
        "evens : List a -> List a\n\
evens xs =\n    \
case xs of\n        \
[] ->\n            []\n\n        \
x :: rest ->\n            x :: odds rest\n\n\n\
odds : List a -> List a\n\
odds xs =\n    \
case xs of\n        \
[] ->\n            []\n\n        \
_ :: rest ->\n            evens rest\n\n\n\
main =\n    \
let\n        \
items =\n            [ { name = \"a\", qty = 1 }, { name = \"b\", qty = 2 }, { name = \"c\", qty = 3 } ]\n    \
in\n    \
println (String.join \"\" (List.map .name (evens items)))\n",
    );
    build_run("mutual", &[("Main.sky", &src)], &["ac"]);
}

/// `==` on a type variable, `List.member`, `List.head`, a `comparable` def
/// and a `number` def: each builds and runs (erased where the generic body
/// would narrow or needs a constraint).
#[test]
fn equality_member_head_comparable_and_number() {
    let src = program(
        r#"same : a -> a -> Bool
same x y =
    x == y


has : a -> List a -> Bool
has x xs =
    List.member x xs


firstOf : List a -> Maybe a
firstOf xs =
    List.head xs


bigger : comparable -> comparable -> comparable
bigger x y =
    if x > y then
        x

    else
        y


total : List number -> number
total xs =
    List.foldl (\x acc -> x + acc) 0 xs


label : Bool -> String -> String -> String
label c yes no =
    if c then
        yes

    else
        no


main =
    let
        a =
            { name = "a", qty = 1 }

        items =
            [ a, { name = "b", qty = 2 } ]
    in
    println
        (String.join ","
            [ label (same a a) "eq" "ne"
            , label (has a items) "in" "out"
            , Maybe.withDefault "none" (Maybe.map .name (firstOf items))
            , String.fromInt (bigger 3 7)
            , String.fromInt (total [ 1, 2, 3 ])
            ]
        )
"#,
    );
    let go = build_run("constrained", &[("Main.sky", &src)], &["eq,in,a,7,6"]);
    // B3 and the constraint rule keep each of these erased: `==` on a type
    // parameter, `List.member` and `List.head` (their erased kernels would
    // widen or narrow a type-parameter value), `comparable` and `number`.
    for f in ["same", "has", "firstOf", "bigger", "total"] {
        let name = format!("Main_{f}");
        assert!(
            func_body(&go, &name).starts_with(&format!("func {name}(")),
            "{name} stays erased:\n{}",
            func_body(&go, &name)
        );
    }
}

/// An anonymous record argument (no alias) is not a provable type argument
/// (#166 D2): the call takes `F[any]`. A result-only type variable takes
/// `any` too.
#[test]
fn anonymous_struct_argument_and_result_only_variable() {
    let src = program(
        "count : List a -> Int\n\
count xs =\n    List.length xs\n\n\n\
none : Int -> List a\n\
none _ =\n    []\n\n\n\
main =\n    \
let\n        \
points =\n            [ { x = 1, y = 2 }, { x = 3, y = 4 } ]\n\n        \
empty =\n            none 0\n    \
in\n    \
println (String.fromInt (count points + List.length (empty ++ [ \"q\" ])))\n",
    );
    build_run("anon", &[("Main.sky", &src)], &["3"]);
}

/// A `case` on a type-parameter container (`Maybe a`) inside a generic body,
/// and a tuple result.
#[test]
fn case_on_a_type_parameter_container() {
    let src = program(
        "orElse : a -> Maybe a -> a\n\
orElse d m =\n    \
case m of\n        \
Just x ->\n            x\n\n        \
Nothing ->\n            d\n\n\n\
swap : ( a, b ) -> ( b, a )\n\
swap ( x, y ) =\n    ( y, x )\n\n\n\
main =\n    \
let\n        \
it =\n            orElse { name = \"z\", qty = 0 } (Just { name = \"j\", qty = 1 })\n\n        \
s =\n            swap ( it, 5 )\n    \
in\n    \
println (it.name ++ String.fromInt (Tuple.first s))\n",
    );
    let go = build_run("case", &[("Main.sky", &src)], &["j5"]);
    assert!(
        func_body(&go, "Main_orElse").starts_with("func Main_orElse[T1 any]("),
        "a case on Maybe a stays generic"
    );
    let main = func_body(&go, "main");
    assert!(
        main.contains("Main_swap[Main_Item_R, int]("),
        "the tuple def instantiates at both types:\n{main}"
    );
}

/// A generic def in another module, called directly and referenced as a
/// value from `Main`.
#[test]
fn cross_module_call_and_value_reference() {
    let util = "module Util exposing (count, wrap)\n\n\
import Sky.Core.Prelude exposing (..)\n\
import Sky.Core.List as List\n\n\n\
count : List a -> Int\n\
count xs =\n    List.length xs\n\n\n\
wrap : a -> List a\n\
wrap x =\n    [ x ]\n";
    let main = program(
        "main =\n    \
let\n        \
items =\n            [ { name = \"a\", qty = 1 } ]\n\n        \
wrapped =\n            List.map Util.wrap items\n    \
in\n    \
println (String.fromInt (Util.count items + List.length wrapped) ++ String.join \"\" (List.map .name (List.concat wrapped)))\n",
    )
    .replace(
        "import Std.Log exposing (println)\n",
        "import Std.Log exposing (println)\nimport Util\n",
    );
    let go = build_run("cross", &[("Main.sky", &main), ("Util.sky", util)], &["2a"]);
    let m = func_body(&go, "main");
    assert!(
        m.contains("Util_count[Main_Item_R](items_"),
        "the cross-module call instantiates count at the record type:\n{m}"
    );
}

/// Inside a generic body the def's own type parameters are provable type
/// arguments, so `List.map f` takes the typed twin at `T1`. A body that hands
/// a `func(T1) …` callback to an erased slot (`Maybe.map`, a Sky def with
/// `func(any) any`) would need an adapter closure, a widening of a
/// type-parameter value: B3 refuses it and the def stays erased.
#[test]
fn a_callback_into_an_erased_slot_keeps_the_def_erased() {
    let src = program(
        r#"onEach : (String -> a) -> List String -> List a
onEach f xs =
    List.map f (List.reverse xs)


onFirst : (String -> a) -> Maybe String -> Maybe a
onFirst f m =
    Maybe.map f m


main =
    println (String.join "," (onEach String.toUpper [ "a", "b" ]) ++ Maybe.withDefault "" (onFirst String.toUpper (Just "c")))
"#,
    );
    let go = build_run("eta", &[("Main.sky", &src)], &["B,AC"]);
    let each = func_body(&go, "Main_onEach");
    assert!(
        each.starts_with("func Main_onEach[T1 any](") && each.contains("rt.List_mapT[string, T1]("),
        "onEach is generic and maps with the typed twin:\n{each}"
    );
    let first = func_body(&go, "Main_onFirst");
    assert!(
        first.starts_with("func Main_onFirst("),
        "onFirst stays erased:\n{first}"
    );
}

/// A record update writes each field at the field's Go type IN THE BASE'S
/// INSTANTIATION. The base `h : Holder model` lowers to `Main_Holder_R[T1]`
/// in a generic def (`Main_Holder_R[int]` at `Holder Int`), so the field
/// `slot : { held : Wiring model }` is `struct{ Held Main_Wiring_R[T1] }`.
/// The update used to map the DECLARED field type with its variables erased
/// (`struct{ Held Main_Wiring_R[any] }`) and assign that literal to the `T1`
/// field: `sky check` passed and `go build` failed (corpus
/// `generic_fn_record_slot/annotated-poly_update-field`). The concrete
/// `setInt` is the same class outside a generic def.
#[test]
fn record_update_writes_the_field_at_the_base_instantiation() {
    let src = program(
        r#"type alias Wiring model =
    { restore : String -> Maybe model
    , persist : model -> String
    }


type alias Holder model =
    { name : String, slot : { held : Wiring model } }


useW : Wiring Int -> String
useW w =
    w.persist 41 ++ "/" ++ Maybe.withDefault "none" (Maybe.map String.fromInt (w.restore "7"))


withIt : (model -> String) -> (String -> Maybe model) -> Holder model -> Holder model
withIt p r h =
    { h | slot = { held = { restore = r, persist = p } } }


setInt : Holder Int -> Holder Int
setInt h =
    { h | slot = { held = { restore = String.toInt, persist = String.fromInt } } }


start : Holder Int
start =
    { name = "h", slot = { held = { restore = \_ -> Nothing, persist = \_ -> "0" } } }


main =
    println (useW (withIt String.fromInt String.toInt start).slot.held ++ " " ++ useW (setInt start).slot.held)
"#,
    );
    build_run("update-field", &[("Main.sky", &src)], &["41/7 41/7"]);
}

/// A type parameter is never instantiated at a FUNCTION type. `Ui.onSubmit :
/// a -> Attribute b` stores its handler in the `any` payload of `OnRaw`, and
/// the runtime calls it reflectively there (doc 14 §4.3): the Sky.Spa
/// client's `dispatchSubmit` takes the erased `func(any) any` and hands it
/// the submitted `rt.FormFields`, whose narrowing to the record inside that
/// adapter (`rt.Coerce`) is the strict form decode. Instantiated as
/// `Std_Ui_onSubmit[func(Main_Typed_R) Main_Msg]`, the typed handler reached
/// the runtime instead: `sky_call` converted the fields by reflection, which
/// zero-fills (`age=1 agree=F note=just:` in `scripts/ui-forms-e2e-verify.mjs`
/// on the `web:app` leg), and a form whose Int did not parse was delivered
/// instead of dropped. The function's Go shape at that boundary is the
/// runtime's, not the call's, so it is not a provable type argument (B4):
/// the call names `any` and the handler is the erased adapter.
#[test]
fn a_function_value_never_instantiates_a_type_parameter() {
    let dir = std::env::temp_dir().join(format!("sky-generic-def-fn-targ-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"fn-targ\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src").join("Main.sky"),
        r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Std.Cmd as Cmd exposing (Cmd)
import Std.Sub as Sub exposing (Sub)
import Std.App as App
import Std.Ui as Ui exposing (Element)


type alias Typed =
    { title : String, age : Int }


type alias Model =
    { got : String }


type Msg
    = SubmitTyped Typed


init : () -> ( Model, Cmd Msg )
init () =
    ( { got = "none" }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        SubmitTyped r ->
            ( { model | got = r.title }, Cmd.none )


view : Model -> Element Msg
view model =
    Ui.form [ Ui.onSubmit SubmitTyped ] [ Ui.text model.got ]


app =
    App.app { init = init, update = update, view = view, subscriptions = \_ -> Sub.none }
        |> App.withNotFound (\_ -> Ui.text "not found")


main =
    App.run app
"#,
    )
    .unwrap();
    let out = project::emit_example_source(&repo_root(), &dir);
    let _ = std::fs::remove_dir_all(&dir);
    let go = out.unwrap_or_else(|e| panic!("emit failed: {e}"));
    let at = go
        .find("Std_Ui_onSubmit[")
        .unwrap_or_else(|| panic!("the view calls Std_Ui_onSubmit:\n{go}"));
    let call = &go[at..go[at..].find('\n').map_or(go.len(), |i| at + i)];
    assert!(
        call.starts_with("Std_Ui_onSubmit[any](") && !call.starts_with("Std_Ui_onSubmit[func("),
        "onSubmit is instantiated at any, never at the handler's function type:\n{call}"
    );
    assert!(
        call.contains("func(_e1 any) any") || call.contains(" any) any {"),
        "the handler is the erased func(any) any adapter the runtime dispatches:\n{call}"
    );
}

/// The two modules shared by the field-read cases below: a view type that
/// carries `msg` only through an ADT, a record alias `Action msg`, and an
/// erased `group` (its body reads only `.label`, so it does not qualify).
const CONTROLS: &str = r#"module Controls exposing (Action, Target(..), View(..), group, render)

import Sky.Core.Prelude exposing (..)
import Sky.Core.List as List
import Sky.Core.String as String


type Target msg
    = Send msg
    | Go String


type View msg
    = Text String
    | Many (List (View msg))
    | On (Target msg)


type alias Action msg =
    { label : String
    , target : Target msg
    }


group : Int -> List (Action msg) -> View msg
group extra actions =
    Many (Text (String.fromInt extra) :: List.map (\a -> Text a.label) actions)


render : View msg -> String
render v =
    case v of
        Text s ->
            s

        Many vs ->
            String.join "," (List.map render vs)

        On _ ->
            "on"
"#;

/// A field read in a generic def has the type of the BASE'S instantiation.
/// `row : Facts msg -> View msg` qualifies (it reads every field), so its
/// base is `Main_Facts_R[T1]` and `f.actions` is `[]Action_R[T1]`. v0.34.0
/// typed that read with the record's variables erased (`[]Action_R[any]`),
/// so passing it to the erased `group` looked like no conversion, the B3
/// check let the body through, and `go build` failed (`cannot use
/// v_0.Actions (variable of type []Controls_Action_R[T1]) as
/// []Controls_Action_R[any]`). Found in a production app. With the read
/// typed at `T1` the widening is visible, B3 refuses it, and `row` is erased.
#[test]
fn a_field_read_has_the_base_instantiation_type() {
    let main = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.List as List
import Std.Log exposing (println)
import Controls as Controls exposing (View(..))


type alias Facts msg =
    { who : View msg
    , actions : List (Controls.Action msg)
    , line : String
    }


row : Facts msg -> View msg
row f =
    Many
        [ f.who
        , Text f.line
        , if List.isEmpty f.actions then
              Many []

          else
              Controls.group 1 f.actions
        ]


main =
    println (Controls.render (row { who = Text "w", actions = [ { label = "a", target = Controls.Go "/x" } ], line = "n" }))
"#;
    build_run(
        "field-read-inst",
        &[("Main.sky", main), ("Controls.sky", CONTROLS)],
        &["w,n,1,a"],
    );
}

/// The same rule for a record pattern: `{ who, actions, line }` binds
/// `actions := v_0.Actions`, which Go types `[]Action_R[T1]`.
#[test]
fn a_record_pattern_binds_at_the_base_instantiation_type() {
    let main = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.List as List
import Std.Log exposing (println)
import Controls as Controls exposing (View(..))


type alias Facts msg =
    { who : View msg
    , actions : List (Controls.Action msg)
    , line : String
    }


row : Facts msg -> View msg
row facts =
    case facts of
        { who, actions, line } ->
            Many
                [ who
                , Text line
                , if List.isEmpty actions then
                      Many []

                  else
                      Controls.group 2 actions
                ]


main =
    println (Controls.render (row { who = Text "w", actions = [ { label = "b", target = Controls.Go "/y" } ], line = "m" }))
"#;
    build_run(
        "record-pattern-inst",
        &[("Main.sky", main), ("Controls.sky", CONTROLS)],
        &["w,m,2,b"],
    );
}

/// The view helpers of the second production app's pattern, for a result
/// type `VIEW msg` (`Html msg` or `Element msg`). `buttons` reads only
/// `.label`, so it stays erased; `buttonsAll` and `button` read every field
/// of `Action msg`, so they may be generic. `PFX` is the qualifier of the
/// helpers' own module (empty in one module).
const VIEW_LIB_HTML: &str = r#"type Target msg
    = Send msg
    | Go String


type alias Action msg =
    { label : String
    , target : Target msg
    }


buttons : List (Action msg) -> Html msg
buttons actions =
    Html.div [] (List.map (\a -> Html.text a.label) actions)


buttonsAll : List (Action msg) -> Html msg
buttonsAll actions =
    Html.div [] (List.map button actions)


button : Action msg -> Html msg
button a =
    case a.target of
        Send m ->
            Html.button [ Events.onClick m ] [ Html.text a.label ]

        Go url ->
            Html.text (a.label ++ url)
"#;

const VIEW_LIB_UI: &str = r#"type Target msg
    = Send msg
    | Go String


type alias Action msg =
    { label : String
    , target : Target msg
    }


buttons : List (Action msg) -> Element msg
buttons actions =
    Ui.column [] (List.map (\a -> Ui.text a.label) actions)


buttonsAll : List (Action msg) -> Element msg
buttonsAll actions =
    Ui.column [] (List.map button actions)


button : Action msg -> Element msg
button a =
    case a.target of
        Send _ ->
            Ui.text a.label

        Go url ->
            Ui.text (a.label ++ url)
"#;

/// The app side: a page header (`h.actions` into the erased `buttons`), an
/// app shell (`s.header.actions` into `buttonsAll`) and an action-button
/// helper (`button` over `List.map`).
const VIEW_APP: &str = r#"type Msg
    = Clicked


type alias Header msg =
    { title : String
    , actions : List (PFXAction msg)
    }


type alias Shell msg =
    { header : Header msg
    , content : String
    }


pageHeader : Header msg -> VIEW msg
pageHeader h =
    WRAP
        [ TEXT h.title
        , if List.isEmpty h.actions then
              TEXT ""

          else
              PFXbuttons h.actions
        ]


appShell : Shell msg -> VIEW msg
appShell s =
    WRAP [ pageHeader s.header, TEXT s.content, PFXbuttonsAll s.header.actions ]


actionRow : Header msg -> VIEW msg
actionRow h =
    WRAP (List.map PFXbutton h.actions)


main =
    let
        header =
            { title = "T", actions = [ { label = "Save", target = PFXSend Clicked }, { label = "Docs", target = PFXGo "/d" } ] }

        out =
            RENDER (WRAP [ appShell { header = header, content = "C" }, actionRow header ])
    in
    println (if String.contains "Save" out && String.contains "/d" out then "ok" else out)
"#;

fn view_case(tag: &str, ui: bool, two_modules: bool) {
    let (lib, view, wrap, text, render, view_imports) = if ui {
        (
            VIEW_LIB_UI,
            "Element",
            "Ui.column []",
            "Ui.text",
            "Html.toString (Ui.layout [] (",
            "import Std.Html as Html\nimport Std.Ui as Ui exposing (Element)\n",
        )
    } else {
        (
            VIEW_LIB_HTML,
            "Html",
            "Html.div []",
            "Html.text",
            "Html.toString ((",
            "import Std.Html as Html exposing (Html)\nimport Std.Html.Events as Events\n",
        )
    };
    let pfx = if two_modules { "Act." } else { "" };
    let app = VIEW_APP
        .replace("PFX", pfx)
        .replace("VIEW", view)
        .replace("WRAP", wrap)
        .replace("TEXT", text)
        .replace("RENDER (", render)
        .replace("actionRow header ])", "actionRow header ]))");
    let head = "import Sky.Core.Prelude exposing (..)\nimport Sky.Core.List as List\nimport Sky.Core.String as String\nimport Std.Log exposing (println)\n";
    if two_modules {
        let lib_src = format!(
            "module Act exposing (Action, Target(..), buttons, buttonsAll, button)\n\n{head}{view_imports}\n\n{lib}"
        );
        let main =
            format!("module Main exposing (main)\n\n{head}{view_imports}import Act\n\n\n{app}");
        build_run(tag, &[("Main.sky", &main), ("Act.sky", &lib_src)], &["ok"]);
    } else {
        let main = format!("module Main exposing (main)\n\n{head}{view_imports}\n\n{lib}\n\n{app}");
        build_run(tag, &[("Main.sky", &main)], &["ok"]);
    }
}

/// A second production app hit the same v0.34.0 fault in three shapes (a
/// page header, an app shell and an action-button view helper), with the
/// result `Html msg` or `Element msg` (the `msg` in the result is what makes
/// the caller qualify as generic), in one module and across two, against an
/// erased callee and a callee that may be generic. Each must build and run.
#[test]
fn record_alias_actions_into_html_views_one_module() {
    view_case("views-html-one", false, false);
}

#[test]
fn record_alias_actions_into_html_views_two_modules() {
    view_case("views-html-two", false, true);
}

#[test]
fn record_alias_actions_into_ui_views_one_module() {
    view_case("views-ui-one", true, false);
}

#[test]
fn record_alias_actions_into_ui_views_two_modules() {
    view_case("views-ui-two", true, true);
}
