//! v0.35.0 (#456): `compare` returns Elm's `Order` and `List.sortWith` takes
//! an `Order` comparator. A pre-v0.35.0 Int comparator is an `[E2001]` whose
//! hint shows the one-line fix, and well-typed Order code checks clean.

use std::path::PathBuf;
use std::sync::OnceLock;

fn stdlib() -> &'static Vec<(String, syntax::Parse)> {
    static S: OnceLock<Vec<(String, syntax::Parse)>> = OnceLock::new();
    S.get_or_init(|| {
        let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        while !dir.join("sky-stdlib").is_dir() {
            assert!(dir.pop(), "no sky-stdlib ancestor");
        }
        ty::reject_corpus::load_stdlib(&dir)
    })
}

fn check(body: &str, import: &str) -> Vec<diagnostics::Diagnostic> {
    let src = format!(
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         {import}\n\n\n{body}\n"
    );
    let mut db = hir::SourceDb::new();
    for (n, p) in stdlib() {
        db.add_module(n, p.clone());
    }
    let m = db.add_module("Main", syntax::parse(&src, base::FileId(0)));
    ty::check_modules(&db, &[m])
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == diagnostics::Severity::Error)
        .collect()
}

const IMPORT: &str =
    "import Sky.Core.List as List\nimport Std.Decimal as Decimal\nimport Std.Money as Money";

fn order_hint(ds: &[diagnostics::Diagnostic]) -> Vec<String> {
    ds.iter()
        .filter(|d| d.code.0 == "E2001")
        .filter_map(|d| d.suggestion.clone())
        .filter(|h| {
            h.contains("since v0.35.0") && h.contains("v0.35.md#compare-and-listsortwith-use-order")
        })
        .collect()
}

#[test]
fn order_comparators_check_clean() {
    for body in [
        "main =\n    List.sortWith (\\a b -> compare a b) [ 2, 1 ]\n",
        "main =\n    List.sortWith (\\a b -> compare b.age a.age) [ { age = 1 } ]\n",
        "byLen : String -> String -> Order\nbyLen a b =\n    case compare (String.length a) (String.length b) of\n        EQ ->\n            compare a b\n\n        o ->\n            o\n\n\nmain =\n    List.sortWith byLen [ \"bb\", \"a\" ]\n",
        "main =\n    List.sortWith (\\a b -> Decimal.compare a b) [ Decimal.fromInt 2 ]\n",
        "main =\n    Money.compare (Money.fromMajor Money.USD 1) (Money.fromMajor Money.USD 2) == Ok LT\n",
    ] {
        let ds = check(body, IMPORT);
        assert!(ds.is_empty(), "{body}\n{ds:?}");
    }
}

#[test]
fn an_int_comparator_is_e2001_with_the_fix() {
    for body in [
        // A named Int comparator.
        "byAge : { a | age : Int } -> { a | age : Int } -> Int\nbyAge a b =\n    a.age - b.age\n\n\nmain =\n    List.sortWith byAge [ { age = 1 } ]\n",
        // An inline arithmetic comparator.
        "main =\n    List.sortWith (\\a b -> a - b) [ 2, 1 ]\n",
        // Code that read compare's Int.
        "main =\n    if compare 1 2 < 0 then\n        1\n\n    else\n        0\n",
        "main =\n    compare 1 2 == -1\n",
        // Decimal.compare and Money.compare.
        "main =\n    Decimal.compare (Decimal.fromInt 1) (Decimal.fromInt 2) == -1\n",
        "main =\n    Money.compare (Money.fromMajor Money.USD 1) (Money.fromMajor Money.USD 2) == Ok -1\n",
    ] {
        let ds = check(body, IMPORT);
        let hints = order_hint(&ds);
        assert!(!hints.is_empty(), "{body}\n{ds:?}");
        assert!(
            hints[0].contains("List.sortWith (\\a b -> compare a.age b.age) people"),
            "{}",
            hints[0]
        );
        assert!(hints[0].contains("if d < 0 then LT else if d > 0 then GT else EQ"), "{}", hints[0]);
    }
}

#[test]
fn an_unrelated_int_mismatch_on_a_user_order_type_gets_no_order_hint() {
    // A module with its own `Order` type and no call of the v0.35.0
    // comparators: the hint does not apply.
    let body = "type Order\n    = Placed Int\n\n\nbad : Order -> Int\nbad o =\n    o\n\n\nmain =\n    bad (Placed 1)\n";
    let ds = check(body, IMPORT);
    assert!(ds.iter().any(|d| d.code.0 == "E2001"), "{ds:?}");
    assert!(order_hint(&ds).is_empty(), "{ds:?}");
}
