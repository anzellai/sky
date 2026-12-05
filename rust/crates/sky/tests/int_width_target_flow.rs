//! `sky build`, `sky check`, `sky run` and `sky test` refuse a Go target whose
//! `int` is 32 bits (v0.32.6).
//!
//! Sky's `Int` is Go's `int`. On `GOARCH=386`, `arm`, `mips` or `mipsle` that
//! is 32 bits, so the same program overflows, or gives another answer, where a
//! 64-bit build does not, and the runtime's tests do not compile there. The
//! gate runs before anything is read, so each case here names an entry file
//! that does not exist: a refused target fails with the refusal, and a
//! supported one (`GOOS=js GOARCH=wasm`, whose `int` is 64 bits, and the host)
//! passes the gate and fails later on the missing file instead. No Go
//! toolchain is needed.

use std::path::Path;
use std::process::{Command, Output};

const SKY: &str = env!("CARGO_BIN_EXE_sky");

fn sky(dir: &Path, args: &[&str], goos: Option<&str>, goarch: Option<&str>) -> Output {
    let mut c = Command::new(SKY);
    c.args(args)
        .current_dir(dir)
        .env_remove("GOOS")
        .env_remove("GOARCH");
    if let Some(os) = goos {
        c.env("GOOS", os);
    }
    if let Some(arch) = goarch {
        c.env("GOARCH", arch);
    }
    c.output().expect("run sky")
}

const REFUSAL: &str = "Sky does not build for GOARCH=";

fn verbs() -> [Vec<&'static str>; 4] {
    [
        vec!["build", "src/NoSuchEntry.sky"],
        vec!["check", "src/NoSuchEntry.sky"],
        vec!["run", "src/NoSuchEntry.sky"],
        vec!["test", "tests/NoSuchTest.sky"],
    ]
}

#[test]
fn a_32_bit_goarch_is_refused_by_every_build_verb() {
    let dir = scratch(line!());
    for arch in ["386", "arm", "mips", "mipsle"] {
        for args in verbs() {
            let out = sky(&dir, &args, Some("linux"), Some(arch));
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success(), "{args:?} GOARCH={arch} passed");
            assert!(
                stderr.contains(&format!("sky {}: {REFUSAL}{arch}:", args[0]))
                    && stderr.contains("Sky's Int is 64 bits and Go's int is 32 bits")
                    && stderr.contains("Build for arm64 or amd64"),
                "{args:?} GOARCH={arch}: {stderr}"
            );
        }
    }
}

#[test]
fn wasm_and_the_host_pass_the_gate() {
    let dir = scratch(line!());
    for (goos, goarch) in [
        (Some("js"), Some("wasm")),
        (Some("wasip1"), Some("wasm")),
        (Some("linux"), Some("amd64")),
        (Some("linux"), Some("arm64")),
        (None, None),
    ] {
        for args in verbs() {
            let out = sky(&dir, &args, goos, goarch);
            let stderr = String::from_utf8_lossy(&out.stderr);
            // The entry does not exist, so the verb fails, but after the gate.
            assert!(
                !stderr.contains(REFUSAL),
                "{args:?} GOOS={goos:?} GOARCH={goarch:?} was refused: {stderr}"
            );
        }
    }
}

#[test]
fn help_still_prints_on_a_refused_target() {
    let dir = scratch(line!());
    let out = sky(&dir, &["run", "--help"], Some("linux"), Some("386"));
    assert!(out.status.success(), "{out:?}");
    assert!(!String::from_utf8_lossy(&out.stderr).contains(REFUSAL));
}

/// An empty directory of this test's own. Nothing is written into it.
fn scratch(tag: u32) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("sky-int-width-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&d).expect("scratch dir");
    d
}
