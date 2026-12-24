//! Operator sections `(op)` (#453): a binary operator alone in parentheses is
//! one `OpSectionExpr` node, for every operator Sky has, and the forms around
//! it (`(-x)`, `(a + b)`, `()`) keep their own nodes.

use base::FileId;
use syntax::ast::{AstNode, Expr};
use syntax::{parse, SyntaxKind};

fn sections(src: &str) -> Vec<String> {
    let parse = parse(src, FileId(0));
    assert_eq!(parse.reprint(), src, "round-trip must be byte-exact");
    assert!(
        parse.errors().is_empty(),
        "must parse clean: {:?}",
        parse
            .errors()
            .iter()
            .map(|d| &d.message)
            .collect::<Vec<_>>()
    );
    parse
        .syntax()
        .descendants()
        .filter(|n| n.kind() == SyntaxKind::OpSectionExpr)
        .map(|n| match Expr::cast(n) {
            Some(Expr::OpSection(s)) => s.op().map(|t| t.text().to_string()).unwrap_or_default(),
            _ => panic!("an OpSectionExpr must cast to Expr::OpSection"),
        })
        .collect()
}

#[test]
fn every_binary_operator_parses_as_a_section() {
    for op in [
        "::", "+", "-", "*", "/", "//", "^", "++", "==", "/=", "<", ">", "<=", ">=", "&&", "||",
        "|>", "<|", ">>", "<<", "%",
    ] {
        let src = format!("module M exposing (f)\n\n\nf =\n    ({op})\n");
        assert_eq!(sections(&src), vec![op.to_string()], "({op})");
    }
}

#[test]
fn a_section_is_an_argument_like_any_value() {
    let src = "module M exposing (f)\n\n\nf =\n    List.map2 (::) [ 1 ] [ [ 2 ] ] ++ List.foldl (+) 0 [ 1 ]\n";
    assert_eq!(sections(src), vec!["::".to_string(), "+".to_string()]);
}

#[test]
fn negation_and_parenthesised_expressions_are_not_sections() {
    let src = "module M exposing (f)\n\n\nf =\n    ( (-x), (a + b), () )\n";
    assert!(sections(src).is_empty());
}
