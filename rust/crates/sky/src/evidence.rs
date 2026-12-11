//! `sky doc --evidence <kind>`: compliance evidence files made from the
//! project (#398). A kind is the argument of the flag (docs/tooling/cli.md,
//! "How the commands are grouped", rule 2). This command makes files and
//! exits 0 unless it cannot make them; the matching gates are in `sky audit`
//! (rule 4).
//!
//! * `sbom` (#399): a CycloneDX 1.6 (default) or SPDX 2.3 SBOM of the app's
//!   last build (`--build` builds it first), see `sbom.rs`.
//! * `posture` (#401): the app's production security posture as a report,
//!   the same checks `sky audit --posture` gates on, see `posture.rs`.
//!
//! `controls`, `timeline` and `pack` are planned kinds.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

pub const AVAILABLE: &[&str] = &["sbom", "posture"];
pub const PLANNED: &[&str] = &["controls", "timeline", "pack"];

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    let eq = format!("{flag}=");
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == flag {
            return it.next().cloned();
        } else if let Some(v) = a.strip_prefix(&eq) {
            return Some(v.to_string());
        }
    }
    None
}

/// The closest valid kind to `kind` (rule 6), by edit distance.
pub fn closest(kind: &str, valid: &[&str]) -> Option<String> {
    fn dist(a: &str, b: &str) -> usize {
        let b: Vec<char> = b.chars().collect();
        let mut prev: Vec<usize> = (0..=b.len()).collect();
        for (i, ca) in a.chars().enumerate() {
            let mut cur = vec![i + 1];
            for (j, cb) in b.iter().enumerate() {
                let cost = usize::from(ca != *cb);
                cur.push((prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1));
            }
            prev = cur;
        }
        prev[b.len()]
    }
    valid
        .iter()
        .map(|v| (dist(kind, v), *v))
        .filter(|(d, _)| *d <= 3)
        .min()
        .map(|(_, v)| v.to_string())
}

/// Write `text` to `--out` or stdout.
pub fn emit(label: &str, text: &str, out: Option<&str>) -> ExitCode {
    match out {
        Some(p) => match std::fs::write(p, text) {
            Ok(()) => {
                eprintln!("{label}: wrote {} bytes to {p}", text.len());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{label}: could not write {p}: {e}");
                ExitCode::FAILURE
            }
        },
        None => {
            print!("{text}");
            ExitCode::SUCCESS
        }
    }
}

/// `sky doc --evidence <kind> …` in the project at `project_dir`.
pub fn cmd(
    project_dir: &Path,
    kind: &str,
    args: &[String],
    sky_version: &str,
    commit: &str,
) -> ExitCode {
    if !AVAILABLE.contains(&kind) {
        let hint = closest(kind, &[AVAILABLE, PLANNED].concat())
            .map(|k| format!(" Did you mean `{k}`?"))
            .unwrap_or_default();
        if PLANNED.contains(&kind) {
            eprintln!(
                "sky doc --evidence {kind}: not yet implemented (planned).\n\
                 Available now: {}.",
                AVAILABLE.join(", ")
            );
        } else {
            eprintln!(
                "sky doc --evidence {kind}: unknown evidence kind.{hint}\n\
                 Available: {}. Planned: {}.",
                AVAILABLE.join(", "),
                PLANNED.join(", ")
            );
        }
        return ExitCode::from(2);
    }
    if !project_dir.join("sky.toml").is_file() {
        eprintln!(
            "sky doc --evidence {kind}: no sky.toml in {}. Run it inside a Sky app project.",
            project_dir.display()
        );
        return ExitCode::FAILURE;
    }
    let out = flag_value(args, "--out");
    match kind {
        "sbom" => cmd_sbom(project_dir, args, out.as_deref(), sky_version, commit),
        "posture" => crate::posture::cmd_doc(project_dir, args, out.as_deref()),
        _ => unreachable!("AVAILABLE and the match disagree"),
    }
}

fn build_first(root: &Path) -> Result<(), String> {
    let sky = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("sky"));
    let o = Command::new(sky)
        .arg("build")
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if o.status.success() {
        Ok(())
    } else {
        Err(format!(
            "the app does not build:\n{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        ))
    }
}

fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    project::build_stamp::rfc3339_utc(secs)
}

fn cmd_sbom(
    root: &Path,
    args: &[String],
    out: Option<&str>,
    sky_version: &str,
    commit: &str,
) -> ExitCode {
    let spdx = match flag_value(args, "--format").as_deref() {
        None | Some("cyclonedx") | Some("cdx") => false,
        Some("spdx") => true,
        Some(other) => {
            eprintln!(
                "sky doc --evidence sbom --format {other}: use `cyclonedx` (default) or `spdx`."
            );
            return ExitCode::from(2);
        }
    };
    if args.iter().any(|a| a == "--build") {
        if let Err(e) = build_first(root) {
            eprintln!("sky doc --evidence sbom: {e}");
            return ExitCode::FAILURE;
        }
    }
    let timestamp = args.iter().any(|a| a == "--timestamp").then(now_rfc3339);
    let modcache = crate::licences::go_modcache();
    let inv = match crate::sbom::collect(root, sky_version, commit, modcache.as_deref(), timestamp)
    {
        Ok(i) => i,
        Err(e) => {
            eprintln!("sky doc --evidence sbom: {e}");
            return ExitCode::FAILURE;
        }
    };
    let text = if spdx {
        crate::sbom::spdx(&inv)
    } else {
        crate::sbom::cyclonedx(&inv)
    };
    // Cross-check with the Go toolchain's own reader (`go version -m`): an
    // SBOM that misses a module the binary links is never written.
    for a in &inv.artefacts {
        if a.info.is_none() {
            continue;
        }
        let Ok(o) = Command::new("go")
            .args(["version", "-m"])
            .arg(root.join(&a.rel))
            .stdin(Stdio::null())
            .output()
        else {
            eprintln!("sky doc --evidence sbom: note: no `go` on PATH, so {} was not cross-checked with `go version -m`", a.rel);
            continue;
        };
        if !o.status.success() {
            continue;
        }
        let used = crate::goinfo::parse_go_version_m(&String::from_utf8_lossy(&o.stdout));
        let gaps = crate::sbom::completeness_gaps(&text, &used);
        if !gaps.is_empty() {
            eprintln!(
                "sky doc --evidence sbom: the SBOM misses modules that `go version -m {}` lists: {}. \
                 This is a defect in sky: please report it.",
                a.rel,
                gaps.join(", ")
            );
            return ExitCode::FAILURE;
        }
    }
    emit("sky doc --evidence sbom", &text, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_kind_suggests_the_closest() {
        let all = [AVAILABLE, PLANNED].concat();
        assert_eq!(closest("sbon", &all).as_deref(), Some("sbom"));
        assert_eq!(closest("postur", &all).as_deref(), Some("posture"));
        assert_eq!(closest("zzzzzzzzzz", &all), None);
    }
}
