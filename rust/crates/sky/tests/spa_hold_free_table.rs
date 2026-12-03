//! The split writes `Spa.withHoldFree` from a compact table
//! (`spa_partition::hold_free_table`: the constructor heads once, a bitset
//! of inputs per hold), not from the list of every `(hold, input)` pair
//! (#350 C7). This differential test checks the table gives exactly the pairs
//! of the pair list (`spa_partition::hold_free_pairs`), in its order:
//!
//! * on the build memory gate's generated app (`xtask bench-gen --spa`) at
//!   N = 24 and 160, in its four shapes, staged as `sky build --target
//!   web:app` stages it;
//! * on every `examples/` project that is a Sky.Spa app (a `Spa.app` entry,
//!   or a `Std.App` app built for a client target, staged the same way);
//! * on every Sky.Spa fixture of this crate that the analysis reads.
//!
//! For each it compares the guard and `App.withRpcError` variants too (both
//! empty when the app has a guard or an RPC error handler).
//!
//! #350 C8: the split writes the table as grouped entries
//! (`HoldFreeTable::entries`, `"<Hold> … | <Input> …"`). For each program the
//! test also reads those entries as the client does
//! (`spa_partition::hold_free_allowed`, the rules of `spaSched.setHoldFree`)
//! and checks the client allows exactly the pairs of the pair list.

use project::spa_partition::{self, GuardReads, SpaPartitionReport};
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "../../xtask/src/bench_app.rs"]
#[allow(dead_code)]
mod bench_app;

const SKY: &str = env!("CARGO_BIN_EXE_sky");

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() {
            return dir;
        }
        assert!(dir.pop(), "no sky-stdlib ancestor");
    }
}

fn scratch(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "sky-hold-free-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

/// Stage the `Spa.app` entry of the `Std.App` app at `app` with `sky
/// spa-split`, as `sky build --target web:app` does.
fn stage(app: &Path) -> PathBuf {
    let out = Command::new(SKY)
        .args(["spa-split", "src/Main.sky", "--out", ".split-stage"])
        .current_dir(app)
        .output()
        .expect("run sky spa-split");
    assert!(
        out.status.success(),
        "sky spa-split in {}:\n{}\n{}",
        app.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    app.join(".skyapp").join("spa-split")
}

/// The table against the pair list, for every guard and RPC-error variant.
/// Returns the number of pairs with no guard.
fn compare(what: &str, report: &SpaPartitionReport) -> usize {
    let guards = [
        GuardReads::NoGuard,
        GuardReads::Whole,
        GuardReads::Fields(["x".to_string()].into_iter().collect()),
    ];
    let mut free = 0;
    for guard in &guards {
        for rpc_error in [false, true] {
            let pairs = spa_partition::hold_free_pairs(report, guard, rpc_error);
            let table = spa_partition::hold_free_table(report, guard, rpc_error);
            let from_table: Vec<(String, String)> = table
                .pairs()
                .map(|(h, c)| (h.to_string(), c.to_string()))
                .collect();
            assert_eq!(
                from_table, pairs,
                "{what}: the hold-free table differs from the pair list \
                 (guard {guard:?}, rpc error {rpc_error})"
            );
            assert_eq!(table.len(), pairs.len(), "{what}: table length");
            // #350 C8: the client's reading of the grouped entries the split
            // writes allows exactly these pairs.
            let entries = table.entries();
            let allowed = spa_partition::hold_free_allowed(&entries);
            let want: std::collections::BTreeSet<(String, String)> =
                pairs.iter().cloned().collect();
            assert_eq!(
                allowed, want,
                "{what}: the client reads other pairs from the `Spa.withHoldFree` \
                 entries {entries:?} (guard {guard:?}, rpc error {rpc_error})"
            );
            assert!(
                entries.len() <= pairs.len(),
                "{what}: more entries than pairs"
            );
            assert_eq!(
                table.is_empty(),
                pairs.is_empty(),
                "{what}: table emptiness"
            );
            if matches!(guard, GuardReads::NoGuard) && !rpc_error {
                free = pairs.len();
            }
        }
    }
    free
}

#[test]
fn hold_free_table_matches_the_pair_list_on_the_generated_app() {
    let root = repo_root();
    for n in [24usize, 160] {
        for (label, distinct, point_free, tuple_results) in [
            ("plain", false, false, false),
            ("distinct", true, false, false),
            ("point-free", true, true, false),
            ("tuple-results", true, false, true),
        ] {
            let dir = scratch(&format!("{label}-{n}"));
            let app = dir.join("app");
            bench_app::write(
                bench_app::Params {
                    fields: n,
                    arms: n,
                    modules: 16,
                    seed: 1,
                    spa: true,
                    distinct,
                    point_free,
                    tuple_results,
                },
                &app,
            )
            .unwrap();
            let staged = stage(&app);
            let report = spa_partition::analyze(&root, &staged, Some("Main"))
                .unwrap_or_else(|e| panic!("analyze {label} at N={n}: {e}"));
            let free = compare(&format!("{label} at N={n}"), &report);
            // Not vacuous: the generated app has holds with free inputs.
            assert!(free > 0, "{label} at N={n}: no hold-free pair to compare");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// The examples that are Sky.Spa apps: a `Spa.app` entry, or a `Std.App`
/// app whose README or source names a client target.
fn spa_examples(root: &Path) -> Vec<PathBuf> {
    let words = [
        "web:app",
        "Spa.app",
        "mobile:ios",
        "mobile:android",
        "desktop:mac",
        "desktop:windows",
        "desktop:linux",
        "tablet:ipad",
        "tablet:android",
    ];
    let client = |text: &str| words.iter().any(|w| text.contains(w));
    let mut out = Vec::new();
    let mut entries: Vec<PathBuf> = std::fs::read_dir(root.join("examples"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        // USER RULE (anzellai/sky#299): examples/76-ai-shell-command is excluded
        // from CI in general, so it is skipped here by name (this crate cannot read
        // xtask's `ci_excluded` list; tests/ci_excluded_examples.rs checks this site).
        .filter(|p| !p.ends_with("76-ai-shell-command"))
        .collect();
    entries.sort();
    for example in entries {
        let mut projects = vec![example.clone()];
        if let Ok(rd) = std::fs::read_dir(&example) {
            let mut subs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
            subs.sort();
            projects.extend(subs);
        }
        for p in projects {
            let main = p.join("src").join("Main.sky");
            if !main.is_file() {
                continue;
            }
            let text = format!(
                "{}{}",
                std::fs::read_to_string(&main).unwrap_or_default(),
                std::fs::read_to_string(p.join("README.md")).unwrap_or_default()
            );
            if client(&text) {
                out.push(p);
            }
        }
    }
    out
}

#[test]
fn hold_free_table_matches_the_pair_list_on_the_spa_examples() {
    let root = repo_root();
    let examples = spa_examples(&root);
    assert!(
        examples.len() >= 3,
        "only {} Sky.Spa examples found: {examples:?}",
        examples.len()
    );
    for example in examples {
        let name = example
            .strip_prefix(root.join("examples"))
            .unwrap()
            .display()
            .to_string();
        // A `Spa.app` entry is analysed in place (read only). A `Std.App`
        // app is copied and staged as `sky build --target web:app` stages it.
        let report = match spa_partition::analyze(&root, &example, None) {
            Ok(r) => r,
            Err(_) => {
                let dir = scratch(&name.replace('/', "-"));
                std::fs::create_dir_all(&dir).unwrap();
                let app = dir.join("app");
                let st = Command::new("/bin/cp")
                    .arg("-R")
                    .arg(&example)
                    .arg(&app)
                    .status()
                    .unwrap();
                assert!(st.success(), "copy {name}");
                for stale in [".skyapp", ".split", ".split-stage", "sky-out"] {
                    let _ = std::fs::remove_dir_all(app.join(stale));
                }
                let staged = stage(&app);
                let r = spa_partition::analyze(&root, &staged, Some("Main"))
                    .unwrap_or_else(|e| panic!("analyze {name}: {e}"));
                let _ = std::fs::remove_dir_all(&dir);
                r
            }
        };
        compare(&name, &report);
    }
}

#[test]
fn hold_free_table_matches_the_pair_list_on_the_spa_fixtures() {
    let root = repo_root();
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures");
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&fixtures)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("spa-"))
                && p.join("src").join("Main.sky").is_file()
        })
        .collect();
    dirs.sort();
    let (mut compared, mut with_pairs) = (0, 0);
    for dir in dirs {
        // A fixture the analysis refuses (a refusal test) has no table.
        let Ok(report) = spa_partition::analyze(&root, &dir, None) else {
            continue;
        };
        let name = dir.file_name().unwrap().to_string_lossy().to_string();
        if compare(&name, &report) > 0 {
            with_pairs += 1;
        }
        compared += 1;
    }
    assert!(compared >= 50, "only {compared} Sky.Spa fixtures analysed");
    assert!(with_pairs >= 1, "no Sky.Spa fixture has a hold-free pair");
}
