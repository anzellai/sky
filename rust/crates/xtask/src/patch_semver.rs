//! `xtask patch-semver` — a patch release carries no breaking change (#418).
//!
//! `VERSIONING.md` and `docs/policy/stability.md` say a patch is fixes and
//! additions only. Patches still carried a Breaking heading (v0.29.2, v0.32.2,
//! v0.32.3 among them), because nothing read the notes against the version
//! number. A team that patches its line to pick up
//! a fix then had to change code.
//!
//! The release workflow runs this before any build. For a patch version
//! (`X.Y.Z` with `Z > 0`) it reads that version's `## vX.Y.Z` section of
//! `CHANGELOG.md` and refuses it when a heading in the section says
//! "Breaking". A minor or major version passes: that is where a breaking
//! change belongs. A soundness or security fix that must change behaviour in a
//! patch goes under a `### Migration` heading that says why, never under
//! "Breaking" (`docs/policy/stability.md`, "Patch").
//!
//! Usage:
//!
//! ```text
//! xtask patch-semver [--tag vX.Y.Z] [--changelog <path>]
//! ```
//!
//! Without `--tag` the version is `[workspace.package] version` in
//! `rust/Cargo.toml`, so a dispatched release run (no tag) checks the version
//! it is about to release. The API-snapshot half of #418 (a patch must not
//! remove or change a public name) needs the snapshot of #285 / #286 and is
//! not here yet.

use std::path::Path;

pub fn run(args: &[String], repo: &Path) -> i32 {
    let mut tag: Option<String> = None;
    let mut changelog = repo.join("CHANGELOG.md");
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--tag" => tag = it.next().cloned(),
            "--changelog" => match it.next() {
                Some(p) => changelog = repo.join(p),
                None => {
                    eprintln!("xtask patch-semver: --changelog needs a path");
                    return 2;
                }
            },
            other => {
                eprintln!(
                    "xtask patch-semver: unknown argument `{other}`\n\
                     usage: xtask patch-semver [--tag vX.Y.Z] [--changelog <path>]"
                );
                return 2;
            }
        }
    }
    let version = match tag {
        Some(t) => t.trim_start_matches('v').to_string(),
        None => match workspace_version(repo) {
            Some(v) => v,
            None => {
                eprintln!(
                    "xtask patch-semver: no `[workspace.package] version` in rust/Cargo.toml"
                );
                return 2;
            }
        },
    };
    let text = match std::fs::read_to_string(&changelog) {
        Ok(t) => t,
        Err(e) => {
            eprintln!(
                "xtask patch-semver: cannot read {}: {e}",
                changelog.display()
            );
            return 2;
        }
    };
    match check(&text, &version) {
        Ok(msg) => {
            println!("xtask patch-semver: PASS: {msg}");
            0
        }
        Err(msg) => {
            eprintln!("xtask patch-semver: FAIL: {msg}");
            1
        }
    }
}

/// `[workspace.package] version` of `rust/Cargo.toml`.
fn workspace_version(repo: &Path) -> Option<String> {
    let text = std::fs::read_to_string(repo.join("rust/Cargo.toml")).ok()?;
    let mut in_pkg = false;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_pkg = t == "[workspace.package]";
            continue;
        }
        if in_pkg {
            if let Some(rest) = t.strip_prefix("version") {
                let v = rest
                    .trim_start()
                    .strip_prefix('=')?
                    .trim()
                    .trim_matches('"');
                return Some(v.to_string());
            }
        }
    }
    None
}

/// Check the CHANGELOG `text` for `version` (`X.Y.Z`, no `v`). `Ok` says why
/// it passes, `Err` names each offending heading.
pub fn check(text: &str, version: &str) -> Result<String, String> {
    let parts: Vec<&str> = version.split('.').collect();
    let [_, _, patch] = parts.as_slice() else {
        return Err(format!("`{version}` is not a version of the form X.Y.Z"));
    };
    let patch: u64 = patch
        .parse()
        .map_err(|_| format!("`{version}` is not a version of the form X.Y.Z"))?;
    if patch == 0 {
        return Ok(format!(
            "v{version} is a minor or major release, where a breaking change may go"
        ));
    }

    let head = format!("## v{version}");
    let mut lines = text.lines().enumerate();
    let start = lines
        .by_ref()
        .find(|(_, l)| {
            l.strip_prefix(&head)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
        })
        .map(|(i, _)| i);
    let Some(start) = start else {
        return Err(format!(
            "CHANGELOG.md has no `## v{version}` section; a release states its changes"
        ));
    };

    let mut offending = Vec::new();
    let mut in_fence = false;
    for (i, line) in lines {
        let t = line.trim_start();
        if t.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if t.starts_with("## ") {
            break;
        }
        if t.starts_with('#') && t.to_ascii_lowercase().contains("breaking") {
            offending.push(format!("CHANGELOG.md:{}: {}", i + 1, t));
        }
    }
    if offending.is_empty() {
        Ok(format!(
            "v{version} is a patch and its section (CHANGELOG.md:{}) has no Breaking heading",
            start + 1
        ))
    } else {
        Err(format!(
            "v{version} is a patch, and a patch carries no breaking change \
             (docs/policy/stability.md). Its section has:\n  {}\n\
             Release it as the next minor, or, for a soundness or security fix that \
             must change behaviour, put the change under a `### Migration` heading \
             that says why the old behaviour was a bug.",
            offending.join("\n  ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::check;

    const LOG: &str = "# Changelog\n\n\
        ## v0.40.2 — a fix (2027-01-02)\n\n### Fixed\n\n- a bug\n\n\
        ## v0.40.1 — a bad patch (2027-01-01)\n\n### ⚠ Breaking changes\n\n- a removal\n\n\
        ### Fixed\n\n- x\n\n\
        ## v0.40.0 — a minor (2026-12-30)\n\n### ⚠ Breaking changes\n\n- a removal\n";

    #[test]
    fn a_patch_with_a_breaking_heading_fails() {
        // The falsifier #418 asks for.
        let err = check(LOG, "0.40.1").unwrap_err();
        assert!(
            err.contains("CHANGELOG.md:11: ### ⚠ Breaking changes"),
            "{err}"
        );
    }

    #[test]
    fn a_patch_without_one_passes() {
        assert!(check(LOG, "0.40.2").is_ok());
    }

    #[test]
    fn a_minor_with_a_breaking_heading_passes() {
        assert!(check(LOG, "0.40.0").is_ok());
    }

    #[test]
    fn the_next_section_is_not_read() {
        // v0.40.2's section ends at the v0.40.1 heading: the Breaking heading
        // below belongs to another release.
        assert!(check(LOG, "0.40.2").is_ok());
    }

    #[test]
    fn a_heading_in_a_code_block_is_not_a_heading() {
        let log = "## v1.2.3 — x\n\n```md\n### Breaking\n```\n\n### Fixed\n";
        assert!(check(log, "1.2.3").is_ok());
    }

    #[test]
    fn any_heading_level_and_case_counts() {
        let log = "## v1.2.3 — x\n\n#### breaking: the API\n";
        assert!(check(log, "1.2.3").is_err());
    }

    #[test]
    fn a_missing_section_fails() {
        assert!(check(LOG, "0.40.3").is_err());
        // A prefix is not the section: v0.40.10 is not v0.40.1.
        assert!(check("## v0.40.10 — x\n", "0.40.1").is_err());
    }

    #[test]
    fn a_malformed_version_fails() {
        assert!(check(LOG, "0.40").is_err());
        assert!(check(LOG, "0.40.x").is_err());
    }

    #[test]
    fn the_real_changelog_had_breaking_patches() {
        // The history this gate exists for: v0.32.3 was a patch with a Breaking
        // heading. If the reader stops seeing it, the gate is blind.
        let text = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../CHANGELOG.md"),
        )
        .expect("read CHANGELOG.md");
        assert!(check(&text, "0.32.3").is_err());
        assert!(check(&text, "0.33.0").is_ok());
    }
}
