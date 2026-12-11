//! The whole process tree of a large `sky build --target web:app` stays within
//! 15% of its measured peak (#350).
//!
//! A large production Sky.Spa app's release build peaked near 5 GB on a
//! 7 GB CI runner and was killed. The peak is not one process: the parent
//! `sky` checks and splits the app, two legs each run a Sky front end and a
//! `go build`, and Go runs its compiles under them. This test builds the
//! synthetic large Sky.Spa app (`xtask bench-gen --spa`, [`FIELDS`] Model
//! fields and as many `Msg` arms) for `--target web:app` and samples, every
//! 250 ms, the resident memory of every process under the `sky` it started
//! (`ps`: pid, parent pid, RSS), and bounds the largest sum seen. It prints
//! the largest processes too, so a failure names the one that grew.
//!
//! The app is built twice, each time freshly written and with its own cold Go
//! cache, so neither build reuses the other's work:
//!
//! 1. The legs in order (`SKY_BUILD_SERIAL=1`): the peak a machine short of
//!    memory, the runner of #350, sees. The test asserts the plan line says
//!    serial and bounds the peak by [`TREE_BUDGET_BYTES`].
//! 2. The default plan, the build users get. The leg plan
//!    (`sky/src/leg_plan.rs`) runs the legs beside each other when the
//!    available memory holds both legs' estimates plus a reserve, and the tree
//!    then holds both legs' `main` compiles at once. v0.32.5 shrank the
//!    frontend leg's generated source from 6.0 MB to 2.0 MB at N = 1400, its
//!    estimate fell from 9.8 GB to 3.6 GB, and on the 16 GB release runner the
//!    plan went from serial to parallel: the wasm `main` compile (2280 MB) and
//!    the backend's (1622 MB) overlapped, a tree peak of 3904 MB. The test
//!    asserts the peak is at most the plan's own estimate of both legs (the
//!    figures its plan line prints, without the reserve), so a parallel build
//!    cannot overrun the memory the plan believed it had, and at most
//!    [`PARALLEL_TREE_BUDGET_BYTES`]. On a machine without the memory for both
//!    legs the default plan is serial, and the same two bounds hold.
//!
//! The Go leg is bounded on its own as well (#373). For a large app the Go
//! compile of the generated `main` package, not a `sky` process, sets the
//! peak. The build with the legs in order runs `go build` under a
//! `-toolexec` wrapper (passed in `GOFLAGS`, which `sky` keeps) that records
//! the maximum RSS of every `compile` from its `wait4` resource usage, the
//! method of `docs/perf/runs/build-memory-20261211`. The test bounds the
//! largest `main` compile of either leg by [`GO_MAIN_COMPILE_BUDGET_BYTES`].
//!
//! Heavy (two cold builds of a large app, minutes and several GB), so it is
//! `#[ignore]`d and runs alone in the release workflow's `gate-build-memory`
//! job on ubuntu-latest. The `--ignored` sweeps of the sky crate skip it by
//! name (`--skip spa_build_tree_peak`), so it never shares a runner with
//! other heavy builds. The measured figures are in
//! `docs/perf/runs/build-memory-20261129/`.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[path = "../../xtask/src/bench_app.rs"]
#[allow(dead_code)]
mod bench_app;

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

const SKY: &str = env!("CARGO_BIN_EXE_sky");

/// Model fields and `Msg` arms of the synthetic app (16 modules). The large
/// production app of #350 has about 330 Model fields, but far more code per
/// arm, and peaked at 3.6 GB, its leg `sky` at 3.5 GB. The v0.32.4 generator
/// is heavier per field (an `Org` field four records deep, audit arms over
/// the whole model): at 1400 the tree peaked at 2876 MB and each leg `sky`
/// at 2.2 to 2.7 GB (`docs/perf/runs/build-memory-20261129`). v0.32.5,
/// legs in order, a cold Go cache: 2556 MB, set by the wasm `main` compile
/// (2473 MB), each leg `sky` under 0.6 GB.
const FIELDS: usize = 1400;

/// The bound on the process-tree peak with the legs in order: the 2986 MB the
/// release runner measured on go1.27.4 (release run 48067334465) plus 15%, so a
/// regression of 20% fails. A change that lowers the peak lowers this bound in
/// the same commit. Go 1.27.4 needs about 16% more than go1.26.11 for the wasm
/// `main` compile, with the same `sky` legs (`docs/perf/runs/build-memory-20261208`).
/// v0.32.5 had 2940 MB (2556 MB on go1.26 plus 15%), v0.32.4 3300 MB.
const TREE_BUDGET_BYTES: u64 = 3434 << 20;

/// The bound on the process-tree peak of the default plan: the 3904 MB the
/// release runner measured with the legs beside each other (ubuntu-latest,
/// 16 GB, release run 46975970320: the wasm `main` compile, 2280 MB, beside
/// the backend's, 1622 MB) plus 15%, the margin of [`TREE_BUDGET_BYTES`].
/// It is the higher of the two parallel figures: the same build forced
/// parallel on a developer workstation peaked at 3075 MB (its two `main` compiles
/// overlapped less). A machine that builds in order stays near
/// [`TREE_BUDGET_BYTES`]. The plan's own estimate is the other bound, and
/// it is far above both (7987 MB on that workstation). On go1.27.4 the
/// release runner measured 3663 MB with the legs beside each other (release
/// run 48086826587), under the go1.26 figure, so the bound stays
/// (`docs/perf/runs/build-memory-20261208`).
const PARALLEL_TREE_BUDGET_BYTES: u64 = 4490 << 20;

/// The bound on the largest Go `compile` of the `main` package, either leg,
/// with the legs in order (#373): the 2918 MB `compile` the release runner
/// recorded as the build's largest process (ubuntu, 16 GB, go1.27.4, release
/// run 48067334465, `docs/perf/runs/build-memory-20261208`) plus 15%, the
/// margin of [`TREE_BUDGET_BYTES`]. A change that lowers the Go leg lowers
/// this bound in the same commit.
const GO_MAIN_COMPILE_BUDGET_BYTES: u64 = 3356 << 20;

/// The `-toolexec` wrapper: runs the Go tool, then appends
/// `<tool> <package> <max RSS bytes>` for every `compile` and `link` to the
/// file `SKY_TEXEC_LOG` names. Go, so it needs nothing the test does not
/// already need (`/usr/bin/time` differs between macOS and Linux).
const TOOLEXEC_GO: &str = r#"package main

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"syscall"
)

func main() {
	tool, args := os.Args[1], os.Args[2:]
	cmd := exec.Command(tool, args...)
	cmd.Stdin, cmd.Stdout, cmd.Stderr = os.Stdin, os.Stdout, os.Stderr
	err := cmd.Run()
	name := filepath.Base(tool)
	if (name == "compile" || name == "link") && cmd.ProcessState != nil {
		pkg := ""
		for i := 0; i+1 < len(args); i++ {
			if args[i] == "-p" {
				pkg = args[i+1]
			}
		}
		if ru, ok := cmd.ProcessState.SysUsage().(*syscall.Rusage); ok {
			rss := int64(ru.Maxrss)
			if runtime.GOOS != "darwin" {
				rss *= 1024 // Linux reports kilobytes, macOS bytes.
			}
			f, e := os.OpenFile(os.Getenv("SKY_TEXEC_LOG"), os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o644)
			if e == nil {
				fmt.Fprintf(f, "%s %s %d\n", name, pkg, rss)
				f.Close()
			}
		}
	}
	if err != nil {
		if ee, ok := err.(*exec.ExitError); ok {
			os.Exit(ee.ExitCode())
		}
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
"#;

/// Build the `-toolexec` wrapper into `dir/texec/texec` for the host.
fn build_toolexec(dir: &std::path::Path) -> PathBuf {
    let src = dir.join("texec");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("main.go"), TOOLEXEC_GO).unwrap();
    std::fs::write(src.join("go.mod"), "module skytexec\n\ngo 1.22\n").unwrap();
    let bin = src.join("texec");
    let out = Command::new("go")
        .args(["build", "-o"])
        .arg(&bin)
        .arg(".")
        .current_dir(&src)
        .env("GOCACHE", dir.join("gocache-texec"))
        .env_remove("GOFLAGS")
        .env_remove("GOOS")
        .env_remove("GOARCH")
        .output()
        .expect("run go build for the toolexec wrapper");
    assert!(
        out.status.success(),
        "could not build the toolexec wrapper:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    bin
}

/// The max RSS of every `compile` of package `main` in a wrapper log.
fn main_compile_peaks(log: &str) -> Vec<u64> {
    log.lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            (f.next()? == "compile" && f.next()? == "main")
                .then(|| f.next()?.parse().ok())
                .flatten()
        })
        .collect()
}

#[test]
fn the_wrapper_log_yields_the_main_compiles() {
    let log = "compile sky-app/rt 648000000\ncompile main 2900000000\n\
               link main 900000000\ncompile main 2300000000\ncompile  \n";
    assert_eq!(main_compile_peaks(log), vec![2_900_000_000, 2_300_000_000]);
}

fn have_go() -> bool {
    Command::new("go")
        .arg("version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// One process: parent pid, RSS bytes, command name.
type Proc = (u32, u64, String);

/// `pid -> (parent pid, RSS bytes, command name)` of every process.
fn processes() -> BTreeMap<u32, Proc> {
    let out = match Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,rss=,comm="])
        .output()
    {
        Ok(o) => o,
        Err(_) => return BTreeMap::new(),
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let pid = f.next()?.parse().ok()?;
            let ppid = f.next()?.parse().ok()?;
            let rss_kb: u64 = f.next()?.parse().ok()?;
            let comm = f.collect::<Vec<_>>().join(" ");
            let name = comm.rsplit('/').next().unwrap_or("").to_string();
            Some((pid, (ppid, rss_kb * 1024, name)))
        })
        .collect()
}

/// `root` and every process under it.
fn tree(procs: &BTreeMap<u32, Proc>, root: u32) -> Vec<(u32, u64, String)> {
    procs
        .iter()
        .filter(|(pid, _)| {
            let mut p = **pid;
            for _ in 0..64 {
                if p == root {
                    return true;
                }
                match procs.get(&p) {
                    Some((pp, _, _)) if *pp != p && *pp > 1 => p = *pp,
                    _ => return false,
                }
            }
            false
        })
        .map(|(pid, (_, rss, name))| (*pid, *rss, name.clone()))
        .collect()
}

/// One measured `sky build --target web:app` of a freshly written app.
struct Measured {
    peak: u64,
    samples: usize,
    /// The largest RSS each process reached, largest first: `(bytes, name)`.
    top: Vec<(u64, String)>,
    wall: Duration,
    /// The `== building backend ... ==` line: the leg plan the build chose.
    plan: String,
}

/// Write the synthetic app into `dir/app` and build it with its own cold Go
/// cache (`dir/gocache`), sampling the RSS of the whole process tree every
/// 250 ms. `serial`: `SKY_BUILD_SERIAL=1`, else the default plan (neither
/// `SKY_BUILD_SERIAL` nor `SKY_BUILD_PARALLEL`, no `SKY_GO_BUILD_JOBS`).
/// Each build gets its own app and Go cache, so the second build of the test
/// compiles everything the first one did, and its plan reads no peak the
/// first one recorded.
/// `toolexec`: `(wrapper, log)`, run every Go tool under the `-toolexec`
/// wrapper, which appends each `compile` / `link` peak to `log`.
fn build_and_sample(
    dir: &std::path::Path,
    serial: bool,
    toolexec: Option<(&std::path::Path, &std::path::Path)>,
) -> Measured {
    let app = dir.join("app");
    bench_app::write(
        bench_app::Params {
            fields: FIELDS,
            arms: FIELDS,
            modules: 16,
            seed: 1,
            spa: true,
            distinct: false,
            point_free: false,
            tuple_results: false,
        },
        &app,
    )
    .unwrap();

    let started = Instant::now();
    let mut cmd = Command::new(SKY);
    cmd.args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&app)
        .env("GOCACHE", dir.join("gocache"))
        .env_remove("SKY_BUILD_SERIAL")
        .env_remove("SKY_BUILD_PARALLEL")
        .env_remove("SKY_GO_BUILD_JOBS")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if serial {
        // The legs in order, whatever this machine's memory (module docs).
        cmd.env("SKY_BUILD_SERIAL", "1");
    }
    if let Some((wrapper, log)) = toolexec {
        // `sky` keeps the user's GOFLAGS, so every `go build` of both legs
        // runs its tools under the wrapper.
        cmd.env("GOFLAGS", format!("-toolexec={}", wrapper.display()))
            .env("SKY_TEXEC_LOG", log);
    }
    let child = cmd.spawn().expect("start sky build");
    let root = child.id();
    let done = Arc::new(AtomicBool::new(false));
    let sampler = {
        let done = done.clone();
        std::thread::spawn(move || {
            let mut peak = 0u64;
            let mut samples = 0usize;
            // The largest RSS each process reached: `pid -> (bytes, name)`.
            let mut each: BTreeMap<u32, (u64, String)> = BTreeMap::new();
            while !done.load(Ordering::Relaxed) {
                let procs = tree(&processes(), root);
                peak = peak.max(procs.iter().map(|(_, rss, _)| *rss).sum());
                for (pid, rss, name) in procs {
                    let e = each.entry(pid).or_insert((0, name.clone()));
                    if rss > e.0 {
                        *e = (rss, name);
                    }
                }
                samples += 1;
                std::thread::sleep(Duration::from_millis(250));
            }
            let mut top: Vec<(u64, String)> = each.into_values().collect();
            top.sort_by(|a, b| b.0.cmp(&a.0));
            top.truncate(6);
            (peak, samples, top)
        })
    };
    let out = child.wait_with_output().expect("wait for sky build");
    done.store(true, Ordering::Relaxed);
    let (peak, samples, top) = sampler.join().unwrap();
    let wall = started.elapsed();
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let mode = if serial {
        "legs in order"
    } else {
        "default plan"
    };
    assert!(
        out.status.success(),
        "sky build --target web:app of the {FIELDS}-field app ({mode}) failed:\n{log}"
    );
    let built = app.join(".skyapp/web-app/.split/backend/sky-out/app");
    assert!(built.is_file(), "no backend binary at {}", built.display());
    let plan = log
        .lines()
        .find(|l| l.starts_with("== building backend"))
        .unwrap_or("")
        .to_string();
    let m = Measured {
        peak,
        samples,
        top,
        wall,
        plan,
    };
    eprintln!("[{mode}] {}", m.plan);
    eprintln!(
        "[{mode}] process-tree peak {} MB over {} samples, wall {:.1} s ({FIELDS} fields and arms)",
        m.peak >> 20,
        m.samples,
        m.wall.as_secs_f64()
    );
    for (rss, name) in &m.top {
        eprintln!("  largest: {:>6} MB  {name}", rss >> 20);
    }
    assert!(
        m.samples >= 4,
        "too few samples ({}) to see a peak",
        m.samples
    );
    m
}

/// The leg plan's own estimate of what the two legs hold at once: the sum of
/// the four figures of its `backend ~F + G Go, frontend ~F + G Go` (each leg's
/// `sky` process and its largest Go process, `leg_plan::LegNeed::total`),
/// without the reserve it keeps for the rest of the machine. The plan prints
/// each figure in GB to one decimal, so each is taken at the top of its
/// rounding interval (+0.05 GB): the assertion never fails on rounding.
/// `None` when the line carries no estimate (a forced plan).
fn plan_estimate(plan: &str) -> Option<u64> {
    fn gb(s: &str) -> Option<(f64, &str)> {
        let s = s.trim_start();
        let end = s.find(" GB")?;
        Some((s[..end].parse().ok()?, &s[end + 3..]))
    }
    let rest = &plan[plan.find("backend ~")? + "backend ~".len()..];
    let (bf, rest) = gb(rest)?;
    let (bg, rest) = gb(rest.strip_prefix(" +")?)?;
    let rest = &rest[rest.find("frontend ~")? + "frontend ~".len()..];
    let (ff, rest) = gb(rest)?;
    let (fg, _) = gb(rest.strip_prefix(" +")?)?;
    let total = [bf, bg, ff, fg].iter().map(|x| x + 0.05).sum::<f64>();
    Some((total * (1u64 << 30) as f64) as u64)
}

#[test]
fn the_plan_estimate_reads_the_plan_line() {
    let line = "== building backend (native) + frontend (--target web:app): parallel (12.3 GB \
                available >= backend ~1.0 GB + 3.0 GB Go, frontend ~0.9 GB + 2.7 GB Go \
                (estimated from sources) + 1.0 GB reserve) — the SSR backend links the \
                frontend's wasm name when the frontend is built ==";
    let got = plan_estimate(line).expect("an estimate");
    let want = (7.8 * (1u64 << 30) as f64) as u64;
    assert!(got.abs_diff(want) < 1 << 20, "{got} vs {want}");
    assert_eq!(
        plan_estimate(
            "== building backend (native) + frontend: serial (SKY_BUILD_SERIAL is set) =="
        ),
        None
    );
}

#[test]
#[ignore = "heavy: two cold large web:app builds; runs alone in release.yml gate-build-memory"]
fn spa_build_tree_peak_stays_under_budget() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "sky-spa-tree-peak-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));

    // 1. The legs in order: the peak a machine short of memory sees.
    // Its Go tools run under the `-toolexec` wrapper, which records the peak
    // of each leg's `main` compile (#373).
    std::fs::create_dir_all(&dir).unwrap();
    let wrapper = build_toolexec(&dir);
    let go_log = dir.join("go-tools.log");
    let serial = build_and_sample(&dir.join("serial"), true, Some((&wrapper, &go_log)));
    let mains = main_compile_peaks(&std::fs::read_to_string(&go_log).unwrap_or_default());
    eprintln!(
        "[legs in order] Go `main` compiles: {} MB (budget {} MB)",
        mains
            .iter()
            .map(|b| (b >> 20).to_string())
            .collect::<Vec<_>>()
            .join(" MB, "),
        GO_MAIN_COMPILE_BUDGET_BYTES >> 20
    );
    assert!(
        mains.len() >= 2,
        "the toolexec wrapper recorded {} `main` compiles, not one per leg, so the Go leg \
         was not measured (log {})",
        mains.len(),
        go_log.display()
    );
    let go_main = mains.iter().copied().max().unwrap_or(0);
    assert!(
        go_main <= GO_MAIN_COMPILE_BUDGET_BYTES,
        "the Go compile of the generated `main` package peaked at {} MB (budget {} MB) on \
         the {FIELDS}-field synthetic Sky.Spa app (#373)",
        go_main >> 20,
        GO_MAIN_COMPILE_BUDGET_BYTES >> 20
    );
    assert!(
        serial.plan.contains("serial (SKY_BUILD_SERIAL is set)"),
        "the legs of the {FIELDS}-field build did not run in order, so the tree peak \
         would measure the runner's memory, not the compiler. Plan line: {:?}",
        serial.plan
    );
    assert!(
        serial.peak <= TREE_BUDGET_BYTES,
        "the process tree of `sky build --target web:app` (legs in order) peaked at {} MB \
         (budget {} MB) on the {FIELDS}-field synthetic Sky.Spa app (#350)",
        serial.peak >> 20,
        TREE_BUDGET_BYTES >> 20
    );
    let _ = std::fs::remove_dir_all(dir.join("serial"));

    // 2. The default plan, the build users get: on a machine with the memory
    // for both legs (the 16 GB runner) they run beside each other. The tree
    // must stay within what the plan believed the legs need, so a parallel
    // build cannot overrun the memory it decided it had, and within the
    // fixed budget.
    let default = build_and_sample(&dir.join("default"), false, None);
    let estimate = plan_estimate(&default.plan).unwrap_or_else(|| {
        panic!(
            "the default plan line carries no estimate: {:?}",
            default.plan
        )
    });
    let parallel = default.plan.contains(": parallel (");
    assert!(
        parallel || default.plan.contains(" available < "),
        "the default plan is neither parallel nor serial for lack of memory: {:?}",
        default.plan
    );
    eprintln!(
        "[default plan] {}: tree peak {} MB, the plan's estimate {} MB (both legs' sky and Go \
         peaks, no reserve), budget {} MB",
        if parallel {
            "parallel"
        } else {
            "serial (this machine lacks the memory for both legs)"
        },
        default.peak >> 20,
        estimate >> 20,
        PARALLEL_TREE_BUDGET_BYTES >> 20
    );
    assert!(
        default.peak <= estimate,
        "the default plan ({}) estimated {} MB for both legs, but the process tree peaked at \
         {} MB: the plan under-states what it runs (#350). Plan line: {:?}",
        if parallel { "parallel" } else { "serial" },
        estimate >> 20,
        default.peak >> 20,
        default.plan
    );
    assert!(
        default.peak <= PARALLEL_TREE_BUDGET_BYTES,
        "the process tree of `sky build --target web:app` (default plan) peaked at {} MB \
         (budget {} MB) on the {FIELDS}-field synthetic Sky.Spa app (#350)",
        default.peak >> 20,
        PARALLEL_TREE_BUDGET_BYTES >> 20
    );
    let _ = std::fs::remove_dir_all(&dir);
}
