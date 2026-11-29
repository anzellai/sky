//! The `go build` hand-over of `sky build` (#350, `project::go_phase`) is
//! safe: it never fails a build, never touches a file that is not its own
//! plan, and never takes a program's own argument.
//!
//! * Two builds of one project at once both succeed (each plan is named by
//!   its process's pid).
//! * A resumed image whose plan is missing, corrupt, or written by another
//!   compiler builds the whole program in its own process.
//! * `--sky-resume-go-phase=` is taken by `sky build` / `sky check` only,
//!   before `--`, and only for this build's own plan: `sky run … -- <it>`
//!   hands it to the program, and a foreign path is neither read nor deleted.
//! * A plain `sky build` runs its `go build` under the fresh image.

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

/// A scratch project whose program prints its arguments as `<a|b>`.
fn project(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "sky-go-phase-{tag}-{}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"go-phase\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n[source]\nroot = \"src\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/Main.sky"),
        r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.String as String
import Sky.Core.System as System
import Sky.Core.Task as Task
import Std.Log exposing (println)


main =
    System.args ()
        |> Task.andThen (\a -> println ("<" ++ String.join "|" a ++ ">"))
        |> Task.run
"#,
    )
    .unwrap();
    dir.canonicalize().unwrap()
}

fn text(o: &std::process::Output) -> String {
    let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&o.stderr));
    s
}

fn hex(p: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    p.as_os_str()
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `sky build` started as a resumed image of its own pid: a shell writes
/// `plan` (when given) to `<out>/.sky-go-phase.$$.json`, then execs `sky
/// build --sky-resume-go-phase=<that file>`, so the pid matches.
fn resumed_build(dir: &Path, plan: Option<&str>) -> std::process::Output {
    let out = dir.join("sky-out");
    std::fs::create_dir_all(&out).unwrap();
    let script = r#"f="$OUT/.sky-go-phase.$$.json"
if [ -n "$PLAN_SET" ]; then printf '%s' "$PLAN" > "$f"; fi
exec "$SKY" build "--sky-resume-go-phase=$f" src/Main.sky"#;
    let mut c = Command::new("sh");
    c.args(["-c", script])
        .current_dir(dir)
        .env("OUT", &out)
        .env("SKY", SKY);
    if let Some(p) = plan {
        c.env("PLAN_SET", "1").env("PLAN", p);
    }
    c.output().expect("run sh")
}

fn no_plan_left(dir: &Path) -> bool {
    std::fs::read_dir(dir.join("sky-out"))
        .map(|rd| {
            !rd.flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with(".sky-go-phase"))
        })
        .unwrap_or(true)
}

#[test]
fn two_builds_of_one_project_at_once_both_succeed() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = project("concurrent");
    // Warm the Go cache, so the two builds below reach their hand-overs at
    // about the same moment.
    assert!(Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(&dir)
        .output()
        .unwrap()
        .status
        .success());
    for round in 0..3 {
        let a = Command::new(SKY)
            .args(["check", "src/Main.sky"])
            .current_dir(&dir)
            .spawn()
            .unwrap();
        let b = Command::new(SKY)
            .args(["build", "src/Main.sky"])
            .current_dir(&dir)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let a = a.wait_with_output().unwrap();
        let b = b.wait_with_output().unwrap();
        assert!(
            a.status.success(),
            "round {round}: sky check failed:\n{}",
            text(&a)
        );
        assert!(
            b.status.success(),
            "round {round}: sky build failed:\n{}",
            text(&b)
        );
    }
    assert!(no_plan_left(&dir), "a plan file was left behind");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_or_corrupt_plan_builds_the_whole_program() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = project("noplan");
    for (what, plan) in [("missing", None), ("corrupt", Some("not a plan"))] {
        let o = resumed_build(&dir, plan);
        let t = text(&o);
        assert!(o.status.success(), "a {what} plan failed the build:\n{t}");
        assert!(
            t.contains("building the whole program in this process"),
            "a {what} plan: no fallback note:\n{t}"
        );
        assert!(
            dir.join("sky-out/app").is_file(),
            "a {what} plan: no binary"
        );
        assert!(no_plan_left(&dir), "a {what} plan was left behind");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_plan_from_another_compiler_builds_the_whole_program() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = project("othercompiler");
    let plan = format!(
        r#"{{"compiler":"v0.0.1|sky-embed-fp-v1:other|0:0:0:0.0","out_dir":"{}","go_dir":"sky-out","force_cgo":false,"stamp":{{"sky_version":"v0.0.1","commit":"x","built_at":"x","source":"x"}},"front_peak":null,"timings":null}}"#,
        hex(&dir.join("sky-out"))
    );
    let o = resumed_build(&dir, Some(&plan));
    let t = text(&o);
    assert!(o.status.success(), "the build failed:\n{t}");
    assert!(
        t.contains("written by another sky binary"),
        "a plan from another compiler was used:\n{t}"
    );
    // The whole program was built here: the front end ran.
    assert!(t.contains("Sky lowering succeeded"), "{t}");
    assert!(dir.join("sky-out/app").is_file());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_flag_text_after_dash_dash_reaches_the_program_and_its_file_stays() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = project("runargs");
    let x = dir.join("keep-me.txt");
    std::fs::write(&x, "x").unwrap();
    let arg = format!("--sky-resume-go-phase={}", x.display());
    let o = Command::new(SKY)
        .args(["run", "src/Main.sky", "--", &arg])
        .current_dir(&dir)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let t = text(&o);
    assert!(o.status.success(), "{t}");
    assert!(
        t.contains(&format!("<{arg}>")),
        "the program did not get its argument:\n{t}"
    );
    assert!(
        x.is_file(),
        "sky run deleted a file a program argument named"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_foreign_path_in_the_flag_is_never_deleted() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = project("foreign");
    let x = dir.join("somefile.json");
    std::fs::write(&x, "{}").unwrap();
    let o = Command::new(SKY)
        .args([
            "build",
            &format!("--sky-resume-go-phase={}", x.display()),
            "src/Main.sky",
        ])
        .current_dir(&dir)
        .output()
        .unwrap();
    let t = text(&o);
    assert!(o.status.success(), "{t}");
    assert!(x.is_file(), "sky build deleted a file that is not its plan");
    assert_eq!(std::fs::read_to_string(&x).unwrap(), "{}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A plain (non-split) `sky build`: its `go build` runs under the fresh
/// image, not under the process that ran the front end.
#[test]
fn a_plain_build_runs_go_build_in_the_fresh_image() {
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
    let dir = project("plain");
    let bin = dir.join("bin");
    let logs = dir.join("go-builds");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&logs).unwrap();
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"build\" ]; then ps -o command= -p $PPID > '{}'/go-build-$$.log; fi\nexec '{real_go}' \"$@\"\n",
        logs.display()
    );
    std::fs::write(bin.join("go"), script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(bin.join("go"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let o = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(&dir)
        .env("PATH", path)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", text(&o));
    let parents: Vec<String> = std::fs::read_dir(&logs)
        .unwrap()
        .flatten()
        .map(|e| std::fs::read_to_string(e.path()).unwrap())
        .collect();
    assert!(!parents.is_empty(), "the fake go saw no go build");
    for p in &parents {
        assert!(
            p.contains("--sky-resume-go-phase="),
            "go build ran under the front-end image: {p}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `sky __spa-legs` takes only its own plan (`.sky-spa-legs.<pid>.json`): any
/// other path is refused, and the file stays.
#[test]
fn the_legs_command_refuses_a_foreign_path_and_keeps_it() {
    let dir = project("legs");
    let x = dir.join("plan.json");
    std::fs::write(&x, "{}").unwrap();
    let o = Command::new(SKY)
        .args(["__spa-legs", x.to_str().unwrap()])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(!o.status.success(), "a foreign legs plan was accepted");
    assert!(
        text(&o).contains("is not this process's legs plan"),
        "{}",
        text(&o)
    );
    assert!(
        x.is_file(),
        "sky __spa-legs deleted a file that is not its plan"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
