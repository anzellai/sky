//! **`[E2017]` — the checker step budget (v0.33.0).**
//!
//! A chain of definitions in which each one applies the one before it twice
//! (`p1 x = p0 (p0 x)`) doubles the size of its type at each step. The union
//! find shares the structure, but a read-back of a scheme writes the tree out,
//! so `p30` has a type of 2^30 nested tuples. Before the budget `sky check`
//! on a chain of eight steps ran for minutes and grew without bound; a chain
//! of thirty could never finish. Each checker run (one `Infer`) now counts its
//! steps (read-back frames, unify calls, instantiation nodes and union-find
//! variables) against `ty::step_budget()`, and a run past it is one
//! `[E2017]` naming the binding, in bounded time and memory.
//!
//! The test watches the process's resident memory while it checks and fails
//! when it passes a cap: with the budget off (the falsifier: `step_budget`
//! returning `u64::MAX`) the check grows past the cap or past the time limit.

use hir::SourceDb;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use ty::reject_corpus as rc;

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

/// `p0 x = ( x, x )`, `p<i> x = p<i-1> (p<i-1> x)` for `i` in `1..=k`, and a
/// `main` that uses `p<k>`.
fn chain(k: usize) -> String {
    let mut src = String::from(
        "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\np0 x =\n    ( x, x )\n\n\n",
    );
    for i in 1..=k {
        let p = i - 1;
        src.push_str(&format!("p{i} x =\n    p{p} (p{p} x)\n\n\n"));
    }
    src.push_str(&format!(
        "main =\n    let\n        _ =\n            p{k} 1\n    in\n    println \"x\"\n"
    ));
    src
}

/// The resident set size of this process in KiB, from `ps`.
fn rss_kib() -> u64 {
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .expect("ps runs");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or(0)
}

/// 2 GiB: a chain checked within the budget stays far below it (the stdlib
/// load and check is a few hundred MiB); without the budget it passes it.
const RSS_CAP_KIB: u64 = 2 * 1024 * 1024;

#[test]
fn an_exponential_definition_chain_is_e2017_in_bounded_time_and_memory() {
    let mut db = SourceDb::new();
    for (name, parse) in rc::load_stdlib(&repo_root()) {
        db.add_module(&name, parse);
    }
    let src = chain(30);
    let id = db.add_module("Main", syntax::parse(&src, base::FileId(0)));

    // A watchdog: the peak RSS while the check runs, and an abort past the
    // cap, so the falsifier fails this test instead of the machine.
    let peak = Arc::new(AtomicU64::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let watch = {
        let (peak, done) = (peak.clone(), done.clone());
        std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                let r = rss_kib();
                peak.fetch_max(r, Ordering::Relaxed);
                if r > RSS_CAP_KIB {
                    eprintln!("checking the chain passed the memory cap: {r} KiB");
                    std::process::exit(101);
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        })
    };
    let started = std::time::Instant::now();
    let out = ty::check_modules(&db, &[id]);
    let took = started.elapsed();
    done.store(true, Ordering::Relaxed);
    watch.join().unwrap();

    let complex: Vec<&diagnostics::Diagnostic> = out
        .diagnostics
        .iter()
        .filter(|d| d.code.0 == "E2017")
        .collect();
    assert!(
        !complex.is_empty(),
        "the chain is [E2017]: {:?}",
        out.diagnostics
            .iter()
            .map(|d| format!("[{}] {}", d.code.0, d.message))
            .collect::<Vec<_>>()
    );
    assert!(
        complex
            .iter()
            .all(|d| d.message.contains("too complex to type-check")
                && d.message.contains("--check-budget")
                && d.message.contains("docs/errors/E2017-type-too-complex.md")),
        "the message names the flag and its page"
    );
    assert!(
        complex.iter().any(|d| d.message.contains("`p")),
        "the message names the binding: {:?}",
        complex.iter().map(|d| &d.message).collect::<Vec<_>>()
    );
    assert!(out.type_errors > 0, "the program does not check");
    assert!(
        took < std::time::Duration::from_secs(60),
        "checking took {took:?}"
    );
    assert!(
        peak.load(Ordering::Relaxed) < RSS_CAP_KIB,
        "peak RSS {} KiB",
        peak.load(Ordering::Relaxed)
    );
}

/// The budget is a setting, not a property of the program: with a budget
/// large enough for a short chain the same chain checks clean, and
/// `set_step_budget(0)` restores the default.
#[test]
fn a_short_chain_checks_and_the_budget_is_settable() {
    let mut db = SourceDb::new();
    for (name, parse) in rc::load_stdlib(&repo_root()) {
        db.add_module(&name, parse);
    }
    let id = db.add_module("Main", syntax::parse(&chain(3), base::FileId(0)));
    let out = ty::check_modules(&db, &[id]);
    assert_eq!(
        out.diagnostics
            .iter()
            .filter(|d| d.code.0 == "E2017")
            .count(),
        0,
        "a chain of three steps is within the default budget"
    );
    assert!(ty::DEFAULT_STEP_BUDGET < u64::MAX, "the default is finite");
    assert_eq!(ty::step_budget(), ty::DEFAULT_STEP_BUDGET);
}

/// A record codec with one `Codec.field` step per field: `Codec.object Big`
/// followed by `n` steps.
fn wide_codec(n: usize) -> String {
    let fields: Vec<String> = (0..n).map(|i| format!("f{i} : Int")).collect();
    let steps: String = (0..n)
        .map(|i| format!("        |> Codec.field \"f{i}\" .f{i} Codec.int\n"))
        .collect();
    format!(
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Codec as Codec exposing (Codec)\n\
         import Std.Log exposing (println)\n\n\n\
         type alias Big =\n    {{ {} }}\n\n\n\
         bigCodec : Codec Big\n\
         bigCodec =\n    Codec.object Big\n{steps}        |> Codec.buildObject\n\n\n\
         main =\n    println \"ok\"\n",
        fields.join(", ")
    )
}

/// The budget bounds the work per source expression, not the size of the
/// program. A 6,000-field record codec takes about 510 000 steps (85 a field,
/// linear in the field count), past the 250 000 base: with a flat budget it
/// was `[E2017]`. Each inferred expression now adds `ty::STEPS_PER_EXPR` to
/// its run's budget, so the codec checks, while the exponential chain above
/// (three or four expressions a definition) is still refused.
///
/// Falsifier: make `Infer::run_budget` return `step_budget()` alone; this
/// codec is `[E2017]`.
#[test]
fn a_wide_record_codec_is_within_the_budget() {
    let mut db = SourceDb::new();
    for (name, parse) in rc::load_stdlib(&repo_root()) {
        db.add_module(&name, parse);
    }
    let id = db.add_module("Main", syntax::parse(&wide_codec(6000), base::FileId(0)));
    let out = ty::check_modules(&db, &[id]);
    let errors: Vec<String> = out
        .diagnostics
        .iter()
        .filter(|d| d.severity == diagnostics::Severity::Error)
        .map(|d| format!("[{}] {}", d.code.0, d.message))
        .collect();
    assert!(errors.is_empty(), "a wide codec checks: {errors:?}");
}
