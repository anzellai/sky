//! `[W1019]` (a WARNING in v0.34.5, the error `[E1019]` from v0.35.0): a type
//! variable applied to type arguments, as in `f : m Int -> m String`.
//!
//! Sky has no higher-kinded types. The checker ignores the arguments of an
//! applied type variable, so `m Int -> m String` means `m -> m`: `f` takes any
//! value and gives it back at the same type. A program with such an annotation
//! that compiles runs as if the arguments were not written; it does not fail at
//! run time and does not produce a value of the wrong type (a use of the result
//! at the written type, `List String` from `f [ 1 ]`, is a type error). The
//! annotation says something the checker does not check, which is why it
//! warns, and why v0.35.0 refuses it.
//!
//! The rule, on the syntax of the project's own modules (never the stdlib or a
//! dependency): every type application whose head is a type variable, in an
//! annotation, a type alias or a constructor payload. Each warns once, at its
//! own range.

use syntax::ast::{self, AstNode};
use syntax::{SyntaxKind, SyntaxNode};

/// The doc page the warning links.
const DOC: &str = "See docs/errors/E1019-higher-kinded-type.md";

/// One finding: the type as written (`m Int`), the variable, and where.
pub(crate) struct Finding {
    pub shown: String,
    pub var: String,
    pub range: (u32, u32),
}

impl Finding {
    pub(crate) fn message(&self) -> String {
        format!(
            "[W1019] `{shown}` applies the type variable `{var}` to type arguments, which Sky \
             does not support (no higher-kinded types). Today the arguments are ignored: \
             `{var}` stands for a whole type, so `m Int -> m String` means `m -> m`. In v0.35.0 \
             this is the error [E1019]. Write the concrete type (`List Int`, `Maybe a`). {DOC}",
            shown = self.shown,
            var = self.var,
        )
    }
}

/// The findings for each of `modules` (index-aligned with the input).
pub(crate) fn lint(modules: &[SyntaxNode]) -> Vec<Vec<Finding>> {
    modules
        .iter()
        .map(|root| {
            root.descendants()
                .filter(|n| n.kind() == SyntaxKind::TypeApp)
                .filter_map(|app| {
                    let head = app.children().find(|c| ast::Type::can_cast(c.kind()))?;
                    if head.kind() != SyntaxKind::TypeVar {
                        return None;
                    }
                    let var = head.text().to_string().trim().to_string();
                    let shown = app
                        .text()
                        .to_string()
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    let r = app.text_range();
                    Some(Finding {
                        shown,
                        var,
                        range: (r.start().into(), r.end().into()),
                    })
                })
                .collect()
        })
        .collect()
}
