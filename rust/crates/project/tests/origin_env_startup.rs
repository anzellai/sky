//! The start-up check of `Origin.fromEnv` (v0.35.6, `src/origin_env.rs`,
//! `lower_main`), proven on the emitted Go.
//!
//! 1. A program with `Origin.fromEnv "<literal>"` (or a `String` constant)
//!    and `Origin.fromEnvOr "<literal>" …` emits one
//!    `rt.OriginCheckEnv(required, optional)` in `main`, after the run-once
//!    modes (`MaybeApplyEmbeddedMigrationsAndExit`) and before the program's
//!    own work.
//! 2. A name computed at run time is not in the list (it is checked when read).
//! 3. A module the entry does not import adds nothing, and nor does a
//!    definition of an imported module that the program never calls (a
//!    module shared by several programs asks each only for what it calls).
//! 4. A program with no `Origin.fromEnv` emits no check (byte-stability).

use std::path::PathBuf;

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() {
            return dir;
        }
        assert!(dir.pop(), "could not locate repo root");
    }
}

fn scratch_project(tag: &str, files: &[(&str, &str)]) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "sky-origin-env-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"origin-env\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    for (name, src) in files {
        std::fs::write(dir.join("src").join(name), src).unwrap();
    }
    dir
}

fn main_body(tag: &str, files: &[(&str, &str)]) -> String {
    let project = scratch_project(tag, files);
    let source = project::emit_example_source(&repo_root(), &project)
        .unwrap_or_else(|e| panic!("emit failed: {e}"));
    let _ = std::fs::remove_dir_all(&project);
    let start = source.find("\nfunc main() {").expect("func main");
    let rest = &source[start + 1..];
    rest[..rest.find("\n}\n").expect("end of main")].to_string()
}

const APP: &str = "\
module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Http as Http
import Sky.Core.Http.Origin as Origin exposing (Origin)
import Sky.Core.System as System
import Std.Log exposing (println)
import Api

paymentsName : String
paymentsName =
    \"PAYMENTS_URL\"


payments : Origin
payments =
    Origin.fromEnv paymentsName


search : Origin
search =
    \"SEARCH_URL\" |> Origin.fromEnv


psp : Origin
psp =
    Origin.fromEnvOr \"PSP_URL\" (Origin.fromString \"http://127.0.0.1:8095\")


computed : String -> Origin
computed cell =
    Origin.fromEnv (cell ++ \"_URL\")


main =
    println
        (Origin.toString payments
            ++ Origin.toString search
            ++ Origin.toString psp
            ++ Origin.toString (computed \"CELL\")
            ++ Api.name)
";

const API: &str = "\
module Api exposing (name, unused)

import Sky.Core.Http.Origin as Origin

name : String
name =
    Origin.toString (Origin.fromEnv \"API_URL\")


unused : String
unused =
    Origin.toString (Origin.fromEnv \"API_UNUSED_URL\")
";

const UNUSED: &str = "\
module Unused exposing (x)

import Sky.Core.Http.Origin as Origin

x : String
x =
    Origin.toString (Origin.fromEnv \"NOT_REACHED_URL\")
";

#[test]
fn literal_names_are_checked_after_the_run_once_modes() {
    let body = main_body(
        "emit",
        &[("Main.sky", APP), ("Api.sky", API), ("Unused.sky", UNUSED)],
    );
    let want = "rt.OriginCheckEnv([]string{\"API_URL\", \"PAYMENTS_URL\", \"SEARCH_URL\"}, \
                []string{\"PSP_URL\"})";
    assert!(body.contains(want), "want {want} in main:\n{body}");
    assert_eq!(body.matches("rt.OriginCheckEnv(").count(), 1, "{body}");
    assert!(!body.contains("NOT_REACHED_URL"), "{body}");
    assert!(
        !body.contains("API_UNUSED_URL"),
        "a definition that main never calls asks for its variable:\n{body}"
    );
    let check_line = body
        .lines()
        .find(|l| l.contains("rt.OriginCheckEnv("))
        .unwrap();
    assert!(
        !check_line.contains("CELL"),
        "a computed name is listed:\n{body}"
    );
    let at_check = body.find("rt.OriginCheckEnv(").unwrap();
    let at_migrate = body
        .find("rt.MaybeApplyEmbeddedMigrationsAndExit()")
        .expect("the migration mode");
    let at_work = body.find("rt.Log_println").expect("the program's own work");
    assert!(
        at_migrate < at_check && at_check < at_work,
        "the check must follow the run-once modes and precede the program:\n{body}"
    );
}

#[test]
fn a_program_without_from_env_emits_no_check() {
    let body = main_body(
        "none",
        &[(
            "Main.sky",
            "module Main exposing (main)\n\n\
             import Sky.Core.Http.Origin as Origin\n\
             import Std.Log exposing (println)\n\n\
             main =\n    println (Origin.toString (Origin.fromString \"https://a.example\"))\n",
        )],
    );
    assert!(!body.contains("OriginCheckEnv"), "{body}");
}
