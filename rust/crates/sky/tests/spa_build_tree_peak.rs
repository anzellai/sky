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
//! The build runs its legs in order (`SKY_BUILD_SERIAL=1`). Without it the
//! leg plan (`sky/src/leg_plan.rs`) runs them beside each other when the
//! available memory holds both legs' estimates, and the tree then holds both
//! legs' `main` compiles at once: what this test bounds would depend on the
//! runner's memory, not on the compiler. v0.32.5 shrank the frontend leg's
//! generated source from 6.0 MB to 2.0 MB at N = 1400, its estimate fell from
//! 9.8 GB to 3.6 GB, and on the 16 GB release runner the plan went from
//! serial to parallel: the wasm `main` compile (2280 MB) and the backend's
//! (1622 MB) overlapped, a tree peak of 3904 MB, while every process was
//! smaller than in v0.32.4. The parallel choice is bounded by the plan's
//! own estimate against the available memory (its unit tests); the serial
//! peak is what a machine short of memory, the runner of #350, sees, so it
//! is the one this test bounds. The test asserts the plan line says serial.
//!
//! Heavy (a cold build of a large app, minutes and several GB), so it is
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

/// The bound on the sampled process-tree peak: the measured 2556 MB (v0.32.5,
/// legs in order, a cold Go cache, this Mac) plus 15%, so a regression of
/// 20% fails. A change that lowers the peak lowers this bound in the same
/// commit. v0.32.4 had 3300 MB (2876 MB plus 15%).
const TREE_BUDGET_BYTES: u64 = 2940 << 20;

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

#[test]
#[ignore = "heavy: a cold large web:app build; runs alone in release.yml gate-build-memory"]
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
    let child = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&app)
        // The legs in order, whatever this machine's memory (module docs).
        .env("SKY_BUILD_SERIAL", "1")
        .env_remove("SKY_BUILD_PARALLEL")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("start sky build");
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
    assert!(
        out.status.success(),
        "sky build --target web:app of the {FIELDS}-field app failed:\n{log}"
    );
    // The leg plan the build printed: the legs ran in order.
    let plan = log
        .lines()
        .find(|l| l.starts_with("== building backend"))
        .unwrap_or("")
        .to_string();
    eprintln!("{plan}");
    assert!(
        plan.contains("serial (SKY_BUILD_SERIAL is set)"),
        "the legs of the {FIELDS}-field build did not run in order, so the tree peak \
         would measure the runner's memory, not the compiler. Plan line: {plan:?}"
    );
    let built = app.join(".skyapp/web-app/.split/backend/sky-out/app");
    assert!(built.is_file(), "no backend binary at {}", built.display());
    eprintln!(
        "process-tree peak {} MB over {samples} samples, wall {:.1} s ({FIELDS} fields and arms)",
        peak >> 20,
        wall.as_secs_f64()
    );
    for (rss, name) in &top {
        eprintln!("  largest: {:>6} MB  {name}", rss >> 20);
    }
    assert!(samples >= 4, "too few samples ({samples}) to see a peak");
    assert!(
        peak <= TREE_BUDGET_BYTES,
        "the process tree of `sky build --target web:app` peaked at {} MB (budget {} MB) on \
         the {FIELDS}-field synthetic Sky.Spa app (#350)",
        peak >> 20,
        TREE_BUDGET_BYTES >> 20
    );
    let _ = std::fs::remove_dir_all(&dir);
}
