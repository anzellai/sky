//! go_cmd.rs — the one place `sky` makes a `go build` command.
//!
//! Every Go compile `sky` runs goes through [`GoBuild::command`]: the native
//! app build (static first, then the cgo retry), the Sky.Spa wasm client, the
//! cache warm-up ([`crate::go_cache::prime`]), the Sky Console hub, and every
//! child `sky build` (the Sky.Spa legs, a Std.App entry, a desktop shell). One
//! builder means one set of flags, so a package compiled by one of them is a
//! cache hit for the others.
//!
//! `-trimpath`. Without it Go records the absolute source directory of every
//! package it compiles, and that directory is part of the package's build
//! cache key. The same `sky-app/rt` in `~/a/sky-out` and `~/b/sky-out` then has
//! two keys, so every new project directory, every Sky.Spa leg, every desktop
//! shell and every CI checkout path recompiled the whole runtime. With
//! `-trimpath` the key depends on the package's content and import path only.
//!
//! What it changes in a built app: a panic stack trace names files by module
//! path (`sky-app/main.go`, `sky-app/rt/live.go`) instead of the absolute path
//! on the build machine. Function names are unchanged. `go build` errors still
//! name `./main.go:LINE:COL`, so Sky's diagnostics mapping is unchanged.
//!
//! Opt-out: `sky build --no-trimpath` (or `SKY_GO_TRIMPATH=0`). `sky run
//! --profile` turns it off for its build, because `pprof -list` / `pprof
//! -http` source views and Delve read the recorded absolute source paths.

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::Command;

/// `SKY_GO_TRIMPATH=0` (or `false` / `no` / `off`) builds without `-trimpath`.
/// Unset or any other value keeps it on. `sky build --no-trimpath` sets it.
pub const ENV_TRIMPATH: &str = "SKY_GO_TRIMPATH";

/// What a `go build` compiles for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// The host platform. `cgo` sets `CGO_ENABLED`.
    Native { cgo: bool },
    /// `GOOS=js GOARCH=wasm` (a Sky.Spa client). Links with `-ldflags=-s -w`
    /// when it produces an output file.
    Wasm,
}

/// One `go build` invocation.
#[derive(Debug, Clone)]
pub struct GoBuild<'a> {
    /// The working directory (the module root of the emitted tree).
    pub dir: &'a Path,
    pub target: Target,
    /// `-p=N` from [`crate::go_jobs`], or `None` for Go's default.
    pub jobs: Option<&'a str>,
    /// `-o <output>`; `None` builds without writing a binary (`./rt/...`).
    pub output: Option<&'a OsStr>,
    /// The package patterns (`.` or `./rt/...`).
    pub packages: &'a [&'a str],
    /// Extra build flags for a diagnostic run (`-x`, `-debug-trace=…`). Empty
    /// for every normal build.
    pub extra: &'a [&'a str],
}

/// Whether `-trimpath` is on, from the value of [`ENV_TRIMPATH`].
pub fn trimpath_from(value: Option<&str>) -> bool {
    !matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "false" | "no" | "off")
    )
}

/// Whether `-trimpath` is on for this process.
pub fn trimpath() -> bool {
    trimpath_from(std::env::var(ENV_TRIMPATH).ok().as_deref())
}

/// `GOFLAGS` for `go build`. Preserves whatever the user set (so a container's
/// `-buildvcs=false` survives — the old hard-coded `GOFLAGS=-mod=mod` OVERWROTE
/// the env, so Go then tried to VCS-stamp a Go-workspace synthetic parent repo
/// and failed), then forces the two Sky always needs: `-mod=mod` (Sky manages
/// the emitted `go.mod`) and `-buildvcs=false` (the emitted Go is generated —
/// there is never a source revision to stamp, and stamping breaks inside odd
/// git/workspace boundaries). Sky's values replace any conflicting user `-mod=`
/// / `-buildvcs=`; every other user flag is kept.
pub fn goflags_from(existing: &str) -> String {
    let mut flags: Vec<String> = existing
        .split_whitespace()
        .filter(|f| !f.starts_with("-mod=") && !f.starts_with("-buildvcs="))
        .map(String::from)
        .collect();
    flags.push("-mod=mod".to_string());
    flags.push("-buildvcs=false".to_string());
    flags.join(" ")
}

/// [`goflags_from`] over this process's `GOFLAGS`.
pub fn goflags() -> String {
    goflags_from(&std::env::var("GOFLAGS").unwrap_or_default())
}

/// `GOFLAGS` for a build of a module Sky does NOT generate (the Sky Console
/// hub, built from the runtime's own `runtime-go/` module): the user's flags
/// with `-mod=readonly`, so the build never rewrites that module's `go.mod` /
/// `go.sum` (in a source checkout they are the repository's own files), and
/// `-buildvcs=false` as for every Sky build.
pub fn goflags_readonly_from(existing: &str) -> String {
    let mut flags: Vec<String> = existing
        .split_whitespace()
        .filter(|f| !f.starts_with("-mod=") && !f.starts_with("-buildvcs="))
        .map(String::from)
        .collect();
    flags.push("-mod=readonly".to_string());
    flags.push("-buildvcs=false".to_string());
    flags.join(" ")
}

/// The runtime package's compile runs at most two SSA backends at once.
///
/// `sky-app/rt` is the largest process of a build: every app compiles all of
/// it, and its compile is the build's peak RSS (the app50 cold build,
/// darwin/arm64 and linux/amd64, go1.26). Go gives each compile
/// `-c=min(4, GOMAXPROCS)` backend workers, each holding one function's SSA;
/// at `-c=2` the runtime's compile peaks lower and takes slightly longer,
/// while the other packages of a cold build use the CPUs it gives up. `-c`
/// does not change the compiled code.
///
/// Left out when the user's `GOFLAGS` carries a `-gcflags`: Go applies only
/// the last `-gcflags` pattern that matches a package, so one added here
/// would drop the user's own flags (`-N -l` for a debugger) for the runtime.
pub const RT_BACKEND_GCFLAGS: &str = "-gcflags=sky-app/rt=-c=2";

/// The generated program's own package (`sky-app`, `main.go`) compiles with
/// two SSA backends and without DWARF.
///
/// `main` is the other large compile of a build, and of a large app the
/// largest (issue #350). The compiler holds every compiled function's machine
/// code, pc tables and DWARF until it writes the object, so its peak grows
/// with the program; each extra backend adds one function's SSA on top. Go
/// 1.27 gives a compile one backend per CPU (`-c=8` on an 8-core machine).
/// Measured on a large production app's backend `main` (17.6 MB of Go,
/// go1.27.3, darwin/arm64): 4.86 GB at `-c=8`, 4.27 GB at `-c=2`, 2.99 GB at
/// `-c=2 -dwarf=false` (with the v0.32.2 wire change), for 21 s against 22 s.
/// Neither flag changes the compiled code. Without DWARF the native binary
/// has no debugger information for `main.go`; panic traces, `pprof` and
/// `runtime.Caller` read the pc tables, which stay. A wasm client is linked
/// with `-s -w`, which drops DWARF anyway.
///
/// A debugging build keeps DWARF: one without `-trimpath` (`sky run
/// --profile`, `--no-trimpath`), which Delve and `pprof -list` source views
/// are for. Left out with [`RT_BACKEND_GCFLAGS`] when the user's `GOFLAGS`
/// carries a `-gcflags`.
pub const MAIN_GCFLAGS: &str = "-gcflags=sky-app=-c=2 -dwarf=false";

/// [`MAIN_GCFLAGS`] for a debugging build (no `-trimpath`): DWARF kept.
pub const MAIN_GCFLAGS_DEBUG: &str = "-gcflags=sky-app=-c=2";

/// [`MAIN_GCFLAGS`] for a wasm client (Sky.Spa frontend): also `-l`, no
/// inlining in the program's own package.
///
/// A WebAssembly module keeps its read-only data in linear memory, and the
/// largest part of it in a large client was the stack maps of `main`
/// (`gclocals`, one bitmap per live-set of a frame). Inlining copies each
/// callee's locals, among them whole Model records, into the frame of every
/// caller, so the frames and their maps grow. Measured on a large production
/// web:app (#547 round 2, go1.27.5): `gclocals` 11.2 MB to 6.7 MB, the wasm
/// file 70.6 MB to 66.2 MB, its static data 34.7 MB to 32.3 MB; hydration
/// (882-960 ms against 947-1049 ms), sign-in and route changes (median 159-166
/// ms against 150-165 ms) the same within the noise. The runtime (`sky-app/rt`)
/// keeps inlining, and a native build is unchanged.
pub const MAIN_GCFLAGS_WASM: &str = "-gcflags=sky-app=-c=2 -dwarf=false -l";

/// The `main` package flags for a build with this `-trimpath` setting.
pub fn main_gcflags(trimpath: bool) -> &'static str {
    if trimpath {
        MAIN_GCFLAGS
    } else {
        MAIN_GCFLAGS_DEBUG
    }
}

/// The flags of a coverage build (`sky test --coverage`, `coverage.rs`),
/// passed in [`GoBuild::extra`]. `-coverpkg=sky-app` instruments the
/// program's own package (`main.go`, module `sky-app`) and never the runtime
/// (`sky-app/rt`), whose counters no Sky report reads. Go writes the counters
/// to `GOCOVERDIR` when the binary exits, `os.Exit` included.
pub const COVER_FLAGS: [&str; 2] = ["-cover", "-coverpkg=sky-app"];

/// Whether [`RT_BACKEND_GCFLAGS`] goes on a build run with this `GOFLAGS`.
pub fn rt_backend_cap_for(goflags: &str) -> bool {
    !goflags
        .split_whitespace()
        .any(|f| f.starts_with("-gcflags") || f.starts_with("--gcflags"))
}

/// The peak of the `main` compile per byte of generated `main.go`, for a
/// wasm client (Sky.Spa frontend). Measured on the build-memory gate's app
/// (`docs/perf/runs/build-memory-20261211`, go1.27.5, darwin/arm64): a 5.5 MB
/// frontend `main.go` compiled in 2744 MB in the build (2744 / 5.5 ≈ 499).
pub const MAIN_BYTES_PER_GO_BYTE_WASM: u64 = 500;

/// [`MAIN_BYTES_PER_GO_BYTE_WASM`] for a native build. Same run: the 8.0 MB
/// backend `main.go` compiled in 2325 MB (2325 / 8.0 ≈ 291).
pub const MAIN_BYTES_PER_GO_BYTE_NATIVE: u64 = 300;

/// The lowest `GOMEMLIMIT` Sky sets. The same run measured the frontend
/// `main` compile at `GOMEMLIMIT=1000MiB`: 1828 MB, 32.3 s (from 2578 MB,
/// 14.6 s). A limit below the live heap does not lower the peak further, it
/// only makes the collector run more, so a lower one would cost time for
/// nothing.
pub const MIN_MEMORY_LIMIT_BYTES: u64 = 1000 << 20;

/// The estimate of the `main` compile's peak from the size of `main.go`.
pub fn main_compile_need(main_go_bytes: u64, target: Target) -> u64 {
    let per_byte = match target {
        Target::Wasm => MAIN_BYTES_PER_GO_BYTE_WASM,
        Target::Native { .. } => MAIN_BYTES_PER_GO_BYTE_NATIVE,
    };
    main_go_bytes.saturating_mul(per_byte)
}

/// Whether the user set the Go collector themselves: a non-empty `GOMEMLIMIT`
/// or `GOGC` in the environment. Sky never overrides either.
pub fn user_sets_gc(gomemlimit: Option<&str>, gogc: Option<&str>) -> bool {
    [gomemlimit, gogc]
        .iter()
        .any(|v| v.is_some_and(|s| !s.trim().is_empty()))
}

/// The `GOMEMLIMIT` for a `go build` whose `main` compile needs about `need`
/// bytes, in `available` bytes of memory (issue #373). `None` (no limit, Go's
/// default collector and today's speed) when the user set `GOMEMLIMIT` or
/// `GOGC`, when the available memory is unknown, or when it holds `need` plus
/// [`crate::memory::RESERVE_BYTES`]. Else the available memory less the
/// reserve, at least [`MIN_MEMORY_LIMIT_BYTES`]. A memory limit lowers the
/// compile's peak toward its live heap (29 to 30% lower on the gate's app)
/// and makes the compile 1.2 to 1.8 times slower; it changes no emitted code.
/// Pure.
pub fn memory_limit_within(need: u64, available: Option<u64>, user_set: bool) -> Option<u64> {
    if user_set || need == 0 {
        return None;
    }
    let reserve = crate::memory::RESERVE_BYTES;
    match available {
        Some(a) if a < need.saturating_add(reserve) => {
            Some(a.saturating_sub(reserve).max(MIN_MEMORY_LIMIT_BYTES))
        }
        _ => None,
    }
}

/// `GOMEMLIMIT`'s value for `limit` bytes, in whole MiB.
pub fn memory_limit_value(limit: u64) -> String {
    format!("{}MiB", limit >> 20)
}

/// The note is printed once per `sky` process (a cgo retry builds again).
static MEMORY_LIMIT_NOTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Every `GOARCH` whose Go `int` is 32 bits (Go's `internal/syslist`, the
/// 32-bit entries). `wasm` is not one: Go's `int` is 64 bits there.
pub const INT32_GOARCHES: [&str; 10] = [
    "386", "amd64p32", "arm", "armbe", "mips", "mipsle", "ppc", "riscv", "s390", "sparc",
];

/// The `GOARCH` of the machine `sky` runs on, in Go's spelling.
pub fn host_goarch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        "powerpc64" if cfg!(target_endian = "little") => "ppc64le",
        "powerpc64" => "ppc64",
        "loongarch64" => "loong64",
        other => other,
    }
}

/// The `GOARCH` a `go build` run by `sky` compiles for: the `GOARCH`
/// environment variable when it is set and not empty (every `go build`
/// inherits it), else the host's.
pub fn effective_goarch(env_goarch: Option<&str>) -> String {
    match env_goarch.map(str::trim) {
        Some(a) if !a.is_empty() => a.to_string(),
        _ => host_goarch().to_string(),
    }
}

/// The refusal for a target whose Go `int` is 32 bits, or `None` for a
/// supported target. Sky's `Int` is Go's `int`, so on such a target the same
/// program overflows, or gives another answer, where a 64-bit build does not,
/// and the runtime's own tests do not run there. Pure.
pub fn int_width_refusal(goarch: &str) -> Option<String> {
    if !INT32_GOARCHES.contains(&goarch) {
        return None;
    }
    Some(format!(
        "Sky does not build for GOARCH={goarch}: Sky's Int is 64 bits and Go's int is 32 bits on this target.\n\
         \n\
         The same program would overflow, or give another answer, where a 64-bit build does not.\n\
         Build for arm64 or amd64 (unset GOARCH, or set GOARCH=arm64 or GOARCH=amd64).\n\
         A browser client (GOOS=js GOARCH=wasm) is supported: Go's int is 64 bits there."
    ))
}

/// [`int_width_refusal`] for the target of this process's `go build`s. With
/// no `GOARCH` in the environment, `go env GOARCH` answers, so a value saved
/// with `go env -w GOARCH=...` counts too; with no `go` on PATH, the host.
pub fn check_int_width() -> Result<(), String> {
    let env = std::env::var("GOARCH")
        .ok()
        .filter(|a| !a.trim().is_empty())
        .or_else(go_env_goarch);
    match int_width_refusal(&effective_goarch(env.as_deref())) {
        Some(msg) => Err(msg),
        None => Ok(()),
    }
}

/// `go env GOARCH`, or `None` when `go` does not run or prints nothing.
fn go_env_goarch() -> Option<String> {
    let out = std::process::Command::new("go")
        .args(["env", "GOARCH"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let a = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!a.is_empty()).then_some(a)
}

impl GoBuild<'_> {
    /// The argv after `go`, for a given `-trimpath` setting, with no
    /// `-gcflags` in `GOFLAGS`. Pure.
    pub fn args(&self, trimpath: bool) -> Vec<OsString> {
        self.args_for(trimpath, "")
    }

    /// [`Self::args`] for a build run with `goflags` as its `GOFLAGS`. Pure.
    pub fn args_for(&self, trimpath: bool, goflags: &str) -> Vec<OsString> {
        let mut a: Vec<OsString> = vec!["build".into()];
        if let Some(j) = self.jobs {
            a.push(j.into());
        }
        if trimpath {
            a.push("-trimpath".into());
        }
        if rt_backend_cap_for(goflags) {
            a.push(RT_BACKEND_GCFLAGS.into());
            if self.target == Target::Wasm {
                a.push(MAIN_GCFLAGS_WASM.into());
            } else {
                a.push(main_gcflags(trimpath).into());
            }
        }
        a.extend(self.extra.iter().map(OsString::from));
        if let Some(out) = self.output {
            // `-s -w` strips the symbol table and DWARF. A browser reads
            // neither, and for GOARCH=wasm they are pure download weight. One
            // argv element, so `-s -w` is the flag's value.
            if self.target == Target::Wasm {
                a.push("-ldflags=-s -w".into());
            }
            a.push("-o".into());
            a.push(out.to_os_string());
        }
        a.extend(self.packages.iter().map(OsString::from));
        a
    }

    /// The environment Sky sets on top of the inherited one. Pure.
    pub fn env(&self, goflags: &str) -> Vec<(&'static str, String)> {
        let mut e = vec![("GOFLAGS", goflags.to_string())];
        match self.target {
            Target::Native { cgo } => e.push(("CGO_ENABLED", if cgo { "1" } else { "0" }.into())),
            Target::Wasm => {
                e.push(("GOOS", "js".into()));
                e.push(("GOARCH", "wasm".into()));
                e.push(("CGO_ENABLED", "0".into()));
            }
        }
        e
    }

    /// The command, ready to run: argv, environment, and Sky's Go build cache
    /// (`go_cache::apply`). The caller holds `go_cache::hold_shared()` while it
    /// runs.
    pub fn command(&self) -> Command {
        self.command_with_goflags(&goflags())
    }

    /// [`Self::command`] for a module Sky does not generate: `go.mod` /
    /// `go.sum` stay read-only ([`goflags_readonly_from`]).
    pub fn command_readonly(&self) -> Command {
        self.command_with_goflags(&goflags_readonly_from(
            &std::env::var("GOFLAGS").unwrap_or_default(),
        ))
    }

    fn command_with_goflags(&self, goflags: &str) -> Command {
        let user_set = user_sets_gc(
            std::env::var("GOMEMLIMIT").ok().as_deref(),
            std::env::var("GOGC").ok().as_deref(),
        );
        // Read the machine's memory only for a build that compiles `main`
        // and leaves the collector to Sky.
        let limit = if user_set || self.main_go_bytes() == 0 {
            None
        } else {
            self.memory_limit(crate::memory::available_memory(), false)
        };
        if let Some((need, available, limit)) = limit {
            if !MEMORY_LIMIT_NOTED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                let msg = format!(
                    "the Go compile of the generated program needs about {} MB of memory and {} MB \
                     is available: `go build` runs with GOMEMLIMIT={} (a lower peak, a slower \
                     build). Free memory for a faster build, or set GOMEMLIMIT or GOGC yourself.",
                    need >> 20,
                    available >> 20,
                    memory_limit_value(limit)
                );
                eprintln!("sky: {msg}");
                crate::timings::note(format!("go build: {msg}"));
            }
        }
        self.command_for(goflags, limit.map(|(_, _, l)| l))
    }

    /// The size of the `main.go` this build compiles, or 0 when it builds no
    /// `.` package (the cache warm-up's `./rt/...`) or has no `main.go`.
    fn main_go_bytes(&self) -> u64 {
        if !self.packages.contains(&".") {
            return 0;
        }
        std::fs::metadata(self.dir.join("main.go")).map_or(0, |m| m.len())
    }

    /// The memory limit for this build ([`memory_limit_within`]) with its
    /// inputs, `(need, available, limit)`, or `None` for no limit.
    fn memory_limit(&self, available: Option<u64>, user_set: bool) -> Option<(u64, u64, u64)> {
        let need = main_compile_need(self.main_go_bytes(), self.target);
        let limit = memory_limit_within(need, available, user_set)?;
        Some((need, available.unwrap_or(0), limit))
    }

    /// The command with an explicit memory limit (`None`: Go's default).
    fn command_for(&self, goflags: &str, memory_limit: Option<u64>) -> Command {
        let mut cmd = Command::new("go");
        cmd.current_dir(self.dir)
            .args(self.args_for(trimpath(), goflags));
        for (k, v) in self.env(goflags) {
            cmd.env(k, v);
        }
        if let Some(l) = memory_limit {
            cmd.env("GOMEMLIMIT", memory_limit_value(l));
        }
        crate::go_cache::apply(&mut cmd);
        cmd
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strs(v: &[OsString]) -> Vec<String> {
        v.iter().map(|s| s.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn a_native_build_trims_paths_and_names_its_output() {
        let b = GoBuild {
            dir: Path::new("/x"),
            target: Target::Native { cgo: false },
            jobs: Some("-p=2"),
            output: Some(OsStr::new("app")),
            packages: &["."],
            extra: &[],
        };
        assert_eq!(
            strs(&b.args(true)),
            [
                "build",
                "-p=2",
                "-trimpath",
                RT_BACKEND_GCFLAGS,
                MAIN_GCFLAGS,
                "-o",
                "app",
                "."
            ]
        );
        assert_eq!(
            strs(&b.args(false)),
            [
                "build",
                "-p=2",
                RT_BACKEND_GCFLAGS,
                MAIN_GCFLAGS_DEBUG,
                "-o",
                "app",
                "."
            ]
        );
        assert_eq!(
            b.env("-mod=mod -buildvcs=false"),
            vec![
                ("GOFLAGS", "-mod=mod -buildvcs=false".to_string()),
                ("CGO_ENABLED", "0".to_string())
            ]
        );
        let cgo = GoBuild {
            target: Target::Native { cgo: true },
            ..b
        };
        assert_eq!(cgo.env("")[1], ("CGO_ENABLED", "1".to_string()));
    }

    #[test]
    fn a_wasm_build_strips_and_targets_js() {
        let b = GoBuild {
            dir: Path::new("/x"),
            target: Target::Wasm,
            jobs: None,
            output: Some(OsStr::new("main.wasm")),
            packages: &["."],
            extra: &[],
        };
        assert_eq!(
            strs(&b.args(true)),
            [
                "build",
                "-trimpath",
                RT_BACKEND_GCFLAGS,
                MAIN_GCFLAGS_WASM,
                "-ldflags=-s -w",
                "-o",
                "main.wasm",
                "."
            ]
        );
        let env = b.env("g");
        assert!(env.contains(&("GOOS", "js".to_string())), "{env:?}");
        assert!(env.contains(&("GOARCH", "wasm".to_string())), "{env:?}");
    }

    /// The cache warm-up compiles packages without linking: no `-o`, no
    /// `-ldflags`, but the same `-trimpath` and `GOFLAGS` as a project build,
    /// so its objects are the project's cache hits.
    #[test]
    fn a_coverage_build_instruments_the_program_package_only() {
        let b = GoBuild {
            dir: Path::new("/x"),
            target: Target::Native { cgo: false },
            jobs: None,
            output: Some(OsStr::new("app")),
            packages: &["."],
            extra: &COVER_FLAGS,
        };
        assert_eq!(
            strs(&b.args(true)),
            [
                "build",
                "-trimpath",
                RT_BACKEND_GCFLAGS,
                MAIN_GCFLAGS,
                "-cover",
                "-coverpkg=sky-app",
                "-o",
                "app",
                "."
            ]
        );
    }

    #[test]
    fn a_package_build_has_the_project_flags_without_an_output() {
        for target in [Target::Native { cgo: false }, Target::Wasm] {
            let b = GoBuild {
                dir: Path::new("/x"),
                target,
                jobs: None,
                output: None,
                packages: &["./rt/..."],
                extra: &[],
            };
            assert_eq!(
                strs(&b.args(true)),
                [
                    "build",
                    "-trimpath",
                    RT_BACKEND_GCFLAGS,
                    if target == Target::Wasm {
                        MAIN_GCFLAGS_WASM
                    } else {
                        MAIN_GCFLAGS
                    },
                    "./rt/..."
                ]
            );
        }
    }

    /// The runtime's compile is capped at two backends (its peak is the
    /// build's peak RSS), unless the user's GOFLAGS carries its own
    /// `-gcflags`, which a later matching pattern would replace for `rt`.
    #[test]
    fn the_runtime_compile_is_capped_unless_goflags_has_gcflags() {
        let b = GoBuild {
            dir: Path::new("/x"),
            target: Target::Native { cgo: false },
            jobs: None,
            output: Some(OsStr::new("app")),
            packages: &["."],
            extra: &[],
        };
        assert_eq!(RT_BACKEND_GCFLAGS, "-gcflags=sky-app/rt=-c=2");
        assert_eq!(MAIN_GCFLAGS, "-gcflags=sky-app=-c=2 -dwarf=false");
        for g in ["", "-mod=mod -buildvcs=false", "-tags=x -ldflags=-s"] {
            assert!(rt_backend_cap_for(g), "{g}");
            assert!(strs(&b.args_for(true, g)).contains(&RT_BACKEND_GCFLAGS.to_string()));
            assert!(strs(&b.args_for(true, g)).contains(&MAIN_GCFLAGS.to_string()));
        }
        for g in ["-gcflags=all=-N -l", "-mod=mod -gcflags=-m", "--gcflags=x"] {
            assert!(!rt_backend_cap_for(g), "{g}");
            assert_eq!(
                strs(&b.args_for(true, g)),
                ["build", "-trimpath", "-o", "app", "."]
            );
        }
        let flags = b
            .command_with_goflags("-gcflags=all=-N")
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(
            !flags.iter().any(|a| a.starts_with("-gcflags")),
            "{flags:?}"
        );
    }

    /// A wasm client compiles its own package without inlining (smaller stack
    /// maps in linear memory, #547 round 2); a native build keeps inlining.
    #[test]
    fn a_wasm_client_compiles_main_without_inlining() {
        let wasm = GoBuild {
            dir: Path::new("/x"),
            target: Target::Wasm,
            jobs: None,
            output: Some(OsStr::new("main.wasm")),
            packages: &["."],
            extra: &[],
        };
        let native = GoBuild {
            target: Target::Native { cgo: false },
            ..wasm.clone()
        };
        assert_eq!(MAIN_GCFLAGS_WASM, "-gcflags=sky-app=-c=2 -dwarf=false -l");
        let w = strs(&wasm.args_for(true, ""));
        assert!(w.contains(&MAIN_GCFLAGS_WASM.to_string()), "{w:?}");
        assert!(!w.contains(&MAIN_GCFLAGS.to_string()), "{w:?}");
        let n = strs(&native.args_for(true, ""));
        assert!(n.contains(&MAIN_GCFLAGS.to_string()), "{n:?}");
        assert!(!n.iter().any(|a| a.ends_with(" -l")), "{n:?}");
        // The user's own -gcflags still wins on a wasm build too.
        assert!(!strs(&wasm.args_for(true, "-gcflags=all=-N -l"))
            .iter()
            .any(|a| a.starts_with("-gcflags")));
    }

    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;

    /// #373: enough memory for the `main` compile plus the reserve → no limit,
    /// so a normal machine keeps today's speed.
    #[test]
    fn enough_memory_sets_no_memory_limit() {
        let need = main_compile_need(5_500_000, Target::Wasm);
        assert_eq!(need, 5_500_000 * MAIN_BYTES_PER_GO_BYTE_WASM);
        assert_eq!(memory_limit_within(need, Some(12 * GB), false), None);
        assert_eq!(
            memory_limit_within(need, Some(need + crate::memory::RESERVE_BYTES), false),
            None
        );
        // Unknown memory keeps Go's default, like the precompress level.
        assert_eq!(memory_limit_within(need, None, false), None);
        // A build that compiles no `main` sets none.
        assert_eq!(memory_limit_within(0, Some(MB), false), None);
    }

    /// #373: short of memory → the available memory less the reserve, never
    /// below the floor.
    #[test]
    fn low_memory_sets_a_memory_limit() {
        let need = main_compile_need(5_500_000, Target::Wasm); // ~2.6 GB
        assert_eq!(
            memory_limit_within(need, Some(3 * GB), false),
            Some(2 * GB),
            "3 GB available, 1 GB reserve"
        );
        assert_eq!(
            memory_limit_within(need, Some(GB + 200 * MB), false),
            Some(MIN_MEMORY_LIMIT_BYTES)
        );
        assert_eq!(memory_limit_value(2 * GB), "2048MiB");
        // The native ratio is the lower one.
        let native = main_compile_need(8_000_000, Target::Native { cgo: false });
        assert_eq!(native, 8_000_000 * MAIN_BYTES_PER_GO_BYTE_NATIVE);
        assert!(native < main_compile_need(8_000_000, Target::Wasm));
    }

    /// #373: a GOMEMLIMIT or GOGC the user set always wins.
    #[test]
    fn a_user_set_gomemlimit_or_gogc_is_never_overridden() {
        assert!(user_sets_gc(Some("3GiB"), None));
        assert!(user_sets_gc(None, Some("50")));
        assert!(user_sets_gc(None, Some("off")));
        assert!(!user_sets_gc(None, None));
        assert!(!user_sets_gc(Some(""), Some(" ")));
        let need = main_compile_need(5_500_000, Target::Wasm);
        assert_eq!(memory_limit_within(need, Some(2 * GB), true), None);
    }

    /// #373: the `go` command carries GOMEMLIMIT only in the low-memory case,
    /// sized from the `main.go` it compiles.
    #[test]
    fn the_go_command_gets_gomemlimit_only_when_memory_is_short() {
        let d = std::env::temp_dir().join(format!("sky-gocmd-memlimit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("main.go"), vec![b'x'; 5_500_000]).unwrap();
        let gomemlimit = |c: &Command| {
            c.get_envs()
                .find(|(k, _)| *k == "GOMEMLIMIT")
                .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        let b = GoBuild {
            dir: &d,
            target: Target::Wasm,
            jobs: None,
            output: Some(OsStr::new("main.wasm")),
            packages: &["."],
            extra: &[],
        };
        let short = b.memory_limit(Some(3 * GB), false);
        assert_eq!(
            short,
            Some((5_500_000 * MAIN_BYTES_PER_GO_BYTE_WASM, 3 * GB, 2 * GB))
        );
        let cmd = b.command_for("", short.map(|(_, _, l)| l));
        assert_eq!(gomemlimit(&cmd).as_deref(), Some("2048MiB"));

        let roomy = b.memory_limit(Some(12 * GB), false);
        assert_eq!(roomy, None);
        assert_eq!(gomemlimit(&b.command_for("", None)), None);

        assert_eq!(b.memory_limit(Some(3 * GB), true), None, "user-set");

        // The cache warm-up compiles no `main`: never a limit.
        let warm = GoBuild {
            packages: &["./rt/..."],
            output: None,
            ..b
        };
        assert_eq!(warm.memory_limit(Some(GB), false), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_trimpath_switch_reads_off_values_only() {
        for v in [None, Some(""), Some("1"), Some("yes"), Some("on")] {
            assert!(trimpath_from(v), "{v:?}");
        }
        for v in ["0", "false", "NO", " off "] {
            assert!(!trimpath_from(Some(v)), "{v}");
        }
    }

    /// N7: a module Sky does not generate is built read-only. `-mod=mod`
    /// there let `go build` rewrite the runtime's own go.mod / go.sum.
    #[test]
    fn a_module_sky_does_not_generate_is_built_read_only() {
        assert_eq!(goflags_readonly_from(""), "-mod=readonly -buildvcs=false");
        assert_eq!(
            goflags_readonly_from("-mod=mod -tags=x"),
            "-tags=x -mod=readonly -buildvcs=false"
        );
        let b = GoBuild {
            dir: Path::new("/x"),
            target: Target::Native { cgo: false },
            jobs: None,
            output: Some(OsStr::new("hub")),
            packages: &["./cmd/sky-hub"],
            extra: &[],
        };
        let flags = b
            .command_readonly()
            .get_envs()
            .find(|(k, _)| *k == "GOFLAGS")
            .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
            .unwrap();
        assert!(flags.contains("-mod=readonly"), "{flags}");
        assert!(!flags.contains("-mod=mod"), "{flags}");
    }

    #[test]
    fn goflags_keep_user_flags_and_force_skys_two() {
        assert_eq!(goflags_from(""), "-mod=mod -buildvcs=false");
        assert_eq!(
            goflags_from("-mod=vendor -tags=x -buildvcs=true"),
            "-tags=x -mod=mod -buildvcs=false"
        );
    }

    #[test]
    fn a_target_with_a_32_bit_int_is_refused() {
        for arch in ["386", "arm", "mips", "mipsle"] {
            let msg = int_width_refusal(arch).expect(arch);
            assert!(
                msg.contains(&format!("GOARCH={arch}")) && msg.contains("Build for arm64 or amd64"),
                "{msg}"
            );
        }
        for arch in [
            "amd64", "arm64", "wasm", "riscv64", "loong64", "ppc64le", "s390x", "mips64",
        ] {
            assert_eq!(int_width_refusal(arch), None, "{arch}");
        }
    }

    #[test]
    fn the_effective_goarch_is_the_env_else_the_host() {
        assert_eq!(effective_goarch(Some("386")), "386");
        assert_eq!(effective_goarch(Some(" wasm ")), "wasm");
        assert_eq!(effective_goarch(Some("")), host_goarch());
        assert_eq!(effective_goarch(None), host_goarch());
    }
}
