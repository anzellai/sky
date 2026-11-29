//! `SKY_TIMINGS=1` (or `sky build --timings`) — a per-phase wall-clock and
//! peak-memory report.
//!
//! A build records one line per phase it runs (parse, typecheck, lower + emit,
//! `go build`, the Sky.Spa split, the wasm bundle, precompression, …) and, when
//! timings are enabled, prints the table to stderr as the process exits. A
//! Sky.Spa build runs its backend and frontend legs as child `sky build`
//! processes; they inherit `SKY_TIMINGS`, so each leg prints its own table under
//! its own `== … ==` header, and the parent's table carries the leg wall-clock.
//!
//! Each line also carries the process's peak resident set size when the phase
//! closed. It is a high-water mark, so the first phase whose figure jumps is the
//! phase that allocated the memory.
//!
//! Recording is always cheap (a mutex push and one `getrusage` per phase, a
//! handful per build), so the phase guards stay in the code unconditionally;
//! only the report is gated.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Fixed diagnostic roles only; no project paths or config text are emitted.
#[derive(Clone, Copy)]
#[repr(u8)]
pub enum Role {
    Source = 0,
    Backend = 1,
    Frontend = 2,
}
static ROLE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
fn current_role() -> Role {
    match ROLE.load(Ordering::Relaxed) {
        1 => Role::Backend,
        2 => Role::Frontend,
        _ => Role::Source,
    }
}
pub fn set_role(role: Role) {
    if enabled() {
        ROLE.store(role as u8, Ordering::Relaxed);
        checkpoint("role", "none", role);
    }
}
fn phase_id(label: &'static str) -> &'static str {
    match label {
        "synthesise + stage Spa entry (.skyapp)" => "synth",
        "spa split (partition + generate)" => "split",
        "load sources (stdlib + app)" | "source database load" => "load",
        "parse (app modules)" => "parse",
        "canonicalise + typecheck" | "split typecheck" => "check",
        "check world" => "check-world",
        "split analysis" => "partition",
        "lower + emit Go" => "lower",
        "backend leg (child sky build, native)" => "backend-leg",
        "frontend leg (child sky build, wasm)" => "frontend-leg",
        "go build (native)" | "go build (native, before the frontend's wasm name)" => "go-native",
        "go build (wasm, GOOS=js)" => "go-wasm",
        _ => "other",
    }
}
fn checkpoint(event: &'static str, phase: &'static str, role: Role) {
    if !enabled() {
        return;
    }
    use std::io::Write;
    let role = match role {
        Role::Source => "source",
        Role::Backend => "backend",
        Role::Frontend => "frontend",
    };
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(
        stderr,
        "SKY_PHASE pid={} role={} event={} phase={} peak_rss_bytes={}",
        std::process::id(),
        role,
        event,
        phase,
        peak_rss_bytes().unwrap_or(0)
    );
    let _ = stderr.flush();
}

/// One recorded phase: its label, wall-clock, and the process peak RSS (bytes)
/// sampled when the phase closed (`None` where the platform cannot report it).
type PhaseRow = (String, Duration, Option<u64>);

static PHASES: Mutex<Vec<PhaseRow>> = Mutex::new(Vec::new());
static NOTES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// How many times this process assembled a program's source db (stdlib + app)
/// and type-checked a program's modules. A build runs the front end once per
/// program it compiles; a second run over the same program is wasted work, and
/// the report names the count so a regression is visible.
static SOURCE_LOADS: AtomicU64 = AtomicU64::new(0);
static TYPE_CHECKS: AtomicU64 = AtomicU64::new(0);

/// Count one assembly of a program's source db.
pub fn count_source_load() {
    SOURCE_LOADS.fetch_add(1, Ordering::Relaxed);
}

/// Count one type check of a program's modules (`ty::check_modules`).
pub fn count_type_check() {
    TYPE_CHECKS.fetch_add(1, Ordering::Relaxed);
}

/// `(source loads, type checks)` so far in this process.
pub fn front_end_counts() -> (u64, u64) {
    (
        SOURCE_LOADS.load(Ordering::Relaxed),
        TYPE_CHECKS.load(Ordering::Relaxed),
    )
}

/// The note line the counters render as, or `None` when the process ran no
/// front end.
fn front_end_note() -> Option<String> {
    let (loads, checks) = front_end_counts();
    if loads == 0 && checks == 0 {
        return None;
    }
    Some(format!(
        "front end: {loads} source load(s), {checks} type check(s)"
    ))
}

/// True when the user asked for the phase report (`SKY_TIMINGS` set to anything
/// but empty / `0` / `false` / `no`).
pub fn enabled() -> bool {
    std::env::var("SKY_TIMINGS")
        .map(|v| !matches!(v.trim(), "" | "0" | "false" | "no"))
        .unwrap_or(false)
}

/// Record one finished phase.
pub fn record(label: &str, d: Duration) {
    let rss = peak_rss_bytes();
    if let Ok(mut v) = PHASES.lock() {
        v.push((label.to_string(), d, rss));
    }
}

/// The peak of an earlier image of this process (`go_phase`): a `sky build`
/// that handed its `go build` to a fresh image keeps the front end's peak as
/// its own, so a high-water mark never drops when the heap is dropped.
static CARRIED_PEAK: AtomicU64 = AtomicU64::new(0);

/// Count `bytes` (the earlier image's peak) in [`peak_rss_bytes`].
pub fn carry_peak(bytes: u64) {
    CARRIED_PEAK.fetch_max(bytes, Ordering::Relaxed);
}

/// The process's peak resident set size so far, in bytes, including the peak
/// of an earlier image of this process ([`carry_peak`]). `getrusage`'s
/// `ru_maxrss` is bytes on macOS and KiB on Linux; this normalises to bytes.
pub fn peak_rss_bytes() -> Option<u64> {
    let carried = CARRIED_PEAK.load(Ordering::Relaxed);
    let own = own_peak_rss_bytes();
    match own {
        Some(b) => Some(b.max(carried)),
        None if carried > 0 => Some(carried),
        None => None,
    }
}

fn own_peak_rss_bytes() -> Option<u64> {
    #[cfg(unix)]
    {
        let u = nix::sys::resource::getrusage(nix::sys::resource::UsageWho::RUSAGE_SELF).ok()?;
        let raw = u64::try_from(u.max_rss()).ok()?;
        if cfg!(target_os = "macos") {
            Some(raw)
        } else {
            Some(raw.saturating_mul(1024))
        }
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn fmt_mb(b: Option<u64>) -> String {
    match b {
        Some(b) => format!("{:>6} MB", b / (1024 * 1024)),
        None => "     - MB".to_string(),
    }
}

/// Record a decision the build took (printed under the phase table).
pub fn note(text: impl Into<String>) {
    if let Ok(mut v) = NOTES.lock() {
        v.push(text.into());
    }
}

/// A running phase; records its elapsed time when dropped (or on [`Phase::end`]).
pub struct Phase {
    label: &'static str,
    start: Instant,
    done: bool,
    role: Role,
}

impl Phase {
    /// Close the phase now (instead of at scope end).
    pub fn end(mut self) {
        self.finish();
    }
    fn finish(&mut self) {
        if !self.done {
            self.done = true;
            record(self.label, self.start.elapsed());
            checkpoint("end", phase_id(self.label), self.role);
        }
    }
}

impl Drop for Phase {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Start timing a phase.
pub fn phase(label: &'static str) -> Phase {
    let role = current_role();
    checkpoint("begin", phase_id(label), role);
    Phase {
        label,
        start: Instant::now(),
        done: false,
        role,
    }
}

/// Wall-clock and the command's verb of an earlier image of this process
/// ([`import`]): the resumed image's report is the whole command's report.
static CARRIED_ELAPSED: Mutex<Option<(Duration, String)>> = Mutex::new(None);

/// Everything recorded so far, for a fresh image of this process to go on
/// from (`crate::go_phase`, `sky __spa-legs`): the phases, the notes, the
/// front-end counters, the wall-clock so far (`elapsed`) and the verb of the
/// command (`verb`, the name the report's header gives).
pub fn export(elapsed: Duration, verb: &str) -> serde_json::Value {
    let phases: Vec<serde_json::Value> = PHASES
        .lock()
        .map(|v| {
            v.iter()
                .map(|(l, d, r)| serde_json::json!([l, d.as_secs_f64(), r]))
                .collect()
        })
        .unwrap_or_default();
    let notes: Vec<String> = NOTES.lock().map(|v| v.clone()).unwrap_or_default();
    let (loads, checks) = front_end_counts();
    let (before, _) = carried().unwrap_or((Duration::ZERO, String::new()));
    serde_json::json!({
        "phases": phases,
        "notes": notes,
        "loads": loads,
        "checks": checks,
        "elapsed": (before + elapsed).as_secs_f64(),
        "verb": verb,
        "peak": peak_rss_bytes(),
    })
}

/// Go on from an earlier image's [`export`]: its rows come first in this
/// process's report, its counters and peak are added, and the report's total
/// includes its wall-clock.
pub fn import(v: &serde_json::Value) {
    if let (Some(rows), Ok(mut mine)) = (v.get("phases").and_then(|x| x.as_array()), PHASES.lock())
    {
        let mut earlier: Vec<PhaseRow> = rows
            .iter()
            .filter_map(|r| {
                Some((
                    r.get(0)?.as_str()?.to_string(),
                    Duration::from_secs_f64(r.get(1)?.as_f64()?.max(0.0)),
                    r.get(2).and_then(|x| x.as_u64()),
                ))
            })
            .collect();
        earlier.append(&mut mine);
        *mine = earlier;
    }
    if let (Some(ns), Ok(mut mine)) = (v.get("notes").and_then(|x| x.as_array()), NOTES.lock()) {
        let mut earlier: Vec<String> = ns
            .iter()
            .filter_map(|n| n.as_str().map(str::to_string))
            .collect();
        earlier.append(&mut mine);
        *mine = earlier;
    }
    SOURCE_LOADS.fetch_add(
        v.get("loads").and_then(|x| x.as_u64()).unwrap_or(0),
        Ordering::Relaxed,
    );
    TYPE_CHECKS.fetch_add(
        v.get("checks").and_then(|x| x.as_u64()).unwrap_or(0),
        Ordering::Relaxed,
    );
    if let Some(p) = v.get("peak").and_then(|x| x.as_u64()) {
        carry_peak(p);
    }
    let elapsed = Duration::from_secs_f64(
        v.get("elapsed")
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0)
            .max(0.0),
    );
    let verb = v
        .get("verb")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if let Ok(mut c) = CARRIED_ELAPSED.lock() {
        *c = Some((elapsed, verb));
    }
}

/// The wall-clock and the verb an earlier image of this process handed over.
pub fn carried() -> Option<(Duration, String)> {
    CARRIED_ELAPSED.lock().ok().and_then(|c| c.clone())
}

/// Render the recorded phases as a table (empty string when none were recorded).
pub fn render(scope: &str, total: Duration) -> String {
    let total = total + carried().map_or(Duration::ZERO, |(d, _)| d);
    let v = match PHASES.lock() {
        Ok(v) => v.clone(),
        Err(_) => return String::new(),
    };
    if v.is_empty() {
        return String::new();
    }
    let width = v.iter().map(|(l, _, _)| l.len()).max().unwrap_or(0).max(12);
    let mut out = format!("sky timings ({scope}):\n");
    out.push_str(&format!(
        "  {:<width$}  {:>9}  {:>9}\n",
        "phase",
        "wall",
        "peak RSS",
        width = width
    ));
    for (label, d, rss) in &v {
        out.push_str(&format!(
            "  {label:<width$}  {:>8.2}s  {}\n",
            d.as_secs_f64(),
            fmt_mb(*rss),
            width = width
        ));
    }
    out.push_str(&format!(
        "  {:<width$}  {:>8.2}s  {}\n",
        "total (wall)",
        total.as_secs_f64(),
        fmt_mb(peak_rss_bytes()),
        width = width
    ));
    if let Ok(notes) = NOTES.lock() {
        for n in notes.iter() {
            out.push_str(&format!("  note: {n}\n"));
        }
    }
    if let Some(n) = front_end_note() {
        out.push_str(&format!("  note: {n}\n"));
    }
    out
}

/// Print the table to stderr when timings are enabled.
pub fn report(scope: &str, total: Duration) {
    if !enabled() {
        return;
    }
    let s = render(scope, total);
    if !s.is_empty() {
        eprint!("\n{s}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phases_render_in_order_with_total() {
        {
            let _p = phase("alpha");
        }
        record("beta", Duration::from_millis(1500));
        note("legs: serial (test)");
        let s = render("unit", Duration::from_secs(2));
        let a = s.find("alpha").expect("alpha rendered");
        let b = s.find("beta").expect("beta rendered");
        assert!(a < b, "phases keep their recording order:\n{s}");
        assert!(s.contains("1.50s"), "{s}");
        assert!(s.contains("total (wall)"), "{s}");
        assert!(s.contains("note: legs: serial (test)"), "{s}");
        assert!(s.contains("peak RSS"), "{s}");
    }

    #[cfg(unix)]
    #[test]
    fn peak_rss_is_reported_in_bytes() {
        // A running test binary is at least 1 MB resident and far below 1 TB;
        // a KiB/bytes unit slip lands outside that window.
        let b = peak_rss_bytes().expect("getrusage works on unix");
        assert!(b > 1024 * 1024 && b < (1u64 << 40), "{b}");
    }
}
