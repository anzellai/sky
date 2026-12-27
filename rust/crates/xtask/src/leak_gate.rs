//! `xtask leak-gate` — the memory and CPU leak gate (docs/tooling/leak-gate.md).
//!
//! Six small BUILT Sky apps under `tests/leak/`, one per server shape:
//!
//! | app            | shape                                   | one session does                                   |
//! |----------------|-----------------------------------------|----------------------------------------------------|
//! | `live`         | Sky.Live, a `Sub.every` ticker          | page, SSE open, 3 clicks, SSE drop, SSE resume     |
//! | `spa`          | Sky.Spa backend (`--target web:app`)    | first paint (new signed session), 3 RPCs           |
//! | `api`          | Sky.Http.Server JSON API                | 4 requests on new connections, one a 404           |
//! | `stream`       | WebSocket + SSE on Sky.Http.Server      | WS echo + clean close, WS abrupt drop, SSE drop    |
//! | `worker`       | a Task worker on a Std.Sync Queue       | 4 jobs, each a `Task.parallelN` fan-out            |
//! | `cache-pubsub` | Sky.Live, Std.Cache + `Cmd.publish`     | page, SSE open, 3 clicks that fan out to all, drop |
//!
//! Each app is built from a wiped slate, started with its environment
//! cleared, and driven through a warm-up round and then `rounds` measured
//! rounds of `sessions` sessions. After each round the gate waits for the
//! sessions to expire, asks the app's leak probe for a forced GC
//! (`/_sky/leak-probe`, runtime-go/rt/leak_probe.go, test-only: off unless
//! `SKY_LEAK_PROBE_TOKEN` is set, never in production, bearer protected), and
//! reads the open file descriptors from the OS. After the last round it
//! measures the process CPU time over an idle window, from the OS.
//!
//! Five assertions per app, so the count is exact and does not depend on the
//! profile:
//!
//! 1. every request of every round answered as expected;
//! 2. goroutines after every round are at most the baseline + [`GOROUTINE_TOLERANCE`];
//! 3. open fds after every round are at most the baseline + [`FD_TOLERANCE`];
//! 4. the live heap after the last round is at most the baseline + [`heap_slack`];
//! 5. idle CPU over the window is at most [`IDLE_CPU_MAX_FRACTION`] of one core.
//!
//! Before the warm-up round the gate fills the telemetry log and span rings
//! (fixed size) with the app's own requests. The baseline is taken after the
//! warm-up round, so the full rings and state that is created once and then
//! reused (the HTTP client's idle connection pool, the cache's bounded map,
//! the topic broker) are in it. What the heap slack still covers is named in
//! [`HEAP_SLACK_BYTES`] and [`heap_slack`].
//!
//! Profiles: `short` (the harness gate `leak-idle`, per commit), `release`
//! (the release workflow's `gate-leak`), `soak` (the nightly).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::harness::layer2::{self, Server};

/// Goroutines a round may leave above the baseline. Two cover a timer or a
/// connection goroutine that is still finishing when the probe runs.
pub const GOROUTINE_TOLERANCE: i64 = 3;
/// Open fds a round may leave above the baseline. A socket the client closed
/// a moment before the probe can still be open on the server side.
pub const FD_TOLERANCE: i64 = 3;
/// The live heap may grow by at most this much from the baseline to the last
/// round, after a forced GC.
///
/// The fixed-size buffers are full before the baseline, so they are not in
/// this slack: the gate fills the telemetry log ring (`telemetry.NewStore`,
/// 10,000 entries) and span ring (1,000 spans) with the app's own requests
/// first ([`fill_rings`]), then runs a warm-up round. What is left for the
/// slack is bounded and small: the per-route metric series (a fixed set of
/// routes per fixture), the Std.Cache LRU of `cache-pubsub` (64 entries), the
/// HTTP client's idle pool of `spa`, and allocator noise. Measured growth from
/// baseline to the last round of the `release` profile: 0.00 to 0.06 MiB.
/// A leak of one session's Model (a few KiB) per session exceeds it within
/// the `release` profile, and a leak of a goroutine per session is caught by
/// the goroutine assertion in the first round.
///
/// It is the floor of the slack. [`heap_slack`] scales it with the baseline.
pub const HEAP_SLACK_BYTES: i64 = 1 << 20;
/// The slack as a share of the baseline heap, in percent, for an app whose
/// baseline is large enough that 1 MiB is within its allocator noise.
pub const HEAP_SLACK_PERCENT: i64 = 3;

/// The live heap the last round may add to `base`: [`HEAP_SLACK_BYTES`]
/// (1 MiB) or [`HEAP_SLACK_PERCENT`] (3%) of the baseline, the larger.
///
/// The fixed 1 MiB was the measured noise of the small fixtures (0.00 to
/// 0.06 MiB of growth on the dev host) with a wide margin. The noise of a
/// GC'd heap is in proportion to the heap, so a larger baseline on a CI
/// runner (more GOMAXPROCS, larger per-P caches) needs a larger absolute
/// slack, and 3% gives it. It hides no leak the gate exists for: the six
/// fixtures' baselines are under 33 MiB, where the floor still applies, and a
/// per-session leak grows with every round's sessions, so the `release`
/// profile's rounds take it past 3% of any baseline.
pub fn heap_slack(base: i64) -> i64 {
    HEAP_SLACK_BYTES.max(base.max(0) / 100 * HEAP_SLACK_PERCENT)
}
/// Idle CPU time over the window, as a fraction of one core.
pub const IDLE_CPU_MAX_FRACTION: f64 = 0.02;
/// Assertions per app.
pub const ASSERTIONS_PER_APP: u64 = 5;
/// The Sky.Live session TTL the gate runs with, so a closed session expires
/// (and its reap, `cleanupIntervalFor`, runs) within a few seconds.
const LIVE_TTL: &str = "2s";
/// Wait after a round for the sessions to expire and be reaped:
/// TTL (2 s) + reap period (1 s) + margin.
const LIVE_SETTLE: Duration = Duration::from_millis(4500);
/// Wait after a round for connections to finish on the server side.
const PLAIN_SETTLE: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Short,
    Release,
    Soak,
}

impl Profile {
    pub fn parse(s: &str) -> Option<Profile> {
        match s {
            "short" => Some(Profile::Short),
            "release" => Some(Profile::Release),
            "soak" => Some(Profile::Soak),
            _ => None,
        }
    }
    fn rounds(self) -> usize {
        match self {
            Profile::Short => 3,
            Profile::Release => 8,
            Profile::Soak => 40,
        }
    }
    fn sessions(self) -> usize {
        match self {
            Profile::Short => 15,
            Profile::Release => 30,
            Profile::Soak => 50,
        }
    }
    fn idle_window(self) -> Duration {
        match self {
            Profile::Short => Duration::from_secs(10),
            Profile::Release => Duration::from_secs(20),
            Profile::Soak => Duration::from_secs(60),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Live,
    CachePubsub,
    Spa,
    Api,
    Stream,
    Worker,
}

struct App {
    name: &'static str,
    project: &'static str,
    kind: Kind,
}

/// The six apps, in run order. The project paths are literals so the harness
/// counts them as this gate's inputs.
const APPS: &[App] = &[
    App {
        name: "live",
        project: "tests/leak/live",
        kind: Kind::Live,
    },
    App {
        name: "spa",
        project: "tests/leak/spa",
        kind: Kind::Spa,
    },
    App {
        name: "api",
        project: "tests/leak/api",
        kind: Kind::Api,
    },
    App {
        name: "stream",
        project: "tests/leak/stream",
        kind: Kind::Stream,
    },
    App {
        name: "worker",
        project: "tests/leak/worker",
        kind: Kind::Worker,
    },
    App {
        name: "cache-pubsub",
        project: "tests/leak/cache-pubsub",
        kind: Kind::CachePubsub,
    },
];

/// The exact assertion count of a run over every app.
pub const EXPECTED: u64 = 6 * ASSERTIONS_PER_APP;

/// One measurement after a round.
#[derive(Clone, Copy, Debug, Default)]
struct Sample {
    goroutines: i64,
    fds: i64,
    heap: i64,
}

/// What one app's run measured.
pub struct AppReport {
    pub name: &'static str,
    pub assertions: u64,
    pub failures: Vec<String>,
    pub lines: Vec<String>,
}

/// The whole run.
pub struct Report {
    pub assertions: u64,
    pub failures: Vec<String>,
    pub lines: Vec<String>,
}

/// Run the gate over `only` (every app when empty) in `profile`.
pub fn run_gate(root: &Path, profile: Profile, only: &[String]) -> Report {
    let mut rep = Report {
        assertions: 0,
        failures: Vec::new(),
        lines: vec![format!(
            "leak-gate: profile {profile:?}: {} measured round(s) of {} session(s), idle window {:?}",
            profile.rounds(),
            profile.sessions(),
            profile.idle_window()
        )],
    };
    for app in APPS {
        if !only.is_empty() && !only.iter().any(|o| o == app.name) {
            continue;
        }
        let r = run_app(root, app, profile);
        rep.assertions += r.assertions;
        rep.lines.extend(r.lines);
        for f in r.failures {
            rep.failures.push(format!("{}: {f}", r.name));
        }
        // A falsifier's mutated run only has to go red, and red is red after
        // the first app that fails (`harness::mutated_run`): the apps after it
        // are not run, so the run reports fewer assertions than the gate
        // expects. A baseline, a suite run and `xtask leak-gate` run them all.
        if crate::harness::mutated_run() && !rep.failures.is_empty() {
            break;
        }
    }
    rep
}

/// The `xtask leak-gate` subcommand.
pub fn run(args: &[String], root: &Path) -> i32 {
    let mut profile = Profile::Short;
    let mut only: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                let Some(p) = args.get(i + 1).and_then(|s| Profile::parse(s)) else {
                    eprintln!("leak-gate: --profile takes short | release | soak");
                    return 2;
                };
                profile = p;
                i += 2;
            }
            "--only" => {
                let Some(list) = args.get(i + 1) else {
                    eprintln!("leak-gate: --only takes a comma list of app names");
                    return 2;
                };
                only = list.split(',').map(str::to_string).collect();
                for o in &only {
                    if !APPS.iter().any(|a| a.name == o) {
                        eprintln!(
                            "leak-gate: unknown app {o:?}; the apps are {}",
                            APPS.iter().map(|a| a.name).collect::<Vec<_>>().join(", ")
                        );
                        return 2;
                    }
                }
                i += 2;
            }
            other => {
                eprintln!("leak-gate: unknown argument {other:?}");
                return 2;
            }
        }
    }
    let t0 = Instant::now();
    let rep = run_gate(root, profile, &only);
    for l in &rep.lines {
        println!("{l}");
    }
    let expected = if only.is_empty() {
        EXPECTED
    } else {
        only.len() as u64 * ASSERTIONS_PER_APP
    };
    if rep.assertions != expected {
        println!(
            "leak-gate: FAIL — {} assertion(s) ran, expected exactly {expected}",
            rep.assertions
        );
        return 1;
    }
    if rep.failures.is_empty() {
        println!(
            "leak-gate: PASS — {} assertion(s) in {:.0} s",
            rep.assertions,
            t0.elapsed().as_secs_f64()
        );
        0
    } else {
        for f in &rep.failures {
            println!("leak-gate: FAIL — {f}");
        }
        1
    }
}

// ---------------------------------------------------------------------------
// One app
// ---------------------------------------------------------------------------

fn run_app(root: &Path, app: &App, profile: Profile) -> AppReport {
    let mut r = AppReport {
        name: app.name,
        assertions: 0,
        failures: Vec::new(),
        lines: Vec::new(),
    };
    // A failure before the measurements still counts all five assertions as
    // run and failed, so a broken build is red, never vacuous.
    macro_rules! bail {
        ($($msg:tt)*) => {{
            r.assertions = ASSERTIONS_PER_APP;
            r.failures.push(format!($($msg)*));
            return r;
        }};
    }

    let (binary, cwd) = match build(root, app) {
        Ok(v) => v,
        Err(e) => bail!("{e}"),
    };
    let port = match layer2::free_port() {
        Ok(p) => p,
        Err(e) => bail!("{e}"),
    };
    let token = probe_token();
    let mut env: Vec<(&str, String)> = vec![
        ("PORT", port.to_string()),
        ("SKY_LEAK_PROBE_TOKEN", token.clone()),
    ];
    if matches!(app.kind, Kind::Live | Kind::CachePubsub) {
        env.push(("SKY_LIVE_PORT", port.to_string()));
        env.push(("SKY_LIVE_TTL", LIVE_TTL.to_string()));
    }
    let mut srv = match Server::spawn_isolated(&binary, &cwd, port, &env) {
        Ok(s) => s,
        Err(e) => bail!("{e}"),
    };
    if let Err(e) = wait_healthy(&mut srv, port, Duration::from_secs(60)) {
        let _ = srv.shutdown();
        bail!("{e}");
    }
    let pid = srv.pid();
    let settle = if matches!(app.kind, Kind::Live | Kind::CachePubsub) {
        LIVE_SETTLE
    } else {
        PLAIN_SETTLE
    };

    let mut traffic_failures: Vec<String> = Vec::new();
    let mut requests = 0u64;
    let mut worker_jobs = 0u64;

    // Warm-up round, then the baseline.
    let mut drive = |round: usize, traffic_failures: &mut Vec<String>| {
        for s in 0..profile.sessions() {
            let out = match app.kind {
                Kind::Live => live_session(port),
                Kind::CachePubsub => Ok(0),
                Kind::Spa => spa_session(port),
                Kind::Api => api_session(port),
                Kind::Stream => stream_session(port),
                Kind::Worker => worker_session(port).inspect(|n| worker_jobs += *n),
            };
            match out {
                Ok(n) => requests += n,
                Err(e) => traffic_failures.push(format!("round {round} session {s}: {e}")),
            }
        }
        if app.kind == Kind::CachePubsub {
            match pubsub_round(port, profile.sessions()) {
                Ok(n) => requests += n,
                Err(e) => traffic_failures.push(format!("round {round}: {e}")),
            }
        }
        if app.kind == Kind::Worker {
            if let Err(e) = worker_drain(port, worker_jobs) {
                traffic_failures.push(format!("round {round}: {e}"));
            }
        }
    };

    let pre = probe(port, &token, pid);
    if let Err(e) = fill_rings(app.kind, port, &token) {
        traffic_failures.push(e);
    }
    drive(0, &mut traffic_failures);
    std::thread::sleep(settle);
    let base = match probe(port, &token, pid) {
        Ok(s) => s,
        Err(e) => {
            let _ = srv.shutdown();
            bail!("baseline probe: {e}");
        }
    };
    let heap_base = save_heap(port, &token, app.name, "baseline");
    let mut samples: Vec<Sample> = Vec::new();
    let mut probe_errors: Vec<String> = Vec::new();
    for round in 1..=profile.rounds() {
        drive(round, &mut traffic_failures);
        std::thread::sleep(settle);
        match probe(port, &token, pid) {
            Ok(s) => samples.push(s),
            Err(e) => probe_errors.push(format!("round {round}: {e}")),
        }
    }

    let heap_last = save_heap(port, &token, app.name, "last");

    // Idle window: no request at all, CPU time from the OS.
    std::thread::sleep(Duration::from_secs(2));
    let idle = profile.idle_window();
    let cpu = match (cpu_seconds(pid), {
        std::thread::sleep(idle);
        cpu_seconds(pid)
    }) {
        (Ok(a), Ok(b)) => Ok(b - a),
        (Err(e), _) | (_, Err(e)) => Err(e),
    };
    // On a red goroutine verdict, name what stayed behind.
    let stacks_needed = samples
        .iter()
        .any(|s| s.goroutines > base.goroutines + GOROUTINE_TOLERANCE);
    let stacks = if stacks_needed {
        let all = probe_stacks(port, &token).unwrap_or_default();
        // The dump lists the largest group first: keep the head inline and
        // the whole dump in a file.
        let file = std::env::temp_dir().join(format!("sky-leak-gate-{}-stacks.txt", app.name));
        let _ = std::fs::write(&file, &all);
        let head: Vec<&str> = all.lines().take(40).collect();
        format!(
            "full goroutine dump: {}\n{}",
            file.display(),
            head.join("\n")
        )
    } else {
        String::new()
    };
    let exited = srv.exited();
    let log = srv.log();
    let down = srv.shutdown();
    // The run state of a non-Spa app went to a scratch directory of its own.
    if cwd.starts_with(std::env::temp_dir()) && app.kind != Kind::Spa {
        let _ = std::fs::remove_dir_all(&cwd);
    }

    // ---- assertions -----------------------------------------------------
    let check = |r: &mut AppReport, ok: bool, msg: String| {
        r.assertions += 1;
        if !ok {
            r.failures.push(msg);
        }
    };

    // 1. traffic
    let mut traffic = traffic_failures.clone();
    traffic.extend(probe_errors.iter().cloned());
    if let Some(st) = exited {
        traffic.push(format!("the app exited during the run ({st})"));
    }
    if let Err(e) = &down {
        traffic.push(e.clone());
    }
    check(
        &mut r,
        traffic.is_empty(),
        format!(
            "{} traffic or probe failure(s), first: {}\n{}",
            traffic.len(),
            traffic.first().cloned().unwrap_or_default(),
            layer2::tail(&log, 20)
        ),
    );

    let line = |s: &Sample| format!("g={} fd={} heap={:.2}MiB", s.goroutines, s.fds, mib(s.heap));
    let series: Vec<String> = samples.iter().map(line).collect();

    // 2. goroutines
    let max_g = samples
        .iter()
        .map(|s| s.goroutines)
        .max()
        .unwrap_or(i64::MAX);
    check(
        &mut r,
        !samples.is_empty() && max_g <= base.goroutines + GOROUTINE_TOLERANCE,
        format!(
            "goroutines did not return to baseline: baseline {}, max after a round {max_g} \
             (tolerance {GOROUTINE_TOLERANCE}); rounds: {}\n{}",
            base.goroutines,
            series.join(" | "),
            stacks
        ),
    );

    // 3. fds
    let max_fd = samples.iter().map(|s| s.fds).max().unwrap_or(i64::MAX);
    check(
        &mut r,
        !samples.is_empty() && max_fd <= base.fds + FD_TOLERANCE,
        format!(
            "open fds did not return to baseline: baseline {}, max after a round {max_fd} \
             (tolerance {FD_TOLERANCE}); rounds: {}",
            base.fds,
            series.join(" | ")
        ),
    );

    // 4. heap plateau
    let last_heap = samples.last().map(|s| s.heap).unwrap_or(i64::MAX);
    check(
        &mut r,
        last_heap <= base.heap + heap_slack(base.heap),
        format!(
            "live heap kept growing: baseline {:.2} MiB, after the last round {:.2} MiB \
             (slack {:.2} MiB); rounds: {}; heap profiles: {} and {}",
            mib(base.heap),
            mib(last_heap),
            mib(heap_slack(base.heap)),
            series.join(" | "),
            heap_base.display(),
            heap_last.display()
        ),
    );

    // 5. idle CPU
    let (cpu_ok, cpu_text) = match &cpu {
        Ok(c) => (
            *c <= IDLE_CPU_MAX_FRACTION * idle.as_secs_f64(),
            format!(
                "{:.3} s over {} s ({:.2}% of a core)",
                c,
                idle.as_secs(),
                100.0 * c / idle.as_secs_f64()
            ),
        ),
        Err(e) => (false, format!("not measured: {e}")),
    };
    check(
        &mut r,
        cpu_ok,
        format!(
            "idle CPU after load is not near zero: {cpu_text} (bound {:.0}% of a core)",
            100.0 * IDLE_CPU_MAX_FRACTION
        ),
    );

    r.lines.push(format!(
        "  {:<13} start {} | baseline {} | last {} | idle cpu {} | {requests} request(s), {} round(s)",
        app.name,
        pre.as_ref().map(line).unwrap_or_else(|e| e.clone()),
        line(&base),
        samples.last().map(line).unwrap_or_default(),
        cpu_text,
        samples.len() + 1
    ));
    r.lines.push(format!(
        "  {:<13} heap MiB by round: {}",
        "",
        std::iter::once(base.heap)
            .chain(samples.iter().map(|s| s.heap))
            .map(|h| format!("{:.2}", mib(h)))
            .collect::<Vec<_>>()
            .join(" ")
    ));
    r
}

fn mib(b: i64) -> f64 {
    b as f64 / (1024.0 * 1024.0)
}

/// A token for this run: 48 hex characters from the clock and the pid. It only
/// has to be unknown to other processes on the host for the run's length.
fn probe_token() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut x =
        nanos ^ ((std::process::id() as u128) << 64) ^ 0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c834;
    let mut out = String::new();
    for _ in 0..3 {
        // splitmix-style scramble; not a secret generator, a per-run name.
        x ^= x >> 31;
        x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9_94d0_49bb_1331_11eb);
        out.push_str(&format!("{:016x}", x as u64));
    }
    out
}

// ---------------------------------------------------------------------------
// Building
// ---------------------------------------------------------------------------

/// Build `app` from a wiped slate; return the binary and the directory to run
/// it in. Run state (the console token, the telemetry database) goes to a
/// scratch directory, never into the tree.
fn build(root: &Path, app: &App) -> Result<(PathBuf, PathBuf), String> {
    let sky = layer2::sky_binary(root)?;
    let dir = root.join(app.project);
    for stale in ["sky-out", ".skycache", ".skydeps", ".skyapp"] {
        let _ = std::fs::remove_dir_all(dir.join(stale));
    }
    let out = Command::new(&sky)
        .args(["build", "src/Main.sky"])
        .current_dir(&dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("could not spawn `sky build` in {}: {e}", app.project))?;
    if !out.status.success() {
        let mut log = String::from_utf8_lossy(&out.stdout).into_owned();
        log.push_str(&String::from_utf8_lossy(&out.stderr));
        return Err(format!(
            "`sky build` failed in {}:\n{}",
            app.project,
            layer2::tail(&log, 20)
        ));
    }
    let (binary, cwd) = match app.kind {
        Kind::Spa => {
            let backend = dir.join(".skyapp/web-app/.split/backend");
            (backend.join("sky-out/app"), backend)
        }
        Kind::Live | Kind::CachePubsub => (dir.join(".skyapp/web/sky-out/app"), scratch(app)?),
        _ => (dir.join("sky-out/app"), scratch(app)?),
    };
    if !binary.is_file() {
        return Err(format!("no app binary at {}", binary.display()));
    }
    Ok((binary, cwd))
}

fn scratch(app: &App) -> Result<PathBuf, String> {
    let d = std::env::temp_dir().join(format!("sky-leak-gate-{}-{}", app.name, std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).map_err(|e| format!("scratch dir {}: {e}", d.display()))?;
    Ok(d)
}

fn wait_healthy(srv: &mut Server, port: u16, deadline: Duration) -> Result<(), String> {
    let t0 = Instant::now();
    while t0.elapsed() < deadline {
        if let Some(st) = srv.exited() {
            return Err(format!(
                "the app exited before it was healthy ({st}):\n{}",
                layer2::tail(&srv.log(), 30)
            ));
        }
        if let Ok(r) = http(port, "GET", "/_sky/healthz", &[], None) {
            if r.status == 200 {
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(format!(
        "the app was not healthy within {deadline:?}:\n{}",
        layer2::tail(&srv.log(), 30)
    ))
}

// ---------------------------------------------------------------------------
// Measuring
// ---------------------------------------------------------------------------

fn probe(port: u16, token: &str, pid: u32) -> Result<Sample, String> {
    let v = probe_json(port, token, "")?;
    let num = |k: &str| {
        v.get(k)
            .and_then(|x| x.as_i64())
            .ok_or(format!("probe answer has no {k}"))
    };
    let goroutines = num("goroutines")?;
    let heap = num("heapAlloc")?;
    // Let the server close the probe's connection before counting fds.
    std::thread::sleep(Duration::from_millis(200));
    Ok(Sample {
        goroutines,
        fds: open_fds(pid)?,
        heap,
    })
}

/// Fill the telemetry log and span rings (fixed size, `telemetry.NewStore`)
/// with the app's own kind of request, so the rings' full size is in the
/// baseline. A ring that is still filling would read as heap growth.
///
/// A Sky.Live app gets each batch of clicks from a fresh session: one session
/// is limited to 300 events per second with bursts of 600
/// (`live_event_limits.go`, v0.33.0 P7), and a batch of [`RING_FILL_BATCH`]
/// back-to-back clicks stays inside one session's burst. Before v0.33.0 one
/// session sent every click, faster than any real client, and the event
/// limiter answered 429.
fn fill_rings(kind: Kind, port: u16, token: &str) -> Result<(), String> {
    let t0 = Instant::now();
    loop {
        let v = probe_json(port, token, "")?;
        let get = |k: &str| v.get(k).and_then(|x| x.as_i64()).unwrap_or(-1);
        let (logs, log_cap, spans, span_cap) = (
            get("logRing"),
            get("logRingCap"),
            get("spanRing"),
            get("spanRingCap"),
        );
        if log_cap <= 0 || span_cap <= 0 {
            return Err("the leak probe reports no telemetry ring capacities".into());
        }
        if logs >= log_cap && spans >= span_cap {
            return Ok(());
        }
        if t0.elapsed() > Duration::from_secs(120) {
            return Err(format!(
                "the telemetry rings did not fill in 120 s: logs {logs}/{log_cap}, spans {spans}/{span_cap}"
            ));
        }
        let live = if matches!(kind, Kind::Live | Kind::CachePubsub) {
            Some(live_open(port)?)
        } else {
            None
        };
        for _ in 0..RING_FILL_BATCH {
            match (kind, &live) {
                (Kind::Live | Kind::CachePubsub, Some((jar, csrf, hid, _))) => {
                    live_click(port, jar, csrf, hid)?
                }
                (Kind::Spa, _) => {
                    let r = http(
                        port,
                        "POST",
                        "/_rpc/Check",
                        &[("Content-Type", "application/json")],
                        Some("{}"),
                    )?;
                    if r.status != 200 {
                        return Err(format!("ring fill: POST /_rpc/Check answered {}", r.status));
                    }
                }
                (Kind::Api, _) => expect(port, "GET", "/count", 200)?,
                (Kind::Worker, _) => expect(port, "GET", "/done", 200)?,
                _ => expect(port, "GET", "/nope", 404)?,
            }
        }
    }
}

/// Requests per ring-fill round; for Sky.Live, clicks per fresh session (well
/// under the 600-event burst of one session).
const RING_FILL_BATCH: usize = 250;

fn expect(port: u16, method: &str, path: &str, want: u16) -> Result<(), String> {
    let r = http(port, method, path, &[], None)?;
    if r.status != want {
        return Err(format!(
            "{method} {path} answered {}, wanted {want}",
            r.status
        ));
    }
    Ok(())
}

fn probe_json(port: u16, token: &str, query: &str) -> Result<serde_json::Value, String> {
    let auth = format!("Bearer {token}");
    let r = http(
        port,
        "GET",
        &format!("/_sky/leak-probe{query}"),
        &[("Authorization", &auth)],
        None,
    )?;
    if r.status != 200 {
        return Err(format!(
            "the leak probe answered {} (is SKY_LEAK_PROBE_TOKEN reaching the app?)",
            r.status
        ));
    }
    serde_json::from_str(r.body.trim()).map_err(|e| format!("probe answer is not JSON: {e}"))
}

fn probe_stacks(port: u16, token: &str) -> Result<String, String> {
    probe_field(port, token, "stacks")
}

/// One of the probe's dumps: `stacks` (goroutines) or `heap` (the heap
/// profile, in-use bytes by allocation site).
fn probe_field(port: u16, token: &str, field: &str) -> Result<String, String> {
    let v = probe_json(port, token, &format!("?{field}=1"))?;
    Ok(v.get(field)
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string())
}

/// Keep the heap profile in `$TMPDIR/sky-leak-gate-<app>-heap-<when>.txt`, so a
/// red heap verdict can be read as a diff of the baseline and the last round.
fn save_heap(port: u16, token: &str, app: &str, when: &str) -> PathBuf {
    let file = std::env::temp_dir().join(format!("sky-leak-gate-{app}-heap-{when}.txt"));
    let _ = std::fs::write(&file, probe_field(port, token, "heap").unwrap_or_default());
    file
}

/// Open file descriptors of `pid`, from the OS.
fn open_fds(pid: u32) -> Result<i64, String> {
    let proc_dir = PathBuf::from(format!("/proc/{pid}/fd"));
    if proc_dir.is_dir() {
        return std::fs::read_dir(&proc_dir)
            .map(|d| d.count() as i64)
            .map_err(|e| format!("read {}: {e}", proc_dir.display()));
    }
    // macOS: lsof, numeric descriptors only.
    let out = Command::new("lsof")
        .args([
            "-nP",
            "-a",
            "-p",
            &pid.to_string(),
            "-d",
            "0-65535",
            "-F",
            "f",
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("lsof (needed to count fds on this OS): {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let n = text
        .lines()
        .filter(|l| l.len() > 1 && l.starts_with('f') && l[1..].bytes().all(|b| b.is_ascii_digit()))
        .count();
    if n == 0 {
        return Err(format!("lsof listed no fds for pid {pid}"));
    }
    Ok(n as i64)
}

/// User + system CPU seconds of `pid`, from the OS.
fn cpu_seconds(pid: u32) -> Result<f64, String> {
    let stat = PathBuf::from(format!("/proc/{pid}/stat"));
    if stat.is_file() {
        let text = std::fs::read_to_string(&stat).map_err(|e| e.to_string())?;
        let after = text
            .rsplit_once(')')
            .map(|(_, a)| a)
            .ok_or("malformed /proc stat")?;
        let f: Vec<&str> = after.split_whitespace().collect();
        // After the command: [0]=state, utime is field 14 => index 11, stime index 12.
        let ticks = |i: usize| -> Result<f64, String> {
            f.get(i)
                .and_then(|x| x.parse::<f64>().ok())
                .ok_or(format!("no field {i} in /proc stat"))
        };
        return Ok((ticks(11)? + ticks(12)?) / clk_tck());
    }
    let out = Command::new("ps")
        .args(["-o", "time=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("ps (needed to read CPU time on this OS): {e}"))?;
    parse_ps_time(String::from_utf8_lossy(&out.stdout).trim())
}

fn clk_tck() -> f64 {
    Command::new("getconf")
        .arg("CLK_TCK")
        .output()
        .ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .parse::<f64>()
                .ok()
        })
        .filter(|v| *v > 0.0)
        .unwrap_or(100.0)
}

/// `[[dd-]hh:]mm:ss.cc` from `ps -o time=`.
fn parse_ps_time(s: &str) -> Result<f64, String> {
    if s.is_empty() {
        return Err("ps printed no CPU time (did the process exit?)".into());
    }
    let (days, rest) = match s.split_once('-') {
        Some((d, r)) => (d.parse::<f64>().map_err(|e| e.to_string())?, r),
        None => (0.0, s),
    };
    let mut total = 0.0;
    for part in rest.split(':') {
        total = total * 60.0
            + part
                .parse::<f64>()
                .map_err(|e| format!("ps time {s:?}: {e}"))?;
    }
    Ok(days * 86400.0 + total)
}

// ---------------------------------------------------------------------------
// Traffic
// ---------------------------------------------------------------------------

const IO_TIMEOUT: Duration = Duration::from_secs(15);

struct Resp {
    status: u16,
    head: String,
    body: String,
}

impl Resp {
    fn cookies(&self) -> Vec<(String, String)> {
        self.head
            .lines()
            .filter_map(|l| {
                let (k, v) = l.split_once(':')?;
                if !k.trim().eq_ignore_ascii_case("set-cookie") {
                    return None;
                }
                let pair = v.trim().split(';').next()?;
                let (n, val) = pair.split_once('=')?;
                Some((n.trim().to_string(), val.trim().to_string()))
            })
            .collect()
    }
}

/// One request on a new connection, `Connection: close`.
fn http(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> Result<Resp, String> {
    let mut s = connect(port)?;
    let body = body.unwrap_or("");
    let mut req =
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if method != "GET" {
        // A browser sends Origin on every POST; the CSRF guard reads it.
        req.push_str(&format!(
            "Origin: http://127.0.0.1:{port}\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    req.push_str("\r\n");
    req.push_str(body);
    s.write_all(req.as_bytes())
        .map_err(|e| format!("write {path}: {e}"))?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw)
        .map_err(|e| format!("read {path}: {e}"))?;
    let raw = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw.as_str(), ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse::<u16>().ok())
        .ok_or_else(|| format!("no status line for {path}: {}", layer2::tail(&raw, 3)))?;
    let body = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        dechunk(body)
    } else {
        body.to_string()
    };
    Ok(Resp {
        status,
        head: head.to_string(),
        body,
    })
}

fn dechunk(mut s: &str) -> String {
    let mut out = String::new();
    while let Some((size, rest)) = s.split_once("\r\n") {
        let n = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
        if n == 0 || rest.len() < n {
            break;
        }
        out.push_str(&rest[..n]);
        s = rest[n..].trim_start_matches("\r\n");
    }
    out
}

fn connect(port: u16) -> Result<TcpStream, String> {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let s = TcpStream::connect_timeout(&addr, IO_TIMEOUT)
        .map_err(|e| format!("connect 127.0.0.1:{port}: {e}"))?;
    s.set_read_timeout(Some(IO_TIMEOUT)).ok();
    s.set_write_timeout(Some(IO_TIMEOUT)).ok();
    Ok(s)
}

/// Open a streaming GET and read until `needle` has arrived (or only the
/// response head when `needle` is empty). The stream stays open for the
/// caller to drop or keep.
fn open_stream(
    port: u16,
    path: &str,
    extra: &[(&str, &str)],
    needle: &str,
) -> Result<TcpStream, String> {
    let mut s = connect(port)?;
    let mut req =
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: text/event-stream\r\n");
    for (k, v) in extra {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes())
        .map_err(|e| format!("write {path}: {e}"))?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok();
    let mut got = Vec::new();
    let mut buf = [0u8; 4096];
    let t0 = Instant::now();
    loop {
        let text = String::from_utf8_lossy(&got);
        if let Some((head, rest)) = text.split_once("\r\n\r\n") {
            if !head.starts_with("HTTP/1.1 200") {
                return Err(format!("{path}: {}", head.lines().next().unwrap_or("")));
            }
            if needle.is_empty() || rest.contains(needle) {
                return Ok(s);
            }
        }
        if t0.elapsed() > Duration::from_secs(10) {
            return Err(format!(
                "{path}: no {needle:?} within 10 s: {}",
                layer2::tail(&text, 3)
            ));
        }
        match s.read(&mut buf) {
            Ok(0) => return Err(format!("{path}: closed early: {}", layer2::tail(&text, 3))),
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(e) => return Err(format!("{path}: {e}")),
        }
    }
}

/// Open a Sky.Live session: the page, its cookies and the button's handler.
fn live_open(port: u16) -> Result<(String, String, String, u64), String> {
    let page = http(port, "GET", "/", &[], None)?;
    if page.status != 200 {
        return Err(format!("GET / answered {}", page.status));
    }
    let cookies = page.cookies();
    let jar = cookies
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    let csrf = cookies
        .iter()
        .find(|(k, _)| k.ends_with("sky_csrf"))
        .map(|(_, v)| v.clone())
        .ok_or("GET / set no __sky_csrf cookie")?;
    let key = "data-sky-hid=\"";
    let hid = page
        .body
        .find(key)
        .map(|i| &page.body[i + key.len()..])
        .and_then(|r| r.find('"').map(|j| r[..j].to_string()))
        .ok_or("the page has no data-sky-hid")?;
    Ok((jar, csrf, hid, 1))
}

fn live_click(port: u16, jar: &str, csrf: &str, hid: &str) -> Result<(), String> {
    let body = format!(r#"{{"sessionId":"","msg":"","args":[],"handlerId":"{hid}"}}"#);
    let r = http(
        port,
        "POST",
        "/_sky/event",
        &[
            ("Cookie", jar),
            ("X-Sky-Csrf", csrf),
            ("Content-Type", "application/json"),
        ],
        Some(&body),
    )?;
    if r.status != 200 {
        return Err(format!(
            "POST /_sky/event answered {}: {}",
            r.status,
            layer2::tail(&r.body, 2)
        ));
    }
    Ok(())
}

/// A Sky.Live session: page, SSE open, clicks, SSE drop, SSE resume, close.
fn live_session(port: u16) -> Result<u64, String> {
    let (jar, csrf, hid, mut n) = live_open(port)?;
    let sse = open_stream(port, "/_sky/sse", &[("Cookie", &jar)], "")?;
    n += 1;
    for _ in 0..3 {
        live_click(port, &jar, &csrf, &hid)?;
        n += 1;
    }
    // Drop the stream without a goodbye, then resume it and close it.
    drop(sse);
    let again = open_stream(port, "/_sky/sse", &[("Cookie", &jar)], "")?;
    n += 1;
    live_click(port, &jar, &csrf, &hid)?;
    n += 1;
    drop(again);
    Ok(n)
}

/// A cache + pub/sub round: open every session's SSE at once, then click in
/// each so each publish fans out to all the open sessions, then drop them all.
fn pubsub_round(port: u16, sessions: usize) -> Result<u64, String> {
    let mut open = Vec::new();
    let mut n = 0;
    for _ in 0..sessions {
        let (jar, csrf, hid, k) = live_open(port)?;
        let sse = open_stream(port, "/_sky/sse", &[("Cookie", &jar)], "")?;
        n += k + 1;
        open.push((jar, csrf, hid, sse));
    }
    for (jar, csrf, hid, _) in &open {
        for _ in 0..3 {
            live_click(port, jar, csrf, hid)?;
            n += 1;
        }
    }
    // Half the streams resume once before they go.
    for (i, (jar, _, _, sse)) in open.iter_mut().enumerate() {
        if i % 2 == 0 {
            let fresh = open_stream(port, "/_sky/sse", &[("Cookie", jar.as_str())], "")?;
            n += 1;
            *sse = fresh;
        }
    }
    drop(open);
    Ok(n)
}

fn spa_session(port: u16) -> Result<u64, String> {
    let page = http(port, "GET", "/", &[], None)?;
    if page.status != 200 {
        return Err(format!("GET / answered {}", page.status));
    }
    let jar = page
        .cookies()
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    let mut n = 1;
    for _ in 0..3 {
        let mut h: Vec<(&str, &str)> = vec![("Content-Type", "application/json")];
        if !jar.is_empty() {
            h.push(("Cookie", &jar));
        }
        let r = http(port, "POST", "/_rpc/Check", &h, Some("{}"))?;
        if r.status != 200 || !r.body.contains("port 200") {
            return Err(format!(
                "POST /_rpc/Check answered {}: {}",
                r.status,
                layer2::tail(&r.body, 2)
            ));
        }
        n += 1;
    }
    Ok(n)
}

fn api_session(port: u16) -> Result<u64, String> {
    let checks: [(&str, &str, Option<&str>, u16); 4] = [
        ("GET", "/count", None, 200),
        ("POST", "/add", Some(r#"{"by":1}"#), 200),
        ("GET", "/items/abc", None, 200),
        ("GET", "/nope", None, 404),
    ];
    for (m, p, b, want) in checks {
        let r = http(port, m, p, &[("Content-Type", "application/json")], b)?;
        if r.status != want {
            return Err(format!("{m} {p} answered {}, wanted {want}", r.status));
        }
    }
    Ok(checks.len() as u64)
}

/// The WebSocket handshake; the stream is left open after the 101.
fn ws_open(port: u16) -> Result<TcpStream, String> {
    let mut s = connect(port)?;
    let req = format!(
        "GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\
         Origin: http://127.0.0.1:{port}\r\n\r\n"
    );
    s.write_all(req.as_bytes())
        .map_err(|e| format!("ws write: {e}"))?;
    let mut got = Vec::new();
    let mut b = [0u8; 1];
    while !got.ends_with(b"\r\n\r\n") {
        match s.read(&mut b) {
            Ok(1) => got.push(b[0]),
            Ok(_) => return Err("ws: closed during the handshake".into()),
            Err(e) => return Err(format!("ws handshake: {e}")),
        }
        if got.len() > 8192 {
            return Err("ws: handshake head too long".into());
        }
    }
    let head = String::from_utf8_lossy(&got);
    if !head.starts_with("HTTP/1.1 101") {
        return Err(format!("ws: {}", head.lines().next().unwrap_or("")));
    }
    Ok(s)
}

fn ws_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mask = [0x37u8, 0xfa, 0x21, 0x3d];
    let mut f = vec![0x80 | opcode, 0x80 | payload.len() as u8];
    f.extend_from_slice(&mask);
    f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    f
}

fn ws_read_frame(s: &mut TcpStream) -> Result<(u8, Vec<u8>), String> {
    let mut h = [0u8; 2];
    s.read_exact(&mut h).map_err(|e| format!("ws read: {e}"))?;
    let mut len = (h[1] & 0x7f) as usize;
    if len == 126 {
        let mut l = [0u8; 2];
        s.read_exact(&mut l).map_err(|e| format!("ws read: {e}"))?;
        len = u16::from_be_bytes(l) as usize;
    } else if len == 127 {
        return Err("ws: frame too large for the gate".into());
    }
    let mut p = vec![0u8; len];
    s.read_exact(&mut p).map_err(|e| format!("ws read: {e}"))?;
    Ok((h[0] & 0x0f, p))
}

fn stream_session(port: u16) -> Result<u64, String> {
    // 1. Echo, then a clean close handshake.
    let mut ws = ws_open(port)?;
    ws.write_all(&ws_frame(0x1, b"hi"))
        .map_err(|e| format!("ws send: {e}"))?;
    let (op, p) = ws_read_frame(&mut ws)?;
    if op != 0x1 || p != b"echo: hi" {
        return Err(format!(
            "ws echo: opcode {op}, {:?}",
            String::from_utf8_lossy(&p)
        ));
    }
    ws.write_all(&ws_frame(0x8, &1000u16.to_be_bytes()))
        .map_err(|e| format!("ws close: {e}"))?;
    let _ = ws_read_frame(&mut ws);
    drop(ws);
    // 2. Open and drop with no close frame.
    let ws = ws_open(port)?;
    drop(ws);
    // 3. SSE: read the first tick, then drop mid-stream.
    let sse = open_stream(port, "/events", &[], "event: tick")?;
    drop(sse);
    Ok(3)
}

fn worker_session(port: u16) -> Result<u64, String> {
    for _ in 0..4 {
        let r = http(port, "POST", "/enqueue", &[], Some(""))?;
        if r.status != 200 {
            return Err(format!("POST /enqueue answered {}", r.status));
        }
    }
    Ok(4)
}

/// Wait until the worker has done every job sent so far.
fn worker_drain(port: u16, sent: u64) -> Result<(), String> {
    let t0 = Instant::now();
    loop {
        let r = http(port, "GET", "/done", &[], None)?;
        let done = r.body.trim().parse::<u64>().unwrap_or(0);
        if done >= sent {
            return Ok(());
        }
        if t0.elapsed() > Duration::from_secs(30) {
            return Err(format!("the worker did {done} of {sent} job(s) in 30 s"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ps_time_parses_every_shape() {
        assert_eq!(parse_ps_time("0:00.12").unwrap(), 0.12);
        assert!((parse_ps_time("1:02.50").unwrap() - 62.5).abs() < 1e-9);
        assert!((parse_ps_time("01:00:01").unwrap() - 3601.0).abs() < 1e-9);
        assert!((parse_ps_time("2-00:00:00").unwrap() - 172800.0).abs() < 1e-9);
        assert!(parse_ps_time("").is_err());
    }

    #[test]
    fn the_expected_count_is_every_app_times_its_assertions() {
        assert_eq!(EXPECTED, APPS.len() as u64 * ASSERTIONS_PER_APP);
        let mut names: Vec<&str> = APPS.iter().map(|a| a.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), APPS.len(), "app names are unique");
    }

    #[test]
    fn the_heap_slack_scales_with_a_large_baseline_and_keeps_its_floor() {
        const MIB: i64 = 1 << 20;
        // The small fixtures: the 1 MiB floor, as before.
        assert_eq!(heap_slack(0), MIB);
        assert_eq!(heap_slack(12 * MIB), MIB);
        assert_eq!(heap_slack(33 * MIB), MIB);
        // A large baseline: 3%, so 1.5 MiB of allocator noise on a 64 MiB
        // heap is not reported as a leak.
        assert_eq!(heap_slack(100 * MIB), 3 * MIB);
        let base = 64 * MIB;
        assert!(base + 3 * MIB / 2 <= base + heap_slack(base));
        // A leak still fails: 2 MiB on a 12 MiB heap, and 3 MiB on 64 MiB.
        assert!(12 * MIB + 2 * MIB > 12 * MIB + heap_slack(12 * MIB));
        assert!(base + 3 * MIB > base + heap_slack(base));
        // A negative reading never lowers the floor.
        assert_eq!(heap_slack(-5), MIB);
    }

    #[test]
    fn dechunk_joins_the_chunks() {
        assert_eq!(dechunk("3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n"), "abcde");
    }
}
