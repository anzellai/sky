//! `sky check` in a library package (a `[lib]` table, no `entry`, no `Main`)
//! checks every module and exits 0 when they type-check and build, 1 when one
//! does not. It used to exit 1 with "no entry main" after the types passed, so
//! a library could not use `sky check` as a gate.

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

const SKY: &str = env!("CARGO_BIN_EXE_sky");

fn have_go() -> bool {
    Command::new("go")
        .arg("version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn library(tag: &str, body: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sky-libcheck-{tag}-{}-{}",
        (u64::from(std::process::id()) << 32) | {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        },
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("src/Geo")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"geo\"\nversion = \"0.1.0\"\n\n[lib]\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/Geo/Shape.sky"),
        format!("module Geo.Shape exposing (area)\n\n\narea : Int -> Int\narea x =\n    {body}\n"),
    )
    .unwrap();
    dir
}

fn check(dir: &Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(SKY)
        .arg("check")
        .args(args)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn sky");
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.code().unwrap_or(-1), s)
}

#[test]
fn a_library_checks_green_and_red() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let good = library("good", "x * x");
    let (code, out) = check(&good, &[]);
    assert_eq!(code, 0, "a clean library passes `sky check`:\n{out}");
    let (code, out) = check(&good, &["src/Geo/Shape.sky"]);
    assert_eq!(code, 0, "naming a module passes too:\n{out}");
    let bad = library("bad", "\"not an int\"");
    let (code, out) = check(&bad, &[]);
    assert_eq!(code, 1, "a type error fails:\n{out}");
    assert!(
        out.contains("Shape.sky"),
        "the error names the module:\n{out}"
    );
    let _ = std::fs::remove_dir_all(&good);
    let _ = std::fs::remove_dir_all(&bad);
}

/// An APPLICATION project (it has a `Main`): `sky check <module>` on a module
/// with no `main` checks that module and what it imports, as a library check
/// does. It used to take the path as the program entry and fail with
/// "lowering found no entry `main`" after the types passed.
fn app_with_helper(tag: &str, helper_body: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sky-modcheck-{tag}-{}-{}",
        (u64::from(std::process::id()) << 32) | {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        },
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("src/Lib")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"modcheck\"\nversion = \"0.1.0\"\n\n[source]\nroot = \"src\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/Main.sky"),
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\n\
         main =\n    println \"hi\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/Lib/Base.sky"),
        "module Lib.Base exposing (base)\n\n\
         import Sky.Core.Prelude exposing (..)\n\n\n\
         base : Int\nbase =\n    2\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/Lib/Helper.sky"),
        format!(
            "module Lib.Helper exposing (double)\n\n\
             import Sky.Core.Prelude exposing (..)\n\
             import Lib.Base as Base\n\n\n\
             double : Int -> Int\ndouble x =\n    {helper_body}\n"
        ),
    )
    .unwrap();
    dir
}

#[test]
fn checking_a_non_entry_module_of_an_app_checks_that_module() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let good = app_with_helper("good", "x * Base.base");
    let (code, out) = check(&good, &["src/Lib/Helper.sky"]);
    assert_eq!(code, 0, "a module without `main` checks green:\n{out}");
    assert!(
        !out.contains("no entry"),
        "it is not taken as the program entry:\n{out}"
    );
    assert!(
        out.contains("Lib.Helper"),
        "the output names the module:\n{out}"
    );
    let bad = app_with_helper("bad", "x ++ Base.base");
    let (code, out) = check(&bad, &["src/Lib/Helper.sky"]);
    assert_eq!(code, 1, "a type error in that module fails:\n{out}");
    assert!(
        out.contains("Helper.sky") && !out.contains("no entry"),
        "the error names the module, not a missing entry:\n{out}"
    );
    let _ = std::fs::remove_dir_all(&good);
    let _ = std::fs::remove_dir_all(&bad);
}

/// #534: `sky check` on a module outside the `[source]` root (a helper under
/// `tests/`) checks that module. It used to import it by name from the source
/// root, where it is not, so the build never loaded it and a type error
/// passed as "type-checks and builds". It may import the app's own modules.
#[test]
fn checking_a_module_outside_the_source_root_checks_that_module() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = app_with_helper("outside", "x * Base.base");
    std::fs::create_dir_all(dir.join("tests/Support")).unwrap();
    std::fs::write(
        dir.join("tests/ZzProbe.sky"),
        "module ZzProbe exposing (x)\n\n\
         import Sky.Core.Prelude exposing (..)\n\n\n\
         x : String\nx =\n    42\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("tests/Support/Fixture.sky"),
        "module Support.Fixture exposing (four)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Lib.Helper as Helper\n\n\n\
         four : Int\nfour =\n    Helper.double 2\n",
    )
    .unwrap();
    let (code, out) = check(&dir, &["tests/ZzProbe.sky"]);
    assert_eq!(
        code, 1,
        "a type error outside the source root fails:\n{out}"
    );
    assert!(
        !out.contains("type-checks and builds"),
        "it does not report success:\n{out}"
    );
    let (code, out) = check(&dir, &["tests/Support/Fixture.sky"]);
    assert_eq!(
        code, 0,
        "a good module outside the source root that imports an app module checks green \
         (the type error in tests/ZzProbe.sky is in another module):\n{out}"
    );
    assert!(out.contains("Support.Fixture"), "{out}");
    // A file whose path does not match its declared module name is refused.
    std::fs::write(
        dir.join("tests/Wrong.sky"),
        "module Deep.Wrong exposing (y)\n\n\
         import Sky.Core.Prelude exposing (..)\n\n\n\
         y : Int\ny =\n    1\n",
    )
    .unwrap();
    let (code, out) = check(&dir, &["tests/Wrong.sky"]);
    assert_eq!(code, 1, "a misplaced module is refused:\n{out}");
    assert!(out.contains("Deep.Wrong"), "{out}");
    // A module under tests/ with the name of an app module is refused, not
    // checked as the app module.
    std::fs::create_dir_all(dir.join("tests/Lib")).unwrap();
    std::fs::write(
        dir.join("tests/Lib/Helper.sky"),
        "module Lib.Helper exposing (double)\n\n\
         import Sky.Core.Prelude exposing (..)\n\n\n\
         double : Int -> String\ndouble x =\n    x\n",
    )
    .unwrap();
    let (code, out) = check(&dir, &["tests/Lib/Helper.sky"]);
    assert_eq!(
        code, 1,
        "a module that shadows an app module is refused:\n{out}"
    );
    assert!(out.contains("both declare"), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// #546: `sky check` on a module outside the `[source]` root that exposes
/// `main` (a runnable file under `tests/`) checks it as the program entry,
/// as `sky test` and `sky build` on the same file do. It used to fail with
/// "no entry module named FooTest", because the build looked for the entry
/// only under the source root.
#[test]
fn checking_an_entry_module_outside_the_source_root_checks_it() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = app_with_helper("outside-entry", "x * Base.base");
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    std::fs::write(
        dir.join("tests/FooTest.sky"),
        "module FooTest exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\
         import Lib.Helper as Helper\n\n\n\
         main =\n    println (String.fromInt (Helper.double 2))\n",
    )
    .unwrap();
    let (code, out) = check(&dir, &["tests/FooTest.sky"]);
    assert_eq!(
        code, 0,
        "an entry outside the source root checks green:\n{out}"
    );
    assert!(!out.contains("no entry module"), "{out}");
    // A type error in that entry fails the check, naming the file.
    std::fs::write(
        dir.join("tests/BadTest.sky"),
        "module BadTest exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\n\
         main =\n    println 42\n",
    )
    .unwrap();
    let (code, out) = check(&dir, &["tests/BadTest.sky"]);
    assert_eq!(code, 1, "a type error in the entry fails:\n{out}");
    assert!(
        out.contains("BadTest.sky") && !out.contains("no entry module"),
        "the error names the file, not a missing entry:\n{out}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The project of the #546 tests: an app, plus `tests/FooTest.sky`, an entry
/// outside the source root that imports an app module and prints one line.
fn app_with_outside_entry(tag: &str) -> PathBuf {
    let dir = app_with_helper(tag, "x * Base.base");
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    std::fs::write(
        dir.join("tests/FooTest.sky"),
        "module FooTest exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\
         import Lib.Helper as Helper\n\n\n\
         main =\n    println (\"foo-entry-\" ++ String.fromInt (Helper.double 2))\n",
    )
    .unwrap();
    dir
}

/// #546: `sky run` on an entry outside the source root builds it and runs
/// it. On v0.35.3 it failed with "no entry module named FooTest".
#[test]
fn running_an_entry_module_outside_the_source_root_runs_it() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = app_with_outside_entry("outside-run");
    let out = Command::new(SKY)
        .args(["run", "tests/FooTest.sky"])
        .current_dir(&dir)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn sky");
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "sky run fails:\n{s}");
    assert!(!s.contains("no entry module"), "{s}");
    assert!(
        s.contains("foo-entry-4"),
        "the program's line is printed:\n{s}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// #546: `sky watch` on an entry outside the source root builds it once and
/// starts it. On v0.35.3 the build failed with "no entry module named
/// FooTest" and the program never started. Bounded: the watcher is killed as
/// soon as the program's line appears, or after 300 s.
#[test]
fn watching_an_entry_module_outside_the_source_root_builds_and_starts_it() {
    use std::io::BufRead;
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = app_with_outside_entry("outside-watch");
    let mut child = Command::new(SKY)
        .args(["watch", "tests/FooTest.sky"])
        .current_dir(&dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn sky watch");
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let readers: Vec<_> = [
        Box::new(child.stdout.take().unwrap()) as Box<dyn std::io::Read + Send>,
        Box::new(child.stderr.take().unwrap()),
    ]
    .into_iter()
    .map(|r| {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(r).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        })
    })
    .collect();
    drop(tx);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    let mut seen = String::new();
    let (mut built, mut started) = (false, false);
    while !(built && started) {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(left) {
            Ok(line) => {
                built |= line.contains("[watch] build ok");
                started |= line.contains("foo-entry-4");
                seen.push_str(&line);
                seen.push('\n');
                if line.contains("no entry module") || line.contains("[watch] build failed") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    for r in readers {
        let _ = r.join();
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(built, "sky watch builds the entry once:\n{seen}");
    assert!(started, "sky watch starts the program:\n{seen}");
}

/// #546: `sky verify` checks the entry `sky.toml` names, as a bare `sky
/// build` does. On v0.35.3 it built the `Main` module whatever the entry was,
/// so an entry outside the source root with a type error passed as "✓ check".
#[test]
fn verify_checks_the_configured_entry_outside_the_source_root() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let verify = |body: &str| {
        let dir = app_with_helper("verify-entry", "x * Base.base");
        std::fs::write(
            dir.join("sky.toml"),
            "name = \"modcheck\"\nversion = \"0.1.0\"\nentry = \"cmd/Tool.sky\"\n\n\
             [source]\nroot = \"src\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("cmd")).unwrap();
        std::fs::write(
            dir.join("cmd/Tool.sky"),
            format!(
                "module Tool exposing (main)\n\n\
                 import Sky.Core.Prelude exposing (..)\n\
                 import Std.Log exposing (println)\n\
                 import Lib.Helper as Helper\n\n\n\
                 main =\n    {body}\n"
            ),
        )
        .unwrap();
        let out = Command::new(SKY)
            .args(["verify", "--skip-audit"])
            .current_dir(&dir)
            .stdin(std::process::Stdio::null())
            .output()
            .expect("spawn sky");
        let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
        s.push_str(&String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_dir_all(&dir);
        (out.status.code(), s)
    };
    let (code, out) = verify("println (String.fromInt (Helper.double 2))");
    assert_eq!(code, Some(0), "a good entry verifies:\n{out}");
    assert!(out.contains("✓ check"), "{out}");
    let (code, out) = verify("println 42");
    assert_eq!(
        code,
        Some(1),
        "a type error in the entry fails verify:\n{out}"
    );
    assert!(
        out.contains("✗ check") && out.contains("Tool.sky"),
        "the check names the entry file:\n{out}"
    );
}

/// #546: `sky db <op> <file>` builds an entry outside the source root (it
/// builds the app to run the operation). On v0.35.3 it failed with "no entry
/// module named FooTest" before the operation ran.
#[test]
fn db_builds_an_entry_module_outside_the_source_root() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = app_with_outside_entry("outside-db");
    let out = Command::new(SKY)
        .args(["db", "status", "tests/FooTest.sky"])
        .current_dir(&dir)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn sky");
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    assert!(!s.contains("no entry module"), "{s}");
    assert!(
        dir.join("sky-out/app").is_file(),
        "sky db built the entry:\n{s}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// #546: `sky build` of an entry outside the source root writes the binary,
/// and the binary prints the program's line. On v0.35.3 it failed with "no
/// entry module named FooTest".
#[test]
fn building_an_entry_module_outside_the_source_root_builds_it() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = app_with_outside_entry("outside-build");
    let out = Command::new(SKY)
        .args(["build", "tests/FooTest.sky"])
        .current_dir(&dir)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn sky");
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "sky build fails:\n{s}");
    let bin = dir.join("sky-out/app");
    let run = Command::new(&bin).output().expect("run the built binary");
    assert!(
        String::from_utf8_lossy(&run.stdout).contains("foo-entry-4"),
        "the built binary is the entry:\n{s}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The project build calls a verb could make directly, instead of going
/// through `build_entry_file`.
const BUILD_CALLS: &[&str] = &["build_example(", "build_project(", "build_project_scoped("];

/// The functions of `src/main.rs` that may call a [`BUILD_CALLS`] function
/// directly. Every other build of an entry goes through `build_entry_file`
/// (or `build_project_entry`), so an entry outside the source root builds the
/// same way in every verb (#546). Each entry has its reason.
const BUILD_EXAMPLE_CALLERS: &[(&str, &str)] = &[
    (
        "build_entry_file",
        "the one place that decides how an entry file is built",
    ),
    (
        "build_project_entry",
        "a project whose sky.toml names no entry file that exists builds `Main`",
    ),
    (
        "build_temp_db_entry_checked",
        "builds an entry the CLI writes itself in a scratch directory (sky db)",
    ),
    (
        "check_modules_via_entry_from",
        "builds the synthesised entry of a library or module check (#534)",
    ),
];

/// The `build_example(` calls of `src` that sit outside the allowed
/// functions, as `fn name` (the nearest `fn` line above each call).
fn unlisted_build_example_calls(src: &str) -> Vec<String> {
    let mut current = String::new();
    let mut bad = Vec::new();
    for line in src.lines() {
        let t = line.trim_start();
        let t = t.strip_prefix("pub ").unwrap_or(t);
        if let Some(rest) = t.strip_prefix("fn ") {
            current = rest
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .next()
                .unwrap_or("")
                .to_string();
        }
        let code = line.split("//").next().unwrap_or("");
        if BUILD_CALLS.iter().any(|c| code.contains(c))
            && !BUILD_EXAMPLE_CALLERS.iter().any(|(f, _)| *f == current)
        {
            bad.push(current.clone());
        }
    }
    bad
}

#[test]
fn every_entry_build_goes_through_build_entry_file() {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/main.rs"))
        .expect("read main.rs");
    assert!(
        BUILD_CALLS
            .iter()
            .map(|c| src.matches(c).count())
            .sum::<usize>()
            >= BUILD_EXAMPLE_CALLERS.len(),
        "the scan finds the allowed calls"
    );
    let bad = unlisted_build_example_calls(&src);
    assert!(
        bad.is_empty(),
        "`build_example` is called outside build_entry_file in: {bad:?}. Build an \
         entry with `build_entry_file` (or `build_project_entry`), so an entry \
         outside the source root builds as in every other verb (#546)"
    );
    // Falsifiers: a new direct call of each build function in another
    // function is found.
    for call in BUILD_CALLS {
        let mutated = format!("{src}\nfn cmd_new_verb() {{\n    let r = {call}&opts);\n}}\n");
        assert_eq!(
            unlisted_build_example_calls(&mutated),
            vec!["cmd_new_verb".to_string()],
            "a direct `{call}` call in a new verb went unnoticed"
        );
    }
}
