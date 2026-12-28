//! `xtask harness --assemble <dir>` — the release's ONE verdict on the proofs.
//!
//! # Why this exists
//!
//! The release used to check every tier gate's proof against the COMMITTED
//! ledger, `docs/coverage/falsifier-proofs.json` (`--require-proofs` on the
//! tier lines). A change to any gate's proof inputs made the digest stale, so
//! the first release run ended UNPROVEN. The falsifier jobs of that same run
//! had just proven every gate against exactly those inputs, but their proofs
//! went into artifacts nobody read. Someone downloaded them, merged them,
//! committed the result and ran the whole release a second time: about one hour
//! per change spent waiting for a run to repeat what the first already knew.
//!
//! # What it checks
//!
//! Every falsifier job of the release uploads its proof ledger. Each record a
//! job writes carries the run it was taken in (`run.id`, `run.attempt`,
//! `run.job`), the digest of the gate's proof inputs on that checkout, the
//! baseline's assertion count, and the environment fingerprint of the baseline
//! and of every mutated run. This module reads all of them and, with the
//! REGISTRY as the row source (a gate no job proved is a row, never an
//! absence), requires for every registered gate:
//!
//! * exactly one record from THIS run (`--run-id`), from one job (the latest
//!   attempt of that job counts). The canary runs in every falsifier job and
//!   must be as declared in each;
//! * the outcome as declared, against exactly the mutations the registry
//!   declares;
//! * an inputs digest equal to the digest of THIS checkout, computed here;
//! * a baseline with exactly the gate's expected assertion count;
//! * for each mutation, a mutated run in the same environment as the green
//!   baseline (equal fingerprints), so a run that went red because a tool was
//!   missing cannot count as a falsification.
//!
//! Anything else is NOT RUN, UNPROVEN or FAIL, and the verdict is not PASS. So a
//! release is green only if every gate was proven able to fail, against exactly
//! these inputs, in this run. Nothing is carried from the committed ledger.
//!
//! `--merged-out <path>` writes the committed ledger with this run's records
//! laid over it: the file the release then offers as a pull request, so the
//! committed ledger is an OUTPUT of the release, not an input.

use super::registry::{self, Expect, Gate, Tier, GATES};
use super::state::{GateState, SuiteVerdict};
use super::{proof_inputs, Report};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// One gate's record, as read from one job's uploaded ledger.
#[derive(Clone, Debug)]
pub struct Found {
    pub file: PathBuf,
    pub job: String,
    pub attempt: u64,
    pub entry: serde_json::Value,
}

/// Every record in `dir` (searched recursively for `*.json`) that was taken in
/// run `run_id`, by gate name. A file that is not a proof ledger is skipped;
/// an unreadable ledger is an error, because a ledger that cannot be read is a
/// set of proofs that cannot be counted.
pub fn collect(dir: &Path, run_id: &str) -> Result<BTreeMap<String, Vec<Found>>, String> {
    let mut files = Vec::new();
    walk(dir, &mut files).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    files.sort();
    let mut out: BTreeMap<String, Vec<Found>> = BTreeMap::new();
    for f in files {
        let text = std::fs::read_to_string(&f).map_err(|e| format!("{}: {e}", f.display()))?;
        let doc: serde_json::Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => return Err(format!("{}: not JSON: {e}", f.display())),
        };
        let Some(gates) = doc.get("gates").and_then(|g| g.as_object()) else {
            continue;
        };
        for (gate, entry) in gates {
            let run = entry.get("run");
            let id = run.and_then(|r| r.get("id")).and_then(|v| v.as_str());
            if id != Some(run_id) {
                continue;
            }
            let job = run
                .and_then(|r| r.get("job"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let attempt = run
                .and_then(|r| r.get("attempt"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            out.entry(gate.clone()).or_default().push(Found {
                file: f.clone(),
                job,
                attempt,
                entry: entry.clone(),
            });
        }
    }
    // A job re-run (GitHub's "re-run failed jobs") uploads a second ledger
    // under a new attempt. Only the latest attempt of each job counts; two
    // DIFFERENT jobs proving one gate stay two records.
    for founds in out.values_mut() {
        let mut latest: BTreeMap<String, Found> = BTreeMap::new();
        for f in founds.drain(..) {
            match latest.get(&f.job) {
                Some(have) if have.attempt >= f.attempt => {}
                _ => {
                    latest.insert(f.job.clone(), f);
                }
            }
        }
        *founds = latest.into_values().collect();
    }
    Ok(out)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let p = e?.path();
        if p.is_dir() {
            walk(&p, out)?;
        } else if p.extension().and_then(|x| x.to_str()) == Some("json") {
            out.push(p);
        }
    }
    Ok(())
}

/// The verdict on one gate, from this run's records and this checkout's digest.
pub fn judge(
    g: &Gate,
    founds: &[Found],
    digest: Option<&Result<proof_inputs::Digest, String>>,
    run_id: &str,
    require_cold: bool,
) -> (GateState, String) {
    if g.tier == Tier::SelfTest && g.expect != Expect::Vacuous {
        return (
            GateState::NotApplicable,
            "self-test: exercised by the harness's own tests, it has no baseline to falsify".into(),
        );
    }
    if let Some(b) = registry::block_for(g.name) {
        return if registry::block_is_expired(b, registry::today_epoch_day()) {
            (
                GateState::Fail,
                format!("BLOCK EXPIRED {} — {} ({})", b.expires, b.reason, b.issue),
            )
        } else {
            (
                GateState::Blocked,
                format!("blocked until {} — {} ({})", b.expires, b.reason, b.issue),
            )
        };
    }
    if founds.is_empty() {
        return (
            GateState::NotRun,
            format!(
                "no falsification proof from run {run_id}: no falsifier job of this run proved \
                 it (add it to one `--verify-falsifiers --all --only` list)"
            ),
        );
    }
    let canary = g.expect == Expect::Vacuous;
    if founds.len() > 1 && !canary {
        let jobs: Vec<&str> = founds.iter().map(|f| f.job.as_str()).collect();
        return (
            GateState::Unproven,
            format!(
                "proven in {} jobs ({}): exactly one job proves each gate",
                founds.len(),
                jobs.join(", ")
            ),
        );
    }
    let current = match digest {
        Some(Ok(d)) => d.hash.clone(),
        Some(Err(e)) => {
            return (
                GateState::Unproven,
                format!("the proof inputs of this checkout cannot be digested: {e}"),
            )
        }
        None => {
            return (
                GateState::Unproven,
                "no inputs digest was computed for this checkout".into(),
            )
        }
    };
    let declared: Vec<&str> = g.mutations.as_slice().iter().map(|m| m.id).collect();
    for f in founds {
        let (st, why) = judge_one(g, f, &current, &declared, require_cold);
        if st != GateState::Pass {
            return (st, format!("{} ({}): {why}", f.job, f.file.display()));
        }
    }
    let f = &founds[0];
    (
        GateState::Pass,
        format!(
            "proven in {} (attempt {}) against this checkout: {} mutation(s){}",
            f.job,
            f.attempt,
            declared.len(),
            if canary {
                format!(", canary as declared in all {} job(s)", founds.len())
            } else {
                String::new()
            }
        ),
    )
}

fn judge_one(
    g: &Gate,
    f: &Found,
    current: &str,
    declared: &[&str],
    require_cold: bool,
) -> (GateState, String) {
    let e = &f.entry;
    if require_cold && e.get("cold").and_then(|v| v.as_bool()) != Some(true) {
        return (
            GateState::Unproven,
            "the proof was not taken cold (`--verify-falsifiers --all`); this run requires \
             every gate proven with nothing carried"
                .into(),
        );
    }
    let outcome = e.get("outcome").and_then(|v| v.as_str()).unwrap_or("");
    let observed = e.get("observed").and_then(|v| v.as_str()).unwrap_or("");
    if outcome != "as-declared" {
        return if observed == "INCONCLUSIVE" {
            (
                GateState::Unproven,
                "the proof was INCONCLUSIVE (its baseline could not run green)".into(),
            )
        } else {
            (
                GateState::Fail,
                format!("the falsifier did not behave as declared (observed {observed})"),
            )
        };
    }
    let recorded: Vec<&str> = e
        .get("mutations")
        .and_then(|m| m.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    let mut r = recorded.clone();
    let mut d = declared.to_vec();
    r.sort_unstable();
    d.sort_unstable();
    if r != d {
        return (
            GateState::Unproven,
            format!("the proof applied {recorded:?}, the registry declares {declared:?}"),
        );
    }
    match e.get("inputs_hash").and_then(|h| h.as_str()) {
        None => {
            return (
                GateState::Unproven,
                "the proof records no inputs digest".into(),
            )
        }
        Some(h) if h != current => {
            return (
                GateState::Unproven,
                format!(
                    "the proof was taken against other inputs (digest {}), this checkout's \
                     digest is {}",
                    short(h),
                    short(current)
                ),
            )
        }
        Some(_) => {}
    }
    let baseline = e.get("baseline");
    let base_assertions = baseline
        .and_then(|b| b.get("assertions"))
        .and_then(|v| v.as_u64());
    if base_assertions != Some(g.expected) {
        return (
            GateState::Unproven,
            format!(
                "the baseline reported {} assertion(s), the gate expects exactly {}",
                base_assertions
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "no".into()),
                g.expected
            ),
        );
    }
    let base_env = baseline
        .and_then(|b| b.get("env"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if base_env.is_empty() {
        return (
            GateState::Unproven,
            "the proof records no environment fingerprint for its baseline".into(),
        );
    }
    let evidence: Vec<&serde_json::Value> = e
        .get("evidence")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    for m in declared {
        let Some(ev) = evidence
            .iter()
            .find(|ev| ev.get("mutation").and_then(|v| v.as_str()) == Some(m))
        else {
            return (
                GateState::Unproven,
                format!("the proof records no mutated run for `{m}`"),
            );
        };
        let env = ev.get("env").and_then(|v| v.as_str()).unwrap_or("");
        if env != base_env {
            return (
                GateState::Unproven,
                format!(
                    "the mutated run of `{m}` ran in another environment than the green \
                     baseline (fingerprint {} vs {}): a red run there may be a missing tool, \
                     not a falsification",
                    short(env),
                    short(base_env)
                ),
            );
        }
    }
    (GateState::Pass, String::new())
}

fn short(h: &str) -> &str {
    h.get(..12).unwrap_or(h)
}

/// Assemble the verdict over `gates` (the registry, in production).
pub fn assemble(
    gates: &[&'static Gate],
    found: &BTreeMap<String, Vec<Found>>,
    digests: &BTreeMap<String, Result<proof_inputs::Digest, String>>,
    run_id: &str,
    require_cold: bool,
) -> Vec<Report> {
    gates
        .iter()
        .map(|g| {
            let fs = found.get(g.name).map(Vec::as_slice).unwrap_or(&[]);
            let (state, detail) = judge(g, fs, digests.get(g.name), run_id, require_cold);
            Report {
                gate: g.name,
                state,
                assertions: if state == GateState::Pass {
                    g.expected
                } else {
                    0
                },
                expected: g.expected,
                elapsed_s: 0.0,
                detail,
            }
        })
        .collect()
}

/// The ledger `--merged-out` writes: `base` (the committed ledger's gates) with
/// every record this run proved laid over it. Only records the verdict accepted
/// are laid over, so a refused record never reaches the committed file.
pub fn merged(
    mut base: serde_json::Map<String, serde_json::Value>,
    found: &BTreeMap<String, Vec<Found>>,
    reports: &[Report],
) -> serde_json::Map<String, serde_json::Value> {
    for r in reports {
        if r.state != GateState::Pass {
            continue;
        }
        if let Some(f) = found.get(r.gate).and_then(|v| v.first()) {
            base.insert(r.gate.to_string(), f.entry.clone());
        }
    }
    base
}

/// The CLI entry: `--assemble <dir> [--run-id <id>] [--json <p>] [--merged-out <p>]`.
pub fn run(
    root: &Path,
    dir: &Path,
    run_id: Option<&str>,
    json: Option<&Path>,
    merged_out: Option<&Path>,
    require_cold: bool,
) -> i32 {
    let env_run = std::env::var("GITHUB_RUN_ID").ok();
    let Some(run_id) = run_id
        .map(str::to_string)
        .or(env_run)
        .filter(|s| !s.trim().is_empty())
    else {
        eprintln!(
            "xtask harness --assemble: no run id (pass --run-id, or run it in the CI job \
             that GITHUB_RUN_ID names); a verdict must say which run's proofs it counts"
        );
        return 2;
    };
    let found = match collect(dir, &run_id) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("xtask harness --assemble: {e}");
            return 2;
        }
    };
    let gates: Vec<&'static Gate> = GATES.iter().collect();
    // Digest THIS checkout before anything is written into it.
    let digests = proof_inputs::fingerprint(root, &gates);
    let reports = assemble(&gates, &found, &digests, &run_id, require_cold);
    println!(
        "proofs of run {run_id}, assembled from {}:\n",
        dir.display()
    );
    super::render(&reports);
    let verdict = SuiteVerdict::of(reports.iter().map(|r| r.state));
    println!("\nPROOF VERDICT (run {run_id}): {}", verdict.label());
    if verdict != SuiteVerdict::Pass {
        println!(
            "  a release is green only when every registered gate was proven able to fail \
             against this checkout's inputs IN THIS RUN; see the rows above"
        );
    }
    if let Some(p) = json {
        if let Err(e) = super::write_json(p, &reports, verdict) {
            eprintln!("xtask harness: cannot write {}: {e}", p.display());
            return 2;
        }
    }
    if let Some(p) = merged_out {
        let base = super::Proofs::load(root).entries;
        let map = merged(base, &found, &reports);
        if let Err(e) = super::write_ledger(p, map) {
            eprintln!("xtask harness: cannot write {}: {e}", p.display());
            return 2;
        }
        println!("merged ledger written to {}", p.display());
    }
    verdict.exit_code()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::registry::{GateCtx, GateOutcome, Mutation, MutationKind, Mutations};

    fn body(_: &GateCtx) -> GateOutcome {
        GateOutcome {
            passed: true,
            assertions: 1,
            detail: String::new(),
        }
    }

    fn gate(name: &'static str, expect: Expect, ids: &'static [Mutation]) -> &'static Gate {
        Box::leak(Box::new(Gate {
            name,
            tier: Tier::T1,
            platforms: registry::ALL_PLATFORMS,
            budget_s: 10,
            expected: 3,
            mutations: Mutations::new(ids),
            expect,
            body,
            summary: "test gate",
        }))
    }

    const TWO: &[Mutation] = &[
        Mutation {
            id: "g.one",
            description: "one",
            kind: MutationKind::NoOp,
        },
        Mutation {
            id: "g.two",
            description: "two",
            kind: MutationKind::NoOp,
        },
    ];
    const CANARY: &[Mutation] = &[Mutation {
        id: "canary.noop",
        description: "noop",
        kind: MutationKind::NoOp,
    }];

    fn digests(pairs: &[(&str, &str)]) -> BTreeMap<String, Result<proof_inputs::Digest, String>> {
        pairs
            .iter()
            .map(|(g, h)| {
                (
                    g.to_string(),
                    Ok(proof_inputs::Digest {
                        hash: h.to_string(),
                        files: 1,
                        crate_tests: false,
                    }),
                )
            })
            .collect()
    }

    /// A record as `Proofs::record` writes it for a fully proven gate.
    fn record(run: &str, job: &str, attempt: u64, hash: &str, ids: &[&str]) -> serde_json::Value {
        serde_json::json!({
            "mutation": ids[0],
            "mutations": ids,
            "observed": "PROVEN",
            "outcome": "as-declared",
            "proven_at_unix": 1,
            "inputs_hash": hash,
            "cold": true,
            "run": { "id": run, "attempt": attempt, "job": job },
            "baseline": { "assertions": 3, "elapsed_s": 1.0, "env": "envA" },
            "evidence": ids.iter().map(|m| serde_json::json!({
                "mutation": m, "observed": "PROVEN", "env": "envA"
            })).collect::<Vec<_>>(),
        })
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sky-assemble-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write(dir: &Path, file: &str, gates: serde_json::Value) {
        let p = dir.join(file);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, serde_json::json!({ "gates": gates }).to_string()).unwrap();
    }

    fn verdict_of(
        gates: &[&'static Gate],
        dir: &Path,
        d: &BTreeMap<String, Result<proof_inputs::Digest, String>>,
    ) -> Vec<Report> {
        let found = collect(dir, "100").unwrap();
        assemble(gates, &found, d, "100", true)
    }

    #[test]
    fn a_gate_proven_once_in_this_run_against_this_checkout_passes() {
        let g = gate("g", Expect::Falsifiable, TWO);
        let dir = scratch("pass");
        write(
            &dir,
            "a/falsifier-proofs.json",
            serde_json::json!({ "g": record("100", "gate-falsifiers-1", 1, "h1", &["g.one", "g.two"]) }),
        );
        let r = verdict_of(&[g], &dir, &digests(&[("g", "h1")]));
        assert_eq!(r[0].state, GateState::Pass, "{}", r[0].detail);
    }

    /// The registry is the row source: a gate no job proved is a row, NOT RUN.
    #[test]
    fn a_gate_no_job_proved_is_not_run() {
        let g = gate("g", Expect::Falsifiable, TWO);
        let dir = scratch("missing");
        write(&dir, "a.json", serde_json::json!({}));
        let r = verdict_of(&[g], &dir, &digests(&[("g", "h1")]));
        assert_eq!(r[0].state, GateState::NotRun);
        assert_eq!(
            SuiteVerdict::of(r.iter().map(|r| r.state)),
            SuiteVerdict::Unknown
        );
    }

    /// The committed ledger's records carry no run id, or another one: they
    /// prove nothing about this run.
    #[test]
    fn a_record_from_another_run_or_the_committed_ledger_does_not_count() {
        let g = gate("g", Expect::Falsifiable, TWO);
        let dir = scratch("other-run");
        let mut committed = record("100", "x", 1, "h1", &["g.one", "g.two"]);
        committed.as_object_mut().unwrap().remove("run");
        write(
            &dir,
            "committed.json",
            serde_json::json!({ "g": committed }),
        );
        write(
            &dir,
            "old.json",
            serde_json::json!({ "g": record("99", "gate-falsifiers-1", 1, "h1", &["g.one", "g.two"]) }),
        );
        let r = verdict_of(&[g], &dir, &digests(&[("g", "h1")]));
        assert_eq!(r[0].state, GateState::NotRun, "{}", r[0].detail);
    }

    #[test]
    fn a_proof_against_other_inputs_is_unproven() {
        let g = gate("g", Expect::Falsifiable, TWO);
        let dir = scratch("digest");
        write(
            &dir,
            "a.json",
            serde_json::json!({ "g": record("100", "j", 1, "old", &["g.one", "g.two"]) }),
        );
        let r = verdict_of(&[g], &dir, &digests(&[("g", "new")]));
        assert_eq!(r[0].state, GateState::Unproven, "{}", r[0].detail);
        assert!(r[0].detail.contains("other inputs"), "{}", r[0].detail);
    }

    /// Exactly once: a gate proven by two different jobs is refused.
    #[test]
    fn a_gate_proven_by_two_jobs_is_refused() {
        let g = gate("g", Expect::Falsifiable, TWO);
        let dir = scratch("twice");
        let ids = ["g.one", "g.two"];
        write(
            &dir,
            "a.json",
            serde_json::json!({ "g": record("100", "job-a", 1, "h", &ids) }),
        );
        write(
            &dir,
            "b.json",
            serde_json::json!({ "g": record("100", "job-b", 1, "h", &ids) }),
        );
        let r = verdict_of(&[g], &dir, &digests(&[("g", "h")]));
        assert_eq!(r[0].state, GateState::Unproven, "{}", r[0].detail);
        assert!(r[0].detail.contains("exactly one"), "{}", r[0].detail);
    }

    /// A re-run of one job is the same job: its latest attempt counts.
    #[test]
    fn the_latest_attempt_of_a_rerun_job_counts_once() {
        let g = gate("g", Expect::Falsifiable, TWO);
        let dir = scratch("attempts");
        let ids = ["g.one", "g.two"];
        let mut first = record("100", "job-a", 1, "h", &ids);
        first["outcome"] = serde_json::json!("NOT-as-declared");
        first["observed"] = serde_json::json!("INCONCLUSIVE");
        write(&dir, "a1.json", serde_json::json!({ "g": first }));
        write(
            &dir,
            "a2.json",
            serde_json::json!({ "g": record("100", "job-a", 2, "h", &ids) }),
        );
        let r = verdict_of(&[g], &dir, &digests(&[("g", "h")]));
        assert_eq!(r[0].state, GateState::Pass, "{}", r[0].detail);
    }

    /// A tag run and the nightly run cold: a record that carried anything
    /// (a future digest-reuse record) cannot stand in for one there.
    #[test]
    fn a_warm_record_is_refused_when_the_run_requires_cold() {
        let g = gate("g", Expect::Falsifiable, TWO);
        let dir = scratch("cold");
        let mut rec = record("100", "j", 1, "h", &["g.one", "g.two"]);
        rec["cold"] = serde_json::json!(false);
        write(&dir, "a.json", serde_json::json!({ "g": rec }));
        let found = collect(&dir, "100").unwrap();
        let d = digests(&[("g", "h")]);
        assert_eq!(
            assemble(&[g], &found, &d, "100", true)[0].state,
            GateState::Unproven
        );
        assert_eq!(
            assemble(&[g], &found, &d, "100", false)[0].state,
            GateState::Pass
        );
    }

    #[test]
    fn a_missing_mutation_is_unproven() {
        let g = gate("g", Expect::Falsifiable, TWO);
        let dir = scratch("half");
        write(
            &dir,
            "a.json",
            serde_json::json!({ "g": record("100", "j", 1, "h", &["g.one"]) }),
        );
        let r = verdict_of(&[g], &dir, &digests(&[("g", "h")]));
        assert_eq!(r[0].state, GateState::Unproven, "{}", r[0].detail);
    }

    #[test]
    fn a_vacuous_falsifier_fails() {
        let g = gate("g", Expect::Falsifiable, TWO);
        let dir = scratch("vacuous");
        let mut rec = record("100", "j", 1, "h", &["g.one", "g.two"]);
        rec["outcome"] = serde_json::json!("NOT-as-declared");
        rec["observed"] = serde_json::json!("VACUOUS");
        write(&dir, "a.json", serde_json::json!({ "g": rec }));
        let r = verdict_of(&[g], &dir, &digests(&[("g", "h")]));
        assert_eq!(r[0].state, GateState::Fail, "{}", r[0].detail);
    }

    /// R1: a mutated run in another environment than the green baseline may
    /// have gone red for a missing tool. It proves nothing.
    #[test]
    fn a_mutated_run_in_another_environment_is_unproven() {
        let g = gate("g", Expect::Falsifiable, TWO);
        let dir = scratch("env");
        let mut rec = record("100", "j", 1, "h", &["g.one", "g.two"]);
        rec["evidence"][1]["env"] = serde_json::json!("envB");
        write(&dir, "a.json", serde_json::json!({ "g": rec }));
        let r = verdict_of(&[g], &dir, &digests(&[("g", "h")]));
        assert_eq!(r[0].state, GateState::Unproven, "{}", r[0].detail);
        assert!(
            r[0].detail.contains("another environment"),
            "{}",
            r[0].detail
        );
    }

    #[test]
    fn a_baseline_with_another_count_is_unproven() {
        let g = gate("g", Expect::Falsifiable, TWO);
        let dir = scratch("count");
        let mut rec = record("100", "j", 1, "h", &["g.one", "g.two"]);
        rec["baseline"]["assertions"] = serde_json::json!(2);
        write(&dir, "a.json", serde_json::json!({ "g": rec }));
        let r = verdict_of(&[g], &dir, &digests(&[("g", "h")]));
        assert_eq!(r[0].state, GateState::Unproven, "{}", r[0].detail);
    }

    /// The canary runs in every falsifier job; each record must be as declared,
    /// and at least one is required.
    #[test]
    fn the_canary_is_required_and_may_run_in_every_job() {
        let c = gate("canary", Expect::Vacuous, CANARY);
        let dir = scratch("canary");
        let mut rec = record("100", "a", 1, "hc", &["canary.noop"]);
        rec["observed"] = serde_json::json!("VACUOUS");
        write(&dir, "a.json", serde_json::json!({ "canary": rec.clone() }));
        rec["run"]["job"] = serde_json::json!("b");
        write(&dir, "b.json", serde_json::json!({ "canary": rec }));
        let r = verdict_of(&[c], &dir, &digests(&[("canary", "hc")]));
        assert_eq!(r[0].state, GateState::Pass, "{}", r[0].detail);

        let empty = scratch("canary-missing");
        write(&empty, "a.json", serde_json::json!({}));
        let r = verdict_of(&[c], &empty, &digests(&[("canary", "hc")]));
        assert_eq!(r[0].state, GateState::NotRun);
    }

    /// The merged ledger takes this run's accepted records over the committed
    /// ones, and never a refused record.
    #[test]
    fn the_merged_ledger_lays_only_accepted_records_over_the_committed_one() {
        let g = gate("g", Expect::Falsifiable, TWO);
        let h = gate("h", Expect::Falsifiable, TWO);
        let dir = scratch("merge");
        let ids = ["g.one", "g.two"];
        write(
            &dir,
            "a.json",
            serde_json::json!({
                "g": record("100", "j", 1, "hg", &ids),
                "h": record("100", "j", 1, "stale", &ids),
            }),
        );
        let found = collect(&dir, "100").unwrap();
        let d = digests(&[("g", "hg"), ("h", "hh")]);
        let reports = assemble(&[g, h], &found, &d, "100", true);
        let mut base = serde_json::Map::new();
        base.insert("h".into(), serde_json::json!({ "committed": true }));
        let m = merged(base, &found, &reports);
        assert_eq!(m["g"]["run"]["id"], "100");
        assert_eq!(m["h"], serde_json::json!({ "committed": true }));
    }

    /// The real registry: every non-self-test gate needs a proof, the canary
    /// needs one, and the self-tests are not applicable. An empty directory is
    /// therefore never PASS.
    #[test]
    fn the_real_registry_with_no_proofs_is_never_pass() {
        let dir = scratch("empty");
        let gates: Vec<&'static Gate> = GATES.iter().collect();
        let reports = assemble(
            &gates,
            &collect(&dir, "1").unwrap(),
            &BTreeMap::new(),
            "1",
            true,
        );
        assert_ne!(
            SuiteVerdict::of(reports.iter().map(|r| r.state)),
            SuiteVerdict::Pass
        );
        for r in &reports {
            let g = registry::find(r.gate).unwrap();
            let selftest = g.tier == Tier::SelfTest && g.expect != Expect::Vacuous;
            if selftest {
                assert_eq!(r.state, GateState::NotApplicable, "{}", r.gate);
            } else {
                assert!(r.state.is_unknown(), "{} rendered {:?}", r.gate, r.state);
            }
        }
    }
}
