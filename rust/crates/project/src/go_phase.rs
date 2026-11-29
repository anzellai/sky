//! `sky build` runs its `go build` in a fresh process image (#350).
//!
//! The Sky front end of a large app (parse, type check, lower, emit) peaks at
//! several GB. Its memory is free when the Go is on disk, but the allocator
//! keeps the pages: macOS libmalloc held 2.2 GB of footprint for 8 MB live in
//! each Sky.Spa leg, through the whole `go build` that followed, and
//! `malloc_zone_pressure_relief` returned nothing. An allocator call cannot
//! fix that. A process boundary can.
//!
//! So a `sky build` whose CLI [`arm`]ed this, once the Go and every file
//! beside it are written, replaces its own image (`execve`) with a new `sky`
//! that runs the same command line plus [`RESUME_FLAG`]. The new image starts
//! with an empty heap, skips the front end, and runs the `go build` and
//! everything after it: the wasm-name handoff, the bundle staging, the exit
//! status. `execve` keeps the pid, the open stdin, stdout and stderr and the
//! environment, so a parent that waits for this process, pipes it a wasm name
//! or reads its output sees one process from start to end.
//!
//! What the new image cannot recompute without the front end travels in a
//! small plan file in the output directory ([`PLAN_FILE`]): the build stamp,
//! whether the Go needs cgo first, the display path of the Go directory, and
//! the front end's peak resident size (so the recorded peak a later leg plan
//! reads stays the front end's, [`crate::go_jobs::record_peaks`]), and the
//! `--timings` rows so far, so the report at the end is the whole build's.
//! The warnings and notes of the front end are printed before the hand-over, so
//! they appear once.
//!
//! Where `execve` does not exist (Windows) the build stays in one process, as
//! before this change: the memory is released when the process ends.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

/// The internal flag of the resumed image: `--sky-resume-go-phase=<plan>`.
pub const RESUME_FLAG: &str = "--sky-resume-go-phase=";

/// The plan file the first image writes in the output directory.
pub const PLAN_FILE: &str = ".sky-go-phase.json";

/// What the CLI hands this module: the command line to resume and a printer
/// for the front end's warnings.
struct Exec {
    argv: Vec<String>,
    started: Instant,
    on_hand_over: fn(&crate::BuildReport),
}

static EXEC: OnceLock<Exec> = OnceLock::new();
static ARMED: AtomicBool = AtomicBool::new(false);
static RESUME: OnceLock<PathBuf> = OnceLock::new();

/// Remove [`RESUME_FLAG`] from `args`; the plan path when it was there. Pure.
pub fn take_resume_flag(args: &[String]) -> (Vec<String>, Option<PathBuf>) {
    let mut plan = None;
    let rest = args
        .iter()
        .filter(|a| match a.strip_prefix(RESUME_FLAG) {
            Some(p) => {
                plan = Some(PathBuf::from(p));
                false
            }
            None => true,
        })
        .cloned()
        .collect();
    (rest, plan)
}

/// This process is a resumed image: its build starts at the `go build`.
pub fn set_resume(plan: PathBuf) {
    let _ = RESUME.set(plan);
}

/// Whether this process is a resumed image.
pub fn resumed() -> bool {
    RESUME.get().is_some()
}

/// The command line a hand-over resumes (the arguments after the program
/// name, with every flag the CLI carries in the environment already removed),
/// when the process started, and how to print the front end's warnings
/// before the hand-over. Set once by the CLI.
pub fn set_command(argv: Vec<String>, started: Instant, on_hand_over: fn(&crate::BuildReport)) {
    let _ = EXEC.set(Exec {
        argv,
        started,
        on_hand_over,
    });
}

/// When this process started, as the CLI recorded it ([`set_command`]).
pub fn command_started() -> Option<Instant> {
    EXEC.get().map(|e| e.started)
}

/// Allow the next build of this process to hand its `go build` over. The CLI
/// calls it only right before the plain `build_example` of `sky build` /
/// `sky check`, where nothing but cheap argument handling comes before the
/// build, so the resumed image redoes no heavy work.
pub fn arm() {
    ARMED.store(true, Ordering::SeqCst);
}

/// Whether a hand-over can happen on this platform.
pub fn supported() -> bool {
    cfg!(unix)
}

/// What the resumed image needs from the front end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Carried {
    pub go_dir: Option<String>,
    pub force_cgo: bool,
    pub stamp: crate::build_stamp::AppBuildStamp,
    pub front_peak: Option<u64>,
    /// The first image's `--timings` record (`timings::export`).
    pub timings: Option<serde_json::Value>,
}

fn plan_path(out_dir: &Path) -> PathBuf {
    out_dir.join(PLAN_FILE)
}

fn to_json(out_dir: &Path, c: &Carried) -> String {
    serde_json::json!({
        "out_dir": out_dir.to_string_lossy(),
        "go_dir": c.go_dir,
        "force_cgo": c.force_cgo,
        "stamp": {
            "sky_version": c.stamp.sky_version,
            "commit": c.stamp.commit,
            "built_at": c.stamp.built_at,
            "source": c.stamp.source,
        },
        "front_peak": c.front_peak,
        "timings": c.timings,
    })
    .to_string()
}

fn from_json(text: &str, out_dir: &Path) -> Result<Carried, String> {
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("the go-phase plan is not JSON: {e}"))?;
    let s = |v: &serde_json::Value, k: &str| -> Result<String, String> {
        v.get(k)
            .and_then(|x| x.as_str())
            .map(str::to_string)
            .ok_or_else(|| format!("the go-phase plan has no `{k}`"))
    };
    let planned = s(&v, "out_dir")?;
    if Path::new(&planned) != out_dir {
        return Err(format!(
            "the go-phase plan is for {planned}, not for this build's {}",
            out_dir.display()
        ));
    }
    let stamp = v.get("stamp").ok_or("the go-phase plan has no `stamp`")?;
    Ok(Carried {
        go_dir: v.get("go_dir").and_then(|x| x.as_str()).map(str::to_string),
        force_cgo: v
            .get("force_cgo")
            .and_then(|x| x.as_bool())
            .ok_or("the go-phase plan has no `force_cgo`")?,
        stamp: crate::build_stamp::AppBuildStamp {
            sky_version: s(stamp, "sky_version")?,
            commit: s(stamp, "commit")?,
            built_at: s(stamp, "built_at")?,
            source: s(stamp, "source")?,
        },
        front_peak: v.get("front_peak").and_then(|x| x.as_u64()),
        timings: v.get("timings").filter(|t| !t.is_null()).cloned(),
    })
}

/// In a resumed image: the plan for the build whose output is `out_dir`, read
/// once and removed. `None` in an ordinary process. `Err` when the plan is
/// missing or names another build, which is a failed build (the first image
/// wrote it a moment ago).
pub(crate) fn take_plan(out_dir: &Path) -> Option<Result<Carried, String>> {
    let path = RESUME.get()?;
    let read = std::fs::read_to_string(path)
        .map_err(|e| format!("read the go-phase plan {}: {e}", path.display()))
        .and_then(|t| from_json(&t, out_dir));
    let _ = std::fs::remove_file(path);
    if let Ok(c) = &read {
        if let Some(p) = c.front_peak {
            crate::timings::carry_peak(p);
        }
        if let Some(t) = &c.timings {
            crate::timings::import(t);
        }
    }
    Some(read)
}

/// Hand the `go build` of the build whose output is `out_dir` to a fresh
/// image of `sky`. Returns only when no hand-over happened: not armed, a
/// platform with no `execve`, or a failure to write the plan or to exec. The
/// caller then runs the `go build` itself, as before, so a failure here costs
/// memory, never the build. `true` when the front end's warnings were printed
/// already (the exec itself failed), so the caller must not print them again.
pub(crate) fn hand_over(out_dir: &Path, report: &crate::BuildReport, carried: Carried) -> bool {
    if !ARMED.swap(false, Ordering::SeqCst) || resumed() || !supported() {
        return false;
    }
    let Some(exec) = EXEC.get() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::io::Write;
        let verb = exec.argv.first().cloned().unwrap_or_default();
        let carried = Carried {
            front_peak: crate::timings::peak_rss_bytes(),
            timings: Some(crate::timings::export(exec.started.elapsed(), &verb)),
            ..carried
        };
        let plan = plan_path(out_dir);
        if let Err(e) = std::fs::write(&plan, to_json(out_dir, &carried)) {
            eprintln!(
                "sky build: note: could not write {} ({e}); go build runs in this process",
                plan.display()
            );
            return false;
        }
        let Ok(sky) = std::env::current_exe() else {
            let _ = std::fs::remove_file(&plan);
            return false;
        };
        (exec.on_hand_over)(report);
        crate::timings::report(
            "sky build front end (before go build)",
            exec.started.elapsed(),
        );
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
        use std::os::unix::process::CommandExt;
        let mut flag = std::ffi::OsString::from(RESUME_FLAG);
        flag.push(plan.as_os_str());
        let err = std::process::Command::new(sky)
            .args(&exec.argv)
            .arg(flag)
            .exec();
        // Only reached when exec failed: the warnings are printed already, so
        // the in-process go build that follows must not print them again.
        eprintln!("sky build: note: could not start the go build process ({err}); go build runs in this process");
        let _ = std::fs::remove_file(&plan);
        true
    }
    #[cfg(not(unix))]
    {
        let _ = (out_dir, report, carried, exec);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn carried() -> Carried {
        Carried {
            go_dir: Some("sky-out".into()),
            force_cgo: true,
            stamp: crate::build_stamp::AppBuildStamp {
                sky_version: "v0.32.3".into(),
                commit: "0123456789ab".into(),
                built_at: "2026-11-29T00:00:00Z".into(),
                source: "git".into(),
            },
            front_peak: Some(5 << 30),
            timings: Some(serde_json::json!({ "loads": 1 })),
        }
    }

    #[test]
    fn the_plan_round_trips() {
        let dir = Path::new("/tmp/app/sky-out");
        let c = carried();
        assert_eq!(from_json(&to_json(dir, &c), dir).unwrap(), c);
    }

    #[test]
    fn a_plan_for_another_build_is_refused() {
        let c = carried();
        let text = to_json(Path::new("/tmp/a/sky-out"), &c);
        let err = from_json(&text, Path::new("/tmp/b/sky-out")).unwrap_err();
        assert!(err.contains("not for this build"), "{err}");
    }

    #[test]
    fn the_resume_flag_is_taken_from_the_arguments() {
        let args: Vec<String> = ["build", "src/Main.sky", "--sky-resume-go-phase=/x/p.json"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let (rest, plan) = take_resume_flag(&args);
        assert_eq!(rest, vec!["build".to_string(), "src/Main.sky".to_string()]);
        assert_eq!(plan, Some(PathBuf::from("/x/p.json")));
        let (rest, plan) = take_resume_flag(&rest);
        assert_eq!(rest.len(), 2);
        assert_eq!(plan, None);
    }
}
