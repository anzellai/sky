//! `sky check --security`: the source-level security analysis
//! (`project::security`) and its three output formats.
//!
//! * `text` (the default): one line per finding, `file:line:col`, then the
//!   flow.
//! * `json`: NDJSON in the shape of `--format json` (`json_out.rs`): one
//!   `diagnostic` line per finding with `"source": "sky-security"`, and a last
//!   `summary` line.
//! * `sarif`: one SARIF 2.1.0 log for GitHub code scanning
//!   (`github/codeql-action/upload-sarif`).
//!
//! It reads the type-checked program and runs no Go build, so it needs no Go
//! toolchain. Exit codes: 0 no finding, 1 one or more findings, 2 a usage error
//! or a program that cannot be analysed (it does not type-check).

use project::security::{self, catalogue, Finding, Loc, Report};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

pub const USAGE: &str =
    "usage: sky check --security [--format text|json|sarif] [--out <file>] [path]

Reads the type-checked program and reports flows of untrusted data (an HTTP
request, a value the page sends) to dangerous calls (SQL text, a command, a file
path, an outbound URL, raw HTML, a redirect, a dangerous Go package), a revealed
secret in a log, and secrets written in the source. No Go build runs.

  --format text    one line per finding (the default)
  --format json    NDJSON, the shape of `sky check --format json`
  --format sarif   SARIF 2.1.0 for GitHub code scanning
  --out <file>     write the report to <file> instead of stdout

Hide one finding with a comment on its line or the line above it:
  -- sky-security: ignore[sky/sql-injection] <the reason>

Exit codes: 0 no finding, 1 one or more findings, 2 a usage error or a program
that does not type-check. See docs/security/check-security.md.";

/// The most results a SARIF run carries. GitHub accepts 25,000 a run and
/// shows the first 5,000; the rest are counted in a notification.
pub const MAX_RESULTS: usize = 5000;

/// The SARIF schema URI.
pub const SARIF_SCHEMA: &str = "https://json.schemastore.org/sarif-2.1.0.json";

/// The fingerprint key in `partialFingerprints`.
pub const FINGERPRINT_KEY: &str = "skySecurity/v1";

#[derive(Debug, PartialEq, Eq)]
enum Format {
    Text,
    Json,
    Sarif,
}

struct Flags {
    format: Format,
    out: Option<String>,
    path: Option<String>,
}

fn parse(args: &[String]) -> Result<Flags, String> {
    let mut f = Flags {
        format: Format::Text,
        out: None,
        path: None,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut value = |name: &str| -> Result<String, String> {
            match inline.clone().or_else(|| it.next().cloned()) {
                Some(v) if !v.starts_with("--") => Ok(v),
                _ => Err(format!("{name} needs a value")),
            }
        };
        match flag {
            "--security" => {}
            "--format" => {
                f.format = match value("--format")?.as_str() {
                    "text" => Format::Text,
                    "json" => Format::Json,
                    "sarif" => Format::Sarif,
                    other => {
                        return Err(format!(
                            "--format {other}: expected `text`, `json` or `sarif`"
                        ))
                    }
                }
            }
            "--out" | "-o" => f.out = Some(value("--out")?),
            other if other.starts_with('-') => {
                return Err(format!("unknown flag `{other}` for `sky check --security`"))
            }
            _ => {
                if f.path.is_some() {
                    return Err("give one project path".into());
                }
                f.path = Some(a.clone());
            }
        }
    }
    Ok(f)
}

/// The project directory for `path` (a directory or a `.sky` file): the
/// nearest directory with a `sky.toml`.
fn project_dir(path: Option<&str>) -> Result<PathBuf, String> {
    let start = match path {
        Some(p) => PathBuf::from(p),
        None => std::env::current_dir().map_err(|e| e.to_string())?,
    };
    let start = start
        .canonicalize()
        .map_err(|e| format!("{}: {e}", start.display()))?;
    let mut dir = if start.is_file() {
        start.parent().map(Path::to_path_buf).unwrap_or(start)
    } else {
        start
    };
    loop {
        if dir.join("sky.toml").is_file() {
            return Ok(dir);
        }
        if !dir.pop() {
            return Err("no sky.toml here or above: run it in a Sky project".into());
        }
    }
}

/// `sky check --security …`.
pub fn cmd(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let flags = match parse(args) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("sky check --security: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let dir = match project_dir(flags.path.as_deref()) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("sky check --security: {e}");
            return ExitCode::from(2);
        }
    };
    let Some(repo_root) = project::assets_root_for(&dir) else {
        eprintln!("sky check --security: the compiler's stdlib could not be found or unpacked");
        return ExitCode::from(2);
    };
    let report = match security::analyse(&repo_root, &dir) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("sky check --security: {e}");
            return ExitCode::from(2);
        }
    };
    let base = source_root(&dir);
    let prefix = relative(&base, &dir);
    let body = match flags.format {
        Format::Text => render_text(&report),
        Format::Json => render_json(&report),
        Format::Sarif => {
            let mut s = serde_json::to_string_pretty(&sarif(&report, &prefix, &base))
                .expect("SARIF serialises");
            s.push('\n');
            s
        }
    };
    let written = match &flags.out {
        Some(p) => std::fs::write(p, body.as_bytes()).map_err(|e| format!("{p}: {e}")),
        None => std::io::stdout()
            .write_all(body.as_bytes())
            .map_err(|e| e.to_string()),
    };
    if let Err(e) = written {
        eprintln!("sky check --security: cannot write the report: {e}");
        return ExitCode::from(2);
    }
    if let Some(p) = &flags.out {
        eprintln!(
            "sky check --security: {} finding(s), {} suppressed, written to {p}",
            report.findings.len(),
            report.suppressed.len()
        );
    }
    if report.findings.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

// ── text ────────────────────────────────────────────────────────────────────

pub fn render_text(r: &Report) -> String {
    let mut out = String::new();
    for f in &r.findings {
        let rule = catalogue::rule(f.rule).expect("a known rule");
        out.push_str(&format!(
            "{}:{}:{}: {}[{}] {}\n",
            f.loc.file, f.loc.start.line, f.loc.start.col, rule.level, f.rule, f.message
        ));
        for s in &f.steps {
            out.push_str(&format!(
                "    {}:{}:{}: {}\n",
                s.loc.file, s.loc.start.line, s.loc.start.col, s.message
            ));
        }
        out.push_str(&format!("    fix: {}\n", rule.help));
    }
    for b in &r.bad_suppressions {
        out.push_str(&format!(
            "{}:{}:{}: warning: suppression comment: {}\n",
            b.loc.file, b.loc.start.line, b.loc.start.col, b.problem
        ));
    }
    out.push_str(&format!(
        "{} {} finding(s), {} suppressed ({} module(s), {} definition(s) analysed)\n",
        if r.findings.is_empty() { "✓" } else { "✗" },
        r.findings.len(),
        r.suppressed.len(),
        r.modules,
        r.definitions
    ));
    out
}

// ── json ────────────────────────────────────────────────────────────────────

fn range_json(l: &Loc) -> Value {
    // LSP-shaped, 0-based, as `--format json`.
    json!({
        "start": { "line": l.start.line - 1, "character": l.start.col - 1 },
        "end": { "line": l.end.line - 1, "character": l.end.col - 1 },
    })
}

pub fn render_json(r: &Report) -> String {
    let mut out = String::new();
    for f in &r.findings {
        let rule = catalogue::rule(f.rule).expect("a known rule");
        let related: Vec<Value> = f
            .steps
            .iter()
            .map(|s| json!({ "file": s.loc.file, "range": range_json(&s.loc), "message": s.message }))
            .collect();
        let line = json!({
            "schema": 1,
            "kind": "diagnostic",
            "file": f.loc.file,
            "range": range_json(&f.loc),
            "severity": rule.level,
            "code": f.rule,
            "message": f.message,
            "source": "sky-security",
            "relatedInformation": related,
            "suggestion": rule.help,
        });
        out.push_str(&line.to_string());
        out.push('\n');
    }
    for b in &r.bad_suppressions {
        let line = json!({
            "schema": 1,
            "kind": "diagnostic",
            "file": b.loc.file,
            "range": range_json(&b.loc),
            "severity": "warning",
            "code": null,
            "message": format!("suppression comment: {}", b.problem),
            "source": "sky-security",
        });
        out.push_str(&line.to_string());
        out.push('\n');
    }
    let summary = json!({
        "schema": 1,
        "kind": "summary",
        "command": "check --security",
        "ok": r.findings.is_empty(),
        "errors": r.findings.iter().filter(|f| catalogue::rule(f.rule).is_some_and(|x| x.level == "error")).count(),
        "warnings": r.findings.iter().filter(|f| catalogue::rule(f.rule).is_some_and(|x| x.level == "warning")).count(),
        "findings": r.findings.len(),
        "suppressed": r.suppressed.len(),
    });
    out.push_str(&summary.to_string());
    out.push('\n');
    out
}

// ── SARIF ───────────────────────────────────────────────────────────────────

/// The directory SARIF URIs are relative to: the root of the git checkout
/// that holds `dir` (GitHub resolves a result's path from the repository
/// root), else `dir` itself.
pub fn source_root(dir: &Path) -> PathBuf {
    let mut d = dir.to_path_buf();
    loop {
        if d.join(".git").exists() {
            return d;
        }
        if !d.pop() {
            return dir.to_path_buf();
        }
    }
}

fn relative(base: &Path, p: &Path) -> String {
    let r: Vec<String> = p
        .strip_prefix(base)
        .unwrap_or(p)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    r.join("/")
}

fn uri(prefix: &str, file: &str) -> String {
    let joined = if prefix.is_empty() {
        file.to_string()
    } else {
        format!("{prefix}/{file}")
    };
    // RFC 3986 path characters: escape what is not unreserved, `/`, or a
    // sub-delimiter that GitHub reads back literally.
    let mut out = String::new();
    for b in joined.bytes() {
        let c = b as char;
        if c.is_ascii_alphanumeric() || "-._~/!$&'()*+,;=:@".contains(c) {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn physical(prefix: &str, l: &Loc) -> Value {
    json!({
        "artifactLocation": { "uri": uri(prefix, &l.file), "uriBaseId": "%SRCROOT%" },
        "region": {
            "startLine": l.start.line,
            "startColumn": l.start.col,
            "endLine": l.end.line,
            "endColumn": l.end.col,
        }
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The stable fingerprint of a finding: the rule, the file, the definition,
/// the sink text, the source text and the occurrence number of that tuple. No
/// line number, so a finding keeps its alert when lines move.
pub fn fingerprint(f: &Finding, file_uri: &str, occurrence: usize) -> String {
    let mut h = project::sha256::Sha256::new();
    for part in [
        f.rule,
        file_uri,
        f.def.as_str(),
        f.sink_text.as_str(),
        f.source_text.as_str(),
        &occurrence.to_string(),
    ] {
        h.update(part.as_bytes());
        h.update(&[0]);
    }
    hex(&h.finish())
}

fn rule_json(r: &catalogue::Rule) -> Value {
    let anchor = r.id.replace('/', "-");
    json!({
        "id": r.id,
        "name": r.name,
        "shortDescription": { "text": r.short },
        "fullDescription": { "text": r.full },
        "help": {
            "text": r.help,
            "markdown": format!("{}\n\n**Fix.** {}\n\nSee [the rule]({}#{anchor}).", r.full, r.help, DOC_URL),
        },
        "helpUri": format!("{DOC_URL}#{anchor}"),
        "defaultConfiguration": { "level": r.level },
        "properties": {
            "tags": ["security", format!("external/cwe/cwe-{:03}", r.cwe)],
            "precision": r.precision,
            "problem.severity": r.level,
            "security-severity": r.security_severity,
        }
    })
}

const DOC_URL: &str = "https://github.com/anzellai/sky/blob/main/docs/security/check-security.md";

/// The SARIF 2.1.0 log of `r`. `prefix` is the project directory relative to
/// `base` (the URI base, `%SRCROOT%`).
pub fn sarif(r: &Report, prefix: &str, _base: &Path) -> Value {
    let rules: Vec<Value> = catalogue::RULES.iter().map(rule_json).collect();
    let mut seen: std::collections::HashMap<(String, String, String, String, String), usize> =
        std::collections::HashMap::new();
    let mut results = Vec::new();
    // The most severe first, so a capped log keeps them.
    let mut ordered: Vec<&Finding> = r.findings.iter().collect();
    let sev = |f: &Finding| -> f64 {
        catalogue::rule(f.rule)
            .and_then(|r| r.security_severity.parse().ok())
            .unwrap_or(0.0)
    };
    ordered.sort_by(|a, b| sev(b).total_cmp(&sev(a)));
    for f in ordered.into_iter().take(MAX_RESULTS) {
        let index = catalogue::RULES
            .iter()
            .position(|x| x.id == f.rule)
            .expect("a known rule");
        let file_uri = uri(prefix, &f.loc.file);
        let key = (
            f.rule.to_string(),
            file_uri.clone(),
            f.def.clone(),
            f.sink_text.clone(),
            f.source_text.clone(),
        );
        let n = seen.entry(key).or_insert(0);
        let occurrence = *n;
        *n += 1;
        let mut result = json!({
            "ruleId": f.rule,
            "ruleIndex": index,
            "level": catalogue::RULES[index].level,
            "message": { "text": f.message },
            "locations": [ { "physicalLocation": physical(prefix, &f.loc) } ],
            "partialFingerprints": { FINGERPRINT_KEY: fingerprint(f, &file_uri, occurrence) },
        });
        if f.steps.len() >= 2 {
            let locations: Vec<Value> = f
                .steps
                .iter()
                .take(100)
                .map(|s| {
                    json!({ "location": {
                        "physicalLocation": physical(prefix, &s.loc),
                        "message": { "text": s.message },
                    } })
                })
                .collect();
            result["codeFlows"] = json!([ { "threadFlows": [ { "locations": locations } ] } ]);
        }
        results.push(result);
    }
    let mut notes: Vec<Value> = r
        .bad_suppressions
        .iter()
        .map(|b| {
            json!({
                "level": "warning",
                "message": { "text": format!("Suppression comment: {}", b.problem) },
                "locations": [ { "physicalLocation": physical(prefix, &b.loc) } ],
            })
        })
        .collect();
    if r.findings.len() > MAX_RESULTS {
        notes.push(json!({
            "level": "warning",
            "message": { "text": format!(
                "{} findings; this log carries the first {MAX_RESULTS}. Run `sky check --security` for all of them.",
                r.findings.len()
            ) },
        }));
    }
    let category = if prefix.is_empty() {
        "sky-check-security/".to_string()
    } else {
        format!("sky-check-security/{prefix}/")
    };
    json!({
        "$schema": SARIF_SCHEMA,
        "version": "2.1.0",
        "runs": [ {
            "tool": { "driver": {
                "name": "sky check --security",
                "fullName": "Sky source security check",
                "version": env!("CARGO_PKG_VERSION"),
                "semanticVersion": env!("CARGO_PKG_VERSION"),
                "informationUri": "https://github.com/anzellai/sky",
                "rules": rules,
            } },
            "automationDetails": { "id": category },
            "columnKind": "utf16CodeUnits",
            "invocations": [ {
                "executionSuccessful": true,
                "toolExecutionNotifications": notes,
            } ],
            "results": results,
            "properties": {
                "suppressed": r.suppressed.len(),
                "modules": r.modules,
                "definitions": r.definitions,
            },
        } ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use project::security::{Pos, Step};

    fn finding(line: u32) -> Finding {
        let loc = Loc {
            file: "src/Main.sky".into(),
            start: Pos { line, col: 5 },
            end: Pos { line, col: 15 },
        };
        Finding {
            rule: catalogue::SQL_INJECTION,
            message: "m".into(),
            loc: loc.clone(),
            def: "Main.handle".into(),
            sink_text: "Db.execRaw".into(),
            source_text: "req".into(),
            steps: vec![
                Step {
                    loc: loc.clone(),
                    message: "a".into(),
                },
                Step {
                    loc,
                    message: "b".into(),
                },
            ],
        }
    }

    #[test]
    fn flags() {
        let v = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let f = parse(&v(&[
            "--security",
            "--format",
            "sarif",
            "--out=x.sarif",
            "app",
        ]))
        .unwrap();
        assert_eq!(f.format, Format::Sarif);
        assert_eq!(f.out.as_deref(), Some("x.sarif"));
        assert_eq!(f.path.as_deref(), Some("app"));
        assert!(parse(&v(&["--format", "xml"])).is_err());
        assert!(parse(&v(&["--out"])).is_err());
        assert!(parse(&v(&["--nope"])).is_err());
        assert!(parse(&v(&["a", "b"])).is_err());
    }

    #[test]
    fn fingerprint_ignores_lines_and_counts_repeats() {
        let a = finding(10);
        let b = finding(42);
        assert_eq!(fingerprint(&a, "u", 0), fingerprint(&b, "u", 0));
        assert_ne!(fingerprint(&a, "u", 0), fingerprint(&a, "u", 1));
        let r = Report {
            findings: vec![finding(10), finding(20)],
            ..Report::default()
        };
        let s = sarif(&r, "app", Path::new("/repo"));
        let fp =
            |i: usize| s["runs"][0]["results"][i]["partialFingerprints"][FINGERPRINT_KEY].clone();
        assert_ne!(
            fp(0),
            fp(1),
            "two equal flows in one definition differ by occurrence"
        );
        assert_eq!(
            s["runs"][0]["results"][0]["locations"][0]["physicalLocation"]["artifactLocation"]
                ["uri"],
            "app/src/Main.sky"
        );
        assert_eq!(
            s["runs"][0]["automationDetails"]["id"],
            "sky-check-security/app/"
        );
    }

    #[test]
    fn caps_results() {
        let r = Report {
            findings: (1..=MAX_RESULTS as u32 + 7).map(finding).collect(),
            ..Report::default()
        };
        let s = sarif(&r, "", Path::new("/repo"));
        assert_eq!(
            s["runs"][0]["results"].as_array().unwrap().len(),
            MAX_RESULTS
        );
        let notes = s["runs"][0]["invocations"][0]["toolExecutionNotifications"]
            .as_array()
            .unwrap();
        assert!(notes[0]["message"]["text"]
            .as_str()
            .unwrap()
            .contains("first 5000"));
    }

    #[test]
    fn uri_escapes() {
        assert_eq!(uri("my app", "src/Main.sky"), "my%20app/src/Main.sky");
        assert_eq!(uri("", "src/Ünï.sky"), "src/%C3%9Cn%C3%AF.sky");
    }
}
