//! v0.35.0 (#456): Elm's `Order` (`LT | EQ | GT`) and `compare` are Prelude
//! names, in scope with no import, and the clash rule for a second `LT` /
//! `EQ` / `GT`: a local declaration wins silently, an imported one used bare is
//! `[E1017]`, two `exposing (..)` imports are `[E1012]`. Also `[E1019]`: a type
//! variable applied to type arguments is an error (a warning in v0.34.5).

use base::FileId;
use hir::{resolve, ResolveResult, SourceDb};
use std::path::{Path, PathBuf};

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).expect("read sky-stdlib").flatten() {
        let p = e.path();
        if p.is_dir() {
            collect(&p, out);
        } else if p.extension().is_some_and(|x| x == "sky") {
            out.push(p);
        }
    }
}

/// The real stdlib plus the given modules, resolved at `Main`.
fn resolve_main(modules: &[(&str, &str)]) -> ResolveResult {
    let db = stdlib_db(modules);
    resolve(&db, db.module_by_name("Main").expect("Main registered"))
}

/// The real stdlib plus the given modules.
fn stdlib_db(modules: &[(&str, &str)]) -> SourceDb {
    let mut root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    while !root.join("sky-stdlib").is_dir() {
        assert!(root.pop(), "no sky-stdlib ancestor");
    }
    let mut files = Vec::new();
    collect(&root.join("sky-stdlib"), &mut files);
    let mut db = SourceDb::new();
    for f in files {
        let src = std::fs::read_to_string(&f).expect("read stdlib file");
        let parse = syntax::parse(&src, FileId(0));
        let name = parse
            .tree()
            .module_header()
            .and_then(|h| h.name())
            .map(|n| n.text())
            .expect("stdlib module header");
        db.add_module(&name, parse);
    }
    for (name, src) in modules {
        db.add_module(name, syntax::parse(src, FileId(0)));
    }
    db
}

fn codes(r: &ResolveResult, code: &str) -> Vec<String> {
    r.diagnostics
        .iter()
        .filter(|d| d.code.0 == code)
        .map(|d| d.message.clone())
        .collect()
}

const SORT: &str = "module Main exposing (main)\n\n\
                    import Sky.Core.List as List\n\n\n\
                    main =\n    List.sortWith (\\a b -> compare a b) [ 2, 1 ]\n";

#[test]
fn order_and_compare_need_no_import() {
    let src = "module Main exposing (main)\n\n\n\
               flip : Order -> Order\nflip o =\n    case o of\n        LT ->\n            GT\n\n        EQ ->\n            EQ\n\n        GT ->\n            LT\n\n\n\
               main =\n    flip (compare 1 2)\n";
    let r = resolve_main(&[("Main", src)]);
    assert!(r.diagnostics.is_empty(), "{:?}", r.diagnostics);
    let r = resolve_main(&[("Main", SORT)]);
    assert!(r.diagnostics.is_empty(), "{:?}", r.diagnostics);
}

#[test]
fn a_prelude_import_restates_order_and_is_not_ambiguous() {
    let src = "module Main exposing (main)\n\n\
               import Sky.Core.Prelude exposing (..)\n\
               import Sky.Core.Basics exposing (..)\n\n\n\
               main =\n    case compare 1 2 of\n        LT ->\n            1\n\n        _ ->\n            0\n";
    let r = resolve_main(&[("Main", src)]);
    assert!(r.diagnostics.is_empty(), "{:?}", r.diagnostics);
}

#[test]
fn a_local_lt_eq_gt_wins_silently() {
    let src = "module Main exposing (main)\n\n\n\
               type Rank\n    = LT\n    | EQ\n    | GT\n\n\n\
               main =\n    case LT of\n        LT ->\n            1\n\n        EQ ->\n            2\n\n        GT ->\n            3\n";
    let r = resolve_main(&[("Main", src)]);
    assert!(r.diagnostics.is_empty(), "{:?}", r.diagnostics);
}

const RANKS: &str = "module Ranks exposing (Rank(..))\n\n\n\
                     type Rank\n    = LT\n    | EQ\n    | GT\n";

#[test]
fn an_imported_lt_used_bare_is_e1017_and_qualified_is_fine() {
    let bare = "module Main exposing (main)\n\n\
                import Ranks as R exposing (Rank(..))\n\n\n\
                main =\n    LT\n";
    let r = resolve_main(&[("Ranks", RANKS), ("Main", bare)]);
    let msgs = codes(&r, "E1017");
    assert_eq!(msgs.len(), 1, "{:?}", r.diagnostics);
    assert!(msgs[0].contains("`Ranks`"), "{}", msgs[0]);
    assert!(msgs[0].contains("`Sky.Core.Basics`"), "{}", msgs[0]);
    assert!(msgs[0].contains("`R.LT`"), "{}", msgs[0]);
    // With `Sky.Core.Basics` imported under an alias, the hint names it.
    let aliased = "module Main exposing (main)\n\n\
                   import Ranks as R exposing (Rank(..))\n\
                   import Sky.Core.Basics as B\n\n\n\
                   main =\n    LT\n";
    let r = resolve_main(&[("Ranks", RANKS), ("Main", aliased)]);
    let msgs = codes(&r, "E1017");
    assert_eq!(msgs.len(), 1, "{:?}", r.diagnostics);
    assert!(msgs[0].contains("`B.LT`"), "{}", msgs[0]);
    let qualified = "module Main exposing (main)\n\n\
                     import Ranks as R exposing (Rank(..))\n\n\n\
                     main =\n    R.LT\n";
    let r = resolve_main(&[("Ranks", RANKS), ("Main", qualified)]);
    assert!(r.diagnostics.is_empty(), "{:?}", r.diagnostics);
    // An import whose LT is never written bare stays legal.
    let unused = "module Main exposing (main)\n\n\
                  import Ranks as R exposing (Rank(..))\n\n\n\
                  main =\n    compare 1 2\n";
    let r = resolve_main(&[("Ranks", RANKS), ("Main", unused)]);
    assert!(r.diagnostics.is_empty(), "{:?}", r.diagnostics);
}

#[test]
fn two_open_imports_of_lt_are_e1012() {
    let other = "module Other exposing (Grade(..))\n\n\n\
                 type Grade\n    = LT\n    | GT\n";
    let src = "module Main exposing (main)\n\n\
               import Ranks exposing (..)\n\
               import Other exposing (..)\n\n\n\
               main =\n    LT\n";
    let r = resolve_main(&[("Ranks", RANKS), ("Other", other), ("Main", src)]);
    assert_eq!(codes(&r, "E1012").len(), 1, "{:?}", r.diagnostics);
}

#[test]
fn a_type_variable_with_arguments_is_e1019() {
    for (body, count) in [
        ("conv : m Int -> m String\nconv x =\n    x\n", 2),
        ("same : m a -> m b\nsame x =\n    x\n", 2),
        ("type alias Box m =\n    { value : m Int }\n", 1),
        ("type Wrap f\n    = Wrap (f String)\n", 1),
        ("g : (k a b) -> Int\ng _ =\n    0\n", 1),
    ] {
        let src = format!("module Main exposing (main)\n\n\n{body}\n\nmain =\n    1\n");
        let r = resolve_main(&[("Main", &src)]);
        let msgs = codes(&r, "E1019");
        assert_eq!(msgs.len(), count, "{body}\n{:?}", r.diagnostics);
        for m in &msgs {
            assert!(m.contains("no higher-kinded types"), "{m}");
            assert!(m.contains("`m -> m`"), "{m}");
            assert!(m.contains("E1019-higher-kinded-type.md"), "{m}");
        }
    }
    // An ordinary annotation is fine.
    let src = "module Main exposing (main)\n\n\n\
               f : List a -> Maybe (List a)\nf x =\n    Just x\n\n\nmain =\n    1\n";
    let r = resolve_main(&[("Main", src)]);
    assert!(codes(&r, "E1019").is_empty(), "{:?}", r.diagnostics);
}

#[test]
fn the_stdlib_has_no_type_variable_with_arguments() {
    let db = stdlib_db(&[]);
    let ids: Vec<_> = db.module_ids().collect();
    assert!(ids.len() > 50, "the stdlib was not loaded");
    for m in ids {
        let r = resolve(&db, m);
        assert!(
            codes(&r, "E1019").is_empty(),
            "{}: {:?}",
            db.module_name(m),
            codes(&r, "E1019")
        );
    }
}
