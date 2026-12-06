//! Drive real lowering and codegen for two `Codec.auto` read-back defects.
//!
//! 1. A custom type's payload of an alias type (`Rect Count Item`, `type
//!    alias Count = Int`) lowered to Go `any`, because a variant's payload
//!    types were not expanded through aliases as a record alias's field types
//!    are. `Codec.auto` then could not read the variant back ("cannot decode
//!    kind interface (in the variant Rect)"), and every read of the payload
//!    paid a runtime narrowing. The payload now has the Go type of the alias
//!    body: through an alias of an alias, a parameterised alias, an alias of
//!    another module and an alias inside a List or a Maybe.
//! 2. A `Set a` field is `any` in Go, so its declared `sky:` tag now names the
//!    element (`rt.SkySet[int]`), on a record field and on a payload field.
//!    `Codec.auto` reads the Set back by it. The Go type stays `any`.
use base::FileId;
use codegen::emit_program;
use hir::SourceDb;

#[test]
fn alias_payloads_lower_to_the_alias_body_and_sets_name_their_element() {
    let mut db = SourceDb::new();
    db.add_module(
        "Types",
        syntax::parse(
            "module Types exposing (..)\n\ntype alias Count = Int\n\ntype alias Score = Count\n\ntype alias Pair a = ( a, a )\n",
            FileId(0),
        ),
    );
    let mid = db.add_module(
        "Main",
        syntax::parse(
            r#"module Main exposing (main)
import Types exposing (Count, Score)
import Types as T

type alias Local = Int

type alias Item = { name : String }

type alias Labels = List String

type Shape
    = Rect Count Item
    | Scored Score
    | Twin (T.Pair Local)
    | Many Labels (Maybe T.Count)
    | Tagged (Set Int)
    | Dot

type alias Model =
    { tags : Set String
    , nested : List (Set ( Int, String ))
    , shape : Shape
    }

area : Shape -> Int
area shape =
    case shape of
        Rect n _ -> n
        Scored s -> s
        Twin ( a, b ) -> a + b
        Many _ c -> Maybe.withDefault 0 c
        Tagged _ -> 1
        Dot -> 0

main : Model -> Int
main model = area model.shape
"#,
            FileId(1),
        ),
    );
    let out = lower::lower_program(&db, mid);
    assert!(out.errors.is_empty(), "{:?}", out.errors);
    let go = emit_program(&out.items, false);
    for decl in [
        "type Main_Shape_Rect_V struct { V0 int; V1 Main_Item_R }",
        "type Main_Shape_Scored_V struct { V0 int }",
        "type Main_Shape_Twin_V struct { V0 rt.T2[int, int] }",
        "type Main_Shape_Many_V struct { V0 []string; V1 rt.SkyMaybe[int] }",
        "type Main_Shape_Tagged_V struct { V0 any `sky:\"v0,rt.SkySet[int]\"` }",
        "Tags any `sky:\"tags,rt.SkySet[string]\"`",
        "Nested []any `sky:\"nested,[]rt.SkySet[rt.T2[int, string]]\"`",
    ] {
        assert!(go.contains(decl), "missing {decl} in:\n{go}");
    }
    // The typed constructor takes the payload's own Go type.
    assert!(
        go.contains("func Main_Shape_Rect(v0 int, v1 Main_Item_R) Main_Shape"),
        "{go}"
    );
    // A Set's element never reaches a Go type: only the declared tag holds it.
    assert!(!go.contains("rt.SkySet[int] "), "{go}");
    assert!(!go.contains("rt.SkySet[string]{"), "{go}");
}
