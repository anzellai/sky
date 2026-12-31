//! `[E2023]` (`origin_literal.rs`, v0.35.6): `Origin.fromString` takes a valid
//! origin literal only.
//!
//! The case table `runtime-go/rt/testdata/origin-cases.tsv` is shared with the
//! runtime's `parseOrigin` (`http_origin_test.go`), so the compile-time and the
//! run-time rules cannot drift. A non-literal argument, a partial use and the
//! function passed as a value are refused too.

use std::path::PathBuf;
use ty::reject_corpus::load_stdlib;

fn root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    while !dir.join("sky-stdlib").is_dir() {
        assert!(dir.pop(), "no sky-stdlib ancestor");
    }
    dir
}

fn errors(body: &str) -> Vec<String> {
    let src = format!(
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.Http as Http\n\
         import Sky.Core.Http.Origin as Origin exposing (Origin)\n\
         import Std.Log exposing (println)\n\n\n\
         {body}\n\n\n\
         main =\n    println \"ok\"\n"
    );
    let stdlib = load_stdlib(&root());
    let mut db = hir::SourceDb::new();
    for (n, parse) in &stdlib {
        db.add_module(n, parse.clone());
    }
    let mid = db.add_module("Main", syntax::parse(&src, base::FileId(1)));
    let r = ty::check_modules(&db, &[mid]);
    r.diagnostics
        .iter()
        .filter(|d| d.severity == diagnostics::Severity::Error)
        .map(|d| format!("[{}] {}", d.code.0, d.message))
        .collect()
}

fn cases() -> Vec<(String, Option<String>)> {
    let text = std::fs::read_to_string(root().join("runtime-go/rt/testdata/origin-cases.tsv"))
        .expect("the shared origin case table");
    let out: Vec<_> = text
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let (input, want) = l.split_once('\t').expect("a tab in each case");
            // "{at}" stands for "@" (see the head of the table).
            (
                input.replace("{at}", "@"),
                (want != "-").then(|| want.to_string()),
            )
        })
        .collect();
    assert!(out.len() >= 40, "only {} cases", out.len());
    out
}

/// A Sky string literal of `s` (the table holds no quote and no newline).
fn sky_lit(s: &str) -> String {
    assert!(!s.contains('"') && !s.contains('\n'));
    format!("\"{}\"", s.replace('\\', "\\\\"))
}

#[test]
fn the_rules_match_the_shared_case_table() {
    for (input, want) in cases() {
        match (ty::origin_literal::validate(&input), want) {
            (Ok(got), Some(want)) => assert_eq!(got, want, "{input:?}"),
            (Err(_), None) => {}
            (Ok(got), None) => panic!("{input:?} accepted as {got:?}, want refused"),
            (Err(why), Some(want)) => panic!("{input:?} refused ({why}), want {want:?}"),
        }
    }
}

#[test]
fn a_literal_is_checked_in_each_call_form() {
    for (input, want) in cases() {
        let lit = sky_lit(&input);
        for form in [
            format!("Origin.fromString {lit}"),
            format!("{lit} |> Origin.fromString"),
            format!("Origin.fromString <| {lit}"),
        ] {
            let e = errors(&format!("o : Origin\no =\n    {form}\n"));
            if want.is_some() {
                assert!(e.is_empty(), "{form}: {e:#?}");
            } else {
                assert!(
                    e.iter()
                        .any(|m| m.starts_with("[E2023]") && m.contains("not a valid origin")),
                    "{form}: want [E2023], got {e:#?}"
                );
            }
        }
    }
}

#[test]
fn every_other_use_of_from_string_is_refused() {
    for body in [
        // A computed argument.
        "o : String -> Origin\no host =\n    Origin.fromString (\"https://\" ++ host)\n",
        "o : String -> Origin\no s =\n    Origin.fromString s\n",
        "o : String -> Origin\no s =\n    s |> Origin.fromString\n",
        // The function as a value.
        "o : List String -> List Origin\no xs =\n    List.map Origin.fromString xs\n",
        "f : String -> Origin\nf =\n    Origin.fromString\n",
        "g : String -> String\ng =\n    Origin.fromString >> Origin.toString\n",
        "h : String -> Origin\nh =\n    \\s -> Origin.fromString s\n",
        // A constant is not a literal at the call.
        "base : String\nbase =\n    \"https://a.example\"\n\no : Origin\no =\n    Origin.fromString base\n",
    ] {
        let e = errors(body);
        assert!(
            e.iter().any(|m| m.starts_with("[E2023]") && m.contains("string literal only")),
            "want [E2023], got {e:#?}\n--- program ---\n{body}"
        );
    }
}

#[test]
fn from_env_and_at_type_check() {
    let e = errors(
        "api : Origin\napi =\n    Origin.fromEnv \"API_URL\"\n\n\
         req : String -> Http.HttpRequest\nreq id =\n    Http.atOrigin api [ \"v1\", id ] |> Http.withQuery [ ( \"q\", id ) ]\n\n\
         text : String\ntext =\n    Origin.toString (Origin.fromString \"https://a.example\")\n",
    );
    assert!(e.is_empty(), "{e:#?}");
}
