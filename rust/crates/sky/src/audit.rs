//! `sky audit` (v0.33.0 P1b): known vulnerabilities in the Go a Sky app
//! builds into, before a deploy.
//!
//! A Sky build writes one Go module (`sky-out/go.mod`; a Sky.Spa app writes a
//! backend and a `js/wasm` frontend module under `.split/`). The module holds
//! the runtime's own Go dependencies and every `sky add` module. `sky audit`
//! checks each generated module with two scanners:
//!
//! * **govulncheck**, symbol level, against the Go toolchain on PATH. A
//!   vulnerability the app's code CALLS fails the audit. Any advisory against
//!   the Go standard library of that toolchain fails it too, and the message
//!   names the Go release that fixes it (the toolchain is refused).
//! * **OSV-Scanner** over the module list (`go.mod`, the versions `go.sum`
//!   pins). A known vulnerability in any required module fails the audit,
//!   called or not. The standard library is left to govulncheck: a `go.mod`
//!   `go` line is a minimum, not the toolchain.
//!
//! Both scanners use the pins of `scripts/ci/supply-chain.sh` (the release
//! gate), checked by `audit_pins_match_the_release_gate` in this file's
//! tests: govulncheck is installed with `go install` at a pinned version after
//! its module hash is checked, and osv-scanner is downloaded from its pinned
//! release URL and refused unless its SHA-256 is the pinned one. They live in
//! the Sky cache (`~/.cache/sky/audit/`), fetched once.
//!
//! The audit never passes when it could not check. No network on the first
//! run, a vulnerability database that does not answer, a host with no pinned
//! scanner: each is a failure that names what is missing. `--offline` checks
//! nothing, says so, and exits non-zero.
//!
//! Every audit writes `sky-out/sky-audit.json` (the verdict and the hash of
//! each `go.mod` it checked), which `sky doctor` reads, offline, to say
//! whether the current build was audited and with what result.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

/// govulncheck: `golang.org/x/vuln` at this version, and its module hash
/// (`go mod download -json`'s `Sum`). Same pin as `scripts/ci/supply-chain.sh`
/// (`GOVULNCHECK_VERSION`, `GOVULNCHECK_SUM`).
pub const GOVULNCHECK_VERSION: &str = "v1.10.0";
pub const GOVULNCHECK_SUM: &str = "h1:W/Im35AGknunDiqBysVe9VoMfaeTJE7lptrD+1s//aE=";

/// osv-scanner: the release, and the SHA-256 of each platform's binary
/// (GitHub's release-asset digest). The `linux-x64` and `darwin-arm64` rows
/// are the release gate's own pins; the others are the same release's other
/// assets, so a developer on any of them can audit.
pub const OSV_VERSION: &str = "2.7.1";
pub const OSV_PINS: &[(&str, &str, &str)] = &[
    (
        "linux-x64",
        "osv-scanner_linux_amd64",
        "fb7dab19a8bd9bbe5c3189f09d4b7ee1820c9553a23bac202648a56efd2f6ee8",
    ),
    (
        "linux-arm64",
        "osv-scanner_linux_arm64",
        "983d22fbad9724514e3fcc6acc83b5fa64c5ffa6b0d9f510028f22c1b223ff81",
    ),
    (
        "darwin-arm64",
        "osv-scanner_darwin_arm64",
        "b22c02877a811c8f78956e8643efa554932b7378f590d13f8e97d4e9448a29f3",
    ),
    (
        "darwin-x64",
        "osv-scanner_darwin_amd64",
        "b8420d5485ba792626315f1bf9a5a2046e971d38eea75bf9090c38852dbc3b1b",
    ),
    (
        "windows-x64",
        "osv-scanner_windows_amd64.exe",
        "7121dcf420aefbbf89a7f0050c4d3094e079ff93afd334dfc96f16b02ec85800",
    ),
    (
        "windows-arm64",
        "osv-scanner_windows_arm64.exe",
        "5f3998b55c9268f8468502bbcb60645038fd5b145ee5e685e6ae2a32e923afc7",
    ),
];

/// The audit record `sky doctor` reads.
pub const RECORD: &str = "sky-out/sky-audit.json";

const SCAN_TIMEOUT: Duration = Duration::from_secs(900);
const FETCH_TIMEOUT: Duration = Duration::from_secs(600);

pub const USAGE: &str =
    "sky audit [project] [--offline] [--no-build] [--ignore <ID>=<YYYY-MM-DD>:<reason>]...
          [--vex <file> [--format openvex|cyclonedx]]
sky audit [project] --licences [--policy <file>] [--no-build]
sky audit [project] --posture [--env-file <file>] [--policy <file>] [--check]

Checks the Go a Sky app builds into for known vulnerabilities:
  govulncheck   (pinned v1.10.0) on each generated Go module: a vulnerability
                the app calls fails, and so does any advisory against the
                standard library of the Go toolchain on PATH (the message
                names the Go release to install)
  osv-scanner   (pinned 2.7.1, SHA-256 checked) over each generated module
                list: a known vulnerability in any required module fails

The generated modules are sky-out/ (and a Sky.Spa app's .split/backend and
.split/frontend), with the runtime's Go dependencies and every `sky add`
module. `sky audit` builds the app first.

  --no-build    audit the modules of the last build, do not build
  --offline     check nothing: report every module as not checked, exit 1
  --ignore <ID>=<YYYY-MM-DD>:<reason>
                set aside the finding with this advisory id (or an alias of
                it) up to and including that UTC day, for that reason. It is
                printed as \"ignored until <date>: <reason>\". Past the date
                the ignore no longer applies and the audit fails, naming it.
                Repeat it for each advisory. `sky verify` takes it too.

  --vex <file>  also write the findings as VEX statements: OpenVEX 0.2.0, or
                CycloneDX 1.6 VEX with --format cyclonedx. A finding the app
                calls is `affected`; one govulncheck finds no call path to is
                `not_affected` (vulnerable_code_not_in_execute_path); one only
                osv-scanner reports is `under_investigation`; an --ignore whose
                advisory no scanner reports is `fixed`. An ignore never changes
                a status: its date and reason go into the statement.

Other checks (one per run; each exits 1 on a finding):
  --licences    the licence of every Go module the build links, from the
                licence file in the Go module cache, against a policy: the
                default allows permissive licences and MPL-2.0, refuses GPL,
                LGPL, AGPL and SSPL, and refuses a module with no licence
  --posture     the app's production security posture, from its builders
                in code and, with --env-file, the NAMES (never the values) in
                a deploy environment file. `sky doc --evidence posture` writes
                the same report as a file. --check is accepted (the gate
                writes nothing either way)
  --policy <file>
                a TOML policy: [licences] allow / deny / unknown, and
                [posture] requirements (console_auth = \"app\", …)

The scanners are fetched once into the Sky cache (~/.cache/sky/audit) and
need network access, as does the vulnerability database. When either cannot
be reached the audit fails and names what is missing; it never passes
without checking. `sky verify` runs the audit as a step, `sky doctor` reports
the last result (sky-out/sky-audit.json).
";

// ── Host and tools ──────────────────────────────────────────────────────────

/// The pin row name for this host (the release gate's naming).
pub fn host_platform() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("linux-x64"),
        ("linux", "aarch64") => Some("linux-arm64"),
        ("macos", "aarch64") => Some("darwin-arm64"),
        ("macos", "x86_64") => Some("darwin-x64"),
        ("windows", "x86_64") => Some("windows-x64"),
        ("windows", "aarch64") => Some("windows-arm64"),
        _ => None,
    }
}

/// `~/.cache/sky/audit` (or `$XDG_CACHE_HOME/sky/audit`).
pub fn tools_dir() -> PathBuf {
    crate::bundled::cache_root().join("audit")
}

fn exe(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

fn sha256_file(p: &Path) -> Option<String> {
    std::fs::read(p)
        .ok()
        .map(|b| crate::db_provision::sha256_hex(&b))
}

/// The pinned osv-scanner, from the cache or downloaded once. A download
/// whose SHA-256 is not the pinned one is removed and refused.
pub fn ensure_osv() -> Result<PathBuf, String> {
    let Some(platform) = host_platform() else {
        return Err(format!(
            "there is no pinned osv-scanner build for {}-{}, so nothing was checked \
             (pinned hosts: {})",
            std::env::consts::OS,
            std::env::consts::ARCH,
            OSV_PINS.iter().map(|p| p.0).collect::<Vec<_>>().join(", ")
        ));
    };
    let (_, asset, sum) = OSV_PINS
        .iter()
        .find(|p| p.0 == platform)
        .copied()
        .expect("every host_platform() value has a pin row");
    let dir = tools_dir().join(format!("osv-scanner-{OSV_VERSION}"));
    let bin = dir.join(exe("osv-scanner"));
    if sha256_file(&bin).as_deref() == Some(sum) {
        return Ok(bin);
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let url =
        format!("https://github.com/google/osv-scanner/releases/download/v{OSV_VERSION}/{asset}");
    let part = dir.join(format!("{asset}.part"));
    let _ = std::fs::remove_file(&part);
    eprintln!(
        "  sky audit: fetching osv-scanner {OSV_VERSION} (pinned by SHA-256) into {}",
        dir.display()
    );
    let mut cmd = Command::new("curl");
    cmd.arg("-fsSL")
        .args(crate::db_provision::CURL_RETRY_ARGS)
        .args(["--max-time", "300", "-o"])
        .arg(&part)
        .arg(&url)
        .stdin(Stdio::null());
    let st = run_status(cmd, FETCH_TIMEOUT).map_err(|e| {
        format!("could not run curl to fetch osv-scanner ({e}); is curl installed?")
    })?;
    if !st {
        let _ = std::fs::remove_file(&part);
        return Err(format!(
            "could not download osv-scanner {OSV_VERSION} from {url}. `sky audit` needs network \
             access once to fetch it, so nothing was checked. Without network, put the binary \
             (SHA-256 {sum}) at {} and run again, or run with --offline to report the app as not checked",
            bin.display()
        ));
    }
    let got = sha256_file(&part).unwrap_or_default();
    if got != sum {
        let _ = std::fs::remove_file(&part);
        return Err(format!(
            "the osv-scanner downloaded from {url} has SHA-256 {got}, not the pinned {sum}; \
             it was removed and nothing was checked"
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("chmod {}: {e}", part.display()))?;
    }
    std::fs::rename(&part, &bin).map_err(|e| format!("move {}: {e}", bin.display()))?;
    Ok(bin)
}

/// The pinned govulncheck, from the cache or installed once with `go install`
/// after the module's hash is checked against the pin (Go's checksum database
/// checks the same hash, so a changed module cannot install under this pin).
pub fn ensure_govulncheck() -> Result<PathBuf, String> {
    let dir = tools_dir().join(format!("govulncheck-{GOVULNCHECK_VERSION}"));
    let bin = dir.join(exe("govulncheck"));
    let stamp = dir.join("pinned-sum");
    if bin.is_file()
        && std::fs::read_to_string(&stamp)
            .map(|s| s.trim() == GOVULNCHECK_SUM)
            .unwrap_or(false)
    {
        return Ok(bin);
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    eprintln!(
        "  sky audit: installing govulncheck {GOVULNCHECK_VERSION} (pinned module hash) into {}",
        dir.display()
    );
    let module = format!("golang.org/x/vuln@{GOVULNCHECK_VERSION}");
    let mut dl = Command::new("go");
    dl.args(["mod", "download", "-json", &module])
        .current_dir(&dir)
        .env("GOFLAGS", "-mod=mod")
        .env("GO111MODULE", "on")
        .stdin(Stdio::null());
    let out = run_output(dl, FETCH_TIMEOUT).map_err(|e| {
        format!("could not run `go mod download` for govulncheck ({e}); is Go on PATH?")
    })?;
    let sum = serde_json::from_slice::<serde_json::Value>(&out.stdout)
        .ok()
        .and_then(|v| v.get("Sum").and_then(|s| s.as_str()).map(String::from));
    match sum {
        Some(s) if s == GOVULNCHECK_SUM => {}
        Some(s) => {
            return Err(format!(
                "{module} has the module hash {s}, not the pinned {GOVULNCHECK_SUM}; \
                 it was not installed and nothing was checked"
            ))
        }
        None => {
            return Err(format!(
                "could not download {module} (`go mod download` failed: {}). `sky audit` needs \
                 network access once to install govulncheck, so nothing was checked. Run with \
                 --offline to report the app as not checked",
                download_failure(&out.stdout, &out.stderr)
            ))
        }
    }
    let mut inst = Command::new("go");
    inst.args([
        "install",
        &format!("golang.org/x/vuln/cmd/govulncheck@{GOVULNCHECK_VERSION}"),
    ])
    .current_dir(&dir)
    .env("GOBIN", &dir)
    .env("GOFLAGS", "-mod=mod")
    .env("CGO_ENABLED", "0")
    .env("GO111MODULE", "on")
    .stdin(Stdio::null());
    let out = run_output(inst, FETCH_TIMEOUT)
        .map_err(|e| format!("could not run `go install` for govulncheck ({e})"))?;
    if !out.status.success() || !bin.is_file() {
        return Err(format!(
            "`go install` of govulncheck {GOVULNCHECK_VERSION} failed: {}; nothing was checked",
            last_line(&out.stderr)
        ));
    }
    std::fs::write(&stamp, GOVULNCHECK_SUM)
        .map_err(|e| format!("write {}: {e}", stamp.display()))?;
    Ok(bin)
}

/// Why a `go mod download -json` failed. Go writes the cause to stdout, as
/// the `Error` field of the module's JSON, and often nothing to stderr (#498),
/// so the JSON comes first and stderr is the fallback.
fn download_failure(stdout: &[u8], stderr: &[u8]) -> String {
    let from_json = serde_json::Deserializer::from_slice(stdout)
        .into_iter::<serde_json::Value>()
        .filter_map(Result::ok)
        .find_map(|v| {
            v.get("Error")
                .and_then(|e| e.as_str())
                .map(|e| e.trim().to_string())
                .filter(|e| !e.is_empty())
        });
    match from_json {
        Some(e) => e,
        None => last_line(stderr),
    }
}

fn last_line(b: &[u8]) -> String {
    let s = String::from_utf8_lossy(b);
    s.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("no output")
        .trim()
        .to_string()
}

/// Run `cmd` to completion with its stdout and stderr in files (no pipe can
/// fill), killing it after `limit`.
fn run_output(mut cmd: Command, limit: Duration) -> Result<std::process::Output, String> {
    let tmp = std::env::temp_dir().join(format!(
        "sky-audit-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
    let (o, e) = (tmp.join("out"), tmp.join("err"));
    let fo = std::fs::File::create(&o).map_err(|x| x.to_string())?;
    let fe = std::fs::File::create(&e).map_err(|x| x.to_string())?;
    cmd.stdout(fo).stderr(fe);
    let mut child = cmd.spawn().map_err(|x| x.to_string())?;
    let start = Instant::now();
    let status = loop {
        match child.try_wait().map_err(|x| x.to_string())? {
            Some(s) => break s,
            None if start.elapsed() > limit => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_dir_all(&tmp);
                return Err(format!("timed out after {} s", limit.as_secs()));
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    let stdout = std::fs::read(&o).unwrap_or_default();
    let stderr = std::fs::read(&e).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

fn run_status(cmd: Command, limit: Duration) -> Result<bool, String> {
    run_output(cmd, limit).map(|o| o.status.success())
}

// ── The generated modules ───────────────────────────────────────────────────

/// One generated Go module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Module {
    pub dir: PathBuf,
    /// The Sky.Spa client module (`GOOS=js GOARCH=wasm`).
    pub wasm: bool,
}

/// The Go modules a build of `root` wrote: `<root>/<out>/go.mod` for each
/// `out` name, and every `sky-out/go.mod` under `.split/` and `.skyapp/`
/// (a Sky.Spa app's backend and frontend). A module under a `frontend`
/// directory is the wasm client.
pub fn generated_modules(root: &Path, out_names: &[&str]) -> Vec<Module> {
    let mut found: Vec<PathBuf> = Vec::new();
    for out in out_names {
        let d = root.join(out);
        if d.join("go.mod").is_file() {
            found.push(d);
        }
    }
    for base in [".split", ".skyapp"] {
        walk_for_sky_out(&root.join(base), 0, &mut found);
    }
    found.sort();
    found.dedup();
    found
        .into_iter()
        .map(|dir| {
            let wasm = dir.components().any(|c| c.as_os_str() == "frontend");
            Module { dir, wasm }
        })
        .collect()
}

fn walk_for_sky_out(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    if depth > 4 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_dir() {
            continue;
        }
        let name = e.file_name();
        if name == "sky-out" && p.join("go.mod").is_file() {
            found.push(p);
        } else if name != "node_modules" && name != ".skydeps" && name != "rt" {
            walk_for_sky_out(&p, depth + 1, found);
        }
    }
}

/// The `["go.dependencies"]` keys of `root/sky.toml` (the `sky add` modules).
fn declared_go_deps(root: &Path) -> Vec<String> {
    let Ok(src) = std::fs::read_to_string(root.join("sky.toml")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut inside = false;
    for line in src.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            let h = t.trim_matches(|c| c == '[' || c == ']').trim_matches('"');
            inside = h == "go.dependencies";
            continue;
        }
        if !inside || t.starts_with('#') {
            continue;
        }
        if let Some((k, _)) = t.split_once('=') {
            let k = k.trim().trim_matches('"');
            if !k.is_empty() {
                out.push(k.to_string());
            }
        }
    }
    out
}

// ── Verdicts (pure, unit-tested) ────────────────────────────────────────────

/// The `bin` directory of the Go toolchain `go` runs in `dir`, after any
/// `GOTOOLCHAIN` switch (`go env GOROOT` names the switched toolchain).
/// `None` when `go` does not answer.
fn toolchain_bin_dir(dir: &Path) -> Option<PathBuf> {
    let mut c = Command::new("go");
    c.args(["env", "GOROOT"])
        .current_dir(dir)
        .stdin(Stdio::null());
    let o = run_output(c, Duration::from_secs(60)).ok()?;
    if !o.status.success() {
        return None;
    }
    let root = String::from_utf8_lossy(&o.stdout).trim().to_string();
    (!root.is_empty()).then(|| Path::new(&root).join("bin"))
}

/// `PATH` with `go_bin` first.
fn path_with_first(go_bin: &Path, path: Option<&std::ffi::OsStr>) -> std::ffi::OsString {
    let mut dirs = vec![go_bin.to_path_buf()];
    if let Some(p) = path {
        dirs.extend(std::env::split_paths(p));
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| go_bin.as_os_str().to_os_string())
}

/// The govulncheck run for the module in `dir`.
///
/// #537: govulncheck learns the language version of the standard library
/// from `go list` run with `GO111MODULE=off` (x/tools `gocommand.GoVersion`),
/// which does not follow a `GOTOOLCHAIN` switch. With Go 1.26 on `PATH` and
/// `GOTOOLCHAIN=go1.27.5` it type-checked the Go 1.27 standard library as Go
/// 1.26, failed to load (`generic method requires go1.27 or later`), and the
/// audit reported NOT CHECKED. The `go` of the toolchain the build uses
/// (`go_bin`, from [`toolchain_bin_dir`]) goes first on its `PATH`, so both
/// `go` runs name the same release.
fn govulncheck_command(bin: &Path, dir: &Path, wasm: bool, go_bin: Option<&Path>) -> Command {
    let mut c = Command::new(bin);
    c.args(["-format", "json", "."])
        .current_dir(dir)
        .env("GOFLAGS", project::go_cmd::goflags())
        .stdin(Stdio::null());
    if let Some(go_bin) = go_bin {
        c.env(
            "PATH",
            path_with_first(go_bin, std::env::var_os("PATH").as_deref()),
        );
    }
    if wasm {
        c.env("GOOS", "js")
            .env("GOARCH", "wasm")
            .env("CGO_ENABLED", "0");
    }
    c
}

/// One govulncheck finding the audit fails on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoFinding {
    pub id: String,
    pub module: String,
    pub version: String,
    pub fixed: Option<String>,
    pub summary: String,
    /// `Parser.ParseUnverified`, for a called finding.
    pub symbol: Option<String>,
}

/// govulncheck's answer for one module.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GoVerdict {
    /// The toolchain govulncheck ran against (`go1.27.3`).
    pub go_version: String,
    /// Advisories against that toolchain's standard library (one per id).
    pub stdlib: Vec<GoFinding>,
    /// Vulnerabilities in other modules the app's code calls (one per id).
    pub called: Vec<GoFinding>,
    /// Vulnerable modules or packages present but not called (one per id).
    pub present: Vec<GoFinding>,
}

/// Read govulncheck's `-format json` stream (concatenated JSON objects).
pub fn govuln_verdict(stream: &str) -> Result<GoVerdict, String> {
    let mut v = GoVerdict::default();
    let mut summaries: std::collections::BTreeMap<String, String> = Default::default();
    let mut raw: Vec<serde_json::Value> = Vec::new();
    for o in serde_json::Deserializer::from_str(stream).into_iter::<serde_json::Value>() {
        let o = o.map_err(|e| format!("govulncheck printed output that is not JSON ({e})"))?;
        if let Some(c) = o.get("config") {
            v.go_version = c
                .get("go_version")
                .and_then(|s| s.as_str())
                .unwrap_or_default()
                .to_string();
        }
        if let Some(osv) = o.get("osv") {
            if let Some(id) = osv.get("id").and_then(|s| s.as_str()) {
                summaries.insert(
                    id.to_string(),
                    osv.get("summary")
                        .and_then(|s| s.as_str())
                        .unwrap_or_default()
                        .to_string(),
                );
            }
        }
        if let Some(f) = o.get("finding") {
            raw.push(f.clone());
        }
    }
    let s = |x: &serde_json::Value, k: &str| x.get(k).and_then(|s| s.as_str()).map(String::from);
    for f in &raw {
        let Some(id) = s(f, "osv") else { continue };
        let Some(t) = f.get("trace").and_then(|t| t.get(0)) else {
            continue;
        };
        let module = s(t, "module").unwrap_or_default();
        let symbol = s(t, "function").map(|func| match s(t, "receiver") {
            Some(r) => format!("{}.{func}", r.trim_start_matches('*')),
            None => func,
        });
        let finding = GoFinding {
            id: id.clone(),
            module: module.clone(),
            version: s(t, "version").unwrap_or_default(),
            fixed: s(f, "fixed_version"),
            summary: summaries.get(&id).cloned().unwrap_or_default(),
            symbol: symbol.clone(),
        };
        let bucket = if module == "stdlib" {
            &mut v.stdlib
        } else if symbol.is_some() {
            &mut v.called
        } else {
            &mut v.present
        };
        match bucket.iter_mut().find(|b| b.id == id) {
            None => bucket.push(finding),
            // Keep the call path when a later line of the same advisory has
            // one (a standard-library advisory is reported at module,
            // package and symbol level): VEX needs to know it is reached.
            Some(b) if b.symbol.is_none() && finding.symbol.is_some() => *b = finding,
            Some(_) => {}
        }
    }
    // A called finding is also reported at module and package level.
    let called: Vec<String> = v.called.iter().map(|c| c.id.clone()).collect();
    v.present.retain(|p| !called.contains(&p.id));
    for b in [&mut v.stdlib, &mut v.called, &mut v.present] {
        b.sort_by(|a, c| a.id.cmp(&c.id));
    }
    Ok(v)
}

/// `v1.27.4` → `go1.27.4`.
pub fn go_release(fixed: &str) -> String {
    format!("go{}", fixed.trim_start_matches('v'))
}

/// Compare two dotted versions (`1.27.4` / `v1.27.10`).
fn version_key(v: &str) -> Vec<u64> {
    v.trim_start_matches('v')
        .trim_start_matches("go")
        .split(|c: char| c == '.' || c == '-')
        .map(|p| p.parse::<u64>().unwrap_or(0))
        .collect()
}

/// The Go release that fixes every standard-library advisory, or `None` when
/// one of them has no fixed release yet.
pub fn toolchain_fix(stdlib: &[GoFinding]) -> Option<String> {
    let mut best: Option<&str> = None;
    for f in stdlib {
        let fx = f.fixed.as_deref()?;
        if best.is_none_or(|b| version_key(fx) > version_key(b)) {
            best = Some(fx);
        }
    }
    best.map(go_release)
}

/// One OSV finding: a vulnerable module version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OsvFinding {
    pub module: String,
    pub version: String,
    /// The group's ids (`GO-2025-3553`, `GHSA-…`), the GO- id first.
    pub ids: Vec<String>,
    pub fixed: Option<String>,
    pub summary: String,
}

/// An OSV record that names a module version its own advisory says is not
/// affected. Each entry is checked by hand against the advisory text, is
/// scoped to one advisory, one module and the versions from `from`, and ends
/// on `until` (UTC), after which the finding fails the audit again.
pub struct RecordError {
    pub id: &'static str,
    pub module: &'static str,
    /// The first version the advisory says is not affected.
    pub from: &'static str,
    pub until: &'static str,
    pub reason: &'static str,
}

/// Known OSV record errors.
pub const RECORD_ERRORS: &[RecordError] = &[RecordError {
    // Published 2026-12-29. GitHub's advisory gives the root `otlptrace`
    // module the range `>= 1.0.0-RC1, < 1.3.0` (the retry code left it in
    // 1.3.0, and otlptracehttp 1.48.0 holds the fix). The OSV record lost the
    // upper bound, so it names every otlptrace version, v1.48.0 included.
    id: "GHSA-fjhj-hvgg-j937",
    module: "go.opentelemetry.io/otel/exporters/otlp/otlptrace",
    from: "v1.3.0",
    until: "2027-01-31",
    reason: "the OSV record has no upper bound for the root otlptrace module; GitHub's \
             advisory says < 1.3.0, and the fix (otlptracehttp v1.48.0) is in this build",
}];

/// The record error that sets `f` aside on the UTC day `today`, if any.
pub fn record_error_for(f: &OsvFinding, today: &str) -> Option<&'static RecordError> {
    RECORD_ERRORS.iter().find(|e| {
        f.ids.iter().any(|i| i == e.id)
            && f.module == e.module
            && version_key(f.version.trim_start_matches('v'))
                >= version_key(e.from.trim_start_matches('v'))
            && today <= e.until
    })
}

/// Read osv-scanner's `--format json` result. The standard library is left
/// out (govulncheck checks the real toolchain).
pub fn osv_verdict(json: &str) -> Result<Vec<OsvFinding>, String> {
    let v: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| format!("osv-scanner printed output that is not JSON ({e})"))?;
    let mut out = Vec::new();
    let empty = Vec::new();
    for r in v
        .get("results")
        .and_then(|r| r.as_array())
        .unwrap_or(&empty)
    {
        for p in r
            .get("packages")
            .and_then(|p| p.as_array())
            .unwrap_or(&empty)
        {
            let pkg = &p["package"];
            let name = pkg["name"].as_str().unwrap_or_default().to_string();
            if name == "stdlib" || name.is_empty() {
                continue;
            }
            // OSV writes a Go module version without its `v`; Go and
            // `sky add` write it with one.
            let raw_version = pkg["version"].as_str().unwrap_or_default();
            let version = if raw_version.is_empty() || raw_version.starts_with('v') {
                raw_version.to_string()
            } else {
                format!("v{raw_version}")
            };
            let vulns = p
                .get("vulnerabilities")
                .and_then(|x| x.as_array())
                .unwrap_or(&empty);
            let mut groups: Vec<Vec<String>> = p
                .get("groups")
                .and_then(|g| g.as_array())
                .unwrap_or(&empty)
                .iter()
                .map(|g| {
                    g["ids"]
                        .as_array()
                        .unwrap_or(&empty)
                        .iter()
                        .filter_map(|i| i.as_str().map(String::from))
                        .collect()
                })
                .collect();
            if groups.is_empty() {
                groups = vulns
                    .iter()
                    .filter_map(|x| x["id"].as_str().map(|s| vec![s.to_string()]))
                    .collect();
            }
            for mut ids in groups {
                ids.sort_by_key(|i| (!i.starts_with("GO-"), i.clone()));
                let mut fixed: Option<String> = None;
                let mut summary = String::new();
                for x in vulns {
                    let id = x["id"].as_str().unwrap_or_default();
                    if !ids.iter().any(|i| i == id) {
                        continue;
                    }
                    if summary.is_empty() {
                        summary = x["summary"].as_str().unwrap_or_default().to_string();
                    }
                    for a in x["affected"].as_array().unwrap_or(&empty) {
                        if a["package"]["name"].as_str() != Some(name.as_str()) {
                            continue;
                        }
                        for rg in a["ranges"].as_array().unwrap_or(&empty) {
                            for ev in rg["events"].as_array().unwrap_or(&empty) {
                                if let Some(fx) = ev["fixed"].as_str() {
                                    if version_key(fx) > version_key(&version)
                                        && fixed
                                            .as_deref()
                                            .is_none_or(|f| version_key(fx) < version_key(f))
                                    {
                                        fixed = Some(fx.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
                out.push(OsvFinding {
                    module: name.clone(),
                    version: version.clone(),
                    ids,
                    fixed,
                    summary,
                });
            }
        }
    }
    Ok(out)
}

// ── The audit ───────────────────────────────────────────────────────────────

/// The audit's result: the lines it printed, the problems it fails on, and
/// what it could not check.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub lines: Vec<String>,
    pub problems: Vec<Problem>,
    pub unchecked: Vec<String>,
    /// Findings an `--ignore` with a date not yet past set aside, each as
    /// `ignored until <date>: <reason>: <finding>`.
    pub ignored: Vec<String>,
    pub modules: usize,
    /// Every advisory the scanners reported, with what is known of its
    /// reach, for `--vex` (#400). Ignores do not remove facts.
    pub facts: Vec<Fact>,
}

/// What a scanner knows of whether the app reaches an advisory's code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reach {
    /// govulncheck found a call path from the app to a vulnerable symbol.
    Called,
    /// govulncheck found the module or package, and no call path.
    NotCalled,
    /// Only osv-scanner reported it (module level, no call analysis).
    Unknown,
}

/// One advisory one scanner reported for one module of one generated module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fact {
    /// The advisory and its aliases, the GO- id first.
    pub ids: Vec<String>,
    /// `stdlib` for the Go standard library.
    pub module: String,
    pub version: String,
    pub fixed: Option<String>,
    pub summary: String,
    pub reach: Reach,
    pub symbol: Option<String>,
}

/// A finding the audit fails on, and the advisories it is about.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Problem {
    /// Each advisory, as its alias group (`GO-2025-3553`, `GHSA-…`). Empty
    /// for a problem no `--ignore` can set aside (an expired ignore).
    pub advisories: Vec<Vec<String>>,
    pub text: String,
}

impl From<&str> for Problem {
    fn from(text: &str) -> Problem {
        Problem {
            advisories: Vec::new(),
            text: text.to_string(),
        }
    }
}

impl Report {
    pub fn passed(&self) -> bool {
        self.modules > 0 && self.problems.is_empty() && self.unchecked.is_empty()
    }
}

fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .map(|r| r.display().to_string())
        .unwrap_or_else(|_| p.display().to_string())
}

fn fix_hint(module: &str, fixed: Option<&str>, declared: &[String]) -> String {
    let Some(fx) = fixed else {
        return "no fixed version yet: remove the dependency or replace it".to_string();
    };
    let fx = if fx.starts_with('v') {
        fx.to_string()
    } else {
        format!("v{fx}")
    };
    if declared
        .iter()
        .any(|d| module == d || d.starts_with(&format!("{module}/")))
    {
        format!("fixed in {fx}: `sky add {module}@{fx}`")
    } else {
        format!(
            "fixed in {fx}: it comes in through the Sky runtime or a `sky add` module; \
             `sky upgrade` to a Sky release that requires it, or update the module that does"
        )
    }
}

/// Audit `modules` (of the project at `root`). Never passes without checking.
pub fn audit_modules(root: &Path, modules: &[Module], offline: bool) -> Report {
    let mut r = Report {
        modules: modules.len(),
        ..Report::default()
    };
    if modules.is_empty() {
        r.unchecked.push(
            "no generated Go module was found (sky-out/go.mod): build the app first".to_string(),
        );
        return r;
    }
    if offline {
        for m in modules {
            r.unchecked.push(format!(
                "{}: not checked (--offline): govulncheck and osv-scanner did not run",
                rel(root, &m.dir)
            ));
        }
        return r;
    }
    let declared = declared_go_deps(root);
    let govulncheck = ensure_govulncheck();
    let osv = ensure_osv();
    for m in modules {
        let label = format!(
            "{}{}",
            rel(root, &m.dir),
            if m.wasm { " (js/wasm)" } else { "" }
        );
        // govulncheck
        match &govulncheck {
            Err(e) => r.unchecked.push(format!("{label}: govulncheck: {e}")),
            Ok(bin) => {
                let go_bin = toolchain_bin_dir(&m.dir);
                let c = govulncheck_command(bin, &m.dir, m.wasm, go_bin.as_deref());
                match run_output(c, SCAN_TIMEOUT) {
                    Err(e) => r
                        .unchecked
                        .push(format!("{label}: govulncheck did not run: {e}")),
                    Ok(o) if !o.status.success() => r.unchecked.push(format!(
                        "{label}: govulncheck could not check it (no network for vuln.go.dev, \
                         or the module does not load): {}",
                        last_line(&o.stderr)
                    )),
                    Ok(o) => match govuln_verdict(&String::from_utf8_lossy(&o.stdout)) {
                        Err(e) => r.unchecked.push(format!("{label}: {e}")),
                        Ok(v) => {
                            for (f, reach) in v
                                .stdlib
                                .iter()
                                .map(|f| {
                                    (
                                        f,
                                        if f.symbol.is_some() {
                                            Reach::Called
                                        } else {
                                            Reach::NotCalled
                                        },
                                    )
                                })
                                .chain(v.called.iter().map(|f| (f, Reach::Called)))
                                .chain(v.present.iter().map(|f| (f, Reach::NotCalled)))
                            {
                                r.facts.push(Fact {
                                    ids: vec![f.id.clone()],
                                    module: f.module.clone(),
                                    version: if f.module == "stdlib" && f.version.is_empty() {
                                        v.go_version.clone()
                                    } else {
                                        f.version.clone()
                                    },
                                    fixed: f.fixed.clone(),
                                    summary: f.summary.clone(),
                                    reach,
                                    symbol: f.symbol.clone(),
                                });
                            }
                            if !v.stdlib.is_empty() {
                                let ids: Vec<&str> =
                                    v.stdlib.iter().map(|f| f.id.as_str()).collect();
                                let fix = match toolchain_fix(&v.stdlib) {
                                    Some(g) => format!(
                                        "install {g} or later (https://go.dev/dl/) and build again"
                                    ),
                                    None => "one of them has no fixed Go release yet".to_string(),
                                };
                                r.problems.push(Problem {
                                    advisories: ids.iter().map(|i| vec![i.to_string()]).collect(),
                                    text: format!(
                                    "{label}: the Go toolchain {} has {} known standard-library \
                                     advisor{} ({}): {fix}",
                                    if v.go_version.is_empty() { "on PATH" } else { &v.go_version },
                                    ids.len(),
                                    if ids.len() == 1 { "y" } else { "ies" },
                                    ids.join(", ")
                                ),
                                });
                            }
                            for f in &v.called {
                                r.problems.push(Problem {
                                    advisories: vec![vec![f.id.clone()]],
                                    text: format!(
                                        "{label}: {} {} {} is called ({}): {}; {}",
                                        f.module,
                                        f.version,
                                        f.id,
                                        f.symbol.as_deref().unwrap_or("?"),
                                        f.summary,
                                        fix_hint(&f.module, f.fixed.as_deref(), &declared)
                                    ),
                                });
                            }
                            for f in &v.present {
                                r.lines.push(format!(
                                    "{label}: note: {} {} {} is present, not called",
                                    f.module, f.version, f.id
                                ));
                            }
                            r.lines.push(format!(
                                "{label}: govulncheck {GOVULNCHECK_VERSION} ran against {}",
                                if v.go_version.is_empty() {
                                    "the Go on PATH".to_string()
                                } else {
                                    v.go_version.clone()
                                }
                            ));
                        }
                    },
                }
            }
        }
        // osv-scanner
        match &osv {
            Err(e) => r.unchecked.push(format!("{label}: osv-scanner: {e}")),
            Ok(bin) => {
                let mut c = Command::new(bin);
                c.args([
                    "scan",
                    "source",
                    "--format",
                    "json",
                    "--no-call-analysis=go",
                    "-L",
                ])
                .arg(m.dir.join("go.mod"))
                .current_dir(&m.dir)
                .stdin(Stdio::null());
                match run_output(c, SCAN_TIMEOUT) {
                    Err(e) => r
                        .unchecked
                        .push(format!("{label}: osv-scanner did not run: {e}")),
                    // 0: no vulnerability, 1: vulnerabilities found. Anything
                    // else (no network for api.osv.dev among them) is no answer.
                    Ok(o) if !matches!(o.status.code(), Some(0) | Some(1)) => {
                        r.unchecked.push(format!(
                            "{label}: osv-scanner could not check it (no network for \
                             api.osv.dev?): {}",
                            last_line(&o.stderr)
                        ))
                    }
                    Ok(o) => match osv_verdict(&String::from_utf8_lossy(&o.stdout)) {
                        Err(e) => r.unchecked.push(format!("{label}: {e}")),
                        Ok(fs) => {
                            if fs.is_empty() && o.status.code() == Some(1) {
                                r.unchecked.push(format!(
                                    "{label}: osv-scanner reported a failure with no finding: {}",
                                    last_line(&o.stderr)
                                ));
                            }
                            let today = project::diagram::today_utc();
                            for f in fs {
                                if let Some(e) = record_error_for(&f, &today) {
                                    r.lines.push(format!(
                                        "{label}: set aside until {}: {} {} has {}: {}",
                                        e.until, f.module, f.version, e.id, e.reason
                                    ));
                                    continue;
                                }
                                r.facts.push(Fact {
                                    ids: f.ids.clone(),
                                    module: f.module.clone(),
                                    version: f.version.clone(),
                                    fixed: f.fixed.clone(),
                                    summary: f.summary.clone(),
                                    reach: Reach::Unknown,
                                    symbol: None,
                                });
                                r.problems.push(Problem {
                                    text: format!(
                                        "{label}: {} {} has {} ({}): {}",
                                        f.module,
                                        f.version,
                                        f.ids.join(" / "),
                                        f.summary,
                                        fix_hint(&f.module, f.fixed.as_deref(), &declared)
                                    ),
                                    // One OSV group: the ids are aliases of one advisory.
                                    advisories: vec![f.ids.clone()],
                                });
                            }
                            r.lines
                                .push(format!("{label}: osv-scanner {OSV_VERSION} checked go.mod"));
                        }
                    },
                }
            }
        }
    }
    r
}

/// `" (N ignored until a date)"` when the report set findings aside.
pub fn ignored_suffix(r: &Report) -> String {
    if r.ignored.is_empty() {
        String::new()
    } else {
        format!(" ({} ignored until a date, listed above)", r.ignored.len())
    }
}

/// Print `r` (indented by `indent`).
pub fn print_report(r: &Report, indent: &str) {
    for l in &r.lines {
        println!("{indent}{l}");
    }
    for i in &r.ignored {
        println!("{indent}{i}");
    }
    for p in &r.problems {
        println!("{indent}VULNERABLE: {}", p.text);
    }
    for u in &r.unchecked {
        println!("{indent}NOT CHECKED: {u}");
    }
}

// ── Ignores ─────────────────────────────────────────────────────────────────

/// One `--ignore <ID>=<YYYY-MM-DD>:<reason>`: the advisory `id` is set aside
/// until the end of `until` (UTC), for `reason`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ignore {
    pub id: String,
    pub until: String,
    pub reason: String,
}

/// `YYYY-MM-DD`, a real day of the Gregorian calendar.
fn valid_date(d: &str) -> bool {
    let b = d.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let num = |r: std::ops::Range<usize>| -> Option<u32> {
        let s = &d[r];
        if s.bytes().all(|c| c.is_ascii_digit()) {
            s.parse().ok()
        } else {
            None
        }
    };
    let (Some(y), Some(m), Some(day)) = (num(0..4), num(5..7), num(8..10)) else {
        return false;
    };
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day)
}

/// Read one `--ignore` value: `<ID>=<YYYY-MM-DD>:<reason>`. Every part is
/// required: an ignore with no expiry or no reason is refused.
pub fn parse_ignore(s: &str) -> Result<Ignore, String> {
    const FORM: &str = "write it as --ignore <ID>=<YYYY-MM-DD>:<reason>, for example \
                        --ignore GO-2025-3553=2027-01-31:\"not reachable from the app\"";
    let Some((id, rest)) = s.split_once('=') else {
        return Err(format!(
            "`--ignore {s}` has no expiry date and no reason; {FORM}"
        ));
    };
    let id = id.trim();
    if id.is_empty() || id.chars().any(|c| c.is_whitespace()) {
        return Err(format!(
            "`--ignore {s}` does not start with an advisory id (GO-…, GHSA-…, CVE-…); {FORM}"
        ));
    }
    let (date, reason) = match rest.split_once(':') {
        Some((d, r)) => (d, r),
        None if valid_date(rest) => return Err(format!("`--ignore {s}` has no reason; {FORM}")),
        None => (rest, ""),
    };
    if !valid_date(date) {
        return Err(format!(
            "`--ignore {s}`: `{date}` is not a date of the form YYYY-MM-DD; {FORM}"
        ));
    }
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(format!("`--ignore {s}` has no reason; {FORM}"));
    }
    Ok(Ignore {
        id: id.to_string(),
        until: date.to_string(),
        reason: reason.to_string(),
    })
}

/// Every `--ignore <value>` and `--ignore=<value>` in `args`, in order.
pub fn ignore_args(args: &[String]) -> Result<Vec<Ignore>, String> {
    let mut out = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let value = if a == "--ignore" {
            match it.next() {
                Some(v) if !v.starts_with('-') => v.as_str(),
                _ => {
                    return Err(
                        "`--ignore` needs a value: --ignore <ID>=<YYYY-MM-DD>:<reason>".into(),
                    )
                }
            }
        } else if let Some(v) = a.strip_prefix("--ignore=") {
            v
        } else {
            continue;
        };
        out.push(parse_ignore(value)?);
    }
    Ok(out)
}

/// Apply `ignores` to `r` on the UTC day `today` (`YYYY-MM-DD`).
///
/// * An ignore applies up to and including its date. A problem is set aside
///   when each of its advisories has an id (or an alias) under a live ignore;
///   it moves to `r.ignored` as `ignored until <date>: <reason>: <finding>`.
/// * An ignore past its date no longer applies, and it is itself a problem
///   that names it, whether or not its finding is still there: an expired
///   ignore must be renewed with a new reason, or removed.
/// * A live ignore that matches no finding is a note, not a failure.
/// * Nothing sets aside a "not checked": an ignore is about a known finding.
pub fn apply_ignores(r: &mut Report, ignores: &[Ignore], today: &str) {
    let (live, expired): (Vec<&Ignore>, Vec<&Ignore>) =
        ignores.iter().partition(|i| i.until.as_str() >= today);
    let mut used: Vec<bool> = vec![false; live.len()];
    let mut kept = Vec::new();
    for p in std::mem::take(&mut r.problems) {
        let mut hits: Vec<usize> = Vec::new();
        let covered = !p.advisories.is_empty()
            && p.advisories.iter().all(|group| {
                match live.iter().position(|i| group.iter().any(|g| *g == i.id)) {
                    Some(k) => {
                        if !hits.contains(&k) {
                            hits.push(k);
                        }
                        true
                    }
                    None => false,
                }
            });
        if covered {
            let why: Vec<String> = hits
                .iter()
                .map(|&k| {
                    used[k] = true;
                    format!("ignored until {}: {}", live[k].until, live[k].reason)
                })
                .collect();
            r.ignored.push(format!("{}: {}", why.join("; "), p.text));
        } else {
            kept.push(p);
        }
    }
    r.problems = kept;
    for i in expired {
        r.problems.push(Problem {
            advisories: Vec::new(),
            text: format!(
                "the ignore of {} expired on {} (reason given: {}), so it no longer applies: \
                 fix the finding, or renew the ignore with a new date and reason",
                i.id, i.until, i.reason
            ),
        });
    }
    for (k, i) in live.iter().enumerate() {
        if !used[k] {
            r.lines.push(format!(
                "note: --ignore {} (until {}) matched no finding; remove it when it is no longer needed",
                i.id, i.until
            ));
        }
    }
}

// ── The record `sky doctor` reads ───────────────────────────────────────────

fn go_mod_hash(dir: &Path) -> String {
    sha256_file(&dir.join("go.mod")).unwrap_or_default()
}

/// Write `sky-out/sky-audit.json` for `root`.
pub fn write_record(root: &Path, modules: &[Module], r: &Report) {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let v = serde_json::json!({
        "version": 1,
        "at": at,
        "passed": r.passed(),
        "modules": modules.iter().map(|m| serde_json::json!({
            "dir": rel(root, &m.dir),
            "go_mod_sha256": go_mod_hash(&m.dir),
        })).collect::<Vec<_>>(),
        "problems": r.problems.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(),
        "ignored": r.ignored,
        "unchecked": r.unchecked,
    });
    let p = root.join(RECORD);
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(&p, serde_json::to_string_pretty(&v).unwrap_or_default());
}

/// What `sky doctor` says about the audit of the current build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DoctorStatus {
    /// The last audit of exactly these modules passed.
    Passed,
    /// The build changed since the last audit: run `sky audit` again.
    Stale(String),
    /// The last audit of these modules failed or could not check.
    Failed(Vec<String>),
}

/// Read the record against the current build. `None` when there is no build
/// or no record (the project was never audited).
pub fn doctor_status(root: &Path) -> Option<DoctorStatus> {
    let modules = generated_modules(root, &["sky-out"]);
    if modules.is_empty() {
        return None;
    }
    // A project that was never audited gets no finding: a fresh scaffold
    // keeps a clean doctor, and `sky verify` (the gate) runs the audit.
    let Ok(src) = std::fs::read_to_string(root.join(RECORD)) else {
        return None;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&src) else {
        return Some(DoctorStatus::Stale(format!("{RECORD} does not parse")));
    };
    let recorded: Vec<(String, String)> = v["modules"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|m| {
            (
                m["dir"].as_str().unwrap_or_default().to_string(),
                m["go_mod_sha256"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    for m in &modules {
        let key = (rel(root, &m.dir), go_mod_hash(&m.dir));
        if !recorded.contains(&key) {
            return Some(DoctorStatus::Stale(format!(
                "{} changed since the last audit",
                rel(root, &m.dir.join("go.mod"))
            )));
        }
    }
    if v["passed"].as_bool() == Some(true) {
        return Some(DoctorStatus::Passed);
    }
    let mut lines: Vec<String> = Vec::new();
    for k in ["problems", "unchecked"] {
        for p in v[k].as_array().cloned().unwrap_or_default() {
            if let Some(s) = p.as_str() {
                lines.push(s.to_string());
            }
        }
    }
    Some(DoctorStatus::Failed(lines))
}

// ── The verb ────────────────────────────────────────────────────────────────

/// The flags of `sky audit`, read once.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Flags {
    pub offline: bool,
    pub no_build: bool,
    pub ignores: Vec<Ignore>,
    /// `--vex <file>`.
    pub vex: Option<String>,
    /// `--format openvex|cyclonedx` (VEX only).
    pub format: Option<String>,
    pub licences: bool,
    pub posture: bool,
    pub policy: Option<String>,
    pub env_file: Option<String>,
    pub check: bool,
    pub project: Option<String>,
}

/// Read the arguments of `sky audit`. `Err` is a usage error (exit 2).
pub fn parse_flags(args: &[String]) -> Result<Flags, String> {
    let mut f = Flags {
        ignores: ignore_args(args)?,
        ..Flags::default()
    };
    let mut it = args.iter();
    let value = |it: &mut std::slice::Iter<'_, String>, flag: &str| -> Result<String, String> {
        match it.next() {
            Some(v) if !v.starts_with("--") => Ok(v.clone()),
            _ => Err(format!("`{flag}` needs a value")),
        }
    };
    while let Some(a) = it.next() {
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let take = |flag: &str, it: &mut std::slice::Iter<'_, String>| -> Result<String, String> {
            match &inline {
                Some(v) => Ok(v.clone()),
                None => value(it, flag),
            }
        };
        match name {
            "--offline" => f.offline = true,
            "--no-build" => f.no_build = true,
            "--check" => f.check = true,
            "--licences" | "--licenses" => f.licences = true,
            "--posture" => f.posture = true,
            "--ignore" => {
                if inline.is_none() {
                    it.next();
                }
            }
            "--vex" => f.vex = Some(take("--vex", &mut it)?),
            "--format" => f.format = Some(take("--format", &mut it)?),
            "--policy" => f.policy = Some(take("--policy", &mut it)?),
            "--env-file" => f.env_file = Some(take("--env-file", &mut it)?),
            s if s.starts_with('-') => return Err(format!("unknown flag `{s}`")),
            _ => {
                if f.project.is_some() {
                    return Err(format!("one project only, not also `{a}`"));
                }
                f.project = Some(a.clone());
            }
        }
    }
    if f.licences && f.posture {
        return Err("--licences and --posture are separate checks: run them one at a time".into());
    }
    if (f.licences || f.posture) && (f.vex.is_some() || !f.ignores.is_empty()) {
        return Err(
            "--vex and --ignore belong to the vulnerability audit, not to --licences or --posture"
                .into(),
        );
    }
    if f.env_file.is_some() && !f.posture {
        return Err("--env-file is read by --posture only".into());
    }
    if f.policy.is_some() && !f.licences && !f.posture {
        return Err("--policy is read by --licences and --posture".into());
    }
    match f.format.as_deref() {
        None => {}
        Some("openvex") | Some("cyclonedx") if f.vex.is_some() => {}
        Some(other) if f.vex.is_some() => {
            return Err(format!(
                "--format {other}: a VEX file is `openvex` (default) or `cyclonedx`"
            ))
        }
        Some(_) => return Err("--format picks the format of the --vex file".into()),
    }
    Ok(f)
}

fn build_app(root: &Path) -> Result<(), String> {
    let sky = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("sky"));
    let mut c = Command::new(sky);
    c.arg("build").current_dir(root).stdin(Stdio::null());
    match run_output(c, Duration::from_secs(3600)) {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )),
        Err(e) => Err(e),
    }
}

/// The licence check of `sky audit --licences` (#400).
#[derive(Clone, Debug, Default)]
pub struct LicenceReport {
    pub lines: Vec<String>,
    pub problems: Vec<String>,
    pub unchecked: Vec<String>,
    pub modules: usize,
}

/// Judge every Go module the last build links, plus the Sky runtime and the
/// Go standard library, with `policy`. A module whose source is not in the
/// module cache is not checked (and the check fails): it never passes on a
/// licence it did not read.
pub fn licence_report(
    root: &Path,
    policy: &crate::licences::Policy,
    modcache: Option<&Path>,
) -> LicenceReport {
    use crate::licences::Verdict;
    let mut r = LicenceReport::default();
    let Some(mc) = modcache else {
        r.unchecked.push(
            "the Go module cache was not found (`go env GOMODCACHE` did not answer): \
             install Go, then run the check again"
                .into(),
        );
        return r;
    };
    let inv = match crate::sbom::collect(root, env!("CARGO_PKG_VERSION"), "", Some(mc), None) {
        Ok(i) => i,
        Err(e) => {
            r.unchecked.push(e);
            return r;
        }
    };
    let mut judged: Vec<(String, Option<String>)> = vec![
        ("sky-runtime".into(), Some(crate::licences::SKY.into())),
        (
            "std (the Go standard library)".into(),
            Some(crate::licences::GO_STDLIB.into()),
        ),
    ];
    for m in &inv.modules {
        let dir = match &m.replaced_by {
            Some(rb) => {
                let mut parts = rb.split_whitespace();
                let p = parts.next().unwrap_or_default();
                match parts.next() {
                    Some(v) if v != "(devel)" => crate::licences::module_dir(mc, p, v),
                    _ => root.join("sky-out").join(p),
                }
            }
            None => crate::licences::module_dir(mc, &m.path, &m.version),
        };
        if !dir.is_dir() {
            r.unchecked.push(format!(
                "{}@{}: its source is not in the Go module cache, so its licence was not read: \
                 run `sky install` (or `go mod download` in sky-out) and check again",
                m.path, m.version
            ));
            continue;
        }
        judged.push((format!("{}@{}", m.path, m.version), m.licence.clone()));
    }
    r.modules = judged.len();
    let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
    for (name, lic) in &judged {
        let module = name.split('@').next().unwrap_or(name);
        *counts
            .entry(lic.clone().unwrap_or_else(|| "no licence found".into()))
            .or_default() += 1;
        match policy.judge(module, lic.as_deref()) {
            Verdict::Allowed => {}
            Verdict::Denied(id) => r.problems.push(format!(
                "{name}: {id} is on the deny list: remove or replace the module"
            )),
            Verdict::NotAllowed(id) => r.problems.push(format!(
                "{name}: {id} is not on the allow list: add it to [licences] allow in the \
                 policy if your organisation accepts it, or replace the module"
            )),
            Verdict::Unknown => r.problems.push(format!(
                "{name}: no licence file with a known licence text: read the module's terms, \
                 then list it under [licences] unknown in the policy, or replace it"
            )),
        }
    }
    for (lic, n) in counts {
        r.lines.push(format!("{n} module(s): {lic}"));
    }
    r
}

pub fn cmd_audit(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("sky audit: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let root = match &flags.project {
        Some(p) => PathBuf::from(p),
        None => cwd.clone(),
    };
    let root = root.canonicalize().unwrap_or(root);
    if !root.join("sky.toml").is_file() {
        eprintln!(
            "sky audit: {} has no sky.toml (run it in a project)",
            root.display()
        );
        return ExitCode::from(2);
    }
    let policy = match crate::policy::load(flags.policy.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("sky audit: {e}");
            return ExitCode::from(2);
        }
    };
    if flags.posture {
        return crate::posture::cmd_audit(&root, flags.env_file.as_deref(), policy.as_ref());
    }
    if flags.licences {
        let lp = match policy.as_ref().map(crate::licences::Policy::from_tables) {
            None => crate::licences::Policy::default(),
            Some(Ok(p)) => p,
            Some(Err(e)) => {
                eprintln!("sky audit: --policy: {e}");
                return ExitCode::from(2);
            }
        };
        println!("sky audit --licences — {}", root.display());
        if !flags.no_build && !flags.offline {
            println!("  building the app (the check reads the modules its binaries link)…");
            if let Err(e) = build_app(&root) {
                println!("{e}");
                println!("\n✗ licences: the app does not build, so nothing was checked");
                return ExitCode::FAILURE;
            }
        }
        let r = licence_report(&root, &lp, crate::licences::go_modcache().as_deref());
        for l in &r.lines {
            println!("  {l}");
        }
        for p in &r.problems {
            println!("  REFUSED: {p}");
        }
        for u in &r.unchecked {
            println!("  NOT CHECKED: {u}");
        }
        println!();
        return if !r.problems.is_empty() {
            println!(
                "✗ licences: {} module(s) refused by the policy",
                r.problems.len()
            );
            ExitCode::FAILURE
        } else if !r.unchecked.is_empty() || r.modules == 0 {
            println!(
                "✗ licences: NOT CHECKED ({} item(s) above)",
                r.unchecked.len()
            );
            ExitCode::FAILURE
        } else {
            println!(
                "✓ licences: {} module(s), every licence allowed by the policy",
                r.modules
            );
            ExitCode::SUCCESS
        };
    }
    println!("sky audit — {}", root.display());
    if !flags.no_build && !flags.offline {
        println!("  building the app (the audit checks the Go it generates)…");
        if let Err(e) = build_app(&root) {
            println!("{e}");
            println!("\n✗ audit: the app does not build, so nothing was checked");
            return ExitCode::FAILURE;
        }
    }
    let modules = generated_modules(&root, &["sky-out"]);
    let mut r = audit_modules(&root, &modules, flags.offline);
    let today = project::diagram::today_utc();
    let checked_everything = r.unchecked.is_empty() && r.modules > 0;
    apply_ignores(&mut r, &flags.ignores, &today);
    write_record(&root, &modules, &r);
    print_report(&r, "  ");
    if let Some(path) = &flags.vex {
        let st = crate::vex::statements(&r.facts, &flags.ignores, &today, checked_everything);
        let dir_base = root
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("app")
            .to_string();
        let product = crate::vex::Product {
            name: project::sky_toml_project_key(&root, "name", &dir_base),
            version: project::sky_toml_project_key(&root, "version", "0.0.0"),
        };
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let ts = project::build_stamp::rfc3339_utc(secs);
        let text = if flags.format.as_deref() == Some("cyclonedx") {
            crate::vex::cyclonedx(&st, &product, env!("CARGO_PKG_VERSION"), &ts)
        } else {
            crate::vex::openvex(&st, &product, env!("CARGO_PKG_VERSION"), &ts)
        };
        match std::fs::write(path, &text) {
            Ok(()) => println!("  wrote {} VEX statement(s) to {path}", st.len()),
            Err(e) => {
                eprintln!("sky audit: could not write {path}: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    println!();
    if r.passed() {
        println!(
            "✓ audit passed: {} Go module(s), no known vulnerability{}",
            r.modules,
            ignored_suffix(&r)
        );
        ExitCode::SUCCESS
    } else if r.problems.is_empty() {
        println!(
            "✗ audit: NOT CHECKED ({} item(s) above); a gate that could not check has not passed",
            r.unchecked.len()
        );
        ExitCode::FAILURE
    } else {
        println!(
            "✗ audit failed: {} known vulnerabilit{}",
            r.problems.len(),
            if r.problems.len() == 1 { "y" } else { "ies" }
        );
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A known OSV record error sets aside only its advisory, its module and
    /// the versions its advisory clears, and only until its date.
    #[test]
    fn a_record_error_sets_aside_only_what_it_names() {
        let f = |id: &str, module: &str, version: &str| OsvFinding {
            module: module.into(),
            version: version.into(),
            ids: vec![id.into()],
            fixed: None,
            summary: String::new(),
        };
        let root = "go.opentelemetry.io/otel/exporters/otlp/otlptrace";
        assert!(
            record_error_for(&f("GHSA-fjhj-hvgg-j937", root, "v1.48.0"), "2026-12-30").is_some()
        );
        // An affected version, another module, another advisory, a past date.
        assert!(
            record_error_for(&f("GHSA-fjhj-hvgg-j937", root, "v1.2.0"), "2026-12-30").is_none()
        );
        assert!(record_error_for(
            &f(
                "GHSA-fjhj-hvgg-j937",
                &format!("{root}/otlptracehttp"),
                "v1.47.0"
            ),
            "2026-12-30"
        )
        .is_none());
        assert!(
            record_error_for(&f("GHSA-xxxx-xxxx-xxxx", root, "v1.48.0"), "2026-12-30").is_none()
        );
        assert!(
            record_error_for(&f("GHSA-fjhj-hvgg-j937", root, "v1.48.0"), "2027-02-01").is_none()
        );
    }

    /// #537: govulncheck runs with the switched toolchain's `go` first on
    /// `PATH`, so its `GO111MODULE=off` version probe names the same release
    /// as the build.
    #[test]
    fn govulncheck_runs_with_the_switched_toolchain_first_on_path() {
        let go_bin = Path::new("/toolchains/go1.27.5/bin");
        let c = govulncheck_command(
            Path::new("/cache/govulncheck"),
            Path::new("/app/sky-out"),
            false,
            Some(go_bin),
        );
        let path = c
            .get_envs()
            .find(|(k, _)| *k == "PATH")
            .and_then(|(_, v)| v)
            .expect("PATH is set for govulncheck");
        let first = std::env::split_paths(path).next();
        assert_eq!(first.as_deref(), Some(go_bin));
        let joined = path_with_first(go_bin, Some(std::ffi::OsStr::new("/usr/bin:/bin")));
        let dirs: Vec<PathBuf> = std::env::split_paths(&joined).collect();
        assert_eq!(
            dirs,
            vec![
                go_bin.to_path_buf(),
                PathBuf::from("/usr/bin"),
                PathBuf::from("/bin")
            ]
        );
        // No toolchain answer: PATH is left as it is.
        let c = govulncheck_command(Path::new("/g"), Path::new("/d"), true, None);
        assert!(c.get_envs().all(|(k, _)| k != "PATH"));
    }

    /// #498: `go mod download -json` writes its failure to stdout as the
    /// `Error` field and nothing to stderr. The message names that cause, not
    /// "no output"; stderr is the fallback when the JSON has no `Error`.
    #[test]
    fn a_go_mod_download_failure_names_the_json_error() {
        let stdout = br#"{"Path":"golang.org/x/vuln","Version":"v1.10.0","Error":"golang.org/x/vuln@v1.10.0: module lookup disabled by GOPROXY=off"}"#;
        assert_eq!(
            download_failure(stdout, b""),
            "golang.org/x/vuln@v1.10.0: module lookup disabled by GOPROXY=off"
        );
        let pretty =
            b"{\n\t\"Path\": \"golang.org/x/vuln\",\n\t\"Error\": \"dial tcp: i/o timeout\"\n}\n";
        assert_eq!(download_failure(pretty, b""), "dial tcp: i/o timeout");
        assert_eq!(
            download_failure(b"", b"go: first\ngo: the cause\n"),
            "go: the cause"
        );
        assert_eq!(download_failure(b"not json", b""), "no output");
    }

    fn flags(a: &[&str]) -> Result<Flags, String> {
        parse_flags(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    /// #400 / #401: the checks are chosen by one flag each, their own flags
    /// belong to them, and a misplaced flag is a usage error, not ignored.
    #[test]
    fn audit_flags_choose_one_check_and_refuse_misplaced_flags() {
        let f = flags(&["--vex", "v.json", "--format=cyclonedx", "--no-build"]).unwrap();
        assert_eq!(f.vex.as_deref(), Some("v.json"));
        assert_eq!(f.format.as_deref(), Some("cyclonedx"));
        let f = flags(&["--licences", "--policy", "p.toml", "app"]).unwrap();
        assert!(f.licences && f.project.as_deref() == Some("app"));
        assert!(flags(&["--licenses"]).unwrap().licences);
        let f = flags(&["--posture", "--env-file", ".env.prod", "--check"]).unwrap();
        assert!(f.posture && f.check && f.env_file.as_deref() == Some(".env.prod"));
        for bad in [
            &["--licences", "--posture"][..],
            &["--vex"],
            &["--format", "cyclonedx"],
            &["--vex", "v.json", "--format", "spdx"],
            &["--env-file", ".env"],
            &["--policy", "p.toml"],
            &["--licences", "--vex", "v.json"],
            &["--posture", "--ignore", "GO-1=2027-01-01:x"],
            &["--vexx", "v.json"],
        ] {
            assert!(flags(bad).is_err(), "{bad:?} must be a usage error");
        }
    }

    /// The pins are the release gate's: a bump of one without the other is a
    /// test failure, not a silent split between what CI and `sky audit` trust.
    #[test]
    fn audit_pins_match_the_release_gate() {
        let script = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/ci/supply-chain.sh"),
        )
        .expect("read scripts/ci/supply-chain.sh");
        assert!(
            script.contains(&format!("GOVULNCHECK_VERSION={GOVULNCHECK_VERSION}\n")),
            "govulncheck version differs from scripts/ci/supply-chain.sh"
        );
        assert!(
            script.contains(&format!("GOVULNCHECK_SUM='{GOVULNCHECK_SUM}'")),
            "govulncheck module hash differs from scripts/ci/supply-chain.sh"
        );
        let mut shared = 0;
        for line in script.lines().filter(|l| l.starts_with("osv-scanner ")) {
            let f: Vec<&str> = line.split_whitespace().collect();
            assert_eq!(f[1], OSV_VERSION, "osv-scanner version: {line}");
            let (_, asset, sum) = OSV_PINS
                .iter()
                .find(|p| p.0 == f[2])
                .unwrap_or_else(|| panic!("no audit pin for the gate's {}", f[2]));
            assert!(
                f[3].ends_with(&format!("/v{OSV_VERSION}/{asset}")),
                "{line}"
            );
            assert_eq!(f[4], *sum, "osv-scanner SHA-256 for {}", f[2]);
            shared += 1;
        }
        assert!(shared >= 2, "the gate's osv-scanner pins were not found");
    }

    #[test]
    fn every_host_platform_has_a_pin() {
        for p in [
            "linux-x64",
            "linux-arm64",
            "darwin-arm64",
            "darwin-x64",
            "windows-x64",
            "windows-arm64",
        ] {
            assert!(OSV_PINS.iter().any(|x| x.0 == p), "{p}");
        }
        for (_, _, sum) in OSV_PINS {
            assert_eq!(sum.len(), 64);
            assert!(sum.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }

    // A trimmed real govulncheck v1.10.0 stream: a called golang-jwt/jwt/v4
    // finding (with its module and package level rows) and two stdlib
    // advisories of go1.27.3.
    const GOVULN: &str = r#"{"config":{"protocol_version":"v1.0.0","scanner_name":"govulncheck","scanner_version":"v1.10.0","go_version":"go1.27.3","scan_level":"symbol"}}
{"osv":{"id":"GO-2025-3553","summary":"Excessive memory allocation during header parsing in github.com/golang-jwt/jwt"}}
{"osv":{"id":"GO-2026-6859","summary":"net/http header issue"}}
{"osv":{"id":"GO-2026-7000","summary":"crypto issue"}}
{"finding":{"osv":"GO-2025-3553","fixed_version":"v4.5.2","trace":[{"module":"github.com/golang-jwt/jwt/v4","version":"v4.5.1"}]}}
{"finding":{"osv":"GO-2025-3553","fixed_version":"v4.5.2","trace":[{"module":"github.com/golang-jwt/jwt/v4","version":"v4.5.1","package":"github.com/golang-jwt/jwt/v4"}]}}
{"finding":{"osv":"GO-2025-3553","fixed_version":"v4.5.2","trace":[{"module":"github.com/golang-jwt/jwt/v4","version":"v4.5.1","package":"github.com/golang-jwt/jwt/v4","function":"ParseUnverified","receiver":"*Parser"},{"module":"sky-app","package":"sky-app","function":"main"}]}}
{"finding":{"osv":"GO-2026-6859","fixed_version":"v1.27.4","trace":[{"module":"stdlib","version":"v1.27.3","package":"net/http","function":"Get","receiver":"Header"}]}}
{"finding":{"osv":"GO-2026-7000","fixed_version":"v1.27.10","trace":[{"module":"stdlib","version":"v1.27.3"}]}}
{"finding":{"osv":"GO-2024-1111","fixed_version":"v1.2.0","trace":[{"module":"example.com/other","version":"v1.1.0","package":"example.com/other"}]}}
"#;

    #[test]
    fn govulncheck_findings_split_into_toolchain_called_and_present() {
        let v = govuln_verdict(GOVULN).unwrap();
        assert_eq!(v.go_version, "go1.27.3");
        assert_eq!(v.called.len(), 1, "{v:?}");
        assert_eq!(v.called[0].id, "GO-2025-3553");
        assert_eq!(
            v.called[0].symbol.as_deref(),
            Some("Parser.ParseUnverified")
        );
        assert_eq!(v.called[0].fixed.as_deref(), Some("v4.5.2"));
        assert_eq!(
            v.present.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["GO-2024-1111"],
            "a called id is not also listed as present"
        );
        assert_eq!(v.stdlib.len(), 2);
        // The fix is the newest fixed release, compared as numbers (1.27.10 > 1.27.4).
        assert_eq!(toolchain_fix(&v.stdlib).as_deref(), Some("go1.27.10"));
    }

    #[test]
    fn a_stdlib_advisory_with_no_fix_has_no_toolchain_fix() {
        let f = GoFinding {
            id: "GO-1".into(),
            module: "stdlib".into(),
            version: "v1.27.3".into(),
            fixed: None,
            summary: String::new(),
            symbol: None,
        };
        assert_eq!(toolchain_fix(&[f]), None);
    }

    #[test]
    fn govulncheck_output_that_is_not_json_is_an_error() {
        assert!(govuln_verdict("loading packages: boom").is_err());
    }

    // A trimmed real osv-scanner 2.7.1 result for golang-jwt/jwt/v4 v4.5.1.
    const OSV: &str = r#"{"results":[{"source":{"path":"/x/sky-out/go.mod","type":"lockfile"},"packages":[
{"package":{"name":"github.com/golang-jwt/jwt/v4","version":"4.5.1","ecosystem":"Go"},
 "vulnerabilities":[
  {"id":"GHSA-mh63-6h87-95cp","summary":"jwt-go allows excessive memory allocation during header parsing","affected":[{"package":{"name":"github.com/golang-jwt/jwt/v4"},"ranges":[{"events":[{"introduced":"0"},{"fixed":"4.5.2"}]}]}]},
  {"id":"GO-2025-3553","summary":"Excessive memory allocation during header parsing in github.com/golang-jwt/jwt","affected":[{"package":{"name":"github.com/golang-jwt/jwt"},"ranges":[{"events":[{"introduced":"0"}]}]},{"package":{"name":"github.com/golang-jwt/jwt/v4"},"ranges":[{"events":[{"introduced":"0"},{"fixed":"4.5.2"}]}]}]}],
 "groups":[{"ids":["GHSA-mh63-6h87-95cp","GO-2025-3553"]}]},
{"package":{"name":"stdlib","version":"1.26.0","ecosystem":"Go"},"vulnerabilities":[{"id":"GO-2026-1"}],"groups":[{"ids":["GO-2026-1"]}]}
]}]}"#;

    #[test]
    fn osv_findings_group_ids_name_the_fix_and_leave_out_stdlib() {
        let fs = osv_verdict(OSV).unwrap();
        assert_eq!(fs.len(), 1, "{fs:?}");
        assert_eq!(fs[0].module, "github.com/golang-jwt/jwt/v4");
        assert_eq!(fs[0].version, "v4.5.1");
        assert_eq!(fs[0].ids, ["GO-2025-3553", "GHSA-mh63-6h87-95cp"]);
        assert_eq!(fs[0].fixed.as_deref(), Some("4.5.2"));
        assert_eq!(
            fix_hint(
                &fs[0].module,
                fs[0].fixed.as_deref(),
                &["github.com/golang-jwt/jwt/v4".into()]
            ),
            "fixed in v4.5.2: `sky add github.com/golang-jwt/jwt/v4@v4.5.2`"
        );
        assert!(fix_hint(&fs[0].module, Some("4.5.2"), &[]).contains("sky upgrade"));
        assert!(osv_verdict(r#"{"results":[]}"#).unwrap().is_empty());
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sky-audit-unit-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn no_module_and_offline_are_not_checked_never_passed() {
        let d = scratch("unchecked");
        let r = audit_modules(&d, &[], false);
        assert!(!r.passed() && r.unchecked.len() == 1, "{r:?}");
        std::fs::create_dir_all(d.join("sky-out")).unwrap();
        std::fs::write(d.join("sky-out/go.mod"), "module sky-app\n").unwrap();
        let m = generated_modules(&d, &["sky-out"]);
        let r = audit_modules(&d, &m, true);
        assert!(!r.passed(), "{r:?}");
        assert!(r.unchecked[0].contains("not checked (--offline)"), "{r:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn generated_modules_find_the_spa_backend_and_wasm_frontend() {
        let d = scratch("modules");
        for m in [
            "sky-out",
            ".split/backend/sky-out",
            ".split/frontend/sky-out",
        ] {
            std::fs::create_dir_all(d.join(m)).unwrap();
            std::fs::write(d.join(m).join("go.mod"), "module sky-app\n").unwrap();
        }
        // The runtime copy inside a module is not a module of its own.
        std::fs::create_dir_all(d.join(".split/backend/sky-out/rt/sky-out")).unwrap();
        std::fs::write(d.join(".split/backend/sky-out/rt/sky-out/go.mod"), "x").unwrap();
        let m = generated_modules(&d, &["sky-out"]);
        let shown: Vec<(String, bool)> = m.iter().map(|m| (rel(&d, &m.dir), m.wasm)).collect();
        assert_eq!(
            shown,
            [
                (".split/backend/sky-out".to_string(), false),
                (".split/frontend/sky-out".to_string(), true),
                ("sky-out".to_string(), false),
            ]
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_doctor_reads_the_record_against_the_current_build() {
        let d = scratch("record");
        assert_eq!(doctor_status(&d), None, "no build, nothing to say");
        std::fs::create_dir_all(d.join("sky-out")).unwrap();
        std::fs::write(d.join("sky-out/go.mod"), "module sky-app\n").unwrap();
        assert_eq!(doctor_status(&d), None, "never audited, nothing to say");
        let m = generated_modules(&d, &["sky-out"]);
        let failed = Report {
            modules: 1,
            problems: vec!["sky-out: x v1 has GO-1".into()],
            ..Report::default()
        };
        write_record(&d, &m, &failed);
        assert_eq!(
            doctor_status(&d),
            Some(DoctorStatus::Failed(vec!["sky-out: x v1 has GO-1".into()]))
        );
        write_record(
            &d,
            &m,
            &Report {
                modules: 1,
                ..Report::default()
            },
        );
        assert_eq!(doctor_status(&d), Some(DoctorStatus::Passed));
        // A new build with another module list is not covered by the record.
        std::fs::write(d.join("sky-out/go.mod"), "module sky-app\n\nrequire x v2\n").unwrap();
        assert!(matches!(doctor_status(&d), Some(DoctorStatus::Stale(_))));
        let _ = std::fs::remove_dir_all(&d);
    }

    fn ig(id: &str, until: &str, reason: &str) -> Ignore {
        Ignore {
            id: id.into(),
            until: until.into(),
            reason: reason.into(),
        }
    }

    #[test]
    fn an_ignore_needs_an_id_a_real_date_and_a_reason() {
        assert_eq!(
            parse_ignore("GO-2025-3553=2027-01-31:no fix upstream; not reachable").unwrap(),
            ig(
                "GO-2025-3553",
                "2027-01-31",
                "no fix upstream; not reachable"
            )
        );
        // A reason may hold a colon or an equals sign.
        assert_eq!(
            parse_ignore("GHSA-x=2027-02-28:see a=b: c").unwrap().reason,
            "see a=b: c"
        );
        for bad in [
            "GO-1",                // no date, no reason
            "GO-1=2027-01-31",     // no reason
            "GO-1=2027-01-31:",    // empty reason
            "GO-1=2027-01-31:   ", // blank reason
            "=2027-01-31:why",     // no id
            "GO-1=2027-1-31:why",  // not YYYY-MM-DD
            "GO-1=2027-02-30:why", // not a day of the calendar
            "GO-1=2026-13-01:why", // no month 13
            "GO-1=31-01-2027:why", // wrong order
            "GO-1=2027-01-31why",  // no colon
            "GO 1=2027-01-31:why", // an id has no space
        ] {
            assert!(parse_ignore(bad).is_err(), "{bad} should be refused");
        }
        assert!(parse_ignore("GO-1=2028-02-29:leap day").is_ok());
        assert!(parse_ignore("GO-1=2027-02-29:no leap day").is_err());
    }

    #[test]
    fn ignore_flags_take_both_spellings_and_refuse_a_missing_value() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            ignore_args(&a(&[
                "--ignore",
                "GO-1=2027-01-31:a",
                "proj",
                "--ignore=GO-2=2027-02-01:b"
            ]))
            .unwrap(),
            vec![ig("GO-1", "2027-01-31", "a"), ig("GO-2", "2027-02-01", "b")]
        );
        assert!(ignore_args(&a(&["--ignore"])).is_err());
        assert!(ignore_args(&a(&["--ignore", "--offline"])).is_err());
        assert!(ignore_args(&a(&["--ignore=GO-1"])).is_err());
    }

    fn problem(ids: &[&[&str]], text: &str) -> Problem {
        Problem {
            advisories: ids
                .iter()
                .map(|g| g.iter().map(|i| i.to_string()).collect())
                .collect(),
            text: text.into(),
        }
    }

    #[test]
    fn a_live_ignore_sets_a_finding_aside_and_says_until_when_and_why() {
        let mut r = Report {
            modules: 1,
            problems: vec![
                problem(
                    &[&["GO-2025-3553", "GHSA-mh63"]],
                    "sky-out: jwt v4.5.1 has GO-2025-3553",
                ),
                problem(&[&["GO-2026-1"]], "sky-out: other v1 has GO-2026-1"),
            ],
            ..Report::default()
        };
        // An alias of the group is enough; the last day of `until` still applies.
        apply_ignores(
            &mut r,
            &[ig("GHSA-mh63", "2026-12-04", "not reachable")],
            "2026-12-04",
        );
        assert_eq!(
            r.problems,
            vec![problem(
                &[&["GO-2026-1"]],
                "sky-out: other v1 has GO-2026-1"
            )]
        );
        assert_eq!(
            r.ignored,
            vec!["ignored until 2026-12-04: not reachable: sky-out: jwt v4.5.1 has GO-2025-3553"]
        );
        assert!(!r.passed());
        apply_ignores(
            &mut r,
            &[ig("GO-2026-1", "2027-01-01", "waiting for v2")],
            "2026-12-04",
        );
        assert!(r.passed(), "{r:?}");
        assert_eq!(r.ignored.len(), 2);
    }

    #[test]
    fn a_toolchain_problem_is_set_aside_only_when_every_advisory_is_ignored() {
        let toolchain = problem(&[&["GO-A"], &["GO-B"]], "sky-out: the Go toolchain has 2");
        let mut r = Report {
            modules: 1,
            problems: vec![toolchain.clone()],
            ..Report::default()
        };
        apply_ignores(&mut r, &[ig("GO-A", "2027-01-01", "a")], "2026-12-04");
        assert_eq!(r.problems, vec![toolchain]);
        apply_ignores(
            &mut r,
            &[ig("GO-A", "2027-01-01", "a"), ig("GO-B", "2027-02-01", "b")],
            "2026-12-04",
        );
        assert!(r.problems.is_empty(), "{r:?}");
        assert_eq!(
            r.ignored,
            vec!["ignored until 2027-01-01: a; ignored until 2027-02-01: b: sky-out: the Go toolchain has 2"]
        );
    }

    #[test]
    fn an_expired_ignore_no_longer_applies_and_fails_the_audit_naming_it() {
        let mut r = Report {
            modules: 1,
            problems: vec![problem(&[&["GO-1"]], "sky-out: x v1 has GO-1")],
            ..Report::default()
        };
        apply_ignores(
            &mut r,
            &[ig("GO-1", "2026-12-03", "old reason")],
            "2026-12-04",
        );
        assert!(r.ignored.is_empty());
        assert_eq!(r.problems.len(), 2, "{r:?}");
        assert!(r
            .problems
            .iter()
            .any(|p| p.text == "sky-out: x v1 has GO-1"));
        let expired = &r
            .problems
            .iter()
            .find(|p| p.text != "sky-out: x v1 has GO-1")
            .unwrap()
            .text;
        assert!(
            expired.contains("GO-1")
                && expired.contains("expired on 2026-12-03")
                && expired.contains("old reason"),
            "{expired}"
        );
        // An expired ignore fails the audit even when its finding is gone.
        let mut clean = Report {
            modules: 1,
            ..Report::default()
        };
        apply_ignores(
            &mut clean,
            &[ig("GO-9", "2026-01-01", "gone")],
            "2026-12-04",
        );
        assert!(!clean.passed());
        // An expired ignore cannot itself be ignored.
        assert!(clean.problems[0].advisories.is_empty());
    }

    #[test]
    fn an_ignore_that_matches_nothing_is_a_note_and_does_not_hide_not_checked() {
        let mut r = Report {
            modules: 1,
            unchecked: vec!["sky-out: not checked (--offline)".into()],
            ..Report::default()
        };
        apply_ignores(&mut r, &[ig("GO-1", "2027-01-01", "x")], "2026-12-04");
        assert!(!r.passed());
        assert!(
            r.lines
                .iter()
                .any(|l| l.contains("GO-1") && l.contains("matched no finding")),
            "{r:?}"
        );
    }
}
