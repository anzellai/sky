//! Rules that keep the release workflow honest about what it runs.
//!
//! - Every `scripts/*-e2e.sh` runs in a release gating job, or is named in
//!   [`EXEMPT`] with the reason. `scripts/nav-e2e.sh` (Std.Nav in a real
//!   browser) and `scripts/example-e2e.sh` (the `examples/*/e2e.json`
//!   contracts) ran in no workflow, while the CHANGELOG and the coverage ledger
//!   cited them as coverage (G-1, G-9). A hand list of required scripts could
//!   not notice a new script; this rule does.
//! - An e2e script checks its prerequisites with `require_tool`, never a bare
//!   `command -v … || exit 1`, so `SKY_LIVE_TESTS=skip` means the same thing
//!   everywhere (G-19).
//! - A harness step's gate budgets fit inside its job's `timeout-minutes`, so a
//!   slow gate ends as a harness verdict, not a cancelled job (G-18).
//! - The release job signs a build-provenance attestation for every published
//!   asset, and holds the permissions that needs (F-9).
//! - The release job signs every asset with cosign keyless signing, and checks
//!   every signature (and its falsifiers) before it publishes (#409, #408).

#[path = "support/yaml.rs"]
mod yaml;

use std::path::PathBuf;

/// Scripts that are not run by a release gating job, each with the reason.
/// Empty today: every e2e script is gated.
const EXEMPT: &[(&str, &str)] = &[];

/// Minutes a gate job spends outside the harness (checkout, toolchain and
/// cache restore, the compiler build, cache save).
const SETUP_MINUTES: u64 = 15;

fn root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."))
}

fn release() -> serde_json::Value {
    let text = std::fs::read_to_string(root().join(".github/workflows/release.yml"))
        .expect("read release.yml");
    yaml::parse(&text).expect("release.yml parses")
}

/// Every `run:` (and action `script:`) of the enabled `gate-*` jobs.
fn gate_runs(doc: &serde_json::Value) -> Vec<(String, String)> {
    let jobs = doc.get("jobs").and_then(|j| j.as_object()).expect("jobs");
    let mut out = Vec::new();
    for (k, job) in jobs {
        let name = k.as_str();
        if !name.starts_with("gate-") {
            continue;
        }
        if job.get("if").and_then(|v| v.as_bool()) == Some(false) {
            continue;
        }
        for step in job
            .get("steps")
            .and_then(|s| s.as_array())
            .into_iter()
            .flatten()
        {
            if step.get("continue-on-error").and_then(|v| v.as_bool()) == Some(true) {
                continue;
            }
            for key in ["run"] {
                if let Some(r) = step.get(key).and_then(|r| r.as_str()) {
                    out.push((name.to_string(), r.to_string()));
                }
            }
            if let Some(r) = step
                .get("with")
                .and_then(|w| w.get("script"))
                .and_then(|r| r.as_str())
            {
                out.push((name.to_string(), r.to_string()));
            }
        }
    }
    out
}

fn e2e_scripts() -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(root().join("scripts"))
        .expect("read scripts/")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with("-e2e.sh"))
        .collect();
    out.sort();
    assert!(out.len() >= 10, "found only {} e2e scripts", out.len());
    out
}

#[test]
fn every_e2e_script_runs_in_a_release_gate_or_declares_an_exemption() {
    let doc = release();
    let runs = gate_runs(&doc);
    let needs: Vec<String> = doc
        .get("jobs")
        .and_then(|j| j.get("release"))
        .and_then(|r| r.get("needs"))
        .and_then(|n| n.as_array())
        .expect("release: needs:")
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    let mut missing = Vec::new();
    for script in e2e_scripts() {
        let call = format!("scripts/{script}");
        let gated = runs.iter().any(|(job, r)| {
            needs.iter().any(|n| n == job)
                && r.lines().any(|l| {
                    let l = l.trim();
                    !l.starts_with('#') && l.contains(&call)
                })
        });
        let exempt = EXEMPT
            .iter()
            .any(|(n, why)| *n == script && !why.trim().is_empty());
        if !gated && !exempt {
            missing.push(script);
        }
    }
    assert!(
        missing.is_empty(),
        "e2e script(s) that no release gating job runs: {missing:?}. Add each to a \
         gate-* job in release.yml (and the nightly), or to EXEMPT with the reason."
    );
    for (n, _) in EXEMPT {
        assert!(
            root().join("scripts").join(n).is_file(),
            "EXEMPT names a script that does not exist: {n}"
        );
    }
}

#[test]
fn e2e_scripts_check_prerequisites_with_require_tool() {
    let mut bad = Vec::new();
    for script in e2e_scripts() {
        let text = std::fs::read_to_string(root().join("scripts").join(&script)).unwrap();
        for (i, line) in text.lines().enumerate() {
            let l = line.trim();
            if l.starts_with('#') {
                continue;
            }
            if l.contains("command -v") && l.contains("||") && l.contains("exit") {
                bad.push(format!("{script}:{}: {l}", i + 1));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "prerequisite checks that bypass require_tool (SKY_LIVE_TESTS=skip does not \
         apply to them):\n  {}",
        bad.join("\n  ")
    );
}

/// The `budget_s` of every registered harness gate.
fn budgets() -> Vec<(String, u64)> {
    let text = std::fs::read_to_string(root().join("rust/crates/xtask/src/harness/registry.rs"))
        .expect("read the registry");
    let mut out = Vec::new();
    let mut name: Option<String> = None;
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("name: \"") {
            name = rest.split('"').next().map(str::to_string);
        } else if let Some(rest) = t.strip_prefix("budget_s: ") {
            let digits: String = rest
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '_')
                .filter(|c| *c != '_')
                .collect();
            if let (Some(n), Ok(b)) = (name.take(), digits.parse::<u64>()) {
                out.push((n, b));
            }
        }
    }
    assert!(out.len() > 30, "registry parse found {} budgets", out.len());
    out
}

#[test]
fn every_harness_shard_fits_inside_its_job_timeout() {
    let doc = release();
    let budgets = budgets();
    let jobs = doc.get("jobs").and_then(|j| j.as_object()).expect("jobs");
    let mut over = Vec::new();
    for (k, job) in jobs {
        let name = k.as_str();
        let Some(timeout) = job.get("timeout-minutes").and_then(|t| t.as_u64()) else {
            continue;
        };
        let mut sum = 0u64;
        for step in job
            .get("steps")
            .and_then(|s| s.as_array())
            .into_iter()
            .flatten()
        {
            let Some(run) = step.get("run").and_then(|r| r.as_str()) else {
                continue;
            };
            for line in run
                .lines()
                .filter(|l| l.contains(" harness ") && !l.contains("--verify-falsifiers"))
            {
                let toks: Vec<&str> = line.split_whitespace().collect();
                let Some(i) = toks.iter().position(|t| *t == "--only") else {
                    continue;
                };
                for gate in toks[i + 1].split(',') {
                    let b = budgets
                        .iter()
                        .find(|(n, _)| n == gate)
                        .map(|(_, b)| *b)
                        .unwrap_or_else(|| panic!("{name}: --only names unknown gate {gate}"));
                    sum += b;
                }
            }
        }
        if sum == 0 {
            continue;
        }
        let need = sum.div_ceil(60) + SETUP_MINUTES;
        if timeout < need {
            over.push(format!(
                "{name}: timeout-minutes {timeout}, but its gates budget {} min + {SETUP_MINUTES} \
                 min setup = {need}",
                sum.div_ceil(60)
            ));
        }
    }
    assert!(
        over.is_empty(),
        "a slow gate would end as a cancelled job, not a harness verdict:\n  {}",
        over.join("\n  ")
    );
}

#[test]
fn the_release_job_attests_the_published_assets() {
    let doc = release();
    let job = doc
        .get("jobs")
        .and_then(|j| j.get("release"))
        .expect("release job");
    let perms = job.get("permissions").expect("release job permissions");
    for (k, v) in [
        ("contents", "write"),
        ("id-token", "write"),
        ("attestations", "write"),
    ] {
        assert_eq!(
            perms.get(k).and_then(|x| x.as_str()),
            Some(v),
            "release job needs `{k}: {v}`"
        );
    }
    let steps = job.get("steps").and_then(|s| s.as_array()).expect("steps");
    let pos = |pred: &dyn Fn(&serde_json::Value) -> bool| steps.iter().position(|s| pred(s));
    let sums = pos(&|s| {
        s.get("run")
            .and_then(|r| r.as_str())
            .is_some_and(|r| r.contains("> checksums.txt"))
    })
    .expect("a step writes checksums.txt");
    let attest = pos(&|s| {
        s.get("uses")
            .and_then(|u| u.as_str())
            .is_some_and(|u| u.starts_with("actions/attest-build-provenance@"))
    })
    .expect("a step attests build provenance");
    let publish = pos(&|s| {
        s.get("uses")
            .and_then(|u| u.as_str())
            .is_some_and(|u| u.starts_with("softprops/action-gh-release@"))
    })
    .expect("a step publishes the release");
    assert!(
        sums < attest && attest < publish,
        "checksums, attest, publish"
    );
    let subject = steps[attest]
        .get("with")
        .and_then(|w| w.get("subject-path"))
        .and_then(|p| p.as_str())
        .unwrap_or("");
    assert_eq!(subject, "release/*", "every published asset is attested");
}

/// #409: after the attestations and before the publish, the release job
/// signs every asset with the pinned cosign (keyless: the job's OIDC token,
/// no stored key), then checks every signature against the release identity,
/// runs the checkers `sky upgrade` and install.sh use, and the falsifiers.
#[test]
fn the_release_job_signs_and_verifies_every_asset() {
    let doc = release();
    let job = doc
        .get("jobs")
        .and_then(|j| j.get("release"))
        .expect("release job");
    assert_eq!(
        job.pointer("/permissions/id-token")
            .and_then(|x| x.as_str()),
        Some("write"),
        "keyless signing needs the job's OIDC token"
    );
    let steps = job.get("steps").and_then(|s| s.as_array()).expect("steps");
    let run_pos = |needle: &str| {
        steps
            .iter()
            .position(|s| {
                s.get("run")
                    .and_then(|r| r.as_str())
                    .is_some_and(|r| r.contains(needle))
            })
            .unwrap_or_else(|| panic!("no release step runs `{needle}`"))
    };
    let uses_pos = |prefix: &str| {
        steps
            .iter()
            .rposition(|s| {
                s.get("uses")
                    .and_then(|u| u.as_str())
                    .is_some_and(|u| u.starts_with(prefix))
            })
            .unwrap_or_else(|| panic!("no release step uses `{prefix}`"))
    };
    let sums = run_pos("> checksums.txt");
    let attest = uses_pos("actions/attest-");
    let sign = run_pos("scripts/ci/release-signatures.sh sign release");
    let verify = run_pos("scripts/ci/release-signatures.sh verify release \"$GITHUB_REF_NAME\"");
    let publish = uses_pos("softprops/action-gh-release@");
    assert!(
        sums < attest && attest < sign && sign < verify && verify < publish,
        "checksums, attestations, sign, verify, publish (got {sums} {attest} {sign} {verify} {publish})"
    );
    for s in &steps[sign..=verify] {
        assert!(
            s.get("continue-on-error").is_none(),
            "a signing step may not continue on error"
        );
    }

    // The script: cosign keyless with the pinned signing config, a bundle per
    // asset, verify-blob with the exact identity and issuer, the users'
    // checkers, and each falsifier.
    let script = std::fs::read_to_string(root().join("scripts/ci/release-signatures.sh"))
        .expect("read scripts/ci/release-signatures.sh");
    for want in [
        "supply-chain.sh\" tools cosign",
        "sign-blob --yes",
        "--signing-config \"$ROOT/.github/sigstore/signing-config.json\"",
        "--bundle \"$f.sigstore.json\"",
        "verify-blob --bundle",
        "--certificate-identity",
        "--certificate-oidc-issuer \"$ISSUER\"",
        "ISSUER=\"https://token.actions.githubusercontent.com\"",
        "REPO_URL/.github/workflows/release.yml@refs/tags/",
        "__verify-release-signature",
        "verify_bundle_openssl",
        "falsifier: cosign accepted a tampered archive",
        "falsifier: sky accepted a tampered checksums.txt",
        "falsifier: install.sh accepted a tampered checksums.txt",
        "falsifier: cosign accepted the identity of another tag",
    ] {
        assert!(script.contains(want), "release-signatures.sh lost `{want}`");
    }
    assert!(
        !script.contains("--key"),
        "signing is keyless: no stored key"
    );

    // cosign is pinned by version and SHA-256 for the runner.
    let pins = std::fs::read_to_string(root().join("scripts/ci/supply-chain.sh")).unwrap();
    assert!(
        pins.lines().any(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            f.len() == 6
                && f[0] == "cosign"
                && f[2] == "linux-x64"
                && f[4].len() == 64
                && f[4].chars().all(|c| c.is_ascii_hexdigit())
        }),
        "supply-chain.sh pins cosign for linux-x64 by SHA-256"
    );

    // The signing config names the Rekor v1 log only: the bundle keeps the
    // signed entry timestamp that `sky upgrade` and install.sh check.
    let cfg: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(root().join(".github/sigstore/signing-config.json")).unwrap(),
    )
    .unwrap();
    let logs = cfg["rekorTlogUrls"].as_array().expect("rekorTlogUrls");
    assert!(
        !logs.is_empty()
            && logs
                .iter()
                .all(|l| l["majorApiVersion"] == 1 && l["url"] == "https://rekor.sigstore.dev"),
        "the signing config must name the Rekor v1 log only: {logs:?}"
    );
}

/// Every `scripts/*-e2e.sh` runs in EXACTLY ONE release gate job.
///
/// The browser tier is split across `gate-web-1..4` (one 41-minute job before,
/// release run 38764879819). The rule above proves each script runs somewhere;
/// this proves the split is a partition: a script listed in two jobs costs a
/// second browser run and two copies drift, and the union with the rule above
/// is "every script, once".
#[test]
fn every_e2e_script_runs_in_exactly_one_release_gate_job() {
    let doc = release();
    let runs = gate_runs(&doc);
    let mut twice = Vec::new();
    for script in e2e_scripts() {
        let call = format!("scripts/{script}");
        let mut jobs: Vec<&str> = runs
            .iter()
            .filter(|(_, r)| {
                r.lines().any(|l| {
                    let l = l.trim();
                    !l.starts_with('#')
                        && l.split_whitespace()
                            .any(|t| t == call || t.ends_with(&format!("/{call}")))
                })
            })
            .map(|(j, _)| j.as_str())
            .collect();
        jobs.sort();
        jobs.dedup();
        let lines = runs
            .iter()
            .flat_map(|(_, r)| r.lines())
            .filter(|l| {
                let l = l.trim();
                !l.starts_with('#') && l.split_whitespace().any(|t| t == call)
            })
            .count();
        if jobs.len() > 1 || lines > 1 {
            twice.push(format!("{script}: {lines} invocation(s) in {jobs:?}"));
        }
    }
    assert!(
        twice.is_empty(),
        "e2e script(s) run more than once across the release gate jobs:\n  {}",
        twice.join("\n  ")
    );
    // Anti-vacuity: the browser tier really is split, and every part gates.
    let needs: Vec<String> = doc["jobs"]["release"]["needs"]
        .as_array()
        .expect("release: needs:")
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    for n in 1..=4 {
        let job = format!("gate-web-{n}");
        assert!(
            doc["jobs"][job.as_str()].is_object() && needs.contains(&job),
            "{job} must exist and be in `release: needs:`"
        );
    }
}
