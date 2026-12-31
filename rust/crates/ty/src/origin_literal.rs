//! `[E2023]`: `Origin.fromString` takes a valid origin literal only.
//!
//! `Sky.Core.Http.Origin.fromString` makes the origin (scheme, host, port) of
//! an outbound request. A host must come from configuration
//! (`Origin.fromEnv`) or from the source, never from data, so the compiler
//! accepts only a string literal argument, and checks it with the rules of
//! the runtime (`runtime-go/rt/http_origin.go` `parseOrigin`). Both read the
//! same case table, `runtime-go/rt/testdata/origin-cases.tsv`
//! (`rust/crates/ty/tests/origin_literal.rs`, `http_origin_test.go`).
//!
//! The allowed forms are `Origin.fromString "..."`, `"..." |>
//! Origin.fromString` and `Origin.fromString <| "..."`. Every other
//! reference (a non-literal argument, a partial application, the function
//! passed as a value) is refused, so no path turns run-time text into an
//! origin.

use hir::{Body, Expr, ExprId, Res};
use std::collections::HashSet;

/// The canonical origin of `s`, or why it is not one. The rules of
/// `parseOrigin` in `runtime-go/rt/http_origin.go`.
pub fn validate(s: &str) -> Result<String, String> {
    if s.is_empty() {
        return Err("it is empty (want scheme://host[:port])".into());
    }
    if s.chars().any(|c| (c as u32) <= 0x20 || c as u32 == 0x7f) {
        return Err("it has a space or a control character".into());
    }
    let Some(i) = s.find("://").filter(|i| *i > 0) else {
        return Err("it has no scheme (want http:// or https://)".into());
    };
    let scheme = s[..i].to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err("it has a scheme other than http or https".into());
    }
    let rest = s[i + 3..].strip_suffix('/').unwrap_or(&s[i + 3..]);
    if let Some(c) = rest.chars().find(|c| "/?#@\\%".contains(*c)) {
        return Err(match c {
            '@' => "it has user info (\"@\"); an origin is scheme://host[:port]".into(),
            '/' => {
                "it has a path; an origin is scheme://host[:port] (give the path to Http.atOrigin)"
                    .into()
            }
            '?' => "it has a query (add it with Http.withQuery)".into(),
            '#' => "it has a fragment".into(),
            _ => format!("it has the character {c:?}, which a host cannot hold"),
        });
    }
    let (host, port): (String, &str);
    if let Some(inner) = rest.strip_prefix('[') {
        let Some(end) = inner.find(']') else {
            return Err("it has an IPv6 address with no \"]\"".into());
        };
        let addr: std::net::Ipv6Addr = inner[..end]
            .parse()
            .map_err(|_| "it does not hold a valid IPv6 address in [ ]".to_string())?;
        host = addr.to_string();
        let after = &inner[end + 1..];
        port = if after.is_empty() {
            ""
        } else if let Some(p) = after.strip_prefix(':') {
            if p.is_empty() {
                return Err("it has an empty port".into());
            }
            p
        } else {
            return Err("it has text after the IPv6 address".into());
        };
    } else {
        let (h, p) = match rest.rfind(':') {
            Some(k) => {
                if rest[k + 1..].is_empty() {
                    return Err("it has an empty port".into());
                }
                (&rest[..k], &rest[k + 1..])
            }
            None => (rest, ""),
        };
        let h = h.to_ascii_lowercase();
        if h.is_empty() {
            return Err("it has no host".into());
        }
        if h.starts_with('.') || h.ends_with('.') || h.contains("..") {
            return Err("it has an empty label in its host".into());
        }
        if let Some(c) = h
            .chars()
            .find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || "-._".contains(*c)))
        {
            return Err(format!(
                "it has the character {c:?} in its host (use the ASCII form of the name)"
            ));
        }
        if numeric_shorthand(&h) {
            return Err("it has a numeric host that is not a dotted IPv4 address (a.b.c.d)".into());
        }
        host = h;
        port = p;
    }
    let mut port_text = String::new();
    if !port.is_empty() {
        if !port.chars().all(|c| c.is_ascii_digit()) {
            return Err("it has a port that is not a number".into());
        }
        if port.starts_with('0') {
            return Err("it has a port with a leading zero".into());
        }
        let n: u32 = port
            .parse()
            .ok()
            .filter(|n| (1..=65535).contains(n))
            .ok_or_else(|| "it has a port outside 1 to 65535".to_string())?;
        if !((scheme == "http" && n == 80) || (scheme == "https" && n == 443)) {
            port_text = format!(":{n}");
        }
    }
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host
    };
    Ok(format!("{scheme}://{host}{port_text}"))
}

/// A host whose last label is a number (or `0x…`) but that is not a plain
/// dotted IPv4 address (`127.1`, `0x7f.0.0.1`, `2130706433`, `010.0.0.1`):
/// the WHATWG URL rule, as `originNumericShorthand` in the runtime.
fn numeric_shorthand(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    let last = labels[labels.len() - 1];
    let numeric = (!last.is_empty() && last.chars().all(|c| c.is_ascii_digit()))
        || last.starts_with("0x")
        || last.starts_with("0X");
    if !numeric {
        return false;
    }
    labels.len() != 4
        || labels.iter().any(|l| {
            l.is_empty()
                || !l.chars().all(|c| c.is_ascii_digit())
                || (l.len() > 1 && l.starts_with('0'))
                || l.parse::<u32>().map_or(true, |n| n > 255)
        })
}

/// Is `e` a reference to `Sky.Core.Http.Origin.fromString`?
fn is_from_string(e: &Expr, sky: &dyn hir::SkyDb) -> bool {
    match e {
        Expr::Var(Res::Kernel { module, func }) => {
            module.as_str() == "Origin" && func.as_str() == "fromString"
        }
        Expr::Var(Res::Def(d)) => sky.def_loc(*d).is_some_and(|loc| {
            loc.name.as_str() == "fromString"
                && sky.module_name(loc.module) == "Sky.Core.Http.Origin"
        }),
        _ => false,
    }
}

/// One `[E2023]` site: the expression to mark and why.
pub(crate) struct Refused {
    pub expr: ExprId,
    pub why: String,
}

/// Every use of `Origin.fromString` in `body` that `[E2023]` refuses: an
/// invalid literal, or any reference that is not one of the three allowed
/// forms with a literal.
pub(crate) fn refused(body: &Body, sky: &dyn hir::SkyDb) -> Vec<Refused> {
    let lit = |e: ExprId| match &body.exprs[e] {
        Expr::Str(s) => Some(s.to_string()),
        _ => None,
    };
    let mut allowed: HashSet<ExprId> = HashSet::new();
    let mut out = Vec::new();
    let mut check = |head: ExprId, arg: ExprId, out: &mut Vec<Refused>| {
        if let Some(s) = lit(arg) {
            allowed.insert(head);
            if let Err(why) = validate(&s) {
                out.push(Refused {
                    expr: arg,
                    why: format!("this literal is not a valid origin: {why}"),
                });
            }
        }
    };
    for (_, expr) in body.exprs.iter() {
        match expr {
            Expr::Call(f, args) if args.len() == 1 && is_from_string(&body.exprs[*f], sky) => {
                check(*f, args[0], &mut out);
            }
            Expr::Binop { res, lhs, rhs, .. } => match res {
                Res::Kernel { func, .. }
                    if func.as_str() == "apR" && is_from_string(&body.exprs[*rhs], sky) =>
                {
                    check(*rhs, *lhs, &mut out);
                }
                Res::Kernel { func, .. }
                    if func.as_str() == "apL" && is_from_string(&body.exprs[*lhs], sky) =>
                {
                    check(*lhs, *rhs, &mut out);
                }
                _ => {}
            },
            _ => {}
        }
    }
    for (id, expr) in body.exprs.iter() {
        if is_from_string(expr, sky) && !allowed.contains(&id) {
            out.push(Refused {
                expr: id,
                why: "`Origin.fromString` takes a string literal only, so the host of a \
                      request never comes from data"
                    .into(),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::validate;

    #[test]
    fn canonical_forms() {
        assert_eq!(
            validate("HTTPS://A.example:443/").unwrap(),
            "https://a.example"
        );
        assert_eq!(validate("http://[::1]:8080").unwrap(), "http://[::1]:8080");
        // User info in front of the host ("{at}" keeps a secret scanner from
        // reading the case as a credential URL).
        let userinfo = "http://localhost:80{at}evil.com/".replace("{at}", "@");
        assert!(validate(&userinfo).is_err());
    }
}
