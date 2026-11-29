//! A Sky.Spa build checks the app without lowering it, and still reports an
//! error only the lowering finds at the user's own line (#350, cause 6).
//!
//! The parent of a split build used to run the whole front half of the app
//! (parse, types, lowering, emit Go) before the split, only to report the
//! app's own errors at `src/…`. The Go it emitted was thrown away: each leg
//! lowers the project it builds. On a large app that lowering cost about 40 s
//! and 2.6 GB. The parent now stops at the checked program
//! (`project::front_half_checked`). An error only the lowering finds (here, a
//! call into a Go package with no generated FFI surface) then fails a leg or
//! the split, and the build reruns the whole front half of the app before it
//! reports that failure, so the error is printed exactly as before: once, at
//! `src/Main.sky`, never at a generated `.split/…` path and never as a defect
//! in Sky. `sky check` and `sky build` print the same error.

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

const SKY: &str = env!("CARGO_BIN_EXE_sky");

/// The error, as `sky check` and `sky build` printed it before the change,
/// after the `sky <verb>: ` prefix (the fixtures' `P.lookup` call).
fn expected(line: u32) -> String {
    format!(
        "src/Main.sky:{line}:32: `Github.Com.Nothere.Pkg` has no generated FFI surface, so \
         `Github.Com.Nothere.Pkg.lookup` cannot be resolved. Run `sky install` to fetch and \
         inspect its Go module — the `sky-ffi/` surface is a generated build artifact \
         (regenerated from your `sky.toml` dependencies), not committed to the repo."
    )
}

fn have_go() -> bool {
    Command::new("go")
        .arg("version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn copy_tree(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let (from, to) = (entry.path(), dst.join(entry.file_name()));
        if from.is_dir() {
            copy_tree(&from, &to);
        } else {
            std::fs::copy(&from, &to).unwrap();
        }
    }
}

fn scratch(tag: &str, fixture: &str) -> PathBuf {
    // The tests run at once: a sequence number keeps their directories apart
    // (two can read the same clock value).
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "sky-spa-lowering-error-{tag}-{seq}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    copy_tree(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(fixture),
        &dir,
    );
    dir
}

/// Run `sky <args>` in `dir`; the exit success and stdout + stderr.
fn sky(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(SKY)
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run sky");
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

/// `sky check` and `sky build` with `extra` both fail with exactly the
/// expected error, once, at the user's source.
fn reported_as_before(fixture: &str, extra: &[&str], line: u32) {
    if !required(Need::Go, have_go()) {
        return;
    }
    let want = expected(line);
    for verb in ["check", "build"] {
        let dir = scratch(verb, fixture);
        let mut args = vec![verb];
        args.extend_from_slice(extra);
        args.push("src/Main.sky");
        let (ok, log) = sky(&dir, &args);
        assert!(!ok, "sky {args:?} must fail:\n{log}");
        let line = format!("sky {verb}: {want}");
        assert_eq!(
            log.lines().filter(|l| *l == line).count(),
            1,
            "sky {args:?} must print the error once, at src/Main.sky, as before \
             (`{line}`):\n{log}"
        );
        assert_eq!(
            log.matches("Github.Com.Nothere.Pkg.lookup").count(),
            1,
            "the error is reported once, never again from a leg:\n{log}"
        );
        assert!(
            !log.contains(".split/") && !log.contains("defect in Sky"),
            "the error must not be reported from a generated project or as a \
             defect in Sky:\n{log}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn a_std_app_lowering_error_is_reported_at_the_users_line() {
    reported_as_before("spa-lowering-error/std-app", &["--target", "web:app"], 35);
}

#[test]
fn a_direct_spa_lowering_error_is_reported_at_the_users_line() {
    reported_as_before("spa-lowering-error/direct", &[], 33);
}

/// The `sky timings (sky build in <name>/)` table of the parent, the last one
/// printed: the legs print their own tables under their own directories.
fn parent_table(log: &str, dir: &Path) -> String {
    let name = dir.file_name().unwrap().to_string_lossy().to_string();
    let header = format!("sky timings (sky build in {name}/):");
    let at = log
        .rfind(&header)
        .unwrap_or_else(|| panic!("no `{header}` table in:\n{log}"));
    log[at..]
        .lines()
        .take_while(|l| !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The parent of a `--target web:app` build no longer lowers and emits the
/// unsplit app before it stages the client entry. (The split itself still
/// lowers the generated frontend when it checks its planned client arms, so a
/// `lower + emit Go` phase may follow the staging.)
#[test]
fn a_web_app_parent_does_not_lower_the_app_before_the_split() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = scratch("timings", "std-app-web-config");
    let out = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&dir)
        .env("SKY_TIMINGS", "1")
        .output()
        .expect("run sky build");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "sky build failed:\n{log}");
    let table = parent_table(&log, &dir);
    let stage = table
        .find("synthesise + stage Spa entry (.skyapp)")
        .unwrap_or_else(|| panic!("no staging phase in the parent table:\n{table}"));
    assert!(
        !table[..stage].contains("lower + emit Go"),
        "the parent lowered and emitted the unsplit app before the split:\n{table}"
    );
    assert!(
        table[..stage].contains("check world"),
        "the parent must still check the app before the split:\n{table}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
