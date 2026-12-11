//! The policy file of `sky audit --licences` (#400) and `sky audit --posture`
//! (#401): `sky audit --policy <file>`.
//!
//! The file is a small TOML document with two tables:
//!
//! ```toml
//! [licences]
//! allow = ["MIT", "Apache-2.0", "BSD-3-Clause"]  # replaces the default list
//! deny = ["AGPL-3.0-only"]                        # replaces the default list
//! unknown = ["example.com/internal/lib"]          # modules allowed with no licence
//!
//! [posture]
//! console_auth = "app"
//! session_store = "shared"
//! ```
//!
//! Only these forms are read: `[table]` headers, `key = "string"`,
//! `key = true|false` and `key = [ "a", "b" ]` (an array may span lines).
//! Anything else is an error that names the line, so a policy is never
//! applied half read. Without a file, the default policy applies.

use std::collections::BTreeMap;

/// One value of the policy file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Str(String),
    Bool(bool),
    List(Vec<String>),
}

/// The parsed file: table name to key/value pairs, in source order.
pub type Tables = BTreeMap<String, Vec<(String, Value)>>;

fn parse_string(s: &str) -> Option<(String, &str)> {
    let rest = s.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some((_, 'n')) => out.push('\n'),
                Some((_, 't')) => out.push('\t'),
                Some((_, c2)) => out.push(c2),
                None => return None,
            },
            '"' => return Some((out, &rest[i + 1..])),
            c => out.push(c),
        }
    }
    None
}

fn strip_comment(s: &str) -> &str {
    let mut in_str = false;
    let mut esc = false;
    for (i, c) in s.char_indices() {
        if in_str {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
        } else if c == '#' {
            return &s[..i];
        }
    }
    s
}

fn parse_list(body: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut rest = body.trim();
    while !rest.is_empty() {
        let (s, after) =
            parse_string(rest).ok_or_else(|| format!("`{rest}` is not a quoted string"))?;
        out.push(s);
        rest = after.trim_start();
        if let Some(r) = rest.strip_prefix(',') {
            rest = r.trim_start();
        } else if !rest.is_empty() {
            return Err(format!("expected `,` before `{rest}`"));
        }
    }
    Ok(out)
}

/// Read a policy file. `Err` names the line that is not understood.
pub fn parse(src: &str) -> Result<Tables, String> {
    let mut tables: Tables = BTreeMap::new();
    let mut current: Option<String> = None;
    let lines: Vec<&str> = src.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let n = i + 1;
        let line = strip_comment(lines[i]).trim();
        i += 1;
        if line.is_empty() {
            continue;
        }
        if let Some(h) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let h = h.trim().to_string();
            tables.entry(h.clone()).or_default();
            current = Some(h);
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(format!("line {n}: `{line}` is not `key = value`"));
        };
        let Some(table) = current.clone() else {
            return Err(format!("line {n}: `{line}` is outside a [table]"));
        };
        let key = k.trim().trim_matches('"').to_string();
        let mut v = v.trim().to_string();
        let value = if v.starts_with('[') {
            // An array may span lines.
            while !v.trim_end().ends_with(']') {
                let Some(next) = lines.get(i) else {
                    return Err(format!("line {n}: the array of `{key}` has no closing `]`"));
                };
                v.push(' ');
                v.push_str(strip_comment(next).trim());
                i += 1;
            }
            let inner = v.trim().trim_start_matches('[').trim_end_matches(']');
            Value::List(parse_list(inner).map_err(|e| format!("line {n}: `{key}`: {e}"))?)
        } else if v == "true" || v == "false" {
            Value::Bool(v == "true")
        } else if let Some((s, rest)) = parse_string(&v) {
            if !rest.trim().is_empty() {
                return Err(format!(
                    "line {n}: unexpected `{}` after the string",
                    rest.trim()
                ));
            }
            Value::Str(s)
        } else {
            return Err(format!(
                "line {n}: the value of `{key}` must be a string, true/false or a list of strings"
            ));
        };
        tables.entry(table).or_default().push((key, value));
    }
    Ok(tables)
}

/// Read `--policy <file>`. `Ok(None)` without the flag.
pub fn load(path: Option<&str>) -> Result<Option<Tables>, String> {
    let Some(p) = path else {
        return Ok(None);
    };
    let src = std::fs::read_to_string(p).map_err(|e| format!("--policy {p}: {e}"))?;
    parse(&src)
        .map(Some)
        .map_err(|e| format!("--policy {p}: {e}"))
}

/// Check that a table has only `known` keys; the error names the valid ones.
pub fn check_keys(tables: &Tables, table: &str, known: &[&str]) -> Result<(), String> {
    for (k, _) in tables.get(table).map(Vec::as_slice).unwrap_or(&[]) {
        if !known.contains(&k.as_str()) {
            return Err(format!(
                "[{table}] has no key `{k}`; the keys are: {}",
                known.join(", ")
            ));
        }
    }
    for t in tables.keys() {
        if t != "licences" && t != "posture" {
            return Err(format!(
                "the policy has no table [{t}]; the tables are [licences] and [posture]"
            ));
        }
    }
    Ok(())
}

/// The value of `table.key`, the last one written.
pub fn get<'a>(tables: &'a Tables, table: &str, key: &str) -> Option<&'a Value> {
    tables
        .get(table)?
        .iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_tables_strings_bools_and_lists() {
        let t = parse(
            "# a policy\n[licences]\nallow = [\"MIT\", # permissive\n  \"Apache-2.0\"]\nunknown = true\n\n[posture]\nconsole_auth = \"app\" # stricter\n",
        )
        .unwrap();
        assert_eq!(
            get(&t, "licences", "allow"),
            Some(&Value::List(vec!["MIT".into(), "Apache-2.0".into()]))
        );
        assert_eq!(get(&t, "licences", "unknown"), Some(&Value::Bool(true)));
        assert_eq!(
            get(&t, "posture", "console_auth"),
            Some(&Value::Str("app".into()))
        );
    }

    #[test]
    fn a_line_it_does_not_understand_is_an_error() {
        assert!(parse("[licences]\nallow = MIT\n")
            .unwrap_err()
            .contains("line 2"));
        assert!(parse("allow = [\"MIT\"]\n")
            .unwrap_err()
            .contains("outside a [table]"));
        assert!(parse("[licences]\nallow = [\"MIT\"\n").is_err());
        let t = parse("[licences]\nalow = []\n").unwrap();
        assert!(check_keys(&t, "licences", &["allow"])
            .unwrap_err()
            .contains("allow"));
        let t = parse("[licenses]\n").unwrap();
        assert!(check_keys(&t, "licences", &["allow"]).is_err());
    }
}
