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

/// The plan file the first image writes in the output directory:
/// `.sky-go-phase.<pid>.json`. `execve` keeps the pid, so the resumed image
/// knows its own plan's name, and two builds of one project at once (a `sky
/// check` beside a `sky build`) never read or delete each other's plan.
pub fn plan_file_name(pid: u32) -> String {
    format!(".sky-go-phase.{pid}.json")
}

/// The identity of the compiler this process runs: its version, the
/// fingerprint of its embedded stdlib and runtime, and the identity of its
/// executable file (device, inode, size, modification time), taken when the
/// process started ([`capture_identity`]). A plan written by one compiler is
/// used only by the same compiler: `sky upgrade` or `scripts/build.sh` can
/// replace the file at the same path while a long front end runs, and the
/// fresh image would then be another compiler.
static IDENTITY: OnceLock<String> = OnceLock::new();

/// Record [`IDENTITY`]. The CLI calls it first thing, before any work, so the
/// file identity is the one of the binary this process was started from.
pub fn capture_identity() {
    let _ = IDENTITY.set(compute_identity());
}

fn compute_identity() -> String {
    let file = std::env::current_exe()
        .and_then(std::fs::metadata)
        .map(|m| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                format!(
                    "{}:{}:{}:{}.{}",
                    m.dev(),
                    m.ino(),
                    m.size(),
                    m.mtime(),
                    m.mtime_nsec()
                )
            }
            #[cfg(not(unix))]
            {
                format!("{}", m.len())
            }
        })
        .unwrap_or_else(|_| "unknown".to_string());
    format!(
        "{}|{}|{file}",
        crate::build_stamp::compiler_version(),
        crate::embed_fingerprint()
    )
}

/// This process's compiler identity ([`capture_identity`]).
pub fn compiler_identity() -> String {
    IDENTITY.get_or_init(compute_identity).clone()
}

/// A path as text that keeps every byte (hex of the OS bytes on unix), for a
/// plan file. `to_string_lossy` would turn a non-UTF-8 path into another
/// path.
pub fn path_to_text(p: &Path) -> String {
    #[cfg(unix)]
    let bytes: Vec<u8> = {
        use std::os::unix::ffi::OsStrExt;
        p.as_os_str().as_bytes().to_vec()
    };
    #[cfg(not(unix))]
    let bytes: Vec<u8> = p.to_string_lossy().into_owned().into_bytes();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The path [`path_to_text`] wrote, or `None` for text it did not write.
pub fn path_from_text(t: &str) -> Option<PathBuf> {
    if t.len() % 2 != 0 {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..t.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(t.get(i..i + 2)?, 16).ok())
        .collect();
    let bytes = bytes?;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }
    #[cfg(not(unix))]
    {
        String::from_utf8(bytes).ok().map(PathBuf::from)
    }
}

/// No hand-over in this process ([`hand_over`] and the CLI's legs hand-over
/// both read it): set when a fresh image falls back to a whole build in
/// process.
static DISABLED: AtomicBool = AtomicBool::new(false);

/// Turn every hand-over of this process off.
pub fn disable() {
    DISABLED.store(true, Ordering::SeqCst);
}

/// Whether a hand-over is turned off ([`disable`]).
pub fn disabled() -> bool {
    DISABLED.load(Ordering::SeqCst)
}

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

/// Remove [`RESUME_FLAG`] from the arguments of `sky build` / `sky check`;
/// the plan path when it was there. Only those two verbs take it, and only
/// before a `--`: for any other verb, and after `--` (a program's own
/// arguments), the text is an ordinary argument and stays. Pure.
pub fn take_resume_flag(args: &[String]) -> (Vec<String>, Option<PathBuf>) {
    if !matches!(args.first().map(String::as_str), Some("build" | "check")) {
        return (args.to_vec(), None);
    }
    let mut plan = None;
    let mut rest = Vec::with_capacity(args.len());
    let mut it = args.iter();
    for a in it.by_ref() {
        if a == "--" {
            rest.push(a.clone());
            break;
        }
        match a.strip_prefix(RESUME_FLAG) {
            Some(p) if plan.is_none() => plan = Some(PathBuf::from(p)),
            _ => rest.push(a.clone()),
        }
    }
    rest.extend(it.cloned());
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

/// The command line the CLI dispatched ([`set_command`]): the arguments a
/// fresh image runs again, with the flags the CLI carries in the environment
/// already removed.
pub fn command_argv() -> Option<Vec<String>> {
    EXEC.get().map(|e| e.argv.clone())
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
    out_dir.join(plan_file_name(std::process::id()))
}

fn to_json(out_dir: &Path, c: &Carried) -> String {
    serde_json::json!({
        "compiler": compiler_identity(),
        "out_dir": path_to_text(out_dir),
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
    let planned =
        path_from_text(&s(&v, "out_dir")?).ok_or("the go-phase plan's `out_dir` is not a path")?;
    if planned != out_dir {
        return Err(format!(
            "the go-phase plan is for {}, not for this build's {}",
            planned.display(),
            out_dir.display()
        ));
    }
    if s(&v, "compiler")? != compiler_identity() {
        return Err(
            "the go-phase plan was written by another sky binary (the compiler changed during the build)"
                .to_string(),
        );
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

/// In a resumed image: the plan for the build whose output is `out_dir`.
/// `None` in an ordinary process. `Err` when there is no usable plan; the
/// caller then builds the whole program in this process, so a plan problem
/// costs memory, never the build.
///
/// The flag's path is used only when it is this build's plan by name and
/// place: `<out_dir>/.sky-go-phase.<this pid>.json`. Any other path is not
/// read and never deleted. This build's own plan is deleted once read.
pub(crate) fn take_plan(out_dir: &Path) -> Option<Result<Carried, String>> {
    let path = RESUME.get()?;
    let expected = plan_path(out_dir);
    if path != &expected {
        return Some(Err(format!(
            "{} is not this build's go-phase plan (expected {})",
            path.display(),
            expected.display()
        )));
    }
    let read = std::fs::read_to_string(path)
        .map_err(|e| format!("read the go-phase plan {}: {e}", path.display()));
    if read.is_ok() {
        // This build's own plan, by name and place: read once, then gone.
        let _ = std::fs::remove_file(path);
    }
    let read = read.and_then(|t| from_json(&t, out_dir));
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
    if !ARMED.swap(false, Ordering::SeqCst) || resumed() || disabled() || !supported() {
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

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_path_round_trips_through_the_plan() {
        use std::os::unix::ffi::OsStringExt;
        let dir = PathBuf::from(std::ffi::OsString::from_vec(
            b"/tmp/caf\xe9/sky-out".to_vec(),
        ));
        assert!(dir.to_str().is_none(), "the test path must not be UTF-8");
        assert_eq!(
            path_from_text(&path_to_text(&dir)).as_deref(),
            Some(dir.as_path())
        );
        let c = carried();
        assert_eq!(from_json(&to_json(&dir, &c), &dir).unwrap(), c);
        // The lossy form of the same path is another path: it must not match.
        let lossy = PathBuf::from(dir.to_string_lossy().into_owned());
        assert!(from_json(&to_json(&dir, &c), &lossy).is_err());
    }

    #[test]
    fn a_plan_from_another_compiler_is_refused() {
        let dir = Path::new("/tmp/app/sky-out");
        let text = to_json(dir, &carried()).replace(&compiler_identity(), "v0.0.1|other|0");
        let err = from_json(&text, dir).unwrap_err();
        assert!(err.contains("another sky binary"), "{err}");
    }

    #[test]
    fn only_build_and_check_take_the_flag_and_only_before_dash_dash() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let run = v(&["run", "src/Main.sky", "--", "--sky-resume-go-phase=x"]);
        assert_eq!(take_resume_flag(&run), (run.clone(), None));
        let test = v(&["test", "--sky-resume-go-phase=x"]);
        assert_eq!(take_resume_flag(&test), (test.clone(), None));
        let after = v(&["build", "src/Main.sky", "--", "--sky-resume-go-phase=x"]);
        assert_eq!(take_resume_flag(&after), (after.clone(), None));
        let (rest, plan) = take_resume_flag(&v(&["check", "--sky-resume-go-phase=/p", "a.sky"]));
        assert_eq!(rest, v(&["check", "a.sky"]));
        assert_eq!(plan, Some(PathBuf::from("/p")));
    }

    #[test]
    fn the_plan_is_named_by_pid() {
        assert_eq!(plan_file_name(42), ".sky-go-phase.42.json");
        assert_ne!(plan_file_name(1), plan_file_name(2));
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
