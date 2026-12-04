//! **`[E2018]` — `==` / `/=` on a type that has no safe equality.**
//!
//! Equality is `a -> a -> Bool` with no bound, so HM accepts it at every type.
//! Three kinds of operand make it wrong:
//!
//! * **A function.** Two functions have no equality Sky can compute. The Go
//!   runtime compares them by reference (or not at all), so the answer says
//!   nothing about what the functions do.
//! * **A `Secret`** (`Sky.Core.Secret`) and the `Std.Crypto` key types
//!   (`Sign.SecretKey`, `Kx.SecretKey`). An ordinary comparison stops at the
//!   first byte that differs, so its time tells an attacker how much of a
//!   guess was right. Compare secret bytes with `Crypto.constantTimeEqual`
//!   (`Secret.reveal` on both sides), and a MAC with `Crypto.hmacSha256Verify`.
//!
//! The check runs after solving, on each `==` / `/=` operand's type, and looks
//! inside tuples, records and type arguments (`Maybe Secret`, `List (a -> b)`).
//! A type variable is not refused (fail-open, like `[E2010]` and `[E2011]`): a
//! polymorphic helper `same a b = a == b` is accepted, and so is its call with
//! a `Secret`. A custom type is not opened, so a union that holds a function in
//! a constructor is not seen here.

use crate::Ty;
use base::Span;
use hir::{Body, Expr};

/// One refused comparison.
#[derive(Clone, Debug)]
pub struct EqFinding {
    pub def_name: String,
    pub span: Option<Span>,
    /// `==` or `/=`.
    pub op: String,
    pub what: Unsafe,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unsafe {
    Function,
    /// The type's printed name (`Secret`, `Sign.SecretKey`, `Kx.SecretKey`).
    Secret(String),
}

#[derive(Default)]
pub struct EqScan {
    pub found: Vec<EqFinding>,
}

/// The secret type `name` names, as the message prints it.
fn secret_name(name: &str) -> Option<String> {
    let base = crate::nominal::base(name);
    let module = name.strip_suffix(base).map(|m| m.trim_end_matches('.'));
    let module_ok = |homes: &[&str]| match module {
        None | Some("") => true,
        Some(m) => homes.contains(&m),
    };
    match base {
        "Secret" if module_ok(&["Sky.Core.Secret", "Secret"]) => Some("Secret".into()),
        "SecretKey" => match module {
            Some("Std.Crypto.Sign") | Some("Sign") => Some("Sign.SecretKey".into()),
            Some("Std.Crypto.Kx") | Some("Kx") => Some("Kx.SecretKey".into()),
            Some("Std.Crypto.Kx.Hybrid") | Some("Hybrid") => Some("Hybrid.SecretKey".into()),
            None | Some("") => Some("SecretKey".into()),
            Some(_) => None,
        },
        _ => None,
    }
}

/// The first part of `t` that has no safe equality.
fn unsafe_part(t: &Ty) -> Option<Unsafe> {
    base::ensure_stack(|| match t {
        Ty::Fun(..) => Some(Unsafe::Function),
        Ty::App(n, args) => {
            if let Some(s) = secret_name(n.as_str()) {
                return Some(Unsafe::Secret(s));
            }
            args.iter().find_map(unsafe_part)
        }
        Ty::Tuple(xs) => xs.iter().find_map(unsafe_part),
        Ty::Record(fields, _) => fields.iter().find_map(|(_, t)| unsafe_part(t)),
        Ty::Var(_) | Ty::Error | Ty::Unit => None,
    })
}

/// Collect the refused comparisons of one body.
pub fn scan_body(
    body: &Body,
    expr_ty: &crate::tytable::ExprTypes<'_>,
    def_name: &str,
    out: &mut EqScan,
) {
    for (eid, expr) in body.exprs.iter() {
        let Expr::Binop { op, lhs, rhs, .. } = expr else {
            continue;
        };
        if op.as_str() != "==" && op.as_str() != "/=" {
            continue;
        }
        let what = [*lhs, *rhs]
            .iter()
            .filter_map(|e| expr_ty.get(e))
            .find_map(|t| unsafe_part(&t));
        if let Some(what) = what {
            out.found.push(EqFinding {
                def_name: def_name.to_string(),
                span: body.expr_span(eid),
                op: op.as_str().to_string(),
                what,
            });
        }
    }
}

pub fn message(f: &EqFinding) -> String {
    match &f.what {
        Unsafe::Function => format!(
            "`{}` compares two functions. Sky cannot tell whether two functions are \
             equal: the answer would depend on how the program was compiled, not on \
             what the functions do. Compare the data the functions are built from \
             instead. See docs/errors/E2018-unsafe-equality.md",
            f.op
        ),
        Unsafe::Secret(name) => format!(
            "`{}` compares a `{name}`. An ordinary comparison stops at the first byte \
             that differs, so the time it takes tells an attacker how much of a guess \
             is right. Compare the bytes in constant time with \
             `Crypto.constantTimeEqual (Secret.reveal a) (Secret.reveal b)`, or check a \
             MAC with `Crypto.hmacSha256Verify key message mac`. See \
             docs/errors/E2018-unsafe-equality.md",
            f.op
        ),
    }
}

pub fn suggestion() -> String {
    "Compare secret bytes with `Crypto.constantTimeEqual`, a MAC with \
     `Crypto.hmacSha256Verify`, and never compare functions."
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_names() {
        assert_eq!(secret_name("Secret").as_deref(), Some("Secret"));
        assert_eq!(
            secret_name("Sky.Core.Secret.Secret").as_deref(),
            Some("Secret")
        );
        assert_eq!(
            secret_name("Std.Crypto.Sign.SecretKey").as_deref(),
            Some("Sign.SecretKey")
        );
        assert_eq!(
            secret_name("Std.Crypto.Kx.SecretKey").as_deref(),
            Some("Kx.SecretKey")
        );
        assert_eq!(
            secret_name("Std.Crypto.Kx.Hybrid.SecretKey").as_deref(),
            Some("Hybrid.SecretKey")
        );
        assert_eq!(secret_name("Main.Secret"), None);
        assert_eq!(secret_name("Main.SecretKey"), None);
        assert_eq!(secret_name("String"), None);
    }

    #[test]
    fn looks_inside_structure() {
        let f = Ty::Fun(
            Box::new(Ty::app("Int", vec![])),
            Box::new(Ty::app("Int", vec![])),
        );
        assert_eq!(unsafe_part(&f), Some(Unsafe::Function));
        let m = Ty::app("Maybe", vec![Ty::app("Secret", vec![])]);
        assert_eq!(unsafe_part(&m), Some(Unsafe::Secret("Secret".into())));
        assert_eq!(
            unsafe_part(&Ty::app("List", vec![Ty::app("Int", vec![])])),
            None
        );
        assert_eq!(unsafe_part(&Ty::var("a")), None);
    }
}
