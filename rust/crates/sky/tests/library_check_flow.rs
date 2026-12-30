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
