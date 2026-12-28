//! Suppression comments.
//!
//! ```text
//! -- sky-security: ignore[sky/sql-injection] the table name comes from a fixed list
//! ```
//!
//! The comment hides a finding of the named rule (or rules, comma separated)
//! whose primary location starts on the same line (a comment at the end of
//! the line) or on the next line (a comment on its own line). The reason is
//! required. A comment with no reason, with an unknown rule id, or that hides
//! nothing does not count, and the report lists it.

use super::catalogue;
use super::{BadSuppression, Finding, Loc, Pos, Sources};
use base::ModuleId;
use std::collections::BTreeMap;

pub(super) const MARKER: &str = "sky-security:";

#[derive(Clone, Debug)]
struct Mark {
    rules: Vec<String>,
    reason: String,
    /// The comment is the whole line, so it covers the next line.
    own_line: bool,
    loc: Loc,
    used: bool,
}

#[derive(Default)]
pub(super) struct Marks {
    /// By file, then by the 1-based line of the comment.
    by_line: BTreeMap<String, BTreeMap<u32, Mark>>,
    pub(super) bad: Vec<BadSuppression>,
}

pub(super) fn read(project: &[ModuleId], src: &Sources) -> Marks {
    let mut marks = Marks::default();
    for m in project {
        let file = src.file(*m);
        for (i, line) in src.text(*m).lines().enumerate() {
            let Some(c) = comment_start(line) else {
                continue;
            };
            let comment = line[c + 2..].trim_start();
            let Some(rest) = comment.strip_prefix(MARKER) else {
                continue;
            };
            let n = i as u32 + 1;
            let col = line[..c].encode_utf16().count() as u32 + 1;
            let loc = Loc {
                file: file.clone(),
                start: Pos { line: n, col },
                end: Pos {
                    line: n,
                    col: line.encode_utf16().count() as u32 + 1,
                },
            };
            match parse(rest.trim()) {
                Ok((rules, reason)) => {
                    marks.by_line.entry(file.clone()).or_default().insert(
                        n,
                        Mark {
                            rules,
                            reason,
                            own_line: line[..c].trim().is_empty(),
                            loc,
                            used: false,
                        },
                    );
                }
                Err(problem) => marks.bad.push(BadSuppression { loc, problem }),
            }
        }
    }
    marks
}

/// The byte offset of the `--` that starts a line comment, outside a string
/// or char literal. A `--` inside `"--flag"` is text, not a comment.
fn comment_start(line: &str) -> Option<usize> {
    let b = line.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < b.len() {
        match (quote, b[i]) {
            (Some(_), b'\\') => i += 1,
            (Some(q), c) if c == q => quote = None,
            (None, b'"') | (None, b'\'') => quote = Some(b[i]),
            (None, b'-') if b.get(i + 1) == Some(&b'-') => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

/// `ignore[rule, rule] reason` → the rules and the reason.
fn parse(s: &str) -> Result<(Vec<String>, String), String> {
    let Some(rest) = s.strip_prefix("ignore[") else {
        return Err(format!(
            "write `-- {MARKER} ignore[<rule-id>] <reason>`; this comment does not hide anything"
        ));
    };
    let Some(close) = rest.find(']') else {
        return Err("the rule list has no closing `]`".into());
    };
    let rules: Vec<String> = rest[..close]
        .split(',')
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty())
        .collect();
    if rules.is_empty() {
        return Err("name the rule to ignore, for example `ignore[sky/sql-injection]`".into());
    }
    for r in &rules {
        if catalogue::rule(r).is_none() {
            let ids: Vec<&str> = catalogue::RULES.iter().map(|r| r.id).collect();
            return Err(format!(
                "`{r}` is not a rule id (the ids: {})",
                ids.join(", ")
            ));
        }
    }
    let reason = rest[close + 1..].trim().to_string();
    if reason.is_empty() {
        return Err("a suppression needs a reason after the rule list".into());
    }
    Ok((rules, reason))
}

impl Marks {
    /// The reason of the comment that hides `f`, if one does. It marks the
    /// comment as used.
    pub(super) fn reason_for(&mut self, f: &Finding) -> Option<String> {
        let lines = self.by_line.get_mut(&f.loc.file)?;
        let line = f.loc.start.line;
        let mut take = |n: u32, need_own_line: bool| -> Option<String> {
            let m = lines.get_mut(&n)?;
            if (need_own_line && !m.own_line) || !m.rules.iter().any(|r| r == f.rule) {
                return None;
            }
            m.used = true;
            Some(m.reason.clone())
        };
        take(line, false).or_else(|| line.checked_sub(1).and_then(|p| take(p, true)))
    }

    /// The valid comments that hid nothing.
    pub(super) fn unused(&self) -> Vec<BadSuppression> {
        self.by_line
            .values()
            .flat_map(|l| l.values())
            .filter(|m| !m.used)
            .map(|m| BadSuppression {
                loc: m.loc.clone(),
                problem: format!(
                    "this comment hides no finding of {} on its line or the next one",
                    m.rules.join(", ")
                ),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{comment_start, parse};

    #[test]
    fn comments_outside_strings() {
        assert_eq!(comment_start("x -- c"), Some(2));
        assert_eq!(
            comment_start(r#"f "-- sky-security: ignore[sky/xss] x""#),
            None
        );
        assert_eq!(comment_start(r#"f "--flag" -- real"#), Some(11));
        assert_eq!(comment_start(r#"f "a\"--b" x"#), None);
        assert_eq!(comment_start("no comment"), None);
    }

    #[test]
    fn parses() {
        assert_eq!(
            parse("ignore[sky/xss] the HTML is a fixed template").unwrap(),
            (
                vec!["sky/xss".to_string()],
                "the HTML is a fixed template".to_string()
            )
        );
        assert_eq!(
            parse("ignore[sky/xss, sky/open-redirect] reason")
                .unwrap()
                .0
                .len(),
            2
        );
        assert!(parse("ignore[sky/xss]").unwrap_err().contains("reason"));
        assert!(parse("ignore[sky/nope] why")
            .unwrap_err()
            .contains("not a rule id"));
        assert!(parse("ignore[] why").is_err());
        assert!(parse("off").is_err());
    }
}
