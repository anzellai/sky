//! The Sky front end of a large Sky.Spa build: peak heap per phase and how the
//! work grows with the app (#350, the v0.32.4 memory gate).
//!
//! `sky build --target web:app` of a `Std.App` app runs the Sky front end
//! three times: the parent checks the app (the program the split analyses),
//! the split partitions it and writes `.split/backend` and `.split/frontend`,
//! and each leg checks and lowers its own generated project before its `go
//! build`. This test runs those same functions in one process, on the
//! synthetic large Sky.Spa app (`xtask bench-gen --spa`, fields = arms = N),
//! and measures each phase with a counting global allocator: live heap bytes,
//! not RSS, so the figure does not depend on the allocator returning pages.
//!
//! Phases, in the order the build runs them, each on the same input the
//! build gives it:
//!
//! * `parent`: [`project::front_half_checked`] on the staged `Spa.app` entry
//!   (`.skyapp/spa-split`, written by `sky spa-split`, the same synthesis
//!   `sky build --target web:app` stages). The parent checks the app and does
//!   not lower it (#350, cause 6: v0.32.3 lowered and emitted it too);
//! * `split`: [`project::spa_split::generate_with`] over the parent's program;
//! * `backend`, `frontend`: [`project::front_half_errors`] on each generated
//!   leg (check, lower, emit Go: the front end of the leg's `sky build`).
//!
//! It runs at three sizes, `N0`, `N` and `2N`, and reports for each phase the
//! growth ratio `(x(2N) - x(N0)) / (x(N) - x(N0))` of the peak bytes and of the
//! type-layer work counters (`ty::counters`). A linear phase has the ratio
//! `(2N - N0) / (N - N0)`; a quadratic one about twice that.
//!
//! What it asserts:
//!
//! * the counters in [`ASSERTED`] have a growth ratio of at most [`BOUND`]
//!   in every phase. A counter not yet listed is printed, not asserted:
//!   each v0.32.4 phase that makes one linear adds it to the list (the grill's
//!   rule: record at P0, assert when the phase makes it pass);
//! * the peak bytes of each phase and size stay within [`TOLERANCE`] (at
//!   least [`SLACK_BYTES`]) of the
//!   checked-in baseline (`spa_split_front_end_memory.baseline`), an absolute
//!   ratchet. A change that lowers a figure by more than the tolerance must
//!   lower the baseline in the same commit, so the gain is kept.
//!
//! The byte growth ratio of the phases in [`BYTES_ASSERTED`] is asserted at
//! most [`BOUND`] (every phase since #350 C8). The v0.32.5 census counters (`decl_nodes`, `body_table_nodes`,
//! `sig_materialised_nodes`, `infer_runs`, and the per-phase gauges
//! `uf_peak_slots` and `infer_max_per_def`) are printed the same way; their
//! baseline is in docs/perf/runs/build-memory-20261129. One `#[test]` in this binary: the counters and the allocator are
//! process-wide.

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

#[path = "../../xtask/src/bench_app.rs"]
#[allow(dead_code)]
mod bench_app;

const SKY: &str = env!("CARGO_BIN_EXE_sky");

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn note_alloc(size: usize) {
    let now = LIVE.fetch_add(size, Ordering::Relaxed) + size;
    PEAK.fetch_max(now, Ordering::Relaxed);
}

// SAFETY: every method forwards to `System` unchanged and only adds
// bookkeeping on atomics, which never allocate.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = System.alloc(layout);
        if !p.is_null() {
            note_alloc(layout.size());
        }
        p
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = System.alloc_zeroed(layout);
        if !p.is_null() {
            note_alloc(layout.size());
        }
        p
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout);
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let p = System.realloc(ptr, layout, new_size);
        if !p.is_null() {
            LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
            note_alloc(new_size);
        }
        p
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// The three sizes (Model fields = `Msg` arms).
const N0: usize = 24;
const N: usize = 160;
const N2: usize = 2 * N;

/// Modules of the app (view sections beyond the five fixed modules).
const MODULES: usize = 16;

/// A counter passes when its growth ratio is at most `BOUND`. Linear work
/// has the ratio `(2N - N0) / (N - N0)` = 2.18 at these sizes, quadratic work
/// about 4.
///
/// 2.4 since v0.33.0 (it was 2.3). The ratio of three sizes reads the arm
/// families of `xtask bench-gen` as they fall at N0: a family with 2 arms at
/// N0, 8 at N and 16 at 2N (`Inc`) has the ratio 2.33 on its own, so a cost
/// that is linear per arm of that family reads as up to 2.33. v0.33.0
/// promotes the `Inc` and `Toggle` arms (they compute a field a server arm
/// reads, auto-split §30), which moves their cost into the legs' wire types:
/// `decl_nodes`, `dictkey` and `ground_shape_nodes` of the shapes read 2.30
/// to 2.35. Measured at six sizes (point-free, N = 24, 160, 240, 320, 480,
/// 640), the cost per added arm does not grow: frontend `decl_nodes` 12.0,
/// 12.7, 11.2, 8.7 and `dictkey` 20.8, 21.5, 19.3, 14.5 per arm. A quadratic
/// cost still reads about 4.
const BOUND: f64 = 2.4;

/// The counters asserted linear in every phase. The others are printed.
/// `decl_nodes` since the world's schemes live in a hash-consed store (#350,
/// cause 3, v0.32.5 P2b); `sig_materialised_nodes` since the lowerer reads a
/// signature as a spine whose shared parts are materialised once (P2d);
/// `body_table_nodes` since a one-shot lowering keeps one type table for all
/// its defs (P3, cause 5); `uf_peak_slots` since a ground instance is one
/// stored slot and equal ground types unify by linking their roots (1d / 1c,
/// cause 1); `ground_shape_nodes` (cumulative) since a ground descriptor is a
/// DAG hash-consed per check and per one-shot lowering (C2, cause 1);
/// `intern` (the type layer's tables: body, check and declaration store)
/// since a frozen sub-tree is interned once per table, a one-shot lowering
/// and a check each read every def into one table, and pass 2 expands each
/// alias application into the store once per module (C3). The lowerer's
/// Go-type memo keys are counted apart (`goty_keys`) and printed.
/// `readback`, `record_clones`, `record_compares` and `occurs` since a frozen
/// ground node is never thawed (C3b): a field read, an update, a row and an
/// accessor read a frozen `Model` from its descriptor, a structure unified
/// with it gives the class its frozen payload back, and read-back and the
/// occurs check read it in one step.
/// `goty_keys` and `body_rebuild` (with its split `body_rebuild_retained` and
/// `body_rebuild_transient`) since the lowerer keeps a def's parameter and
/// result types as sources (a spine part, a body table reference), maps them
/// to Go once per def and module, and maps each record node of its one table
/// once per module, not once per def (#350 C4). `body_rebuild_retained`, the
/// owned types the lowerer keeps for the whole lowering, is zero on these apps. `occurs` is asserted in every phase:
/// the check prunes a class whose occurs bound is below the bound variable's
/// level, so the generated wire codec `spaModelWireFields_` (`SpaCodec_.object
/// (\w0 … wN -> { … })` and N `|> SpaCodec_.field` steps, each binding a fresh
/// variable to the rest of the N-arrow chain) costs one step per bind, not a
/// walk of the rest of the chain (#350 C3b). `occurs_narrow` (walks of at
/// most `ty::counters::OCCURS_WIDE_WALK` nodes) is asserted too.
/// `scheme_rebuild` (cumulative: the total work, not a peak) and `dictkey`
/// since the checker reads each declared scheme in the world's store (#350
/// C5): the annotation gate peels and instantiates in the store, the
/// `[E2008]` scan reads an annotation per stored node once per check, and a
/// caller's scheme is read for its variables, not rebuilt per use.
const ASSERTED: &[&str] = &[
    "goty",
    "decl_nodes",
    "sig_materialised_nodes",
    "body_table_nodes",
    "uf_peak_slots",
    "ground_shape_nodes",
    "intern",
    "readback",
    "record_clones",
    "record_compares",
    "occurs",
    "occurs_narrow",
    "goty_keys",
    "body_rebuild",
    "body_rebuild_retained",
    "body_rebuild_transient",
    "scheme_rebuild",
    "dictkey",
];

/// The counters also asserted linear on the app with `distinct` payload
/// types (`xtask bench-gen --distinct-types`: each `stampK` / `auditK` returns
/// a record of its own), so a store cannot pass the bound only by sharing
/// one signature among all the builders.
///
/// The same list holds on the app whose builders are also point-free
/// (`--point-free`: `stampK = \model -> { outK = … }`): such a def has no
/// value parameter, so the lowerer reads its whole signature as the type
/// after its parameters, and the `Model` inside it must still be shared.
///
/// The same list holds on the app whose builders return a tuple over `Model`
/// (`--tuple-results`: `stampK : Model -> ( Model, { outK : String } )`): a
/// distinct non-arrow result per def. The lowerer splits a signature part at
/// a tuple and an application, so `Model` stays one shared leaf
/// (`sig_materialised_nodes`) and the Go type is composed from the leaves
/// (`goty_keys`, #350 C4).
///
/// `ground_shape_nodes` is the one these shapes make quadratic without the
/// DAG descriptor: N distinct signatures each inline `Model` (#350 C2).
const ASSERTED_DISTINCT: &[&str] = &[
    "decl_nodes",
    "sig_materialised_nodes",
    "body_table_nodes",
    "uf_peak_slots",
    "ground_shape_nodes",
    "intern",
    "readback",
    "record_clones",
    "record_compares",
    "occurs",
    "occurs_narrow",
    "goty_keys",
    "body_rebuild",
    "body_rebuild_retained",
    "body_rebuild_transient",
    "scheme_rebuild",
    "dictkey",
];

/// The phases that must infer each def at most once (`infer_max_per_def`):
/// the split reads the parent's `infer` memo, and each leg's one-shot
/// lowering infers a def once without it (#350 cause 5).
const ONCE_PER_DEF: &[&str] = &["split", "backend", "frontend"];

/// Allowed rise (or fall) of a phase's peak bytes against the baseline:
/// the larger of this share and [`SLACK_BYTES`].
const TOLERANCE: f64 = 0.05;
/// The least allowed difference, so a phase of a few MB does not fail on
/// noise.
const SLACK_BYTES: f64 = (2 << 20) as f64;

const PHASES: [&str; 4] = ["parent", "split", "backend", "frontend"];

/// The phases whose peak-bytes growth ratio is asserted at most [`BOUND`],
/// on every shape.
///
/// * `split` since #350 C7: every whole-model wire shares one resolved Model
///   field list, the hold-free relation is a bitset per hold, and the
///   `Spa.withHoldFree` list (holds × inputs pairs) goes into the frontend
///   entry only as the file is written, after the text passes that parse the
///   module (docs/perf/runs/build-memory-20261129, C7).
/// * `backend`: its ratio is at most 2.23 on every shape (2.11 since C8).
/// * `parent` and `frontend` since #350 C8 (2.01 to 2.03 and 2.09 to 2.12):
///   the field declarations of a record alias share one list of its field
///   names (they held N × N names for the Model), a memo of Go types keeps one
///   copy of a large Go type (it kept each of the N suffixes of the Model's
///   curried constructor), and the `Spa.withHoldFree` list has one entry per
///   group of holds with the same inputs, not one per `(hold, input)` pair
///   (docs/perf/runs/build-memory-20261129, C8).
const BYTES_ASSERTED: &[&str] = &["parent", "split", "backend", "frontend"];

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() {
            return dir;
        }
        assert!(dir.pop(), "no sky-stdlib ancestor");
    }
}

fn baseline_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("spa_split_front_end_memory.baseline")
}

/// Write the app at size `n` and stage its `Spa.app` entry with `sky
/// spa-split`, the synthesis `sky build --target web:app` runs. Returns the
/// scratch directory and the staged project.
/// The shape of the generated app's payload builders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// One shared type, `Model -> String`.
    Plain,
    /// A type of its own per builder (`--distinct-types`).
    Distinct,
    /// A type of its own, written point-free (`--point-free`).
    PointFree,
    /// A tuple result over `Model` of its own (`--tuple-results`).
    TupleResults,
}

fn stage(n: usize, shape: Shape) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "sky-spa-front-mem-{n}-{}-{}-{}",
        match shape {
            Shape::Plain => "p",
            Shape::Distinct => "d",
            Shape::PointFree => "f",
            Shape::TupleResults => "t",
        },
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let app = dir.join("app");
    let params = bench_app::Params {
        fields: n,
        arms: n,
        modules: MODULES,
        seed: 1,
        spa: true,
        distinct: shape != Shape::Plain,
        point_free: shape == Shape::PointFree,
        tuple_results: shape == Shape::TupleResults,
    };
    bench_app::write(params, &app).unwrap();
    let out = Command::new(SKY)
        .args(["spa-split", "src/Main.sky", "--out", ".split-stage"])
        .current_dir(&app)
        .output()
        .expect("run sky spa-split");
    assert!(
        out.status.success(),
        "sky spa-split at N={n}:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let staged = app.join(".skyapp").join("spa-split");
    assert!(
        staged.join("src").join("Main.sky").is_file(),
        "no staged entry"
    );
    (dir, staged)
}

#[derive(Clone, Copy, Debug, Default)]
struct Phase {
    /// Peak live heap above the live heap at the start of the phase.
    peak: usize,
    counters: ty::counters::Snapshot,
}

/// Run `f` as one phase.
fn phase<T>(f: impl FnOnce() -> T) -> (T, Phase) {
    let base = LIVE.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    // The gauges (`uf_peak_slots`, `infer_max_per_def`) report this phase.
    ty::counters::reset_peaks();
    let before = ty::counters::snapshot();
    let out = f();
    let peak = PEAK.load(Ordering::Relaxed).saturating_sub(base);
    let counters = ty::counters::snapshot().since(&before);
    (out, Phase { peak, counters })
}

fn measure(n: usize, shape: Shape) -> [Phase; 4] {
    let root = repo_root();
    let (dir, staged) = stage(n, shape);
    let out = dir.join("split");
    let (loaded, parent) = phase(|| {
        project::front_half_checked(&root, &staged, Some("Main"))
            .unwrap_or_else(|e| panic!("parent front end at N={n}: {e:?}"))
    });
    let (report, split) = phase(|| {
        project::spa_split::generate_with(&root, &staged, Some("Main"), loaded, &out, None, None)
    });
    report.unwrap_or_else(|e| panic!("split at N={n}: {e}"));
    let leg = |name: &str| {
        let leg_dir = out.join(name);
        let before = lower::lowerings();
        let (errors, p) = phase(|| project::front_half_errors(&root, &leg_dir, None));
        assert!(
            errors.is_empty(),
            "the {name} leg's front end failed at N={n}: {errors:?}"
        );
        // A leg lowers once, one-shot: one type table for every def (#350
        // cause 5). `sky build` of a leg reaches this same function
        // (`assemble_and_emit_with`, `Until::Emit`).
        let after = lower::lowerings();
        assert_eq!(
            (after.0 - before.0, after.1 - before.1),
            (1, 0),
            "the {name} leg at N={n} must lower once, one-shot"
        );
        p
    };
    let backend = leg("backend");
    let frontend = leg("frontend");
    let _ = std::fs::remove_dir_all(&dir);
    [parent, split, backend, frontend]
}

fn ratio(a: f64, b: f64, c: f64) -> f64 {
    let d1 = b - a;
    if d1 <= 0.0 {
        return if c - a <= 0.0 { 0.0 } else { f64::INFINITY };
    }
    (c - a) / d1
}

/// `phase size bytes` lines.
fn read_baseline() -> Vec<(String, usize, usize)> {
    let text = std::fs::read_to_string(baseline_path()).unwrap_or_default();
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            assert_eq!(f.len(), 3, "bad baseline line `{l}`");
            (
                f[0].to_string(),
                f[1].parse().unwrap(),
                f[2].parse().unwrap(),
            )
        })
        .collect()
}

#[test]
fn large_spa_split_front_end_memory() {
    // The stack the CLI gives its front end.
    std::thread::Builder::new()
        .stack_size(512 * 1024 * 1024)
        .spawn(run)
        .unwrap()
        .join()
        .unwrap();
}

fn run() {
    // Count body inference per def, so a phase reports `infer_max_per_def`.
    ty::counters::track_infer_per_def(true);
    // Warm the process-wide caches (the runtime arity scan, the embedded
    // stdlib) so no measured size pays for them.
    let _ = measure(N0, Shape::Plain);
    let sizes = [N0, N, N2];
    let started = std::time::Instant::now();
    let runs: Vec<[Phase; 4]> = sizes.iter().map(|&n| measure(n, Shape::Plain)).collect();
    eprintln!(
        "plain: three sizes in {:.1} s",
        started.elapsed().as_secs_f64()
    );

    let linear = (N2 - N0) as f64 / (N - N0) as f64;
    let mut failures = Vec::new();
    let mut measured = Vec::new();
    for (pi, name) in PHASES.iter().enumerate() {
        let peaks: Vec<usize> = runs.iter().map(|r| r[pi].peak).collect();
        let byte_ratio = ratio(peaks[0] as f64, peaks[1] as f64, peaks[2] as f64);
        let bytes_asserted = BYTES_ASSERTED.contains(name);
        eprintln!(
            "{name}: peak MB {} -> {} -> {} (N {N0} / {N} / {N2}), growth ratio {byte_ratio:.2} \
             (linear {linear:.2}, {})",
            peaks[0] >> 20,
            peaks[1] >> 20,
            peaks[2] >> 20,
            if bytes_asserted {
                "asserted"
            } else {
                "not asserted yet"
            }
        );
        if bytes_asserted && byte_ratio > BOUND {
            failures.push(format!(
                "{name} peak bytes grow {byte_ratio:.2}x from N={N} to N={N2} above N={N0} \
                 (linear {linear:.2}, bound {BOUND})"
            ));
        }
        for (si, n) in sizes.iter().enumerate() {
            measured.push((name.to_string(), *n, peaks[si]));
        }
        let fields: Vec<Vec<(&str, u64)>> = runs
            .iter()
            .map(|r| r[pi].counters.fields().to_vec())
            .collect();
        for ci in 0..fields[0].len() {
            let cname = fields[0][ci].0;
            let v: Vec<f64> = fields.iter().map(|f| f[ci].1 as f64).collect();
            let r = ratio(v[0], v[1], v[2]);
            let asserted = ASSERTED.contains(&cname);
            // A counter that barely moves is constant work, not growth.
            let ok = v[2] - v[0] <= 1000.0 || r <= BOUND;
            eprintln!(
                "  {name}/{cname}: {} -> {} -> {}, ratio {r:.2}{}",
                v[0],
                v[1],
                v[2],
                match (asserted, ok) {
                    (true, true) => " (asserted, linear)",
                    (true, false) => " (asserted, FAILS)",
                    (false, true) => " (linear, not asserted yet)",
                    (false, false) => " (superlinear, not asserted yet)",
                }
            );
            if cname == "infer_max_per_def"
                && ONCE_PER_DEF.contains(name)
                && v[2].max(v[1]).max(v[0]) > 1.0
            {
                failures.push(format!(
                    "{name} infers one def {} times (at most once)",
                    v[2].max(v[1]).max(v[0])
                ));
            }
            if asserted && !ok {
                failures.push(format!(
                    "{name}/{cname} grows {r:.2}x from N={N} to N={N2} above N={N0} \
                     (linear {linear:.2}, bound {BOUND})"
                ));
            }
        }
    }

    // The same app with a distinct payload type per builder, then with those
    // builders point-free, then with a tuple result over `Model` per builder:
    // the counters, and the parent phase's peak bytes (`distinct-parent`,
    // `pointfree-parent`, `tuple-parent` in the baseline: the phase whose peak
    // the DAG descriptor fixed, #350 C2). The other peaks are printed.
    for (shape, label, ratchet) in [
        (Shape::Distinct, "distinct", "distinct-parent"),
        (Shape::PointFree, "point-free", "pointfree-parent"),
        (Shape::TupleResults, "tuple-results", "tuple-parent"),
    ] {
        let started = std::time::Instant::now();
        let distinct: Vec<[Phase; 4]> = sizes.iter().map(|&n| measure(n, shape)).collect();
        eprintln!(
            "{label}: three sizes in {:.1} s",
            started.elapsed().as_secs_f64()
        );
        for (pi, name) in PHASES.iter().enumerate() {
            let r = ratio(
                distinct[0][pi].peak as f64,
                distinct[1][pi].peak as f64,
                distinct[2][pi].peak as f64,
            );
            eprintln!(
                "{label} {name}: peak MB {} -> {} -> {} (N {N0} / {N} / {N2}), growth ratio {r:.2}",
                distinct[0][pi].peak >> 20,
                distinct[1][pi].peak >> 20,
                distinct[2][pi].peak >> 20
            );
            if BYTES_ASSERTED.contains(name) && r > BOUND {
                failures.push(format!(
                    "{label} types: {name} peak bytes grow {r:.2}x from N={N} to N={N2} above \
                     N={N0} (linear {linear:.2}, bound {BOUND})"
                ));
            }
        }
        for (si, n) in sizes.iter().enumerate() {
            measured.push((ratchet.to_string(), *n, distinct[si][0].peak));
        }
        for (pi, name) in PHASES.iter().enumerate() {
            // Every counter is printed; the ones in ASSERTED_DISTINCT are
            // asserted.
            let names: Vec<&str> = distinct[0][pi]
                .counters
                .fields()
                .iter()
                .map(|(c, _)| *c)
                .collect();
            for &cname in &names {
                let asserted = ASSERTED_DISTINCT.contains(&cname);
                let v: Vec<f64> = distinct
                    .iter()
                    .map(|r| {
                        r[pi]
                            .counters
                            .fields()
                            .iter()
                            .find(|(c, _)| *c == cname)
                            .map(|(_, x)| *x as f64)
                            .unwrap_or_else(|| panic!("no counter {cname}"))
                    })
                    .collect();
                let r = ratio(v[0], v[1], v[2]);
                let ok = v[2] - v[0] <= 1000.0 || r <= BOUND;
                eprintln!(
                    "  {label} {name}/{cname}: {} -> {} -> {}, ratio {r:.2}{}",
                    v[0],
                    v[1],
                    v[2],
                    match (asserted, ok) {
                        (true, true) => " (asserted, linear)",
                        (true, false) => " (asserted, FAILS)",
                        (false, true) => " (linear, not asserted)",
                        (false, false) => " (superlinear, not asserted)",
                    }
                );
                if asserted && !ok {
                    failures.push(format!(
                        "{label} types: {name}/{cname} grows {r:.2}x from N={N} to N={N2} above \
                     N={N0} (linear {linear:.2}, bound {BOUND})"
                    ));
                }
            }
        }
    }

    // The absolute byte ratchet.
    let lines: Vec<String> = measured
        .iter()
        .map(|(p, n, b)| format!("{p} {n} {b}"))
        .collect();
    eprintln!(
        "measured (the baseline format, `phase size bytes`):\n{}",
        lines.join("\n")
    );
    let baseline = read_baseline();
    assert!(
        !baseline.is_empty(),
        "no baseline at {}; write the lines above into it",
        baseline_path().display()
    );
    for (p, n, b) in &measured {
        let Some((_, _, base)) = baseline.iter().find(|(bp, bn, _)| bp == p && bn == n) else {
            failures.push(format!("no baseline for {p} at N={n}"));
            continue;
        };
        let (b, base) = (*b as f64, *base as f64);
        let slack = (base * TOLERANCE).max(SLACK_BYTES);
        if b > base + slack {
            failures.push(format!(
                "{p} at N={n}: peak {} MB is over the baseline {} MB (+{:.1}%, tolerance {:.0}%)",
                (b as usize) >> 20,
                (base as usize) >> 20,
                (b / base - 1.0) * 100.0,
                TOLERANCE * 100.0
            ));
        } else if b < base - slack {
            failures.push(format!(
                "{p} at N={n}: peak {} MB is {:.1}% under the baseline {} MB; lower the \
                 baseline ({}) in this commit so the gain is kept",
                (b as usize) >> 20,
                (1.0 - b / base) * 100.0,
                (base as usize) >> 20,
                baseline_path().display()
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "the large Sky.Spa front end regressed (#350):\n{}",
        failures.join("\n")
    );
}
