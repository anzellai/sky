//! The Go toolchain Sky builds with: the one source of truth.
//!
//! Two floors live here.
//!
//! * The **language floor** ([`LANGUAGE_FLOOR`], [`GO_MOD_DIRECTIVE`]): the
//!   `go` line of `runtime-go/go.mod` and of every generated app's `go.mod`.
//! * The **secure floor** ([`SECURE_FLOOR`]): for each supported Go minor, the
//!   first patch release without a known stdlib flaw in what a Sky app uses.
//!   `sky build` / `check` / `run` / `test` / `watch` refuse an older Go, and
//!   `sky doctor` reports it. No environment variable or flag weakens it.
//!
//! The newest entry of [`SECURE_FLOOR`] is also the `toolchain` line of
//! `runtime-go/go.mod`, which CI builds with (`go-version-file`). A test below
//! keeps the two equal. A generated app's `go.mod` drops that `toolchain` line
//! ([`app_go_mod`]), so a Go on an older supported minor builds the app with
//! itself and never downloads a newer toolchain.

use std::ffi::OsStr;

/// The advisories that set the current secure floor (v0.33.4; v0.33.2 set
/// it for GO-2026-6859).
pub const ADVISORY: &str =
    "GO-2026-7037, GO-2026-7038, GO-2026-7039, GO-2026-7049, GO-2026-7051 and GO-2026-7052";

/// What the advisories are, in a few words, for the refusal.
pub const ADVISORY_SUMMARY: &str =
    "a client can make an HTTP server use too much CPU or memory (net/http, mime/multipart, \
     encoding/json), and an HTTPS proxy connection can be used for the wrong host (net/http)";

/// Each supported Go minor and its first secure patch: `(major, minor,
/// patch)`, oldest minor first. A Go older than the first minor is refused.
/// A Go newer than the last minor is allowed.
pub const SECURE_FLOOR: &[(u32, u32, u32)] = &[(1, 26, 12), (1, 27, 5)];

/// The oldest Go minor Sky supports: the first entry of [`SECURE_FLOOR`].
pub const LANGUAGE_FLOOR: (u32, u32) = (SECURE_FLOOR[0].0, SECURE_FLOOR[0].1);

/// The `go` directive of `runtime-go/go.mod` and of every generated `go.mod`.
pub const GO_MOD_DIRECTIVE: &str = "1.26.0";

/// A minimal `go.mod` for a build directory that has no runtime `go.mod`.
pub fn stub_go_mod() -> String {
    format!("module sky-app\n\ngo {GO_MOD_DIRECTIVE}\n")
}

/// The `go.mod` a generated app gets from the runtime's: the same text with
/// the `toolchain` line dropped. That line pins CI to the newest secure Go;
/// in an app it would make a Go on an older supported minor download a newer
/// toolchain (and fail offline). The blank line that separated it goes too,
/// so the result is the `go.mod` an app got before the runtime had the line.
pub fn app_go_mod(runtime_go_mod: &str) -> String {
    let mut out = String::with_capacity(runtime_go_mod.len());
    let mut dropped = false;
    for line in runtime_go_mod.split_inclusive('\n') {
        if line.trim_start().starts_with("toolchain ") || line.trim() == "toolchain" {
            dropped = true;
            continue;
        }
        // The blank line after a dropped toolchain line, when one is
        // already before it.
        if dropped && line.trim().is_empty() && out.ends_with("\n\n") {
            dropped = false;
            continue;
        }
        dropped = false;
        out.push_str(line);
    }
    out
}

/// Copy the runtime's `go.mod` to `dst` as [`app_go_mod`] writes it.
pub fn copy_runtime_go_mod(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    let text = std::fs::read_to_string(src)?;
    std::fs::write(dst, app_go_mod(&text))
}

/// A `go` command run inside the runtime module itself (`runtime-go/`, whose
/// `go.mod` carries the `toolchain` line) uses the installed Go, as an app
/// build does, instead of downloading the toolchain that line names. A
/// `GOTOOLCHAIN` the user set wins.
pub fn use_installed_go(cmd: &mut std::process::Command) {
    if std::env::var_os("GOTOOLCHAIN").is_none() {
        cmd.env("GOTOOLCHAIN", "local");
    }
}

/// A parsed Go release: `go1.26.11` is `(1, 26, 11)`. A pre-release
/// (`go1.27rc1`, `go1.27beta2`) and a release with no patch (`go1.26`) count
/// as patch 0.
pub fn parse_release(version: &str) -> Option<(u32, u32, u32)> {
    let rest = version.trim().strip_prefix("go")?;
    let (major, rest) = leading_number(rest)?;
    let rest = rest.strip_prefix('.')?;
    let (minor, rest) = leading_number(rest)?;
    let patch = match rest.strip_prefix('.') {
        Some(r) => leading_number(r)?.0,
        None => 0,
    };
    Some((major, minor, patch))
}

fn leading_number(s: &str) -> Option<(u32, &str)> {
    let end = s.bytes().take_while(u8::is_ascii_digit).count();
    if end == 0 {
        return None;
    }
    Some((s[..end].parse().ok()?, &s[end..]))
}

/// The answer for one installed Go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// At or above the floor of its minor, or newer than every listed minor.
    Secure,
    /// Below the floor. `minimum` is the release to install (the floor of the
    /// installed minor, else the oldest supported release).
    Refused {
        installed: (u32, u32, u32),
        minimum: (u32, u32, u32),
    },
    /// Not a release Sky can place (`devel`, an unknown shape): not refused.
    Unknown,
}

/// The verdict for a `go version` token such as `go1.26.11`.
pub fn verdict(version: &str) -> Verdict {
    let Some(installed) = parse_release(version) else {
        return Verdict::Unknown;
    };
    let (maj, min, patch) = installed;
    let first = SECURE_FLOOR[0];
    let last = SECURE_FLOOR[SECURE_FLOOR.len() - 1];
    if (maj, min) > (last.0, last.1) {
        return Verdict::Secure;
    }
    if (maj, min) < (first.0, first.1) {
        return Verdict::Refused {
            installed,
            minimum: first,
        };
    }
    match SECURE_FLOOR.iter().find(|(a, b, _)| (*a, *b) == (maj, min)) {
        Some(&floor) if patch >= floor.2 => Verdict::Secure,
        Some(&floor) => Verdict::Refused {
            installed,
            minimum: floor,
        },
        // A minor between two listed ones (none today): hold it to the next
        // listed minor's floor.
        None => Verdict::Refused {
            installed,
            minimum: *SECURE_FLOOR
                .iter()
                .find(|(a, b, _)| (*a, *b) > (maj, min))
                .unwrap_or(&last),
        },
    }
}

fn dotted(v: (u32, u32, u32)) -> String {
    format!("{}.{}.{}", v.0, v.1, v.2)
}

/// The list of minimums, e.g. `1.26.12 (on Go 1.26) or 1.27.5 (on Go 1.27)`.
fn minimums() -> String {
    SECURE_FLOOR
        .iter()
        .map(|&v| format!("{} (on Go {}.{})", dotted(v), v.0, v.1))
        .collect::<Vec<_>>()
        .join(" or ")
}

/// The refusal text for an installed Go below the floor.
pub fn refusal(installed: (u32, u32, u32), minimum: (u32, u32, u32)) -> String {
    let first = SECURE_FLOOR[0];
    let why = if (installed.0, installed.1) < (first.0, first.1) {
        format!(
            "Go {} is no longer supported (Sky needs Go {}.{} or newer) and has the known \
             security flaws {ADVISORY}: {ADVISORY_SUMMARY}",
            dotted(installed),
            first.0,
            first.1
        )
    } else {
        format!(
            "Go {} has the known security flaws {ADVISORY}: {ADVISORY_SUMMARY}",
            dotted(installed)
        )
    };
    format!(
        "{why}. The minimum is Go {}; Sky accepts {}, or any newer Go. \
         Upgrade Go: https://go.dev/dl",
        dotted(minimum),
        minimums()
    )
}

/// `Err(refusal)` for a `go version` token below the floor; `Ok` otherwise.
pub fn check_version(version: &str) -> Result<(), String> {
    match verdict(version) {
        Verdict::Refused { installed, minimum } => Err(refusal(installed, minimum)),
        Verdict::Secure | Verdict::Unknown => Ok(()),
    }
}

/// Check the `go` on PATH (as the build runs it, `GOTOOLCHAIN` included).
/// No `go`, or output Sky cannot read, is not a refusal here: the build
/// reports a missing Go itself.
pub fn check_installed() -> Result<(), String> {
    match crate::go_tool_metadata::version_using(OsStr::new("go"), None) {
        Some(v) => check_version(&v),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_secure_floor_refuses_and_accepts_the_right_releases() {
        for refused in [
            "go1.25.9",
            "go1.25.99",
            "go1.24.0",
            "go1.26.0",
            "go1.26.10",
            "go1.26.11",
            "go1.27.0",
            "go1.27.3",
            "go1.27.4",
            "go1.27rc1",
            "go1.26",
            "go1.0.1",
        ] {
            assert!(
                matches!(verdict(refused), Verdict::Refused { .. }),
                "{refused} must be refused"
            );
            assert!(check_version(refused).is_err(), "{refused}");
        }
        for ok in [
            "go1.26.12",
            "go1.26.13",
            "go1.27.5",
            "go1.27.10",
            "go1.28.0",
            "go1.28rc1",
            "go2.0.0",
        ] {
            assert_eq!(verdict(ok), Verdict::Secure, "{ok} must pass");
            assert!(check_version(ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn the_minimum_is_the_floor_of_the_installed_minor() {
        assert_eq!(
            verdict("go1.27.4"),
            Verdict::Refused {
                installed: (1, 27, 4),
                minimum: (1, 27, 5)
            }
        );
        assert_eq!(
            verdict("go1.26.11"),
            Verdict::Refused {
                installed: (1, 26, 11),
                minimum: (1, 26, 12)
            }
        );
        assert_eq!(
            verdict("go1.25.9"),
            Verdict::Refused {
                installed: (1, 25, 9),
                minimum: (1, 26, 12)
            }
        );
    }

    #[test]
    fn odd_version_strings_are_unknown_not_refused() {
        for odd in [
            "",
            "devel",
            "devel go1.28-abcdef Tue Dec 1 2026",
            "go",
            "go.1.2",
            "goX.Y",
            "go1",
            "go1.",
            "go99999999999999999999.1.1",
            "1.26.11",
            "garbage",
        ] {
            assert_eq!(verdict(odd), Verdict::Unknown, "{odd:?}");
            assert!(check_version(odd).is_ok(), "{odd:?}");
        }
        // Experiment suffixes keep the release.
        assert_eq!(parse_release("go1.26.11 X:nodwarf5"), Some((1, 26, 11)));
    }

    #[test]
    fn the_refusal_names_the_advisory_the_versions_and_the_fix() {
        let msg = check_version("go1.26.11").unwrap_err();
        for part in [
            "GO-2026-7037",
            "GO-2026-7051",
            "GO-2026-7052",
            "1.26.11",
            "1.26.12",
            "1.27.5",
            "https://go.dev/dl",
        ] {
            assert!(msg.contains(part), "missing {part}: {msg}");
        }
        let old = check_version("go1.25.9").unwrap_err();
        assert!(old.contains("no longer supported"), "{old}");
        assert!(old.contains("1.25.9") && old.contains("1.26.12"), "{old}");
    }

    /// CI builds with the `toolchain` line of `runtime-go/go.mod`
    /// (`go-version-file`). It must be the newest secure release, and the `go`
    /// line must be the directive every generated `go.mod` carries.
    #[test]
    fn runtime_go_mod_matches_the_floor_table() {
        let go_mod = include_str!("../../../../runtime-go/go.mod");
        let newest = SECURE_FLOOR[SECURE_FLOOR.len() - 1];
        let toolchain = go_mod
            .lines()
            .find_map(|l| l.strip_prefix("toolchain "))
            .expect("runtime-go/go.mod has a toolchain line");
        assert_eq!(
            toolchain.trim(),
            format!("go{}", dotted(newest)),
            "the toolchain line of runtime-go/go.mod must be the newest SECURE_FLOOR entry"
        );
        let go = go_mod
            .lines()
            .find_map(|l| l.strip_prefix("go "))
            .expect("runtime-go/go.mod has a go line");
        assert_eq!(go.trim(), GO_MOD_DIRECTIVE);
        let lang = parse_release(&format!("go{GO_MOD_DIRECTIVE}")).unwrap();
        assert_eq!((lang.0, lang.1), LANGUAGE_FLOOR);
        assert!(stub_go_mod().contains(&format!("go {GO_MOD_DIRECTIVE}\n")));
    }

    /// The `go` line of every helper module under `tools/` is the same
    /// language floor.
    #[test]
    fn tools_go_mods_state_the_language_floor() {
        let tools = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tools");
        let mut seen = 0;
        for entry in std::fs::read_dir(&tools).expect("tools/") {
            let go_mod = entry.unwrap().path().join("go.mod");
            let Ok(text) = std::fs::read_to_string(&go_mod) else {
                continue;
            };
            seen += 1;
            let go = text
                .lines()
                .find_map(|l| l.strip_prefix("go "))
                .unwrap_or_else(|| panic!("{} has no go line", go_mod.display()));
            assert_eq!(go.trim(), GO_MOD_DIRECTIVE, "{}", go_mod.display());
        }
        assert!(seen > 0, "no tools/*/go.mod found");
    }

    #[test]
    fn an_app_go_mod_drops_only_the_toolchain_line() {
        let rt = "module sky-app\n\ngo 1.26.0\n\ntoolchain go1.27.5\n\nrequire x v1\n";
        assert_eq!(
            app_go_mod(rt),
            "module sky-app\n\ngo 1.26.0\n\nrequire x v1\n"
        );
        // Byte for byte the go.mod a v0.33.1 app got: the runtime's go.mod
        // with the toolchain line and its blank separator removed (the
        // emit-diff gate compares generated go.mod files across releases).
        let real_rt = include_str!("../../../../runtime-go/go.mod");
        let before = real_rt.replace("\ntoolchain go1.27.5\n", "");
        assert_ne!(before, real_rt, "runtime-go/go.mod has the toolchain line");
        assert_eq!(app_go_mod(real_rt), before);
        let real = app_go_mod(include_str!("../../../../runtime-go/go.mod"));
        assert!(!real.contains("toolchain"), "{real}");
        assert!(real.contains(&format!("go {GO_MOD_DIRECTIVE}\n")));
    }
}
