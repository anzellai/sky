//! Regression: a type variable applied to type arguments (`m a`) is refused
//! with `[E1019]`. Sky has no higher-kinded types. Before v0.34.5 the resolver
//! made `m a` a nameless constructor whose arguments the checker ignored, so
//! `f : m Int -> m String` with `f x = x` type-checked, and `f 5 + 1` with
//! `f : m a -> m b` ran.
//!
//! Each rejection has an accepted twin, so a resolver that refused every
//! applied type would fail the twin.

use base::FileId;
use hir::{resolve, ResolveResult, SourceDb};

fn resolve_main(src: &str) -> ResolveResult {
    let mut db = SourceDb::new();
    db.add_module("Main", syntax::parse(src, FileId(0)));
    resolve(&db, db.module_by_name("Main").expect("module registered"))
}

fn e1019(src: &str) -> Vec<String> {
    let src = format!(
        "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\n\n{src}\n\n\nmain =\n    1\n"
    );
    resolve_main(&src)
        .diagnostics
        .iter()
        .filter(|d| d.code.0 == "E1019")
        .map(|d| d.message.clone())
        .collect()
}

#[test]
fn a_type_variable_with_arguments_is_refused() {
    // One error for each applied type variable.
    for (src, count) in [
        ("f : m Int -> m String\nf x =\n    x", 2),
        ("f : m a -> m b\nf x =\n    x", 2),
        ("type alias Box m =\n    { value : m Int }", 1),
        ("type Wrap f\n    = Wrap (f String)", 1),
        ("g : (k a b) -> Int\ng _ =\n    0", 1),
    ] {
        let msgs = e1019(src);
        assert_eq!(msgs.len(), count, "{src}\n{msgs:#?}");
        assert!(msgs[0].contains("no higher-kinded types"), "{}", msgs[0]);
        assert!(
            msgs[0].contains("E1019-higher-kinded-type.md"),
            "{}",
            msgs[0]
        );
    }
}

#[test]
fn a_type_constructor_with_a_type_variable_argument_is_accepted() {
    for src in [
        "f : List Int -> List String\nf _ =\n    []",
        "f : Maybe a -> Maybe a\nf x =\n    x",
        "type alias Box a =\n    { value : List a }",
        "type Wrap a\n    = Wrap (Maybe a)",
        "g : a -> Int\ng _ =\n    0",
    ] {
        assert!(e1019(src).is_empty(), "{src}");
    }
}
