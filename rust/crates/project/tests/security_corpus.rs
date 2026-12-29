//! The noise gate of `sky check --security`: every example and app of this
//! repository is analysed, and the findings must equal the reviewed list
//! below. A new finding is either a real fault to fix (or to suppress with a
//! reason), or noise to fix in the analysis. It is never added here without
//! a review. It runs in the project crate's tests, so a change to an
//! example, an app, the stdlib or the checker can turn it red.

use std::path::PathBuf;

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() {
            return dir;
        }
        assert!(dir.pop(), "could not locate repo root");
    }
}

/// Projects the analysis cannot load here, with the reason.
const SKIP: &[(&str, &str)] = &[
    // USER RULE (anzellai/sky#299): examples/76-ai-shell-command is excluded
    // from CI in general, so it is skipped here by name (this crate cannot
    // read xtask's `ci_excluded` list; tests/ci_excluded_examples.rs checks
    // this site).
    (
        "examples/76-ai-shell-command",
        "excluded from CI in general (anzellai/sky#299)",
    ),
    (
        "examples/13-skyshop",
        "it needs a fetched Sky package (`sky install`), and this test uses no network",
    ),
];

/// `(project, rule, file, definition)` of each reviewed finding.
/// Empty: the one real fault the first run found (`apps/relay`
/// `/api/fetch?url=` with private addresses allowed) is fixed.
const REVIEWED: &[(&str, &str, &str, &str)] = &[];

#[test]
fn examples_and_apps_have_only_reviewed_findings() {
    let root = repo_root();
    let mut got: Vec<(String, String, String, String)> = Vec::new();
    let mut analysed = 0;
    for group in ["examples", "apps"] {
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(root.join(group))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.join("sky.toml").is_file())
            .collect();
        dirs.sort();
        for d in dirs {
            let name = format!("{group}/{}", d.file_name().unwrap().to_string_lossy());
            if SKIP.iter().any(|(s, _)| *s == name) {
                continue;
            }
            let r = project::security::analyse(&root, &d)
                .unwrap_or_else(|e| panic!("{name}: the analysis failed: {e}"));
            analysed += 1;
            // A suppression comment would hide a finding from this test, so
            // none is allowed in the corpus without a change here.
            assert!(
                r.suppressed.is_empty(),
                "{name}: {} finding(s) hidden by a suppression comment; review them",
                r.suppressed.len()
            );
            for f in r.findings {
                got.push((name.clone(), f.rule.to_string(), f.loc.file, f.def));
            }
        }
    }
    assert!(analysed > 50, "only {analysed} projects analysed");
    let mut want: Vec<(String, String, String, String)> = REVIEWED
        .iter()
        .map(|(a, b, c, d)| (a.to_string(), b.to_string(), c.to_string(), d.to_string()))
        .collect();
    got.sort();
    want.sort();
    assert_eq!(
        got, want,
        "the findings of `sky check --security` over examples/ and apps/ changed. For each new \
         tuple (left), fix the fault in the project, hide it with `-- sky-security: \
         ignore[<rule>] <reason>`, or fix the noise in rust/crates/project/src/security/. Add a \
         tuple to REVIEWED only after a review. A project that no longer loads goes in SKIP \
         with its reason."
    );
}
