//! The oracle's own fixtures: small programs whose answer is stated here by
//! hand, from the runtime's contract (AGENTS.md: checked Int arithmetic is
//! NumericOverflow, Float `/` by zero is DivisionByZero, integer `//` and `%`
//! by zero are 0, `modBy` takes the divisor's sign). Each one is checked
//! three ways: the stated answer, the oracle, and the compiled Go.
//!
//! Fixture `add` is the falsifier's target (`FLIP_ADD_IN_EMITTED_GO`): it is
//! always built alone, and its `+` is a checked `rt.AddInt` in the Go.

use super::eval::Failure;
use super::Verdict;

pub enum Expect {
    Value(&'static str),
    Fails(Failure),
}

impl Expect {
    pub fn verdict(&self) -> Verdict {
        match self {
            Expect::Value(s) => Verdict::Value((*s).to_string()),
            Expect::Fails(f) => Verdict::Fails(*f),
        }
    }
}

pub struct Fixture {
    pub name: &'static str,
    pub decls: &'static str,
    pub check: &'static str,
    pub expect: Expect,
}

/// Shared declarations: Int bounds and helpers the lowerer cannot fold.
const COMMON: &str = "big : Int\nbig =\n    9223372036854775807\n\n\nminInt : Int\nminInt =\n    (0 - big) - 1\n\n\naddTwo : Int -> Int -> Int\naddTwo a b =\n    a + b\n\n\nseven : Int\nseven =\n    7\n\n\nzero : Float\nzero =\n    0.0\n";

pub fn module_source(module: &str, f: &Fixture) -> String {
    format!(
        "module {module} exposing (checkValue)\n\nimport Sky.Core.Prelude exposing (..)\n\n\n{COMMON}\n\n{}\n\n\ncheckValue : String\ncheckValue =\n    {}\n",
        f.decls, f.check
    )
}

pub static FIXTURES: &[Fixture] = &[
    Fixture {
        name: "add",
        decls: "",
        check: "String.fromInt (addTwo 40 2)",
        expect: Expect::Value("42"),
    },
    Fixture {
        name: "add-overflow",
        decls: "",
        check: "String.fromInt (addTwo big 1)",
        expect: Expect::Fails(Failure::NumericOverflow),
    },
    Fixture {
        name: "sub-overflow",
        decls: "",
        check: "String.fromInt (minInt - seven)",
        expect: Expect::Fails(Failure::NumericOverflow),
    },
    Fixture {
        name: "mul-overflow",
        decls: "",
        check: "String.fromInt (big * seven)",
        expect: Expect::Fails(Failure::NumericOverflow),
    },
    Fixture {
        name: "negate-overflow",
        decls: "neg : Int -> Int\nneg x =\n    -x",
        check: "String.fromInt (neg minInt)",
        expect: Expect::Fails(Failure::NumericOverflow),
    },
    Fixture {
        name: "min-int",
        decls: "neg : Int -> Int\nneg x =\n    -x",
        check: "String.fromInt minInt ++ \",\" ++ String.fromInt (neg big)",
        expect: Expect::Value("-9223372036854775808,-9223372036854775807"),
    },
    Fixture {
        name: "total-division",
        decls: "",
        check: "String.join \",\" (List.map String.fromInt [ seven // 0, (0 - seven) // 2, seven % 0, (0 - seven) % 2, minInt % (0 - 1) ])",
        expect: Expect::Value("0,-3,0,-1,0"),
    },
    Fixture {
        name: "div-min-by-minus-one",
        decls: "",
        check: "String.fromInt (minInt // (0 - 1))",
        expect: Expect::Fails(Failure::NumericOverflow),
    },
    Fixture {
        name: "mod-by-signs",
        decls: "",
        check: "String.join \",\" (List.map String.fromInt [ modBy 3 (0 - seven), modBy (0 - 3) seven, modBy 0 5, modBy (0 - 3) 1, modBy (0 - 1) minInt ])",
        expect: Expect::Value("2,-2,0,-2,0"),
    },
    Fixture {
        name: "pow",
        decls: "two : Int\ntwo =\n    2",
        check: "String.fromInt (two ^ 62)",
        expect: Expect::Value("4611686018427387904"),
    },
    Fixture {
        name: "pow-overflow",
        decls: "two : Int\ntwo =\n    2",
        check: "String.fromInt (two ^ 63)",
        expect: Expect::Fails(Failure::NumericOverflow),
    },
    Fixture {
        name: "float-divide-by-zero",
        decls: "",
        check: "if 1.0 / zero > 0.0 then \"positive\" else \"negative\"",
        expect: Expect::Fails(Failure::DivisionByZero),
    },
    Fixture {
        name: "float-arithmetic",
        decls: "",
        check: "if (1.5 * 4.0) - 0.5 == 5.5 && 3.0 / 2.0 > 1.0 then \"yes\" else \"no\"",
        expect: Expect::Value("yes"),
    },
    Fixture {
        name: "range-overflow",
        decls: "",
        check: "String.fromInt (List.length (List.range minInt big))",
        expect: Expect::Fails(Failure::NumericOverflow),
    },
    Fixture {
        name: "fold-overflow",
        decls: "",
        check: "String.fromInt (List.foldl (\\x acc -> x * acc) 1 (List.range 1 25))",
        expect: Expect::Fails(Failure::NumericOverflow),
    },
    Fixture {
        name: "folds",
        decls: "",
        check: "String.fromInt (List.foldl (\\x acc -> x + acc) 0 (List.range 1 100)) ++ \"/\" ++ List.foldr (\\x acc -> String.fromInt x ++ acc) \"\" [ 1, 2, 3 ]",
        expect: Expect::Value("5050/123"),
    },
    Fixture {
        name: "strings",
        decls: "",
        check: "String.join \"|\" [ String.left (0 - 1) \"abc\", String.right 2 \"h\u{e9}llo\", String.dropLeft 10 \"abc\", String.fromInt (String.length \"h\u{e9}llo\"), String.reverse \"h\u{e9}llo\", String.dropRight 1 \"abc\", String.repeat 3 \"ab\", String.repeat (0 - 2) \"ab\" ]",
        expect: Expect::Value("|lo||5|oll\u{e9}h|ab|ababab|"),
    },
    Fixture {
        name: "let-mutual-recursion",
        decls: "",
        check: "let\n        isEven n =\n            if n == 0 then\n                True\n\n            else\n                isOdd (n - 1)\n\n        isOdd n =\n            if n == 0 then\n                False\n\n            else\n                isEven (n - 1)\n    in\n    if isEven 10 && isOdd 7 then\n        \"even-odd\"\n\n    else\n        \"wrong\"",
        expect: Expect::Value("even-odd"),
    },
    Fixture {
        name: "adt-and-records",
        decls: "type Shape\n    = Circle Int\n    | Rect Int Int\n\n\narea : Shape -> Int\narea s =\n    case s of\n        Circle r ->\n            3 * r * r\n\n        Rect w h ->\n            w * h\n\n\nbump : { a : Int, b : String } -> { a : Int, b : String }\nbump r =\n    { r | a = r.a + 1 }",
        check: "String.join \",\" (List.map (\\s -> String.fromInt (area s)) [ Circle 2, Rect 3 4 ]) ++ \";\" ++ String.fromInt ((bump { a = 1, b = \"x\" }).a) ++ (bump { a = 1, b = \"x\" }).b",
        expect: Expect::Value("12,12;2x"),
    },
    Fixture {
        name: "maybe-result",
        decls: "",
        check: "String.fromInt (Maybe.withDefault 0 (Maybe.map (\\x -> x * 2) (List.head [ 21 ]))) ++ \",\" ++ String.fromInt (Result.withDefault 7 (Err \"no\")) ++ \",\" ++ String.fromInt (Maybe.withDefault 9 (List.head []))",
        expect: Expect::Value("42,7,9"),
    },
    Fixture {
        name: "non-tail-recursion",
        decls: "sumTo : Int -> Int\nsumTo n =\n    if n == 0 then\n        0\n\n    else\n        n + sumTo (n - 1)",
        check: "String.fromInt (sumTo 1000)",
        expect: Expect::Value("500500"),
    },
    Fixture {
        name: "pipes-and-composition",
        decls: "",
        check: "String.fromInt ([ 1, 2, 3 ] |> List.map (\\x -> x * 10) |> List.foldl (\\x acc -> x + acc) 0) ++ \",\" ++ String.fromInt ((List.reverse >> List.length) [ 4, 5 ]) ++ \",\" ++ String.fromInt (List.length <| List.filter (\\x -> modBy 2 x == 0) (List.range 1 9))",
        expect: Expect::Value("60,2,4"),
    },
    Fixture {
        name: "tuples-and-patterns",
        decls: "swap : ( Int, String ) -> ( String, Int )\nswap ( a, b ) =\n    ( b, a )\n\n\nfirstTwo : List Int -> Int\nfirstTwo xs =\n    case xs of\n        a :: b :: _ ->\n            a + b\n\n        [ a ] ->\n            a\n\n        [] ->\n            0",
        check: "fst (swap ( 1, \"one\" )) ++ String.fromInt (firstTwo [ 3, 4, 5 ]) ++ String.fromInt (firstTwo [ 9 ]) ++ String.fromInt (firstTwo [])",
        expect: Expect::Value("one790"),
    },
];
