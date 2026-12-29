//! `sky/hardcoded-secret`: secrets written in the source.
//!
//! Two exact patterns, so the rule stays quiet:
//!
//! * A string literal made into a `Secret`: `Secret.fromString "…"`, directly
//!   or through a top-level `String` constant of the project. An empty literal
//!   does not count. (`[E2021]` reports a credential held as a `String`, which
//!   is a different fault: that value has no literal.)
//! * A literal with the exact shape of a well-known key or token: an AWS
//!   access key id, a GitHub token, a Slack token, a Stripe live key, a Google
//!   API key, or a PEM private key.
//!
//! The finding points at the literal. Its text is never printed.

use super::catalogue;
use super::engine::{flatten, walk};
use super::{Finding, Sources, Step};
use base::{DefId, ModuleId};
use hir::{Body, Expr, ExprId, Res};
use std::collections::BTreeSet;
use ty::TyDb;

pub(super) fn scan(db: &dyn TyDb, project: &[ModuleId], src: &Sources) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut seen: BTreeSet<(ModuleId, (u32, u32))> = BTreeSet::new();
    let mut defs = BTreeSet::new();
    for m in project {
        for td in &db.resolve(*m).top_defs {
            if !defs.insert(td.def) {
                continue;
            }
            let Some(body) = db.elaborated_body_of(*m, td.def) else {
                continue;
            };
            let body: &Body = &body;
            let Some(root) = body.root else { continue };
            let name = format!("{}.{}", db.module_name(*m), td.name.as_str());
            let mut sites = Vec::new();
            walk(body, root, &mut |e| sites.push(e));
            for e in sites {
                if let Expr::Str(s) = &body.exprs[e] {
                    if let Some(shape) = token_shape(s) {
                        let range = span(body, e);
                        if seen.insert((*m, range)) {
                            out.push(finding(
                                src,
                                *m,
                                range,
                                &name,
                                format!(
                                    "This literal has the shape of {shape}. A secret in the source \
                                     is readable by anyone who can read the repository."
                                ),
                                Vec::new(),
                            ));
                        }
                    }
                    continue;
                }
                let Some((head, args)) = flatten(body, e) else {
                    continue;
                };
                if !is_from_string(db, body, head) {
                    continue;
                }
                let Some(arg) = args.first() else { continue };
                if let Some((lm, lrange, ldef)) = literal_of(db, project, *m, body, *arg) {
                    if seen.insert((lm, lrange)) {
                        let call = span(body, head);
                        let steps = if lm == *m && lrange.0 >= call.0 && lrange.1 <= span(body, e).1
                        {
                            Vec::new()
                        } else {
                            vec![
                                Step {
                                    loc: src.loc(lm, lrange),
                                    message: "The literal is written here.".into(),
                                },
                                Step {
                                    loc: src.loc(*m, call),
                                    message: "It is made into a `Secret` here.".into(),
                                },
                            ]
                        };
                        out.push(finding(
                            src,
                            lm,
                            lrange,
                            &ldef.unwrap_or_else(|| name.clone()),
                            "A string literal is made into a `Secret` with `Secret.fromString`. \
                             A secret in the source is readable by anyone who can read the \
                             repository."
                                .into(),
                            steps,
                        ));
                    }
                }
            }
        }
    }
    out
}

fn span(body: &Body, e: ExprId) -> (u32, u32) {
    body.expr_span(e).map(|s| s.range).unwrap_or((0, 0))
}

fn finding(
    src: &Sources,
    m: ModuleId,
    range: (u32, u32),
    def: &str,
    message: String,
    steps: Vec<Step>,
) -> Finding {
    Finding {
        rule: catalogue::HARDCODED_SECRET,
        message,
        loc: src.loc(m, range),
        def: def.to_string(),
        // Hashed into the fingerprint only, never printed.
        sink_text: src.snippet(m, range),
        source_text: String::new(),
        steps,
    }
}

fn is_from_string(db: &dyn TyDb, body: &Body, head: ExprId) -> bool {
    let (fm, fname) = catalogue::SECRET_FROM_STRING;
    match &body.exprs[head] {
        Expr::Var(Res::Def(d)) => db
            .def_loc(*d)
            .is_some_and(|l| catalogue::same(db.module_name(l.module), l.name.as_str(), fm, fname)),
        Expr::Var(Res::Kernel { module, func }) => {
            catalogue::same(module.as_str(), func.as_str(), fm, fname)
        }
        _ => false,
    }
}

/// The non-empty literal `e` is: itself, or the body of a zero-parameter
/// project constant. Gives the module, range and `Module.def` of the literal.
fn literal_of(
    db: &dyn TyDb,
    project: &[ModuleId],
    m: ModuleId,
    body: &Body,
    e: ExprId,
) -> Option<(ModuleId, (u32, u32), Option<String>)> {
    match &body.exprs[e] {
        Expr::Str(s) if !s.is_empty() => Some((m, span(body, e), None)),
        Expr::Var(Res::Def(d)) => constant(db, project, *d),
        _ => None,
    }
}

fn constant(
    db: &dyn TyDb,
    project: &[ModuleId],
    d: DefId,
) -> Option<(ModuleId, (u32, u32), Option<String>)> {
    let loc = db.def_loc(d)?;
    if !project.contains(&loc.module) {
        return None;
    }
    let b = db.elaborated_body_of(loc.module, d)?;
    let b: &Body = &b;
    if !b.params.is_empty() {
        return None;
    }
    let root = b.root?;
    match &b.exprs[root] {
        Expr::Str(s) if !s.is_empty() => Some((
            loc.module,
            span(b, root),
            Some(format!(
                "{}.{}",
                db.module_name(loc.module),
                loc.name.as_str()
            )),
        )),
        _ => None,
    }
}

/// The well-known key shape `s` has, if any.
pub(crate) fn token_shape(s: &str) -> Option<&'static str> {
    let b = s.as_bytes();
    let upper_digit = |c: u8| c.is_ascii_uppercase() || c.is_ascii_digit();
    let alnum = |c: u8| c.is_ascii_alphanumeric();
    // Each pattern must start at a word boundary.
    let boundary = |i: usize| i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
    let run =
        |from: usize, ok: &dyn Fn(u8) -> bool| b[from..].iter().take_while(|c| ok(**c)).count();
    for i in 0..b.len() {
        if !s.is_char_boundary(i) || !boundary(i) {
            continue;
        }
        let rest = &s[i..];
        if (rest.starts_with("AKIA") || rest.starts_with("ASIA")) && run(i + 4, &upper_digit) == 16
        {
            return Some("an AWS access key id");
        }
        for p in ["ghp_", "gho_", "ghu_", "ghs_", "ghr_"] {
            if rest.starts_with(p) && run(i + p.len(), &alnum) >= 36 {
                return Some("a GitHub token");
            }
        }
        if rest.starts_with("github_pat_") && run(i + 11, &|c| alnum(c) || c == b'_') >= 22 {
            return Some("a GitHub token");
        }
        if rest.len() > 5
            && rest.starts_with("xox")
            && matches!(b[i + 3], b'b' | b'a' | b'p' | b'r' | b's')
            && b[i + 4] == b'-'
            && run(i + 5, &|c| alnum(c) || c == b'-') >= 10
        {
            return Some("a Slack token");
        }
        for p in ["sk_live_", "rk_live_"] {
            if rest.starts_with(p) && run(i + p.len(), &alnum) >= 16 {
                return Some("a Stripe live key");
            }
        }
        if rest.starts_with("AIza") && run(i + 4, &|c| alnum(c) || c == b'_' || c == b'-') == 35 {
            return Some("a Google API key");
        }
    }
    if s.contains("-----BEGIN ") && s.contains("PRIVATE KEY-----") {
        return Some("a PEM private key");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::token_shape;

    /// The shapes, built at run time so no key-shaped literal is in the
    /// source of this file.
    #[test]
    fn shapes() {
        let aws = format!("{}{}", "AKIA", "Q".repeat(16));
        assert_eq!(token_shape(&aws), Some("an AWS access key id"));
        assert_eq!(token_shape(&format!("{aws}Q")), None, "too long");
        assert_eq!(token_shape(&format!("x{aws}")), None, "no word boundary");
        let gh = format!("{}{}", "ghp_", "a1".repeat(18));
        assert_eq!(token_shape(&gh), Some("a GitHub token"));
        let slack = format!("{}{}", "xoxb-", "1234567890-abc");
        assert_eq!(token_shape(&slack), Some("a Slack token"));
        let stripe = format!("{}{}", "sk_live_", "z".repeat(24));
        assert_eq!(token_shape(&stripe), Some("a Stripe live key"));
        let google = format!("{}{}", "AIza", "x".repeat(35));
        assert_eq!(token_shape(&google), Some("a Google API key"));
        let pem = format!("-----BEGIN {}-----\nabc", "RSA PRIVATE KEY");
        assert_eq!(token_shape(&pem), Some("a PEM private key"));
        assert_eq!(
            token_shape(&format!("→ {aws} ←")),
            Some("an AWS access key id")
        );
        assert_eq!(token_shape("→ arrows → and ← text"), None);
        for clean in [
            "",
            "hello",
            "AKIA",
            "ghp_short",
            "sk_test_abcdefghijklmnopqrstuvwxyz",
            "-----BEGIN PUBLIC KEY-----",
        ] {
            assert_eq!(token_shape(clean), None, "{clean}");
        }
    }
}
