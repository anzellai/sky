//! `xtask emit-diff` — the emitted Go of this tree's compiler is byte for
//! byte the emitted Go of a base compiler (#350, v0.32.5).
//!
//! ```text
//! cargo run --release -p xtask -- emit-diff [--base <sky>] [--only <label,...>] [--install]
//! ```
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
//! compilers. Both builds must also end with the same exit status, and the
//! tree's build must have emitted Go.
//!
//! **The base.** `--base <path>` or `SKY_EMIT_DIFF_BASE=<path>` names it.
//! Otherwise the gate fetches the release asset of [`BASE_TAG`] for this
//! platform from GitHub, checks it against the release's `checksums.txt` and
//! keeps it under `~/.cache/sky/emit-diff/<tag>/`. A release binary embeds its
//! own stdlib and runtime, so the base is valid ONLY while `sky-stdlib/` and
//! `runtime-go/` are unchanged since that tag: a change there shows as a diff
//! (in `sky-out/rt/` for the runtime), and the gate says so. Then build a base
//! from `main` (a worktree of `main` plus `scripts/build.sh`) and pass it with
//! `SKY_EMIT_DIFF_BASE`, or move [`BASE_TAG`] to a release that has the change.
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
}

pub fn run(args: &[String], root: &Path) -> i32 {
    let mut opts = Options::default();
    let mut install = false;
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
            "--install" => install = true,
            other => return usage(&format!("unknown argument `{other}`")),
        }
    }
    if install {
        return install_surfaces(root);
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
            "emit-diff: PASS, {} project(s) emit the same Go as the base",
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
    eprintln!("usage: xtask emit-diff [--base <sky>] [--only <label,...>] [--install]");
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
    let base = match base_binary(opts.base.clone()) {
        Ok(p) => p,
        Err(e) => {
            rep.failures.push(format!("the base sky: {e}"));
            return rep;
        }
    };
    rep.lines.push(format!(
        "emit-diff: base {} ({}), tree {}",
        base.display(),
        version_of(&base),
        head.display()
    ));
    let scratch = std::env::temp_dir().join(format!("sky-emit-diff-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    if let Err(e) = std::fs::create_dir_all(&scratch) {
        rep.failures
            .push(format!("scratch {}: {e}", scratch.display()));
        return rep;
    }

    let (projects, mut problems) = projects(root, &scratch);
    rep.failures.append(&mut problems);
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
    for p in projects {
        if failing >= STOP_AFTER_FAILING {
            rep.lines.push(format!(
                "stopped after {STOP_AFTER_FAILING} projects that differ from the base"
            ));
            break;
        }
        if !opts.only.is_empty() && !opts.only.iter().any(|o| p.label.contains(o.as_str())) {
            continue;
        }
        let build_dir = match p.sub {
            Some(s) => p.source.join(s),
            None => p.source.clone(),
        };
        if let Some(fix) = missing_surface(&build_dir, root) {
            if skip {
                rep.lines.push(format!(
                    "UNMEASURED {}: no FFI surface, SKY_LIVE_TESTS=skip ({fix})",
                    p.label
                ));
            } else {
                rep.failures.push(format!(
                    "{}: declares a dependency and has no generated FFI surface; run \
                     {fix} (or `xtask emit-diff --install`). A project that cannot be \
                     built is not a pass.",
                    p.label
                ));
            }
            continue;
        }
        let started = Instant::now();
        match compare(&p, &base, &head, &scratch) {
            Ok(files) => {
                rep.assertions += 1;
                rep.lines.push(format!(
                    "ok {}: {files} file(s) identical ({:.0} s)",
                    p.label,
                    started.elapsed().as_secs_f64()
                ));
            }
            Err(e) => {
                rep.assertions += 1;
                failing += 1;
                rep.failures.push(format!("{}: {e}", p.label));
            }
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
        });
    }
    for (n, entries) in MANUAL_SPLIT {
        for (sub, _) in *entries {
            out.push(Project {
                label: format!("examples/{n}/{sub}"),
                source: examples.join(n),
                sub: Some(sub),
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
        match bench_app::write(params, &dir) {
            Ok(_) => out.push(Project {
                label: format!("bench-spa-{n}"),
                source: dir,
                sub: None,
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
/// compare. `Ok(files compared)` when every file is identical.
fn compare(p: &Project, base: &Path, head: &Path, scratch: &Path) -> Result<usize, String> {
    let work = scratch.join("work").join(p.label.replace('/', "__"));
    let run = |sky: &Path| -> Result<(Option<i32>, BTreeMap<String, Vec<u8>>, String), String> {
        let _ = std::fs::remove_dir_all(&work);
        copy_tree(&p.source, &work).map_err(|e| format!("copy: {e}"))?;
        let dir = match p.sub {
            Some(s) => work.join(s),
            None => work.clone(),
        };
        let (code, log) = build(sky, &dir, &scratch.join("build.log"))?;
        Ok((code, collect(&work)?, log))
    };
    let (base_code, base_files, base_log) = run(base)?;
    let (head_code, head_files, head_log) = run(head)?;
    let _ = std::fs::remove_dir_all(&work);
    if base_code != head_code {
        return Err(format!(
            "the base build exited {base_code:?}, the tree's build {head_code:?}\n\
             --- base log tail ---\n{}\n--- tree log tail ---\n{}",
            tail(&base_log),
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
    for (k, v) in &base_files {
        match head_files.get(k) {
            None => diffs.push(format!("only the base wrote {k}")),
            Some(h) if h != v => diffs.push(format!("{k} differs{}", first_difference(v, h))),
            _ => {}
        }
    }
    for k in head_files.keys().filter(|k| !base_files.contains_key(*k)) {
        diffs.push(format!("only the tree wrote {k}"));
    }
    if diffs.is_empty() {
        return Ok(head_files.len());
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
            "\n  A file under rt/ differs: the runtime changed since the base. The base is \
             valid only while sky-stdlib/ and runtime-go/ are unchanged; build a base from \
             main and pass it with SKY_EMIT_DIFF_BASE.",
        );
    }
    Err(msg)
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
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("run {}: {e}", sky.display()))?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if started.elapsed() > BUILD_BOUND => {
                #[cfg(unix)]
                {
                    let _ = nix::sys::signal::killpg(
                        nix::unistd::Pid::from_raw(child.id() as i32),
                        nix::sys::signal::Signal::SIGKILL,
                    );
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "`sky build` in {} ran past {} s",
                    dir.display(),
                    BUILD_BOUND.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(format!("wait: {e}")),
        }
    };
    let text = std::fs::read_to_string(log).unwrap_or_default();
    Ok((status.code(), text))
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

/// The base compiler: `explicit`, else `SKY_EMIT_DIFF_BASE`, else the
/// [`BASE_TAG`] release asset for this platform (fetched once, checked
/// against the release's checksums).
fn base_binary(explicit: Option<PathBuf>) -> Result<PathBuf, String> {
    let named = explicit.or_else(|| std::env::var_os("SKY_EMIT_DIFF_BASE").map(PathBuf::from));
    if let Some(p) = named {
        return if p.is_file() {
            Ok(p)
        } else {
            Err(format!("{} is not a file", p.display()))
        };
    }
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
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .ok_or("neither XDG_CACHE_HOME nor HOME is set")?
        .join("sky/emit-diff")
        .join(BASE_TAG);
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
    use super::*;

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
}
