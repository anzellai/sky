//! `xtask oracle` (v0.33.0 P16): a partial reference oracle for the pure core.
//!
//! The oracle is a small-step evaluator over the resolved HIR (`eval.rs`)
//! with a model of the pure kernels (`prims.rs`). For each program in its
//! subset it states the value of `checkValue : String`, or the classified
//! failure (NumericOverflow, DivisionByZero) the program must stop with. The
//! gate then builds the SAME module text with the real compiler, runs the
//! Go, and compares: the same string, or the same classified failure.
//!
//! The programs come from three sources (`docs/tooling/oracle.md`):
//!
//! * the well-typed generator (`welltyped_gate::Gen`), each program's `main`
//!   renamed `wtMain` and rendered to a `String` by a `checkValue` the oracle
//!   chooses from the value it computed (Int, String or Bool);
//! * the single-module behavioural cases of the combinatorial corpus
//!   (`corpus::all_cases`), whose generator also constructed the expected
//!   value: the oracle must agree with that too;
//! * the oracle's own fixtures (`fixtures.rs`), which pin the classified
//!   failures and the total Int operations.
//!
//! A program that leaves the subset (a Float that reaches a String, a kernel
//! that is not modelled, an FFI reference, a Task) is counted and named, and
//! is never compared. The gate takes a FIXED number of in-subset programs
//! from each source, so its assertion count is exact.

pub mod eval;
pub mod fixtures;
pub mod prims;

use eval::{Failure, Machine, Stop, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The release gate: in-subset programs from the well-typed generator.
pub const RELEASE_WELLTYPED: usize = 120;
/// The release gate: in-subset single-module corpus cases.
pub const RELEASE_CORPUS: usize = 150;
/// The nightly gate (`oracle-deep`).
pub const DEEP_WELLTYPED: usize = 3000;
pub const DEEP_CORPUS: usize = 450;

/// The falsifier switch (`harness/registry.rs`, `oracle.flip-add`). When
/// true, the gate rewrites the first checked Int `+` (`rt.AddInt(`) of the
/// emitted Go of fixture `add` into a `-` (`rt.SubInt(`) and rebuilds it, so
/// the compiled program computes 38 where the oracle says 42.
const FLIP_ADD_IN_EMITTED_GO: bool = false;

/// Modules per batched build. Every program of a batch is one module of one
/// Go build; a program the oracle expects to FAIL is built alone.
const BATCH: usize = 30;
const BUILD_BUDGET: Duration = Duration::from_secs(600);
const RUN_BUDGET: Duration = Duration::from_secs(120);

/// What the oracle says a program does.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    Value(String),
    Fails(Failure),
}

impl Verdict {
    fn show(&self) -> String {
        match self {
            Verdict::Value(s) => format!("{s:?}"),
            Verdict::Fails(f) => format!("fails with {}", f.label()),
        }
    }
}

/// One program in the subset, ready to build.
#[derive(Clone, Debug)]
pub struct Case {
    /// Where it came from: `welltyped#17`, `corpus:<id>`, `fixture:add`.
    pub id: String,
    /// The module name (`Oracle.C0007`) and its full source.
    pub module: String,
    pub source: String,
    pub oracle: Verdict,
    /// The corpus generator's own expectation, when it has one.
    pub expected: Option<String>,
    /// Build it alone even when its verdict is a value (the falsifier).
    pub alone: bool,
}

/// What the compiled Go did.
#[derive(Clone, Debug, PartialEq)]
pub enum Observed {
    Value(String),
    Fails(String),
    Crashed(String),
}

// ── The database ────────────────────────────────────────────────────────────

fn collect_sky(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut es: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    es.sort();
    for p in es {
        if p.is_dir() {
            collect_sky(&p, out);
        } else if p.extension().is_some_and(|x| x == "sky") {
            out.push(p);
        }
    }
}

/// A database holding the stdlib, to which the programs are added.
pub fn stdlib_db(root: &Path) -> hir::SourceDb {
    let mut files = Vec::new();
    collect_sky(&root.join("sky-stdlib"), &mut files);
    let mut db = hir::SourceDb::new();
    for f in files {
        let Ok(src) = std::fs::read_to_string(&f) else {
            continue;
        };
        let parse = syntax::parse(&src, base::FileId(0));
        let Some(name) = parse
            .tree()
            .module_header()
            .and_then(|h| h.name())
            .map(|n| n.text())
            .filter(|n| !n.is_empty())
        else {
            continue;
        };
        db.add_module(&name, parse);
    }
    db
}

fn add(db: &mut hir::SourceDb, module: &str, source: &str) {
    db.add_module(module, syntax::parse(source, base::FileId(0)));
}

/// The oracle's answer for `module.name`: a value, a classified failure, or
/// why the program is outside the subset.
pub fn evaluate(db: &hir::SourceDb, module: &str, name: &str) -> Result<Verdict, String> {
    let mut m = Machine::new(db);
    match m.eval_top(module, name) {
        Ok(Value::Str(s)) => Ok(Verdict::Value(s.to_string())),
        Ok(v) => Err(format!("{name} is a {}, not a String", v.kind())),
        Err(Stop::Fail(f, _)) => Ok(Verdict::Fails(f)),
        Err(Stop::Outside(why)) => Err(why),
    }
}

// ── The programs ────────────────────────────────────────────────────────────

fn module_name(i: usize) -> String {
    format!("Oracle.C{i:04}")
}

/// The in-subset programs: `n_wt` from the generator, `n_corpus` from the
/// corpus, and every fixture. `outside` collects why the others were left out.
pub fn cases(
    root: &Path,
    n_wt: usize,
    n_corpus: usize,
    outside: &mut Vec<(String, String)>,
) -> Result<(hir::SourceDb, Vec<Case>), String> {
    let mut db = stdlib_db(root);
    let mut out: Vec<Case> = Vec::new();
    let mut next = 0usize;

    // The oracle's own fixtures.
    for fx in fixtures::FIXTURES {
        let module = module_name(next);
        next += 1;
        let source = fixtures::module_source(&module, fx);
        add(&mut db, &module, &source);
        let oracle = evaluate(&db, &module, "checkValue")
            .map_err(|why| format!("fixture {} is outside the subset: {why}", fx.name))?;
        if oracle != fx.expect.verdict() {
            return Err(format!(
                "fixture {}: the oracle says {}, the fixture states {}",
                fx.name,
                oracle.show(),
                fx.expect.verdict().show()
            ));
        }
        out.push(Case {
            id: format!("fixture:{}", fx.name),
            module,
            source,
            oracle,
            expected: None,
            alone: fx.name == "add",
        });
    }

    // The well-typed generator.
    let mut wt = 0usize;
    let mut i = 0usize;
    while wt < n_wt {
        if i > n_wt * 20 + 1000 {
            return Err(format!(
                "only {wt} of {n_wt} generated programs fell in the subset after {i} tries"
            ));
        }
        let text =
            crate::welltyped_gate::Gen::new(crate::welltyped_gate::prog_seed(i)).gen_program();
        let id = format!("welltyped#{i}");
        i += 1;
        let Some(render) = welltyped_module(&mut db, &text, next) else {
            outside.push((id, "main is not at the end of the program".into()));
            continue;
        };
        let render = match render {
            Ok(r) => r,
            Err(why) => {
                outside.push((id, why));
                continue;
            }
        };
        let module = module_name(next);
        next += 1;
        let source = with_check(&text, &module, &render);
        add(&mut db, &module, &source);
        match evaluate(&db, &module, "checkValue") {
            Ok(v) => {
                out.push(Case {
                    id,
                    module,
                    source,
                    oracle: v,
                    expected: None,
                    alone: false,
                });
                wt += 1;
            }
            Err(why) => outside.push((id, why)),
        }
    }

    // The corpus: every single-module behavioural case is evaluated, and the
    // in-subset ones are taken round-robin over the strata, so a sample of
    // any size holds every stratum the subset reaches.
    let mut per: Vec<(&'static str, std::collections::VecDeque<Case>)> = Vec::new();
    for c in crate::corpus::all_cases() {
        let id = format!("corpus:{}", c.id);
        if c.mode != crate::corpus::gen::Mode::Behavioural || c.blocked.is_some() {
            continue;
        }
        let crate::corpus::gen::Expect::Accept { stdout } = &c.expect else {
            continue;
        };
        let Some(body) = &c.body else {
            outside.push((id, "a multi-module case".into()));
            continue;
        };
        let module = module_name(next);
        next += 1;
        let (batch_name, src) = crate::corpus::gen::batch_module(next, body);
        let source = src.replacen(
            &format!("module {batch_name} "),
            &format!("module {module} "),
            1,
        );
        add(&mut db, &module, &source);
        match evaluate(&db, &module, "checkValue") {
            Ok(v) => {
                let case = Case {
                    id,
                    module,
                    source,
                    oracle: v,
                    expected: Some(stdout.clone()),
                    alone: false,
                };
                match per.iter_mut().find(|(s, _)| *s == c.stratum) {
                    Some((_, q)) => q.push_back(case),
                    None => per.push((c.stratum, std::collections::VecDeque::from([case]))),
                }
            }
            Err(why) => outside.push((id, why)),
        }
    }
    let mut taken = 0usize;
    while taken < n_corpus {
        let mut any = false;
        for (_, q) in per.iter_mut() {
            if taken == n_corpus {
                break;
            }
            if let Some(c) = q.pop_front() {
                out.push(c);
                taken += 1;
                any = true;
            }
        }
        if !any {
            return Err(format!(
                "only {taken} of {n_corpus} corpus cases fall in the subset"
            ));
        }
    }
    Ok((db, out))
}

/// Rename the generated program's `main` to `wtMain`, add it as a probe
/// module, and choose the `checkValue` that renders its value.
fn welltyped_module(
    db: &mut hir::SourceDb,
    text: &str,
    n: usize,
) -> Option<Result<String, String>> {
    let cut = text.rfind("\nmain =\n")?;
    let body = format!(
        "{}\nwtMain =\n{}",
        &text[..cut],
        &text[cut + "\nmain =\n".len()..]
    );
    let probe = format!("Oracle.P{n:04}");
    let src = body.replacen(
        "module Main exposing (main)",
        &format!("module {probe} exposing (wtMain)"),
        1,
    );
    add(db, &probe, &src);
    let mut m = Machine::new(db);
    let render = match m.eval_top(&probe, "wtMain") {
        Ok(Value::Int(_)) => Ok("String.fromInt wtMain".to_string()),
        Ok(Value::Str(_)) => Ok("wtMain".to_string()),
        Ok(Value::Bool(_)) => Ok("if wtMain then \"True\" else \"False\"".to_string()),
        Ok(v) => Err(format!(
            "main is a {} (String.fromFloat is not modelled)",
            v.kind()
        )),
        // The probe cannot tell the type of a main that fails; the oracle's
        // own fixtures cover the classified failures.
        Err(Stop::Fail(..)) => Err("main fails before its type is known to the oracle".into()),
        Err(Stop::Outside(why)) => Err(why),
    };
    Some(render)
}

fn with_check(text: &str, module: &str, render: &str) -> String {
    let cut = text
        .rfind("\nmain =\n")
        .expect("checked by welltyped_module");
    let body = format!(
        "{}\nwtMain =\n{}",
        &text[..cut],
        &text[cut + "\nmain =\n".len()..]
    );
    let body = body.replacen(
        "module Main exposing (main)",
        &format!("module {module} exposing (checkValue)"),
        1,
    );
    format!(
        "{}\n\n\ncheckValue : String\ncheckValue =\n    {render}\n",
        body.trim_end()
    )
}

// ── Building and running ────────────────────────────────────────────────────

struct Out {
    ok: bool,
    stdout: String,
    merged: String,
}

fn run_bounded(cmd: &mut Command, budget: Duration) -> Result<Out, String> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|e| format!("spawn failed: {e}"))?;
    let pid = child.id();
    let mut so = child.stdout.take().expect("piped");
    let mut se = child.stderr.take().expect("piped");
    let h1 = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = so.read_to_string(&mut s);
        s
    });
    let h2 = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = se.read_to_string(&mut s);
        s
    });
    let deadline = Instant::now() + budget;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    #[cfg(unix)]
                    {
                        use nix::sys::signal::{killpg, Signal};
                        let _ = killpg(nix::unistd::Pid::from_raw(pid as i32), Signal::SIGKILL);
                    }
                    #[cfg(not(unix))]
                    let _ = pid;
                    break child.wait().map_err(|e| e.to_string())?;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    let stdout = h1.join().unwrap_or_default();
    let stderr = h2.join().unwrap_or_default();
    Ok(Out {
        ok: status.success() && !timed_out,
        merged: format!(
            "{stdout}{stderr}{}",
            if timed_out {
                "\n(killed at the budget)"
            } else {
                ""
            }
        ),
        stdout,
    })
}

fn tail(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(n)..].join(" | ")
}

fn marker(i: usize) -> String {
    format!("@@ORACLE {i}@@")
}

/// Write the project for `group` under `dir`: one module per case and a Main
/// that prints each `checkValue` after its marker.
fn write_project(dir: &Path, group: &[&Case]) -> Result<PathBuf, String> {
    let _ = std::fs::remove_dir_all(dir);
    let src = dir.join("src");
    for c in group {
        let p = src
            .join(c.module.split('.').collect::<PathBuf>())
            .with_extension("sky");
        std::fs::create_dir_all(p.parent().expect("module path")).map_err(|e| e.to_string())?;
        std::fs::write(&p, &c.source).map_err(|e| e.to_string())?;
    }
    let mut main =
        String::from("module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n");
    for c in group {
        main.push_str(&format!("import {}\n", c.module));
    }
    let parts: Vec<String> = group
        .iter()
        .enumerate()
        .map(|(i, c)| format!("\"{}\" ++ {}.checkValue", marker(i), c.module))
        .collect();
    main.push_str(&format!(
        "\n\nmain =\n    println\n        ({})\n",
        parts.join("\n            ++ ")
    ));
    let entry = src.join("Main.sky");
    std::fs::write(&entry, main).map_err(|e| e.to_string())?;
    Ok(entry)
}

/// The classified failure a run's output names, if any.
fn failure_class(merged: &str) -> Option<&'static str> {
    [
        "NumericOverflow",
        "DivisionByZero",
        "RecursionLimit",
        "JsonEncodeFailure",
    ]
    .into_iter()
    .find(|c| merged.contains(c))
}

/// Build and run `group` in `dir`. One observation per case, or the build's
/// error for all of them.
fn build_and_run(
    sky: &Path,
    dir: &Path,
    group: &[&Case],
    flip: bool,
) -> Result<Vec<Observed>, String> {
    let entry = write_project(dir, group)?;
    let b = run_bounded(
        Command::new(sky).arg("build").arg(&entry).current_dir(dir),
        BUILD_BUDGET,
    )?;
    if !b.ok {
        return Err(format!("sky build failed: {}", tail(&b.merged, 12)));
    }
    if flip {
        flip_add(dir)?;
    }
    let app = dir.join("sky-out").join("app");
    let r = run_bounded(Command::new(&app).current_dir(dir), RUN_BUDGET)?;
    if !r.ok {
        let obs = match failure_class(&r.merged) {
            Some(c) => Observed::Fails(c.to_string()),
            None => Observed::Crashed(tail(&r.merged, 8)),
        };
        return Ok(vec![obs; group.len()]);
    }
    let mut out = Vec::new();
    let s = r.stdout.strip_suffix('\n').unwrap_or(&r.stdout);
    for i in 0..group.len() {
        let m = marker(i);
        let Some(at) = s.find(&m) else {
            return Err(format!("the output has no {m}: {}", tail(&r.stdout, 4)));
        };
        let from = at + m.len();
        let to = if i + 1 < group.len() {
            match s[from..].find(&marker(i + 1)) {
                Some(k) => from + k,
                None => return Err(format!("the output has no {}", marker(i + 1))),
            }
        } else {
            s.len()
        };
        out.push(Observed::Value(s[from..to].to_string()));
    }
    Ok(out)
}

/// The falsifier: turn the first checked Int `+` of the emitted Go into a
/// `-`, and rebuild the binary from the patched Go.
fn flip_add(dir: &Path) -> Result<(), String> {
    let out = dir.join("sky-out");
    let mut files = Vec::new();
    for e in std::fs::read_dir(&out)
        .map_err(|e| e.to_string())?
        .flatten()
    {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "go") {
            files.push(p);
        }
    }
    files.sort();
    for f in files {
        let src = std::fs::read_to_string(&f).map_err(|e| e.to_string())?;
        if let Some(at) = src.find("rt.AddInt(") {
            let patched = format!(
                "{}rt.SubInt({}",
                &src[..at],
                &src[at + "rt.AddInt(".len()..]
            );
            std::fs::write(&f, patched).map_err(|e| e.to_string())?;
            let g = run_bounded(
                Command::new("go")
                    .args(["build", "-o", "app", "."])
                    .current_dir(&out),
                BUILD_BUDGET,
            )?;
            if !g.ok {
                return Err(format!(
                    "go build of the patched Go failed: {}",
                    tail(&g.merged, 8)
                ));
            }
            return Ok(());
        }
    }
    Err("the emitted Go has no rt.AddInt( to flip".into())
}

/// The result of comparing the oracle with the compiled Go.
pub struct Report {
    pub compared: usize,
    pub divergences: Vec<String>,
    pub outside: Vec<(String, String)>,
    pub builds: usize,
}

/// Compare every case: the oracle's verdict against the compiled Go (and a
/// corpus case's verdict against its generator's expectation).
pub fn differential(
    root: &Path,
    n_wt: usize,
    n_corpus: usize,
    scratch: &Path,
) -> Result<Report, String> {
    let sky = crate::corpus::runner::sky_binary(root)
        .ok_or("no sky binary (cd rust && cargo build --release -p sky): nothing was compared")?;
    let mut outside = Vec::new();
    let (_db, cases) = cases(root, n_wt, n_corpus, &mut outside)?;
    eprintln!(
        "oracle: {} program(s) in the subset ({} left out), compiler {}",
        cases.len(),
        outside.len(),
        sky.display()
    );

    // Groups: value cases batched, failing cases and the falsifier alone.
    let mut groups: Vec<(Vec<&Case>, bool)> = Vec::new();
    let mut batch: Vec<&Case> = Vec::new();
    for c in &cases {
        if c.alone || matches!(c.oracle, Verdict::Fails(_)) {
            groups.push((vec![c], c.alone && FLIP_ADD_IN_EMITTED_GO));
        } else {
            batch.push(c);
            if batch.len() == BATCH {
                groups.push((std::mem::take(&mut batch), false));
            }
        }
    }
    if !batch.is_empty() {
        groups.push((batch, false));
    }

    let _ = std::fs::remove_dir_all(scratch);
    std::fs::create_dir_all(scratch).map_err(|e| e.to_string())?;
    let next = AtomicUsize::new(0);
    let builds = AtomicUsize::new(0);
    let results: Mutex<Vec<(usize, Result<Vec<Observed>, String>)>> = Mutex::new(Vec::new());
    let workers = std::env::var("ORACLE_JOBS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(3);
    // The first group alone warms the Go build cache.
    let run_group = |g: usize| {
        let (group, flip) = &groups[g];
        let dir = scratch.join(format!("g{g:03}"));
        builds.fetch_add(1, Ordering::SeqCst);
        let mut r = build_and_run(&sky, &dir, group, *flip);
        // A batch that did not answer for each member: build each alone, so
        // the divergence names its program.
        if group.len() > 1
            && !matches!(&r, Ok(v) if v.iter().all(|o| matches!(o, Observed::Value(_))))
        {
            let mut each = Vec::new();
            for (k, c) in group.iter().enumerate() {
                builds.fetch_add(1, Ordering::SeqCst);
                let d = scratch.join(format!("g{g:03}-{k:02}"));
                match build_and_run(&sky, &d, &[*c], false) {
                    Ok(mut v) => each.push(v.remove(0)),
                    Err(e) => each.push(Observed::Crashed(e)),
                }
            }
            r = Ok(each);
        }
        results.lock().expect("results").push((g, r));
    };
    if !groups.is_empty() {
        run_group(0);
        next.store(1, Ordering::SeqCst);
    }
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let g = next.fetch_add(1, Ordering::SeqCst);
                if g >= groups.len() {
                    break;
                }
                run_group(g);
            });
        }
    });

    let mut divergences = Vec::new();
    let mut compared = 0usize;
    let mut results = results.into_inner().expect("results");
    results.sort_by_key(|(g, _)| *g);
    for (g, r) in results {
        let group = &groups[g].0;
        let obs = match r {
            Ok(o) => o,
            Err(e) => vec![Observed::Crashed(e); group.len()],
        };
        for (c, o) in group.iter().zip(obs) {
            compared += 1;
            let agree = match (&c.oracle, &o) {
                (Verdict::Value(a), Observed::Value(b)) => a == b,
                (Verdict::Fails(f), Observed::Fails(k)) => f.label() == k,
                _ => false,
            };
            if !agree {
                divergences.push(format!(
                    "{} ({}): oracle {}, compiled Go {:?}",
                    c.id,
                    c.module,
                    c.oracle.show(),
                    o
                ));
            }
            if let (Some(exp), Verdict::Value(v)) = (&c.expected, &c.oracle) {
                if exp != v {
                    divergences.push(format!(
                        "{}: oracle {v:?}, the corpus generator expects {exp:?}",
                        c.id
                    ));
                }
            }
        }
    }
    Ok(Report {
        compared,
        divergences,
        outside,
        builds: builds.into_inner(),
    })
}

/// Which corpus cases fall in the subset, per stratum, and why the others
/// do not.
fn corpus_scan(root: &Path, verbose: bool) -> i32 {
    let mut db = stdlib_db(root);
    let mut per: std::collections::BTreeMap<String, (usize, usize)> = Default::default();
    let mut why: std::collections::BTreeMap<String, usize> = Default::default();
    for (n, c) in crate::corpus::all_cases().into_iter().enumerate() {
        if c.mode != crate::corpus::gen::Mode::Behavioural || c.blocked.is_some() {
            continue;
        }
        let e = per.entry(c.stratum.to_string()).or_default();
        let Some(body) = &c.body else {
            e.1 += 1;
            *why.entry("a multi-module case".into()).or_default() += 1;
            continue;
        };
        let module = format!("Oracle.S{n:05}");
        let (batch_name, src) = crate::corpus::gen::batch_module(n, body);
        let source = src.replacen(
            &format!("module {batch_name} "),
            &format!("module {module} "),
            1,
        );
        add(&mut db, &module, &source);
        match evaluate(&db, &module, "checkValue") {
            Ok(_) => e.0 += 1,
            Err(w) => {
                e.1 += 1;
                if verbose {
                    println!("outside {} ({module}): {w}", c.id);
                }
                let w: String = w.chars().filter(|c| !c.is_ascii_digit()).collect();
                *why.entry(w).or_default() += 1;
            }
        }
    }
    for (s, (i, o)) in &per {
        println!("{s:<28} in {i:>4}  out {o:>4}");
    }
    for (w, n) in &why {
        println!("{n:>5}  {w}");
    }
    0
}

// ── The verb ────────────────────────────────────────────────────────────────

fn arg_usize(args: &[String], name: &str, default: usize) -> usize {
    args.iter()
        .find_map(|a| a.strip_prefix(&format!("--{name}=")))
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// `xtask oracle [--welltyped=N] [--corpus=N] [--outside] [--dump=DIR]`.
pub fn run(args: &[String], root: &Path) -> i32 {
    let n_wt = arg_usize(args, "welltyped", RELEASE_WELLTYPED);
    let n_corpus = arg_usize(args, "corpus", RELEASE_CORPUS);
    if args.iter().any(|a| a == "--corpus-scan") {
        return corpus_scan(root, args.iter().any(|a| a == "--verbose"));
    }
    if let Some(dir) = args.iter().find_map(|a| a.strip_prefix("--dump=")) {
        let mut outside = Vec::new();
        return match cases(root, n_wt, n_corpus, &mut outside) {
            Err(e) => {
                eprintln!("oracle: {e}");
                1
            }
            Ok((_, cs)) => {
                for c in &cs {
                    let p = Path::new(dir).join(format!("{}.sky", c.module));
                    let _ = std::fs::create_dir_all(dir);
                    let _ = std::fs::write(
                        &p,
                        format!("-- {}\n-- oracle: {}\n{}", c.id, c.oracle.show(), c.source),
                    );
                }
                for (id, why) in &outside {
                    println!("outside {id}: {why}");
                }
                println!(
                    "{} in the subset, {} outside, written to {dir}",
                    cs.len(),
                    outside.len()
                );
                0
            }
        };
    }
    let t = Instant::now();
    let scratch = std::env::temp_dir().join(format!("sky-oracle-{}", std::process::id()));
    let r = match differential(root, n_wt, n_corpus, &scratch) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("oracle: {e}");
            return 1;
        }
    };
    if args.iter().any(|a| a == "--outside") {
        for (id, why) in &r.outside {
            println!("outside {id}: {why}");
        }
    }
    for d in &r.divergences {
        println!("DIVERGENCE {d}");
    }
    println!(
        "oracle: {} compared in {} build(s), {} divergence(s), {} left out of the subset, {:.1}s",
        r.compared,
        r.builds,
        r.divergences.len(),
        r.outside.len(),
        t.elapsed().as_secs_f64()
    );
    let _ = std::fs::remove_dir_all(&scratch);
    i32::from(!r.divergences.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
    }

    /// The oracle's verdict on `checkValue = <check>` after `decls`.
    fn verdict(
        db: &mut hir::SourceDb,
        n: usize,
        decls: &str,
        check: &str,
    ) -> Result<Verdict, String> {
        let module = format!("Oracle.T{n:04}");
        let src = format!(
            "module {module} exposing (checkValue)\n\nimport Sky.Core.Prelude exposing (..)\n\n\n{decls}\n\n\ncheckValue : String\ncheckValue =\n    {check}\n"
        );
        add(db, &module, &src);
        evaluate(db, &module, "checkValue")
    }

    #[test]
    fn every_fixture_evaluates_to_its_stated_answer() {
        let mut outside = Vec::new();
        let (_, cs) = cases(&root(), 3, 3, &mut outside).expect("fixtures agree with the oracle");
        assert_eq!(cs.len(), fixtures::FIXTURES.len() + 6);
        assert!(cs.iter().any(|c| c.alone && c.id == "fixture:add"));
    }

    #[test]
    fn checked_int_and_total_division_follow_the_runtime() {
        let mut db = stdlib_db(&root());
        let v = |db: &mut hir::SourceDb, n, c| {
            verdict(db, n, "big : Int\nbig =\n    9223372036854775807", c)
        };
        assert_eq!(
            v(&mut db, 0, "String.fromInt (big + 1)"),
            Ok(Verdict::Fails(Failure::NumericOverflow))
        );
        assert_eq!(
            v(&mut db, 1, "String.fromInt (big - 1)"),
            Ok(Verdict::Value("9223372036854775806".into()))
        );
        assert_eq!(
            v(
                &mut db,
                2,
                "String.fromInt (5 // 0) ++ String.fromInt (5 % 0)"
            ),
            Ok(Verdict::Value("00".into()))
        );
        assert_eq!(
            v(&mut db, 3, "String.fromInt (modBy (0 - 3) 1)"),
            Ok(Verdict::Value("-2".into()))
        );
        assert_eq!(
            v(&mut db, 4, "if 1.0 / 0.0 > 0.0 then \"a\" else \"b\""),
            Ok(Verdict::Fails(Failure::DivisionByZero))
        );
    }

    #[test]
    fn lets_destructures_and_bind_lines_evaluate() {
        let mut db = stdlib_db(&root());
        assert_eq!(
            verdict(&mut db, 0, "", "let\n        ( a, b ) =\n            ( 1, \"x\" )\n    in\n    b ++ String.fromInt a"),
            Ok(Verdict::Value("x1".into()))
        );
        assert_eq!(
            verdict(
                &mut db,
                2,
                "inc : String -> Maybe Int\ninc s =\n    let\n        n <- String.toInt s\n    in\n    Just (n + 1)",
                "Maybe.withDefault \"none\" (Maybe.map String.fromInt (inc \" 41 \")) ++ Maybe.withDefault \"none\" (Maybe.map String.fromInt (inc \"4x\"))"
            ),
            Ok(Verdict::Value("42none".into()))
        );
    }

    #[test]
    fn what_the_oracle_does_not_model_is_outside_never_a_guess() {
        let mut db = stdlib_db(&root());
        for (n, check) in [
            "String.fromFloat 1.5",
            "String.toUpper \"stra\u{df}e\"",
            "Maybe.withDefault \"\" (Dict.get 1 (Dict.fromList [ ( 1, \"a\" ) ]))",
        ]
        .into_iter()
        .enumerate()
        {
            assert!(
                verdict(&mut db, n, "", check).is_err(),
                "{check} must be outside the subset"
            );
        }
    }

    #[test]
    fn the_falsifier_switch_is_off() {
        assert!(
            !FLIP_ADD_IN_EMITTED_GO,
            "the oracle gate must compare the real emitted Go"
        );
    }
}
