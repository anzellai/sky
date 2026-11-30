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
//!
//! `sky check` on a split target runs the same steps (#356): the checked front
//! half, the split, then `sky check` in each leg. It used to lower and `go
//! build` the unsplit app instead, so an error only that lowering found (in
//! code the split rewrites or drops) failed the check and passed the build.
//! The two now agree by construction, for every placement of the error.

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

/// The `sky timings (sky <verb> in <name>/)` table of the parent, the last
/// one printed: the legs print their own tables under their own directories.
fn parent_table_of(log: &str, dir: &Path, verb: &str) -> String {
    let name = dir.file_name().unwrap().to_string_lossy().to_string();
    let header = format!("sky timings (sky {verb} in {name}/):");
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
    let table = parent_table_of(&log, &dir, "build");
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

/// The error lines a run printed at the user's own source (`sky <verb>:
/// src/…`), without the verb, so two commands' lines compare.
fn src_error_lines(log: &str, verb: &str) -> Vec<String> {
    let prefix = format!("sky {verb}: src/");
    log.lines()
        .filter_map(|l| l.strip_prefix(&prefix))
        .map(|l| format!("src/{l}"))
        .collect()
}

/// The direct fixture with its `P.lookup` call moved from the `update` arm to
/// `place`: the arm itself, `main` (which only the client keeps), the `init`
/// model, `view`, `subscriptions`, or a helper nothing reaches. Each places
/// the error in code the split handles differently.
fn placed(dir: &Path, place: &str) {
    let main = dir.join("src/Main.sky");
    let src = std::fs::read_to_string(&main).unwrap();
    let call = "( { model | note = P.lookup model.count }, Cmd.none )";
    assert!(src.contains(call), "the fixture's `P.lookup` call moved");
    let base = src.replace(call, "( model, Cmd.none )");
    let edit = |from: &str, to: &str| {
        assert!(base.contains(from), "the fixture has no `{from}`");
        base.replace(from, to)
    };
    let out = match place {
        "update" => src,
        "main" => edit(
            "main =\n    Spa.app",
            "main =\n    let\n        _ = P.lookup 1\n    in\n    Spa.app",
        ),
        "init" => edit(
            "( { count = 0, note = \"\" }, Cmd.none )",
            "( { count = 0, note = P.lookup 0 }, Cmd.none )",
        ),
        "view" => edit(
            "Html.text (String.fromInt model.count ++ \" \" ++ model.note)",
            "Html.text (P.lookup model.count)",
        ),
        "subscriptions" => edit(
            "subscriptions _ =\n    Sub.none",
            "subscriptions m =\n    if P.lookup m.count == \"x\" then\n        Sub.none\n\n    else\n        Sub.none",
        ),
        "unreached" => format!("{base}\n\nhelper : Int -> String\nhelper n =\n    P.lookup n\n"),
        other => panic!("no placement `{other}`"),
    };
    std::fs::write(&main, out).unwrap();
}

/// `sky check` and `sky build` give the same verdict, and the same error
/// lines at `src/`, wherever the error sits (#356).
#[test]
fn check_and_build_agree_wherever_the_lowering_error_sits() {
    if !required(Need::Go, have_go()) {
        return;
    }
    for place in [
        "update",
        "main",
        "init",
        "view",
        "subscriptions",
        "unreached",
    ] {
        let mut seen = Vec::new();
        for verb in ["check", "build"] {
            let dir = scratch(&format!("{place}-{verb}"), "spa-lowering-error/direct");
            placed(&dir, place);
            let (ok, log) = sky(&dir, &[verb, "src/Main.sky"]);
            assert!(
                ok || (!log.contains(".split/") && !log.contains("defect in Sky")),
                "sky {verb} ({place}) reported from a generated project:\n{log}"
            );
            seen.push((verb, ok, src_error_lines(&log, verb), log));
            let _ = std::fs::remove_dir_all(&dir);
        }
        let (check, build) = (&seen[0], &seen[1]);
        assert_eq!(
            (check.1, &check.2),
            (build.1, &build.2),
            "`sky check` and `sky build` disagree with the error in `{place}`:\n\
             --- check ---\n{}\n--- build ---\n{}",
            check.3,
            build.3
        );
        if !check.1 {
            assert_eq!(
                check.2.len(),
                1,
                "the error in `{place}` is reported once, at src/Main.sky:\n{}",
                check.3
            );
        }
    }
}

/// `sky check` on a direct `Spa.app` entry does not lower the unsplit app:
/// it stops at the checked front half, as `sky build` does, and checks the
/// two legs the split generates (#356). It used to lower the unsplit app
/// before the split and once more after it.
#[test]
fn a_spa_check_does_not_lower_the_unsplit_app() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = scratch("check-timings", "spa-lowering-error/direct");
    placed(&dir, "unreached");
    let out = Command::new(SKY)
        .args(["check", "src/Main.sky"])
        .current_dir(&dir)
        .env("SKY_TIMINGS", "1")
        .output()
        .expect("run sky check");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "sky check failed:\n{log}");
    assert_eq!(
        log.lines().filter(|l| *l == "No errors found.").count(),
        1,
        "the check prints its verdict once:\n{log}"
    );
    let table = parent_table_of(&log, &dir, "check");
    // The first phase of the split (`spa split (partition + generate)`; the
    // old check named its analysis `split typecheck`).
    let split = table
        .lines()
        .skip(1)
        .find(|l| l.contains("split"))
        .and_then(|l| table.find(l))
        .unwrap_or_else(|| panic!("the check did not run the split:\n{table}"));
    assert!(
        !table[..split].contains("lower + emit Go"),
        "the check lowered the unsplit app before the split:\n{table}"
    );
    assert!(
        table.contains("backend leg (child sky build, native)")
            && table.contains("frontend leg (child sky build, wasm)"),
        "the check must check both legs, as the build builds them:\n{table}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `sky check --target web:app` on a `Std.App` entry checks the two legs the
/// build builds, and no longer builds the unsplit app through a runner in
/// `.skyapp/check/` (#356).
#[test]
fn a_std_app_client_check_checks_the_legs_not_the_unsplit_app() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = scratch("std-app-check", "std-app-web-config");
    let (ok, log) = sky(&dir, &["check", "--target", "web:app", "src/Main.sky"]);
    assert!(ok, "sky check --target web:app failed:\n{log}");
    assert!(
        !dir.join(".skyapp/check/sky-out").exists(),
        "the check built the unsplit app in .skyapp/check/:\n{log}"
    );
    for leg in ["backend", "frontend"] {
        assert!(
            dir.join(".skyapp/check-web-app/.split")
                .join(leg)
                .join("sky-out")
                .is_dir(),
            "the check did not check the {leg} leg:\n{log}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
