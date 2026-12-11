//! `sky verify` refuses a Go below the secure floor, as `sky check` / `build`
//! / `run` / `test` / `watch` do. It used to run its check, build and test
//! steps on a refused Go and fail only at the audit step.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

fn fake_go(dir: &std::path::Path, version: &str) {
    let go = dir.join("go");
    fs::write(
        &go,
        format!("#!/bin/sh\necho \"go version {version} linux/amd64\"\n"),
    )
    .unwrap();
    fs::set_permissions(&go, fs::Permissions::from_mode(0o755)).unwrap();
}

fn run(verb: &str, version: &str) -> (bool, String) {
    let root = std::env::temp_dir().join(format!(
        "sky-verify-go-floor-{}-{verb}-{version}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    fake_go(&bin, version);
    let project = root.join("app");
    fs::create_dir(&project).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_sky"))
        .arg(verb)
        .current_dir(&project)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .output()
        .unwrap();
    let _ = fs::remove_dir_all(&root);
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn verify_refuses_a_go_below_the_secure_floor() {
    for verb in ["verify", "check"] {
        let (ok, stderr) = run(verb, "go1.27.4");
        assert!(!ok, "sky {verb} must fail on go1.27.4");
        assert!(
            stderr.contains(&format!("sky {verb}:")) && stderr.contains("GO-2026-7037"),
            "sky {verb} must name the floor refusal, got: {stderr}"
        );
    }
}

#[test]
fn verify_on_a_safe_go_is_not_refused_by_the_floor() {
    let (_, stderr) = run("verify", "go1.27.5");
    assert!(
        !stderr.contains("GO-2026-7037"),
        "a Go at the floor must pass the floor check, got: {stderr}"
    );
}
