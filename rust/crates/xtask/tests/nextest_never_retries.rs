//! No test run retries a failed test.
//!
//! CLAUDE.md §0.2.3: an intermittent failure is a bug, never a flake. A
//! `retries = 2` in `rust/.config/nextest.toml` made every nextest run (every
//! `test-sky` slice, every `gate-core-sky-*` job) re-run a failed test up to
//! twice and call the run green when a retry passed. nextest prints such a test
//! as FLAKY, but the job is green, so nobody reads it: the run hid exactly the
//! signal §0.2.3 says must be root-caused or filed. The v0.32.1
//! `HttpStream.forEachChunk` partial-stream bug was one red run in about 40,
//! which is the shape a retry turns green.
//!
//! So no nextest profile may set `retries` above 0, and no workflow may pass
//! `--retries` or set `NEXTEST_RETRIES` to a value above 0.

use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."))
}

/// Every `retries` value above 0 in a nextest TOML text, by line number.
/// Comments are ignored, so a comment that explains the rule does not trip it.
fn retrying_lines(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let code = line.split('#').next().unwrap_or("");
        // `retries = N`, and the table form `retries = { backoff = …, count = N }`.
        for (pos, _) in code.match_indices("retries") {
            let rest = code[pos + "retries".len()..].trim_start();
            let Some(rest) = rest.strip_prefix('=') else {
                continue;
            };
            let rest = rest.trim();
            let n = if rest.starts_with('{') {
                rest.split("count")
                    .nth(1)
                    .and_then(|r| r.trim_start().strip_prefix('='))
                    .map(|r| {
                        r.trim()
                            .chars()
                            .take_while(|c| c.is_ascii_digit())
                            .collect::<String>()
                    })
                    .unwrap_or_default()
            } else {
                rest.chars().take_while(|c| c.is_ascii_digit()).collect()
            };
            if n.parse::<u64>().map(|n| n > 0).unwrap_or(true) {
                out.push((i + 1, line.trim().to_string()));
            }
        }
    }
    out
}

/// Every command-line or environment retry above 0 in a workflow text.
fn retrying_commands(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let code = line.trim_start();
        if code.starts_with('#') {
            continue;
        }
        for key in ["--retries", "NEXTEST_RETRIES"] {
            for (pos, _) in code.match_indices(key) {
                let rest = code[pos + key.len()..].trim_start_matches(|c: char| {
                    c == '=' || c == ':' || c == ' ' || c == '\'' || c == '"'
                });
                let n: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if n.parse::<u64>().map(|n| n > 0).unwrap_or(true) {
                    out.push((i + 1, code.to_string()));
                }
            }
        }
    }
    out
}

#[test]
fn no_nextest_profile_retries_a_failed_test() {
    let path = root().join("rust/.config/nextest.toml");
    let text = std::fs::read_to_string(&path).expect("read rust/.config/nextest.toml");
    let bad = retrying_lines(&text);
    assert!(
        bad.is_empty(),
        "{} retries a failed test (CLAUDE.md §0.2.3: an intermittent failure is a bug, \
         never a flake; a retry turns it green). Set `retries = 0` and root-cause the \
         test, or give it a deterministic seam:\n  {}",
        path.display(),
        bad.iter()
            .map(|(n, l)| format!("line {n}: {l}"))
            .collect::<Vec<_>>()
            .join("\n  ")
    );
}

#[test]
fn no_workflow_retries_a_failed_test() {
    let dir = root().join(".github/workflows");
    let mut bad = Vec::new();
    for e in std::fs::read_dir(&dir).expect("read .github/workflows") {
        let p = e.unwrap().path();
        if !matches!(p.extension().and_then(|x| x.to_str()), Some("yml" | "yaml")) {
            continue;
        }
        let text = std::fs::read_to_string(&p).unwrap();
        for (n, l) in retrying_commands(&text) {
            bad.push(format!(
                "{}:{n}: {l}",
                p.file_name().unwrap().to_string_lossy()
            ));
        }
    }
    assert!(
        bad.is_empty(),
        "workflow step(s) retry a failed test (CLAUDE.md §0.2.3):\n  {}",
        bad.join("\n  ")
    );
}

/// The detectors see each shape they exist to refuse, and pass the clean ones.
#[test]
fn the_retry_detectors_see_every_spelling() {
    assert_eq!(retrying_lines("retries = 2\n").len(), 1);
    assert_eq!(
        retrying_lines("retries = { backoff = \"fixed\", count = 3 }\n").len(),
        1
    );
    assert!(retrying_lines("retries = 0\n").is_empty());
    assert!(retrying_lines("# retries = 2 used to sit here\n").is_empty());
    assert!(retrying_lines("slow-timeout = { period = \"120s\" }\n").is_empty());
    assert_eq!(
        retrying_commands("        run: cargo nextest run --retries 2\n").len(),
        1
    );
    assert_eq!(retrying_commands("      NEXTEST_RETRIES: '1'\n").len(), 1);
    assert!(retrying_commands("        run: cargo nextest run --retries 0\n").is_empty());
    assert!(retrying_commands("  # --retries 2 is forbidden\n").is_empty());
}
