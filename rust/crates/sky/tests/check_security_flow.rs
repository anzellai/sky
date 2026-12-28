//! `sky check --security` end to end, through the real binary, on the
//! fixture projects in `tests/security-fixtures/`:
//!
//! * `vulnerable` fires every rule once; `expected.txt` lists each finding
//!   as `file:line:col rule`. One more flow is hidden by a suppression
//!   comment with a reason.
//! * `clean` does the same jobs the safe way and has no finding.
//!
//! The SARIF log is validated against the SARIF 2.1.0 schema
//! (`tests/fixtures/schemas/sarif-schema-2.1.0.json`) and checked for what
//! GitHub code scanning reads: relative URIs from the repository root, the
//! rule properties, fingerprints and the category.
//!
//! The fixtures sit under `tests/security-fixtures/`, the path the gitleaks
//! allowlist names for planted test data.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const SKY: &str = env!("CARGO_BIN_EXE_sky");

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/security-fixtures")
        .join(name)
}

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() {
            return dir;
        }
        assert!(dir.pop(), "could not locate repo root");
    }
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sky-security-e2e-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn sky(args: &[&str], cwd: &Path) -> Output {
    Command::new(SKY)
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run sky")
}

/// `(file, line, col, rule)` from `expected.txt`.
fn expected() -> Vec<(String, u64, u64, String)> {
    let text = std::fs::read_to_string(fixture("vulnerable/expected.txt")).unwrap();
    let mut v: Vec<_> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let (at, rule) = l.split_once(' ').expect("`file:line:col rule`");
            let mut p = at.rsplitn(3, ':');
            let col = p.next().unwrap().parse().unwrap();
            let line = p.next().unwrap().parse().unwrap();
            let file = p.next().unwrap().to_string();
            (file, line, col, rule.to_string())
        })
        .collect();
    v.sort();
    v
}

fn validate(doc: &Value) -> Result<(), String> {
    let schema: Value = serde_json::from_str(
        &std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/schemas/sarif-schema-2.1.0.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let url = "https://docs.oasis-open.org/sarif/sarif/v2.1.0/errata01/os/schemas/sarif-schema-2.1.0.json";
    let mut schemas = boon::Schemas::new();
    let mut c = boon::Compiler::new();
    c.add_resource(url, schema).map_err(|e| e.to_string())?;
    let idx = c.compile(url, &mut schemas).map_err(|e| format!("{e:#}"))?;
    schemas.validate(doc, idx).map_err(|e| format!("{e:#}"))
}

/// Run the SARIF mode on `project`, and read the log back.
fn sarif_of(project: &Path) -> (Output, Value) {
    let out_dir = scratch("sarif");
    let out = out_dir.join("sky.sarif");
    let o = sky(
        &[
            "check",
            "--security",
            "--format",
            "sarif",
            "--out",
            out.to_str().unwrap(),
            project.to_str().unwrap(),
        ],
        &repo_root(),
    );
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(&out).unwrap_or_else(|e| {
        panic!(
            "no SARIF written: {e}\nstderr: {}",
            String::from_utf8_lossy(&o.stderr)
        )
    }))
    .expect("SARIF is JSON");
    let _ = std::fs::remove_dir_all(&out_dir);
    (o, doc)
}

/// The fixture's path from the repository root, as SARIF URIs start.
fn prefix(name: &str) -> String {
    fixture(name)
        .strip_prefix(repo_root())
        .unwrap()
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

#[test]
fn text_mode_reports_every_expected_finding() {
    let o = sky(&["check", "--security"], &fixture("vulnerable"));
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert_eq!(o.status.code(), Some(1), "findings exit 1\n{stdout}");
    let mut got: Vec<(String, u64, u64, String)> = stdout
        .lines()
        .filter(|l| l.starts_with("src/"))
        .map(|l| {
            let mut parts = l.splitn(4, ':');
            let file = parts.next().unwrap().to_string();
            let line = parts.next().unwrap().parse().unwrap();
            let col = parts.next().unwrap().parse().unwrap();
            let rest = parts.next().unwrap();
            let rule = rest
                .split_once('[')
                .and_then(|(_, r)| r.split_once(']'))
                .map(|(r, _)| r.to_string())
                .unwrap();
            (file, line, col, rule)
        })
        .collect();
    got.sort();
    assert_eq!(got, expected(), "\n{stdout}");
    assert!(stdout.contains("1 suppressed"), "{stdout}");
    // Every rule of the catalogue fires in the fixture.
    for rule in project::security::RULES {
        assert!(
            expected().iter().any(|(_, _, _, r)| r == rule.id),
            "the fixture does not fire {}",
            rule.id
        );
    }
}

#[test]
fn sarif_validates() {
    let (o, doc) = sarif_of(&fixture("vulnerable"));
    assert_eq!(o.status.code(), Some(1));
    validate(&doc).unwrap_or_else(|e| panic!("the SARIF log is not valid SARIF 2.1.0: {e}"));
    let (o, doc) = sarif_of(&fixture("clean"));
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    validate(&doc).unwrap_or_else(|e| panic!("the clean SARIF log is not valid: {e}"));
    assert_eq!(doc["runs"][0]["results"].as_array().unwrap().len(), 0);
}

#[test]
fn sarif_results_sit_on_the_expected_lines() {
    let (_, doc) = sarif_of(&fixture("vulnerable"));
    let run = &doc["runs"][0];
    let pre = prefix("vulnerable");
    let rules = run["tool"]["driver"]["rules"].as_array().unwrap();
    let mut got: Vec<(String, u64, u64, String)> = Vec::new();
    for r in run["results"].as_array().unwrap() {
        let loc = &r["locations"][0]["physicalLocation"];
        let uri = loc["artifactLocation"]["uri"].as_str().unwrap();
        assert_eq!(loc["artifactLocation"]["uriBaseId"], "%SRCROOT%");
        let file = uri
            .strip_prefix(&format!("{pre}/"))
            .unwrap_or_else(|| panic!("{uri} is not relative to the repository root"));
        let rule = r["ruleId"].as_str().unwrap().to_string();
        // The result's rule is in the rules array at its index.
        let idx = r["ruleIndex"].as_u64().unwrap() as usize;
        assert_eq!(rules[idx]["id"], rule.as_str());
        let fp = r["partialFingerprints"]["skySecurity/v1"].as_str().unwrap();
        assert_eq!(fp.len(), 64);
        got.push((
            file.to_string(),
            loc["region"]["startLine"].as_u64().unwrap(),
            loc["region"]["startColumn"].as_u64().unwrap(),
            rule,
        ));
    }
    got.sort();
    assert_eq!(got, expected());
    // What GitHub ranks and groups by.
    for r in rules {
        let sev: f64 = r["properties"]["security-severity"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!((0.0..=10.0).contains(&sev));
        let tags = r["properties"]["tags"].as_array().unwrap();
        assert!(tags.iter().any(|t| t == "security"));
        assert!(tags
            .iter()
            .any(|t| t.as_str().unwrap().starts_with("external/cwe/cwe-")));
        assert!(r["helpUri"].as_str().unwrap().starts_with("https://"));
        assert!(!r["help"]["text"].as_str().unwrap().is_empty());
    }
    assert_eq!(
        run["automationDetails"]["id"].as_str().unwrap(),
        format!("sky-check-security/{pre}/")
    );
    assert_eq!(run["columnKind"], "utf16CodeUnits");
    assert_eq!(run["properties"]["suppressed"], 1);
    // A flow through a helper in another module carries its steps.
    let sql = run["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["ruleId"] == "sky/sql-injection")
        .unwrap();
    let steps = sql["codeFlows"][0]["threadFlows"][0]["locations"]
        .as_array()
        .unwrap();
    assert_eq!(steps.len(), 3, "source, call, sink");
    // The fingerprints are stable over runs.
    let (_, again) = sarif_of(&fixture("vulnerable"));
    let fps = |d: &Value| -> Vec<Value> {
        d["runs"][0]["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["partialFingerprints"].clone())
            .collect()
    };
    assert_eq!(fps(&doc), fps(&again));
}

#[test]
fn json_mode_is_ndjson_with_a_summary() {
    let o = sky(
        &["check", "--security", "--format", "json"],
        &fixture("vulnerable"),
    );
    assert_eq!(o.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&o.stdout);
    let lines: Vec<Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("not JSON: {l}: {e}")))
        .collect();
    assert!(lines.iter().all(|l| l["schema"] == 1));
    let last = lines.last().unwrap();
    assert_eq!(last["kind"], "summary");
    assert_eq!(last["findings"], expected().len());
    let diags = lines.iter().filter(|l| l["kind"] == "diagnostic").count();
    assert_eq!(diags, expected().len());
}

#[test]
fn usage_errors_and_broken_programs_exit_2() {
    let o = sky(
        &["check", "--security", "--format", "xml"],
        &fixture("clean"),
    );
    assert_eq!(o.status.code(), Some(2));
    let dir = scratch("broken");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"broken\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/Main.sky"),
        "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\n\nmain =\n    1 + \"x\"\n",
    )
    .unwrap();
    let o = sky(&["check", "--security"], &dir);
    assert_eq!(
        o.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(String::from_utf8_lossy(&o.stderr).contains("does not type-check"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The mode runs no Go build, so it works with no Go on PATH.
#[test]
fn needs_no_go_toolchain() {
    let dir = scratch("nogo");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"nogo\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/Main.sky"),
        "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\nimport Sky.Core.Task as Task\nimport Sky.Http.Server as Server\nimport Sky.Http.Server exposing (Handler)\n\n\nmain =\n    Server.listen 8000 [ Server.get \"/\" home ]\n\n\nhome : Handler\nhome req =\n    Task.succeed (Server.html req.body)\n",
    )
    .unwrap();
    let empty = scratch("nogo-path");
    let o = Command::new(SKY)
        .args(["check", "--security"])
        .current_dir(&dir)
        .env("PATH", &empty)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert_eq!(
        o.status.code(),
        Some(1),
        "{stdout}\n{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(
        stdout.contains("src/Main.sky:15:19: warning[sky/xss]"),
        "{stdout}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&empty);
}
