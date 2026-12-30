//! `xtask emit-diff` — the emitted Go of this tree's compiler is byte for
//! byte the emitted Go of a base compiler (#350, v0.32.5).
//!
//! ```text
//! cargo run --release -p xtask -- emit-diff [--base <sky>] [--only <label,...>]
//!                                          [--propose <file>]
//!                                          [--install | --prepare-base]
//! ```
//!
//! `--propose <file>` compares every project (no stop after
//! [`STOP_AFTER_FAILING`]) and writes a ready entry for each changed line no
//! entry accepts ([`propose_lines`]); the run still fails, and a reviewer
//! writes each reason before copying an entry into [`LEDGER`].
//!
//! The v0.32.5 memory work changes how the type layer stores types (shared
//! scheme trees, one type table in the lowerer). None of it may change one
//! byte of the Go a program compiles to. This gate builds every project twice
//! from the same scratch path, once with a BASE `sky` and once with the tree's
//! `sky`, and compares every text file the build leaves:
//!
//! * the examples: every `examples/*` project with a `src/` (the CI-excluded
//!   ones aside), plus the sub-projects of the hand-written splits
//!   (`build_run_gate::MANUAL_SPLIT`). `sky build src/Main.sky` reads each
//!   project's `[app] target` from its `sky.toml`;
//! * the large Sky.Spa app of the build memory gate (`xtask bench-gen --spa`,
//!   fields = arms = N, 16 modules) at N = 24 and 160, target `web:app`. Its
//!   build writes the generated `.split/` Sky sources of both legs, which are
//!   compared too.
//!
//! What is compared: every UTF-8 file under the project after the build, the
//! emitted runtime (`sky-out/rt`) included. Left out: the build identity
//! package `skybuildinfo/` (it names the compiler's version), the
//! precompressed and binary assets (`*.wasm`, `*.br`, `*.gz`, the app binary,
//! `sky-precompress.json`), hidden files (the build's peak-memory notes), and
//! the caches and fetched inputs (`.skycache`, `.skydeps`, `sky-ffi`). The
//! hashed wasm file name (`main.<hash>.wasm`) is read as `main.<hash>.wasm`
//! wherever it appears. The build identity is pinned (`SKY_BUILD_COMMIT`,
//! `SKY_BUILD_EPOCH`) and the precompression is off, the same for both
//! compilers. Both builds must also end with the same exit status, the tree's
//! build must succeed (two failed builds are not a match), and the
//! tree's build must have emitted Go.
//!
//! **The base.** The gate prints which base it uses and why, first. There is
//! no silent fallback: a base it cannot get is a FAIL.
//!
//! * `--base <path>` or `SKY_EMIT_DIFF_BASE=<path>`: used as named. It must
//!   embed this tree's `runtime-go/` and `sky-stdlib/`.
//! * Else, when `runtime-go/` and `sky-stdlib/` are the same at [`BASE_TAG`]
//!   and `HEAD`: the release asset of [`BASE_TAG`] for this platform, fetched
//!   from GitHub, checked against the release's `checksums.txt` and kept
//!   under `~/.cache/sky/emit-diff/<tag>/`.
//! * Else: the [`BASE_TAG`] compiler built with `HEAD`'s `runtime-go/` and
//!   `sky-stdlib/` ([`build_base`]). A `sky` binary embeds the runtime it
//!   copies to `sky-out/rt` and the stdlib (`rust/crates/ffi/build.rs` stages
//!   both from the checkout it builds in), so a release binary of an older tag
//!   would differ in every project's `sky-out/rt/` for a reason that is not the
//!   compiler. The gate adds a `git worktree` of the tag under
//!   `~/.cache/sky/emit-diff/<tag>-overlay/src`, replaces its two trees with
//!   `HEAD`'s committed ones, checks they are equal, runs `cargo build
//!   --release --locked -p sky` there with its own target directory, keeps the
//!   binary (named by the overlay's git tree ids, reused while they are the
//!   same) and removes the worktree. Uncommitted changes in those trees are
//!   refused. The tag is fetched from `origin` when the checkout has no tags
//!   (CI). `--prepare-base` does only this step and exits, so CI builds the
//!   base in its own bounded step.
//!
//! **Accepted differences.** A release that changes what the compiler emits
//! on purpose names each changed line in [`LEDGER`]
//! (`rust/crates/xtask/emit-diff-accepted.toml`): an `[[accept]]` entry with
//! `base_tag`, `project` (the report's label), `file` (the path under the
//! project), the exact `old` and `new` line, and a `reason` that names the
//! test proving the change. A differing file passes only when the two texts
//! have the same number of lines and every changed line pair matches an entry
//! exactly. The gate FAILS on an entry no compared project used, an entry
//! whose `base_tag` is not [`BASE_TAG`] (stale: when [`BASE_TAG`] moves to a
//! release that has the change, the ledger empties), an entry for a project
//! the gate does not build, and an entry two times.
//!
//! **Rule entries.** An emission change that rewrites one expression shape
//! everywhere (thousands of lines across every project) is accepted by a named
//! RULE instead of one entry per line: an `[[accept]]` entry with `rule`,
//! `project = "*"` and `file = "*"`, and no `old` / `new`. A changed line pair
//! passes the rule only when the rule's inverse rewrite turns the tree's line
//! back into the base's line exactly, and at least one rewrite was made. The
//! one rule, `checked-int-ops` (v0.33.0), reads `rt.AddInt(a, b)`,
//! `rt.SubInt(a, b)`, `rt.MulInt(a, b)` and `rt.NegInt(a)` back as the native
//! `(a + b)`, `(a - b)`, `(a * b)` and `(0 - a)` the base emitted for Int
//! arithmetic ([`undo_checked_int`]). The second, `spa-rpc-route-limit`
//! (v0.33.0), reads a generated Sky.Spa `/_rpc/<Msg>` route back without the
//! request limit the split now pipes into it: the Sky line
//! `SpaServer_.rpc "POST /_rpc/<Msg>" h |> SpaServer_.withMaxBody <n>` (or
//! `|> SpaServer_.withMaxUpload (<n>)`) and the Go call
//! `rt.Server_withMaxBody(any(<n>), rt.Server_rpc(any("POST /_rpc/<Msg>"), …))`
//! (or `rt.Server_withMaxUpload`) ([`undo_rpc_route_limit`]). The third,
//! `spa-error-redact` (v0.33.0), reads an `Error` on the Sky.Spa wire back as
//! `Codec.error` without `Error.redactForClient`, a guard refusal without it,
//! and the Sky.Spa wire hash (which follows the wire codecs) as the base's
//! ([`undo_spa_error_redact`], [`same_but_wire_hash`]). It is the one rule that
//! may also ADD lines: the declarations [`rule_additions`] names (the Go
//! functions of `Error.redactForClient` and `Codec.map`, and the generated
//! `import Sky.Core.Error as SpaError_`), each only where the base has no such
//! declaration. The fourth, `recursion-depth-guard` (v0.33.0), reads the
//! recursion depth guard back: it removes the public wrapper of each guarded
//! function, each `rt.RecGuard(__skyDepth)` statement and a recursive `let`
//! group's twin declaration and wrapper ([`strip_rec_guard_lines`]), and reads
//! the twin `F__skyrec(…, __skyDepth int)` and each `(__skyDepth + 1)` call
//! back as the base's `F` ([`undo_rec_guard`]). The `stack-guard` rule also
//! removes each leaf twin `F__skyleaf` declaration ([`strip_leaf_twins`]) and
//! reads each call of one back as the call of `F` ([`undo_stack_guard`]). The
//! `kernel-return-reason` rule (#230) reads the `/* kernel return */` comment
//! of a kernel's result narrowing back as the base's `/* FFI return */`
//! ([`undo_kernel_return_reason`]). On
//! one changed line the rules
//! compose. A rule entry no
//! compared file used fails as unused.
//!
//! **The FFI examples.** Their generated surface (`sky-ffi/`, `.skydeps/`) is
//! gitignored. A project that declares a dependency and has no surface FAILS,
//! naming the `(cd <dir> && sky install)` that fixes it; `--install` runs that
//! for every such project and exits. `SKY_LIVE_TESTS=skip` reports such a
//! project as UNMEASURED instead (the harness gate then fails its exact
//! assertion count, so a skip never passes the gate).
//!
//! Each project is one assertion: [`EXPECTED`] of them. A run stops after
//! [`STOP_AFTER_FAILING`] projects differ.

use crate::bench_app;
use crate::build_run_gate::{declares_real_deps, MANUAL_SPLIT};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The release whose `sky` is the default base.
pub const BASE_TAG: &str = "v0.32.4";

/// The example projects compared: every `examples/*` with a `src/` but the
/// CI-excluded one (72), plus the four sub-projects of the two hand-written
/// splits. A new example moves this count (the gate fails naming it).
pub const EXAMPLE_PROJECTS: u64 = 76;

/// The sizes of the large Sky.Spa app compared (fields = arms = N).
pub const BENCH_SIZES: &[usize] = &[24, 160];

/// Assertions of one full run: one per project.
pub const EXPECTED: u64 = EXAMPLE_PROJECTS + BENCH_SIZES.len() as u64;

/// The pinned build identity, the same for both compilers.
const PIN_COMMIT: &str = "0000000000000000000000000000000000000000";
const PIN_EPOCH: &str = "1700000000";

/// A run stops after this many projects differ: a change that alters the
/// emitted Go alters it in most projects (the falsifier's mutated run among
/// them), and the first few name it.
const STOP_AFTER_FAILING: usize = 3;

/// How many projects the gate builds at once. Each project is two `sky build`s
/// (the base's and the tree's) in its own scratch copy; two at a time keep a
/// 4-core, 16 GB CI runner busy (a Go build is not fully parallel) without
/// two large FFI builds (13-skyshop) pushing it out of memory.
const COMPARE_WORKERS: usize = 2;

/// The longest one `sky build` may take (13-skyshop on a cold cache).
const BUILD_BOUND: Duration = Duration::from_secs(1800);

/// One project to build twice.
struct Project {
    /// What the report calls it (`examples/09-live-counter`,
    /// `examples/60-spa-todos/client`, `bench-spa-24`).
    label: String,
    /// The directory copied into the scratch area.
    source: PathBuf,
    /// The sub-directory of the copy that `sky build` runs in.
    sub: Option<&'static str>,
    /// The source the base compiler builds, when it differs from `source`:
    /// a generated app without the builders the base does not know
    /// ([`base_variant`]).
    base_source: Option<PathBuf>,
}

/// The outcome of a run.
pub struct Report {
    pub assertions: u64,
    pub failures: Vec<String>,
    pub lines: Vec<String>,
}

/// Options of a run.
#[derive(Default)]
pub struct Options {
    /// The base compiler; else `SKY_EMIT_DIFF_BASE`, else the release asset.
    pub base: Option<PathBuf>,
    /// Only the projects whose label contains one of these.
    pub only: Vec<String>,
    /// `--propose <file>`: write a ready `[[accept]]` (or `[[accept_file]]`)
    /// entry for every changed line no entry accepts, to `<file>`, and compare
    /// every project instead of stopping after [`STOP_AFTER_FAILING`]. The run
    /// still FAILS: a proposal is for a reviewer to read, give its reason and
    /// copy into [`LEDGER`], never an acceptance.
    pub propose: Option<PathBuf>,
}

pub fn run(args: &[String], root: &Path) -> i32 {
    let mut opts = Options::default();
    let mut install = false;
    let mut prepare = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--base" => match it.next() {
                Some(v) => opts.base = Some(PathBuf::from(v)),
                None => return usage("--base needs a path"),
            },
            "--only" => match it.next() {
                Some(v) => opts.only = v.split(',').map(str::to_string).collect(),
                None => return usage("--only needs a list"),
            },
            "--propose" => match it.next() {
                Some(v) => opts.propose = Some(PathBuf::from(v)),
                None => return usage("--propose needs a file"),
            },
            "--install" => install = true,
            "--prepare-base" => prepare = true,
            other => return usage(&format!("unknown argument `{other}`")),
        }
    }
    if install {
        return install_surfaces(root);
    }
    if prepare {
        return match choose_base(root, opts.base.clone()) {
            Ok(b) => {
                println!(
                    "emit-diff: base {} ({}): {}",
                    b.path.display(),
                    version_of(&b.path),
                    b.why
                );
                0
            }
            Err(e) => {
                eprintln!("emit-diff: FAIL, the base sky: {e}");
                1
            }
        };
    }
    let rep = run_gate(root, &opts);
    for l in &rep.lines {
        println!("{l}");
    }
    for f in &rep.failures {
        eprintln!("FAIL {f}");
    }
    if rep.failures.is_empty() && rep.assertions > 0 {
        println!(
            "emit-diff: PASS, {} project(s) emit the same Go as the base, apart from the \
             accepted lines of {LEDGER}",
            rep.assertions
        );
        0
    } else {
        eprintln!(
            "emit-diff: FAIL, {} failure(s) over {} compared project(s)",
            rep.failures.len(),
            rep.assertions
        );
        1
    }
}

fn usage(msg: &str) -> i32 {
    eprintln!("emit-diff: {msg}");
    eprintln!(
        "usage: xtask emit-diff [--base <sky>] [--only <label,...>] [--propose <file>] \
         [--install | --prepare-base]"
    );
    2
}

/// `SKY_LIVE_TESTS`: `skip` reports a project with no FFI surface as
/// UNMEASURED; unset or `require` fails it; any other value is an error.
fn skip_requested() -> Result<bool, String> {
    match std::env::var("SKY_LIVE_TESTS").ok().as_deref() {
        None | Some("") | Some("require") => Ok(false),
        Some("skip") => Ok(true),
        Some(other) => Err(format!(
            "SKY_LIVE_TESTS={other:?} is not a mode: use `require` (the default) or `skip`"
        )),
    }
}

pub fn run_gate(root: &Path, opts: &Options) -> Report {
    let mut rep = Report {
        assertions: 0,
        failures: Vec::new(),
        lines: Vec::new(),
    };
    let skip = match skip_requested() {
        Ok(s) => s,
        Err(e) => {
            rep.failures.push(e);
            return rep;
        }
    };
    let head = match crate::config_matrix::sky_binary(root) {
        Ok(p) => p,
        Err(e) => {
            rep.failures.push(format!("the tree's sky: {e}"));
            return rep;
        }
    };
    let ledger = match std::fs::read_to_string(root.join(LEDGER))
        .map_err(|e| format!("{LEDGER}: {e}"))
        .and_then(|t| parse_ledger(&t))
    {
        Ok(l) => l,
        Err(e) => {
            rep.failures.push(e);
            return rep;
        }
    };
    let base = match choose_base(root, opts.base.clone()) {
        Ok(b) => b,
        Err(e) => {
            rep.failures.push(format!("the base sky: {e}"));
            return rep;
        }
    };
    rep.lines.push(format!(
        "emit-diff: base {} ({}): {}",
        base.path.display(),
        version_of(&base.path),
        base.why
    ));
    rep.lines
        .push(format!("emit-diff: tree {}", head.display()));
    rep.lines.push(format!(
        "emit-diff: {} accepted difference(s) in {LEDGER}",
        ledger.len()
    ));
    let base = base.path;
    let mut used = vec![false; ledger.len()];
    let mut compared: Vec<String> = Vec::new();
    let scratch = std::env::temp_dir().join(format!("sky-emit-diff-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    if let Err(e) = std::fs::create_dir_all(&scratch) {
        rep.failures
            .push(format!("scratch {}: {e}", scratch.display()));
        return rep;
    }

    let (projects, mut problems) = projects(root, &scratch);
    rep.failures.append(&mut problems);
    let labels: Vec<String> = projects.iter().map(|p| p.label.clone()).collect();
    rep.failures.extend(ledger_problems(&ledger, &labels));
    let examples = projects
        .iter()
        .filter(|p| p.label.starts_with("examples/"))
        .count() as u64;
    if examples != EXAMPLE_PROJECTS {
        rep.failures.push(format!(
            "found {examples} example projects, EXAMPLE_PROJECTS says {EXAMPLE_PROJECTS}: \
             move the constant in rust/crates/xtask/src/emit_diff.rs with the example"
        ));
    }
    let mut failing = 0usize;
    let mut proposals: Option<String> = opts.propose.as_ref().map(|_| String::new());
    // Decide, in project order, what each project is: skipped by `--only`,
    // reported as unmeasurable, or compared. Only the comparisons build.
    enum Step {
        Note(String),
        Failure(String),
        Compare(Project),
    }
    let mut steps: Vec<Step> = Vec::new();
    for p in projects {
        if !opts.only.is_empty() && !opts.only.iter().any(|o| p.label.contains(o.as_str())) {
            continue;
        }
        let build_dir = match p.sub {
            Some(s) => p.source.join(s),
            None => p.source.clone(),
        };
        if let Some(fix) = missing_surface(&build_dir, root) {
            steps.push(if skip {
                Step::Note(format!(
                    "UNMEASURED {}: no FFI surface, SKY_LIVE_TESTS=skip ({fix})",
                    p.label
                ))
            } else {
                Step::Failure(format!(
                    "{}: declares a dependency and has no generated FFI surface; run \
                     {fix} (or `xtask emit-diff --install`). A project that cannot be \
                     built is not a pass.",
                    p.label
                ))
            });
            continue;
        }
        if let Some(fix) = missing_desktop_headers(&build_dir) {
            steps.push(if skip {
                Step::Note(format!(
                    "UNMEASURED {}: no desktop headers, SKY_LIVE_TESTS=skip ({fix})",
                    p.label
                ))
            } else {
                Step::Failure(format!(
                    "{}: builds a cgo GUI toolkit and this host lacks its development \
                     headers; {fix}. A project that cannot be built is not a pass.",
                    p.label
                ))
            });
            continue;
        }
        steps.push(Step::Compare(p));
    }
    // The comparisons run on COMPARE_WORKERS threads. Each project builds in
    // its own scratch copy (its path is fixed by its label, the same for the
    // base and the tree build), so two projects never share a directory; each
    // comparison marks its own copy of `used` and writes its own proposals,
    // and the results are taken in project order below, so the report, the
    // count and the entries a run marks are those of one project after
    // another. A run stops taking new projects once STOP_AFTER_FAILING have
    // failed (unless it writes proposals); the in-order pass below discards
    // anything a worker built past that point.
    struct Done {
        result: Result<(usize, usize, usize), String>,
        used: Vec<bool>,
        proposals: Option<String>,
        secs: f64,
    }
    let compares: Vec<(usize, &Project)> = steps
        .iter()
        .enumerate()
        .filter_map(|(i, s)| match s {
            Step::Compare(p) => Some((i, p)),
            _ => None,
        })
        .collect();
    let want_proposals = proposals.is_some();
    let failed_so_far = std::sync::atomic::AtomicUsize::new(0);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: std::sync::Mutex<BTreeMap<usize, Done>> = std::sync::Mutex::new(BTreeMap::new());
    std::thread::scope(|sc| {
        for _ in 0..COMPARE_WORKERS.min(compares.len().max(1)) {
            sc.spawn(|| loop {
                use std::sync::atomic::Ordering::SeqCst;
                if !want_proposals && failed_so_far.load(SeqCst) >= STOP_AFTER_FAILING {
                    break;
                }
                let k = next.fetch_add(1, SeqCst);
                let Some((i, p)) = compares.get(k) else {
                    break;
                };
                let started = Instant::now();
                let mut used_here = vec![false; ledger.len()];
                let mut proposals_here: Option<String> = want_proposals.then(String::new);
                let result = compare(
                    p,
                    &base,
                    &head,
                    &scratch,
                    &ledger,
                    &mut used_here,
                    &mut proposals_here,
                );
                if result.is_err() {
                    failed_so_far.fetch_add(1, SeqCst);
                }
                results.lock().expect("results").insert(
                    *i,
                    Done {
                        result,
                        used: used_here,
                        proposals: proposals_here,
                        secs: started.elapsed().as_secs_f64(),
                    },
                );
            });
        }
    });
    let mut results = results.into_inner().expect("results");
    for (i, step) in steps.into_iter().enumerate() {
        let p = match step {
            Step::Note(l) => {
                rep.lines.push(l);
                continue;
            }
            Step::Failure(f) => {
                rep.failures.push(f);
                continue;
            }
            Step::Compare(p) => p,
        };
        if failing >= STOP_AFTER_FAILING && proposals.is_none() {
            rep.lines.push(format!(
                "stopped after {STOP_AFTER_FAILING} projects that differ from the base"
            ));
            break;
        }
        let Some(done) = results.remove(&i) else {
            // Not built: the workers stopped at the failure limit first.
            rep.lines.push(format!(
                "stopped after {STOP_AFTER_FAILING} projects that differ from the base"
            ));
            break;
        };
        for (u, d) in used.iter_mut().zip(&done.used) {
            *u |= *d;
        }
        if let (Some(all), Some(mine)) = (proposals.as_mut(), done.proposals) {
            all.push_str(&mine);
        }
        match done.result {
            Ok((files, accepted, pinned)) => {
                rep.assertions += 1;
                // Only a project that passed judges its entries: in a project
                // that failed, a file can stop at an earlier line.
                compared.push(p.label.clone());
                let mut note = if accepted == 0 {
                    String::new()
                } else {
                    format!(", {accepted} line(s) differ as {LEDGER} accepts")
                };
                if pinned > 0 {
                    note.push_str(&format!(
                        ", {pinned} file(s) as its [[accept_file]] entries pin them"
                    ));
                }
                rep.lines.push(format!(
                    "ok {}: {files} file(s) identical{note} ({:.0} s)",
                    p.label, done.secs
                ));
            }
            Err(e) => {
                rep.assertions += 1;
                failing += 1;
                rep.failures.push(format!("{}: {e}", p.label));
            }
        }
    }
    rep.failures.extend(unused_entries(
        &ledger,
        &used,
        &compared,
        opts.only.is_empty(),
    ));
    if !opts.only.is_empty() {
        for (e, _) in ledger
            .iter()
            .zip(&used)
            .filter(|(e, u)| e.rule.is_some() && !**u)
        {
            rep.lines.push(format!(
                "note {LEDGER}:{}: rule `{}` matched nothing in this subset (only a full run \
                 judges a rule entry)",
                e.line,
                e.rule.as_deref().unwrap_or("")
            ));
        }
    }
    if let (Some(path), Some(text)) = (&opts.propose, &proposals) {
        match std::fs::write(path, text) {
            Ok(()) => rep.lines.push(format!(
                "emit-diff: proposed entries written to {} (read each before copying it \
                 into {LEDGER})",
                path.display()
            )),
            Err(e) => rep
                .failures
                .push(format!("--propose {}: {e}", path.display())),
        }
    }
    let _ = std::fs::remove_dir_all(&scratch);
    rep
}

/// Every project, in a fixed order. The large app is generated into
/// `scratch/gen`.
fn projects(root: &Path, scratch: &Path) -> (Vec<Project>, Vec<String>) {
    let mut out = Vec::new();
    let mut problems = Vec::new();
    let examples = root.join("examples");
    let mut names: Vec<String> = std::fs::read_dir(&examples)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.path().join("src").is_dir())
                .filter_map(|e| e.file_name().to_str().map(String::from))
                // USER RULE (anzellai/sky#299): examples/76-ai-shell-command is
                // excluded from CI in general; skip it by name.
                .filter(|n| !crate::ci_excluded::is_ci_excluded(n))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    for n in names {
        out.push(Project {
            label: format!("examples/{n}"),
            source: examples.join(&n),
            sub: None,
            base_source: None,
        });
    }
    for (n, entries) in MANUAL_SPLIT {
        for (sub, _) in *entries {
            out.push(Project {
                label: format!("examples/{n}/{sub}"),
                source: examples.join(n),
                sub: Some(sub),
                base_source: None,
            });
        }
    }
    for &n in BENCH_SIZES {
        let dir = scratch.join("gen").join(format!("bench-spa-{n}"));
        let params = bench_app::Params {
            fields: n,
            arms: n,
            modules: 16,
            seed: 1,
            spa: true,
            distinct: false,
            point_free: false,
            tuple_results: false,
        };
        let base_dir = scratch.join("gen").join(format!("bench-spa-{n}-base"));
        match bench_app::write(params, &dir).and_then(|_| base_variant(&dir, &base_dir)) {
            Ok(()) => out.push(Project {
                label: format!("bench-spa-{n}"),
                source: dir,
                sub: None,
                base_source: Some(base_dir),
            }),
            Err(e) => problems.push(format!("bench-spa-{n}: bench-gen: {e}")),
        }
    }
    (out, problems)
}

/// The `sky install` a project needs before it can build, when it declares a
/// dependency and has no generated surface.
fn missing_surface(dir: &Path, root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join("sky.toml")).ok()?;
    let (go, sky) = declares_real_deps(&text);
    let ffi = std::fs::read_dir(dir.join("sky-ffi"))
        .map(|rd| {
            rd.filter_map(|e| e.ok()).any(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.ends_with(".kernel.json"))
            })
        })
        .unwrap_or(false);
    let deps = dir.join(".skydeps").is_dir();
    if (go && !ffi) || (sky && !deps) {
        let rel = dir.strip_prefix(root).unwrap_or(dir);
        Some(format!("`(cd {} && sky install)`", rel.display()))
    } else {
        None
    }
}

/// The pkg-config modules a Fyne project needs on Linux: go-gl/glfw v3.4
/// builds its X11 and its Wayland back ends and links OpenGL. The same list,
/// with the apt package of each, is in `DESKTOP_DEPS_SCRIPT`; a test keeps
/// the two equal.
pub const DESKTOP_PKG_CONFIG: &[&str] = &[
    "gl",
    "x11",
    "xrandr",
    "xxf86vm",
    "xi",
    "xcursor",
    "xinerama",
    "wayland-client",
    "wayland-cursor",
    "wayland-egl",
    "xkbcommon",
];

/// Installs (and checks) the headers in `DESKTOP_PKG_CONFIG`.
pub const DESKTOP_DEPS_SCRIPT: &str = "scripts/ci/install-desktop-build-deps.sh";

/// Whether a project's sky.toml declares a Go dependency that builds a cgo
/// GUI toolkit against the host's desktop headers (Fyne).
pub fn needs_desktop_headers(sky_toml: &str) -> bool {
    sky_toml.contains("\"fyne.io/fyne")
}

/// What to install, when `dir` builds a cgo GUI toolkit on Linux and a
/// module of `DESKTOP_PKG_CONFIG` (or pkg-config itself) is missing. Before
/// this check the build failed deep in cgo (`wayland-client-core.h: No such
/// file or directory`) and the gate reported only that the tree could not
/// build the project. macOS builds Fyne against its own frameworks.
fn missing_desktop_headers(dir: &Path) -> Option<String> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let text = std::fs::read_to_string(dir.join("sky.toml")).ok()?;
    if !needs_desktop_headers(&text) {
        return None;
    }
    let missing: Vec<&str> = DESKTOP_PKG_CONFIG
        .iter()
        .copied()
        .filter(|m| {
            !Command::new("pkg-config")
                .args(["--exists", m])
                .status()
                .is_ok_and(|s| s.success())
        })
        .collect();
    if missing.is_empty() {
        None
    } else {
        Some(format!(
            "pkg-config finds no {} (or pkg-config is not installed): run \
             `bash {DESKTOP_DEPS_SCRIPT}` (apt: pkg-config libgl1-mesa-dev xorg-dev \
             libwayland-dev libxkbcommon-dev)",
            missing.join(", ")
        ))
    }
}

/// `--install`: `sky install` (the tree's compiler) in every example project
/// that needs it.
fn install_surfaces(root: &Path) -> i32 {
    let sky = match crate::config_matrix::sky_binary(root) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("emit-diff: the tree's sky: {e}");
            return 1;
        }
    };
    let scratch =
        std::env::temp_dir().join(format!("sky-emit-diff-install-{}", std::process::id()));
    let (projects, _) = projects(root, &scratch);
    let _ = std::fs::remove_dir_all(&scratch);
    let mut failed = 0;
    for p in projects.iter().filter(|p| p.label.starts_with("examples/")) {
        let dir = match p.sub {
            Some(s) => p.source.join(s),
            None => p.source.clone(),
        };
        if missing_surface(&dir, root).is_none() {
            continue;
        }
        println!("emit-diff: sky install in {}", p.label);
        let ok = Command::new(&sky)
            .arg("install")
            .current_dir(&dir)
            .status()
            .is_ok_and(|s| s.success());
        if !ok || missing_surface(&dir, root).is_some() {
            eprintln!("emit-diff: sky install failed in {}", p.label);
            failed += 1;
        }
    }
    i32::from(failed > 0)
}

/// Build `p` with `base`, then with `head`, from the same scratch path, and
/// compare. `Ok((files compared, lines accepted, files pinned))` when every
/// file is identical but for line pairs the ledger accepts and whole files
/// its `[[accept_file]]` entries pin (marked in `used`).
fn compare(
    p: &Project,
    base: &Path,
    head: &Path,
    scratch: &Path,
    ledger: &[Accept],
    used: &mut [bool],
    proposals: &mut Option<String>,
) -> Result<(usize, usize, usize), String> {
    let work = scratch.join("work").join(p.label.replace('/', "__"));
    let run = |sky: &Path,
               source: &Path|
     -> Result<(Option<i32>, BTreeMap<String, Vec<u8>>, String), String> {
        let _ = std::fs::remove_dir_all(&work);
        copy_tree(source, &work).map_err(|e| format!("copy: {e}"))?;
        let src_dir = match p.sub {
            Some(s) => source.join(s),
            None => source.to_path_buf(),
        };
        let dir = match p.sub {
            Some(s) => work.join(s),
            None => work.clone(),
        };
        // #473: the generated bindings in sky-ffi/ fit one version of each
        // Go module. The version the copy's build resolves must be that
        // version, or the build fails on a method one version lacks.
        let generated = surface_versions(&src_dir)?;
        // One log per project: two projects build at once (COMPARE_WORKERS).
        let log = scratch.join(format!("build-{}.log", p.label.replace('/', "__")));
        let (code, log) = build(sky, &dir, &log)?;
        check_resolved_versions(&generated, &dir)?;
        Ok((code, collect(&work)?, log))
    };
    let (base_code, base_files, base_log) =
        run(base, p.base_source.as_deref().unwrap_or(&p.source))?;
    let (head_code, head_files, head_log) = run(head, &p.source)?;
    let _ = std::fs::remove_dir_all(&work);
    if base_code != head_code {
        return Err(format!(
            "the base build exited {base_code:?}, the tree's build {head_code:?}\n\
             --- base log tail ---\n{}\n--- tree log tail ---\n{}",
            tail(&base_log),
            tail(&head_log)
        ));
    }
    // Both builds failing the same way is not a match: a runtime that no
    // longer builds for one target (#230: a `!js` kernel called from a file
    // every target builds) fails the base too, because the base embeds this
    // tree's runtime, and the files the failed step would write are then
    // missing on both sides. The tree's build must succeed.
    if head_code != Some(0) {
        return Err(format!(
            "the tree's build exited {head_code:?} (the base's too): a project neither \
             compiler builds is not a match\n{}",
            tail(&head_log)
        ));
    }
    if !head_files.keys().any(|k| k.ends_with(".go")) {
        return Err(format!(
            "the build emitted no Go (exit {head_code:?})\n{}",
            tail(&head_log)
        ));
    }
    let mut diffs = Vec::new();
    let mut accepted_lines = 0;
    let mut pinned = 0;
    // Where a failing pinnable file's two full texts are kept for review.
    // A run starts each project's copies afresh.
    let review = cache_root().ok().map(|r| r.join("review"));
    if let Some(r) = &review {
        let _ = std::fs::remove_dir_all(r.join(p.label.replace('/', "__")));
    }
    for (k, v) in &base_files {
        match head_files.get(k) {
            None => diffs.push(format!("only the base wrote {k}")),
            Some(h) if h != v => {
                // A whole-file pin is judged by its two hashes alone.
                if let Some(j) = whole_file_hit(&p.label, k, Some(v), h, ledger) {
                    used[j] = true;
                    pinned += 1;
                    continue;
                }
                let (b, t) = (String::from_utf8_lossy(v), String::from_utf8_lossy(h));
                match accepted(&p.label, k, &b, &t, ledger, used) {
                    Ok(n) => accepted_lines += n,
                    Err(e) if proposals.is_some() => {
                        let out = proposals.as_mut().expect("checked");
                        if file_pinnable(k) {
                            out.push_str(&accept_file_block(&p.label, k, Some(v), h));
                            out.push('\n');
                        } else {
                            match propose_lines(&p.label, k, &b, &t, ledger) {
                                Ok(text) => out.push_str(&text),
                                Err(why) => out.push_str(&format!(
                                    "# {} {k}: no line proposal ({why})\n\n",
                                    p.label
                                )),
                            }
                        }
                        diffs.push(format!("{k} differs{e}"));
                    }
                    Err(e) => diffs.push(format!(
                        "{k} differs{e}{}",
                        pin_hint(&p.label, k, Some(v), h, ledger, review.as_deref())
                    )),
                }
            }
            _ => {}
        }
    }
    for k in head_files.keys().filter(|k| !base_files.contains_key(*k)) {
        let h = &head_files[k];
        match added_file(&p.label, k, ledger)
            .or_else(|| whole_file_hit(&p.label, k, None, h, ledger))
        {
            Some(j) => {
                used[j] = true;
                if ledger[j].whole_file {
                    pinned += 1;
                }
            }
            None => diffs.push(format!(
                "only the tree wrote {k}{}",
                pin_hint(&p.label, k, None, h, ledger, review.as_deref())
            )),
        }
    }
    if diffs.is_empty() {
        return Ok((head_files.len(), accepted_lines, pinned));
    }
    let n = diffs.len();
    let runtime = diffs.iter().any(|d| d.contains("/rt/"));
    diffs.truncate(12);
    let mut msg = format!(
        "{n} file(s) differ from the base:\n  {}",
        diffs.join("\n  ")
    );
    if runtime {
        msg.push_str(
            "\n  A file under rt/ differs. The base embeds this tree's runtime-go/ and \
             sky-stdlib/ unless one was named with --base or SKY_EMIT_DIFF_BASE: a named \
             base must embed them too.",
        );
    }
    Err(msg)
}

/// The `[[accept]]` entries (`--propose`) that would accept every changed
/// line of `file` no entry accepts: one per distinct line pair, named by the
/// SHA-256 of both lines, with the first characters of each in a comment and
/// a `reason` for the reviewer to write. `Err` when the two texts do not line
/// up once the rule additions are stripped (no line entry can accept that).
pub fn propose_lines(
    project: &str,
    file: &str,
    base: &str,
    head: &str,
    ledger: &[Accept],
) -> Result<String, String> {
    let (stripped, _) = strip_rule_additions(base, head, ledger);
    let (b, h): (Vec<&str>, Vec<&str>) = (base.lines().collect(), stripped.lines().collect());
    if b.len() != h.len() {
        return Err(format!("{} base lines, {} tree lines", b.len(), h.len()));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut out = String::new();
    for (x, y) in b.iter().zip(&h) {
        if x == y || !seen.insert((*x, *y)) {
            continue;
        }
        let mut scratch = vec![false; ledger.len()];
        if accepted(
            project,
            file,
            &format!("{x}\n"),
            &format!("{y}\n"),
            ledger,
            &mut scratch,
        )
        .is_ok()
        {
            continue;
        }
        let cut = |s: &str| s.trim_start().chars().take(100).collect::<String>();
        let label = project.rsplit('/').next().unwrap_or(project);
        out.push_str(&format!(
            "# {label}: old {}...\n#     new {}...\n[[accept]]\nbase_tag = \"{BASE_TAG}\"\n\
             project = \"{project}\"\nfile = \"{file}\"\nold_sha256 = \"{}\"\n\
             new_sha256 = \"{}\"\nreason = \"<the change, and the tests that own it>\"\n\n",
            cut(x),
            cut(y),
            sha256_text(x),
            sha256_text(y)
        ));
    }
    Ok(out)
}

/// What a failing pinnable file adds to the report: the ready-to-paste
/// `[[accept_file]]` entry (for a reviewer who has read the diff), where the
/// full base and tree texts were kept for that reading, and the entry that
/// names the file with other hashes, if any. Nothing for a file that may not
/// be pinned whole.
fn pin_hint(
    project: &str,
    file: &str,
    base: Option<&[u8]>,
    head: &[u8],
    ledger: &[Accept],
    review: Option<&Path>,
) -> String {
    if !file_pinnable(file) {
        return String::new();
    }
    let mut out = String::new();
    if let Some(e) = ledger
        .iter()
        .find(|e| e.whole_file && e.project == project && e.file == file)
    {
        out.push_str(&format!(
            "\n    {LEDGER}:{} pins this file with other hashes",
            e.line
        ));
    }
    if let Some(dir) = review.map(|r| r.join(project.replace('/', "__"))) {
        let kept = |side: &str, bytes: &[u8]| -> Option<PathBuf> {
            let to = dir.join(side).join(file);
            std::fs::create_dir_all(to.parent()?).ok()?;
            std::fs::write(&to, bytes).ok()?;
            Some(to)
        };
        let b = base.and_then(|b| kept("base", b));
        if let Some(t) = kept("tree", head) {
            out.push_str(&format!(
                "\n    the full texts: {} and {} (diff them before pinning)",
                b.map(|b| b.display().to_string())
                    .unwrap_or_else(|| "(no base file)".to_string()),
                t.display()
            ));
        }
    }
    out.push_str("\n    once the diff is read and owned by a test, pin it:\n");
    for l in accept_file_block(project, file, base, head).lines() {
        out.push_str("      ");
        out.push_str(l);
        out.push('\n');
    }
    out.truncate(out.trim_end().len());
    out
}

/// The first differing line of two texts, for the report.
fn first_difference(a: &[u8], b: &[u8]) -> String {
    let (a, b) = (String::from_utf8_lossy(a), String::from_utf8_lossy(b));
    for (i, (x, y)) in a.lines().zip(b.lines()).enumerate() {
        if x != y {
            let cut = |s: &str| s.chars().take(160).collect::<String>();
            return format!(
                " at line {}:\n      base: {}\n      tree: {}",
                i + 1,
                cut(x),
                cut(y)
            );
        }
    }
    format!(
        " in length ({} vs {} lines)",
        a.lines().count(),
        b.lines().count()
    )
}

fn tail(log: &str) -> String {
    let lines: Vec<&str> = log.lines().collect();
    lines[lines.len().saturating_sub(20)..].join("\n")
}

/// `sky build src/Main.sky` in `dir`, bounded, its output in `log`. Returns
/// the exit code (`None` for a signal) and the log text.
fn build(sky: &Path, dir: &Path, log: &Path) -> Result<(Option<i32>, String), String> {
    let out = std::fs::File::create(log).map_err(|e| format!("log {}: {e}", log.display()))?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(sky);
    cmd.args(["build", "src/Main.sky"])
        .current_dir(dir)
        .env("SKY_BUILD_COMMIT", PIN_COMMIT)
        .env("SKY_BUILD_EPOCH", PIN_EPOCH)
        .env("SKY_PRECOMPRESS", "off")
        .env_remove(project_pinned_env())
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err);
    let code = bounded(
        cmd,
        BUILD_BOUND,
        &format!("`sky build` in {}", dir.display()),
    )?;
    let text = std::fs::read_to_string(log).unwrap_or_default();
    Ok((code, text))
}

/// The `require` lines of a go.mod: module path to version. Both the block
/// form and the one-line form are read, `// indirect` comments dropped.
pub fn go_mod_requires(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut in_block = false;
    for raw in text.lines() {
        let line = raw.split("//").next().unwrap_or("").trim();
        if in_block {
            if line == ")" {
                in_block = false;
                continue;
            }
        } else if line == "require (" {
            in_block = true;
            continue;
        }
        let rest = if in_block {
            line
        } else if let Some(r) = line.strip_prefix("require ") {
            r.trim()
        } else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        if let (Some(m), Some(v)) = (parts.next(), parts.next()) {
            out.insert(m.to_string(), v.to_string());
        }
    }
    out
}

/// The Go module (of `requires`) that provides package `pkg`: the longest
/// module path that is `pkg` or a parent of it. `None` for a standard
/// library package (its first element has no dot) and for a package no
/// module provides.
pub fn module_of_package<'a>(
    pkg: &str,
    requires: &'a BTreeMap<String, String>,
) -> Option<(&'a str, &'a str)> {
    if !pkg
        .split('/')
        .next()
        .is_some_and(|first| first.contains('.'))
    {
        return None;
    }
    requires
        .iter()
        .filter(|(m, _)| pkg == m.as_str() || pkg.starts_with(&format!("{m}/")))
        .max_by_key(|(m, _)| m.len())
        .map(|(m, v)| (m.as_str(), v.as_str()))
}

/// The version of each Go module the project's generated FFI surface
/// (`sky-ffi/*.kernel.json`) was made from: the version `sky install`
/// resolved, as its `sky-out/go.mod` records it. Empty for a project with
/// no surface. An `Err` names the `sky install` that records it, when a
/// surface package of a module has no version there.
pub fn surface_versions(project: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut packages = Vec::new();
    if let Ok(rd) = std::fs::read_dir(project.join("sky-ffi")) {
        for e in rd.filter_map(|e| e.ok()) {
            let name = e.file_name().to_string_lossy().to_string();
            if !name.ends_with(".kernel.json") {
                continue;
            }
            let text = std::fs::read_to_string(e.path())
                .map_err(|err| format!("sky-ffi/{name}: {err}"))?;
            let json: serde_json::Value =
                serde_json::from_str(&text).map_err(|err| format!("sky-ffi/{name}: {err}"))?;
            if let Some(pkg) = json.get("package").and_then(|v| v.as_str()) {
                packages.push((name, pkg.to_string()));
            }
        }
    }
    packages.sort();
    let external: Vec<_> = packages
        .iter()
        .filter(|(_, pkg)| pkg.split('/').next().is_some_and(|f| f.contains('.')))
        .collect();
    if external.is_empty() {
        return Ok(BTreeMap::new());
    }
    let go_mod = project.join("sky-out").join("go.mod");
    let requires = go_mod_requires(&std::fs::read_to_string(&go_mod).unwrap_or_default());
    let mut out = BTreeMap::new();
    for (name, pkg) in external {
        match module_of_package(pkg, &requires) {
            Some((m, v)) => {
                out.insert(m.to_string(), v.to_string());
            }
            None => {
                return Err(format!(
                    "sky-ffi/{name} was generated from {pkg}, and {} records no version of \
                     its module, so the version the bindings fit is not known: run `(cd {} && \
                     sky install)` (or `xtask emit-diff --install`)",
                    go_mod.display(),
                    project.display()
                ));
            }
        }
    }
    Ok(out)
}

/// Fail, naming both versions, when the build in `dir` resolved a Go module
/// at another version than the one its bindings were generated from
/// (`generated`, from [`surface_versions`]). Every go.mod the build wrote is
/// read: `sky-out/go.mod`, and each Sky.Spa leg's under `.split/`. A module
/// no go.mod requires is not this failure (the build itself names it).
pub fn check_resolved_versions(
    generated: &BTreeMap<String, String>,
    dir: &Path,
) -> Result<(), String> {
    if generated.is_empty() {
        return Ok(());
    }
    let mut go_mods = vec![dir.join("sky-out").join("go.mod")];
    if let Ok(rd) = std::fs::read_dir(dir.join(".split")) {
        let mut legs: Vec<PathBuf> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.path().join("sky-out").join("go.mod"))
            .collect();
        legs.sort();
        go_mods.extend(legs);
    }
    let mut wrong = Vec::new();
    for go_mod in go_mods.iter().filter(|g| g.is_file()) {
        let resolved = go_mod_requires(&std::fs::read_to_string(go_mod).unwrap_or_default());
        for (m, want) in generated {
            if let Some(got) = resolved.get(m).filter(|got| *got != want) {
                let rel = go_mod.strip_prefix(dir).unwrap_or(go_mod);
                wrong.push(format!(
                    "{m}: the bindings in sky-ffi/ were generated from {want}, the build \
                     resolved {got} ({})",
                    rel.display()
                ));
            }
        }
    }
    if wrong.is_empty() {
        return Ok(());
    }
    Err(format!(
        "the Go module version the build resolved is not the one the FFI bindings were \
         generated from (#473):\n  {}\n  Regenerate the surface at the version the build \
         uses (`sky install` in the project, or `xtask emit-diff --install`), or pin the \
         version in sky.toml [\"go.dependencies\"].",
        wrong.join("\n  ")
    ))
}

/// The variable through which a parent `sky` hands its stamp to its children
/// (`project::build_stamp::PINNED_ENV`): never inherited from the caller.
fn project_pinned_env() -> &'static str {
    project::build_stamp::PINNED_ENV
}

/// Directories never copied into the scratch copy: the outputs of an earlier
/// build in the source tree.
const NOT_COPIED: &[&str] = &[
    "sky-out",
    ".skycache",
    ".skyapp",
    ".split",
    ".sky",
    ".skydata",
    "node_modules",
];

/// The `Std.App` builders new since [`BASE_TAG`] that the generated Sky.Spa
/// bench app declares. The base compiler's client build refuses a builder it
/// does not know, and it needs none of these declarations (v0.33.0 made a
/// guard or `withPublicRpc` mandatory for a server arm, P10b). So the base
/// builds the same app without these lines, and the tree's extra emission
/// for them must still pass the ledger.
pub const BASE_UNKNOWN_BUILDERS: &[&str] = &["App.withPublicRpc", "App.withClientInput"];

/// Write `base_dir`: a copy of the generated app `dir` whose `src/Main.sky`
/// has no `|> <builder> [...]` line for a [`BASE_UNKNOWN_BUILDERS`] builder.
/// Fails when such a line is missing, so the variant cannot silently equal
/// the source.
fn base_variant(dir: &Path, base_dir: &Path) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(base_dir);
    copy_tree(dir, base_dir).map_err(|e| format!("copy: {e}"))?;
    let main = base_dir.join("src").join("Main.sky");
    let text = std::fs::read_to_string(&main).map_err(|e| format!("{}: {e}", main.display()))?;
    let (kept, dropped) = drop_builder_lines(&text, BASE_UNKNOWN_BUILDERS);
    if dropped != BASE_UNKNOWN_BUILDERS.len() {
        return Err(format!(
            "{}: expected one line for each of {} to drop, dropped {dropped}",
            main.display(),
            BASE_UNKNOWN_BUILDERS.join(", ")
        ));
    }
    std::fs::write(&main, kept).map_err(|e| format!("{}: {e}", main.display()))
}

/// `text` without its `|> <builder> ...` lines, and how many it dropped.
pub fn drop_builder_lines(text: &str, builders: &[&str]) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut dropped = 0;
    for line in text.split_inclusive('\n') {
        let t = line.trim_start();
        let named = t.strip_prefix("|> ").is_some_and(|rest| {
            builders
                .iter()
                .any(|b| rest.strip_prefix(b).is_some_and(|r| r.starts_with(' ')))
        });
        if named {
            dropped += 1;
        } else {
            out.push_str(line);
        }
    }
    (out, dropped)
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let name = e.file_name();
        let src = e.path();
        let dst = to.join(&name);
        let ty = e.file_type()?;
        if ty.is_dir() {
            if NOT_COPIED.iter().any(|n| name == *n) {
                continue;
            }
            copy_tree(&src, &dst)?;
        } else if ty.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(std::fs::read_link(&src)?, &dst)?;
        } else {
            let n = name.to_string_lossy();
            if n.ends_with(".db") || n.ends_with(".db-wal") || n.ends_with(".db-shm") {
                continue;
            }
            std::fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

/// Directories never compared: caches, fetched or generated inputs, and the
/// build identity.
const NOT_COMPARED_DIRS: &[&str] = &[
    ".skycache",
    ".skydeps",
    "sky-ffi",
    ".sky",
    ".skydata",
    "node_modules",
    "skybuildinfo",
];

/// Every compared file under `dir`, by its path relative to `dir`, with the
/// hashed wasm name normalised.
fn collect(dir: &Path) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out).map_err(|e| format!("read {}: {e}", dir.display()))?;
    Ok(out)
}

fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) -> std::io::Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        let path = e.path();
        let ty = e.file_type()?;
        if ty.is_dir() {
            if !NOT_COMPARED_DIRS.contains(&name.as_str()) {
                walk(root, &path, out)?;
            }
            continue;
        }
        if !ty.is_file() || !compared_file(&name) {
            continue;
        }
        let bytes = std::fs::read(&path)?;
        let Ok(text) = String::from_utf8(bytes) else {
            continue; // a binary: the app, a font, an image
        };
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        out.insert(
            normalise_wasm_name(&rel),
            normalise_wasm_name(&text).into_bytes(),
        );
    }
    Ok(())
}

fn compared_file(name: &str) -> bool {
    !(name.starts_with('.')
        || name == "sky-precompress.json"
        || [".wasm", ".br", ".gz", ".db", ".db-wal", ".db-shm"]
            .iter()
            .any(|x| name.ends_with(x)))
}

/// `main.<hex>.wasm` -> `main.<hash>.wasm`.
fn normalise_wasm_name(s: &str) -> String {
    const PRE: &str = "main.";
    const POST: &str = ".wasm";
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(PRE) {
        out.push_str(&rest[..i + PRE.len()]);
        let after = &rest[i + PRE.len()..];
        let hex = after.bytes().take_while(|b| b.is_ascii_hexdigit()).count();
        if hex >= 8 && after[hex..].starts_with(POST) {
            out.push_str("<hash>");
            rest = &after[hex..];
        } else {
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn version_of(sky: &Path) -> String {
    Command::new(sky)
        .arg("--version")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "version unknown".to_string())
}

/// The release asset of [`BASE_TAG`] for this platform (fetched once,
/// checked against the release's checksums).
fn release_asset() -> Result<PathBuf, String> {
    let asset = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "sky-darwin-arm64",
        ("linux", "x86_64") => "sky-linux-x64",
        ("linux", "aarch64") => "sky-linux-arm64",
        (os, arch) => {
            return Err(format!(
                "{BASE_TAG} has no release binary for {os}/{arch}; build a base sky and pass \
                 it with SKY_EMIT_DIFF_BASE"
            ))
        }
    };
    let cache = cache_root()?.join(BASE_TAG);
    let bin = cache.join(asset);
    if bin.is_file() {
        return Ok(bin);
    }
    std::fs::create_dir_all(&cache).map_err(|e| format!("{}: {e}", cache.display()))?;
    let url = format!("https://github.com/anzellai/sky/releases/download/{BASE_TAG}");
    let tarball = format!("{asset}.tar.gz");
    let fetch = |name: &str| -> Result<PathBuf, String> {
        let to = cache.join(name);
        let ok = Command::new("curl")
            .args(["-fsSL", "--retry", "3", "-o"])
            .arg(&to)
            .arg(format!("{url}/{name}"))
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            Ok(to)
        } else {
            Err(format!(
                "could not fetch {url}/{name} (curl); fetch it by hand or pass a base with \
                 SKY_EMIT_DIFF_BASE"
            ))
        }
    };
    let sums = std::fs::read_to_string(fetch("checksums.txt")?).map_err(|e| e.to_string())?;
    let want = sums
        .lines()
        .find_map(|l| {
            let mut f = l.split_whitespace();
            let (h, n) = (f.next()?, f.next()?);
            (n == tarball).then(|| h.to_string())
        })
        .ok_or_else(|| format!("checksums.txt of {BASE_TAG} does not list {tarball}"))?;
    let tgz = fetch(&tarball)?;
    let got = sha256_of(&tgz)?;
    if got != want {
        let _ = std::fs::remove_file(&tgz);
        return Err(format!(
            "{tarball} has sha256 {got}, checksums.txt of {BASE_TAG} says {want}"
        ));
    }
    let ok = Command::new("tar")
        .arg("-xzf")
        .arg(&tgz)
        .arg("-C")
        .arg(&cache)
        .arg(asset)
        .status()
        .is_ok_and(|s| s.success());
    if !ok || !bin.is_file() {
        return Err(format!("{tarball} did not unpack {asset}"));
    }
    Ok(bin)
}

/// The trees a `sky` binary embeds that decide the files it writes beside
/// `main.go`: the runtime (copied to `sky-out/rt`) and the stdlib.
const EMBED_TREES: &[&str] = &["runtime-go", "sky-stdlib"];

/// The longest the base compiler's `cargo build` may take (a cold target).
const BASE_BUILD_BOUND: Duration = Duration::from_secs(3600);

/// The base of a run, and the reason the gate chose it (printed first).
pub struct Base {
    pub path: PathBuf,
    pub why: String,
}

fn cache_root() -> Result<PathBuf, String> {
    Ok(std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .ok_or("neither XDG_CACHE_HOME nor HOME is set")?
        .join("sky/emit-diff"))
}

/// The base compiler.
///
/// * `explicit`, else `SKY_EMIT_DIFF_BASE`: used as named;
/// * else, when [`EMBED_TREES`] are the same at [`BASE_TAG`] and `HEAD`: the
///   release asset of [`BASE_TAG`];
/// * else: the [`BASE_TAG`] compiler built with `HEAD`'s [`EMBED_TREES`]
///   ([`build_base`]), so the gate measures only what the compiler emits.
///
/// There is no fallback: a step that cannot be done is an `Err`.
pub fn choose_base(root: &Path, explicit: Option<PathBuf>) -> Result<Base, String> {
    let named = explicit.or_else(|| std::env::var_os("SKY_EMIT_DIFF_BASE").map(PathBuf::from));
    if let Some(p) = named {
        return if p.is_file() {
            Ok(Base {
                path: p,
                why: "named by --base or SKY_EMIT_DIFF_BASE (it must embed this tree's \
                      runtime-go/ and sky-stdlib/)"
                    .to_string(),
            })
        } else {
            Err(format!("{} is not a file", p.display()))
        };
    }
    let mut notes = Vec::new();
    ensure_tag(root, &mut notes)?;
    let drift = git(
        root,
        &["diff", "--name-only", BASE_TAG, "HEAD", "--"],
        EMBED_TREES,
    )?;
    let drift: Vec<&str> = drift.lines().filter(|l| !l.is_empty()).collect();
    if drift.is_empty() {
        let path = release_asset()?;
        notes.push(format!(
            "the release asset of {BASE_TAG}, because runtime-go/ and sky-stdlib/ are \
             unchanged since {BASE_TAG}"
        ));
        return Ok(Base {
            path,
            why: notes.join("; "),
        });
    }
    let shown: Vec<&str> = drift.iter().take(6).copied().collect();
    let more = drift.len() - shown.len();
    let (path, how) = build_base(root)?;
    notes.push(format!(
        "the {BASE_TAG} compiler built with this tree's runtime-go/ and sky-stdlib/ ({how}), \
         because {} file(s) there changed since {BASE_TAG}: {}{}",
        drift.len(),
        shown.join(", "),
        if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        }
    ));
    Ok(Base {
        path,
        why: notes.join("; "),
    })
}

/// `git -C dir <args> <paths>`, its stdout, or an `Err` naming the command.
fn git(dir: &Path, args: &[&str], paths: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .args(paths)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("git {}: {e}", args.join(" ")))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "`git {} {}` in {} failed: {}",
            args.join(" "),
            paths.join(" "),
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Make sure the tag [`BASE_TAG`] is in the repository. A CI checkout has no
/// tags, so the gate fetches it (shallow in a shallow clone) and says so.
fn ensure_tag(root: &Path, notes: &mut Vec<String>) -> Result<(), String> {
    let spec = format!("refs/tags/{BASE_TAG}^{{commit}}");
    if git(root, &["rev-parse", "-q", "--verify", &spec], &[]).is_ok() {
        return Ok(());
    }
    let refspec = format!("+refs/tags/{BASE_TAG}:refs/tags/{BASE_TAG}");
    let shallow = git(root, &["rev-parse", "--is-shallow-repository"], &[])?;
    let mut args = vec!["fetch", "--no-tags"];
    if shallow.trim() == "true" {
        args.push("--depth=1");
    }
    args.extend(["origin", refspec.as_str()]);
    git(root, &args, &[]).map_err(|e| format!("the tag {BASE_TAG} is not here: {e}"))?;
    notes.push(format!("fetched the tag {BASE_TAG} from origin"));
    Ok(())
}

/// Why the base drops the runtime's `toolchain` line when it writes an app
/// go.mod (the last three [`BASE_PATCHES`]).
const GO_MOD_TOOLCHAIN_PATCH: &str =
    "v0.33.2: runtime-go/go.mod carries `toolchain go1.27.4`, the Go CI builds with \
     (project::go_floor). The tree drops that line and its blank separator when it \
     writes an app go.mod (project::go_floor::app_go_mod, test \
     go_floor::tests::an_app_go_mod_drops_only_the_toolchain_line). The base copies \
     the runtime go.mod as is and would put the line in every app; the patch makes it \
     write the app go.mod it wrote before the runtime had the line.";

/// Patches to the [`BASE_TAG`] compiler's source that let it carry `HEAD`'s
/// runtime at all. Each is `(file, old, new, reason)`; `old` must occur
/// exactly once in the base, or the build fails naming it. None may change
/// what the base emits: they change only which runtime files it copies, and
/// how (the v0.33.2 go.mod patches drop the runtime's CI-only `toolchain`
/// line, so the base writes the app go.mod it wrote before that line).
pub const BASE_PATCHES: &[(&str, &str, &str, &str)] = &[
    (
        "rust/crates/project/src/build.rs",
        "} else if name_s.ends_with(\".go\") {\n            std::fs::copy(&path, dst.join(&name_s))?;",
        "} else if name_s.ends_with(\".go\") || name_s.ends_with(\".s\") {\n            std::fs::copy(&path, dst.join(&name_s))?;",
        "v0.33.0 C4: rt/stackhi reads the stack bound in Go assembly (stackhi_<arch>.s). \
         The base copies only .go runtime files, so every app it built failed with \
         `missing function body`. The tree copies both (project::build::is_rt_source).",
    ),
    (
        "rust/crates/project/src/build.rs",
        "std::fs::copy(rt_src.join(\"go.mod\"), out_dir.join(\"go.mod\"))?;",
        "std::fs::read_to_string(rt_src.join(\"go.mod\")).and_then(|t| std::fs::write(out_dir.join(\"go.mod\"), t.lines().filter(|l| !l.starts_with(\"toolchain \")).map(|l| format!(\"{l}\\n\")).collect::<String>().replace(\"\\n\\n\\n\", \"\\n\\n\")))?;",
        GO_MOD_TOOLCHAIN_PATCH,
    ),
    (
        "rust/crates/project/src/ffi_ops.rs",
        "std::fs::copy(rt.join(\"go.mod\"), &go_mod).map_err(|e| format!(\"copy go.mod: {e}\"))?;",
        "std::fs::read_to_string(rt.join(\"go.mod\")).and_then(|t| std::fs::write(&go_mod, t.lines().filter(|l| !l.starts_with(\"toolchain \")).map(|l| format!(\"{l}\\n\")).collect::<String>().replace(\"\\n\\n\\n\", \"\\n\\n\"))).map_err(|e| format!(\"copy go.mod: {e}\"))?;",
        GO_MOD_TOOLCHAIN_PATCH,
    ),
    (
        "rust/crates/project/src/go_graph.rs",
        "std::fs::copy(rt.join(\"go.mod\"), dir.join(\"go.mod\"))",
        "std::fs::read_to_string(rt.join(\"go.mod\")).and_then(|t| std::fs::write(dir.join(\"go.mod\"), t.lines().filter(|l| !l.starts_with(\"toolchain \")).map(|l| format!(\"{l}\\n\")).collect::<String>().replace(\"\\n\\n\\n\", \"\\n\\n\")))",
        GO_MOD_TOOLCHAIN_PATCH,
    ),
];

/// Apply [`BASE_PATCHES`] to the base worktree at `src`.
fn apply_base_patches(src: &Path) -> Result<(), String> {
    for (file, old, new, _) in BASE_PATCHES {
        let p = src.join(file);
        let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        let n = text.matches(old).count();
        if n != 1 {
            return Err(format!(
                "base patch for {file}: the text to replace occurs {n} time(s) in {BASE_TAG}, \
                 expected exactly 1"
            ));
        }
        std::fs::write(&p, text.replacen(old, new, 1))
            .map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok(())
}

/// The [`BASE_TAG`] compiler built with `HEAD`'s [`EMBED_TREES`] overlaid.
///
/// `rust/crates/ffi/build.rs` stages the embedded runtime and stdlib from the
/// checkout it builds in (`<repo>/runtime-go`, `<repo>/sky-stdlib`), so the
/// overlay is exactly what the base embeds. A `git worktree` of the tag gets
/// the committed trees of `HEAD` (`git rm`, then `git checkout HEAD --`, so a
/// file deleted since the tag is gone too), is checked to equal them, and is
/// built with its own target directory. The binary is kept under
/// `~/.cache/sky/emit-diff/<tag>-overlay/bin/`, named by the git tree ids of
/// the overlay, and reused while they are the same. The worktree is removed
/// after the build. Uncommitted changes in those trees are refused: the tree's
/// compiler embeds the working copy, the overlay the commit.
fn build_base(root: &Path) -> Result<(PathBuf, String), String> {
    let dirty = git(
        root,
        &["status", "--porcelain", "--untracked-files=all", "--"],
        EMBED_TREES,
    )?;
    if !dirty.trim().is_empty() {
        return Err(format!(
            "runtime-go/ or sky-stdlib/ has uncommitted changes, and the base overlays the \
             committed trees; commit them first (or pass a base with SKY_EMIT_DIFF_BASE):\n{}",
            dirty.trim_end()
        ));
    }
    let head = git(root, &["rev-parse", "HEAD"], &[])?.trim().to_string();
    let mut key = Vec::new();
    for t in EMBED_TREES {
        let id = git(root, &["rev-parse", &format!("HEAD:{t}")], &[])?;
        key.push(id.trim().chars().take(12).collect::<String>());
    }
    // The patch level of [`BASE_PATCHES`] is part of the key, so a base built
    // before a patch was added is never reused.
    key.push(format!("p{}", BASE_PATCHES.len()));
    let key = key.join("-");
    let cache = cache_root()?.join(format!("{BASE_TAG}-overlay"));
    let bin_dir = cache.join("bin");
    let bin = bin_dir.join(format!("sky-{key}{}", std::env::consts::EXE_SUFFIX));
    if bin.is_file() {
        return Ok((bin, format!("cached build, overlay {key}")));
    }
    let src = cache.join("src");
    let target = cache.join("target");
    std::fs::create_dir_all(&bin_dir).map_err(|e| format!("{}: {e}", bin_dir.display()))?;
    let src_s = src.to_string_lossy().into_owned();
    if src.exists() {
        // The worktree of an earlier build that did not finish.
        let _ = git(root, &["worktree", "remove", "--force", &src_s], &[]);
        let _ = git(root, &["worktree", "prune"], &[]);
        if src.exists() {
            std::fs::remove_dir_all(&src).map_err(|e| format!("{}: {e}", src.display()))?;
        }
    }
    git(
        root,
        &["worktree", "add", "--detach", "--force", &src_s, BASE_TAG],
        &[],
    )?;
    let result = (|| -> Result<(), String> {
        git(&src, &["rm", "-r", "-q", "--"], EMBED_TREES)?;
        git(&src, &["checkout", &head, "--"], EMBED_TREES)?;
        let off = git(&src, &["diff", "--name-only", &head, "--"], EMBED_TREES)?;
        let extra = git(
            &src,
            &["ls-files", "--others", "--exclude-standard", "--"],
            EMBED_TREES,
        )?;
        if !off.trim().is_empty() || !extra.trim().is_empty() {
            return Err(format!(
                "the overlay in {} is not HEAD's runtime-go/ and sky-stdlib/:\n{}{}",
                src.display(),
                off,
                extra
            ));
        }
        apply_base_patches(&src)?;
        let log = cache.join("build.log");
        let out = std::fs::File::create(&log).map_err(|e| format!("{}: {e}", log.display()))?;
        let err = out.try_clone().map_err(|e| e.to_string())?;
        let mut cmd = Command::new("cargo");
        cmd.args(["build", "--release", "--locked", "-p", "sky"])
            .current_dir(src.join("rust"))
            .env("CARGO_TARGET_DIR", &target)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err);
        let started = Instant::now();
        let code = bounded(cmd, BASE_BUILD_BOUND, "the cargo build of the base")?;
        if code != Some(0) {
            let text = std::fs::read_to_string(&log).unwrap_or_default();
            return Err(format!(
                "`cargo build --release -p sky` of {BASE_TAG} with the overlay exited \
                 {code:?} (log {})\n{}",
                log.display(),
                tail(&text)
            ));
        }
        let built = target
            .join("release")
            .join(format!("sky{}", std::env::consts::EXE_SUFFIX));
        let part = bin_dir.join(format!("sky-{key}.part"));
        std::fs::copy(&built, &part).map_err(|e| format!("{}: {e}", built.display()))?;
        std::fs::rename(&part, &bin).map_err(|e| format!("{}: {e}", bin.display()))?;
        eprintln!(
            "emit-diff: built the base compiler in {:.0} s",
            started.elapsed().as_secs_f64()
        );
        Ok(())
    })();
    let removed = git(root, &["worktree", "remove", "--force", &src_s], &[]);
    result?;
    removed?;
    Ok((bin, format!("built now, overlay {key}")))
}

/// Run `cmd` in its own process group, killed after `bound`. The exit code
/// (`None` for a signal).
fn bounded(mut cmd: Command, bound: Duration, what: &str) -> Result<Option<i32>, String> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|e| format!("{what}: {e}"))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return Ok(s.code()),
            Ok(None) if started.elapsed() > bound => {
                #[cfg(unix)]
                {
                    let _ = nix::sys::signal::killpg(
                        nix::unistd::Pid::from_raw(child.id() as i32),
                        nix::sys::signal::Signal::SIGKILL,
                    );
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{what} ran past {} s", bound.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(format!("{what}: wait: {e}")),
        }
    }
}

/// The checked-in ledger of accepted emission differences, from the root.
pub const LEDGER: &str = "rust/crates/xtask/emit-diff-accepted.toml";

/// One side of an accepted line pair: the exact line (`old` / `new`), or
/// the SHA-256 of the exact line, in lower-case hex (`old_sha256` /
/// `new_sha256`), for a line too long to keep in the ledger.
#[derive(Debug, Clone, PartialEq)]
pub enum LineMatch {
    Text(String),
    Sha256(String),
}

impl LineMatch {
    pub fn matches(&self, line: &str) -> bool {
        match self {
            LineMatch::Text(t) => t == line,
            LineMatch::Sha256(h) => *h == sha256_text(line),
        }
    }
}

/// The SHA-256 of `text`, lower-case hex.
pub fn sha256_text(text: &str) -> String {
    sha256_bytes(text.as_bytes())
}

/// One `[[accept]]` entry of [`LEDGER`]: in `project`'s `file`, the base's
/// line `old` may be the tree's line `new`.
#[derive(Debug, Clone, PartialEq)]
pub struct Accept {
    /// The ledger line of its `[[accept]]` header, for the report.
    pub line: usize,
    pub base_tag: String,
    pub project: String,
    pub file: String,
    pub old: LineMatch,
    pub new: LineMatch,
    pub reason: String,
    /// A rule entry ([`RULES`]): `project` and `file` are `*`, and `old` /
    /// `new` are unused.
    pub rule: Option<String>,
    /// `added = "true"`: the tree writes `file` and the base does not (a new
    /// output of the tree's compiler). `old` / `new` are unused, `project`
    /// names one project.
    pub added: bool,
    /// An `[[accept_file]]` entry: the whole compared text of `file` in
    /// `project` may change from the text whose SHA-256 is `old` (or from no
    /// file at all, `old_sha256 = "absent"`) to the text whose SHA-256 is
    /// `new`. `old` / `new` are [`LineMatch::Sha256`] of the whole text
    /// ([`ABSENT`] as `LineMatch::Text` for no base file). Only a Sky.Spa
    /// split output may be pinned this way ([`file_pinnable`]).
    pub whole_file: bool,
}

/// `old_sha256` of an `[[accept_file]]` entry whose base writes no such file.
pub const ABSENT: &str = "absent";

/// May an `[[accept_file]]` entry pin `file` (a path relative to the
/// project)? Only a file the Sky.Spa split writes: one under a `.split/`
/// directory (the generated frontend, backend and shared sources and their
/// Go), or the split's trust report `spa-trust.json`. Any other file, the Go
/// of an ordinary example above all, is compared line by line.
pub fn file_pinnable(file: &str) -> bool {
    let parts: Vec<&str> = file.split('/').collect();
    let name = parts.last().copied().unwrap_or("");
    parts[..parts.len().saturating_sub(1)].contains(&".split") || name == "spa-trust.json"
}

/// The SHA-256 of `bytes`, lower-case hex.
pub fn sha256_bytes(bytes: &[u8]) -> String {
    let mut h = project::sha256::Sha256::new();
    h.update(bytes);
    h.finish().iter().map(|b| format!("{b:02x}")).collect()
}

/// The `[[accept_file]]` entry that accepts `file` of `project` changing from
/// `base` (`None`: the base writes no such file) to `head`: both whole-text
/// hashes must match exactly.
pub fn whole_file_hit(
    project: &str,
    file: &str,
    base: Option<&[u8]>,
    head: &[u8],
    ledger: &[Accept],
) -> Option<usize> {
    let old = base.map(sha256_bytes);
    let new = sha256_bytes(head);
    ledger.iter().position(|e| {
        e.whole_file
            && e.base_tag == BASE_TAG
            && e.project == project
            && e.file == file
            && match (&e.old, &old) {
                (LineMatch::Sha256(h), Some(o)) => h == o,
                (LineMatch::Text(t), None) => t == ABSENT,
                _ => false,
            }
            && e.new == LineMatch::Sha256(new.clone())
    })
}

/// The ready-to-paste `[[accept_file]]` entry for a pinnable file that
/// differs and that no entry accepts, for a reviewer who has read the diff.
pub fn accept_file_block(project: &str, file: &str, base: Option<&[u8]>, head: &[u8]) -> String {
    format!(
        "[[accept_file]]\nbase_tag = \"{BASE_TAG}\"\nproject = \"{project}\"\nfile = \"{file}\"\n\
         old_sha256 = \"{}\"\nnew_sha256 = \"{}\"\nreason = \"<release + what changed + \
         which tests own the behaviour>\"",
        base.map(sha256_bytes).unwrap_or_else(|| ABSENT.to_string()),
        sha256_bytes(head)
    )
}

/// The rules an `[[accept]]` entry may name.
pub const RULES: &[&str] = &[
    "checked-int-ops",
    "spa-rpc-route-limit",
    "spa-error-redact",
    "recursion-depth-guard",
    "stack-guard",
    "spa-security-boot",
    "spa-forge-arm",
    "gob-boot-containers",
    "kernel-return-reason",
    "field-getter",
    "closure-capture",
    "typed-reverse",
];

/// The Go declarations the v0.33.0 Sky.Spa security boot step brings into a
/// split backend: `spaServerConfig_` (P10b, 38c351888) runs
/// `App.applySecurity` with the app's `App.withPublicRpc` /
/// `App.withClientInput` (PB, eda6959b9), and that reaches these `Std.App`,
/// `Sky.Config`, `Std.Admission`, `Std.Html.Document` and
/// `Std.Live.Console` declarations, which the base never emits. Measured on
/// the generated bench Sky.Spa app. Each name is stripped only where the base
/// does not declare it.
pub const SPA_SECURITY_BOOT_DECLS: &[&str] = &[
    "Sky_Config_Database",
    "Sky_Config_Database_Sqlite_V",
    "Sky_Config_Database_Postgres_V",
    "Sky_Config_Database_Sqlite",
    "Sky_Config_Database_Postgres",
    "Sky_Config_LogFormat",
    "Sky_Config_LogLevel",
    "Sky_Config_Telemetry",
    "Sky_Config_Telemetry_Otlp_V",
    "Sky_Config_Telemetry_Otlp",
    "Std_Admission_Decision",
    "Std_Admission_Decision_Admit",
    "Std_Admission_Decision_Throttle",
    "Std_Admission_Decision_Shed",
    "Std_Admission_Load_R",
    "Std_Admission_Load",
    "Std_Admission_Policy",
    "Std_Admission_Policy_Policy",
    "Std_Admission_RouteClass",
    "Std_App_App",
    "Std_App_App_App",
    "Std_App_BaseConfig_R",
    "Std_App_BaseConfig",
    "Std_App_Config",
    "Std_App_Config_WebConfig",
    "Std_App_Config_DesktopConfig",
    "Std_App_Config_TabletConfig",
    "Std_App_Config_MobileConfig",
    "Std_App_Config_TerminalConfig",
    "Std_App_DesktopOpts_R",
    "Std_App_DesktopOpts",
    "Std_App_DurableWiring_R",
    "Std_App_DurableWiring",
    "Std_App_MobileOpts_R",
    "Std_App_MobileOpts",
    "Std_App_SessionTransport",
    "Std_App_TerminalOpts_R",
    "Std_App_TerminalOpts",
    "Std_App_ViewImpl",
    "Std_App_ViewImpl_ViewUi",
    "Std_App_ViewImpl_ViewHtml",
    "Std_App_ViewImpl_ViewString",
    "Std_App_WebOpts_R",
    "Std_App_WebOpts",
    "Std_Html_Document_Attribute",
    "Std_Html_Document_Attribute_Attribute",
    "Std_Live_Console_Identity_R",
    "Std_Live_Console_Identity",
    "Main_spaServerConfig___caf",
    "Main_spaServerConfig___cafInit",
    "Main_spaServerConfig_",
    "Std_App_withPublicRpc",
    "Std_App_withSecurity_",
    "Std_App_webDefaults__caf",
    "Std_App_webDefaults__cafInit",
    "Std_App_webDefaults",
    "Std_App_withClientInput",
    "Std_App_applySecurity",
    "Std_App_securityIn_",
    // Its depth twin, stripped only where the base has no securityIn_ at
    // all (recursion-depth-guard removes the wrapper and reads the twin back
    // where the base has the function).
    "Std_App_securityIn___skyrec",
    "Std_App_securityBlank___caf",
    "Std_App_securityBlank___cafInit",
    "Std_App_securityBlank_",
    "Std_App_cli",
    "Std_App_noDurableWiring__caf",
    "Std_App_noDurableWiring__cafInit",
    "Std_App_noDurableWiring",
    "Std_App_baseDefaults__caf",
    "Std_App_baseDefaults__cafInit",
    "Std_App_baseDefaults",
];

/// The Sky lines of the security boot step: the generated declaration (in
/// the synthesised app and the split backend) and the two builders the app
/// itself declares (the bench app's `src/Main.sky`).
const SPA_SECURITY_BOOT_SKY_DECL: &str = "spaServerConfig_ =";
const SPA_SECURITY_BOOT_SKY_BUILDERS: &[&str] =
    &["|> App.withPublicRpc [", "|> App.withClientInput ["];

/// The top-level Go name a line declares or registers, when it is one of
/// [`SPA_SECURITY_BOOT_DECLS`]: `func N(`, `func N[`, `func (N) …`,
/// `func (v N) …`, `type N …`, `var N …`, and a one-line `func init()` that
/// registers N (`"main.N"`, `RegisterEnum("N"`, `RegisterGobType(N{}` or
/// `N[any]{}`).
fn security_boot_decl(line: &str) -> Option<&'static str> {
    let ident = |r: &str| -> String {
        r.chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect()
    };
    let named = if let Some(r) = line.strip_prefix("func init() { ") {
        if let Some(i) = r.find("\"main.") {
            ident(&r[i + 6..])
        } else if let Some(i) = r.find("RegisterEnum(\"") {
            ident(&r[i + 14..])
        } else if let Some(i) = r.find("RegisterGobType(") {
            ident(&r[i + 16..])
        } else {
            return None;
        }
    } else if let Some(r) = line.strip_prefix("func (") {
        let inner = r.split(')').next().unwrap_or("");
        ident(inner.rsplit(' ').next().unwrap_or(""))
    } else if let Some(r) = line
        .strip_prefix("func ")
        .or_else(|| line.strip_prefix("type "))
        .or_else(|| line.strip_prefix("var "))
    {
        ident(r)
    } else {
        return None;
    };
    SPA_SECURITY_BOOT_DECLS
        .iter()
        .copied()
        .find(|n| *n == named)
}

/// The enum type a `const (` block at `lines[i]` declares (its first member
/// line is `\t<T>_<Ctor> <T> = iota`), when it is one of
/// [`SPA_SECURITY_BOOT_DECLS`].
fn security_boot_const(lines: &[&str], i: usize) -> Option<&'static str> {
    if lines[i] != "const (" {
        return None;
    }
    let first = lines.get(i + 1)?.trim();
    let ty = first.split(' ').nth(1)?;
    first
        .ends_with(" = iota")
        .then(|| SPA_SECURITY_BOOT_DECLS.iter().copied().find(|n| *n == ty))
        .flatten()
}

/// Remove the security boot step's additions from a tree file (Go or Sky):
/// each declaration of [`SPA_SECURITY_BOOT_DECLS`] that `base` does not
/// declare (a whole block up to its closing `}` / `)` at column 0), the Sky
/// `spaServerConfig_ =` declaration and the app's `withPublicRpc` /
/// `withClientInput` builder lines, where `base` has none of them. A run of
/// removed lines takes the blank lines that follow it, so the blank lines
/// before it separate the kept neighbours as in the base. True when it removed
/// any.
pub fn strip_security_boot(base: &str, lines: &mut Vec<&str>) -> bool {
    let base_lines: Vec<&str> = base.lines().collect();
    let base_names: std::collections::BTreeSet<&str> = (0..base_lines.len())
        .filter_map(|i| {
            security_boot_const(&base_lines, i).or_else(|| security_boot_decl(base_lines[i]))
        })
        .collect();
    let base_declares = |n: &str| base_names.contains(n);
    let sky_decl_in_base = base.lines().any(|l| l == SPA_SECURITY_BOOT_SKY_DECL);
    let builders_in_base = base.lines().any(|l| {
        SPA_SECURITY_BOOT_SKY_BUILDERS
            .iter()
            .any(|b| l.trim_start().starts_with(b))
    });
    // The length of the block a strippable line starts, else 0.
    let block = |ls: &[&str], i: usize| -> usize {
        let l = ls[i];
        if let Some(n) = security_boot_const(ls, i).or_else(|| security_boot_decl(l)) {
            // A depth twin goes only with its function: where the base has the
            // function, the twin is read back by recursion-depth-guard.
            if base_declares(n) || base_declares(n.trim_end_matches("__skyrec")) {
                return 0;
            }
            if l.ends_with('{') || l.ends_with('(') {
                return ls[i..]
                    .iter()
                    .position(|x| *x == "}" || *x == ")")
                    .map_or(0, |e| e + 1);
            }
            return 1;
        }
        if l == SPA_SECURITY_BOOT_SKY_DECL && !sky_decl_in_base {
            return 1 + ls[i + 1..]
                .iter()
                .take_while(|x| x.starts_with(' ') && !x.trim().is_empty())
                .count();
        }
        if !builders_in_base
            && SPA_SECURITY_BOOT_SKY_BUILDERS
                .iter()
                .any(|b| l.trim_start().starts_with(b))
        {
            return 1;
        }
        0
    };
    let before = lines.len();
    let mut out: Vec<&str> = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        let n = block(lines, i);
        if n == 0 {
            out.push(lines[i]);
            i += 1;
            continue;
        }
        // A builder line sits inside the app's pipeline: it takes no blank
        // line with it.
        if SPA_SECURITY_BOOT_SKY_BUILDERS
            .iter()
            .any(|b| lines[i].trim_start().starts_with(b))
        {
            i += 1;
            continue;
        }
        // A run: removable blocks and the blank lines between and after them.
        let mut j = i + n;
        loop {
            let mut k = j;
            while k < lines.len() && lines[k].is_empty() {
                k += 1;
            }
            let m = if k < lines.len() { block(lines, k) } else { 0 };
            if m == 0 {
                j = k;
                break;
            }
            j = k + m;
        }
        i = j;
    }
    *lines = out;
    lines.len() != before
}

/// `line` without the security boot step's call in the boot sequence
/// (`spaServerConfig_, ` in Sky, `Main_spaServerConfig_(), ` in Go) and, on
/// the `rt.RegisterSkyGobTypes` line, without the `<T>{}` entries of the
/// [`SPA_SECURITY_BOOT_DECLS`] types, as the base emitted it; `None` when it
/// has none.
pub fn undo_security_boot(line: &str) -> Option<String> {
    let mut out = line.to_string();
    for x in ["Main_spaServerConfig_(), ", "spaServerConfig_, "] {
        out = out.replace(x, "");
    }
    if out.starts_with("func init() { rt.RegisterSkyGobTypes([]any{") {
        for n in SPA_SECURITY_BOOT_DECLS {
            out = out.replace(&format!(", {n}{{}}"), "");
            out = out.replace(&format!("{{{n}{{}}, "), "{");
        }
    }
    (out != line).then_some(out)
}

/// `line` without the v0.33.3 boot entries of the `rt.RegisterSkyGobTypes`
/// line: a nil pointer per container type a stdlib value holds behind an
/// interface, and per generated enum (`(*[]rt.T3[string, string,
/// string])(nil)`). The list is split at its top-level commas only, since an
/// entry's type has commas of its own. `None` when the line has none.
pub fn undo_gob_boot_containers(line: &str) -> Option<String> {
    const HEAD: &str = "func init() { rt.RegisterSkyGobTypes([]any{";
    const TAIL: &str = "}) }";
    let body = line.strip_prefix(HEAD)?.strip_suffix(TAIL)?;
    let mut entries: Vec<&str> = Vec::new();
    let (mut depth, mut start) = (0i32, 0usize);
    for (i, c) in body.char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                entries.push(body[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    entries.push(body[start..].trim());
    let kept: Vec<&str> = entries
        .iter()
        .copied()
        .filter(|e| !(e.starts_with("(*") && e.ends_with(")(nil)")))
        .collect();
    if kept.len() == entries.len() || kept.is_empty() {
        return None;
    }
    Some(format!("{HEAD}{}{TAIL}", kept.join(", ")))
}

/// The comment the lowering puts on the narrowing of a runtime kernel's `any`
/// result since #230 (`CoerceReason::KernelReturn`, doc 14 origin R5).
const KERNEL_RETURN: &str = "/* kernel return */ ";

/// The comment the base put on the same narrowing (`CoerceReason::FfiReturn`).
const FFI_RETURN: &str = "/* FFI return */ ";

/// `line` with each `/* kernel return */` comment read back as the base's
/// `/* FFI return */` (#230: the kernel return has its own reason, the
/// narrowing itself is unchanged); `None` when it has none.
pub fn undo_kernel_return_reason(line: &str) -> Option<String> {
    line.contains(KERNEL_RETURN)
        .then(|| line.replace(KERNEL_RETURN, FFI_RETURN))
}

/// The statement the v0.33.0 C4 stack byte guard puts at the entry of a
/// function or closure (`lower/src/lower/rec_depth.rs`, `guard_stack`).
const STACK_GUARD_STMT: &str = "rt.StackGuard()";

/// The suffix of the unguarded copy of a function that a call with leaf
/// function arguments goes to (`lower/src/lower/rec_depth.rs`, `LEAF_SUFFIX`).
const LEAF_SUFFIX: &str = "__skyleaf";

/// `line` without the inline stack guard of a one-line closure
/// (`{ rt.StackGuard(); return … }`) and with each call of a leaf twin
/// (`F__skyleaf(`) read back as the call of `F`, as the base emitted it;
/// `None` when it has neither.
pub fn undo_stack_guard(line: &str) -> Option<String> {
    let inline = format!("{STACK_GUARD_STMT}; ");
    let twin_call = format!("{LEAF_SUFFIX}(");
    if !line.contains(&inline) && !line.contains(&twin_call) {
        return None;
    }
    let out = line.replace(&inline, "").replace(&twin_call, "(");
    if out.contains(LEAF_SUFFIX) {
        return None;
    }
    Some(out)
}

/// Remove each leaf twin declaration `func F__skyleaf(…) R {` … `}` (a whole
/// block to the first line that is `}`, or one line when the declaration
/// closes on its own line) and the empty line after it; where no empty line
/// follows, the empty line before it goes, so the neighbours are separated as
/// in the base. A twin is an unguarded copy of `F` the base never had. True
/// when it removed any.
pub fn strip_leaf_twins(lines: &mut Vec<&str>) -> bool {
    let before = lines.len();
    let mut i = 0;
    while i < lines.len() {
        // The name ends at `(`, or at `[` for a Go generic twin (#229:
        // `func F__skyleaf[T1 any](…)`).
        let is_twin = lines[i]
            .strip_prefix("func ")
            .and_then(|r| r.split_once(['(', '[']))
            .is_some_and(|(n, _)| n.ends_with(LEAF_SUFFIX) && !n.contains(' '));
        if !is_twin {
            i += 1;
            continue;
        }
        let end = if lines[i].ends_with('{') {
            match lines[i..].iter().position(|l| *l == "}") {
                Some(len) => i + len + 1,
                None => break,
            }
        } else {
            i + 1
        };
        if lines.get(end).is_some_and(|l| l.is_empty()) {
            lines.drain(i..end + 1);
        } else if i > 0 && lines[i - 1].is_empty() {
            lines.drain(i - 1..end);
            i -= 1;
        } else {
            lines.drain(i..end);
        }
    }
    lines.len() != before
}

/// Remove every whole line that is only the stack guard statement (the entry
/// of a multi-line function or closure). True when it removed any.
pub fn strip_stack_guard_lines(lines: &mut Vec<&str>) -> bool {
    let before = lines.len();
    lines.retain(|l| l.trim() != STACK_GUARD_STMT);
    lines.len() != before
}

/// The v0.35.5 accessor rewrite (`lower.rs`, `Expr::Accessor`): a `.field`
/// passed as a function is `rt.FieldGetter("F")`, where the base wrote an
/// inline closure. Read back as the base's closure.
pub fn undo_field_getter(line: &str) -> Option<String> {
    const OPEN: &str = "rt.FieldGetter(\"";
    if !line.contains(OPEN) {
        return None;
    }
    let mut out = String::with_capacity(line.len() + 32);
    let mut rest = line;
    while let Some(i) = rest.find(OPEN) {
        out.push_str(&rest[..i]);
        let after = &rest[i + OPEN.len()..];
        let end = after.find("\")")?;
        let name = &after[..end];
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        out.push_str(&format!(
            "func(_r any) any {{ return rt.Field(_r, \"{name}\") }}"
        ));
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Some(out)
}

/// The v0.35.5 closure capture narrowing (`lower/src/capture.rs`): each field
/// a closure reads of a captured record is read into `_cfN := x.F` before the
/// statement that makes the closure, and the closure reads `_cfN`. Read back
/// as the base: every declaration goes (a whole line, or `_cfN := x.F; ` in a
/// one-line body) and every other `_cfN` is its field read again (a
/// declaration may name an earlier `_cfM`, from a nested closure). `None`
/// when the text has no such declaration.
pub fn undo_closure_capture(text: &str) -> Option<String> {
    fn ident(c: char) -> bool {
        c.is_ascii_alphanumeric() || c == '_'
    }
    // `_cf<digits> := <ident>.<ident>` or `_cf<digits> := _cf<digits>` at `at`.
    fn decl_at(s: &str) -> Option<(String, String, usize)> {
        let rest = s.strip_prefix("_cf")?;
        let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 {
            return None;
        }
        let name = format!("_cf{}", &rest[..digits]);
        let rhs_all = rest[digits..].strip_prefix(" := ")?;
        let len = rhs_all
            .chars()
            .take_while(|&c| ident(c) || c == '.')
            .count();
        let rhs = &rhs_all[..len];
        let valid = match rhs.split_once('.') {
            Some(_) => rhs.split('.').all(|p| !p.is_empty()),
            None => rhs.starts_with("_cf") && rhs.len() > 3,
        };
        valid.then(|| (name, rhs.to_string(), 3 + digits + 4 + len))
    }
    let mut map: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut kept: Vec<String> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some((name, rhs, used)) = decl_at(trimmed) {
            if used == trimmed.len() {
                map.insert(name, rhs);
                continue;
            }
        }
        // Inline declarations `_cfN := x.F; ` inside a one-line body.
        let mut out = String::with_capacity(line.len());
        let mut i = 0;
        let bytes = line.as_bytes();
        while i < line.len() {
            let boundary = i == 0 || !ident(bytes[i - 1] as char);
            if boundary && line[i..].starts_with("_cf") {
                if let Some((name, rhs, used)) = decl_at(&line[i..]) {
                    if line[i + used..].starts_with("; ") {
                        map.insert(name, rhs);
                        i += used + 2;
                        continue;
                    }
                }
            }
            let ch = line[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        kept.push(out);
    }
    if map.is_empty() {
        return None;
    }
    let resolve = |name: &str| -> Option<String> {
        let mut cur = map.get(name)?.clone();
        for _ in 0..map.len() {
            match map.get(&cur) {
                Some(next) => cur = next.clone(),
                None => break,
            }
        }
        Some(cur)
    };
    let mut out = String::with_capacity(text.len());
    for (n, line) in kept.iter().enumerate() {
        if n > 0 {
            out.push('\n');
        }
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < line.len() {
            let boundary = i == 0 || !ident(bytes[i - 1] as char);
            if boundary && line[i..].starts_with("_cf") {
                let digits = line[i + 3..]
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .count();
                let end = i + 3 + digits;
                let whole = digits > 0 && !line[end..].starts_with(|c: char| ident(c));
                if whole {
                    if let Some(r) = resolve(&line[i..end]) {
                        out.push_str(&r);
                        i = end;
                        continue;
                    }
                }
            }
            let ch = line[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    if text.ends_with('\n') {
        out.push('\n');
    }
    Some(out)
}

/// v0.35.5: `Std.Codec.buildObject` reverses its newest-first field lists
/// with `List.reverse`, which this compiler lowers to the typed
/// `rt.List_reverseT[T](xs)` where the base compiler, for an element type
/// holding a function, wrote the erased `/* FFI return */
/// rt.AsListT[T](rt.List_reverseAny(any(xs)))`. Read back as the base's form.
pub fn undo_typed_reverse(line: &str) -> Option<String> {
    const OPEN: &str = "rt.List_reverseT[";
    if !line.contains(OPEN) {
        return None;
    }
    // The index one past the bracket that closes the one opened before `from`.
    fn close(s: &str, from: usize, open: char, shut: char) -> Option<usize> {
        let mut depth = 1usize;
        for (i, c) in s[from..].char_indices() {
            if c == open {
                depth += 1;
            } else if c == shut {
                depth -= 1;
                if depth == 0 {
                    return Some(from + i + 1);
                }
            }
        }
        None
    }
    let mut out = String::with_capacity(line.len() + 64);
    let mut rest = line;
    while let Some(i) = rest.find(OPEN) {
        out.push_str(&rest[..i]);
        let ty_start = i + OPEN.len();
        let ty_end = close(rest, ty_start, '[', ']')?;
        let ty = &rest[ty_start..ty_end - 1];
        if !rest[ty_end..].starts_with('(') {
            return None;
        }
        let arg_end = close(rest, ty_end + 1, '(', ')')?;
        let arg = &rest[ty_end + 1..arg_end - 1];
        out.push_str(&format!(
            "/* FFI return */ rt.AsListT[{ty}](rt.List_reverseAny(any({arg})))"
        ));
        rest = &rest[arg_end..];
    }
    out.push_str(rest);
    Some(out)
}

/// Does `rule` accept the base line `old` becoming the tree line `new`?
pub fn rule_accepts(rule: &str, old: &str, new: &str) -> bool {
    match rule {
        "checked-int-ops" => undo_checked_int(new).is_some_and(|u| u == old),
        "spa-rpc-route-limit" => undo_rpc_route_limit(new).is_some_and(|u| u == old),
        "recursion-depth-guard" => undo_rec_guard(new).is_some_and(|u| u == old),
        "stack-guard" => undo_stack_guard(new).is_some_and(|u| u == old),
        "spa-security-boot" => undo_security_boot(new).is_some_and(|u| u == old),
        "spa-forge-arm" => undo_spa_forge_arm(new).is_some_and(|u| u == old),
        "gob-boot-containers" => undo_gob_boot_containers(new).is_some_and(|u| u == old),
        "kernel-return-reason" => undo_kernel_return_reason(new).is_some_and(|u| u == old),
        "field-getter" => undo_field_getter(new).is_some_and(|u| u == old),
        "typed-reverse" => undo_typed_reverse(new).is_some_and(|u| u == old),
        "spa-error-redact" => {
            let undone = undo_spa_error_redact(new);
            match undone {
                // The two lambdas the redaction adds take two generated
                // binder numbers, so the binders after them on the line move.
                Some(u) => same_binders(old, &u),
                None => new != old && same_but_wire_hash(old, new),
            }
        }
        _ => false,
    }
}

/// The inverse rewrite of `rule` on one tree line, `None` when it changes
/// nothing. `spa-error-redact`'s wire hash is not a rewrite: it is compared
/// by [`same_but_wire_hash`].
fn rule_undo(rule: &str, line: &str) -> Option<String> {
    match rule {
        "checked-int-ops" => undo_checked_int(line),
        "spa-rpc-route-limit" => undo_rpc_route_limit(line),
        "spa-error-redact" => undo_spa_error_redact(line),
        "recursion-depth-guard" => undo_rec_guard(line),
        "stack-guard" => undo_stack_guard(line),
        "spa-security-boot" => undo_security_boot(line),
        "spa-forge-arm" => undo_spa_forge_arm(line),
        "gob-boot-containers" => undo_gob_boot_containers(line),
        "kernel-return-reason" => undo_kernel_return_reason(line),
        "field-getter" => undo_field_getter(line),
        "typed-reverse" => undo_typed_reverse(line),
        _ => None,
    }
}

/// The declarations a rule may add: Go functions (by name, a whole top-level
/// `func NAME(` block) and exact lines. Only `spa-error-redact` adds any.
pub fn rule_additions(rule: &str) -> (&'static [&'static str], &'static [&'static str]) {
    match rule {
        "spa-error-redact" => (
            &[
                "Sky_Core_Error_redactForClient",
                "Sky_Core_Error_isInternalKind_",
                "Sky_Core_Error_internalDetails_",
                "Sky_Core_Error_keptDetails_",
                "Sky_Core_Error_redactAllForClient",
                "Std_Codec_map_",
            ],
            &["import Sky.Core.Error as SpaError_"],
        ),
        _ => (&[], &[]),
    }
}

/// `line` with v0.33.0's client redaction of an `Error` removed, as the base
/// emitted it; `None` when there is none.
///
/// * Sky: `(SpaCodec_.map (\spaErr_ -> spaErr_) SpaError_.redactForClient
///   SpaCodec_.error)` is `SpaCodec_.error`, and
///   `(SpaError_.redactForClient ge)` in a guard refusal is `ge`.
/// * Go: the `Std_Codec_map_(<identity>, <redactForClient>, Std_Codec_error_())`
///   call that codec lowers to is `Std_Codec_error_()`. Its two function
///   arguments must be exactly the identity and the redaction wrapper.
pub fn undo_spa_error_redact(line: &str) -> Option<String> {
    const SKY_CODEC: &str =
        "(SpaCodec_.map (\\spaErr_ -> spaErr_) SpaError_.redactForClient SpaCodec_.error)";
    const SKY_GUARD: &str = "(SpaError_.redactForClient ge)";
    let mut out = line.replace(SKY_CODEC, "SpaCodec_.error");
    out = out.replace(
        &format!("SpaError_.toString {SKY_GUARD}"),
        "SpaError_.toString ge",
    );
    if out.contains("SpaError_.redactForClient") {
        return None;
    }
    undo_redact_all(&mut out)?;
    let mut changed = out != line;
    const MAP: &str = "Std_Codec_map_(";
    let mut from = 0;
    while let Some(off) = out[from..].find(MAP) {
        let at = from + off;
        let open = at + MAP.len();
        let (args, close) = split_call_args(&out, open)?;
        if args.len() != 3 || args[2].trim() != "Std_Codec_error_()" {
            from = open;
            continue;
        }
        if !(is_go_identity_on_error(args[0].trim()) && is_go_redact_wrapper(args[1].trim())) {
            return None;
        }
        out.replace_range(at..=close, "Std_Codec_error_()");
        changed = true;
        from = at;
    }
    if out.contains("Sky_Core_Error_redactForClient") {
        return None;
    }
    changed.then_some(out)
}

/// The v0.33.0 redaction of every `Error` inside a record on the Sky.Spa wire
/// and in the first paint (2daff8eb8), read back in `out` as the base wrote
/// it. `None` when a `redactAllForClient` is left that is not one of:
///
/// * Sky: `SpaCodec_.map (\spaV_ -> spaV_) SpaError_.redactAllForClient (X)`
///   is `X`; `(SpaError_.redactAllForClient (X))` is `(X)`, or `X` when `X`
///   is a name.
/// * Go: `Std_Codec_map_(<identity on T>, Sky_Core_Error_redactAllForClient,
///   X)` is `X`; `Sky_Core_Error_redactAllForClient(X)` is `X`.
fn undo_redact_all(out: &mut String) -> Option<()> {
    const SKY_MAP: &str = "SpaCodec_.map (\\spaV_ -> spaV_) SpaError_.redactAllForClient (";
    while let Some(at) = out.find(SKY_MAP) {
        let open = at + SKY_MAP.len();
        let (_, close) = split_call_args(out, open)?;
        let inner = out[open..close].to_string();
        out.replace_range(at..=close, &inner);
    }
    const SKY_WRAP: &str = "(SpaError_.redactAllForClient (";
    while let Some(at) = out.find(SKY_WRAP) {
        let open = at + SKY_WRAP.len();
        let (_, close) = split_call_args(out, open)?;
        if out.as_bytes().get(close + 1) != Some(&b')') {
            return None;
        }
        let inner = out[open..close].to_string();
        let is_name = !inner.is_empty()
            && inner
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
        let with = if is_name { inner } else { format!("({inner})") };
        out.replace_range(at..=close + 1, &with);
    }
    const GO_MAP: &str = "Std_Codec_map_(";
    let mut from = 0;
    while let Some(off) = out[from..].find(GO_MAP) {
        let at = from + off;
        let open = at + GO_MAP.len();
        let (args, close) = split_call_args(out, open)?;
        if args.len() != 3 || args[1].trim() != "Sky_Core_Error_redactAllForClient" {
            from = open;
            continue;
        }
        if !is_go_identity_on_any(args[0].trim()) {
            return None;
        }
        let inner = args[2].trim().to_string();
        out.replace_range(at..=close, &inner);
        from = at;
    }
    const GO_CALL: &str = "Sky_Core_Error_redactAllForClient(";
    while let Some(at) = out.find(GO_CALL) {
        let open = at + GO_CALL.len();
        let (args, close) = split_call_args(out, open)?;
        if args.len() != 1 {
            return None;
        }
        let inner = args[0].trim().to_string();
        out.replace_range(at..=close, &inner);
    }
    if out.contains("redactAllForClient") {
        return None;
    }
    Some(())
}

/// `func(_e0 any) any { v_0 := /* generic erase */ rt.Coerce[T](_e0); _ = v_0;
/// return v_0 }` for one type `T` (a name, no space).
fn is_go_identity_on_any(arg: &str) -> bool {
    let a = digits_as_zero(arg);
    let Some(rest) = a.strip_prefix("func(_e0 any) any { v_0 := /* generic erase */ rt.Coerce[")
    else {
        return false;
    };
    let Some((ty, tail)) = rest.split_once(']') else {
        return false;
    };
    !ty.is_empty() && !ty.contains(' ') && tail == "(_e0); _ = v_0; return v_0 }"
}

/// The Go functions the first-paint redaction (2daff8eb8) reaches before the
/// base did: `redactForClient` calls them, so the emitter, which writes a
/// function where it first reaches it, writes them earlier. Their text is
/// unchanged; only their place moves.
const REDACT_PULLED_FORWARD: &[&str] = &["Sky_Core_Error_toString", "Sky_Core_Error_kindLabel"];

/// The lines `[start, end)` of the multi-line Go function whose first line is
/// `lines[start]`: to the first line that is `}`, and one empty line after it.
fn go_block_end(lines: &[&str], start: usize) -> Option<usize> {
    let len = lines[start..].iter().position(|l| *l == "}")?;
    let mut end = start + len + 1;
    if lines.get(end).is_some_and(|l| l.is_empty()) {
        end += 1;
    }
    Some(end)
}

/// Move each Go function of `names` (in base order) that the tree writes with
/// the base's exact text but at another place to the base's place: after the
/// function the base writes just before it. A function whose text differs, or
/// whose neighbour the tree lacks, stays where it is (and the line compare
/// reports it). True when it moved any.
pub fn move_to_base_order(base: &str, lines: &mut Vec<&str>, names: &[&str]) -> bool {
    let base_lines: Vec<&str> = base.lines().collect();
    let starts = |ls: &[&str], name: &str| -> Option<usize> {
        let head = format!("func {name}(");
        ls.iter().position(|l| l.starts_with(&head))
    };
    let mut ordered: Vec<(usize, &str)> = names
        .iter()
        .filter_map(|n| starts(&base_lines, n).map(|i| (i, *n)))
        .collect();
    ordered.sort();
    let mut moved = false;
    for (bi, name) in ordered {
        let Some(bend) = go_block_end(&base_lines, bi) else {
            continue;
        };
        // The function the base writes just before this one.
        let Some(prev) = base_lines[..bi]
            .iter()
            .rposition(|l| l.starts_with("func ") && !l.starts_with("func init()"))
        else {
            continue;
        };
        let prev_line = base_lines[prev];
        let Some(ti) = starts(lines, name) else {
            continue;
        };
        let Some(tend) = go_block_end(lines, ti) else {
            continue;
        };
        if lines[ti..tend] != base_lines[bi..bend] {
            continue;
        }
        if ti > 0
            && lines
                .iter()
                .position(|l| *l == prev_line)
                .is_some_and(|p| go_block_end(lines, p) == Some(ti))
        {
            continue;
        }
        let block: Vec<&str> = lines.drain(ti..tend).collect();
        let Some(p) = lines.iter().position(|l| *l == prev_line) else {
            // Put it back: no neighbour to place it after.
            for (k, l) in block.into_iter().enumerate() {
                lines.insert(ti + k, l);
            }
            continue;
        };
        let Some(at) = go_block_end(lines, p) else {
            for (k, l) in block.into_iter().enumerate() {
                lines.insert(ti + k, l);
            }
            continue;
        };
        for (k, l) in block.into_iter().enumerate() {
            lines.insert(at + k, l);
        }
        moved = true;
    }
    moved
}

/// The first line of the Sky declaration of the forge arm marker the split
/// adds to a backend (ea46f49d7, `spa_split.rs`).
const FORGE_ARM_DECL_FIRST: &str =
    "-- The `sky fuzz --forge` arm marker (runtime-go/rt/spa_fuzz.go): returns";
/// Its last line.
const FORGE_ARM_DECL_LAST: &str = "    SpaFfi_.kernel \"Spa_forgeArm\"";

/// Remove the forge arm marker's Sky declaration (its comment, signature and
/// body, from [`FORGE_ARM_DECL_FIRST`] to [`FORGE_ARM_DECL_LAST`]) and the
/// empty lines after it, where the base has no such declaration. True when it
/// removed it.
pub fn strip_forge_arm_decl(base: &str, lines: &mut Vec<&str>) -> bool {
    if base.lines().any(|l| l == "spaForgeArm_ =") {
        return false;
    }
    let Some(i) = lines.iter().position(|l| *l == FORGE_ARM_DECL_FIRST) else {
        return false;
    };
    let Some(len) = lines[i..].iter().position(|l| *l == FORGE_ARM_DECL_LAST) else {
        return false;
    };
    let mut end = i + len + 1;
    // The split separates top-level declarations with two empty lines.
    for _ in 0..2 {
        if lines.get(end).is_some_and(|l| l.is_empty()) {
            end += 1;
        }
    }
    lines.drain(i..end);
    true
}

/// `line` with the v0.33.0 forge arm marker (ea46f49d7) read back, as the base
/// emitted it; `None` when it has none, or one whose Msg is not the arm it
/// names.
///
/// * Sky: `(spaForgeArm_ "N" "F" (N args))` is `(N args)` and
///   `(spaForgeArm_ "N" "F" N)` is `N`.
/// * Go: `/* kernel return */ rt.Coerce[T](rt.Spa_forgeArm(any("N"), any("F"),
///   any(X)))` is `X`, where `X` calls the constructor `…_N(`.
pub fn undo_spa_forge_arm(line: &str) -> Option<String> {
    if !line.contains("spaForgeArm_ \"") && !line.contains("rt.Spa_forgeArm(") {
        return None;
    }
    let mut out = line.to_string();
    const SKY: &str = "(spaForgeArm_ \"";
    while let Some(at) = out.find(SKY) {
        let open = at + 1;
        let (_, close) = split_call_args(&out, open)?;
        let inner = &out[open + SKY.len() - 1..close];
        let (name, rest) = inner.split_once("\" \"")?;
        let (_, msg) = rest.split_once("\" ")?;
        let ctor = msg.trim_start_matches('(');
        if !(ctor == name || ctor.starts_with(&format!("{name} "))) {
            return None;
        }
        let msg = msg.to_string();
        out.replace_range(at..=close, &msg);
    }
    // The narrowing is a kernel return: `/* kernel return */` since #230,
    // `/* FFI return */` before it.
    const GO_ALL: [&str; 2] = [
        "/* kernel return */ rt.Coerce[",
        "/* FFI return */ rt.Coerce[",
    ];
    let mut from = 0;
    while let Some((off, go)) = GO_ALL
        .iter()
        .filter_map(|g| out[from..].find(g).map(|o| (o, *g)))
        .min_by_key(|(o, _)| *o)
    {
        let at = from + off;
        let Some(ty_end) = out[at + go.len()..].find("](rt.Spa_forgeArm(") else {
            from = at + go.len();
            continue;
        };
        let call_open = at + go.len() + ty_end + "](rt.Spa_forgeArm(".len();
        let (args, close) = split_call_args(&out, call_open)?;
        if args.len() != 3 || out.as_bytes().get(close + 1) != Some(&b')') {
            return None;
        }
        let name = args[0].trim().strip_prefix("any(\"")?.strip_suffix("\")")?;
        let x = args[2].trim().strip_prefix("any(")?.strip_suffix(')')?;
        if !x.contains(&format!("_{name}(")) {
            return None;
        }
        let x = x.to_string();
        out.replace_range(at..=close + 1, &x);
        from = at;
    }
    if out.contains("spaForgeArm_") || out.contains("Spa_forgeArm") {
        return None;
    }
    (out != line).then_some(out)
}

/// `s` with every run of ASCII digits read as `0`, so a generated binder
/// (`_e0`, `v_3`) compares by its shape.
fn digits_as_zero(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_digits = false;
    for c in s.chars() {
        if c.is_ascii_digit() {
            if !in_digits {
                out.push('0');
            }
            in_digits = true;
        } else {
            out.push(c);
            in_digits = false;
        }
    }
    out
}

fn is_go_identity_on_error(arg: &str) -> bool {
    digits_as_zero(arg)
        == "func(_e0 any) any { v_0 := /* generic erase */ rt.Coerce[Sky_Core_Error_Error](_e0); _ = v_0; return v_0 }"
}

fn is_go_redact_wrapper(arg: &str) -> bool {
    digits_as_zero(arg)
        == "func(_e0 any) any { return Sky_Core_Error_redactForClient(/* generic erase */ rt.Coerce[Sky_Core_Error_Error](_e0)) }"
}

/// Are two Go lines the same once the number of every generated lambda binder
/// (`_e0`, `_p2`: `_`, one to three lower-case letters, digits) is read as 0?
fn same_binders(a: &str, b: &str) -> bool {
    fn norm(l: &str) -> String {
        let b = l.as_bytes();
        let mut out = String::with_capacity(l.len());
        let mut i = 0;
        while i < b.len() {
            let starts =
                b[i] == b'_' && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_'));
            if starts {
                let letters = b[i + 1..]
                    .iter()
                    .take_while(|c| c.is_ascii_lowercase())
                    .count();
                let digits = b[i + 1 + letters..]
                    .iter()
                    .take_while(|c| c.is_ascii_digit())
                    .count();
                let end = i + 1 + letters + digits;
                let bounded = b
                    .get(end)
                    .is_none_or(|c| !(c.is_ascii_alphanumeric() || *c == b'_'));
                if (1..=3).contains(&letters) && digits > 0 && bounded {
                    out.push_str(&l[i..i + 1 + letters]);
                    out.push('0');
                    i = end;
                    continue;
                }
            }
            let ch = l[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }
    a == b || norm(a) == norm(b)
}

/// Are `old` and `new` the same line once every 16-hex-digit Sky.Spa wire hash
/// in them is read as one placeholder? Only a line that names the wire
/// (`sky-wire`, `setWireHash`, `wire = `) qualifies: the hash is a digest of
/// the wire codecs, so it changes with them, and every codec line is compared
/// on its own.
pub fn same_but_wire_hash(old: &str, new: &str) -> bool {
    let names_wire = |l: &str| {
        l.contains("sky-wire") || l.contains("etWireHash") || l.trim_start().starts_with("wire = ")
    };
    if !(names_wire(old) && names_wire(new)) {
        return old == new;
    }
    fn norm(l: &str) -> String {
        let b = l.as_bytes();
        let mut out = String::with_capacity(l.len());
        let mut i = 0;
        while i < b.len() {
            let run = b[i..]
                .iter()
                .take_while(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
                .count();
            let bounded = (i == 0 || !b[i - 1].is_ascii_alphanumeric())
                && b.get(i + run).is_none_or(|c| !c.is_ascii_alphanumeric());
            if run == 16 && bounded {
                out.push_str("<wire>");
                i += run;
                continue;
            }
            let ch = l[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }
    norm(old) == norm(new)
}

/// `head` without the declarations the BASE-TAG rule entries of `ledger` may
/// add (see [`rule_additions`]) that `base` does not have, and the indices of
/// the entries that removed something. A Go function is removed whole: its
/// `func NAME(` line, its body to the first line that is `}`, and one empty
/// line after it.
pub fn strip_rule_additions(base: &str, head: &str, ledger: &[Accept]) -> (String, Vec<usize>) {
    let mut used = Vec::new();
    // First the closure capture narrowing, whose hoisted names reach across
    // lines (a declaration and the closure that reads it).
    let undone;
    let head = match ledger
        .iter()
        .position(|e| e.base_tag == BASE_TAG && e.rule.as_deref() == Some("closure-capture"))
    {
        Some(j) if !base.contains(" _cf") => match undo_closure_capture(head) {
            Some(t) => {
                undone = t;
                used.push(j);
                undone.as_str()
            }
            None => head,
        },
        _ => head,
    };
    let mut lines: Vec<&str> = head.lines().collect();
    for (j, e) in ledger.iter().enumerate() {
        let Some(rule) = e.rule.as_deref().filter(|_| e.base_tag == BASE_TAG) else {
            continue;
        };
        let (funcs, exact) = rule_additions(rule);
        let mut removed = (rule == "recursion-depth-guard" && strip_rec_guard_lines(&mut lines))
            || (rule == "stack-guard"
                && !base.lines().any(|l| l.contains(STACK_GUARD_STMT))
                && strip_stack_guard_lines(&mut lines))
            || (rule == "spa-security-boot" && strip_security_boot(base, &mut lines));
        if rule == "stack-guard" && strip_leaf_twins(&mut lines) {
            removed = true;
        }
        if rule == "spa-forge-arm" && strip_forge_arm_decl(base, &mut lines) {
            removed = true;
        }
        for f in funcs {
            let start = format!("func {f}(");
            if base.lines().any(|l| l.starts_with(&start)) {
                continue;
            }
            while let Some(i) = lines.iter().position(|l| l.starts_with(&start)) {
                let Some(len) = lines[i..].iter().position(|l| *l == "}") else {
                    break;
                };
                let mut end = i + len + 1;
                if lines.get(end).is_some_and(|l| l.is_empty()) {
                    end += 1;
                }
                lines.drain(i..end);
                removed = true;
            }
        }
        for x in exact {
            if base.lines().any(|l| l == *x) {
                continue;
            }
            let before = lines.len();
            lines.retain(|l| l != x);
            removed |= lines.len() != before;
        }
        if removed {
            used.push(j);
        }
    }
    // After every other rule has removed its lines, so a moved function is
    // compared with the base's text as the base wrote it.
    if let Some(j) = ledger
        .iter()
        .position(|e| e.base_tag == BASE_TAG && e.rule.as_deref() == Some("spa-error-redact"))
    {
        if move_to_base_order(base, &mut lines, REDACT_PULLED_FORWARD) && !used.contains(&j) {
            used.push(j);
        }
    }
    let mut out = lines.join("\n");
    if head.ends_with('\n') {
        out.push('\n');
    }
    (out, used)
}

/// The whole lines the v0.33.0 recursion depth guard adds
/// (`lower/src/lower/rec_depth.rs`), removed from `lines`: each top-level
/// wrapper `func F(__skyArg0 A) R {` / `return F__skyrec(__skyArg0, 0)` / `}`
/// (and the empty line after it), each `rt.RecGuard(__skyDepth)` statement,
/// and a recursive `let` group's `var f__skyrec func(…)` declaration and
/// `f = func(__skyArg0 A) R { return f__skyrec(__skyArg0, 0) }` wrapper.
/// True when it removed any. The renamed twin and its calls are changed lines,
/// read back by [`undo_rec_guard`].
pub fn strip_rec_guard_lines(lines: &mut Vec<&str>) -> bool {
    let before = lines.len();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        if let Some(name) = l
            .strip_prefix("func ")
            .and_then(|r| r.split_once('('))
            .map(|(n, _)| n)
        {
            let ret = lines.get(i + 1).map(|x| x.trim_start());
            let is_wrapper = ret.is_some_and(|r| {
                r.starts_with(&format!("return {name}__skyrec(")) && r.ends_with("0)")
            }) && lines.get(i + 2) == Some(&"}");
            if is_wrapper {
                let mut end = i + 3;
                if lines.get(end).is_some_and(|x| x.is_empty()) {
                    end += 1;
                }
                lines.drain(i..end);
                continue;
            }
        }
        let t = l.trim();
        let local_decl = t.starts_with("var ") && t.contains("__skyrec func(");
        let local_wrapper = is_local_rec_wrapper(t);
        if t == "rt.RecGuard(__skyDepth)" || local_decl || local_wrapper {
            lines.remove(i);
            continue;
        }
        i += 1;
    }
    lines.len() != before
}

/// `f = func(__skyArg0 A) R { return f__skyrec(__skyArg0, 0) }`.
fn is_local_rec_wrapper(t: &str) -> bool {
    let Some((name, rest)) = t.split_once(" = func(__skyArg0 ") else {
        return false;
    };
    !name.contains(' ')
        && rest.contains(&format!("{{ return {name}__skyrec(__skyArg0"))
        && rest.ends_with(", 0) }")
}

/// The end (exclusive) of the statement starting at `from` in an inline
/// closure body: the next `; ` or ` }` at bracket depth 0.
fn inline_stmt_end(s: &str, from: usize) -> usize {
    let b = s.as_bytes();
    let mut depth = 0i32;
    let mut i = from;
    let mut in_str = false;
    while i < b.len() {
        let c = b[i];
        if in_str {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == b'"' {
                in_str = false;
            }
        } else {
            match c {
                b'"' => in_str = true,
                b'(' | b'{' | b'[' => depth += 1,
                b')' | b'}' | b']' => {
                    if depth == 0 {
                        return i;
                    }
                    depth -= 1;
                }
                b';' if depth == 0 => return i,
                _ => {}
            }
        }
        i += 1;
    }
    b.len()
}

/// `line` with the v0.33.0 recursion depth guard read back, as the base
/// emitted it; `None` when the line has none. A twin `F__skyrec` is `F`, its
/// `__skyDepth int` parameter and the `(__skyDepth + 1)` argument of each call
/// inside the group go, an inline `rt.RecGuard(__skyDepth); ` goes, and, in
/// a closure written on one line, the `let` group's `var f__skyrec …; ` and
/// `f = func(__skyArg0 …) R { return f__skyrec(…, 0) }; ` statements go.
pub fn undo_rec_guard(line: &str) -> Option<String> {
    if !line.contains("__sky") {
        return None;
    }
    let mut out = line.to_string();
    // Inline statements of a one-line closure body.
    loop {
        let found = out.match_indices("var ").map(|(at, _)| at).find(|&at| {
            let end = inline_stmt_end(&out, at);
            out[at..end].contains("__skyrec func(")
        });
        let found = found.or_else(|| {
            let mut from = 0;
            while let Some(off) = out[from..].find(" = func(__skyArg0 ") {
                let eq = from + off;
                let start = out[..eq]
                    .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .map_or(0, |p| p + 1);
                let end = inline_stmt_end(&out, start);
                if is_local_rec_wrapper(&out[start..end]) {
                    return Some(start);
                }
                from = eq + 1;
            }
            None
        });
        let Some(at) = found else { break };
        let end = inline_stmt_end(&out, at);
        let end = if out[end..].starts_with("; ") {
            end + 2
        } else {
            end
        };
        out.replace_range(at..end, "");
    }
    out = out.replace("rt.RecGuard(__skyDepth); ", "");
    out = out.replace(", (__skyDepth + 1))", ")");
    out = out.replace("((__skyDepth + 1))", "()");
    out = out.replace(", __skyDepth int)", ")");
    out = out.replace("(__skyDepth int)", "()");
    out = out.replace("__skyrec(", "(");
    out = out.replace("__skyrec = ", " = ");
    if out.contains("__skyrec") || out.contains("__skyDepth") || out.contains("__skyArg") {
        return None;
    }
    (out != line).then_some(out)
}

/// `line` with the v0.33.0 per-route request limit of every generated Sky.Spa
/// `/_rpc/<Msg>` route removed, as the base emitted it; `None` when the line
/// has no such limit, or has one on anything that is not a `/_rpc/` route.
///
/// * A generated Sky line (`spa_split::rpc_route_line`) that registers one
///   route and ends in ` |> SpaServer_.withMaxBody <digits>` or
///   ` |> SpaServer_.withMaxUpload (<digits or name>)`: the suffix goes.
/// * Emitted Go: each `rt.Server_withMaxBody(any(<arg>), R)` or
///   `rt.Server_withMaxUpload(any(<arg>), R)` whose `R` is an
///   `rt.Server_rpc(any("POST /_rpc/…"), …)` call becomes `R`. `<arg>` is
///   digits or a generated binding call (`Main_spaMaxUpload_()`).
pub fn undo_rpc_route_limit(line: &str) -> Option<String> {
    const SKY_ROUTE: &str = "SpaServer_.rpc \"POST /_rpc/";
    if line.contains(SKY_ROUTE) {
        let sky = undo_sky_route_limit(line);
        if sky.is_some() {
            return sky;
        }
    }
    let mut changed = false;
    let out = undo_go_route_limit_in(line, &mut changed)?;
    changed.then_some(out)
}

fn undo_sky_route_limit(line: &str) -> Option<String> {
    // One route per line, so exactly one registration and one limit.
    if line.matches("SpaServer_.rpc ").count() != 1 {
        return None;
    }
    if let Some((head, n)) = line.rsplit_once(" |> SpaServer_.withMaxBody ") {
        return (!n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()) && !head.contains("|>"))
            .then(|| head.to_string());
    }
    if let Some((head, arg)) = line.rsplit_once(" |> SpaServer_.withMaxUpload (") {
        let n = arg.strip_suffix(')')?;
        return (is_limit_arg(n) && !head.contains("|>")).then(|| head.to_string());
    }
    None
}

/// Digits, or one generated binding name (`spaMaxUpload_`).
fn is_limit_arg(n: &str) -> bool {
    !n.is_empty()
        && (n.bytes().all(|c| c.is_ascii_digit())
            || (n.starts_with(|c: char| c.is_ascii_lowercase())
                && n.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')))
}

fn undo_go_route_limit_in(text: &str, changed: &mut bool) -> Option<String> {
    const WRAPS: &[&str] = &["rt.Server_withMaxBody(", "rt.Server_withMaxUpload("];
    const ROUTE: &str = "rt.Server_rpc(any(\"POST /_rpc/";
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let at_boundary = i == 0 || {
            let c = bytes[i - 1];
            !(c.is_ascii_alphanumeric() || c == b'_' || c == b'.')
        };
        let hit = at_boundary
            .then(|| WRAPS.iter().find(|w| text[i..].starts_with(*w)))
            .flatten();
        if let Some(w) = hit {
            let open = i + w.len();
            let (args, close) = split_call_args(text, open)?;
            if args.len() != 2 {
                return None;
            }
            let arg = args[0].trim().strip_prefix("any(")?.strip_suffix(')')?;
            let go_binding = arg.strip_suffix("()").is_some_and(|f| {
                !f.is_empty() && f.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            });
            if !(arg.bytes().all(|c| c.is_ascii_digit()) && !arg.is_empty() || go_binding) {
                return None;
            }
            let route = args[1].trim();
            if !route.starts_with(ROUTE) {
                return None;
            }
            *changed = true;
            out.push_str(&undo_go_route_limit_in(route, changed)?);
            i = close + 1;
            continue;
        }
        let c = bytes[i];
        if c == b'"' || c == b'\'' || c == b'`' {
            let end = literal_end(text, i)?;
            out.push_str(&text[i..=end]);
            i = end + 1;
            continue;
        }
        let ch = text[i..].chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }
    Some(out)
}

/// `line` with every v0.33.0 checked Int helper call read back as the native
/// Go operator the base emitted (`rt.AddInt(a, b)` is `(a + b)`, `rt.NegInt(a)`
/// is `(0 - a)`), nested calls included; `None` when the line has no such call
/// or one whose arguments do not parse (a wrong count, unbalanced brackets).
pub fn undo_checked_int(line: &str) -> Option<String> {
    let mut changed = false;
    let out = undo_checked_int_in(line, &mut changed)?;
    changed.then_some(out)
}

fn undo_checked_int_in(text: &str, changed: &mut bool) -> Option<String> {
    const HELPERS: &[(&str, &str, usize)] = &[
        ("rt.AddInt(", "+", 2),
        ("rt.SubInt(", "-", 2),
        ("rt.MulInt(", "*", 2),
        ("rt.NegInt(", "-", 1),
    ];
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let at_boundary = i == 0 || {
            let c = bytes[i - 1];
            !(c.is_ascii_alphanumeric() || c == b'_' || c == b'.')
        };
        let hit = at_boundary
            .then(|| HELPERS.iter().find(|(h, _, _)| text[i..].starts_with(h)))
            .flatten();
        if let Some((h, op, arity)) = hit {
            let open = i + h.len();
            let (args, close) = split_call_args(text, open)?;
            if args.len() != *arity {
                return None;
            }
            let args: Vec<String> = args
                .iter()
                .map(|a| undo_checked_int_in(a.trim(), changed))
                .collect::<Option<_>>()?;
            *changed = true;
            if *arity == 1 {
                out.push_str(&format!("(0 - {})", args[0]));
            } else {
                out.push_str(&format!("({} {op} {})", args[0], args[1]));
            }
            i = close + 1;
            continue;
        }
        // Copy a string or rune literal whole, so a helper name inside one is
        // never read as a call.
        let c = bytes[i];
        if c == b'"' || c == b'\'' || c == b'`' {
            let end = literal_end(text, i)?;
            out.push_str(&text[i..=end]);
            i = end + 1;
            continue;
        }
        let ch = text[i..].chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }
    Some(out)
}

/// The top-level, comma-separated arguments of the call whose `(` ends just
/// before `open`, and the index of its closing `)`.
fn split_call_args(text: &str, open: usize) -> Option<(Vec<&str>, usize)> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut start = open;
    let mut args = Vec::new();
    let mut i = open;
    while i < text.len() {
        match bytes[i] {
            b'"' | b'\'' | b'`' => {
                i = literal_end(text, i)? + 1;
                continue;
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' if depth > 0 => depth -= 1,
            b')' => {
                args.push(&text[start..i]);
                return Some((args, i));
            }
            b',' if depth == 0 => {
                args.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The index of the closing quote of the Go string or rune literal that
/// opens at `at`.
fn literal_end(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let q = bytes[at];
    let mut i = at + 1;
    while i < text.len() {
        let c = bytes[i];
        if c == b'\\' && q != b'`' {
            i += 2;
            continue;
        }
        if c == q {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// The entries of the ledger text. A subset of TOML: `[[accept]]` tables of
/// `key = "basic string"` or `key = 'literal string'` lines, `#` comments.
/// Anything else is an `Err` naming its line.
pub fn parse_ledger(text: &str) -> Result<Vec<Accept>, String> {
    const KEYS: &[&str] = &[
        "base_tag",
        "project",
        "file",
        "old",
        "old_sha256",
        "new",
        "new_sha256",
        "reason",
        "rule",
        "added",
    ];
    const REQUIRED: &[&str] = &["base_tag", "project", "file", "reason"];
    const FILE_KEYS: &[&str] = &[
        "base_tag",
        "project",
        "file",
        "old_sha256",
        "new_sha256",
        "reason",
    ];
    let mut out = Vec::new();
    // (header line, is `[[accept_file]]`, keys)
    type Cur = Option<(usize, bool, BTreeMap<String, String>)>;
    let mut cur: Cur = None;
    let finish = |cur: Cur, out: &mut Vec<Accept>| -> Result<(), String> {
        let Some((line, whole_file, mut m)) = cur else {
            return Ok(());
        };
        if whole_file {
            for k in FILE_KEYS {
                if !m.contains_key(*k) {
                    return Err(format!("{LEDGER}:{line}: the entry has no `{k}`"));
                }
            }
            if let Some(k) = m.keys().find(|k| !FILE_KEYS.contains(&k.as_str())) {
                return Err(format!(
                    "{LEDGER}:{line}: an `[[accept_file]]` entry has no `{k}` (the keys: {})",
                    FILE_KEYS.join(", ")
                ));
            }
            let mut take = |k: &str| m.remove(k).unwrap_or_default();
            let (base_tag, project, file) = (take("base_tag"), take("project"), take("file"));
            let (old_h, new_h, reason) = (take("old_sha256"), take("new_sha256"), take("reason"));
            for (k, v) in [
                ("base_tag", &base_tag),
                ("project", &project),
                ("file", &file),
                ("reason", &reason),
            ] {
                if v.trim().is_empty() {
                    return Err(format!("{LEDGER}:{line}: `{k}` is empty"));
                }
            }
            if project == "*" || file.contains('*') {
                return Err(format!(
                    "{LEDGER}:{line}: an `[[accept_file]]` entry names one project and one file"
                ));
            }
            if !file_pinnable(&file) {
                return Err(format!(
                    "{LEDGER}:{line}: `{file}` is not a Sky.Spa split output (under `.split/`, \
                     or `spa-trust.json`): only those may be pinned whole; any other file is \
                     accepted line by line with `[[accept]]`"
                ));
            }
            let hex = |h: &str| {
                h.len() == 64
                    && h.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            };
            let old = if old_h == ABSENT {
                LineMatch::Text(ABSENT.to_string())
            } else if hex(&old_h) {
                LineMatch::Sha256(old_h)
            } else {
                return Err(format!(
                    "{LEDGER}:{line}: `old_sha256` is not 64 lower-case hex digits or \"{ABSENT}\""
                ));
            };
            if !hex(&new_h) {
                return Err(format!(
                    "{LEDGER}:{line}: `new_sha256` is not 64 lower-case hex digits"
                ));
            }
            let new = LineMatch::Sha256(new_h);
            if old == new {
                return Err(format!(
                    "{LEDGER}:{line}: `old_sha256` and `new_sha256` are the same"
                ));
            }
            out.push(Accept {
                line,
                base_tag,
                project,
                file,
                old,
                new,
                reason,
                rule: None,
                added: false,
                whole_file: true,
            });
            return Ok(());
        }
        for k in REQUIRED {
            if !m.contains_key(*k) {
                return Err(format!("{LEDGER}:{line}: the entry has no `{k}`"));
            }
        }
        let rule = m.remove("rule");
        let added = match m.remove("added").as_deref() {
            None => false,
            Some("true") => true,
            Some(v) => {
                return Err(format!(
                    "{LEDGER}:{line}: `added` is \"true\" or absent, not `{v}`"
                ))
            }
        };
        if added
            && (rule.is_some()
                || ["old", "old_sha256", "new", "new_sha256"]
                    .iter()
                    .any(|k| m.contains_key(*k))
                || m.get("project").map(String::as_str) == Some("*")
                || m.get("file").map(String::as_str) == Some("*"))
        {
            return Err(format!(
                "{LEDGER}:{line}: an `added` entry names one project and one file \
                 and has no `rule`, `old` or `new`"
            ));
        }
        let (old, new) = match &rule {
            _ if added => (
                LineMatch::Text(String::new()),
                LineMatch::Text("added file".to_string()),
            ),
            Some(r) => {
                if !RULES.contains(&r.as_str()) {
                    return Err(format!(
                        "{LEDGER}:{line}: unknown rule `{r}` (the rules: {})",
                        RULES.join(", ")
                    ));
                }
                if ["old", "old_sha256", "new", "new_sha256"]
                    .iter()
                    .any(|k| m.contains_key(*k))
                    || m.get("project").map(String::as_str) != Some("*")
                    || m.get("file").map(String::as_str) != Some("*")
                {
                    return Err(format!(
                        "{LEDGER}:{line}: a rule entry has `project = \"*\"`, \
                         `file = \"*\"` and no `old` / `new`"
                    ));
                }
                (
                    LineMatch::Text(String::new()),
                    LineMatch::Text(format!("rule {r}")),
                )
            }
            None => {
                let mut side = |k: &str| -> Result<LineMatch, String> {
                    let hk = format!("{k}_sha256");
                    match (m.remove(k), m.remove(&hk)) {
                        (Some(t), None) => Ok(LineMatch::Text(t)),
                        (None, Some(h))
                            if h.len() == 64
                                && h.bytes()
                                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) =>
                        {
                            Ok(LineMatch::Sha256(h))
                        }
                        (None, Some(_)) => Err(format!(
                            "{LEDGER}:{line}: `{hk}` is not 64 lower-case hex digits"
                        )),
                        _ => Err(format!(
                            "{LEDGER}:{line}: the entry needs exactly one of `{k}` and `{hk}`"
                        )),
                    }
                };
                (side("old")?, side("new")?)
            }
        };
        let mut take = |k: &str| m.remove(k).unwrap_or_default();
        let e = Accept {
            line,
            base_tag: take("base_tag"),
            project: take("project"),
            file: take("file"),
            old,
            new,
            reason: take("reason"),
            rule,
            added,
            whole_file: false,
        };
        for (k, v) in [
            ("base_tag", &e.base_tag),
            ("project", &e.project),
            ("file", &e.file),
            ("reason", &e.reason),
        ] {
            if v.trim().is_empty() {
                return Err(format!("{LEDGER}:{line}: `{k}` is empty"));
            }
        }
        if e.old == e.new {
            return Err(format!(
                "{LEDGER}:{line}: `old` and `new` are the same line"
            ));
        }
        out.push(e);
        Ok(())
    };
    for (i, raw) in text.lines().enumerate() {
        let n = i + 1;
        let l = raw.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if l == "[[accept]]" || l == "[[accept_file]]" {
            finish(cur.take(), &mut out)?;
            cur = Some((n, l == "[[accept_file]]", BTreeMap::new()));
            continue;
        }
        let Some((k, v)) = l.split_once('=') else {
            return Err(format!(
                "{LEDGER}:{n}: not `[[accept]]`, `[[accept_file]]` or `key = value`"
            ));
        };
        let k = k.trim();
        let Some((_, _, m)) = cur.as_mut() else {
            return Err(format!("{LEDGER}:{n}: `{k}` before the first `[[accept]]`"));
        };
        if !KEYS.contains(&k) {
            return Err(format!(
                "{LEDGER}:{n}: unknown key `{k}` (the keys: {})",
                KEYS.join(", ")
            ));
        }
        let v = toml_string(v.trim()).map_err(|e| format!("{LEDGER}:{n}: `{k}`: {e}"))?;
        if m.insert(k.to_string(), v).is_some() {
            return Err(format!("{LEDGER}:{n}: `{k}` twice in one entry"));
        }
    }
    finish(cur, &mut out)?;
    Ok(out)
}

/// One TOML basic (`"…"`, with `\\ \" \n \t \r \uXXXX`) or literal (`'…'`)
/// string, then nothing but a comment.
fn toml_string(v: &str) -> Result<String, String> {
    let mut chars = v.char_indices();
    let (quote, literal) = match chars.next() {
        Some((_, '"')) => ('"', false),
        Some((_, '\'')) => ('\'', true),
        _ => return Err("a value is one quoted string".to_string()),
    };
    let mut s = String::new();
    let mut end = None;
    while let Some((i, c)) = chars.next() {
        if c == quote {
            end = Some(i + 1);
            break;
        }
        if c == '\\' && !literal {
            match chars.next().map(|(_, c)| c) {
                Some('\\') => s.push('\\'),
                Some('"') => s.push('"'),
                Some('n') => s.push('\n'),
                Some('t') => s.push('\t'),
                Some('r') => s.push('\r'),
                Some('u') => {
                    let hex: String = (0..4)
                        .filter_map(|_| chars.next().map(|(_, c)| c))
                        .collect();
                    let c = u32::from_str_radix(&hex, 16)
                        .ok()
                        .and_then(char::from_u32)
                        .ok_or(format!("bad escape \\u{hex}"))?;
                    s.push(c);
                }
                other => return Err(format!("unknown escape \\{}", other.unwrap_or(' '))),
            }
        } else {
            s.push(c);
        }
    }
    let end = end.ok_or("the string is not closed (a value is one line)")?;
    let rest = v[end..].trim();
    if !(rest.is_empty() || rest.starts_with('#')) {
        return Err(format!("text after the string: `{rest}`"));
    }
    Ok(s)
}

/// The ledger problems that fail every run, whatever it compares: a stale
/// entry (its `base_tag` is not [`BASE_TAG`]: that release has the change
/// now, so the entry goes), an entry two times, and an entry for a project
/// the gate does not build.
pub fn ledger_problems(ledger: &[Accept], labels: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for (i, e) in ledger.iter().enumerate() {
        if e.base_tag != BASE_TAG {
            out.push(format!(
                "{LEDGER}:{}: stale entry: its base_tag is {}, the gate's base is {BASE_TAG}; \
                 the base has this change now, so remove the entry",
                e.line, e.base_tag
            ));
        }
        if e.rule.is_none() && !labels.iter().any(|l| *l == e.project) {
            out.push(format!(
                "{LEDGER}:{}: the gate builds no project `{}`",
                e.line, e.project
            ));
        }
        if ledger[..i].iter().any(|o| {
            (o.whole_file, &o.project, &o.file, &o.old, &o.new)
                == (e.whole_file, &e.project, &e.file, &e.old, &e.new)
        }) {
            out.push(format!("{LEDGER}:{}: the same entry two times", e.line));
        }
    }
    out
}

/// Is every difference between `base` and `head` (the texts of `file` in
/// `project`) a line pair the ledger accepts? `Ok(lines accepted)`, and each
/// matching entry is marked in `used`; else `Err` naming the first line no
/// entry accepts. The two texts must have the same number of lines: an entry
/// accepts a changed line, never an added or removed one.
pub fn accepted(
    project: &str,
    file: &str,
    base: &str,
    head: &str,
    ledger: &[Accept],
    used: &mut [bool],
) -> Result<usize, String> {
    let (stripped, added_by) = strip_rule_additions(base, head, ledger);
    let head = stripped.as_str();
    let (b, h): (Vec<&str>, Vec<&str>) = (base.lines().collect(), head.lines().collect());
    if b.len() != h.len() {
        return Err(first_difference(base.as_bytes(), head.as_bytes()));
    }
    let mut marks = added_by;
    let mut n = marks.len();
    for (i, (x, y)) in b.iter().zip(&h).enumerate() {
        if x == y {
            continue;
        }
        let hit = ledger.iter().position(|e| {
            e.base_tag == BASE_TAG
                && e.rule.is_none()
                && !e.added
                && !e.whole_file
                && e.project == project
                && e.file == file
                && e.old.matches(x)
                && e.new.matches(y)
        });
        // A line no exact entry names may pass a rule entry, or several rule
        // entries composed (each inverse rewrite in turn).
        let hit = hit.map(|j| vec![j]).or_else(|| {
            ledger
                .iter()
                .position(|e| {
                    e.base_tag == BASE_TAG
                        && e.rule.as_deref().is_some_and(|r| rule_accepts(r, x, y))
                })
                .map(|j| vec![j])
        });
        let hit = hit.or_else(|| {
            let mut line = y.to_string();
            let mut by = Vec::new();
            for (j, e) in ledger.iter().enumerate() {
                let Some(r) = e.rule.as_deref().filter(|_| e.base_tag == BASE_TAG) else {
                    continue;
                };
                if let Some(u) = rule_undo(r, &line) {
                    line = u;
                    by.push(j);
                }
            }
            // An exact entry written for this line before a rule rewrite was
            // added on top of it (a line that both changed for its own
            // recorded reason and gained the stack guard): the entry still
            // pins the line exactly once the later rule rewrites are undone.
            // The entry's own `new` text may already carry an earlier rule's
            // rewrite (75-ai-everywhere's line has the checked Int helpers in
            // it), so the entry is tried under each subset of the rules that
            // apply, smallest first, and never under a rewrite it did not
            // need.
            if let Some(js) = exact_under_rules(project, file, x, y, ledger) {
                return Some(js);
            }
            // The Sky.Spa wire hash is compared once every rewrite is undone,
            // whatever the order of the entries.
            if line != *x && same_but_wire_hash(x, &line) {
                if let Some(j) = ledger.iter().position(|e| {
                    e.base_tag == BASE_TAG && e.rule.as_deref() == Some("spa-error-redact")
                }) {
                    by.push(j);
                    line = x.to_string();
                }
            }
            (by.len() >= 2 && same_binders(x, &line)).then_some(by)
        });
        match hit {
            Some(js) => {
                marks.extend(js);
                n += 1;
            }
            None => {
                let cut = |s: &str| s.chars().take(160).collect::<String>();
                return Err(format!(
                    " at line {} (no {LEDGER} entry accepts it):\n      base: {}\n      tree: {}",
                    i + 1,
                    cut(x),
                    cut(y)
                ));
            }
        }
    }
    if n == 0 {
        return Err(" in line endings only".to_string());
    }
    for j in marks {
        used[j] = true;
    }
    Ok(n)
}

/// The ledger entries that accept the tree line `y` as the base line `x` when
/// an exact entry pins the line and some rule rewrites sit on top of it: the
/// smallest subset of the rule entries whose undo (in ledger order) turns `y`
/// into the exact entry's `new`, plus that exact entry. `None` when no subset
/// does. Every rule entry in the subset must change the line.
fn exact_under_rules(
    project: &str,
    file: &str,
    x: &str,
    y: &str,
    ledger: &[Accept],
) -> Option<Vec<usize>> {
    let rules: Vec<(usize, &str)> = ledger
        .iter()
        .enumerate()
        .filter(|(_, e)| e.base_tag == BASE_TAG)
        .filter_map(|(j, e)| e.rule.as_deref().map(|r| (j, r)))
        .collect();
    let exact = |line: &str| {
        ledger.iter().position(|e| {
            e.base_tag == BASE_TAG
                && e.rule.is_none()
                && !e.added
                && !e.whole_file
                && e.project == project
                && e.file == file
                && e.old.matches(x)
                && e.new.matches(line)
        })
    };
    let n = rules.len().min(16);
    let mut masks: Vec<u32> = (1..(1u32 << n)).collect();
    masks.sort_by_key(|m| m.count_ones());
    'mask: for m in masks {
        let mut line = y.to_string();
        let mut by = Vec::new();
        for (k, (j, r)) in rules.iter().enumerate().take(n) {
            if m & (1 << k) == 0 {
                continue;
            }
            match rule_undo(r, &line) {
                Some(u) => {
                    line = u;
                    by.push(*j);
                }
                None => continue 'mask,
            }
        }
        if let Some(j) = exact(&line) {
            by.push(j);
            return Some(by);
        }
    }
    None
}

/// The `added` entry that accepts the tree writing `file` in `project`.
pub fn added_file(project: &str, file: &str, ledger: &[Accept]) -> Option<usize> {
    ledger
        .iter()
        .position(|e| e.added && e.base_tag == BASE_TAG && e.project == project && e.file == file)
}

/// The entries of the `compared` (passed) projects that matched nothing: each
/// one FAILS (an accepted difference that no longer happens is a stale
/// claim). A rule entry names no project, so only a `full` run (no `--only`
/// subset) judges it: a subset can leave out every project the rule is for.
pub fn unused_entries(
    ledger: &[Accept],
    used: &[bool],
    compared: &[String],
    full: bool,
) -> Vec<String> {
    ledger
        .iter()
        .zip(used)
        .filter(|(e, u)| {
            !**u && (compared.iter().any(|c| *c == e.project)
                || (e.rule.is_some() && full && !compared.is_empty()))
        })
        .map(|(e, _)| {
            format!(
                "{LEDGER}:{}: unused entry: {} {} has no such difference from the base; \
                 remove the entry",
                e.line, e.project, e.file
            )
        })
        .collect()
}

fn sha256_of(path: &Path) -> Result<String, String> {
    for (tool, args) in [("shasum", &["-a", "256"][..]), ("sha256sum", &[][..])] {
        if let Ok(o) = Command::new(tool).args(args).arg(path).output() {
            if o.status.success() {
                if let Some(h) = String::from_utf8_lossy(&o.stdout).split_whitespace().next() {
                    return Ok(h.to_string());
                }
            }
        }
    }
    Err("neither shasum nor sha256sum ran; install one of them".to_string())
}

#[cfg(test)]
mod tests {

    // #473: the bindings and the module the build resolves must be one
    // version; a mismatch fails naming both versions.
    #[test]
    fn a_build_that_resolves_another_module_version_than_the_bindings_fails_naming_both() {
        let root = std::env::temp_dir().join(format!("emit-diff-473-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let project = root.join("project");
        let build = root.join("build");
        std::fs::create_dir_all(project.join("sky-ffi")).unwrap();
        std::fs::create_dir_all(project.join("sky-out")).unwrap();
        std::fs::create_dir_all(build.join("sky-out")).unwrap();
        for (slug, pkg) in [
            ("stripe", "github.com/stripe/stripe-go/v84"),
            (
                "session",
                "github.com/stripe/stripe-go/v84/checkout/session",
            ),
            ("strings", "strings"),
        ] {
            std::fs::write(
                project.join("sky-ffi").join(format!("{slug}.kernel.json")),
                format!("{{\"package\": \"{pkg}\", \"functions\": []}}"),
            )
            .unwrap();
        }
        // Generated at v84.4.1 (what `sky install` resolved).
        std::fs::write(
            project.join("sky-out/go.mod"),
            "module sky-app\n\ngo 1.26\n\nrequire (\n\tgithub.com/stripe/stripe-go/v84 v84.4.1\n\tgolang.org/x/term v0.30.0 // indirect\n)\n",
        )
        .unwrap();
        let generated = surface_versions(&project).unwrap();
        assert_eq!(
            generated.into_iter().collect::<Vec<_>>(),
            vec![(
                "github.com/stripe/stripe-go/v84".to_string(),
                "v84.4.1".to_string()
            )]
        );
        let generated = surface_versions(&project).unwrap();

        // The build resolves the same version: no error.
        std::fs::write(
            build.join("sky-out/go.mod"),
            "module sky-app\n\nrequire github.com/stripe/stripe-go/v84 v84.4.1\n",
        )
        .unwrap();
        check_resolved_versions(&generated, &build).unwrap();

        // The resolved version moves: the error names both versions.
        std::fs::write(
            build.join("sky-out/go.mod"),
            "module sky-app\n\nrequire (\n\tgithub.com/stripe/stripe-go/v84 v84.5.0\n)\n",
        )
        .unwrap();
        let err = check_resolved_versions(&generated, &build).unwrap_err();
        assert!(err.contains("generated from v84.4.1"), "{err}");
        assert!(err.contains("resolved v84.5.0"), "{err}");
        assert!(err.contains("github.com/stripe/stripe-go/v84"), "{err}");

        // No version recorded with the surface: the error names `sky install`.
        std::fs::write(project.join("sky-out/go.mod"), "module sky-app\n").unwrap();
        let err = surface_versions(&project).unwrap_err();
        assert!(err.contains("sky install"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_standard_library_package_has_no_module() {
        let req =
            go_mod_requires("require (\n\texample.com/a v1.0.0\n\texample.com/a/b v2.0.0\n)\n");
        assert_eq!(module_of_package("strings", &req), None);
        assert_eq!(
            module_of_package("example.com/a/c", &req),
            Some(("example.com/a", "v1.0.0"))
        );
        assert_eq!(
            module_of_package("example.com/a/b/c", &req),
            Some(("example.com/a/b", "v2.0.0"))
        );
        assert_eq!(module_of_package("example.com/ab", &req), None);
    }
    // The emit-diff job installs the desktop headers with
    // scripts/ci/install-desktop-build-deps.sh, and the gate's pre-check
    // names the same modules: a module added to one list and not the other
    // would install a header the gate never checks, or check one the job
    // never installs.
    #[test]
    fn desktop_header_lists_agree() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let script = std::fs::read_to_string(root.join(super::DESKTOP_DEPS_SCRIPT))
            .expect("read the desktop deps script");
        let line = script
            .lines()
            .skip_while(|l| !l.starts_with("MODULES=("))
            .take_while(|l| !l.starts_with(')'))
            .collect::<Vec<_>>()
            .join(" ");
        let mut in_script: Vec<String> = line
            .split_whitespace()
            .filter_map(|w| w.split_once(':').map(|(m, _)| m.to_string()))
            .collect();
        in_script.sort();
        let mut in_gate: Vec<String> = super::DESKTOP_PKG_CONFIG
            .iter()
            .map(|s| s.to_string())
            .collect();
        in_gate.sort();
        assert_eq!(in_script, in_gate);
    }

    #[test]
    fn the_fyne_example_needs_desktop_headers() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let toml = std::fs::read_to_string(root.join("examples/11-fyne-stopwatch/sky.toml"))
            .expect("read the fyne example's sky.toml");
        assert!(super::needs_desktop_headers(&toml));
        let hello = std::fs::read_to_string(root.join("examples/01-hello-world/sky.toml"))
            .expect("read the hello example's sky.toml");
        assert!(!super::needs_desktop_headers(&hello));
    }

    use super::*;

    #[test]
    fn the_security_boot_rule_strips_only_its_declarations() {
        let base = "package main\n\nfunc A() {\n\treturn\n}\n\nfunc B() {}\n";
        let tree = "package main\n\nfunc A() {\n\treturn\n}\n\ntype Std_App_App = rt.SkyADT\n\
                    func init() { rt.RegisterGobType(Std_App_WebOpts_R{}) }\n\n\
                    const (\n\tSky_Config_LogFormat_Json Sky_Config_LogFormat = iota\n)\n\n\
                    func Std_App_applySecurity(f any) any {\n\treturn f\n}\n\nfunc B() {}\n";
        let mut lines: Vec<&str> = tree.lines().collect();
        assert!(strip_security_boot(base, &mut lines));
        assert_eq!(lines.join("\n") + "\n", base);
        // A name outside the list stays, so it still fails the gate.
        let tree =
            "package main\n\nfunc A() {\n\treturn\n}\n\nfunc Std_App_other() {}\n\nfunc B() {}\n";
        let mut lines: Vec<&str> = tree.lines().collect();
        assert!(!strip_security_boot(base, &mut lines));
        // A depth twin stays where the base has its function.
        let base = "func Std_App_securityIn_(v_0 any) any {\n\treturn v_0\n}\n";
        let tree =
            "func Std_App_securityIn___skyrec(v_0 any, __skyDepth int) any {\n\treturn v_0\n}\n";
        let mut lines: Vec<&str> = tree.lines().collect();
        assert!(!strip_security_boot(base, &mut lines));
        // A declaration the base has is never stripped.
        let both = "func Std_App_cli() {}\n";
        let mut lines: Vec<&str> = both.lines().collect();
        assert!(!strip_security_boot(both, &mut lines));
        // Sky: the boot declaration takes the blank lines after it.
        let base = "a =\n    1\n\n\nb =\n    2\n";
        let tree = "a =\n    1\n\n\nspaServerConfig_ =\n    Task.succeed ()\n\n\nb =\n    2\n";
        let mut lines: Vec<&str> = tree.lines().collect();
        assert!(strip_security_boot(base, &mut lines));
        assert_eq!(lines.join("\n") + "\n", base);
        assert_eq!(
            undo_security_boot("SpaTask_.sequence [ spaServerConfig_, spaSessionBoot_ True ]")
                .as_deref(),
            Some("SpaTask_.sequence [ spaSessionBoot_ True ]")
        );
        // The app's builder lines go, the blank lines after them stay.
        let base = "app =\n    App.app {}\n\n\nmain =\n    1\n";
        let tree = "app =\n    App.app {}\n        |> App.withPublicRpc [ \"A\" ]\n        |> App.withClientInput [ \"A\" ]\n\n\nmain =\n    1\n";
        let mut lines: Vec<&str> = tree.lines().collect();
        assert!(strip_security_boot(base, &mut lines));
        assert_eq!(lines.join("\n") + "\n", base);
        assert_eq!(undo_security_boot("x"), None);
        assert_eq!(
            undo_security_boot(
                "func init() { rt.RegisterSkyGobTypes([]any{A_R{}, Std_App_WebOpts_R{}, B_R{}, Std_App_WebOpts_RX{}}) }"
            )
            .as_deref(),
            Some("func init() { rt.RegisterSkyGobTypes([]any{A_R{}, B_R{}, Std_App_WebOpts_RX{}}) }")
        );
    }

    #[test]
    fn the_typed_reverse_rule_reads_back_the_erased_reverse() {
        let base = "\t\tzros_3 := /* FFI return */ rt.AsListT[rt.T2[string, func(struct{}) rt.SkyMaybe[any]]](rt.List_reverseAny(any(v_0.ZrosRev)))";
        let tree = "\t\tzros_3 := rt.List_reverseT[rt.T2[string, func(struct{}) rt.SkyMaybe[any]]](v_0.ZrosRev)";
        assert!(rule_accepts("typed-reverse", base, tree));
        assert!(!rule_accepts(
            "typed-reverse",
            base,
            "\t\tzros_3 := rt.List_reverseT[int](v_0.ZrosRev)"
        ));
        assert_eq!(undo_typed_reverse("x := 1"), None);
    }

    #[test]
    fn the_field_getter_rule_reads_back_only_the_accessor() {
        let base =
            "x := Std_Codec_field(\"a\", func(_r any) any { return rt.Field(_r, \"A\") }, c)";
        let tree = "x := Std_Codec_field(\"a\", rt.FieldGetter(\"A\"), c)";
        assert!(rule_accepts("field-getter", base, tree));
        assert!(!rule_accepts(
            "field-getter",
            base,
            "x := Std_Codec_field(\"b\", rt.FieldGetter(\"A\"), c)"
        ));
        assert_eq!(undo_field_getter("y := 1"), None);
    }

    #[test]
    fn the_closure_capture_rule_reads_back_the_hoisted_reads() {
        let base = "func f(o R) T {\n\treturn T{E: func(x any) any { return o.Enc(x) }}\n}\nfunc g(o R) T { return T{E: func() any { return o.A(o.B) }} }\n";
        let chain = "f(func() any { return o.P.Id })\n";
        assert_eq!(
            undo_closure_capture("_cf0 := o.P.Id\nf(func() any { return _cf0 })\n").as_deref(),
            Some(chain)
        );
        let tree = "func f(o R) T {\n\t_cf0 := o.Enc\n\treturn T{E: func(x any) any { return _cf0(x) }}\n}\nfunc g(o R) T { _cf2 := o.A; _cf1 := _cf2; return T{E: func() any { return _cf1(o.B) }} }\n";
        assert_eq!(undo_closure_capture(tree).as_deref(), Some(base));
        assert_eq!(undo_closure_capture(base), None);
        // A name that only starts like one is left alone.
        assert_eq!(undo_closure_capture("x_cf0 := o.A\n"), None);
    }

    #[test]
    fn the_gob_boot_rule_strips_only_nil_pointer_entries() {
        let tree = "func init() { rt.RegisterSkyGobTypes([]any{A_R{}, B_R{}, (*[]rt.T3[string, string, string])(nil), (*map[string]rt.T2[int, string])(nil), (*Sky_Core_Error_ErrorKind)(nil)}) }";
        assert_eq!(
            undo_gob_boot_containers(tree).as_deref(),
            Some("func init() { rt.RegisterSkyGobTypes([]any{A_R{}, B_R{}}) }")
        );
        assert!(rule_accepts(
            "gob-boot-containers",
            "func init() { rt.RegisterSkyGobTypes([]any{A_R{}, B_R{}}) }",
            tree
        ));
        // A line with no such entry, or any other change, is not accepted.
        assert_eq!(
            undo_gob_boot_containers("func init() { rt.RegisterSkyGobTypes([]any{A_R{}}) }"),
            None
        );
        assert!(!rule_accepts(
            "gob-boot-containers",
            "func init() { rt.RegisterSkyGobTypes([]any{A_R{}}) }",
            tree
        ));
        assert_eq!(undo_gob_boot_containers("x := (*T)(nil)"), None);
    }

    #[test]
    fn an_exact_entry_still_pins_its_line_under_a_rule_rewrite() {
        // The line changed for its own recorded reason (the exact entry), and
        // a later rule (the stack guard) rewrote it again.
        let base = "x\nreturn f(a)\ny\n";
        let pinned = "return g(func() any { return a })";
        let tree = "x\nreturn g(func() any { rt.StackGuard(); return a })\ny\n";
        let sha = sha256_text;
        let ledger = format!(
            "[[accept]]\nbase_tag = \"{BASE_TAG}\"\nproject = \"p\"\nfile = \"f\"\nold_sha256 = \"{}\"\nnew_sha256 = \"{}\"\nreason = \"r\"\n\n\
             [[accept]]\nbase_tag = \"{BASE_TAG}\"\nproject = \"*\"\nfile = \"*\"\nrule = \"stack-guard\"\nreason = \"r\"\n",
            sha("return f(a)"),
            sha(pinned)
        );
        let l = parse_ledger(&ledger).expect("parses");
        let mut used = vec![false, false];
        assert_eq!(accepted("p", "f", base, tree, &l, &mut used), Ok(1));
        assert_eq!(used, vec![true, true]);
        // Any other change on the line still fails.
        let tree = "x\nreturn g(func() any { rt.StackGuard(); return b })\ny\n";
        let mut used = vec![false, false];
        assert!(accepted("p", "f", base, tree, &l, &mut used).is_err());
    }

    #[test]
    fn an_exact_entry_keeps_the_rule_rewrites_its_own_line_carries() {
        // 75-ai-everywhere: the exact entry's tree line already had the
        // checked Int helper in it; the stack guard was added later. Undoing
        // every rule (the helper too) must not be the only thing tried.
        let base = "x\nreturn g(func() any { return n - 1 })\ny\n";
        let pinned = "return h(func() any { return rt.SubInt(n, 1) })";
        let tree = "x\nreturn h(func() any { rt.StackGuard(); return rt.SubInt(n, 1) })\ny\n";
        let sha = sha256_text;
        let ledger = format!(
            "[[accept]]\nbase_tag = \"{BASE_TAG}\"\nproject = \"*\"\nfile = \"*\"\nrule = \"checked-int-ops\"\nreason = \"r\"\n\n\
             [[accept]]\nbase_tag = \"{BASE_TAG}\"\nproject = \"p\"\nfile = \"f\"\nold_sha256 = \"{}\"\nnew_sha256 = \"{}\"\nreason = \"r\"\n\n\
             [[accept]]\nbase_tag = \"{BASE_TAG}\"\nproject = \"*\"\nfile = \"*\"\nrule = \"stack-guard\"\nreason = \"r\"\n",
            sha("return g(func() any { return n - 1 })"),
            sha(pinned)
        );
        let l = parse_ledger(&ledger).expect("parses");
        let mut used = vec![false, false, false];
        assert_eq!(accepted("p", "f", base, tree, &l, &mut used), Ok(1));
        assert_eq!(used, vec![false, true, true]);
        // Any other change on the line still fails.
        let tree = "x\nreturn h(func() any { rt.StackGuard(); return rt.SubInt(n, 2) })\ny\n";
        let mut used = vec![false, false, false];
        assert!(accepted("p", "f", base, tree, &l, &mut used).is_err());
    }

    #[test]
    fn the_forge_arm_rule_reads_back_only_the_marker() {
        assert_eq!(
            undo_spa_forge_arm(
                "                    update (spaForgeArm_ \"Add5\" \"Db,System\" (Add5 p.s)) mAuth"
            )
            .as_deref(),
            Some("                    update (Add5 p.s) mAuth")
        );
        assert_eq!(
            undo_spa_forge_arm("    update (spaForgeArm_ \"Load1\" \"Db,System\" Load1) mAuth")
                .as_deref(),
            Some("    update Load1 mAuth")
        );
        // The marker must name the arm it wraps.
        assert_eq!(
            undo_spa_forge_arm("    update (spaForgeArm_ \"Load1\" \"Db\" Save3) mAuth"),
            None
        );
        let go = "\t_t1 := Main_update(/* FFI return */ rt.Coerce[State_Msg](rt.Spa_forgeArm(any(\"Add22\"), any(\"Db,System\"), any(State_Msg_Add22(v_1.S)))), mAuth_3)";
        assert_eq!(
            undo_spa_forge_arm(go).as_deref(),
            Some("\t_t1 := Main_update(State_Msg_Add22(v_1.S), mAuth_3)")
        );
        let go_wrong = "\t_t1 := Main_update(/* FFI return */ rt.Coerce[State_Msg](rt.Spa_forgeArm(any(\"Add22\"), any(\"Db\"), any(State_Msg_Save3()))), mAuth_3)";
        assert_eq!(undo_spa_forge_arm(go_wrong), None);
        // Since #230 the same narrowing says `/* kernel return */`.
        let go_kernel = go.replace("/* FFI return */", "/* kernel return */");
        assert_eq!(
            undo_spa_forge_arm(&go_kernel).as_deref(),
            Some("\t_t1 := Main_update(State_Msg_Add22(v_1.S), mAuth_3)")
        );
        assert_eq!(undo_spa_forge_arm("update (Add5 p.s) mAuth"), None);
        // The declaration goes where the base has none, with its two empty lines.
        let base = "a\n\n\nb\n";
        let tree = "a\n\n\n-- The `sky fuzz --forge` arm marker (runtime-go/rt/spa_fuzz.go): returns\n-- x\n-- y\nspaForgeArm_ : String -> String -> msg -> msg\nspaForgeArm_ =\n    SpaFfi_.kernel \"Spa_forgeArm\"\n\n\nb\n";
        let mut lines: Vec<&str> = tree.lines().collect();
        assert!(strip_forge_arm_decl(base, &mut lines));
        assert_eq!(lines.join("\n") + "\n", base);
    }

    #[test]
    fn propose_writes_one_entry_per_unaccepted_line_pair() {
        let ledger = parse_ledger(
            "[[accept]]\nbase_tag = \"v0.32.4\"\nproject = \"*\"\nfile = \"*\"\n\
             rule = \"kernel-return-reason\"\nreason = \"r\"\n",
        )
        .unwrap();
        let base = "a\nx := /* FFI return */ rt.AsInt(k)\nf(1)\nf(1)\n";
        let head = "a\nx := /* kernel return */ rt.AsInt(k)\ng(1)\ng(1)\n";
        let out = propose_lines("examples/p", "sky-out/main.go", base, head, &ledger).unwrap();
        // The comment-only line is the rule's; the repeated pair is one entry.
        assert_eq!(out.matches("[[accept]]").count(), 1, "{out}");
        assert!(out.contains(&sha256_text("f(1)")) && out.contains(&sha256_text("g(1)")));
        assert!(propose_lines("p", "f", "a\n", "a\nb\n", &ledger).is_err());
    }

    #[test]
    fn the_kernel_return_rule_changes_only_the_comment() {
        let base = "\tx := /* FFI return */ rt.AsString(rt.String_append(any(a), any(b))) + /* FFI return */ rt.AsString(y)";
        let tree = "\tx := /* kernel return */ rt.AsString(rt.String_append(any(a), any(b))) + /* FFI return */ rt.AsString(y)";
        assert_eq!(undo_kernel_return_reason(tree).as_deref(), Some(base));
        assert!(rule_accepts("kernel-return-reason", base, tree));
        // A line with no kernel return comment is not the rule's.
        assert_eq!(undo_kernel_return_reason(base), None);
        // Any other change on the line still fails.
        let other = tree.replace("rt.String_append", "rt.String_appendT");
        assert!(!rule_accepts("kernel-return-reason", base, &other));
    }

    #[test]
    fn the_error_redact_rule_moves_back_only_identical_pulled_functions() {
        let base = "func A() {\n}\n\nfunc Sky_Core_Error_toString(v int) string {\n\treturn x\n}\n\nfunc B() {\n}\n";
        let tree = "func Sky_Core_Error_toString(v int) string {\n\treturn x\n}\n\nfunc A() {\n}\n\nfunc B() {\n}\n";
        let mut lines: Vec<&str> = tree.lines().collect();
        assert!(move_to_base_order(base, &mut lines, REDACT_PULLED_FORWARD));
        assert_eq!(lines.join("\n") + "\n", base);
        // A changed body is not moved: the line compare must see it.
        let tree = "func Sky_Core_Error_toString(v int) string {\n\treturn y\n}\n\nfunc A() {\n}\n\nfunc B() {\n}\n";
        let mut lines: Vec<&str> = tree.lines().collect();
        assert!(!move_to_base_order(base, &mut lines, REDACT_PULLED_FORWARD));
        // A function not in the list is never moved.
        let base = "func A() {\n}\n\nfunc C() {\n}\n";
        let tree = "func C() {\n}\n\nfunc A() {\n}\n";
        let mut lines: Vec<&str> = tree.lines().collect();
        assert!(!move_to_base_order(base, &mut lines, REDACT_PULLED_FORWARD));
    }

    #[test]
    fn the_error_redact_rule_reads_back_the_record_redaction() {
        assert_eq!(
            undo_spa_error_redact(
                "    SpaCodec_.map (\\spaV_ -> spaV_) SpaError_.redactAllForClient (SpaCodec_.auto blankAccount_)"
            )
            .as_deref(),
            Some("    SpaCodec_.auto blankAccount_")
        );
        assert_eq!(
            undo_spa_error_redact(
                "    SpaCodec_.toJson (SpaCodec_.auto m_) (SpaError_.redactAllForClient (m_))"
            )
            .as_deref(),
            Some("    SpaCodec_.toJson (SpaCodec_.auto m_) m_")
        );
        assert_eq!(
            undo_spa_error_redact(
                "    spaModelToJson_ (SpaError_.redactAllForClient ({ m_ | hs = Nothing }))"
            )
            .as_deref(),
            Some("    spaModelToJson_ ({ m_ | hs = Nothing })")
        );
        assert_eq!(
            undo_spa_error_redact(
                "\treturn Std_Codec_map_(func(_e0 any) any { v_0 := /* generic erase */ rt.Coerce[Domain_Session_R](_e0); _ = v_0; return v_0 }, Sky_Core_Error_redactAllForClient, Std_Codec_auto(Shared_blankSession_()))"
            )
            .as_deref(),
            Some("\treturn Std_Codec_auto(Shared_blankSession_())")
        );
        assert_eq!(
            undo_spa_error_redact(
                "\treturn Std_Codec_toJson(Std_Codec_auto(v_0), Sky_Core_Error_redactAllForClient(v_0))"
            )
            .as_deref(),
            Some("\treturn Std_Codec_toJson(Std_Codec_auto(v_0), v_0)")
        );
        // A map whose first function is not the identity is not the redaction.
        assert_eq!(
            undo_spa_error_redact(
                "\treturn Std_Codec_map_(f, Sky_Core_Error_redactAllForClient, Std_Codec_auto(x))"
            ),
            None
        );
    }

    #[test]
    fn the_stack_guard_rule_reads_back_the_leaf_twins() {
        // A call with leaf function arguments goes to the unguarded copy
        // `F__skyleaf`, which the tree adds after the other functions.
        assert_eq!(
            undo_stack_guard("\tchecks := F__skyleaf(d, func(_ struct{}) any { return x })")
                .as_deref(),
            Some("\tchecks := F(d, func(_ struct{}) any { return x })")
        );
        assert!(!rule_accepts(
            "stack-guard",
            "\tchecks := F(d, g)",
            "\tchecks := F__skyleaf(d, h)"
        ));
        let entry = format!(
            "[[accept]]\nbase_tag = \"{BASE_TAG}\"\nproject = \"*\"\nfile = \"*\"\nrule = \"stack-guard\"\nreason = \"r\"\n"
        );
        let l = parse_ledger(&entry).expect("parses");
        let base = "func F(f func() int) int {\n\treturn f()\n}\n\nfunc main() {\n\t_ = F(func() int { return 1 })\n}\n";
        let tree = "func F(f func() int) int {\n\trt.StackGuard()\n\treturn f()\n}\n\nfunc main() {\n\t_ = F__skyleaf(func() int { return 1 })\n}\n\nfunc F__skyleaf(f func() int) int {\n\treturn f()\n}\n\nfunc G__skyleaf(f func() int) int { return f() }\n";
        let mut used = vec![false];
        // The removed twins and the rewritten call: two accepted differences.
        assert_eq!(accepted("p", "f", base, tree, &l, &mut used), Ok(2));
        assert_eq!(used, vec![true]);
        // A changed body in the caller still fails.
        let tree = "func F(f func() int) int {\n\treturn f()\n}\n\nfunc main() {\n\t_ = F__skyleaf(func() int { return 2 })\n}\n\nfunc F__skyleaf(f func() int) int {\n\treturn f()\n}\n";
        let mut used = vec![false];
        assert!(accepted("p", "f", base, tree, &l, &mut used).is_err());
    }

    #[test]
    fn the_leaf_twin_of_a_go_generic_is_removed_too() {
        // #229: a generic def's leaf twin has type parameters before its
        // parameter list; it is removed like any other twin.
        let mut lines = vec![
            "func F[T1 any](f func() T1) T1 {",
            "\treturn f()",
            "}",
            "",
            "func F__skyleaf[T1 any](f func() T1) T1 {",
            "\treturn f()",
            "}",
            "",
            "func G[T1 any](x T1) T1 { return x }",
        ];
        assert!(strip_leaf_twins(&mut lines));
        assert_eq!(
            lines,
            vec![
                "func F[T1 any](f func() T1) T1 {",
                "\treturn f()",
                "}",
                "",
                "func G[T1 any](x T1) T1 { return x }",
            ]
        );
    }

    #[test]
    fn the_stack_guard_rule_reads_back_only_the_guard() {
        assert_eq!(
            undo_stack_guard("f := func(x any) any { rt.StackGuard(); return g(x) }").as_deref(),
            Some("f := func(x any) any { return g(x) }")
        );
        assert_eq!(undo_stack_guard("return g(x)"), None);
        assert!(rule_accepts(
            "stack-guard",
            "f := func(x any) any { return g(x) }",
            "f := func(x any) any { rt.StackGuard(); return g(x) }"
        ));
        assert!(!rule_accepts(
            "stack-guard",
            "f := func(x any) any { return g(x) }",
            "f := func(x any) any { rt.StackGuard(); return h(x) }"
        ));
        let entry = format!(
            "[[accept]]\nbase_tag = \"{BASE_TAG}\"\nproject = \"*\"\nfile = \"*\"\nrule = \"stack-guard\"\nreason = \"r\"\n"
        );
        let l = parse_ledger(&entry).expect("parses");
        let base = "func F() {\n\treturn g()\n}\n";
        let tree = "func F() {\n\trt.StackGuard()\n\treturn g()\n}\n";
        let mut used = vec![false];
        let (stripped, by) = strip_rule_additions(base, tree, &l);
        assert_eq!(stripped, base);
        assert_eq!(by, vec![0]);
        // A changed line beside the guard still fails.
        let tree = "func F() {\n\trt.StackGuard()\n\treturn h()\n}\n";
        assert!(accepted("p", "sky-out/main.go", base, tree, &l, &mut used).is_err());
    }

    #[test]
    fn the_base_variant_drops_only_the_named_builder_lines() {
        let src = "app =\n    App.app {}\n        |> App.withNotFound Home\n        |> App.withPublicRpc [ \"A\" ]\n        |> App.withClientInput [ \"B\" ]\n        |> App.withPublicRpcX [ ]\n";
        let (kept, n) = drop_builder_lines(src, BASE_UNKNOWN_BUILDERS);
        assert_eq!(n, 2);
        assert_eq!(
            kept,
            "app =\n    App.app {}\n        |> App.withNotFound Home\n        |> App.withPublicRpcX [ ]\n"
        );
    }

    #[test]
    fn an_added_entry_accepts_only_its_project_and_file() {
        let text = format!(
            "[[accept]]\nbase_tag = \"{BASE_TAG}\"\nproject = \"p\"\nfile = \"sky-out/x.txt\"\nadded = \"true\"\nreason = \"r\"\n"
        );
        let l = parse_ledger(&text).expect("parses");
        assert_eq!(added_file("p", "sky-out/x.txt", &l), Some(0));
        assert_eq!(added_file("q", "sky-out/x.txt", &l), None);
        assert_eq!(added_file("p", "sky-out/y.txt", &l), None);
        // An added entry never accepts a changed line.
        assert!(accepted("p", "sky-out/x.txt", "a\n", "b\n", &l, &mut [false]).is_err());
        for bad in [
            "project = \"*\"\nfile = \"f\"\nadded = \"true\"",
            "project = \"p\"\nfile = \"f\"\nadded = \"yes\"",
            "project = \"p\"\nfile = \"f\"\nadded = \"true\"\nold = \"a\"\nnew = \"b\"",
        ] {
            let t = format!("[[accept]]\nbase_tag = \"{BASE_TAG}\"\n{bad}\nreason = \"r\"\n");
            assert!(parse_ledger(&t).is_err(), "{bad}");
        }
    }

    const SPLIT_GO: &str = ".skyapp/web-app/.split/frontend/sky-out/main.go";

    fn file_entry(project: &str, file: &str, old: &str, new: &str) -> String {
        format!(
            "[[accept_file]]\nbase_tag = \"{BASE_TAG}\"\nproject = \"{project}\"\nfile = \"{file}\"\n\
             old_sha256 = \"{old}\"\nnew_sha256 = \"{new}\"\nreason = \"proved by a test\"\n"
        )
    }

    #[test]
    fn a_whole_file_pair_passes_only_on_both_exact_hashes() {
        let (base, head) = (
            b"package main\nfunc a() {}\n",
            b"package main\nfunc b() {}\n",
        );
        let l = parse_ledger(&file_entry(
            "bench-spa-24",
            SPLIT_GO,
            &sha256_bytes(base),
            &sha256_bytes(head),
        ))
        .expect("parses");
        assert!(l[0].whole_file);
        assert_eq!(
            whole_file_hit("bench-spa-24", SPLIT_GO, Some(base), head, &l),
            Some(0)
        );
        // One changed byte on either side, another file, another project.
        let mut head2 = head.to_vec();
        head2[14] ^= 1;
        let mut base2 = base.to_vec();
        base2[14] ^= 1;
        assert_eq!(
            whole_file_hit("bench-spa-24", SPLIT_GO, Some(base), &head2, &l),
            None
        );
        assert_eq!(
            whole_file_hit("bench-spa-24", SPLIT_GO, Some(&base2), head, &l),
            None
        );
        assert_eq!(
            whole_file_hit("bench-spa-24", SPLIT_GO, None, head, &l),
            None
        );
        let other = ".skyapp/web-app/.split/backend/sky-out/main.go";
        assert_eq!(
            whole_file_hit("bench-spa-24", other, Some(base), head, &l),
            None
        );
        assert_eq!(
            whole_file_hit("bench-spa-160", SPLIT_GO, Some(base), head, &l),
            None
        );
        // A whole-file entry never accepts a line pair.
        let (b, h) = (String::from_utf8_lossy(base), String::from_utf8_lossy(head));
        assert!(accepted("bench-spa-24", SPLIT_GO, &b, &h, &l, &mut [false]).is_err());
        // A stale base_tag fails and never matches.
        let stale = parse_ledger(
            &file_entry(
                "bench-spa-24",
                SPLIT_GO,
                &sha256_bytes(base),
                &sha256_bytes(head),
            )
            .replace(BASE_TAG, "v0.0.1"),
        )
        .unwrap();
        assert_eq!(
            whole_file_hit("bench-spa-24", SPLIT_GO, Some(base), head, &stale),
            None
        );
        let probs = ledger_problems(&stale, &["bench-spa-24".to_string()]);
        assert!(probs.iter().any(|p| p.contains("stale entry")), "{probs:?}");
    }

    #[test]
    fn a_whole_file_entry_for_an_added_trust_report_needs_its_exact_hash() {
        let head = b"{\"arms\":[]}\n";
        let l = parse_ledger(&file_entry(
            "p",
            "sky-out/spa-trust.json",
            ABSENT,
            &sha256_bytes(head),
        ))
        .unwrap();
        assert_eq!(
            whole_file_hit("p", "sky-out/spa-trust.json", None, head, &l),
            Some(0)
        );
        assert_eq!(
            whole_file_hit("p", "sky-out/spa-trust.json", None, b"{}\n", &l),
            None
        );
        // "absent" never matches a base that writes the file.
        assert_eq!(
            whole_file_hit("p", "sky-out/spa-trust.json", Some(b"x"), head, &l),
            None
        );
    }

    #[test]
    fn an_unused_whole_file_entry_fails() {
        let l = parse_ledger(&file_entry(
            "p",
            SPLIT_GO,
            &sha256_text("a"),
            &sha256_text("b"),
        ))
        .unwrap();
        let un = unused_entries(&l, &[false], &["p".to_string()], true);
        assert_eq!(un.len(), 1);
        assert!(un[0].contains("unused entry"), "{}", un[0]);
        assert!(unused_entries(&l, &[true], &["p".to_string()], true).is_empty());
        // Also in a subset run that compared its project.
        assert_eq!(
            unused_entries(&l, &[false], &["p".to_string()], false).len(),
            1
        );
    }

    #[test]
    fn a_whole_file_entry_is_refused_outside_the_spa_split() {
        let (a, b) = (sha256_text("a"), sha256_text("b"));
        for file in [
            "sky-out/main.go",
            ".skyapp/web/sky-out/main.go",
            ".skyapp/web-app/sky-out/main.go",
            "client/sky-out/main.go",
            "src/Main.sky",
            ".split",
            "sky-out/spa-trust.json.bak",
        ] {
            let got = parse_ledger(&file_entry("examples/09-live-counter", file, &a, &b));
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.contains("not a Sky.Spa split output")),
                "{file}: {got:?}"
            );
        }
        for file in [
            SPLIT_GO,
            ".split/shared/Shared.sky",
            "client/sky-out/spa-trust.json",
        ] {
            assert!(file_pinnable(file), "{file}");
        }
        // One project, both hashes, no line keys, hex digests.
        for bad in [
            file_entry("*", SPLIT_GO, &a, &b),
            file_entry("p", SPLIT_GO, &a, &a),
            file_entry("p", SPLIT_GO, "ABC", &b),
            file_entry("p", SPLIT_GO, &a, ABSENT),
            file_entry("p", SPLIT_GO, &a, &b).replace("new_sha256", "new"),
            file_entry("p", SPLIT_GO, &a, &b).replace("reason", "rule = \"stack-guard\"\nreason"),
            file_entry("p", SPLIT_GO, &a, &b)
                .replace("old_sha256 = ", "added = \"true\"\nold_sha256 = "),
        ] {
            assert!(parse_ledger(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_failing_pinnable_file_prints_its_ready_entry() {
        let (base, head) = (b"a\n", b"b\n");
        let hint = pin_hint("bench-spa-24", SPLIT_GO, Some(base), head, &[], None);
        assert!(hint.contains("[[accept_file]]"), "{hint}");
        assert!(hint.contains(&sha256_bytes(base)), "{hint}");
        assert!(hint.contains(&sha256_bytes(head)), "{hint}");
        // The printed block parses once its reason is written.
        let block = accept_file_block("bench-spa-24", SPLIT_GO, Some(base), head);
        let l = parse_ledger(&block).expect("parses");
        assert_eq!(
            whole_file_hit("bench-spa-24", SPLIT_GO, Some(base), head, &l),
            Some(0)
        );
        let added = accept_file_block("p", "sky-out/spa-trust.json", None, head);
        assert!(added.contains("old_sha256 = \"absent\""), "{added}");
        // An ordinary example's file gets no block: it is compared line by line.
        assert!(pin_hint(
            "examples/09-live-counter",
            "sky-out/main.go",
            Some(base),
            head,
            &[],
            None
        )
        .is_empty());
    }

    #[test]
    fn the_hashed_wasm_name_is_normalised_and_nothing_else() {
        assert_eq!(
            normalise_wasm_name("<script src=\"/main.0123abcdef456789.wasm\"> main.go main.x.wasm"),
            "<script src=\"/main.<hash>.wasm\"> main.go main.x.wasm"
        );
        assert_eq!(
            normalise_wasm_name("dist/main.deadbeefcafe.wasm"),
            "dist/main.<hash>.wasm"
        );
        assert_eq!(normalise_wasm_name("main.abc.wasm"), "main.abc.wasm");
    }

    #[test]
    fn build_identity_assets_and_hidden_files_are_not_compared() {
        assert!(compared_file("main.go"));
        assert!(compared_file("go.mod"));
        assert!(compared_file("Main.sky"));
        for f in [
            ".sky-go-peak-bytes",
            "main.ab12cd34.wasm",
            "wasm_exec.js.br",
            "wasm_exec.js.gz",
            "sky-precompress.json",
            "app.db",
        ] {
            assert!(!compared_file(f), "{f}");
        }
        assert!(NOT_COMPARED_DIRS.contains(&"skybuildinfo"));
    }

    #[test]
    fn the_expected_count_is_one_per_project() {
        assert_eq!(EXPECTED, EXAMPLE_PROJECTS + 2);
    }

    #[test]
    fn a_difference_names_its_first_line() {
        let d = first_difference(b"a\nb\nc\n", b"a\nB\nc\n");
        assert!(d.contains("line 2"), "{d}");
        assert!(d.contains("base: b") && d.contains("tree: B"), "{d}");
    }

    fn entry(project: &str, file: &str, old: &str, new: &str) -> String {
        format!(
            "[[accept]]\nbase_tag = \"{BASE_TAG}\"\nproject = \"{project}\"\nfile = \"{file}\"\n\
             old = '{old}'\nnew = '{new}'\nreason = \"proved by a test\"\n"
        )
    }

    #[test]
    fn the_ledger_parses_basic_and_literal_strings() {
        let text = format!(
            "# head\n{}\n[[accept]]\nbase_tag = \"v0.0.1\" # old\nproject = \"p\"\n\
             file = \"f\"\nold = \"a \\\"q\\\" \\\\ \\u0041\"\nnew = \"b\"\nreason = \"r\"\n",
            entry("p", "main.go", "x \"y\"", "z")
        );
        let l = parse_ledger(&text).unwrap();
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].old, LineMatch::Text("x \"y\"".to_string()));
        assert_eq!(l[0].line, 2);
        assert_eq!(l[1].old, LineMatch::Text("a \"q\" \\ A".to_string()));
        assert_eq!(l[1].base_tag, "v0.0.1");
        for bad in [
            "project = \"p\"\n",
            "[[accept]]\nproject = \"p\"\n",
            "[[accept]]\nnope = \"p\"\n",
            "[[accept]]\nproject = p\n",
            "[[accept]]\nproject = \"p\n",
        ] {
            assert!(parse_ledger(bad).is_err(), "{bad}");
        }
        let same = entry("p", "f", "a", "a");
        assert!(parse_ledger(&same).is_err());
    }

    #[test]
    fn a_hashed_side_matches_only_its_exact_line() {
        // The NIST vector for "abc".
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(sha256_text("abc"), abc);
        let text =
            entry("p", "f", "x", "y").replace("old = 'x'", &format!("old_sha256 = \"{abc}\""));
        let l = parse_ledger(&text).unwrap();
        let mut used = vec![false];
        assert_eq!(accepted("p", "f", "abc\n", "y\n", &l, &mut used), Ok(1));
        assert!(accepted("p", "f", "abd\n", "y\n", &l, &mut [false]).is_err());
        // Both forms of one side, neither, or a bad digest.
        for bad in [
            text.replace("new = 'y'", "new = 'y'\nnew_sha256 = \"x\""),
            text.replace("new = 'y'\n", ""),
            text.replace(abc, "ABC"),
        ] {
            assert!(parse_ledger(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_matched_entry_passes_and_is_used() {
        let l = parse_ledger(&entry("p", "main.go", "old", "new")).unwrap();
        let mut used = vec![false];
        let got = accepted("p", "main.go", "a\nold\nc\n", "a\nnew\nc\n", &l, &mut used);
        assert_eq!(got, Ok(1));
        assert!(used[0]);
        assert!(unused_entries(&l, &used, &["p".to_string()], true).is_empty());
        assert!(ledger_problems(&l, &["p".to_string()]).is_empty());
    }

    #[test]
    fn an_unmatched_difference_fails() {
        let l = parse_ledger(&entry("p", "main.go", "old", "new")).unwrap();
        let mut used = vec![false];
        // Another line, another file, another project, an added line.
        for (proj, file, base, head) in [
            ("p", "main.go", "a\nold\n", "b\nnew\n"),
            ("p", "other.go", "old\n", "new\n"),
            ("q", "main.go", "old\n", "new\n"),
            ("p", "main.go", "old\n", "new\nmore\n"),
        ] {
            let got = accepted(proj, file, base, head, &l, &mut used);
            assert!(got.is_err(), "{proj} {file}: {got:?}");
        }
        assert!(!used[0], "a failed file marks no entry");
    }

    #[test]
    fn an_unused_entry_fails_when_its_project_was_compared() {
        let l = parse_ledger(&entry("p", "main.go", "old", "new")).unwrap();
        let used = vec![false];
        let un = unused_entries(&l, &used, &["p".to_string()], true);
        assert_eq!(un.len(), 1);
        assert!(un[0].contains("unused entry"), "{}", un[0]);
        // A subset run that did not build `p` does not judge its entries.
        assert!(unused_entries(&l, &used, &["q".to_string()], true).is_empty());
    }

    #[test]
    fn a_stale_base_tag_fails_and_is_never_matched() {
        let text = entry("p", "main.go", "old", "new").replace(BASE_TAG, "v0.0.1");
        let l = parse_ledger(&text).unwrap();
        let probs = ledger_problems(&l, &["p".to_string()]);
        assert!(probs.iter().any(|p| p.contains("stale entry")), "{probs:?}");
        let mut used = vec![false];
        assert!(accepted("p", "main.go", "old\n", "new\n", &l, &mut used).is_err());
    }

    #[test]
    fn an_entry_for_no_project_or_twice_fails() {
        let text = format!(
            "{}{}",
            entry("p", "main.go", "old", "new"),
            entry("p", "main.go", "old", "new")
        );
        let l = parse_ledger(&text).unwrap();
        let probs = ledger_problems(&l, &["q".to_string()]);
        assert!(
            probs.iter().any(|p| p.contains("no project `p`")),
            "{probs:?}"
        );
        assert!(probs.iter().any(|p| p.contains("two times")), "{probs:?}");
    }

    fn rule_entry(rule: &str) -> String {
        format!(
            "[[accept]]\nbase_tag = \"{BASE_TAG}\"\nproject = \"*\"\nfile = \"*\"\n\
             rule = \"{rule}\"\nreason = \"proved by a test\"\n"
        )
    }

    #[test]
    fn the_checked_int_rule_reads_the_helpers_back_as_native_operators() {
        let u = |s: &str| undo_checked_int(s);
        assert_eq!(
            u("return rt.AddInt(a, 1)").as_deref(),
            Some("return (a + 1)")
        );
        assert_eq!(
            u("x := rt.MulInt(rt.SubInt(f(a, b), c), rt.NegInt(d[i]))").as_deref(),
            Some("x := ((f(a, b) - c) * (0 - d[i]))")
        );
        assert_eq!(
            u(r#"s := "rt.AddInt(a, b)" + rt.String(rt.AddInt(n, 2))"#).as_deref(),
            Some(r#"s := "rt.AddInt(a, b)" + rt.String((n + 2))"#)
        );
        // No helper, a wrong arity, or a prefix that is another name: no rule.
        assert_eq!(u("return (a + 1)"), None);
        assert_eq!(u("rt.AddInt(a)"), None);
        assert_eq!(u("myrt.AddInt(a, b)"), None);
        assert_eq!(u("rt.AddInt(a, b"), None);
    }

    #[test]
    fn a_rule_entry_accepts_only_its_rewrite_and_is_used() {
        let l = parse_ledger(&rule_entry("checked-int-ops")).unwrap();
        assert!(ledger_problems(&l, &["p".to_string()]).is_empty());
        let mut used = vec![false];
        let base = "a\nreturn (x + y)\nz := (0 - w)\n";
        let tree = "a\nreturn rt.AddInt(x, y)\nz := rt.NegInt(w)\n";
        assert_eq!(accepted("p", "main.go", base, tree, &l, &mut used), Ok(2));
        assert!(used[0]);
        // Any other change on the line fails, even next to a helper call.
        let mut used = vec![false];
        let other = "a\nreturn rt.AddInt(x, z)\nz := rt.NegInt(w)\n";
        assert!(accepted("p", "main.go", base, other, &l, &mut used).is_err());
        // An unused rule entry fails when anything was compared.
        assert_eq!(
            unused_entries(&l, &[false], &["p".to_string()], true).len(),
            1
        );
        assert!(unused_entries(&l, &[false], &[], true).is_empty());
        // A rule entry must be `*` / `*` with no lines, and a known rule.
        for bad in [
            rule_entry("no-such-rule"),
            rule_entry("checked-int-ops").replace("project = \"*\"", "project = \"p\""),
            format!("{}old = \"x\"\n", rule_entry("checked-int-ops")),
        ] {
            assert!(parse_ledger(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_route_limit_rule_reads_back_only_the_added_limit_on_an_rpc_route() {
        let u = |s: &str| undo_rpc_route_limit(s);
        // The generated Sky route lines.
        assert_eq!(
            u(r#"        , SpaServer_.rpc "POST /_rpc/Load1" (g_ load1Handler) |> SpaServer_.withMaxBody 3000000"#)
                .as_deref(),
            Some(r#"        , SpaServer_.rpc "POST /_rpc/Load1" (g_ load1Handler)"#)
        );
        assert_eq!(
            u(r#"        [ SpaServer_.rpc "POST /_rpc/Up" upHandler |> SpaServer_.withMaxUpload (spaMaxUpload_)"#)
                .as_deref(),
            Some(r#"        [ SpaServer_.rpc "POST /_rpc/Up" upHandler"#)
        );
        assert_eq!(
            u(r#"        , SpaServer_.rpc "POST /_rpc/Up" upHandler |> SpaServer_.withMaxUpload (26214400)"#)
                .as_deref(),
            Some(r#"        , SpaServer_.rpc "POST /_rpc/Up" upHandler"#)
        );
        // The emitted Go: every wrapped `/_rpc/` route, nested routes too.
        assert_eq!(
            u(r#"x := []any{rt.Server_withMaxBody(any(3000000), rt.Server_rpc(any("POST /_rpc/A"), any(h(a, b)))), rt.Server_withMaxUpload(any(Main_spaMaxUpload_()), rt.Server_rpc(any("POST /_rpc/B"), any(g)))}"#)
                .as_deref(),
            Some(r#"x := []any{rt.Server_rpc(any("POST /_rpc/A"), any(h(a, b))), rt.Server_rpc(any("POST /_rpc/B"), any(g))}"#)
        );
        // Anything else is not this rule: no limit, a limit on a non-RPC
        // route, a limit that is not a number or a generated binding, a second
        // pipe, an argument count that is wrong, a prefix that is another name.
        for bad in [
            r#"        , SpaServer_.rpc "POST /_rpc/Load1" h"#,
            r#"        , SpaServer_.api "GET /x" h |> SpaServer_.withMaxBody 3000000"#,
            r#"        , SpaServer_.rpc "POST /_rpc/A" h |> SpaServer_.withMaxBody (n + 1)"#,
            r#"        , SpaServer_.rpc "POST /_rpc/A" h |> SpaServer_.withMaxBody 300 |> SpaServer_.withMaxBody 3000000"#,
            r#"        , SpaServer_.rpc "POST /_rpc/A" h |> SpaServer_.withMaxUpload (f x)"#,
            r#"rt.Server_withMaxBody(any(3000000), rt.Server_api(any("GET /x"), any(h)))"#,
            r#"rt.Server_withMaxBody(any(n + 1), rt.Server_rpc(any("POST /_rpc/A"), any(h)))"#,
            r#"rt.Server_withMaxBody(any(3000000))"#,
            r#"myrt.Server_withMaxBody(any(3000000), rt.Server_rpc(any("POST /_rpc/A"), any(h)))"#,
            r#"rt.Server_withMaxBody(any(3000000), rt.Server_rpc(any("POST /_rpc/A"), any(h))"#,
        ] {
            assert_eq!(u(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_route_limit_rule_entry_accepts_only_its_rewrite() {
        let l = parse_ledger(&rule_entry("spa-rpc-route-limit")).unwrap();
        assert!(ledger_problems(&l, &["p".to_string()]).is_empty());
        let base = "a\n        , SpaServer_.rpc \"POST /_rpc/A\" h\n";
        let tree =
            "a\n        , SpaServer_.rpc \"POST /_rpc/A\" h |> SpaServer_.withMaxBody 3000000\n";
        let mut used = vec![false];
        assert_eq!(
            accepted("p", "src/Main.sky", base, tree, &l, &mut used),
            Ok(1)
        );
        assert!(used[0]);
        // The same limit with any other change on the line fails.
        let other =
            "a\n        , SpaServer_.rpc \"POST /_rpc/B\" h |> SpaServer_.withMaxBody 3000000\n";
        let mut used = vec![false];
        assert!(accepted("p", "src/Main.sky", base, other, &l, &mut used).is_err());
        // The checked-int rule does not accept a route limit, nor this rule a
        // checked-int rewrite.
        let ci = parse_ledger(&rule_entry("checked-int-ops")).unwrap();
        let mut used = vec![false];
        assert!(accepted("p", "src/Main.sky", base, tree, &ci, &mut used).is_err());
        let mut used = vec![false];
        assert!(accepted(
            "p",
            "main.go",
            "return (x + y)\n",
            "return rt.AddInt(x, y)\n",
            &l,
            &mut used
        )
        .is_err());
    }

    #[test]
    fn the_recursion_guard_rule_reads_back_only_the_guard() {
        let base = "\
func Main_render(v_0 Main_Tree) string {
\t{
\t\treturn (\"(\" + (Main_render(v_1) + \")\"))
\t}
}

func Main_countDown(v_0 int) int {
\t{
\t\tvar go__1 func(int) int
\t\tgo__1 = func(v_2 int) int { if (v_2 <= 0) { return 0 } else { return rt.AddInt(1, go__1(rt.SubInt(v_2, 1))) } }
\t\t_ = go__1
\t\treturn go__1(v_0)
\t}
}

func Main_f(v_0 int) int { return func() int { var g__2 func(int) int; g__2 = func(v_3 int) int { return g__2(v_3) }; _ = g__2; return g__2(v_0) }() }
";
        let tree = "\
func Main_render(__skyArg0 Main_Tree) string {
\treturn Main_render__skyrec(__skyArg0, 0)
}

func Main_render__skyrec(v_0 Main_Tree, __skyDepth int) string {
\trt.RecGuard(__skyDepth)
\t{
\t\treturn (\"(\" + (Main_render__skyrec(v_1, (__skyDepth + 1)) + \")\"))
\t}
}

func Main_countDown(v_0 int) int {
\t{
\t\tvar go__1 func(int) int
\t\tvar go__1__skyrec func(int, int) int
\t\tgo__1__skyrec = func(v_2 int, __skyDepth int) int { rt.RecGuard(__skyDepth); if (v_2 <= 0) { return 0 } else { return rt.AddInt(1, go__1__skyrec(rt.SubInt(v_2, 1), (__skyDepth + 1))) } }
\t\tgo__1 = func(__skyArg0 int) int { return go__1__skyrec(__skyArg0, 0) }
\t\t_ = go__1
\t\treturn go__1(v_0)
\t}
}

func Main_f(v_0 int) int { return func() int { var g__2 func(int) int; var g__2__skyrec func(int, int) int; g__2__skyrec = func(v_3 int, __skyDepth int) int { rt.RecGuard(__skyDepth); return g__2__skyrec(v_3, (__skyDepth + 1)) }; g__2 = func(__skyArg0 int) int { return g__2__skyrec(__skyArg0, 0) }; _ = g__2; return g__2(v_0) }() }
";
        let l = parse_ledger(&rule_entry("recursion-depth-guard")).unwrap();
        let mut used = vec![false];
        assert!(
            accepted("p", "sky-out/main.go", base, tree, &l, &mut used).is_ok(),
            "{:?}",
            accepted("p", "sky-out/main.go", base, tree, &l, &mut vec![false])
        );
        assert!(used[0]);
        // Any other change next to the guard still fails.
        let other = tree.replace("(__skyDepth + 1)) + \")\"", "(__skyDepth + 1)) + \"]\"");
        let mut used = vec![false];
        assert!(accepted("p", "sky-out/main.go", base, &other, &l, &mut used).is_err());
        // A depth of 2 per call is not the guard's rewrite.
        let other = tree.replace("(__skyDepth + 1))", "(__skyDepth + 2))");
        let mut used = vec![false];
        assert!(accepted("p", "sky-out/main.go", base, &other, &l, &mut used).is_err());
        // The other rules do not accept the guard.
        let ci = parse_ledger(&rule_entry("checked-int-ops")).unwrap();
        let mut used = vec![false];
        assert!(accepted("p", "sky-out/main.go", base, tree, &ci, &mut used).is_err());
    }

    #[test]
    fn the_error_redact_rule_reads_back_the_redaction_and_the_wire_hash() {
        let u = |s: &str| undo_spa_error_redact(s);
        assert_eq!(
            u(r#"        |> SpaCodec_.field "a0" .a0 (SpaCodec_.result (SpaCodec_.map (\spaErr_ -> spaErr_) SpaError_.redactForClient SpaCodec_.error) SpaCodec_.int)"#)
                .as_deref(),
            Some(r#"        |> SpaCodec_.field "a0" .a0 (SpaCodec_.result SpaCodec_.error SpaCodec_.int)"#)
        );
        assert_eq!(
            u("SpaTask_.succeed (forbidden (SpaError_.toString (SpaError_.redactForClient ge)))")
                .as_deref(),
            Some("SpaTask_.succeed (forbidden (SpaError_.toString ge))")
        );
        let go = "x := Std_Codec_result(Std_Codec_map_(func(_e0 any) any { v_0 := /* generic erase */ rt.Coerce[Sky_Core_Error_Error](_e0); _ = v_0; return v_0 }, func(_e1 any) any { return Sky_Core_Error_redactForClient(/* generic erase */ rt.Coerce[Sky_Core_Error_Error](_e1)) }, Std_Codec_error_()), Std_Codec_int_())";
        assert_eq!(
            u(go).as_deref(),
            Some("x := Std_Codec_result(Std_Codec_error_(), Std_Codec_int_())")
        );
        // The binders after the redaction move by two; only that is accepted.
        let shifted = format!("{go} + f(func(_p2 any) any {{ return _p2 }})");
        assert!(rule_accepts(
            "spa-error-redact",
            "x := Std_Codec_result(Std_Codec_error_(), Std_Codec_int_()) + f(func(_p0 any) any { return _p0 })",
            &shifted
        ));
        assert!(!rule_accepts(
            "spa-error-redact",
            "x := Std_Codec_result(Std_Codec_error_(), Std_Codec_int_()) + g(func(_p0 any) any { return _p0 })",
            &shifted
        ));
        // A map with another function, a redaction elsewhere, or no change.
        for bad in [
            "x := Std_Codec_map_(func(_e0 any) any { return f(_e0) }, func(_e1 any) any { return Sky_Core_Error_redactForClient(/* generic erase */ rt.Coerce[Sky_Core_Error_Error](_e1)) }, Std_Codec_error_())",
            "y := Sky_Core_Error_redactForClient(e)",
            "z := SpaError_.redactForClient e",
            "x := Std_Codec_error_()",
        ] {
            assert_eq!(u(bad), None, "{bad}");
        }
        // The wire hash: only on a line that names the wire, only 16 hex digits.
        assert!(same_but_wire_hash(
            r#"wire = "5aaee2c1ca887a5f""#,
            r#"wire = "c96be0590c2250f3""#
        ));
        assert!(same_but_wire_hash(
            r#"rt.Spa_setWireHash(any("5aaee2c1ca887a5f"))"#,
            r#"rt.Spa_setWireHash(any("c96be0590c2250f3"))"#
        ));
        assert!(!same_but_wire_hash(
            r#"x = "5aaee2c1ca887a5f""#,
            r#"x = "c96be0590c2250f3""#
        ));
        assert!(!same_but_wire_hash(
            r#"wire = "5aaee2c1ca887a5f" a"#,
            r#"wire = "c96be0590c2250f3" b"#
        ));
        assert!(!same_but_wire_hash(
            r#"wire = "5aaee2c1""#,
            r#"wire = "c96be059""#
        ));
    }

    #[test]
    fn the_error_redact_rule_adds_only_its_declarations() {
        let l = parse_ledger(&rule_entry("spa-error-redact")).unwrap();
        let base = "import A\nfunc Main_a() int {\n\treturn 1\n}\n\nx := Std_Codec_error_()\n";
        let tree = "import A\nimport Sky.Core.Error as SpaError_\nfunc Main_a() int {\n\treturn 1\n}\n\nfunc Sky_Core_Error_redactForClient(v_0 E) E {\n\treturn v_0\n}\n\nfunc Std_Codec_map_(a any) any {\n\treturn a\n}\n\nx := Std_Codec_map_(func(_e0 any) any { v_0 := /* generic erase */ rt.Coerce[Sky_Core_Error_Error](_e0); _ = v_0; return v_0 }, func(_e1 any) any { return Sky_Core_Error_redactForClient(/* generic erase */ rt.Coerce[Sky_Core_Error_Error](_e1)) }, Std_Codec_error_())\n";
        let mut used = vec![false];
        assert!(accepted("p", "main.go", base, tree, &l, &mut used).is_ok());
        assert!(used[0]);
        // Any other added function is not accepted.
        let other = tree.replace("func Std_Codec_map_(", "func Main_extra(");
        let mut used = vec![false];
        assert!(accepted("p", "main.go", base, &other, &l, &mut used).is_err());
        // Without the rule entry nothing is stripped.
        let none = parse_ledger(&rule_entry("checked-int-ops")).unwrap();
        let mut used = vec![false];
        assert!(accepted("p", "main.go", base, tree, &none, &mut used).is_err());
        // Two rules compose on one line.
        let both = format!(
            "{}{}",
            rule_entry("spa-error-redact"),
            rule_entry("spa-rpc-route-limit")
        );
        let l2 = parse_ledger(&both).unwrap();
        let mut used = vec![false, false];
        assert!(accepted(
            "p",
            "Main.sky",
            "a\n        , SpaServer_.rpc \"POST /_rpc/A\" (g (SpaError_.toString ge))\n",
            "a\n        , SpaServer_.rpc \"POST /_rpc/A\" (g (SpaError_.toString (SpaError_.redactForClient ge))) |> SpaServer_.withMaxBody 3000000\n",
            &l2,
            &mut used
        )
        .is_ok());
        assert_eq!(used, vec![true, true]);
    }

    #[test]
    fn the_checked_in_ledger_parses_and_names_the_base() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let text = std::fs::read_to_string(root.join(LEDGER)).unwrap();
        let l = parse_ledger(&text).unwrap();
        for e in &l {
            assert_eq!(e.base_tag, BASE_TAG, "{LEDGER}:{}", e.line);
        }
    }
}
