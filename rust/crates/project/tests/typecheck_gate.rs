//! Driver-level accept/reject regression (the test whose ABSENCE let the bug
//! ship): the shipped `sky check`/`build`/`run` pipeline never invoked
//! `ty::check_modules`, so ill-typed programs the Haskell oracle rejects were
//! accepted (and, for `bad : Int = "text" + 1`, emitted Go that panics at
//! runtime). The `xtask reject` + `ty` unit gates tested `check_modules` in
//! ISOLATION and could not catch this — the hole was in the *driver seam*.
//!
//! This test drives the REAL `project::build_example` entry point (the exact
//! function `sky` calls) on an ill-typed project and asserts the driver
//! halts BEFORE emit — so no Go is written and `go build` never runs. It needs
//! no `go` toolchain because a type error short-circuits ahead of emission.

use project::{build_example, BuildOptions};
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() {
            return dir;
        }
        assert!(
            dir.pop(),
            "could not locate repo root (no sky-stdlib ancestor)"
        );
    }
}

/// Materialise a throwaway single-module project under a unique temp dir and
/// return its path. The caller owns cleanup.
fn scratch_project(tag: &str, main_src: &str) -> PathBuf {
    let uniq = format!(
        "sky-typecheck-gate-{tag}-{}-{}",
        (u64::from(std::process::id()) << 32) | {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        },
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(uniq);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"typecheck-gate\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src").join("Main.sky"), main_src).unwrap();
    dir
}

fn opts_for(repo: &Path, project: &Path, out: &Path) -> BuildOptions {
    BuildOptions {
        repo_root: repo.to_path_buf(),
        example_dir: project.to_path_buf(),
        out_dir_name: "sky-out-test".to_string(),
        out_dir_abs: Some(out.to_path_buf()),
        run: false,
        stdin: None,
        entry_module: None,
        progress: false,
        embed_bundle: None,
        wasm: false,
    }
}

/// An ill-typed program (`1 + "x"`) is REJECTED by the driver: no emit, no
/// `go build`, and the note carries the `[E2001]` type-mismatch diagnostic.
#[test]
fn driver_rejects_int_plus_string() {
    let repo = repo_root();
    let project = scratch_project(
        "arith",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\
         main =\n    println (String.fromInt (1 + \"x\"))\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));

    assert!(
        !report.emitted,
        "driver EMITTED an ill-typed program (`1 + \"x\"`) — the type gate is not wired in; note: {}",
        report.note
    );
    assert!(!report.go_build_ok, "go build must not run on a type error");
    assert!(
        report.note.contains("TYPE ERROR") && report.note.contains("[E2001]"),
        "expected an [E2001] type-mismatch diagnostic in the note, got: {}",
        report.note
    );
    // No `main.go` should have been written (emit is downstream of the gate).
    assert!(
        !out.join("main.go").exists(),
        "no Go should be emitted for a rejected program"
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// The annotated `bad : Int = "text" + 1` case — the one that emitted
/// runtime-panicking Go — is likewise rejected before emit.
#[test]
fn driver_rejects_annotated_string_plus_int() {
    let repo = repo_root();
    let project = scratch_project(
        "annot",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\
         bad : Int\n\
         bad =\n    \"text\" + 1\n\n\
         main =\n    println (String.fromInt bad)\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));

    assert!(
        !report.emitted,
        "driver EMITTED annotated `bad : Int = \"text\" + 1`; note: {}",
        report.note
    );
    assert!(
        report.note.contains("TYPE ERROR") && report.note.contains("[E2001]"),
        "expected [E2001] in note, got: {}",
        report.note
    );
    // Defect-1 regression: the E2001 caret must anchor at the offending RHS
    // expression, NOT the binding head. `bad =` is on line 7 and the RHS
    // `"text" + 1` is on line 8 — so the header location must read `:8:` (the
    // RHS line), the source-context window must show the `bad =` line above it,
    // and the caret must sit under a source line that carries `"text"`.
    assert!(
        report.note.contains("src/Main.sky:8:"),
        "E2001 caret must anchor on the RHS line (8), not the binding head; note: {}",
        report.note
    );
    assert!(
        report.note.contains("bad ="),
        "the context window should include the `bad =` line above the caret; note: {}",
        report.note
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// A non-exhaustive `case` (missing the `Nothing` arm) is REJECTED by the driver
/// with `[E3001]` — matching the Haskell oracle (exit 1). Sky treats a
/// non-exhaustive match as a HARD error; accepting it would emit Go that panics
/// at runtime the moment the missing arm is hit ("if it compiles it works").
#[test]
fn driver_rejects_non_exhaustive_case() {
    let repo = repo_root();
    let project = scratch_project(
        "nonexhaustive",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\
         main =\n    case Just 5 of\n        Just n -> println (String.fromInt n)\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));

    assert!(
        !report.emitted,
        "driver EMITTED a non-exhaustive `case` — the exhaustiveness gate is not wired in; note: {}",
        report.note
    );
    assert!(
        !report.go_build_ok,
        "go build must not run on an exhaustiveness error"
    );
    assert!(
        report.note.contains("MISSING PATTERNS"),
        "expected an [E3001] non-exhaustive diagnostic in the note, got: {}",
        report.note
    );
    assert!(
        !out.join("main.go").exists(),
        "no Go should be emitted for a non-exhaustive program"
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// The same match with an added wildcard `_ -> …` arm is EXHAUSTIVE and reaches
/// emission — proving the exhaustiveness gate does not over-reject (a covering
/// head suppresses the E3001).
#[test]
fn driver_accepts_exhaustive_case_with_wildcard() {
    let repo = repo_root();
    let project = scratch_project(
        "exhaustive-wildcard",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\
         main =\n    case Just 5 of\n        Just n -> println (String.fromInt n)\n        _ -> println \"none\"\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));

    assert!(
        report.emitted,
        "driver failed to emit an EXHAUSTIVE `case` (wildcard arm present) — the exhaustiveness gate over-rejects; note: {}",
        report.note
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// A well-typed program passes the type gate and reaches emission (the gate does
/// not over-reject). We stop at `emitted` rather than asserting `go build`
/// success so the test needs no `go` toolchain.
#[test]
fn driver_accepts_well_typed_and_emits() {
    let repo = repo_root();
    let project = scratch_project(
        "ok",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\
         main =\n    println (String.fromInt (1 + 2))\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));

    assert!(
        report.emitted,
        "driver failed to emit a WELL-TYPED program — the type gate over-rejects; note: {}",
        report.note
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// A point-free (arity-0) function-valued top-level def applied at a call site
/// (`inc = mkAdder 1` then `inc 41`) must EMIT and `go build`. The lowerer used
/// to wrap the already-forced CAF in an empty call → `Main_inc()()(41)`, which
/// `go build` rejects — a `sky check ≢ go build` hole.
#[test]
fn driver_pointfree_def_go_builds() {
    let repo = repo_root();
    let project = scratch_project(
        "pointfree",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\
         mkAdder : Int -> Int -> Int\n\
         mkAdder n =\n    \\m -> n + m\n\n\
         inc : Int -> Int\n\
         inc =\n    mkAdder 1\n\n\
         main =\n    println (String.fromInt (inc 41))\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));
    assert!(
        report.emitted && report.go_build_ok,
        "point-free def must emit AND go build (was `Main_inc()()(41)`); note: {}",
        report.note
    );
    let _ = std::fs::remove_dir_all(&project);
}

/// A `let` group with an out-of-source-order forward reference
/// (`a = b + 1` before `b = 5`) must EMIT and `go build`. Sky allows the
/// forward reference; the lowerer used to emit the defs in source order, so Go
/// saw `v_a := v_b + 1` before `v_b` was declared (`undefined: v_1`). The
/// dependency topo-sort now emits `b` first.
#[test]
fn driver_let_forward_ref_go_builds() {
    let repo = repo_root();
    let project = scratch_project(
        "let-forward",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\
         compute : Int -> Int\n\
         compute n =\n    let\n        c = a + b\n        a = n + 1\n        b = a * 2\n    in\n    c\n\n\
         main =\n    let\n        x = y + 1\n        y = 5\n    in\n    println (String.fromInt (x + compute 10))\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));
    assert!(
        report.emitted && report.go_build_ok,
        "forward-ref let must emit AND go build (was `undefined: v_N`); note: {}",
        report.note
    );
    let _ = std::fs::remove_dir_all(&project);
}

/// A `case` on a `Char` with char-literal patterns must EMIT and `go build`.
/// `Char` lowers to Go `rune`, but char literals + patterns used to lower to Go
/// string literals, so `go build` rejected `_subj == "a"` (rune vs string) — a
/// check≡build violation. Char literals/patterns now lower to `rune(<cp>)`.
#[test]
fn driver_char_pattern_go_builds() {
    let repo = repo_root();
    let project = scratch_project(
        "char-pat",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.String as String\n\
         import Std.Log exposing (println)\n\n\
         classify : Char -> String\n\
         classify c =\n    case c of\n        'a' -> \"ay\"\n        _ -> \"other\"\n\n\
         firstOf : String -> String\n\
         firstOf s =\n    case String.toList s of\n        c :: _ -> classify c\n        [] -> \"empty\"\n\n\
         main =\n    let\n        _ = println (classify 'a')\n    in\n    println (firstOf \"abc\")\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));
    assert!(
        report.emitted && report.go_build_ok,
        "char-literal case must emit AND go build (was `_subj == \"a\"` rune/string clash); note: {}",
        report.note
    );
    let _ = std::fs::remove_dir_all(&project);
}

/// A partially-applied kernel (`String.append "hi "` — 1 arg to the 2-arg
/// `rt.String_append`) must EMIT and `go build`. The Go symbol isn't curried, so
/// a direct under-applied call was `not enough arguments`; the lowerer now
/// eta-expands it into a closure. Crucially, the eta-expansion is driven by the
/// kernel's RUNTIME param count (`abi_guard::runtime_arities`), not the curried
/// HM type — so a FULL application of a function-returning kernel (whose HM type
/// has more arrows than the runtime has params, e.g. a `Handler`-returning
/// middleware) is NOT mis-eta-expanded into an over-application. The full-app
/// side is covered by `examples/36-composite-server` in the build-run sweep;
/// this test locks the partial-app side.
#[test]
fn driver_kernel_partial_application_go_builds() {
    let repo = repo_root();
    let project = scratch_project(
        "kernel-partial",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.List as List\n\
         import Std.Log exposing (println)\n\n\
         main =\n    let\n        g = String.append \"hi \"\n        tagged = List.map (String.append \">> \") [\"a\", \"b\"]\n    in\n    let\n        _ = println (g \"bob\")\n    in\n    println (String.join \", \" tagged)\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));
    assert!(
        report.emitted && report.go_build_ok,
        "partial kernel application must emit AND go build (was `not enough arguments`); note: {}",
        report.note
    );
    let _ = std::fs::remove_dir_all(&project);
}

/// Negative-literal `case` patterns must match their actual value — the prior
/// resolver stub lowered EVERY `-N` pattern to `Int(0)` (`_subj == 0`), a silent
/// miscompile: `case n of -1 -> …` never matched `-1` and wrongly matched `0`.
/// This BUILDS + RUNS the program and asserts the runtime output, since the bug
/// type-checks and `go build`s clean (the worst class — only visible at runtime).
#[test]
fn driver_negative_literal_patterns_match_at_runtime() {
    let repo = repo_root();
    let project = scratch_project(
        "neg-pat",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\
         sign : Int -> String\n\
         sign n =\n    case n of\n        -1 -> \"neg-one\"\n        -5 -> \"neg-five\"\n        _ -> \"other\"\n\n\
         main =\n    let\n        _ = println (sign 0)\n        _ = println (sign (-1))\n        _ = println (sign (-5))\n    in\n    println (sign 7)\n",
    );
    let out = project.join("sky-out-test");
    let opts = BuildOptions {
        run: true,
        ..opts_for(&repo, &project, &out)
    };
    let report = build_example(&opts);
    let stdout = report.run_stdout.clone().unwrap_or_default();
    assert!(
        report.go_build_ok && report.run_ok == Some(true),
        "neg-pattern program must build + run; note: {} stderr: {:?}",
        report.note,
        report.run_stderr
    );
    // Order: sign 0 -> other, sign -1 -> neg-one, sign -5 -> neg-five, sign 7 -> other.
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        vec!["other", "neg-one", "neg-five", "other"],
        "negative patterns matched wrong values (was all `== 0`); stdout: {stdout:?}"
    );
    let _ = std::fs::remove_dir_all(&project);
}

/// `build_example`'s inline run (the `xtask build-run` gate's CLI run) must run
/// the program from the PROJECT folder, as `sky run` does (`app_run_cwd`), not
/// from the output folder. It ran from the output folder, so a program reading
/// a project-relative file (`examples/68-ai-dataset` reads
/// `data/tickets.jsonl`) failed under the gate yet worked for a user. The
/// output folder here sits INSIDE the project, like the gate's `sky-out-rust/`.
#[test]
fn driver_inline_run_uses_the_project_dir_as_cwd() {
    let repo = repo_root();
    let project = scratch_project(
        "run-cwd",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.File as File\n\
         import Sky.Core.Task as Task\n\
         import Std.Log exposing (println)\n\n\
         main =\n    File.readFile \"data/greeting.txt\"\n        |> Task.andThen println\n        |> Task.onError (\\_ -> println \"read-failed\")\n",
    );
    std::fs::create_dir_all(project.join("data")).unwrap();
    std::fs::write(project.join("data/greeting.txt"), "hello-from-project").unwrap();
    let out = project.join("sky-out-rust");
    let opts = BuildOptions {
        run: true,
        ..opts_for(&repo, &project, &out)
    };
    let report = build_example(&opts);
    assert!(
        report.go_build_ok && report.run_ok == Some(true),
        "run-cwd program must build + run; note: {} stderr: {:?}",
        report.note,
        report.run_stderr
    );
    let stdout = report.run_stdout.clone().unwrap_or_default();
    assert_eq!(
        stdout.trim(),
        "hello-from-project",
        "the inline run did not resolve a project-relative path (cwd was not the project dir); stdout: {stdout:?}"
    );
    let _ = std::fs::remove_dir_all(&project);
}

/// Prelude `min` / `max` / `compare` must build AND run — they were registered
/// as valid HIR kernel names (so they type-checked) but had no codegen mapping
/// (`min`/`max` absent; `compare` → non-existent `rt.Basics_compare`), so a
/// well-typed `min 3 5` passed `sky check` then failed `go build` [E4005] — a
/// check≡build violation for documented primitives. (Since v0.35.0 `compare`
/// is Sky source returning an `Order`.)
#[test]
fn driver_prelude_min_max_compare_build_and_run() {
    let repo = repo_root();
    let project = scratch_project(
        "min-max-compare",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\
         main =\n    let\n        _ = println (String.fromInt (min 3 5))\n        _ = println (String.fromInt (max 3 5))\n    in\n    case compare 5 3 of\n        GT ->\n            println \"GT\"\n\n        _ ->\n            println \"not GT\"\n",
    );
    let out = project.join("sky-out-test");
    let opts = BuildOptions {
        run: true,
        ..opts_for(&repo, &project, &out)
    };
    let report = build_example(&opts);
    assert!(
        report.go_build_ok && report.run_ok == Some(true),
        "min/max/compare must build + run (was E4005); note: {} stderr: {:?}",
        report.note,
        report.run_stderr
    );
    assert_eq!(
        report
            .run_stdout
            .clone()
            .unwrap_or_default()
            .lines()
            .collect::<Vec<_>>(),
        vec!["3", "5", "GT"],
        "min 3 5=3, max 3 5=5, compare 5 3=GT; stdout: {:?}",
        report.run_stdout
    );
    let _ = std::fs::remove_dir_all(&project);
}

/// The entry module is derived from the file's `module <Name>` header, NOT
/// hardcoded to `Main`. A project whose entry declares `module App` must build
/// (the oracle builds it fine); the pre-fix driver hardcoded `n == "Main"` and
/// rejected it with `no entry module named Main`. `BuildOptions.entry_module`
/// carries the CLI-derived header name.
#[test]
fn driver_honours_non_main_entry_module() {
    let repo = repo_root();
    // A single-module project whose entry file declares `module App`, not Main.
    let uniq = format!(
        "sky-entry-mod-{}-{}",
        (u64::from(std::process::id()) << 32) | {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        },
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let project = std::env::temp_dir().join(uniq);
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(
        project.join("sky.toml"),
        "name = \"entry-mod\"\nversion = \"0.1.0\"\nentry = \"src/App.sky\"\n",
    )
    .unwrap();
    std::fs::write(
        project.join("src").join("App.sky"),
        "module App exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\
         main =\n    println \"from App\"\n",
    )
    .unwrap();

    let out = project.join("sky-out-test");
    let opts = BuildOptions {
        entry_module: Some("App".to_string()),
        progress: false,
        ..opts_for(&repo, &project, &out)
    };
    let report = build_example(&opts);
    assert!(
        report.emitted,
        "driver rejected a non-`Main` entry module (`module App`) — entry detection is still hardcoded to Main; note: {}",
        report.note
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// A `case` whose only arm is a wildcard (`case n of _ -> …`) never reads the
/// subject. The lowerer used to unconditionally bind `_subj := subj`, so Go
/// rejected it (`declared and not used: _subj`) — valid Sky emitted un-buildable
/// Go, a `sky check ≢ go build` hole. It must now EMIT and `go build` cleanly
/// (the subject is `_ = subj`-discarded when unread).
#[test]
fn driver_wildcard_case_subject_go_builds() {
    let repo = repo_root();
    let project = scratch_project(
        "wildcase",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\
         g : Int -> Int\n\
         g n =\n    case n of\n        _ ->\n            7\n\n\
         main =\n    println (String.fromInt (g 3))\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));

    assert!(
        report.emitted,
        "well-typed wildcard-case program failed to emit; note: {}",
        report.note
    );
    assert!(
        report.go_build_ok,
        "`sky check ≢ go build` hole: emitted Go for an all-wildcard `case` did \
         not `go build` (unused `_subj`); note: {}",
        report.note
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// A duplicate top-level binding (`x = 1` then `x = 2`) is REJECTED before emit
/// with `[E1002]`. Sky has no multi-clause definitions; the oracle rejects such
/// a program (at `go build`: "x redeclared in this block"). The Rust resolver
/// used to last-wins-overwrite silently — accepting a program `go build`
/// refuses. This is the confirmed driver-seam gap this batch closes.
#[test]
fn driver_rejects_duplicate_toplevel_binding() {
    let repo = repo_root();
    let project = scratch_project(
        "dupbind",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\
         x = 1\n\
         x = 2\n\n\
         main =\n    println (String.fromInt x)\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));

    assert!(
        !report.emitted,
        "driver EMITTED a duplicate top-level binding (`x` twice) — the name gate is not wired in; note: {}",
        report.note
    );
    assert!(
        !report.go_build_ok,
        "go build must not run on a redefinition"
    );
    assert!(
        report.note.contains("DUPLICATE DEFINITION"),
        "expected an [E1002] duplicate-definition diagnostic in the note, got: {}",
        report.note
    );
    assert!(
        !out.join("main.go").exists(),
        "no Go should be emitted for a redefined binding"
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// A non-linear parameter list (`f x x = …`) is REJECTED before emit with
/// `[E1003]` — the oracle rejects it at `go build` ("x redeclared").
#[test]
fn driver_rejects_duplicate_param() {
    let repo = repo_root();
    let project = scratch_project(
        "dupparam",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\
         f x x =\n    x\n\n\
         main =\n    println (String.fromInt (f 1 2))\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));

    assert!(
        !report.emitted,
        "driver EMITTED a non-linear param list (`f x x`); note: {}",
        report.note
    );
    assert!(
        report.note.contains("DUPLICATE PATTERN VARIABLE"),
        "expected [E1003] in note, got: {}",
        report.note
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// A user ADT shadowing a Prelude name (`type Result a = Just a | Nothing`) is
/// REJECTED before emit with `[E1004]` — the oracle rejects it at canonicalise
/// time (audit §3.2).
#[test]
fn driver_rejects_prelude_shadow_adt() {
    let repo = repo_root();
    let project = scratch_project(
        "shadow",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\
         type Result a\n    = Just a\n    | Nothing\n\n\
         main =\n    println \"hi\"\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));

    assert!(
        !report.emitted,
        "driver EMITTED an ADT shadowing Prelude `Result`/`Just`/`Nothing`; note: {}",
        report.note
    );
    assert!(
        report.note.contains("SHADOWED NAME"),
        "expected [E1004] in note, got: {}",
        report.note
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// A literal-only `case` with no catch-all is REJECTED before emit with
/// `[E3001]` — an infinite-domain (Int) match can never be exhaustive without a
/// covering arm; the oracle rejects it ("Non-exhaustive patterns").
#[test]
fn driver_rejects_nonexhaustive_literal_case() {
    let repo = repo_root();
    let project = scratch_project(
        "litcase",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\
         name n =\n    case n of\n        1 -> \"one\"\n        2 -> \"two\"\n\n\
         main =\n    println (name 1)\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));

    assert!(
        !report.emitted,
        "driver EMITTED a literal-only `case` with no catch-all; note: {}",
        report.note
    );
    assert!(
        report.note.contains("MISSING PATTERNS"),
        "expected [E3001] in note, got: {}",
        report.note
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// Legitimate lexical shadowing (an inner lambda re-using an outer param name)
/// is NOT a duplicate binder — the linearity gate flags only intra-group
/// duplicates. This program reaches emission (proves no over-rejection).
#[test]
fn driver_accepts_nested_shadowing() {
    let repo = repo_root();
    let project = scratch_project(
        "shadow-ok",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\
         f x =\n    (\\x -> x + 1) x\n\n\
         main =\n    println (String.fromInt (f 5))\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));

    assert!(
        report.emitted,
        "driver failed to emit a program with legitimate nested shadowing — the linearity gate over-rejects; note: {}",
        report.note
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// A partial operator section `(+ 1)` (Sky, like Elm, has operator sections
/// `(+)` since v0.34.4 but no partial ones) is REJECTED before emit with
/// `[E0001]`. The parser RECOVERS from `(+ 1)` and produces an
/// `Expr::Error` node that lowers to Go `nil`; without a parse-error gate
/// `sky check` reported success and `sky run` then panicked `NilDereference`
/// inside `Sky_Core_List_foldl` — a check-clean program crashing at runtime,
/// breaking both oracle parity (the Haskell rejects at exit 1) and
/// `sky check ≡ sky build` ("if it compiles it works"). This is the confirmed
/// driver-seam gap this change closes.
#[test]
fn driver_rejects_parse_error_op_section() {
    let repo = repo_root();
    let project = scratch_project(
        "opsection",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.List as List\n\
         import Std.Log exposing (println)\n\n\
         main =\n    println (String.fromInt (List.foldl (+ 1) 0 [ 1, 2, 3 ]))\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));

    assert!(
        !report.emitted,
        "driver EMITTED a program with a partial operator section `(+ 1)` — the parse-error gate is not wired in; note: {}",
        report.note
    );
    assert!(
        !report.go_build_ok,
        "go build must not run on a parse error"
    );
    assert!(
        report.note.contains("PARSE ERROR"),
        "expected an [E0001] parse-error diagnostic in the note, got: {}",
        report.note
    );
    assert!(
        !out.join("main.go").exists(),
        "no Go should be emitted for a program with a parse error"
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// The corrected program — a real `add` binding in place of the `(+)` section —
/// parses clean and reaches emission (proves the parse-error gate does not
/// over-reject: with 0 error nodes, well-formed code is unaffected).
#[test]
fn driver_accepts_corrected_named_fn_and_emits() {
    let repo = repo_root();
    let project = scratch_project(
        "opsection-fixed",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.List as List\n\
         import Std.Log exposing (println)\n\n\
         add a b =\n    a + b\n\n\
         main =\n    println (String.fromInt (List.foldl add 0 [ 1, 2, 3 ]))\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));

    assert!(
        report.emitted,
        "driver failed to emit a WELL-FORMED program (real `add` instead of `(+)`) — the parse-error gate over-rejects; note: {}",
        report.note
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// F5 eta-expansion lock — a lambda spine that bottoms out in a func VALUE (not
/// a nested-lambda node) when the declared curried type carries MORE arrows than
/// the lambda binds. `makeF a = \_ -> add1` (where `add1 : Int -> Int`) has the
/// body `add1` — a func value, not a `\… -> …` node — so the `lower_lambda`
/// spine-absorption loop breaks early. Pre-fix the emitted closure had FEWER
/// params than the declared flat `func(any,int) int` type AND forced the
/// func-value body through the final scalar codomain via a spurious
/// `rt.AsInt(Main_add1)` — a runtime `TypeMismatch` panic (`rt.AsInt: … got
/// func(int) int`) the Haskell oracle never produces (it builds + runs → `3`).
///
/// The fix ETA-EXPANDS: it synthesises the missing params and APPLIES the body
/// (a func value) to them, so the emitted closure is `func(_ any, _eta0 int) int
/// { return Main_add1(_eta0) }` — arity matches the declared flat func type and
/// the func-value body is called, not coerced to a scalar. This is the
/// residual-half companion to `examples/41-nested-curry` (audit #7b), which
/// locks the nested-lambda-chain case.
#[test]
fn driver_eta_expands_func_value_lambda_body() {
    let repo = repo_root();
    let project = scratch_project(
        "eta-func-value",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\
         add1 : Int -> Int\n\
         add1 x =\n    x + 1\n\n\
         makeF : Int -> Int -> (Int -> Int)\n\
         makeF a =\n    \\_ -> add1\n\n\
         main =\n    println (String.fromInt (makeF 1 5 2))\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));

    assert!(
        report.emitted,
        "driver failed to emit the eta-residual program; note: {}",
        report.note
    );
    let go_src = std::fs::read_to_string(out.join("main.go")).unwrap_or_default();
    // The pre-fix bug signature: the func-value body `add1` coerced to a scalar
    // via `rt.AsInt` (→ runtime TypeMismatch panic). Must be gone.
    assert!(
        !go_src.contains("rt.AsInt(Main_add1)"),
        "F5 REGRESSION — the eta-residual func-value body `add1` was coerced to a \
         scalar via rt.AsInt instead of being applied to the eta-expanded params.\n{go_src}"
    );
    // The function-producing stage remains a function result. An eager eta
    // expansion is not required and could delay computation in that stage.
    assert!(
        report.go_build_ok,
        "function-valued lambda body must produce compilable Go: {}",
        report.go_build_stderr
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// A typo of a Sky stdlib module (`Std.Lst` for `Std.List`) must be diagnosed
/// as an unknown Sky module, NOT as a missing Go-FFI package with a "run
/// sky install" hint (which can never fetch a Sky stdlib module). Regression
/// for the real-world sweep finding: the misleading FFI-surface error.
#[test]
fn driver_stdlib_module_typo_is_not_an_ffi_install_hint() {
    let repo = repo_root();
    let project = scratch_project(
        "stdlibtypo",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.Task as Task\n\
         import Std.Lst as L\n\n\
         main =\n    let _ = L.length [1, 2, 3]\n    in Task.succeed ()\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));

    assert!(
        report.note.contains("unknown Sky module") && report.note.contains("Std.Lst"),
        "expected an unknown-Sky-module diagnostic, got: {}",
        report.note
    );
    assert!(
        !report.note.contains("Run `sky install`"),
        "a Sky-namespaced typo must NOT suggest `sky install` (it can't fetch stdlib); note: {}",
        report.note
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// Elm semantics: a consumer cannot import a name the source module does not
/// expose. `Helper` exposes only `publicFn`; importing `privateFn` must be a
/// hard [E1011] error (was silently accepted — the export list wasn't enforced).
#[test]
fn driver_rejects_import_of_non_exported_name() {
    let repo = repo_root();
    let project = scratch_project(
        "notexposed",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.Task as Task\n\
         import Std.Log exposing (println)\n\
         import Helper exposing (publicFn, privateFn)\n\n\
         main =\n    let _ = println (String.fromInt (publicFn 10))\n    in Task.succeed ()\n",
    );
    // A sibling module that keeps `privateFn` module-private.
    std::fs::write(
        project.join("src").join("Helper.sky"),
        "module Helper exposing (publicFn)\n\n\
         publicFn : Int -> Int\n\
         publicFn x =\n    x + 1\n\n\
         privateFn : Int -> Int\n\
         privateFn x =\n    x * 2\n",
    )
    .unwrap();

    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));

    assert!(
        report.note.contains("[E1011]") && report.note.contains("does not expose"),
        "expected an [E1011] not-exposed diagnostic, got: {}",
        report.note
    );
    assert!(
        report.note.contains("privateFn") && report.note.contains("Helper"),
        "diagnostic should name the module and the private name; got: {}",
        report.note
    );
    // publicFn (legitimately exposed) must NOT be flagged.
    assert!(
        !report.note.contains("does not expose `publicFn`"),
        "publicFn is exported and must not be flagged; got: {}",
        report.note
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// sky.toml `bin` renames the output binary: `go build -o <bin>` and the
/// artifact lands at `<out>/<bin>` (not the hardcoded `app`).
#[test]
fn driver_bin_key_renames_output_binary() {
    let repo = repo_root();
    let project = scratch_project(
        "binkey",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.Task as Task\n\
         import Std.Log exposing (println)\n\n\
         main =\n    let _ = println \"hi\"\n    in Task.succeed ()\n",
    );
    std::fs::write(
        project.join("sky.toml"),
        "name = \"binkey\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\nbin = \"myserver\"\n",
    )
    .unwrap();
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));

    assert!(
        report.go_build_ok,
        "build must succeed; note: {}",
        report.note
    );
    assert!(
        out.join("myserver").is_file(),
        "binary must be produced at <out>/myserver (the sky.toml `bin`)"
    );
    assert!(
        !out.join("app").is_file(),
        "the hardcoded `app` name must NOT be produced when `bin` is set"
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// sky.toml `root` relocates module discovery: a project whose sources live in
/// `lib/` (not `src/`) builds when `root = "lib"`.
#[test]
fn driver_source_root_relocates_discovery() {
    let repo = repo_root();
    // Build a project by hand with sources under `lib/` instead of `src/`.
    let uniq = format!("sky-srcroot-{}", std::process::id());
    let project = std::env::temp_dir().join(uniq);
    std::fs::create_dir_all(project.join("lib")).unwrap();
    std::fs::write(
        project.join("sky.toml"),
        "name = \"srcroot\"\nversion = \"0.1.0\"\nentry = \"lib/Main.sky\"\nroot = \"lib\"\n",
    )
    .unwrap();
    std::fs::write(
        project.join("lib").join("Main.sky"),
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.Task as Task\n\
         import Std.Log exposing (println)\n\
         import Helper exposing (greet)\n\n\
         main =\n    let _ = println (greet \"x\")\n    in Task.succeed ()\n",
    )
    .unwrap();
    std::fs::write(
        project.join("lib").join("Helper.sky"),
        "module Helper exposing (greet)\n\n\
         greet : String -> String\n\
         greet name =\n    \"hi \" ++ name\n",
    )
    .unwrap();

    let out = project.join("sky-out-test");
    let mut opts = opts_for(&repo, &project, &out);
    opts.entry_module = Some("Main".to_string());
    let report = build_example(&opts);

    assert!(
        report.go_build_ok,
        "project with sources under lib/ (root=\"lib\") must build; note: {}",
        report.note
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// Regression: a type error must be reported under the file it actually occurs
/// in, even when a `.skydeps` module shares a NAME with a local module.
///
/// A diagnostic span carries the module's `ModuleId`. The display-path map used
/// by the Elm-style renderer USED to be keyed by the `SourceFile`'s `file_id`
/// (a load-order ordinal), on the assumption that `file_id == ModuleId`. That
/// holds for a project with no Sky dependencies, but a dep module that shares a
/// name with a local one makes `add_module` return the EXISTING id on re-add
/// (dedup), shifting `file_id` and `ModuleId` apart for every module loaded
/// after it — so an error resolved to the WRONG file's path (a sibling). Since
/// v0.27.0 that collision is refused before the build (asserted first); the
/// test then renames the dependency's module and asserts the error still names
/// its own file.
#[test]
fn diagnostic_names_correct_file_across_skydep_module_id_shift() {
    let repo = repo_root();
    let uniq = format!(
        "sky-typecheck-gate-skydepshift-{}-{}",
        (u64::from(std::process::id()) << 32) | {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        },
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(uniq);
    let src = dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    // A Sky dependency is declared; its source lives under `.skydeps/<slug>/src/`.
    let slug = "github.com_test_collidedep";
    let dep_src = dir.join(".skydeps").join(slug).join("src");
    std::fs::create_dir_all(&dep_src).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"skydep-shift\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n\
         [dependencies]\n\"github.com/test/collidedep\" = \"v0.1.0\"\n",
    )
    .unwrap();
    // The dep ships a module named `AaShared` …
    std::fs::write(
        dep_src.join("AaShared.sky"),
        "module AaShared exposing (depValue)\n\ndepValue : Int\ndepValue =\n    1\n",
    )
    .unwrap();
    // … and so does the local project (sorts FIRST among locals → the dedup, and
    // thus the file_id/ModuleId shift, applies to every later local module).
    std::fs::write(
        src.join("AaShared.sky"),
        "module AaShared exposing (localValue)\n\nlocalValue : Int\nlocalValue =\n    2\n",
    )
    .unwrap();
    // The module with the type error sorts LAST, so its ModuleId is shifted away
    // from its file_id — the exact condition that misnamed the file pre-fix.
    std::fs::write(
        src.join("ZzBroken.sky"),
        "module ZzBroken exposing (broken)\n\nimport Sky.Core.Prelude exposing (..)\n\n\
         broken : String -> a\nbroken s =\n    42\n",
    )
    .unwrap();
    std::fs::write(
        src.join("Main.sky"),
        "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\nimport AaShared\nimport ZzBroken\n\n\
         main =\n    println (String.fromInt AaShared.localValue)\n",
    )
    .unwrap();

    let out = dir.join("sky-out-test");
    // Since v0.27.0 the colliding module name is refused outright, before the
    // shift can happen: which `AaShared` the program gets would depend on
    // load order.
    let refused = build_example(&opts_for(&repo, &dir, &out));
    assert!(
        refused.note.contains(
            "module AaShared (src/AaShared.sky) has the same name as a module of dependency"
        ),
        "a local module named like a dependency module must be refused, got: {}",
        refused.note
    );
    // The dependency still loads BEFORE every local module, so its modules
    // take the first ids. Name it apart and the misattribution check still
    // holds: the error in the last-loaded module is named under its own file.
    std::fs::remove_file(dep_src.join("AaShared.sky")).unwrap();
    std::fs::write(
        dep_src.join("AaDep.sky"),
        "module AaDep exposing (depValue)\n\ndepValue : Int\ndepValue =\n    1\n",
    )
    .unwrap();
    let report = build_example(&opts_for(&repo, &dir, &out));

    assert!(
        report.note.contains("TYPE ERROR") && report.note.contains("[E2001]"),
        "expected the [E2001] rigid-var error, got: {}",
        report.note
    );
    // The error is in ZzBroken.sky — it MUST be named there, not under a sibling
    // (pre-fix it was reported under `src/Main.sky`, the module whose file_id
    // matched ZzBroken's shifted ModuleId).
    assert!(
        report.note.contains("src/ZzBroken.sky:"),
        "the type error must be reported under its own file src/ZzBroken.sky; note: {}",
        report.note
    );
    assert!(
        !report.note.contains("src/Main.sky:") && !report.note.contains("src/AaShared.sky:"),
        "the type error must NOT be misattributed to a sibling module; note: {}",
        report.note
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #164: two modules that each declare `type alias Model` with DIFFERENT
/// fields must NOT be conflated by the type-checker. Before the HIR-based
/// resolution fix, the bare-name alias table let the second `Model` overwrite
/// the first, so a reference to either resolved to whichever was inserted last
/// — every access to the other's fields became a spurious "record is missing
/// field" error on valid code. The test also exercises an import ALIAS whose
/// qualifier is neither the module name nor a path segment (`import Wrap as
/// Repo` → `Repo.RepoInfo`), the exact shape that a syntactic last-segment
/// heuristic (the reverted v0.18.2 attempt) mis-resolved and that regressed the
/// a private control plane. Correct resolution routes through HIR's resolver, so
/// all three references land on their own module's alias and the project builds.
#[test]
fn issue164_same_named_aliases_in_different_modules_not_conflated() {
    let repo = repo_root();
    let uniq = format!(
        "sky-typecheck-gate-issue164-{}-{}",
        (u64::from(std::process::id()) << 32) | {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        },
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(uniq);
    let src = dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"issue164\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    // Module A: `Model` = { count, label }.
    std::fs::write(
        src.join("PageA.sky"),
        "module PageA exposing (Model, init)\n\n\
         type alias Model =\n    { count : Int\n    , label : String\n    }\n\n\
         init : Model\ninit =\n    { count = 0, label = \"a\" }\n",
    )
    .unwrap();
    // Module B: `Model` under the SAME name but a DIFFERENT shape = { name, active }.
    std::fs::write(
        src.join("PageB.sky"),
        "module PageB exposing (Model, init)\n\n\
         type alias Model =\n    { name : String\n    , active : Bool\n    }\n\n\
         init : Model\ninit =\n    { name = \"b\", active = True }\n",
    )
    .unwrap();
    // A third module whose alias is reached through an import ALIAS in Main.
    std::fs::write(
        src.join("Wrap.sky"),
        "module Wrap exposing (RepoInfo, mk)\n\n\
         type alias RepoInfo =\n    { fullName : String\n    , stars : Int\n    }\n\n\
         mk : RepoInfo\nmk =\n    { fullName = \"x/y\", stars = 3 }\n",
    )
    .unwrap();
    std::fs::write(
        src.join("Main.sky"),
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\
         import PageA as A\nimport PageB as B\n\
         import Wrap as Repo exposing (RepoInfo)\n\n\
         useA : A.Model -> String\nuseA m =\n    m.label\n\n\
         useB : B.Model -> String\nuseB m =\n    m.name\n\n\
         useRepo : RepoInfo -> Int\nuseRepo r =\n    r.stars\n\n\
         main =\n    println (useA A.init ++ \" \" ++ useB B.init ++ \" \" ++ String.fromInt (useRepo Repo.mk))\n",
    )
    .unwrap();

    let out = dir.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &dir, &out));

    assert!(
        !report.note.contains("missing field"),
        "issue #164: same-named aliases were conflated (spurious missing-field \
         error); note: {}",
        report.note
    );
    assert!(
        report.emitted && report.go_build_ok,
        "issue #164: expected type-check + go build to succeed; note: {}, go_stderr: {}",
        report.note,
        report.go_build_stderr
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// #164 FOLLOW-UP (roovo): the sub-module conflation was fixed, but when the
/// IMPORTING module also defines a type with the same name as an imported alias
/// — here a union `Model` in `Main` while `Page.A` exposes an alias `Model` — the
/// two still clashed: `Main`'s union `Model` was expanded via the global bare
/// `aliases` table into `Page.A`'s record, so `( Active PageA.init, Cmd.none )`
/// reported `Model vs record`. The fix protects a name the current module sees as
/// a UNION from that bare-alias fallback. The guard must ALSO keep the legitimate
/// bare-alias leniency working (an un-imported alias resolving only through the
/// global table — verified by the real-app sweep, not expressible minimally
/// here), so this test only pins the union-vs-alias clash.
#[test]
fn issue164_followup_importing_module_union_vs_imported_alias_same_name() {
    let repo = repo_root();
    let uniq = format!(
        "sky-typecheck-gate-issue164f-{}-{}",
        (u64::from(std::process::id()) << 32) | {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        },
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(uniq);
    let src = dir.join("src");
    std::fs::create_dir_all(src.join("Page")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"issue164f\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    // Page.A exposes an ALIAS `Model` (a record).
    std::fs::write(
        src.join("Page").join("A.sky"),
        "module Page.A exposing (Model, init, view)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Ui as Ui\nimport Std.Ui exposing (Element)\n\n\
         type alias Model =\n    { name : String\n    }\n\n\
         init : Model\ninit =\n    { name = \"Page A\" }\n\n\
         view : Model -> Element msg\nview model =\n    Ui.text model.name\n",
    )
    .unwrap();
    // Main defines a UNION `Model` (same bare name) wrapping the imported alias.
    std::fs::write(
        src.join("Main.sky"),
        "module Main exposing (main)\n\n\
         import Page.A as PageA\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Tui as Tui\nimport Std.Cmd as Cmd\nimport Std.Sub as Sub\n\
         import Std.Ui as Ui\nimport Std.Ui exposing (Element)\n\n\
         type Model\n    = Active PageA.Model\n\n\
         type Msg\n    = NoOp\n\n\
         init : () -> ( Model, Cmd Msg )\ninit _ =\n    ( Active PageA.init, Cmd.none )\n\n\
         update : Msg -> Model -> ( Model, Cmd Msg )\nupdate _ model =\n    ( model, Cmd.none )\n\n\
         view : Model -> Element Msg\nview model =\n    case model of\n\n        Active subModel ->\n            PageA.view subModel\n\n\
         main =\n    Tui.app\n        (Tui.config\n            { init = init\n            , update = update\n            , view = view\n            , subscriptions = \\_ -> Sub.none\n            }\n            |> Tui.withOnKey (\\_ -> NoOp)\n        )\n",
    )
    .unwrap();

    let out = dir.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &dir, &out));

    assert!(
        !report.note.contains("vs record") && !report.note.contains("type mismatch"),
        "issue #164-follow: importing module's union `Model` conflated with the \
         imported alias `Model` (spurious `Model vs record`); note: {}",
        report.note
    );
    assert!(
        report.emitted && report.go_build_ok,
        "issue #164-follow: expected type-check + go build to succeed; note: {}, go_stderr: {}",
        report.note,
        report.go_build_stderr
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #166: a record update on an ANNOTATED param, returned in a tuple
/// (`( { model | f = v }, Cmd )` — the TEA update shape), must keep the base's
/// FULL record type. Before the fix, the lowering path (unlike the check path)
/// never seeded the annotated param from its signature, so the update's row
/// stayed open and read back as the NARROW subset of updated fields; codegen
/// emitted that narrow anonymous struct as the tuple's element type and coerced
/// the full record through it, DROPPING every un-updated field. Silent for value
/// fields; for the `Status (List Int)` ADT field here the dropped value is a nil
/// interface, so the next `case` on it panics with `Unreachable`. The guard reads
/// the emitted Go and asserts the tuple return carries the full record `_R`, not
/// a narrowed `rt.T2[struct{…}]`.
#[test]
fn issue166_record_update_on_annotated_param_keeps_full_record() {
    let repo = repo_root();
    let project = scratch_project(
        "i166",
        "module Main exposing (main)\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Cmd as Cmd\n\
         import Std.Log exposing (println)\n\n\
         type Status a = Loading | Loaded a | Failed String\n\n\
         type alias M =\n\
         \x20   { path : String\n\
         \x20   , items : Status (List Int)\n\
         \x20   , adding : Maybe String\n\
         \x20   }\n\n\
         handle : M -> ( M, Cmd msg )\n\
         handle model =\n\
         \x20   ( { model | adding = Just \"\", path = \"x\" }, Cmd.none )\n\n\
         main =\n\
         \x20   let\n\
         \x20       m0 = { path = \"a\", items = Loaded [ 1, 2 ], adding = Nothing }\n\
         \x20       ( m1, _ ) = handle m0\n\
         \x20       report =\n\
         \x20           case m1.items of\n\
         \x20               Loading -> \"loading\"\n\
         \x20               Loaded xs -> \"loaded \" ++ String.fromInt (List.length xs)\n\
         \x20               Failed e -> \"failed \" ++ e\n\
         \x20   in\n\
         \x20   println report\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));

    assert!(
        report.emitted && report.go_build_ok,
        "issue #166: expected type-check + go build to succeed; note: {}, go_stderr: {}",
        report.note,
        report.go_build_stderr
    );
    let go = std::fs::read_to_string(out.join("main.go")).unwrap_or_default();
    // The `handle` update must NOT narrow to an anon struct of only the updated
    // fields (which would drop `items` → nil ADT → runtime `Unreachable` panic).
    assert!(
        !go.contains("rt.T2[struct{"),
        "issue #166: record update narrowed the tuple to an anonymous struct \
         (drops un-updated fields); emitted Go still narrows"
    );
    assert!(
        go.contains("Main_M_R"),
        "issue #166: the update's tuple return must carry the full `Main_M_R` \
         record type"
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// #166 (UNANNOTATED case). The same record-update-in-tuple shape, but `handle`
/// has NO signature, so the checker's sig-seeding can't close the row and — before
/// the call-site harvest — the update narrowed to the subset of updated fields,
/// dropping `items` (an ADT → nil interface → `Unreachable` panic at the next
/// `case`). The fix harvests the CONCRETE record each direct caller passes
/// (`callsite_param_records_query`, demanded when `wants_callsite_harvest`) and
/// closes the open row to it. This guards the consumer-chasing path specifically:
/// the ONLY difference from the annotated test is the missing `handle : M -> …`.
#[test]
fn issue166_record_update_on_unannotated_param_keeps_full_record() {
    let repo = repo_root();
    let project = scratch_project(
        "i166u",
        "module Main exposing (main)\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Cmd as Cmd\n\
         import Std.Log exposing (println)\n\n\
         type Status a = Loading | Loaded a | Failed String\n\n\
         type alias M =\n\
         \x20   { path : String\n\
         \x20   , items : Status (List Int)\n\
         \x20   , adding : Maybe String\n\
         \x20   }\n\n\
         handle model =\n\
         \x20   ( { model | adding = Just \"\", path = \"x\" }, Cmd.none )\n\n\
         main =\n\
         \x20   let\n\
         \x20       m0 = { path = \"a\", items = Loaded [ 1, 2 ], adding = Nothing }\n\
         \x20       ( m1, _ ) = handle m0\n\
         \x20       report =\n\
         \x20           case m1.items of\n\
         \x20               Loading -> \"loading\"\n\
         \x20               Loaded xs -> \"loaded \" ++ String.fromInt (List.length xs)\n\
         \x20               Failed e -> \"failed \" ++ e\n\
         \x20   in\n\
         \x20   println report\n",
    );
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));

    assert!(
        report.emitted && report.go_build_ok,
        "issue #166u: expected type-check + go build to succeed; note: {}, go_stderr: {}",
        report.note,
        report.go_build_stderr
    );
    let go = std::fs::read_to_string(out.join("main.go")).unwrap_or_default();
    assert!(
        !go.contains("rt.T2[struct{"),
        "issue #166u: unannotated record update narrowed the tuple to an anonymous \
         struct (drops un-updated fields); the call-site harvest did not close the row"
    );
    assert!(
        go.contains("Main_M_R"),
        "issue #166u: the update's tuple return must carry the full `Main_M_R` record \
         (harvested from the caller's concrete argument)"
    );

    let _ = std::fs::remove_dir_all(&project);
}

/// Helper: build a single-file program and assert it type-checks AND `go build`
/// succeeds. Used by the boundary-codegen regressions (#161/#162/#163) — these
/// fail in the Haskell oracle too, so they can't be oracle-matched golden
/// examples; a Rust-only build assertion is the regression guard.
fn assert_single_file_builds(tag: &str, main_src: &str) {
    let repo = repo_root();
    let project = scratch_project(tag, main_src);
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));
    assert!(
        report.emitted && report.go_build_ok,
        "[{tag}] expected type-check + go build to succeed; note: {}, go_stderr: {}",
        report.note,
        report.go_build_stderr
    );
    let _ = std::fs::remove_dir_all(&project);
}

/// The `<main>` HTML landmark is `Std.Html.mainNode`, not `main` — a binding
/// named `main` collided with every program's own `main` entry point (`import
/// Std.Html exposing (main)` + a program `main` resolves the bare `main` to the
/// entry, so `main [..]` fails with an arity mismatch). This builds an app that
/// exposes `mainNode` unqualified alongside a program `main` — the shape that used
/// to break — and asserts it compiles + `go build`s.
#[test]
fn html_main_landmark_is_mainnode_no_entrypoint_collision() {
    assert_single_file_builds(
        "html-mainnode",
        "module Main exposing (main)\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Html exposing (mainNode, div, text, Html)\n\
         import Std.Log exposing (println)\n\n\
         page : Html msg\n\
         page =\n    div [] [ mainNode [] [ text \"hi\" ] ]\n\n\
         renderIt : Html msg -> String\n\
         renderIt _ =\n    \"ok\"\n\n\
         main =\n    println (renderIt page)\n",
    );
}

#[test]
fn issue161_field_accessor_in_pipeline_builds() {
    assert_single_file_builds(
        "i161",
        "module Main exposing (main)\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\
         type Session = Session Config\n\
         type alias Config = { terminalLineHeight : Int, wpmTarget : Int }\n\
         config : Session -> Config\nconfig (Session c) = c\n\
         terminalLineHeight : Session -> Int\n\
         terminalLineHeight session = session |> config |> .terminalLineHeight\n\
         main =\n    let\n        s = Session { terminalLineHeight = 24, wpmTarget = 60 }\n\
         \x20       _ = println (String.fromInt (terminalLineHeight s))\n    in ()\n",
    );
}

#[test]
fn issue162_recursive_let_binding_builds() {
    assert_single_file_builds(
        "i162",
        "module Main exposing (main)\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\
         takeWhile : (a -> Bool) -> List a -> List a\n\
         takeWhile predicate list =\n    let\n\
         \x20       helper memo xs = case xs of\n\
         \x20           [] -> List.reverse memo\n\
         \x20           x :: rest -> if predicate x then helper (x :: memo) rest else List.reverse memo\n\
         \x20   in helper [] list\n\
         main =\n    let\n        r = takeWhile (\\n -> n < 3) [ 1, 2, 3, 4, 1 ]\n\
         \x20       _ = println (String.fromInt (List.length r))\n    in ()\n",
    );
}

#[test]
fn issue163_polymorphic_list_into_lambda_pipe_builds() {
    assert_single_file_builds(
        "i163",
        "module Main exposing (main)\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\
         type Step = Typeable Char | EnterChar | End\n\
         dropWhile : (a -> Bool) -> List a -> List a\n\
         dropWhile p list = case list of\n\
         \x20   [] -> []\n\
         \x20   x :: xs -> if p x then dropWhile p xs else list\n\
         trimSteps : List Step -> Int\n\
         trimSteps steps = steps |> dropWhile (\\s -> s == EnterChar) |> (\\rest -> List.length rest)\n\
         main =\n    let\n        r = trimSteps [ EnterChar, Typeable 'a', End ]\n\
         \x20       _ = println (String.fromInt r)\n    in ()\n",
    );
}
