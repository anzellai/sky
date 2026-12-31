//! Behaviour of `Origin.fromEnv` (v0.35.6) in a built program.
//!
//! A program that reads `Origin.fromEnv "SKY_FLOW_API_URL"` stops before it
//! does anything when the variable is missing or invalid: exit 1, a line that
//! names the variable and the reason, and never the value. With the variable
//! set, it runs and builds the `Http.atOrigin` URL from it.

use std::path::PathBuf;
use std::process::Command;

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

const SKY: &str = env!("CARGO_BIN_EXE_sky");

fn have_go() -> bool {
    Command::new("go")
        .arg("version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

const MAIN: &str = "module Main exposing (main)\n\n\
     import Sky.Core.Prelude exposing (..)\n\
     import Sky.Core.Http as Http\n\
     import Sky.Core.Http.Origin as Origin exposing (Origin)\n\
     import Std.Log exposing (println)\n\n\
     api : Origin\n\
     api =\n    Origin.fromEnv \"SKY_FLOW_API_URL\"\n\n\n\
     main =\n    println (\"started \" ++ (Http.atOrigin api [ \"v1\", \"a b\" ]).url)\n";

fn built() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sky-origin-flow-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"originflow\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src").join("Main.sky"), MAIN).unwrap();
    let out = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(&dir)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn sky build");
    assert!(
        out.status.success(),
        "sky build failed:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    dir
}

fn run(dir: &PathBuf, value: Option<&str>) -> (i32, String) {
    let mut cmd = Command::new(dir.join("sky-out").join("app"));
    cmd.current_dir(dir).env_remove("SKY_TEST_MODE");
    match value {
        Some(v) => cmd.env("SKY_FLOW_API_URL", v),
        None => cmd.env_remove("SKY_FLOW_API_URL"),
    };
    let out = cmd.output().expect("run app");
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.code().unwrap_or(-1), s)
}

#[test]
fn a_missing_or_invalid_origin_stops_the_program_and_a_valid_one_runs() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = built();

    let (code, out) = run(&dir, None);
    assert_eq!(code, 1, "a missing variable must stop the program:\n{out}");
    assert!(
        out.contains("SKY_FLOW_API_URL: the variable is not set"),
        "{out}"
    );
    assert!(!out.contains("started"), "the program ran:\n{out}");

    let secret = "tok-3f9a";
    let (code, out) = run(
        &dir,
        Some(&format!("https://user:{secret}@api.example.com")),
    );
    assert_eq!(code, 1, "user info must stop the program:\n{out}");
    assert!(out.contains("SKY_FLOW_API_URL: it has user info"), "{out}");
    assert!(!out.contains(secret), "the value was printed:\n{out}");

    let (code, out) = run(&dir, Some("https://api.example.com"));
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("started https://api.example.com/v1/a%20b"),
        "{out}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
