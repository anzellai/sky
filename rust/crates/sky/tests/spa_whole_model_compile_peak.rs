//! The Go compile of a Sky.Spa backend whose server branches write the whole
//! Model stays small (issue #350).
//!
//! A large production app's release build (`sky build --target web:app`)
//! peaked near 5 GB in one `go tool compile` of each leg's generated `main`
//! package and starved 7 GB CI runners. Two causes, both fixed in v0.32.2:
//!
//!   * the split wrote every whole-model answer that also carries a returned
//!     scroll as a flat record, one `field = m2.field` per Model field in each
//!     handler (and one `field = resp.field` per field in each client arm),
//!     so the generated Go grew as branches x Model fields
//!     (`spa_split::embeds_whole_model_response`);
//!   * `main` compiled with one SSA backend per CPU and with DWARF, which the
//!     compiler holds for the whole package until it writes the object
//!     (`go_cmd::MAIN_GCFLAGS`).
//!
//! This test splits a synthetic app with a wide Model and many such branches
//! (`project/tests/support/whole_model_app.rs`), builds its backend leg, and
//! bounds the largest Go tool process of that build, which `sky build`
//! records in `sky-out/.sky-go-peak-bytes`. A nonce in the source makes the
//! emitted Go new, so Go compiles `main` rather than taking it from its cache,
//! and a first build compiles the runtime, so the measured build compiles
//! `main` and links only.
//! `project/tests/spa_whole_model_response.rs` pins the generated shape.

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "../../project/tests/support/whole_model_app.rs"]
mod whole_model_app;

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

const SKY: &str = env!("CARGO_BIN_EXE_sky");

/// Model fields and server branches of the synthetic app.
const N: usize = 800;

/// Largest Go tool process allowed while building the backend leg. Measured
/// at N = 800 on go1.27.3, darwin/arm64, `-p 1`
/// (`docs/perf/runs/build-peak-20261128`): 675 MB with both v0.32.2 changes,
/// 1243 MB with the flat whole-model answers back, 2565 MB with the `main`
/// compile flags also gone.
const COMPILE_BUDGET_BYTES: u64 = 1000 << 20;

fn have_go() -> bool {
    Command::new("go")
        .arg("version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn scratch() -> (PathBuf, String) {
    let nonce = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(format!("sky-whole-model-peak-{nonce}"));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    (dir, nonce)
}

fn sky(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(SKY)
        .args(args)
        .current_dir(dir)
        // One package at a time, so the record is one compile, not a sum.
        .env("SKY_GO_BUILD_JOBS", "1")
        .output()
        .expect("run sky");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "sky {args:?} failed:\n{log}");
    log
}

#[test]
fn a_whole_model_backend_leg_compiles_within_budget() {
    if !have_go() {
        assert!(!required(Need::Go, false));
        return;
    }
    let (dir, nonce) = scratch();
    std::fs::write(
        dir.join("sky.toml"),
        "[project]\nname = \"whole-model-peak\"\n",
    )
    .unwrap();
    let backend = dir.join(".split").join("backend");
    let record = backend.join("sky-out").join(".sky-go-peak-bytes");
    // Two builds. The first compiles the runtime and the dependencies (a cold
    // CI cache), the second, of a program with a new nonce, compiles only
    // `main` and links, so the record measures what this test is about.
    let mut log = String::new();
    for round in ["a", "b"] {
        std::fs::write(
            dir.join("src").join("Main.sky"),
            whole_model_app::source(N, N, &format!("{nonce}-{round}")),
        )
        .unwrap();
        sky(&dir, &["spa-split", "src/Main.sky", "--out", ".split"]);
        let _ = std::fs::remove_file(&record);
        log = sky(&backend, &["build", "src/Main.sky"]);
    }
    let rec = std::fs::read_to_string(&record)
        .unwrap_or_else(|e| panic!("sky build must record its Go peak: {e}\n{log}"));
    let peak = project::memory::parse_record(&rec)
        .unwrap_or_else(|| panic!("unreadable Go peak record {rec:?}"));
    eprintln!("backend leg: largest Go tool process {} MB", peak >> 20);
    assert!(
        peak <= COMPILE_BUDGET_BYTES,
        "the backend leg's largest Go tool process took {} MB (budget {} MB). A whole-model \
         answer is copied field by field again, or `main` compiles with more backends or \
         with DWARF (issue #350).",
        peak >> 20,
        COMPILE_BUDGET_BYTES >> 20
    );
    let _ = std::fs::remove_dir_all(&dir);
}
