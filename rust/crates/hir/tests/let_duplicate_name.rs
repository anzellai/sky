//! Regression (issue #563): one `let` block that defines a name twice is
//! refused with `[E1002]`, labelling the redefinition and the first
//! definition. Before the fix the second definition hid the first for the
//! whole block, so an earlier line silently read the later value.
//!
//! The rejections live in the reject corpus (`ty/tests/reject/corpus/
//! let_duplicate_name*.sky`). This file pins the label shape and the ACCEPTED
//! twins, so the rule cannot be satisfied by refusing every repeated name.

use base::FileId;
use hir::{resolve, ResolveResult, SourceDb};

fn resolve_main(src: &str) -> ResolveResult {
    let mut db = SourceDb::new();
    db.add_module("Main", syntax::parse(src, FileId(0)));
    resolve(&db, db.module_by_name("Main").expect("module registered"))
}

fn codes(r: &ResolveResult, code: &str) -> usize {
    r.diagnostics.iter().filter(|d| d.code.0 == code).count()
}

const HEAD: &str = "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\n";

fn with_body(body: &str) -> String {
    format!("{HEAD}f n =\n    let\n{body}    in\n        y\n\n\nmain =\n    f 1\n")
}

#[test]
fn let_duplicate_labels_both_definitions() {
    let src = with_body("        x = n + 1\n        y = x * 10\n        x = 100\n");
    let r = resolve_main(&src);
    let ds: Vec<_> = r
        .diagnostics
        .iter()
        .filter(|d| d.code.0 == "E1002")
        .collect();
    assert_eq!(ds.len(), 1, "{:?}", r.diagnostics);
    let d = ds[0];
    assert_eq!(d.message, "`x` is defined more than once in this `let`");
    assert_eq!(d.labels.len(), 2, "{d:?}");
    assert_eq!(d.labels[0].message, "defined again here");
    assert_eq!(d.labels[1].message, "first defined here");
    let at = |l: &diagnostics::Label| &src[l.span.range.0 as usize..l.span.range.1 as usize];
    assert_eq!(at(&d.labels[0]), "x");
    assert_eq!(at(&d.labels[1]), "x");
    assert!(d.labels[1].span.range.0 < d.labels[0].span.range.0);
}

#[test]
fn let_annotation_then_define_is_accepted() {
    let src = with_body("        x : Int\n        x = n + 1\n        y = x * 10\n");
    let r = resolve_main(&src);
    assert_eq!(codes(&r, "E1002"), 0, "{:?}", r.diagnostics);
}

#[test]
fn let_inner_shadow_is_accepted() {
    let src = with_body(
        "        x = n + 1\n        y =\n            let\n                x = 2\n            in\n                x * 10\n",
    );
    let r = resolve_main(&src);
    assert_eq!(codes(&r, "E1002"), 0, "{:?}", r.diagnostics);
}

#[test]
fn let_destructure_names_distinct_from_lines_is_accepted() {
    let src = with_body("        ( a, b ) = ( n, n )\n        y = a + b\n");
    let r = resolve_main(&src);
    assert_eq!(codes(&r, "E1002"), 0, "{:?}", r.diagnostics);
    assert_eq!(codes(&r, "E1003"), 0, "{:?}", r.diagnostics);
}

#[test]
fn let_destructure_then_define_is_refused_at_the_name() {
    let src = with_body("        ( a, b ) = ( n, n )\n        y = a + b\n        a = 0\n");
    let r = resolve_main(&src);
    let d = r
        .diagnostics
        .iter()
        .find(|d| d.code.0 == "E1002")
        .unwrap_or_else(|| panic!("no [E1002]: {:?}", r.diagnostics));
    let first = &d.labels[1];
    assert_eq!(
        &src[first.span.range.0 as usize..first.span.range.1 as usize],
        "a"
    );
}

#[test]
fn let_destructure_binding_a_name_twice_is_e1003_only() {
    let src = with_body("        ( y, y ) = ( n, n )\n");
    let r = resolve_main(&src);
    assert_eq!(codes(&r, "E1003"), 1, "{:?}", r.diagnostics);
    assert_eq!(codes(&r, "E1002"), 0, "{:?}", r.diagnostics);
}

/// A later bind line may rebind a name (`n <- m` then `n <- Just (n + 1)`):
/// its pattern is visible only below it, so it reads the way it runs. A later
/// `=` line after a bind line of the same name is still refused.
#[test]
fn let_rebind_by_a_later_bind_line_is_accepted() {
    let ok = resolve_main(&with_body(
        "        y <- Just n\n        y <- Just (y + 1)\n",
    ));
    assert_eq!(codes(&ok, "E1002"), 0, "{:?}", ok.diagnostics);
    let bad = resolve_main(&with_body("        y <- Just n\n        y = 5\n"));
    assert_eq!(codes(&bad, "E1002"), 1, "{:?}", bad.diagnostics);
}
