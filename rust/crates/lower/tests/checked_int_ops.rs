//! v0.32.6 P6: Int arithmetic is checked. `+`, `-`, `*` over two Go `int`
//! operands lower to the typed runtime helpers `rt.AddInt` / `rt.SubInt` /
//! `rt.MulInt`, and unary minus on an Int to `rt.NegInt`, never to Go's native
//! operator, which wraps silently past the 64-bit range. Float arithmetic and
//! comparisons are unchanged, and no narrowing is added (doc 14: the helpers
//! take and return `int`).

use base::FileId;
use hir::SourceDb;
use lower::ir::GoItem;

fn func_debug(src: &str, name: &str) -> String {
    let mut db = SourceDb::new();
    let mid = db.add_module("Main", syntax::parse(src, FileId(0)));
    let out = lower::lower_program(&db, mid);
    assert!(out.errors.is_empty(), "lowering errors: {:?}", out.errors);
    out.items
        .iter()
        .find_map(|it| match it {
            GoItem::Func(f) if f.name == name => Some(format!("{f:?}")),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{name} is emitted"))
}

const SRC: &str = "module Main exposing (main)\n\n\
                   step : Int -> Int -> Int\nstep a b =\n    (a + b) * (a - b) + -a\n\n\
                   half : Float -> Float -> Float\nhalf x y =\n    x * y + 0.5\n\n\
                   less : Int -> Int -> Bool\nless a b =\n    a < b\n\n\
                   overflow : Int\noverflow =\n    9223372036854775807 + 1\n\n\
                   main =\n    if less (step 1 2) 3 then\n        String.fromInt overflow\n    else\n        String.fromFloat (half 1.0 2.0)\n";

#[test]
fn int_arithmetic_uses_the_checked_helpers() {
    let f = func_debug(SRC, "Main_step");
    for helper in ["rt.AddInt", "rt.SubInt", "rt.MulInt", "rt.NegInt"] {
        assert!(f.contains(helper), "{helper} missing: {f}");
    }
    assert!(!f.contains("Binary(Add"), "a native Int `+` remains: {f}");
    assert!(!f.contains("Binary(Sub"), "a native Int `-` remains: {f}");
    assert!(!f.contains("Binary(Mul"), "a native Int `*` remains: {f}");
    assert!(!f.contains("Coerce"), "no narrowing: {f}");
}

#[test]
fn two_literals_are_not_folded_into_a_wrapped_constant() {
    // `9223372036854775807 + 1` stays a checked call: it fails when it runs,
    // it never becomes the constant -9223372036854775808, and Go accepts it.
    let mut db = SourceDb::new();
    let mid = db.add_module("Main", syntax::parse(SRC, FileId(0)));
    let out = lower::lower_program(&db, mid);
    let all = format!("{:?}", out.items);
    assert!(
        all.contains("rt.AddInt") && all.contains("IntLit(9223372036854775807)"),
        "{all}"
    );
    assert!(!all.contains("IntLit(-9223372036854775808)"), "{all}");
}

#[test]
fn float_arithmetic_and_int_comparison_are_unchanged() {
    let h = func_debug(SRC, "Main_half");
    assert!(!h.contains("AddInt") && !h.contains("MulInt"), "{h}");
    let l = func_debug(SRC, "Main_less");
    assert!(l.contains("Binary(Lt"), "{l}");
}
