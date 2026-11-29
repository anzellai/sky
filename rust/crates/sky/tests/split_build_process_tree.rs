//! No `sky` process that ran the Sky front end is alive while `go build` runs
//! (#350, cause 4).
//!
//! A `sky build --target web:app` checks and splits the app in the parent,
//! then builds two legs, each a child `sky build` that runs its own front end
//! and then `go build`. The front end's memory is free by then, but the
//! allocator keeps it: on a large app each leg held 2.2 GB of footprint for
//! 8 MB live, and the parent 1.5 to 1.8 GB, through every `go build`.
//!
//! The fix is a process boundary: the parent hands the legs to a fresh image
//! (`sky __spa-legs`) and each leg hands its `go build` to a fresh image
//! (`--sky-resume-go-phase=`), both by `execve`. This test puts a `go` on PATH
//! that records, at each `go build`, the command line of every ancestor
//! process, and fails when a `sky` ancestor is a front-end image.

#![cfg(unix)]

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

fn scratch() -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "sky-split-tree-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn copy_tree(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if matches!(
            name.to_string_lossy().as_ref(),
            ".skyapp" | ".split" | "sky-out" | ".skycache" | ".skydeps" | "dist"
        ) {
            continue;
        }
        let (from, to) = (entry.path(), dst.join(&name));
        if from.is_dir() {
            copy_tree(&from, &to);
        } else {
            std::fs::copy(&from, &to).unwrap();
        }
    }
}

/// A `go` that writes, for each `go build`, a file in `logs` with the command
/// line of each ancestor up to (not including) `stop_pid`, and then runs the
/// real `go`. One file per `go build`: the two legs build at the same time.
fn fake_go(bin: &Path, real_go: &str, logs: &Path, stop_pid: u32) {
    std::fs::create_dir_all(bin).unwrap();
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "build" ]; then
  {{
    p=$PPID
    while [ -n "$p" ] && [ "$p" -gt 1 ] && [ "$p" -ne {stop_pid} ]; do
      ps -o command= -p "$p"
      p=$(ps -o ppid= -p "$p" | tr -d ' ')
    done
  }} > '{logs}'/go-build-$$.log
fi
exec '{real_go}' "$@"
"#,
        logs = logs.display(),
    );
    let path = bin.join("go");
    std::fs::write(&path, script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Build `fixture` with `args` under a recording `go`; assert no front-end
/// `sky` was an ancestor of any `go build`. `split` is the split directory.
fn check_tree(fixture: &str, args: &[&str], split: &str) {
    if !required(Need::Go, have_go()) {
        return;
    }
    let real_go = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v go"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    let dir = scratch();
    let app = dir.join("app");
    copy_tree(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(fixture),
        &app,
    );
    let bin = dir.join("bin");
    let logs = dir.join("go-builds");
    std::fs::create_dir_all(&logs).unwrap();
    fake_go(&bin, &real_go, &logs, std::process::id());
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = Command::new(SKY)
        .args(args)
        .current_dir(&app)
        .env("PATH", path)
        .output()
        .expect("run sky build");
    assert!(
        out.status.success(),
        "sky {args:?} failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let split = app.join(split);
    assert!(
        split.join("backend/sky-out/app").is_file(),
        "no backend binary"
    );
    let wasm = std::fs::read_dir(split.join("frontend/dist"))
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().ends_with(".wasm"));
    assert!(wasm, "no frontend wasm in frontend/dist");

    let builds: Vec<String> = std::fs::read_dir(&logs)
        .unwrap()
        .flatten()
        .map(|e| std::fs::read_to_string(e.path()).unwrap())
        .collect();
    assert!(
        builds.len() >= 2,
        "expected a go build per leg, saw {}: {builds:?}\n{}",
        builds.len(),
        String::from_utf8_lossy(&out.stdout)
    );
    let mut front_end = Vec::new();
    let mut legs_seen = 0;
    for b in &builds {
        let skys: Vec<&str> = b.lines().filter(|l| l.contains(SKY)).collect();
        // The leg (its go build's parent) and the top `sky build`.
        assert!(skys.len() >= 2, "a go build with no sky ancestors:\n{b}");
        legs_seen += 1;
        for l in skys {
            let fresh = l.contains("--sky-resume-go-phase=") || l.contains(" __spa-legs ");
            if !fresh {
                front_end.push(l.to_string());
            }
        }
    }
    assert!(legs_seen >= 2);
    assert!(
        front_end.is_empty(),
        "a sky process that ran the front end was alive during go build:\n{}",
        front_end.join("\n")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn no_front_end_sky_is_alive_while_go_build_runs() {
    check_tree(
        "tests/fixtures/std-app-web-config",
        &["build", "--target", "web:app", "src/Main.sky"],
        ".skyapp/web-app/.split",
    );
}

/// A direct `Spa.app` entry splits by itself (`sky build src/Main.sky`).
#[test]
fn a_direct_spa_entry_keeps_no_front_end_sky_alive_during_go_build() {
    check_tree(
        "tests/fixtures/spa-split",
        &["build", "src/Main.sky"],
        ".split",
    );
}
