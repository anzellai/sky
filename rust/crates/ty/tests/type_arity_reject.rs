//! Resolve-time reject of an UNKNOWN qualified kernel member, and the positive
//! A type applied to more (or fewer) type arguments than it takes is a type
//! error (#353). `Server.Request Int`, a bare `Request Int` and
//! `App.Response String` type-checked through v0.32.1 although
//! `Sky.Http.Server.Request` and `Response` take no type parameters: the
//! extra argument was dropped.

use hir::SourceDb;
use std::path::{Path, PathBuf};
fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() {
            return dir;
        }
        if !dir.pop() {
            panic!("could not locate repo root (no sky-stdlib ancestor)");
        }
    }
}

fn collect_sky(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        let skip = p.components().any(|c| {
            matches!(
                c.as_os_str().to_str(),
                Some("sky-out") | Some(".skycache") | Some(".skydeps")
            )
        });
        if skip {
            continue;
        }
        if p.is_dir() {
            collect_sky(&p, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("sky") {
            out.push(p);
        }
    }
}

fn load_stdlib(root: &Path) -> Vec<(String, syntax::Parse)> {
    let mut files = Vec::new();
    collect_sky(&root.join("sky-stdlib"), &mut files);
    let mut out = Vec::new();
    for path in files {
        let Ok(src) = std::fs::read_to_string(&path) else {
            continue;
        };
        let parse = syntax::parse(&src, base::FileId(0));
        let name = parse
            .tree()
            .module_header()
            .and_then(|h| h.name())
            .map(|n| n.text())
            .filter(|s| !s.is_empty())
            .unwrap_or_default();
        out.push((name, parse));
    }
    out
}

/// Errors (code, message) of a `Main` checked with the stdlib and `extra`
/// project modules.
fn errors_with(extra: &[(&str, &str)], main_src: &str) -> Vec<(String, String)> {
    let root = repo_root();
    let mut db = SourceDb::new();
    for (n, parse) in &load_stdlib(&root) {
        db.add_module(n, parse.clone());
    }
    let mut ids = Vec::new();
    for (n, src) in extra {
        ids.push(db.add_module(n, syntax::parse(src, base::FileId(0))));
    }
    ids.push(db.add_module("Main", syntax::parse(main_src, base::FileId(0))));
    ty::check_modules(&db, &ids)
        .diagnostics
        .iter()
        .filter(|d| d.severity == diagnostics::Severity::Error)
        .map(|d| (d.code.0.clone(), d.message.clone()))
        .collect()
}

fn main_with(imports: &str, anno: &str) -> String {
    format!(
        "module Main exposing (main, f)\n\
         import Std.Log exposing (println)\n{imports}\n\n\
         f : {anno} -> Int\nf x =\n    0\n\n\
         main =\n    println \"ok\"\n"
    )
}

/// The errors of `f : <anno> -> Int` under `imports`, with `extra` modules.
fn arity_errors(extra: &[(&str, &str)], imports: &str, anno: &str) -> Vec<(String, String)> {
    errors_with(extra, &main_with(imports, anno))
}

const LIB: &str = "module Lib exposing (Point, Box(..))\n\n\
    type alias Point =\n    { x : Int }\n\n\
    type Box a\n    = Box a\n";

#[test]
fn a_type_argument_on_a_type_that_takes_none_is_an_error() {
    for (extra, imports, anno, name) in [
        (
            &[("Lib", LIB)][..],
            "import Lib exposing (Point)",
            "Point Int",
            "Point",
        ),
        (
            &[("Lib", LIB)][..],
            "import Lib as L",
            "L.Point String",
            "Point",
        ),
        (&[][..], "", "Request Int", "Request"),
        (
            &[][..],
            "import Sky.Http.Server as Server",
            "Server.Request Int",
            "Request",
        ),
        (
            &[][..],
            "import Std.App as App",
            "App.Response String",
            "Response",
        ),
    ] {
        let errs = arity_errors(extra, imports, anno);
        assert_eq!(errs.len(), 1, "`{anno}`: exactly one error: {errs:?}");
        assert!(
            errs[0].1.contains(&format!(
                "`{name}` takes 0 type arguments, but `{anno}` gives it 1"
            )),
            "`{anno}`: {errs:?}"
        );
    }
}

#[test]
fn a_type_with_too_many_or_too_few_arguments_is_an_error() {
    for (anno, want) in [
        (
            "L.Box Int String",
            "`Box` takes 1 type argument, but `L.Box Int String` gives it 2",
        ),
        (
            "L.Box",
            "`Box` takes 1 type argument, but `L.Box` gives it 0",
        ),
    ] {
        let errs = arity_errors(&[("Lib", LIB)], "import Lib as L", anno);
        assert_eq!(errs.len(), 1, "`{anno}`: exactly one error: {errs:?}");
        assert!(errs[0].1.contains(want), "`{anno}`: {errs:?}");
    }
}

#[test]
fn a_type_with_its_own_number_of_arguments_checks() {
    for (extra, imports, anno) in [
        (&[("Lib", LIB)][..], "import Lib as L", "L.Point"),
        (&[("Lib", LIB)][..], "import Lib as L", "L.Box Int"),
        (&[][..], "", "Request"),
        (
            &[][..],
            "import Sky.Http.Server as Server",
            "Server.Request",
        ),
        (&[][..], "import Std.App as App", "App.Response"),
        (
            &[][..],
            "import Sky.Core.Dict as Dict",
            "Dict.Dict String Int",
        ),
        (&[][..], "", "Maybe (List Int)"),
        (&[][..], "", "Result Error Int"),
        (&[][..], "", "Task Error ()"),
    ] {
        let errs = arity_errors(extra, imports, anno);
        assert!(errs.is_empty(), "`{anno}`: {errs:?}");
    }
}

/// The arity check reads a type's declared arity once per type, not once per
/// mention. `module_exports` is not memoised, and an uncached lookup per bare
/// kernel type name read the exports of every stdlib module for each mention:
/// the type checker's tests ran about three times slower in CI.
#[test]
fn the_arity_check_reads_exports_once_per_type_not_once_per_mention() {
    fn calls_for(mentions: usize) -> u64 {
        let root = repo_root();
        let mut db = SourceDb::new();
        for (n, parse) in &load_stdlib(&root) {
            db.add_module(n, parse.clone());
        }
        let mut src =
            String::from("module Main exposing (main)\nimport Std.Log exposing (println)\n\n");
        for i in 0..mentions {
            src.push_str(&format!(
                "f{i} : Request -> Response -> Int\nf{i} r s =\n    0\n\n"
            ));
        }
        src.push_str("main =\n    println \"ok\"\n");
        let main = db.add_module("Main", syntax::parse(&src, base::FileId(0)));
        let before = db.module_exports_calls();
        let _ = hir::SkyDb::resolve(&db, main);
        db.module_exports_calls() - before
    }
    let few = calls_for(5);
    let many = calls_for(200);
    assert!(
        many <= few + 20,
        "resolving 400 more bare kernel type mentions computed module exports \
         {} more times ({few} for 10 mentions, {many} for 400)",
        many - few
    );
}
