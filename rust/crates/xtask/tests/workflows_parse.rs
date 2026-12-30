//! Every GitHub workflow must be parseable YAML.
//!
//! This exists because it was not checked, and the consequence was total: a
//! step name containing `: ` —
//!
//! ```yaml
//! - name: Gate — lsp (Neovim editor-parity: 17 symbol-class + 32 corpus + 3 realffi cases)
//! ```
//!
//! is invalid inside an unquoted plain scalar. GitHub could not parse
//! `rust-ci.yml`, so the run died in 0 s with "workflow file issue" and EVERY
//! job — corpus, macOS determinism, lsp-fuzz, postgres, the budget assert —
//! was skipped. A compiler change reached `main` with zero CI verification, and
//! the failure looked like a red X rather than like nothing having run.
//!
//! `xtask ci-scan` could not catch it: it reads workflows LINE BY LINE to
//! extract gate names and never parses the document. So the cycle whose premise
//! is "a gate that cannot fail is worse than no gate" ended with a CI
//! definition that could not RUN, guarded by nothing.
//!
//! Parsing is the whole assertion. A workflow that parses can still be wrong;
//! a workflow that does not parse cannot check anything at all.

#[path = "support/yaml.rs"]
mod yaml;

use std::path::PathBuf;

fn workflows() -> Vec<PathBuf> {
    let dir = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../.github/workflows"
    ));
    let mut out: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| matches!(p.extension().and_then(|x| x.to_str()), Some("yml" | "yaml")))
        .collect();
    out.sort();
    assert!(
        !out.is_empty(),
        "no workflows found — the glob is wrong, not the repo"
    );
    out
}

#[test]
fn every_workflow_is_parseable_yaml() {
    let mut bad = Vec::new();
    for path in workflows() {
        let text = std::fs::read_to_string(&path).expect("read workflow");
        if let Err(e) = yaml::parse(&text) {
            bad.push(format!("{}: {e}", path.display()));
        }
    }
    assert!(
        bad.is_empty(),
        "workflow(s) are not valid YAML — GitHub will refuse the whole file and \
         run NOTHING:\n  {}\nA `:` followed by a space inside an unquoted step \
         name is the usual cause; wrap the value in single quotes.",
        bad.join("\n  ")
    );
}

/// The reader the gate above relies on refuses what GitHub refuses and reads
/// the rest as YAML 1.2 (serde_yaml's reading, which these tests were written
/// against before v0.33.0 moved to serde-saphyr).
#[test]
fn the_yaml_reader_is_as_strict_as_github() {
    // The step name that once made GitHub run nothing.
    let bad = "jobs:\n  a:\n    steps:\n      - name: Gate — lsp (Neovim editor-parity: 17 cases)\n        run: x\n";
    assert!(
        yaml::parse(bad).is_err(),
        "`: ` in a plain scalar must not parse"
    );
    // A key written twice in one mapping.
    assert!(
        yaml::parse("a: 1\na: 2\n").is_err(),
        "a duplicate key must not parse"
    );
    // YAML 1.2: `on` is the key "on", `yes` / `off` are text, `1_000` is text.
    let doc =
        yaml::parse("on:\n  push: {}\nx: [yes, off, 1_000, 0755, true, 30]\n").expect("parses");
    assert!(doc.get("on").is_some(), "`on:` is the key \"on\": {doc}");
    assert_eq!(
        doc["x"],
        serde_json::json!(["yes", "off", "1_000", "0755", true, 30]),
        "YAML 1.2 scalars"
    );
    // Quoted scalars stay text, and the standard `!!str` tag wins.
    let doc = yaml::parse("p: \"8080\"\nq: '1_0'\nr: !!str 5\n").expect("parses");
    assert_eq!(
        doc,
        serde_json::json!({ "p": "8080", "q": "1_0", "r": "5" }),
        "quoted and tagged scalars"
    );
    // serde-saphyr 3: an integer too large for a JSON number is refused. The
    // 2.x reader rounded it to a float, which silently changed the value.
    assert!(
        yaml::parse("big: 123456789012345678901234567890\n").is_err(),
        "an over-long integer must not be rounded"
    );
}

/// A parseable workflow must still have the shape GitHub requires, or it parses
/// and then does nothing useful.
#[test]
fn every_workflow_declares_jobs_with_steps() {
    for path in workflows() {
        let text = std::fs::read_to_string(&path).expect("read workflow");
        let doc: serde_json::Value = yaml::parse(&text).expect("parsed above");
        let jobs = doc
            .get("jobs")
            .unwrap_or_else(|| panic!("{}: no `jobs`", path.display()));
        let map = jobs
            .as_object()
            .unwrap_or_else(|| panic!("{}: `jobs` is not a mapping", path.display()));
        assert!(!map.is_empty(), "{}: `jobs` is empty", path.display());
        for (name, job) in map {
            let name = name.as_str();
            // A job either runs steps or delegates to a reusable workflow.
            let has_steps = job
                .get("steps")
                .and_then(|s| s.as_array())
                .is_some_and(|s| !s.is_empty());
            let has_uses = job.get("uses").is_some();
            assert!(
                has_steps || has_uses,
                "{}: job `{name}` has neither `steps` nor `uses`",
                path.display()
            );
        }
    }
}

/// The fan-in must actually fan in.
///
/// `ci-green` asserts every job in its `needs` succeeded, and is the check
/// INTENDED to be the single required one. A job that is NOT in that list still
/// runs and still shows a red X on the run, but `ci-green` goes green without
/// it — so once promoted, that job stops blocking merges.
///
/// STATE OF THE WORLD, verified 2026-08-13 against
/// `GET /branches/main/protection`: `required_status_checks.contexts` is
/// `["ci-green"]`. So the property IS load-bearing — a job missing from the
/// `needs` list genuinely stops blocking merges.
///
/// This docstring has now been wrong in BOTH directions, which is worth leaving
/// on the record. It first claimed required checks were enabled when they were
/// not (a Judge caught it). It was corrected to "no required status checks at
/// all" — true at that moment — and then `ci-green` was promoted an hour later
/// and the docstring was not updated, so a second Judge caught the same
/// sentence being false with the sign flipped.
///
/// The lesson is not "write it more carefully". It is that a fact about repo
/// SETTINGS cannot be verified from inside this tree, so any statement about it
/// here is a snapshot with a date attached, not an invariant. If it matters
/// enough to assert, query the API; otherwise say when it was last checked and
/// let the reader re-check.
///
/// Weakenings worth knowing, same query: `strict: false` (no up-to-date
/// requirement before merge), `enforce_admins: false`,
/// `required_approving_review_count: 0`.
///
/// So the `needs` list is load-bearing, and it is hand-maintained. Adding a job
/// and forgetting the one-line `needs` entry produces a gate that reports and
/// enforces nothing, which is indistinguishable from the failure this whole
/// cycle was opened to remove.
///
/// This is the general form of a hole found on 2026-08-12: the harness `T2`
/// tier — 383 behavioural assertions including the `Dict` key×operation
/// crossing built after #174 escaped — was in no workflow at all. Wiring it in
/// fixed that instance; this test is what stops the next one, one layer up.
#[test]
fn ci_green_needs_every_other_job_in_its_workflow() {
    let path = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../.github/workflows/rust-ci.yml"
    ));
    let text = std::fs::read_to_string(&path).expect("read rust-ci.yml");
    let doc: serde_json::Value = yaml::parse(&text).expect("rust-ci.yml parses");
    let jobs = doc
        .get("jobs")
        .and_then(|j| j.as_object())
        .expect("`jobs` mapping");

    let all: Vec<String> = jobs
        .keys()
        .map(|k| k.as_str())
        .filter(|n| *n != "ci-green")
        .map(str::to_string)
        .collect();
    assert!(
        all.len() > 5,
        "only {} job(s) found besides ci-green — the parse is wrong, and a test \
         that inspects nothing passes silently",
        all.len()
    );

    let needs = jobs
        .get("ci-green")
        .and_then(|g| g.get("needs"))
        .expect("ci-green declares `needs`");
    let declared: Vec<String> = match needs {
        serde_json::Value::Array(s) => s
            .iter()
            .filter_map(|v| v.as_str())
            .map(str::to_string)
            .collect(),
        serde_json::Value::String(s) => vec![s.clone()],
        other => panic!("ci-green `needs` is neither a list nor a string: {other:?}"),
    };

    let missing: Vec<&String> = all.iter().filter(|j| !declared.contains(j)).collect();
    assert!(
        missing.is_empty(),
        "job(s) in rust-ci.yml are NOT in `ci-green.needs`, so they do not block a \
         merge — the required check can go green while they are red:\n  {}\n\
         Add each to the `needs:` list.",
        missing
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join("\n  ")
    );

    // The inverse: a `needs` entry naming a job that no longer exists makes the
    // whole fan-in job fail to schedule, which branch protection sees as a
    // missing check rather than a failure.
    let phantom: Vec<&String> = declared.iter().filter(|d| !all.contains(d)).collect();
    assert!(
        phantom.is_empty(),
        "ci-green `needs` names job(s) that do not exist in rust-ci.yml:\n  {}",
        phantom
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join("\n  ")
    );
}

/// Every harness TIER that has gates must be invoked by something.
///
/// This is the general form of a defect found three times in one cycle. Gate
/// selection is exact tier equality (`harness/mod.rs`: `g.tier ==
/// o.tier.unwrap_or(Tier::T1)`), so `--tier t1` runs T1 and nothing else. A gate
/// registered at any other tier is therefore invisible unless some workflow or
/// script names that tier explicitly.
///
/// What that cost, in order of discovery:
///   * **T2** — 383 behavioural assertions, including the `Dict` key ×
///     access-shape crossing built after #174's `Dict.foldl` panic reached a
///     release. Executed by nothing.
///   * **T3** — `apps-ledger-postgres`, `apps-dispatch-postgres`, `apps-fleet`.
///     Executed by nothing.
///   * **T4** — `apps-ffi-scale`, the pre-release FFI-scale benchmark whose
///     entire purpose is to run at release. Executed by nothing.
///
/// Each was registered, budgeted, documented, and dead. The registry even
/// records falsifying mutations proving some of them CAN fail — proofs against
/// gates nothing invoked.
///
/// A tier nobody runs is indistinguishable from a tier that does not exist, so
/// this asserts the invocation exists rather than trusting that someone
/// remembered. It deliberately checks BOTH workflows and scripts: a tier run
/// only by `preflight-tag.sh` is weaker than one in CI, but it is not dead, and
/// this test is about deadness.
/// The comment that explains `ci-green` sits directly above the job: a job
/// added between the two (the leak gate once was) reads as the subject of
/// that comment, and `ci-green` is left with none.
#[test]
fn the_ci_green_comment_sits_directly_above_ci_green() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../.github/workflows/rust-ci.yml"
    );
    let text = std::fs::read_to_string(path).expect("read rust-ci.yml");
    let lines: Vec<&str> = text.lines().collect();
    let job = lines
        .iter()
        .position(|l| *l == "  ci-green:")
        .expect("rust-ci.yml has a `ci-green` job");
    // The comment block directly above the job: every line up to the job is a
    // comment, back to the blank line before it.
    let start = lines[..job]
        .iter()
        .rposition(|l| !l.trim_start().starts_with('#'))
        .map_or(0, |i| i + 1);
    let block = &lines[start..job];
    assert!(
        block.first().is_some_and(
            |l| l.starts_with("  # ONE check that is true iff every job above succeeded")
        ),
        "the comment directly above `ci-green:` must be the one that explains it, \
         starting `# ONE check that is true iff every job above succeeded`; found:\n{}",
        block.join("\n")
    );
    assert!(
        !block.iter().any(|l| l.contains("── ")),
        "another job's heading comment sits inside the ci-green comment:\n{}",
        block.join("\n")
    );
}

#[test]
fn every_harness_tier_with_gates_is_invoked_somewhere() {
    let repo = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));

    // Which tiers the registry actually assigns to gates.
    let registry = std::fs::read_to_string(repo.join("rust/crates/xtask/src/harness/registry.rs"))
        .expect("read registry.rs");
    let mut needed: Vec<&str> = Vec::new();
    for (marker, flag) in [
        ("Tier::T1", "t1"),
        ("Tier::T2", "t2"),
        ("Tier::T3", "t3"),
        ("Tier::T4", "t4"),
    ] {
        if registry.contains(marker) {
            needed.push(flag);
        }
    }
    assert!(
        needed.len() >= 3,
        "found only {} tier(s) in registry.rs — the scan is wrong, and a test \
         that inspects nothing passes silently",
        needed.len()
    );

    // Everything that could invoke one.
    // EXECUTABLE content only.
    //
    // This scanned raw file text until a review defeated it: the explanatory
    // comments THIS VERY CYCLE added to `nightly-sweep.yml` —
    //
    //   # that reviewed that fix: `harness --tier t3` was invoked by NOTHING.
    //   # `release.yml`'s `--tier t1` and (as of this cycle) nightly's `--tier t2`.
    //
    // contain the exact strings the scan looked for. Deleting BOTH real
    // invocations left the test green. A gate satisfied by prose ABOUT the gate
    // is the purest form of the vacuity this cycle exists to remove, and I wrote
    // the prose that satisfied it.
    //
    // So: workflows are PARSED and only `jobs.*.steps[].run` bodies count;
    // scripts have comment lines stripped. A comment can no longer vouch for an
    // invocation that is not there.
    let mut haystack = String::new();
    for path in workflows() {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(doc) = yaml::parse(&text) else {
            continue;
        };
        let Some(jobs) = doc.get("jobs").and_then(|j| j.as_object()) else {
            continue;
        };
        for (_, job) in jobs {
            let Some(steps) = job.get("steps").and_then(|s| s.as_array()) else {
                continue;
            };
            for step in steps {
                if let Some(run) = step.get("run").and_then(|r| r.as_str()) {
                    haystack.push_str(run);
                    haystack.push('\n');
                }
            }
        }
    }
    let scripts = repo.join("scripts");
    if let Ok(rd) = std::fs::read_dir(&scripts) {
        for e in rd.filter_map(|e| e.ok()) {
            let p = e.path();
            if !p.is_file() {
                continue;
            }
            let Ok(t) = std::fs::read_to_string(&p) else {
                continue;
            };
            for line in t.lines() {
                if !line.trim_start().starts_with('#') {
                    haystack.push_str(line);
                    haystack.push('\n');
                }
            }
        }
    }
    assert!(
        haystack.contains("--tier"),
        "no `--tier` invocation found in any workflow `run:` step or script — \
         the scan is broken, not the repo"
    );

    // A tier also runs when every one of its gates is proven by a falsifier
    // line: the proof's baseline is the gate's verdict (the release's
    // `suite-verdict` requires it green with the exact assertion count). The
    // release proves the pre-release tier (T4) that way and no longer runs it
    // a second time as a tier line.
    let proven = falsifier_only_union(&haystack);
    let registered = registered_gates();
    let dead: Vec<&str> = needed
        .iter()
        .copied()
        .filter(|t| !haystack.contains(&format!("--tier {t}")))
        .filter(|t| {
            let tier = t.to_ascii_uppercase();
            let gates: Vec<&String> = registered
                .iter()
                .filter(|(_, g)| *g == tier)
                .map(|(n, _)| n)
                .collect();
            gates.is_empty() || !gates.iter().all(|g| proven.iter().any(|p| p == *g))
        })
        .collect();
    assert!(
        dead.is_empty(),
        "harness tier(s) have registered gates but are invoked by NO workflow \
         and NO script: {}\n\n\
         Gate selection is exact tier equality, so those gates run nowhere — \
         registered, budgeted, and dead. Add a `harness --tier <t>` invocation \
         to a workflow (or, for a pre-release tier, to release.yml), or move the \
         gates to a tier that runs.",
        dead.join(", ")
    );
}

/// Every workflow that gates a COMMIT to `main` must be one the required check
/// actually covers.
///
/// `ci_green_needs_every_other_job_in_its_workflow` inspects `rust-ci.yml` and
/// nothing else, and a review defeated it exactly there: drop in a second
/// push-triggered workflow with a failing job and all three tests stay green,
/// because `ci-green` — the single required status check — knows nothing about
/// other files. The job goes red on the run and the merge proceeds.
///
/// So the fan-in is only as good as the set of workflows it can see. A workflow
/// that runs per-commit on `main` is either:
///   * `rust-ci.yml`, whose jobs `ci-green` fans in and which the sibling test
///     keeps complete; or
///   * on the list below, WITH a reason — meaning someone decided out loud that
///     its failure should not block a merge.
///
/// Anything else is a gate whose verdict nobody is required to honour, which is
/// the same shape as a gate that does not run.
///
/// Workflows triggered only by tags, schedules, or manual dispatch are out of
/// scope: they do not gate a commit, and their coverage is asserted by
/// `every_harness_tier_with_gates_is_invoked_somewhere` instead.
const NON_BLOCKING_PER_COMMIT_WORKFLOWS: &[(&str, &str)] = &[
    (
        "piv.yml",
        "runs the PIV 1.2 check `piv/validate` with a signed piv.pyz from \
         anzellai/piv. It reports as its own required check, so it does \
         not fan in to `ci-green`.",
    ),
    (
        "docs-site.yml",
        "publishes the GitHub Pages docs site. A publish failure is a broken \
         deploy, not a broken compiler, and holding merges on it would couple the \
         source of truth to a hosting side effect.",
    ),
    (
        "ai-trainer-bundles.yml",
        "builds the sky-trainer release bundles (MLX from source, 30 to 90 \
         minutes). Its push trigger is the feat/std-ai-lifecycle branch only, \
         filtered to the trainer's own files, so it never runs on a commit to \
         main; a dispatch only works for a workflow on the default branch, and \
         this push is how the branch builds and tests a bundle before it merges. \
         It never publishes from a branch push (the_trainer_bundles_are_pinned_\
         tested_and_published_from_the_pin), and a release gates on its own run.",
    ),
    (
        "codeql.yml",
        "uploads CodeQL results (Go, Rust, JavaScript, Actions) to code \
         scanning on every push and PR. A new query can flag unchanged code on \
         any day, and a medium result needs a person's review, not a held \
         merge; holding ci-green on it would also add a 40 to 70 minute Rust \
         analysis to the T1 tier. The blocking CodeQL gate is gate-codeql in \
         release.yml, which fails a release on a HIGH or CRITICAL result and \
         proves itself with a falsifier. No codeql.yml job or step is \
         continue-on-error.",
    ),
];

#[test]
fn every_per_commit_workflow_is_covered_by_the_required_check_or_declared() {
    let mut offenders = Vec::new();
    let mut checked = 0usize;

    for path in workflows() {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        let text = std::fs::read_to_string(&path).expect("read workflow");
        let doc: serde_json::Value = yaml::parse(&text).expect("parses");

        // `on:` — note YAML parses a bare `on` key as the BOOLEAN true, which is
        // why this looks up both spellings. Getting that wrong makes the test
        // silently inspect nothing.
        let on = doc.get("on");
        let Some(on) = on else { continue };

        let gates_a_commit = ["push", "pull_request"].iter().any(|trigger| {
            let Some(t) = on.get(*trigger) else {
                return false;
            };
            // A trigger gates a commit UNLESS it is restricted to tags only.
            //
            // The previous form was `has_branches || (!has_tags &&
            // !t.is_object())`, and a review defeated it: `push: { paths: ['**'] }`
            // is a mapping, has no `tags`, has no `branches` — so it was
            // classified as NOT gating a commit, while GitHub runs it on every
            // push to main. `branches-ignore:` defeated it the same way. The
            // probe was a workflow whose only job is `run: exit 1`, and all
            // three tests stayed green.
            //
            // Inverted to fail safe: only an explicitly TAG-ONLY trigger is
            // exempt. Anything else — a bare `push:`, `paths:`,
            // `branches-ignore:`, a shape not thought of yet — counts as
            // commit-gating and must be covered or declared. A new trigger form
            // now lands on the strict side by default.
            let is_tag_only = t.is_object()
                && t.get("tags").is_some()
                && t.get("branches").is_none()
                && t.get("branches-ignore").is_none()
                && t.get("paths").is_none()
                && t.get("paths-ignore").is_none();
            !is_tag_only
        });
        if !gates_a_commit {
            continue;
        }
        checked += 1;

        let covered = name == "rust-ci.yml"
            || NON_BLOCKING_PER_COMMIT_WORKFLOWS
                .iter()
                .any(|(n, _)| *n == name);
        if !covered {
            offenders.push(name);
        }
    }

    assert!(
        checked >= 2,
        "only {checked} per-commit workflow(s) found — the trigger parse is \
         wrong (a bare `on:` key parses as the boolean true in YAML), and a test \
         that inspects nothing passes silently"
    );
    assert!(
        offenders.is_empty(),
        "workflow(s) run on every commit to `main` but are NOT covered by the \
         `ci-green` required check:\n  {}\n\n\
         `ci-green` fans in `rust-ci.yml` only, so these can go red while the \
         required check goes green and the merge proceeds. Either move the jobs \
         into rust-ci.yml (where the fan-in keeps them), or add the workflow to \
         NON_BLOCKING_PER_COMMIT_WORKFLOWS with a written reason — an explicit \
         decision that its failure should not block a merge.",
        offenders.join("\n  ")
    );
}

/// The allowlist must carry reasons, not just names. An entry with an empty
/// reason is a silent exemption, which is the thing being prevented.
#[test]
fn every_non_blocking_declaration_states_why() {
    for (name, reason) in NON_BLOCKING_PER_COMMIT_WORKFLOWS {
        assert!(
            reason.len() > 40,
            "`{name}` is exempted from the required check with no real reason \
             ({} chars). Write why its failure must not block a merge.",
            reason.len()
        );
        assert!(
            workflows()
                .iter()
                .any(|p| p.file_name().and_then(|n| n.to_str()) == Some(*name)),
            "`{name}` is exempted but no such workflow exists — a stale \
             exemption silently widens the hole it was carved for"
        );
    }
}

// ---------------------------------------------------------------------------
// Contexts a job-level key is not allowed to name
// ---------------------------------------------------------------------------

/// Contexts that are available in NO job-level key.
///
/// GitHub's context-availability table varies per key — `matrix` is legal in a
/// job `env:` and not in `runs-on:`, `secrets` is legal in `env:` and not in
/// `if:` — so this list is deliberately the intersection: four contexts that no
/// job-level key may ever name, which is a rule with no false positives.
///
/// `runner` is the one that bit. `nightly-sweep.yml` carried
///
/// ```yaml
///     env:
///       OUT: ${{ runner.temp }}/bundles
/// ```
///
/// on a job, and the penalty is not a warning about one variable: GitHub
/// refuses to parse the FILE. The run is created, has zero jobs, finishes in
/// 0 s and is attributed to whatever push arrived — so the nightly sweep, the
/// browser tier and the real-bundle licence gate all stopped running while the
/// red looked like a nightly problem on a branch nobody reads.
///
/// That is the same outage this file's header describes, reached through a
/// different door: `every_workflow_is_parseable_yaml` passes, because the YAML
/// is fine and it is GitHub's expression checker that refuses it.
const NO_JOB_LEVEL_KEY_MAY_USE: [&str; 4] = ["runner", "steps", "job", "env"];

/// Job-level keys evaluated BEFORE the job has a runner, a step or an
/// environment — so an expression in one of them cannot name those.
const JOB_LEVEL_KEYS: [&str; 5] = [
    "env",
    "if",
    "runs-on",
    "timeout-minutes",
    "continue-on-error",
];

/// Every `${{ … }}` span in a string, inner text only.
fn expressions(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find("${{") {
        rest = &rest[open + 3..];
        match rest.find("}}") {
            Some(close) => {
                out.push(&rest[..close]);
                rest = &rest[close + 2..];
            }
            // Unterminated — GitHub would reject it too, but that is the
            // parser's complaint to make, not this test's.
            None => break,
        }
    }
    out
}

/// The context names an expression reads: an identifier immediately followed
/// by `.`. `runner.temp` yields `runner`; `fromJSON('["a"]')` yields nothing.
fn contexts_used(expr: &str) -> Vec<String> {
    let bytes: Vec<char> = expr.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() || bytes[i] == '_' {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == '_' || bytes[i] == '-')
            {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == '.' {
                out.push(bytes[start..i].iter().collect());
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Every scalar string reachable from a YAML value, however nested.
fn scalars(v: &serde_json::Value, out: &mut Vec<String>) {
    match v {
        serde_json::Value::String(s) => out.push(s.clone()),
        serde_json::Value::Array(xs) => xs.iter().for_each(|x| scalars(x, out)),
        serde_json::Value::Object(m) => m.iter().for_each(|(k, x)| {
            out.push(k.clone());
            scalars(x, out);
        }),
        _ => {}
    }
}

#[test]
fn job_level_keys_name_only_contexts_that_exist_yet() {
    let mut bad = Vec::new();
    for path in workflows() {
        let text = std::fs::read_to_string(&path).expect("read workflow");
        let doc: serde_json::Value = yaml::parse(&text).expect("parsed above");
        let Some(jobs) = doc.get("jobs").and_then(|j| j.as_object()) else {
            continue;
        };
        for (job_name, job) in jobs {
            let job_name = job_name.as_str();
            for key in JOB_LEVEL_KEYS {
                let Some(value) = job.get(key) else { continue };
                let mut strings = Vec::new();
                scalars(value, &mut strings);
                for s in &strings {
                    for expr in expressions(s) {
                        for ctx in contexts_used(expr) {
                            if NO_JOB_LEVEL_KEY_MAY_USE.contains(&ctx.as_str()) {
                                bad.push(format!(
                                    "{}: job `{job_name}` key `{key}` uses `{ctx}.` in `${{{{{expr}}}}}`",
                                    path.display()
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(
        bad.is_empty(),
        "a job-level key names a context that does not exist at job level. \
         GitHub does not warn: it REFUSES THE WHOLE FILE, and the run then has \
         zero jobs, zero logs and a 0 s red that reads like a flake:\n  {}\n\
         Set the value from a step instead — `echo \"OUT=$RUNNER_TEMP/x\" >> \
         \"$GITHUB_ENV\"` — or move the expression to the step that uses it, \
         where `runner`/`steps`/`env` are available.",
        bad.join("\n  ")
    );
}

/// The gate must be able to go red. A test that only ever sees a clean tree
/// proves nothing about what it would do with a dirty one.
#[test]
fn the_job_level_context_check_catches_the_shape_that_broke_nightly_sweep() {
    let doc: serde_json::Value = yaml::parse(
        "jobs:\n  b:\n    runs-on: ubuntu-latest\n    env:\n      OUT: ${{ runner.temp }}/bundles\n    steps:\n      - run: true\n",
    )
    .expect("fixture parses");
    let env = doc
        .get("jobs")
        .and_then(|j| j.get("b"))
        .and_then(|b| b.get("env"))
        .expect("fixture has a job env");
    let mut strings = Vec::new();
    scalars(env, &mut strings);
    let found: Vec<String> = strings
        .iter()
        .flat_map(|s| expressions(s))
        .flat_map(contexts_used)
        .filter(|c| NO_JOB_LEVEL_KEY_MAY_USE.contains(&c.as_str()))
        .collect();
    assert_eq!(
        found,
        vec!["runner".to_string()],
        "the check no longer sees the original defect"
    );

    // …and does not fire on the expressions the workflows legitimately use.
    for ok in [
        "${{ github.workspace }}/.gocache",
        "${{ needs.setup.outputs.sha }}",
        "${{ github.event_name != 'workflow_dispatch' || contains(fromJSON('[\"both\"]'), inputs.only) }}",
        "${{ matrix.os }}",
        "${{ secrets.GITHUB_TOKEN }}",
    ] {
        let hits: Vec<String> = expressions(ok)
            .into_iter()
            .flat_map(contexts_used)
            .filter(|c| NO_JOB_LEVEL_KEY_MAY_USE.contains(&c.as_str()))
            .collect();
        assert!(hits.is_empty(), "false positive on `{ok}`: {hits:?}");
    }
}

/// The census + ratchet gates must run on a PR, not only at release.
///
/// # The defect
///
/// `config-surface` and `config-matrix` are both `Tier::T1`, and the repo's
/// only `harness --tier t1` invocation lived in `release.yml`; `denominators
/// --check` and `coverage-ledger --check` were likewise release-only steps.
/// Gate selection is exact tier equality, so nothing on a pull request could
/// reach any of them.
///
/// The consequence was live on this branch: `xtask config-surface --check` was
/// RED on a clean tree at HEAD — `STALE — summary.documented_names: 88 -> 89` —
/// because `SKY_HTTP_CLIENT_TIMEOUT` was added one commit AFTER the census was
/// regenerated. The series left its own gate red at merge and nothing noticed,
/// because nothing ran it until a tag was cut.
///
/// # What this asserts
///
/// Each invocation below appears in the `run:` body of a `rust-ci.yml` job that
/// `ci-green` fans in — the only place a step both runs on a PR AND blocks a
/// merge. Parsed, never grepped as raw text: a comment mentioning an invocation
/// must not vouch for one, which is exactly how the sibling tier-invocation
/// test was defeated once already.
const REQUIRED_ON_PR: &[(&str, &str)] = &[
    (
        "config-surface --check",
        "the sky.toml + env census. Drifts on any commit that adds a documented \
         name or a reader, which is to say on ordinary work",
    ),
    (
        "denominators --check",
        "how much surface exists. A DECREASE is a coverage claim shrinking",
    ),
    (
        "coverage-ledger --check",
        "how strongly each surface is covered. A surface getting weaker fails here",
    ),
    (
        "--only config-matrix",
        "every covered setting's effective value, observed from running binaries",
    ),
];

#[test]
fn the_census_and_ratchet_gates_run_on_a_pull_request() {
    let path = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../.github/workflows/rust-ci.yml"
    ));
    let text = std::fs::read_to_string(&path).expect("read rust-ci.yml");
    let doc: serde_json::Value = yaml::parse(&text).expect("rust-ci.yml parses");
    let jobs = doc
        .get("jobs")
        .and_then(|j| j.as_object())
        .expect("`jobs` mapping");

    // Only jobs the required check fans in count: a step in a job `ci-green`
    // does not need can go red while the merge proceeds.
    let fanned: Vec<String> = jobs
        .get("ci-green")
        .and_then(|g| g.get("needs"))
        .and_then(|n| n.as_array())
        .map(|s| {
            s.iter()
                .filter_map(|v| v.as_str())
                .map(str::to_string)
                .collect()
        })
        .expect("ci-green declares a `needs` list");
    assert!(
        fanned.len() > 5,
        "ci-green fans in only {} job(s) — the parse is wrong",
        fanned.len()
    );

    let mut haystack = String::new();
    for (name, job) in jobs {
        let name = name.as_str();
        if !fanned.contains(&name.to_string()) {
            continue;
        }
        let Some(steps) = job.get("steps").and_then(|s| s.as_array()) else {
            continue;
        };
        for step in steps {
            if let Some(run) = step.get("run").and_then(|r| r.as_str()) {
                haystack.push_str(run);
                haystack.push('\n');
            }
        }
    }
    assert!(
        haystack.contains("xtask"),
        "no `xtask` invocation found in any fanned-in job's `run:` body — the \
         scan is broken, not the repo"
    );

    let missing: Vec<String> = REQUIRED_ON_PR
        .iter()
        .filter(|(inv, _)| !haystack.contains(inv))
        .map(|(inv, why)| format!("`{inv}` — {why}"))
        .collect();
    assert!(
        missing.is_empty(),
        "gate invocation(s) run only at RELEASE, so drift lands on `main` \
         unnoticed and is discovered when a tag is cut:\n  {}\n\n\
         Add each to a `rust-ci.yml` job that `ci-green` needs.",
        missing.join("\n  ")
    );
}

/// The release gate must run the FULL tier suite — every tier, nothing deferred
/// to the nightly. This makes CLAUDE.md §0.2.1 (INVIOLABLE) structural.
///
/// # Why this exists
///
/// The per-commit `ci-green` fan-in runs a deliberately LIGHT tier so commits
/// stay fast, and the heaviest gates — the T2 `behaviour-corpus` (which `go
/// build`s AND RUNS every combinatorial fixture), the T3 Postgres app tier, the
/// falsifier proofs, and the full `example-sweep` (build AND run every example,
/// not just `sky check`) — ran ONLY in the nightly. That split is correct for a
/// commit and WRONG for a release: a release is the point where *everything we
/// know how to test must be green* is the gate.
///
/// The lesson (2026-08-20): a `record_update` typed-emit codegen regression
/// shipped in v0.21.0. It type-checked, all examples built, both downstream apps
/// deployed — and the nightly T2 behaviour-corpus caught it the MORNING AFTER
/// the release, one tier too late, after users could already `sky upgrade`. A
/// gate we own found a defect a gate we own should have blocked at the tag.
///
/// # What this asserts
///
/// The release gate is fanned out into several concurrent jobs (`gate-core`,
/// `gate-t2`, `gate-app`, `gate-falsifiers`, `gate-sweep`) that `release:
/// needs:` all list, so publication is blocked until every one is green. The
/// UNION of their `run:` bodies must invoke, at minimum: the T2 tier, the T3
/// tier, the falsifier verification, and a full `example-sweep.sh` that is NOT
/// `--build-only` (it must RUN each example, not just compile it). T1 and T4
/// already had explicit tests / were present; T2/T3/falsifiers/sweep are the
/// tiers that were nightly-only and are the point of §0.2.1.
///
/// It scans every job whose name starts with `gate` (the release gate family),
/// so splitting a tier into its own sibling job does not create a gap — the
/// invocation only has to live in ONE of them.
///
/// Parsed, never grepped as raw text — a comment mentioning `--tier t2` must not
/// vouch for an invocation that is not there, which is exactly how the sibling
/// tier-invocation test was defeated once already.
#[test]
fn the_release_gate_runs_the_full_tier_suite() {
    let path = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../.github/workflows/release.yml"
    ));
    let text = std::fs::read_to_string(&path).expect("read release.yml");
    let doc: serde_json::Value = yaml::parse(&text).expect("release.yml parses");
    let jobs = doc
        .get("jobs")
        .and_then(|j| j.as_object())
        .expect("`jobs` mapping");

    // Every job in the release gate family (`gate-*`). The old single `gate`
    // job was split into these; collecting all of them means an invocation
    // moving between sibling jobs is still counted.
    let gate_jobs: Vec<(&str, &serde_json::Value)> = jobs
        .iter()
        .map(|(k, v)| (k.as_str(), v))
        .filter(|(n, _)| n.starts_with("gate"))
        // A job switched off with `if: false` runs nothing. Its `run:` bodies must
        // not vouch for a tier — that is how the interim "lean release" kept this
        // test green while T2 and the falsifier proofs ran in no release job.
        .filter(|(_, v)| !job_is_disabled(v))
        .collect();
    assert!(
        gate_jobs.len() >= 2,
        "found {} release gate job(s) whose name starts with `gate` — the split \
         collapsed or the parse is wrong",
        gate_jobs.len()
    );

    // EXECUTABLE content only — `run:` bodies across every gate job, never step
    // names or comments.
    let mut haystack = String::new();
    for (_name, job) in &gate_jobs {
        let Some(steps) = job.get("steps").and_then(|s| s.as_array()) else {
            continue;
        };
        for step in steps {
            if let Some(run) = step.get("run").and_then(|r| r.as_str()) {
                haystack.push_str(run);
                haystack.push('\n');
            }
        }
    }
    assert!(
        haystack.contains("xtask"),
        "no `xtask` invocation found in any `gate*` job step `run:` body — the \
         parse is broken, not the repo"
    );

    // Each required invocation, with why it is load-bearing at a release.
    let required: &[(&str, &str)] = &[(
        "--verify-falsifiers",
        "proves each gate's declared mutation STILL reddens it — the proofs \
             `suite-verdict` (`harness --assemble`) checks. Ran only in the nightly",
    )];
    let mut missing: Vec<String> = required
        .iter()
        .filter(|(inv, _)| !haystack.contains(inv))
        .map(|(inv, why)| format!("`{inv}` — {why}"))
        .collect();
    // The T2 behaviour corpus (it caught the v0.21.0 `record_update`
    // regression a tier too late because it was nightly-only) and the T3
    // Layer-2 app tier (the only Postgres app coverage) run as the BASELINES
    // of their falsifier proofs, which are their verdicts: `suite-verdict`
    // requires each green with its exact assertion count, from this run.
    let proven = falsifier_only_union(&haystack);
    for (gate, tier) in registered_gates() {
        if (tier == "T2" || tier == "T3") && !proven.iter().any(|g| *g == gate) {
            missing.push(format!(
                "`{gate}` ({tier}) — no release falsifier job proves it, so its baseline \
                 (its verdict) runs nowhere"
            ));
        }
    }

    // The example-sweep must build AND run. A `--build-only` invocation compiles
    // every example but never executes one, so it would NOT have caught the
    // v0.21.0 regression (which type-checked and built); it must be absent.
    let sweep_present = haystack.contains("example-sweep.sh");
    let sweep_is_build_only = haystack.contains("example-sweep.sh --build-only")
        || haystack.contains("example-sweep.sh")
            && haystack
                .lines()
                .filter(|l| l.contains("example-sweep.sh"))
                .any(|l| l.contains("--build-only"));

    let mut problems = missing;
    if !sweep_present {
        problems.push(
            "`example-sweep.sh` — the full clean-slate sweep that builds AND RUNS \
             every example incl. FFI/Std.Db. Ran only in the nightly"
                .to_string(),
        );
    } else if sweep_is_build_only {
        problems.push(
            "`example-sweep.sh` is invoked with `--build-only`, which only \
             compiles — it must RUN each example (drop the flag), or a regression \
             that builds but panics at runtime ships"
                .to_string(),
        );
    }

    assert!(
        problems.is_empty(),
        "release.yml's `gate*` jobs do NOT run the full tier suite. CLAUDE.md \
         §0.2.1 (INVIOLABLE) requires every tier at a release — nothing deferred \
         to the nightly, which is exactly the gap that let the v0.21.0 \
         `record_update` codegen regression ship. Missing:\n  {}\n\n\
         Add each to a `run:` step of one of the `gate-*` jobs (T3 also needs the \
         `services: postgres` container on that job, and every `gate-*` job must \
         be in `release: needs:`). Mirror nightly-sweep.yml's invocations.",
        problems.join("\n  ")
    );
}

/// In the release gate, the step that installs the compiler (`scripts/build.sh`
/// → `sky-out/sky`) MUST run BEFORE the codegen build+run step (`xtask
/// build-run`, whose `live`-shape examples spawn `sky build`).
///
/// The v0.23.0 release publish failed at exactly this point: `build-run --all`
/// ran first, so every live example died with `sky build spawn: No such file or
/// directory (os error 2)` while four platform binaries had already built —
/// publication blocked on step order, not a defect. The fix was a hand-edit to
/// the order; this test locks it, because the other checks in this file are
/// presence-only and both steps WERE present — just in the wrong order.
///
/// The gate is now split across `gate-*` jobs and the compiler install lives in
/// the `.github/actions/gate-setup` COMPOSITE action (a `uses:` step), so this
/// asserts, in whichever gate job runs `build-run`, that a compiler-installing
/// step precedes it — either a `run:` invoking `scripts/build.sh` (belt) or the
/// `gate-setup` composite that runs it (braces). It also asserts the composite
/// actually installs the compiler, so the `uses:` reference is not vacuous.
#[test]
fn release_gate_installs_the_compiler_before_build_run() {
    let path = workflows()
        .into_iter()
        .find(|p| p.file_name().and_then(|n| n.to_str()) == Some("release.yml"))
        .expect("release.yml must exist");
    let text = std::fs::read_to_string(&path).expect("read release.yml");
    let doc: serde_json::Value = yaml::parse(&text).expect("release.yml is parseable YAML");
    let jobs = doc
        .get("jobs")
        .and_then(|j| j.as_object())
        .expect("release.yml has jobs");

    // Find the gate job that runs `build-run`, and the index of that step.
    let mut found = false;
    for (name, job) in jobs {
        let name = name.as_str();
        if !name.starts_with("gate") {
            continue;
        }
        let Some(steps) = job.get("steps").and_then(|s| s.as_array()) else {
            continue;
        };
        let mut install_idx: Option<usize> = None;
        let mut build_run_idx: Option<usize> = None;
        for (i, step) in steps.iter().enumerate() {
            let run = step.get("run").and_then(|r| r.as_str()).unwrap_or("");
            let uses = step.get("uses").and_then(|u| u.as_str()).unwrap_or("");
            // A step installs the compiler if it runs build.sh directly OR uses
            // the gate-setup composite action (which runs build.sh).
            if run.contains("build.sh") || uses.contains("gate-setup") {
                install_idx.get_or_insert(i);
            }
            if run.contains("build-run") {
                build_run_idx.get_or_insert(i);
            }
        }
        let Some(brun) = build_run_idx else { continue };
        found = true;
        let inst = install_idx.unwrap_or_else(|| {
            panic!(
                "release.yml `{name}` runs `build-run` but installs the compiler \
                 nowhere before it (no scripts/build.sh `run:` and no `uses: \
                 ./.github/actions/gate-setup`). build-run's live-shape examples \
                 spawn `sky build`, which needs sky-out/sky to exist."
            )
        });
        assert!(
            inst < brun,
            "release.yml `{name}` runs `build-run` (step {brun}) BEFORE it installs the \
             compiler (step {inst}, scripts/build.sh or the gate-setup composite). \
             build-run's live-shape examples spawn `sky build`, which needs sky-out/sky \
             to exist — the v0.23.0 publish failed with `sky build spawn: No such file or \
             directory` for exactly this reason. Move the compiler install ahead of it."
        );
    }
    assert!(
        found,
        "no release gate job runs `xtask build-run` — the codegen build+run gate \
         is missing from release.yml"
    );

    // The `uses: ./.github/actions/gate-setup` reference is only a compiler
    // install if the composite actually runs build.sh. Assert that, so the
    // braces branch above cannot be satisfied by an empty action.
    let action = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../.github/actions/gate-setup/action.yml"
    ));
    let atext = std::fs::read_to_string(&action)
        .expect("release gate jobs use ./.github/actions/gate-setup — its action.yml must exist");
    assert!(
        atext.contains("build.sh"),
        "the gate-setup composite action does not run scripts/build.sh, so a gate \
         job that only `uses:` it would NOT have a compiler installed"
    );
}

/// Is a job switched off? `if: false` (a bool) or `if: 'false'` / `${{ false }}`.
fn job_is_disabled(job: &serde_json::Value) -> bool {
    match job.get("if") {
        Some(serde_json::Value::Bool(b)) => !b,
        Some(serde_json::Value::String(s)) => {
            let t = s
                .trim()
                .trim_start_matches("${{")
                .trim_end_matches("}}")
                .trim();
            t == "false"
        }
        _ => false,
    }
}

/// The release workflow IS the full suite (CLAUDE.md §0.2.1): every tier the
/// repo knows how to run, in a job that is enabled and that `release:` waits on.
///
/// # Why this exists
///
/// On 2026-09-13 an interim "lean release" switched the workspace tests, the T1
/// harness, both T2 jobs and all falsifier jobs off with `if: false`, trusting
/// the per-commit `ci-green` and the nightly instead. `ci-green` runs a light
/// subset of T1 and no T2 at all, so that was the v0.21.0 gap reopened — and
/// `the_release_gate_runs_the_full_tier_suite` stayed green, because it read the
/// `run:` bodies of disabled jobs. The browser tier, the e2e scripts, the doc
/// examples and `go test -race` had never been in the release workflow at all.
///
/// # What this asserts
///
/// 1. No `gate-*` job is disabled.
/// 2. Every `gate-*` job is in `release: needs:` (else it can fail after the
///    Release is published).
/// 3. The enabled `gate-*` jobs' `run:` bodies invoke every piece of the suite.
/// 4. Every falsifier invocation passes `--all` (a release carries nothing from
///    the checked-in ledger), and the union of their `--only` lists is every
///    registered gate bar the self-tests.
#[test]
fn the_release_workflow_is_the_full_suite() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let text = std::fs::read_to_string(root.join(".github/workflows/release.yml"))
        .expect("read release.yml");
    let doc: serde_json::Value = yaml::parse(&text).expect("release.yml parses");
    let jobs = doc
        .get("jobs")
        .and_then(|j| j.as_object())
        .expect("`jobs` mapping");

    let gate_jobs: Vec<(&str, &serde_json::Value)> = jobs
        .iter()
        .map(|(k, v)| (k.as_str(), v))
        .filter(|(n, _)| n.starts_with("gate-"))
        .collect();
    assert!(
        gate_jobs.len() >= 10,
        "found {} gate-* jobs",
        gate_jobs.len()
    );

    // 1. none disabled
    let disabled: Vec<&str> = gate_jobs
        .iter()
        .filter(|(_, v)| job_is_disabled(v))
        .map(|(n, _)| *n)
        .collect();
    assert!(
        disabled.is_empty(),
        "release gate job(s) switched off with `if: false`: {disabled:?} — the release \
         gate is the FULL suite (CLAUDE.md §0.2.1); a disabled job gates nothing"
    );

    // 2. all in release.needs
    let needs: Vec<String> = jobs
        .get("release")
        .and_then(|r| r.get("needs"))
        .and_then(|n| n.as_array())
        .expect("release: needs: is a list")
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    let unneeded: Vec<&str> = gate_jobs
        .iter()
        .map(|(n, _)| *n)
        .filter(|n| !needs.iter().any(|x| x == n))
        .collect();
    assert!(
        unneeded.is_empty(),
        "gate job(s) not in `release: needs:` — the Release can publish while they \
         are red: {unneeded:?}"
    );

    // 3. every piece of the suite is invoked
    let mut runs: Vec<String> = Vec::new();
    for (_, job) in &gate_jobs {
        for step in job
            .get("steps")
            .and_then(|s| s.as_array())
            .into_iter()
            .flatten()
        {
            if let Some(r) = step.get("run").and_then(|r| r.as_str()) {
                runs.push(r.to_string());
            }
            // An action that runs a command for the step (the Android
            // emulator runner's `script`) counts as the step's command.
            if let Some(r) = step
                .get("with")
                .and_then(|w| w.get("script"))
                .and_then(|r| r.as_str())
            {
                runs.push(r.to_string());
            }
        }
    }
    let hay = runs.join("\n");
    let required: &[(&str, &str)] = &[
        ("cargo test --workspace", "every crate's tests"),
        ("-- --ignored", "the heavy real-DB `#[ignore]`d leg"),
        (
            "--verify-falsifiers",
            "the falsifier proofs; each baseline is its gate's verdict, so every \
             tier (T1-T4) runs here",
        ),
        ("denominators --check", "census: denominators"),
        ("coverage-ledger --check", "census: coverage ledger"),
        ("config-surface --check", "census: config surface"),
        ("config-migration --check", "census: config migration"),
        ("build-run --all", "the codegen build of every example"),
        ("coerce-floor", "the runtime-narrowing floor"),
        (
            "scripts/bench-build.sh --reps 3 --cases \"app skyshop\"",
            "the full build-speed budget (gate-build-perf, as the nightly)",
        ),
        (
            "scripts/skydb/scan-bundle-licences.sh",
            "the SBOM and licence gate on a real PostgreSQL bundle",
        ),
        (
            "scripts/skydb/test-licence-gate.sh --bundle",
            "the licence gate discriminates on the real bundle",
        ),
        (
            "ai provision --train unsloth",
            "the Unsloth toolchain installs from its hash lock",
        ),
        (
            "-- perf-gate",
            "the collection performance gate (tests/perf: growth ratio, mallocs per element)",
        ),
        ("scripts/example-sweep.sh", "the full clean-slate sweep"),
        ("scripts/verify-all-web.sh", "the browser tier"),
        ("scripts/doc-examples.sh", "the live-docs examples"),
        (
            "go-test-shard.sh",
            "the Go runtime under the race detector (sharded by test; every shard \
             runs: go_test_shards_run_every_shard_once_in_a_gating_job)",
        ),
        (
            "go-test-stress.sh",
            "the timing-dependent rt tests run many times under -race with a \
             small GOMAXPROCS (gate-stress; one green run of a scheduling-dependent \
             test is not a verdict: the Http.Stream.forEachChunk partial-stream bug)",
        ),
        (
            "go test ./rt/... -count=1 -timeout 20m",
            "the Go runtime tests on macOS (gate-stress's macOS leg)",
        ),
        // Every `scripts/*-e2e.sh` is required by the rule in
        // `e2e_scripts_are_gated.rs`, not by a hand list that cannot notice a
        // new script (G-1: nav-e2e ran nowhere for a whole release).
        (
            "--test native_shell_flow -- --ignored",
            "the native shells on macOS: iOS simulator smoke + Android release",
        ),
        (
            "--test native_shell_flow android_emulator -- --ignored",
            "the Android emulator gate: Keystore, scanner and biometrics on a running emulator",
        ),
    ];
    let missing: Vec<String> = required
        .iter()
        .filter(|(inv, _)| !hay.contains(inv))
        .map(|(inv, why)| format!("`{inv}` — {why}"))
        .collect();
    assert!(
        missing.is_empty(),
        "release.yml's enabled gate-* jobs do not run:\n  {}",
        missing.join("\n  ")
    );
    // The FFI-gitignored coerce-floor rows are measured only when the FFI
    // surface is installed. A release must run the census once with no
    // `SKY_LIVE_TESTS=skip`, or five golden rows go unmeasured.
    assert!(
        hay.lines()
            .any(|l| l.contains("xtask -- coerce-floor") && !l.contains("SKY_LIVE_TESTS=skip")),
        "no release gate runs coerce-floor without SKY_LIVE_TESTS=skip, so the FFI rows are never measured"
    );
    assert!(
        !hay.lines()
            .any(|l| l.contains("example-sweep.sh") && l.contains("--build-only")),
        "the release sweep must RUN every example, not only build it"
    );

    // 4. falsifier invocations: --all, and together they cover the registry.
    let registry = std::fs::read_to_string(root.join("rust/crates/xtask/src/harness/registry.rs"))
        .expect("read the registry");
    let mut registered: Vec<(String, String)> = Vec::new(); // (name, tier)
    let mut name: Option<String> = None;
    for line in registry.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("name: \"") {
            name = rest.split('"').next().map(str::to_string);
        } else if let Some(rest) = t.strip_prefix("tier: Tier::") {
            if let Some(n) = name.take() {
                registered.push((n, rest.trim_end_matches(',').to_string()));
            }
        }
    }
    assert!(
        registered.len() > 30,
        "registry parse found {}",
        registered.len()
    );

    let mut covered: Vec<String> = Vec::new();
    for r in &runs {
        for line in r.lines().filter(|l| l.contains("--verify-falsifiers")) {
            // `$FALSIFIER_MODE` is `--all` on a tag and `--reuse` (exact full
            // input digest) on a dispatched check:
            // `the_tag_run_proves_every_gate_cold` pins the expression.
            assert!(
                line.contains("$FALSIFIER_MODE"),
                "a release falsifier run must pass `$FALSIFIER_MODE` (`--all` on a tag, \
                 so a tag carries nothing from the checked-in ledger): {line}"
            );
            assert!(
                !line.contains("--reuse") && !line.contains(" --all"),
                "a release falsifier line must take its mode from `$FALSIFIER_MODE`, not \
                 spell it: {line}"
            );
            let toks: Vec<&str> = line.split_whitespace().collect();
            if let Some(i) = toks.iter().position(|t| *t == "--only") {
                covered.extend(toks[i + 1].split(',').map(str::to_string));
            }
        }
    }
    let uncovered: Vec<&str> = registered
        .iter()
        .filter(|(_, tier)| tier != "SelfTest")
        .map(|(n, _)| n.as_str())
        .filter(|n| !covered.iter().any(|c| c == n))
        .collect();
    assert!(
        uncovered.is_empty(),
        "registered gate(s) whose falsifier proof no release job re-establishes: \
         {uncovered:?} — add each to one of the gate-falsifiers-* `--only` lists"
    );

    // 4b. A gate's proof may be split across jobs by `--mutation` (one job
    //     per mutation). Then the union of the mutations those
    //     lines apply must be every mutation the gate declares, or half the
    //     proof would run nowhere while each job reports PROVEN.
    let mut declared: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    let mut current: Option<String> = None;
    for line in registry.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("name: \"") {
            current = rest.split('"').next().map(str::to_string);
        } else if let Some(rest) = t.strip_prefix("id: \"") {
            if let (Some(g), Some(id)) = (&current, rest.split('"').next()) {
                declared.entry(g.clone()).or_default().push(id.to_string());
            }
        }
    }
    // The parse reads literal `id: "…"` lines. A gate whose ids are built by
    // a macro (the corpus shard gates, `concat!`) declares none here, and a
    // `--mutation` filter cannot name it, so the check below passes it over.
    assert!(
        declared.get("spa-diff-fuzz").is_some_and(|m| m.len() >= 2),
        "registry mutation parse found {:?} for spa-diff-fuzz",
        declared.get("spa-diff-fuzz")
    );
    let mut applied: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for r in &runs {
        for line in r.lines().filter(|l| l.contains("--verify-falsifiers")) {
            let toks: Vec<&str> = line.split_whitespace().collect();
            let list = |flag: &str| -> Vec<String> {
                toks.iter()
                    .position(|t| *t == flag)
                    .map(|i| toks[i + 1].split(',').map(str::to_string).collect())
                    .unwrap_or_default()
            };
            let filter = list("--mutation");
            for gate in list("--only") {
                let all = declared.get(&gate).cloned().unwrap_or_default();
                let named: Vec<String> =
                    all.iter().filter(|m| filter.contains(m)).cloned().collect();
                let ran = if named.is_empty() { all } else { named };
                applied.entry(gate).or_default().extend(ran);
            }
        }
    }
    let mut half_proven = Vec::new();
    for (gate, ids) in &declared {
        if !covered.iter().any(|c| c == gate) {
            continue;
        }
        let missing: Vec<&String> = ids
            .iter()
            .filter(|id| !applied.get(gate).is_some_and(|a| a.contains(id)))
            .collect();
        if !missing.is_empty() {
            half_proven.push(format!("{gate}: {missing:?}"));
        }
    }
    assert!(
        half_proven.is_empty(),
        "declared mutation(s) that no release falsifier job applies:\n  {}",
        half_proven.join("\n  ")
    );

    // 5. Every tier's gates run: each is proven by a falsifier job (section 4),
    //    and the proof's baseline IS the gate's verdict, which `suite-verdict`
    //    (`harness --assemble`) requires green with the exact assertion count.
    //    The release no longer runs a gate a second time as a `--tier` line.
    for (line_no, r) in runs.iter().enumerate() {
        for line in r.lines() {
            let t: Vec<&str> = line.split_whitespace().collect();
            if t.contains(&"harness")
                && t.contains(&"--tier")
                && !line.contains("--verify-falsifiers")
            {
                panic!(
                    "release run step {line_no} runs a gate a second time as a tier line \
                     (`{}`): its falsifier proof's baseline is its verdict",
                    line.trim()
                );
            }
        }
    }
}

/// A tag run proves every gate cold, and only a dispatched release check may
/// reuse a proof. `FALSIFIER_MODE` is `--all` on a `v*` tag and `--reuse`
/// otherwise; `ASSEMBLE_COLD` makes `suite-verdict` refuse any proof not taken
/// cold on a tag. Both are workflow-level, so no job can choose its own.
#[test]
fn the_tag_run_proves_every_gate_cold() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let text = std::fs::read_to_string(root.join(".github/workflows/release.yml"))
        .expect("read release.yml");
    let doc: serde_json::Value = yaml::parse(&text).expect("release.yml parses");
    let env = doc.get("env").expect("release.yml has a workflow env");
    assert_eq!(
        env.get("FALSIFIER_MODE").and_then(|v| v.as_str()),
        Some("${{ (startsWith(github.ref, 'refs/tags/v') || inputs.cold) && '--all' || '--reuse --reuse-from /tmp/sky-reuse-proofs' }}"),
        "a tag run (and a cold dispatch) must prove every gate with nothing carried"
    );
    assert_eq!(
        env.get("ASSEMBLE_COLD").and_then(|v| v.as_str()),
        Some("${{ (startsWith(github.ref, 'refs/tags/v') || inputs.cold) && '--require-cold' || '' }}"),
        "a tag run's verdict must refuse a proof that was not taken cold"
    );
    // Earlier checks' proofs are fetched only when reuse is allowed (never on
    // a tag), and only by the one script that fetches proof ledgers.
    let fetch = doc["jobs"]["reuse-proofs"]["steps"]
        .as_array()
        .expect("reuse-proofs has steps")
        .iter()
        .find(|s| {
            s["run"]
                .as_str()
                .is_some_and(|r| r.contains("fetch-reuse-proofs.sh"))
        })
        .expect("reuse-proofs runs fetch-reuse-proofs.sh");
    assert_eq!(fetch["if"].as_str(), Some("env.REUSE_ALLOWED == 'true'"));
    let jobs = doc.get("jobs").and_then(|j| j.as_object()).unwrap();
    for (name, job) in jobs {
        if job
            .get("env")
            .is_some_and(|e| e.get("FALSIFIER_MODE").is_some() || e.get("ASSEMBLE_COLD").is_some())
        {
            panic!("{name} overrides the proof mode; it is workflow-level only");
        }
        for step in job
            .get("steps")
            .and_then(|s| s.as_array())
            .into_iter()
            .flatten()
        {
            if step.get("env").is_some_and(|e| {
                e.get("FALSIFIER_MODE").is_some() || e.get("ASSEMBLE_COLD").is_some()
            }) {
                panic!("{name} overrides the proof mode in a step");
            }
        }
    }
    // The nightly never reuses: every proof it takes is cold.
    let nightly = std::fs::read_to_string(root.join(".github/workflows/nightly-sweep.yml"))
        .expect("read nightly-sweep.yml");
    for line in nightly
        .lines()
        .filter(|l| l.contains("cargo run") && l.contains("--verify-falsifiers"))
    {
        assert!(
            line.contains("--all") && !line.contains("--reuse"),
            "a nightly falsifier run must be cold: {line}"
        );
    }
    assert!(
        !nightly.contains("FALSIFIER_MODE"),
        "the nightly has no reuse mode"
    );
}

/// `--no-final-rebuild` leaves the tree's binaries as the last mutated run
/// built them (the reverted source keeps a new mtime, so any cargo build
/// recompiles it). So a job that passes it may run no binary of the tree
/// after the proof step: only uploads and cache bounds follow.
#[test]
fn no_binary_runs_after_a_proof_that_skips_its_final_rebuild() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let text = std::fs::read_to_string(root.join(".github/workflows/release.yml"))
        .expect("read release.yml");
    let doc: serde_json::Value = yaml::parse(&text).expect("release.yml parses");
    let jobs = doc.get("jobs").and_then(|j| j.as_object()).unwrap();
    let mut seen = 0;
    for (name, job) in jobs {
        let steps = job
            .get("steps")
            .and_then(|s| s.as_array())
            .cloned()
            .unwrap_or_default();
        let Some(at) = steps.iter().position(|s| {
            s.get("run")
                .and_then(|r| r.as_str())
                .is_some_and(|r| r.contains("--no-final-rebuild"))
        }) else {
            continue;
        };
        seen += 1;
        for later in &steps[at + 1..] {
            let uses = later.get("uses").and_then(|u| u.as_str()).unwrap_or("");
            let run = later.get("run").and_then(|r| r.as_str()).unwrap_or("");
            let ok = uses.starts_with("actions/upload-artifact@")
                || run.trim() == "bash scripts/ci/bound-go-cache.sh";
            assert!(
                ok,
                "{name}: a step after the `--no-final-rebuild` proof may run a binary \
                 the last mutated run built: {later}"
            );
        }
    }
    assert!(
        seen >= 5,
        "found {seen} job(s) with --no-final-rebuild: the parse is wrong"
    );
}

/// The release's proof verdict comes from the proofs of the SAME run.
///
/// The tier lines used to pass `--require-proofs`, which reads the COMMITTED
/// `docs/coverage/falsifier-proofs.json`. Any change to a gate's proof inputs
/// left that file stale, so the first release run ended UNPROVEN and a second
/// run was needed after committing the proofs the first had already taken.
/// Now every proving job uploads its ledger, `suite-verdict` assembles them
/// (`harness --assemble --require-cold`), and `release:` waits on it. This
/// test keeps the shape: a proving job that drops out of `suite-verdict:
/// needs:` or stops uploading would leave its gates NOT RUN at run time; this
/// catches it before the run.
#[test]
fn the_release_verdict_comes_from_the_proofs_of_the_same_run() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let text = std::fs::read_to_string(root.join(".github/workflows/release.yml"))
        .expect("read release.yml");
    let doc: serde_json::Value = yaml::parse(&text).expect("release.yml parses");
    let jobs = doc
        .get("jobs")
        .and_then(|j| j.as_object())
        .expect("`jobs` mapping");
    let needs_of = |job: &str| -> Vec<String> {
        jobs.get(job)
            .and_then(|j| j.get("needs"))
            .and_then(|n| n.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let steps_of = |job: &serde_json::Value| -> Vec<serde_json::Value> {
        job.get("steps")
            .and_then(|s| s.as_array())
            .cloned()
            .unwrap_or_default()
    };
    let verdict_needs = needs_of("suite-verdict");
    let mut problems: Vec<String> = Vec::new();
    let mut provers = 0;
    for (name, job) in jobs {
        let steps = steps_of(job);
        let runs: Vec<String> = steps
            .iter()
            .filter_map(|s| s.get("run").and_then(|r| r.as_str()).map(str::to_string))
            .collect();
        // 1. No tier line reads the committed ledger.
        for r in &runs {
            for line in r.lines() {
                if line.contains("harness") && line.contains("--require-proofs") {
                    problems.push(format!(
                        "{name}: `{}` checks proofs against the COMMITTED ledger; the \
                         release checks them in `suite-verdict` from this run's proofs",
                        line.trim()
                    ));
                }
            }
        }
        if !runs.iter().any(|r| r.contains("--verify-falsifiers")) {
            continue;
        }
        provers += 1;
        // 2. A proving job uploads its ledger under the name suite-verdict reads.
        let uploads = steps.iter().any(|s| {
            s.get("uses")
                .and_then(|u| u.as_str())
                .is_some_and(|u| u.starts_with("actions/upload-artifact@"))
                && s.get("with").is_some_and(|w| {
                    w.get("name").and_then(|n| n.as_str())
                        == Some("falsifier-proofs-${{ github.job }}-${{ github.run_attempt }}")
                        && w.get("path").and_then(|p| p.as_str())
                            == Some("docs/coverage/falsifier-proofs.json")
                })
        });
        if !uploads {
            problems.push(format!(
                "{name} runs --verify-falsifiers but does not upload \
                 docs/coverage/falsifier-proofs.json as \
                 `falsifier-proofs-${{{{ github.job }}}}-${{{{ github.run_attempt }}}}`"
            ));
        }
        // 3. suite-verdict waits on it.
        if !verdict_needs.iter().any(|n| n == name) {
            problems.push(format!(
                "{name} runs --verify-falsifiers but is not in `suite-verdict: needs:`, so \
                 the verdict can be given before its proofs exist"
            ));
        }
    }
    assert!(
        provers >= 10,
        "found {provers} proving job(s): the parse is wrong"
    );

    // 4. suite-verdict assembles every proof, cold, over the whole registry.
    let sv = jobs
        .get("suite-verdict")
        .expect("release.yml has a suite-verdict job");
    if sv.get("if").is_some() {
        problems.push("suite-verdict carries an `if:`; it must run in every release run".into());
    }
    let sv_steps = steps_of(sv);
    let downloads = sv_steps.iter().any(|s| {
        s.get("uses")
            .and_then(|u| u.as_str())
            .is_some_and(|u| u.starts_with("actions/download-artifact@"))
            && s.get("with")
                .and_then(|w| w.get("pattern"))
                .and_then(|p| p.as_str())
                == Some("falsifier-proofs-*")
    });
    if !downloads {
        problems.push("suite-verdict does not download `falsifier-proofs-*`".into());
    }
    let assemble: Vec<String> = sv_steps
        .iter()
        .filter_map(|s| s.get("run").and_then(|r| r.as_str()))
        .flat_map(|r| r.lines().map(str::to_string).collect::<Vec<_>>())
        .filter(|l| l.contains("harness --assemble"))
        .collect();
    match assemble.as_slice() {
        [line] => {
            // `$ASSEMBLE_COLD` is `--require-cold` on a tag
            // (`the_tag_run_proves_every_gate_cold` pins the expression).
            for flag in ["$ASSEMBLE_COLD", "--json", "--merged-out"] {
                if !line.contains(flag) {
                    problems.push(format!("suite-verdict's assemble line lacks `{flag}`"));
                }
            }
            for flag in ["--only", "--tier"] {
                if line.contains(flag) {
                    problems.push(format!(
                        "suite-verdict's assemble line selects gates with `{flag}`; the \
                         verdict is over the whole registry"
                    ));
                }
            }
        }
        other => problems.push(format!(
            "suite-verdict must run `harness --assemble` exactly once, found {}",
            other.len()
        )),
    }

    // 5. release waits on the verdict; the proof PR only follows a release.
    if !needs_of("release").iter().any(|n| n == "suite-verdict") {
        problems.push("`release: needs:` lacks suite-verdict".into());
    }
    let rp = needs_of("record-proofs");
    if !(rp.iter().any(|n| n == "release") && rp.iter().any(|n| n == "suite-verdict")) {
        problems.push("record-proofs must need release and suite-verdict".into());
    }

    assert!(
        problems.is_empty(),
        "the release's proof verdict does not come from the proofs of the same run:\n  {}",
        problems.join("\n  ")
    );
}

/// The gates of `tier` (from the registry parse `(name, tier)`) that no
/// `harness --tier <tier>` line in `runs` selects. A falsifier line does not
/// count: it proves a mutation bites, it does not give the gate its verdict.
fn tier_gates_run_nowhere(
    registered: &[(String, String)],
    runs: &[String],
    tier: &str,
) -> Vec<String> {
    let flag = format!("--tier {}", tier.to_ascii_lowercase());
    let mut all = false;
    let mut covered: Vec<String> = Vec::new();
    for r in runs {
        for line in r
            .lines()
            .filter(|l| l.contains(&flag) && !l.contains("--verify-falsifiers"))
        {
            let toks: Vec<&str> = line.split_whitespace().collect();
            // Exact token match: `--tier t1` must not be read as covering `t10`.
            let Some(t) = toks.iter().position(|t| *t == "--tier") else {
                continue;
            };
            if toks.get(t + 1).map(|v| v.to_ascii_uppercase()) != Some(tier.to_string()) {
                continue;
            }
            match toks.iter().position(|t| *t == "--only") {
                Some(i) => covered.extend(
                    toks.get(i + 1)
                        .into_iter()
                        .flat_map(|l| l.split(','))
                        .map(str::to_string),
                ),
                None => all = true,
            }
        }
    }
    if all {
        return Vec::new();
    }
    registered
        .iter()
        .filter(|(_, t)| t == tier)
        .map(|(n, _)| n.clone())
        .filter(|n| !covered.iter().any(|c| c == n))
        .collect()
}

/// The gates every `--verify-falsifiers ... --only <list>` line of `text`
/// names.
fn falsifier_only_union(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines().filter(|l| l.contains("--verify-falsifiers")) {
        let toks: Vec<&str> = line.split_whitespace().collect();
        if let Some(i) = toks.iter().position(|t| *t == "--only") {
            out.extend(toks[i + 1].split(',').map(str::to_string));
        }
    }
    out
}

/// `(name, tier)` of every gate in the harness registry, parsed from source so
/// the test needs nothing from the xtask crate itself.
fn registered_gates() -> Vec<(String, String)> {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let registry = std::fs::read_to_string(root.join("rust/crates/xtask/src/harness/registry.rs"))
        .expect("read the registry");
    let mut registered: Vec<(String, String)> = Vec::new();
    let mut name: Option<String> = None;
    for line in registry.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("name: \"") {
            name = rest.split('"').next().map(str::to_string);
        } else if let Some(rest) = t.strip_prefix("tier: Tier::") {
            if let Some(n) = name.take() {
                registered.push((n, rest.trim_end_matches(',').to_string()));
            }
        }
    }
    assert!(
        registered.len() > 30,
        "registry parse found {}",
        registered.len()
    );
    registered
}

/// Every `run:` body of the jobs `keep` selects, with each `${{ matrix.<key> }}`
/// expanded once per value of that key's list in the job's `strategy.matrix`.
/// A matrix leg is a job that runs; its `run:` text with the placeholder left
/// in would name no gate, and a gate named only by a matrix value would read as
/// run nowhere.
fn expanded_runs(
    doc: &serde_json::Value,
    keep: impl Fn(&str, &serde_json::Value) -> bool,
) -> Vec<String> {
    let jobs = doc
        .get("jobs")
        .and_then(|j| j.as_object())
        .expect("`jobs` mapping");
    let mut out = Vec::new();
    for (k, job) in jobs {
        let name = k.as_str();
        if !keep(name, job) {
            continue;
        }
        let matrix: Vec<(String, Vec<String>)> = job
            .get("strategy")
            .and_then(|s| s.get("matrix"))
            .and_then(|m| m.as_object())
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| {
                let vals: Vec<String> = v
                    .as_array()?
                    .iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect();
                Some((k.to_string(), vals))
            })
            .collect();
        for step in job
            .get("steps")
            .and_then(|s| s.as_array())
            .into_iter()
            .flatten()
        {
            let Some(run) = step.get("run").and_then(|r| r.as_str()) else {
                continue;
            };
            let mut expanded = vec![run.to_string()];
            for (key, vals) in &matrix {
                let placeholder = format!("${{{{ matrix.{key} }}}}");
                if !run.contains(&placeholder) {
                    continue;
                }
                expanded = expanded
                    .iter()
                    .flat_map(|r| {
                        vals.iter()
                            .map(|v| r.replace(&placeholder, v))
                            .collect::<Vec<_>>()
                    })
                    .collect();
            }
            out.extend(expanded);
        }
    }
    out
}

/// The behavioural corpus runs as shard gates (`corpus-1` … `corpus-N`, each
/// every case whose index is k mod N). The union of the shards is the corpus
/// only if EVERY shard runs, so a shard gate run by no job silently drops a
/// quarter of the corpus while every job is green. This asserts, for the
/// release workflow and for the nightly, that every T2 gate (the shards
/// included) runs in some job, and for the release that every shard's
/// falsifier is proven and every shard job is one `release:` waits on.
#[test]
fn every_corpus_shard_and_every_t2_gate_runs_in_the_release_and_the_nightly() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let registered = registered_gates();
    let shards: Vec<&str> = registered
        .iter()
        .map(|(n, _)| n.as_str())
        .filter(|n| {
            n.strip_prefix("corpus-")
                .is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_digit()))
        })
        .collect();
    assert!(
        shards.len() >= 2,
        "found {} corpus shard gate(s) (`corpus-<k>`) in the registry — the parse is \
         wrong or the corpus is no longer sharded; update this test with it",
        shards.len()
    );
    assert!(
        !registered.iter().any(|(n, _)| n == "corpus"),
        "the unsharded `corpus` gate is registered again next to its shards"
    );

    // ---- release.yml ----------------------------------------------------
    let text = std::fs::read_to_string(root.join(".github/workflows/release.yml"))
        .expect("read release.yml");
    let doc: serde_json::Value = yaml::parse(&text).expect("release.yml parses");
    let needs: Vec<String> = doc
        .get("jobs")
        .and_then(|j| j.get("release"))
        .and_then(|r| r.get("needs"))
        .and_then(|n| n.as_array())
        .expect("release: needs: is a list")
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    let gating = |name: &str, job: &serde_json::Value| {
        name.starts_with("gate-") && !job_is_disabled(job) && needs.iter().any(|n| n == name)
    };
    let runs = expanded_runs(&doc, gating);
    // The release runs each T2 gate as the baseline of its falsifier proof,
    // which is its verdict (`suite-verdict`), in a job `release:` waits on.
    let proven = falsifier_only_union(&runs.join("\n"));
    let uncovered: Vec<&String> = registered
        .iter()
        .filter(|(_, t)| t == "T2")
        .map(|(n, _)| n)
        .filter(|n| !proven.iter().any(|p| p == *n))
        .collect();
    assert!(
        uncovered.is_empty(),
        "T2 gate(s) that no enabled release job in `release: needs:` proves: {uncovered:?}"
    );
    for shard in &shards {
        let proven = runs.iter().flat_map(|r| r.lines()).any(|l| {
            l.contains("--verify-falsifiers") && {
                let toks: Vec<&str> = l.split_whitespace().collect();
                toks.iter()
                    .position(|t| *t == "--only")
                    .and_then(|i| toks.get(i + 1))
                    .is_some_and(|list| list.split(',').any(|g| g == *shard))
            }
        });
        assert!(
            proven,
            "corpus shard gate `{shard}` has no falsifier proof in any release job"
        );
    }

    // ---- nightly-sweep.yml ----------------------------------------------
    let text = std::fs::read_to_string(root.join(".github/workflows/nightly-sweep.yml"))
        .expect("read nightly-sweep.yml");
    let doc: serde_json::Value = yaml::parse(&text).expect("nightly-sweep.yml parses");
    let runs = expanded_runs(&doc, |_, job| !job_is_disabled(job));
    let uncovered = tier_gates_run_nowhere(&registered, &runs, "T2");
    assert!(
        uncovered.is_empty(),
        "T2 gate(s) that no nightly job runs: {uncovered:?} — add each to a leg of the \
         `behaviour-corpus` matrix"
    );
}

/// The helpers above must not vouch for a gate by accident: a matrix leg is
/// expanded per value, a shard named only in a falsifier line does not count as
/// run, and `--tier t2` is not read as `--tier t20`.
#[test]
fn the_tier_coverage_helpers_see_only_real_invocations() {
    let registered = vec![
        ("corpus-1".to_string(), "T2".to_string()),
        ("corpus-2".to_string(), "T2".to_string()),
        ("other".to_string(), "T2".to_string()),
    ];
    let doc: serde_json::Value = yaml::parse(
        "jobs:\n  leg:\n    strategy:\n      matrix:\n        gates: [corpus-1, other]\n    steps:\n      - run: xtask -- harness --tier t2 --only ${{ matrix.gates }}\n      - run: xtask -- harness --verify-falsifiers --all --only corpus-2\n      - run: xtask -- harness --tier t20 --only corpus-2\n",
    )
    .unwrap();
    let runs = expanded_runs(&doc, |_, _| true);
    assert_eq!(
        tier_gates_run_nowhere(&registered, &runs, "T2"),
        vec!["corpus-2".to_string()],
        "only corpus-2 runs nowhere: the matrix covers corpus-1 and other"
    );
    // A bare `--tier t2` runs the whole tier.
    let runs = vec!["xtask -- harness --tier t2".to_string()];
    assert!(tier_gates_run_nowhere(&registered, &runs, "T2").is_empty());
}

/// The committed console_app Go must be checked against its Sky source on every
/// pull request, in a job the required check fans in.
///
/// # Why this exists
///
/// `runtime-go/rt/console_app/main.go` is generated from
/// `sky-bundled/console/src` by `scripts/regenerate-console.sh` and committed.
/// The script header said "CI runs this + `git diff --exit-code
/// runtime-go/rt/console_app/`". No workflow did. The Std.App migration of the
/// console changed the Sky source without a regeneration, and the file drifted
/// for a month: the next regeneration was a 6,298-line diff, and the result did
/// not build, because the hand-written glue (`register_v3.go`) named a binding
/// (`Main_viewWrapped`) the source no longer defined.
///
/// # What this asserts
///
/// In one `rust-ci.yml` job that `ci-green` needs, and that is not disabled,
/// a step runs `scripts/regenerate-console.sh` with `SKY_REGEN_SKIP_BUILD=1`
/// (the compiler the job built, not a stale `sky-out/sky`), and the same or a
/// later step runs `git diff --exit-code runtime-go/rt/console_app`. Neither
/// step may be `continue-on-error` or conditional. It also asserts the script
/// still builds the regenerated package, so glue that names a symbol the
/// compiler no longer emits fails the regeneration and not a user build.
/// Parsed, never grepped as raw text: a comment must not vouch for a step.
#[test]
fn the_console_drift_check_runs_on_a_pull_request() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let text = std::fs::read_to_string(root.join(".github/workflows/rust-ci.yml"))
        .expect("read rust-ci.yml");
    let doc: serde_json::Value = yaml::parse(&text).expect("rust-ci.yml parses");
    let jobs = doc
        .get("jobs")
        .and_then(|j| j.as_object())
        .expect("`jobs` mapping");
    let fanned: Vec<String> = jobs
        .get("ci-green")
        .and_then(|g| g.get("needs"))
        .and_then(|n| n.as_array())
        .map(|s| {
            s.iter()
                .filter_map(|v| v.as_str())
                .map(str::to_string)
                .collect()
        })
        .expect("ci-green declares a `needs` list");

    let step_is_unconditional = |step: &serde_json::Value| {
        let soft = matches!(
            step.get("continue-on-error"),
            Some(serde_json::Value::Bool(true))
        ) || step
            .get("continue-on-error")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.trim() == "true");
        !soft && step.get("if").is_none()
    };

    let mut found_in: Option<String> = None;
    for (name, job) in jobs {
        let name = name.as_str();
        if !fanned.iter().any(|f| f == name) || job_is_disabled(job) {
            continue;
        }
        let Some(steps) = job.get("steps").and_then(|s| s.as_array()) else {
            continue;
        };
        let mut regen_at: Option<usize> = None;
        for (i, step) in steps.iter().enumerate() {
            if !step_is_unconditional(step) {
                continue;
            }
            let run = step.get("run").and_then(|r| r.as_str()).unwrap_or("");
            // Executable lines only — a `#` comment inside a `run:` body must
            // not vouch for the invocation either.
            let code: Vec<&str> = run
                .lines()
                .map(str::trim)
                .filter(|l| !l.starts_with('#'))
                .collect();
            if regen_at.is_none()
                && code.iter().any(|l| {
                    l.contains("scripts/regenerate-console.sh")
                        && l.contains("SKY_REGEN_SKIP_BUILD=1")
                })
            {
                regen_at = Some(i);
            }
            if regen_at.is_some_and(|r| r <= i)
                && code
                    .iter()
                    .any(|l| l.contains("git diff --exit-code runtime-go/rt/console_app"))
            {
                found_in = Some(name.to_string());
                break;
            }
        }
        if found_in.is_some() {
            break;
        }
    }
    assert!(
        found_in.is_some(),
        "no `rust-ci.yml` job that `ci-green` needs runs \
         `SKY_REGEN_SKIP_BUILD=1 bash scripts/regenerate-console.sh` followed by \
         `git diff --exit-code runtime-go/rt/console_app/` as unconditional steps. \
         Without it the committed console_app Go drifts from \
         sky-bundled/console/src unnoticed, which is how it went stale for a \
         month and stopped building on regeneration."
    );

    let script = std::fs::read_to_string(root.join("scripts/regenerate-console.sh"))
        .expect("read scripts/regenerate-console.sh");
    assert!(
        script.contains("go build ./rt/console_app"),
        "scripts/regenerate-console.sh no longer builds the regenerated \
         console_app package. The glue in register_v3.go names generated \
         symbols; without the build a regeneration can leave a package that \
         does not compile, and the drift check alone would bless it."
    );
}

/// Every nextest `--partition slice:k/N` split of the `sky` crate, in either
/// workflow, runs ALL N slices exactly once, in jobs that gate the result
/// (`ci-green` needs them in rust-ci.yml; `release` needs them in release.yml).
///
/// # Why this exists
///
/// The sky crate's tests are split by test across parallel jobs (rust-ci
/// `test-sky` .. `test-sky-9`, release `gate-core-sky-1..9`). Each job's
/// command names its own slice. Deleting one job, or two jobs naming the same
/// slice, leaves a slice of tests that no job runs, and every remaining job
/// still reports green. This makes the split disjoint-and-total a checked
/// property instead of a hand-maintained one.
#[test]
fn every_sky_nextest_split_runs_every_slice_once_in_a_gating_job() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    for (file, fan_in) in [("rust-ci.yml", "ci-green"), ("release.yml", "release")] {
        let text = std::fs::read_to_string(root.join(".github/workflows").join(file))
            .expect("read workflow");
        let doc: serde_json::Value = yaml::parse(&text).expect("parses");
        let jobs = doc.get("jobs").and_then(|j| j.as_object()).expect("jobs");
        let gating: Vec<String> = jobs
            .get(fan_in)
            .and_then(|g| g.get("needs"))
            .and_then(|n| n.as_array())
            .map(|s| {
                s.iter()
                    .filter_map(|v| v.as_str())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let mut slices: Vec<(u32, u32, String)> = Vec::new();
        let mut heavy_legs: std::collections::BTreeSet<String> = Default::default();
        // The heavy tests split over legs of their own (`-E "$SKY_HEAVY_TESTS"
        // --partition slice:k/H`): every k in 1..=H once, like the slices.
        let mut heavy_slices: Vec<(u32, u32, String)> = Vec::new();
        let mut sliced_without_heavy: std::collections::BTreeSet<String> = Default::default();
        for (name, job) in jobs {
            let name = name.as_str();
            if job_is_disabled(job) {
                continue;
            }
            // A matrix job's legs are expanded (`--partition slice:${{ matrix.slice }}/N`).
            let one = serde_json::json!({ "jobs": { name: job } });
            for run in expanded_runs(&one, |_, _| true) {
                for line in run.lines().map(str::trim).filter(|l| !l.starts_with('#')) {
                    // The sky crate's tests: `-p sky`, or the sky test archive
                    // `build-tests` makes.
                    if !(line.contains("nextest run")
                        && (line.contains("-p sky") || line.contains("sky-tests.tar.zst")))
                    {
                        continue;
                    }
                    // The heavy leg: exactly the tests the slices leave out
                    // (`-E "$SKY_HEAVY_TESTS"` beside `-E "not ($SKY_HEAVY_TESTS)"`).
                    if line.contains(r#"-E "$SKY_HEAVY_TESTS""#) {
                        let toks: Vec<&str> = line.split_whitespace().collect();
                        match toks.iter().position(|t| *t == "--partition") {
                            None => {
                                heavy_legs.insert(name.to_string());
                            }
                            Some(i) => {
                                let (k, h) = toks[i + 1]
                                    .strip_prefix("slice:")
                                    .and_then(|r| r.split_once('/'))
                                    .unwrap_or_else(|| panic!("{file}: `{name}` splits the heavy tests with `{}`; use `slice:k/H`", toks[i + 1]));
                                heavy_slices.push((
                                    k.parse().expect("k"),
                                    h.parse().expect("H"),
                                    name.to_string(),
                                ));
                                heavy_legs.insert(name.to_string());
                            }
                        }
                        continue;
                    }
                    if line.contains(r#"not ($SKY_HEAVY_TESTS)"#) {
                        sliced_without_heavy.insert(name.to_string());
                    }
                    let toks: Vec<&str> = line.split_whitespace().collect();
                    let Some(i) = toks.iter().position(|t| *t == "--partition") else {
                        panic!("{file}: job `{name}` runs the sky crate under nextest without a partition, alongside sliced jobs? `{line}`");
                    };
                    let spec = toks[i + 1];
                    // A matrix expansion of the heavy leg's value into the
                    // other branch of its `if` names no slice.
                    if spec == "slice:heavy/16" || spec.starts_with("slice:heavy/") {
                        continue;
                    }
                    let rest = spec
                        .strip_prefix("slice:")
                        .unwrap_or_else(|| panic!("{file}: `{name}` uses `{spec}`; the sky crate is split with `slice:k/N`"));
                    let (k, n) = rest.split_once('/').expect("k/N");
                    slices.push((
                        k.parse().expect("k"),
                        n.parse().expect("N"),
                        name.to_string(),
                    ));
                }
            }
        }
        assert!(
            !slices.is_empty(),
            "{file}: no sliced sky nextest run found — the parse is wrong"
        );
        // Slices that leave the heavy tests out need a heavy leg that runs
        // them, gated, under the SAME filter: one workflow-level definition
        // that no job overrides.
        if !sliced_without_heavy.is_empty() {
            assert!(
                heavy_legs.iter().any(|j| gating.contains(j)),
                "{file}: {sliced_without_heavy:?} leave out $SKY_HEAVY_TESTS but no gating leg runs them (legs: {heavy_legs:?})"
            );
            assert!(
                doc["env"]["SKY_HEAVY_TESTS"]
                    .as_str()
                    .is_some_and(|v| !v.trim().is_empty()),
                "{file}: SKY_HEAVY_TESTS must be defined once, in the workflow-level `env`"
            );
            for j in sliced_without_heavy.iter().chain(heavy_legs.iter()) {
                assert!(
                    jobs[j.as_str()]["env"]["SKY_HEAVY_TESTS"].is_null()
                        && jobs[j.as_str()]["steps"].as_array().into_iter().flatten().all(|s| s["env"]["SKY_HEAVY_TESTS"].is_null()),
                    "{file}: `{j}` redefines SKY_HEAVY_TESTS; the slices and the heavy legs must read one definition"
                );
            }
            if !heavy_slices.is_empty() {
                let h = heavy_slices[0].1;
                let mut ks: Vec<u32> = heavy_slices
                    .iter()
                    .map(|(k, m, _)| {
                        assert_eq!(
                            *m, h,
                            "{file}: heavy slices disagree on H: {heavy_slices:?}"
                        );
                        *k
                    })
                    .collect();
                ks.sort();
                assert_eq!(
                    ks,
                    (1..=h).collect::<Vec<u32>>(),
                    "{file}: heavy slices must be 1..={h}, each exactly once: {heavy_slices:?}"
                );
                for (_, _, j) in &heavy_slices {
                    assert!(
                        gating.contains(j),
                        "{file}: heavy slice job `{j}` is not in `{fan_in}: needs:`"
                    );
                }
            }
        }
        let n = slices[0].1;
        assert!(
            slices.iter().all(|(_, m, _)| *m == n),
            "{file}: sky slices disagree on N: {slices:?}"
        );
        let mut ks: Vec<u32> = slices.iter().map(|(k, _, _)| *k).collect();
        ks.sort();
        assert_eq!(
            ks,
            (1..=n).collect::<Vec<u32>>(),
            "{file}: sky slices must be 1..={n}, each exactly once: {slices:?}"
        );
        let ungated: Vec<&String> = slices
            .iter()
            .map(|(_, _, j)| j)
            .filter(|j| !gating.contains(j))
            .collect();
        assert!(
            ungated.is_empty(),
            "{file}: sky slice job(s) {ungated:?} are not in `{fan_in}: needs:`"
        );
    }
}

/// Every Go module under `tools/` that has a `_test.go` file is tested by a
/// `go test` step in BOTH the release workflow (the merge/release gate) and
/// `rust-ci.yml` (per commit). `tools/sky-ffi-inspect/sky3_test.go` ran in no
/// workflow at all, and nothing noticed.
#[test]
fn every_go_test_package_under_tools_runs_in_ci() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    fn has_go_test(dir: &std::path::Path) -> bool {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                let p = e.path();
                if p.is_dir() {
                    !p.join("go.mod").exists() && has_go_test(&p)
                } else {
                    p.to_string_lossy().ends_with("_test.go")
                }
            })
    }
    let mut modules: Vec<String> = std::fs::read_dir(root.join("tools"))
        .expect("read tools/")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("go.mod").exists() && has_go_test(p))
        .map(|p| format!("tools/{}", p.file_name().unwrap().to_string_lossy()))
        .collect();
    modules.sort();
    assert!(
        modules.iter().any(|m| m == "tools/sky-ffi-inspect"),
        "the scan finds no Go test module under tools/ ({modules:?}): the scan is wrong"
    );
    for wf in ["release.yml", "rust-ci.yml"] {
        let text = std::fs::read_to_string(root.join(".github/workflows").join(wf))
            .unwrap_or_else(|e| panic!("read {wf}: {e}"));
        let doc: serde_json::Value = yaml::parse(&text).expect("parses");
        let mut runs: Vec<String> = Vec::new();
        for (_, job) in doc["jobs"].as_object().expect("jobs").iter() {
            if job_is_disabled(job) {
                continue;
            }
            for step in job["steps"].as_array().into_iter().flatten() {
                let run = step["run"].as_str().unwrap_or_default();
                if run.contains("go test") {
                    let wd = step["working-directory"].as_str().unwrap_or_default();
                    runs.push(format!("{wd}\n{run}"));
                }
            }
        }
        let missing: Vec<&String> = modules
            .iter()
            .filter(|m| !runs.iter().any(|r| r.contains(m.as_str())))
            .collect();
        assert!(
            missing.is_empty(),
            "{wf}: no enabled job runs `go test` in {missing:?}. Add a step \
             (`cd <module> && go test ./...`) to a gating job."
        );
    }
}

/// The browser-tier jobs whose steps each run long e2e scripts, as
/// (workflow file, job id). The release splits the tier across four jobs.
const BROWSER_TIER_JOBS: [(&str, &str); 5] = [
    ("release.yml", "gate-web-1"),
    ("release.yml", "gate-web-2"),
    ("release.yml", "gate-web-3"),
    ("release.yml", "gate-web-4"),
    ("nightly-sweep.yml", "web-runtime"),
];

/// Does this `run:` block call a gate script (`scripts/<name>.sh`)?
fn runs_a_gate_script(run: &str) -> bool {
    run.split_whitespace().any(|w| {
        w.starts_with("scripts/")
            && w.ends_with(".sh")
            && !w.starts_with("scripts/ci/")
            && !w.starts_with("scripts/lib/")
    })
}

/// The `timeout-minutes` integer of a job or a step, if it has one.
fn timeout_minutes(v: &serde_json::Value) -> Option<u64> {
    v.get("timeout-minutes").and_then(|t| t.as_u64())
}

/// Every step of a browser-tier job that runs a gate script has its OWN
/// `timeout-minutes`, strictly below the job's.
///
/// Release run 36942837671 (head 7d6c883c): one script of `gate-web` step 7
/// ("Sky.Spa wasm client e2e") hung. Nothing bounded the step, so it ran
/// until the JOB limit cancelled everything at 70 min. A cancelled job keeps
/// no step log and uploads no evidence, so the failure named neither the
/// script nor the stage. With a step bound the same hang fails its own named
/// step, keeps its log, and the `if: failure()` evidence upload still runs.
#[test]
fn every_browser_tier_gate_step_has_its_own_bound() {
    let dir = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../.github/workflows"
    ));
    let mut missing = Vec::new();
    let mut per_file: std::collections::BTreeMap<&str, usize> = Default::default();
    for (file, job_id) in BROWSER_TIER_JOBS {
        let text = std::fs::read_to_string(dir.join(file))
            .unwrap_or_else(|e| panic!("cannot read {file}: {e}"));
        let doc: serde_json::Value = yaml::parse(&text).expect("parses");
        let job = doc
            .get("jobs")
            .and_then(|j| j.get(job_id))
            .unwrap_or_else(|| panic!("{file}: job `{job_id}` is gone; update BROWSER_TIER_JOBS"));
        let job_bound = timeout_minutes(job)
            .unwrap_or_else(|| panic!("{file}: job `{job_id}` has no timeout-minutes"));
        let steps = job
            .get("steps")
            .and_then(|s| s.as_array())
            .unwrap_or_else(|| panic!("{file}: job `{job_id}` has no steps"));
        let mut gate_steps = 0;
        for step in steps {
            let Some(run) = step.get("run").and_then(|r| r.as_str()) else {
                continue;
            };
            if !runs_a_gate_script(run) {
                continue;
            }
            gate_steps += 1;
            let name = step
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or("<unnamed>");
            match timeout_minutes(step) {
                Some(m) if m < job_bound => {}
                Some(m) => missing.push(format!(
                    "{file} {job_id} `{name}`: timeout-minutes {m} is not below the job's {job_bound}"
                )),
                None => missing.push(format!("{file} {job_id} `{name}`: no timeout-minutes")),
            }
        }
        assert!(
            gate_steps >= 1,
            "{file} {job_id}: no gate-script steps found; the scanner is wrong"
        );
        *per_file.entry(file).or_default() += gate_steps;
    }
    for (file, n) in &per_file {
        assert!(
            *n >= 10,
            "{file}: only {n} browser-tier gate-script steps found; the scanner is wrong"
        );
    }
    assert!(
        missing.is_empty(),
        "a browser-tier step that runs a gate script needs its own timeout-minutes \
         (about twice its slowest green run), below the job's, so a hang fails \
         the named step with its log:\n  {}",
        missing.join("\n  ")
    );
}

/// Entering the Nix dev shell must not write the environment to disk
/// (v0.27.7). stdenv's `dumpVars` writes every exported variable to
/// `$NIX_BUILD_TOP/env-vars` when a shell is entered; for `nix-shell -A shell`
/// that was the caller's TMPDIR (or `/tmp` on macOS), so a developer's secrets
/// landed in a plain file in a shared directory. This pins the three parts of
/// the fix without needing Nix: the dev shell sets `noDumpEnvVars`, the CI
/// check runs Nix in a private TMPDIR it removes on exit, and it runs
/// `scripts/ci/nix-dev-shell-env-check.sh`, which enters both dev shells and
/// fails if the environment reaches a file (that one needs Nix, and runs in
/// the jobs the test below pins).
#[test]
fn the_nix_dev_shell_writes_no_environment_to_disk() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let nix = std::fs::read_to_string(root.join("default.nix")).expect("read default.nix");
    let shell_at = nix
        .find("mkShell {")
        .expect("default.nix: the dev shell is a `mkShell { ... }`");
    let shell = &nix[shell_at..];
    let shell = &shell[..shell.find("shellHook").unwrap_or(shell.len())];
    assert!(
        shell.contains("noDumpEnvVars = true;"),
        "default.nix: the dev shell must set `noDumpEnvVars = true;`, or entering it \
         writes the whole environment to $TMPDIR/env-vars"
    );

    let check = std::fs::read_to_string(root.join("scripts/ci/nix-build-check.sh"))
        .expect("read scripts/ci/nix-build-check.sh");
    for needle in [
        "PRIVATE_TMPDIR=\"$(mktemp -d",
        "chmod 700 \"$PRIVATE_TMPDIR\"",
        "trap 'rm -rf \"$PRIVATE_TMPDIR\"' EXIT",
        "export TMPDIR=\"$PRIVATE_TMPDIR\"",
        "scripts/ci/nix-dev-shell-env-check.sh",
    ] {
        assert!(
            check.contains(needle),
            "scripts/ci/nix-build-check.sh no longer contains `{needle}`: every Nix call \
             must run in a private TMPDIR removed on exit, and the dev-shell dump check \
             must run"
        );
    }
    let first_nix_call = check
        .find("nix-build --out-link")
        .expect("nix-build-check.sh builds with nix-build");
    let private_at = check.find("export TMPDIR=").unwrap();
    assert!(
        private_at < first_nix_call,
        "scripts/ci/nix-build-check.sh must switch to its private TMPDIR before its first Nix call"
    );

    let env_check = std::fs::read_to_string(root.join("scripts/ci/nix-dev-shell-env-check.sh"))
        .expect("read scripts/ci/nix-dev-shell-env-check.sh");
    for needle in [
        "nix-shell -A shell",
        "develop -c python3 -c",
        "env-vars",
        "SKY_DUMMY_SECRET=",
    ] {
        assert!(
            env_check.contains(needle),
            "scripts/ci/nix-dev-shell-env-check.sh no longer contains `{needle}`"
        );
    }
}

/// The Nix package is built through both entry points (the stable `nix-build`
/// of `default.nix` and the flake's `nix build .#sky`) by the nightly and by a
/// release gate job (GitHub issue #216).
///
/// `scripts/ci/nix-build-check.sh` holds the checks: both builds, both dev
/// shells, `sky --version` against the version Nix computed (and the tag, on a
/// tag), and `sky-ffi-inspect` on a real Go package. This test pins that the
/// script exists, still builds BOTH entry points, and is invoked by an enabled
/// job in each workflow; in `release.yml` that job is a `gate-*` job, so
/// `the_release_workflow_is_the_full_suite` holds it in `release: needs:`.
#[test]
fn the_nix_entry_points_are_built_by_the_nightly_and_the_release_gate() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let script = std::fs::read_to_string(root.join("scripts/ci/nix-build-check.sh"))
        .expect("read scripts/ci/nix-build-check.sh");
    for needle in [
        "nix-build --out-link",
        "build .#sky",
        "--version",
        "sky-ffi-inspect",
    ] {
        assert!(
            script.contains(needle),
            "scripts/ci/nix-build-check.sh no longer contains `{needle}`: it must build \
             both Nix entry points and check each binary's version and inspector"
        );
    }

    for (file, prefix) in [("nightly-sweep.yml", ""), ("release.yml", "gate-")] {
        let text = std::fs::read_to_string(root.join(".github/workflows").join(file))
            .unwrap_or_else(|e| panic!("read {file}: {e}"));
        let doc: serde_json::Value = yaml::parse(&text).expect("parses");
        let runners: Vec<&str> = doc["jobs"]
            .as_object()
            .expect("jobs")
            .iter()
            .filter(|(_, job)| !job_is_disabled(job))
            .filter(|(_, job)| {
                job["steps"].as_array().into_iter().flatten().any(|s| {
                    s["run"]
                        .as_str()
                        .is_some_and(|r| r.contains("scripts/ci/nix-build-check.sh"))
                })
            })
            .map(|(name, _)| name.as_str())
            .filter(|name| name.starts_with(prefix))
            .collect();
        assert!(
            !runners.is_empty(),
            "{file}: no enabled {prefix}* job runs scripts/ci/nix-build-check.sh, so \
             the Nix package can break unseen (GitHub issue #216)"
        );
    }
}

/// A bare `yes | cmd` dies under pipefail, which every GitHub bash step runs
/// with (`bash -e -o pipefail`). When `cmd` stops reading, `yes` takes SIGPIPE,
/// exits 141, and pipefail makes that the step's status: `sdkmanager` had
/// installed the NDK, and `gate-ai-device-android` still failed on
/// `yes: standard output: Broken pipe`. Write `{ yes || true; } | cmd`, which
/// keeps `cmd`'s own status.
#[test]
fn no_run_step_pipes_a_bare_yes() {
    let mut bad = Vec::new();
    for wf in workflows() {
        let text = std::fs::read_to_string(&wf).unwrap();
        for (i, line) in text.lines().enumerate() {
            let t = line.trim_start();
            if t.starts_with("yes |") || t.contains("&& yes |") || t.contains("; yes |") {
                bad.push(format!("{}:{}: {}", wf.display(), i + 1, t));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "a bare `yes |` fails the step under pipefail (SIGPIPE, exit 141); \
         write `{{ yes || true; }} | cmd`:\n{}",
        bad.join("\n")
    );
}

/// An array a run step starts empty (`extra=()`) and may leave empty must be
/// expanded as `${extra[@]+"${extra[@]}"}`. macOS runners run steps with
/// /bin/bash 3.2, where `"${extra[@]}"` of an empty array under `set -u` is
/// "unbound variable": the ios engine build in ai-device-bundles.yml (the one
/// target that adds no extra arguments) died on it before compiling a line.
#[test]
fn an_array_a_step_starts_empty_is_expanded_guarded() {
    let mut bad = Vec::new();
    for wf in workflows() {
        let text = std::fs::read_to_string(&wf).unwrap();
        let mut empty: Vec<String> = Vec::new();
        for line in text.lines() {
            let t = line.trim();
            if let Some(name) = t.strip_suffix("=()") {
                if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    empty.push(name.to_string());
                }
            }
        }
        for (i, line) in text.lines().enumerate() {
            for name in &empty {
                let bare = format!("\"${{{name}[@]}}\"");
                let guarded = format!("${{{name}[@]+\"${{{name}[@]}}\"}}");
                if line.replace(&guarded, "").contains(&bare) {
                    bad.push(format!("{}:{}: {}", wf.display(), i + 1, line.trim()));
                }
            }
        }
    }
    assert!(
        bad.is_empty(),
        "an array a step starts empty is \"unbound\" under set -u on bash 3.2 \
         (macOS runners); expand it as ${{name[@]+\"${{name[@]}}\"}}:\n{}",
        bad.join("\n")
    );
}

/// A run of the whole sky crate's `#[ignore]`d tests must skip the paid
/// `gcp_live_*` tests: they rent cloud GPUs and run only through
/// scripts/ai/gcp-live.sh (the ai-cloud-live workflow, behind a spend
/// confirmation). The release gate-app leg ran them, and they failed on the
/// missing `SKY_AI_GCP_LIVE`, as their live gate says they must.
#[test]
fn no_ignored_test_sweep_runs_the_paid_cloud_tests() {
    let mut bad = Vec::new();
    for wf in workflows() {
        let text = std::fs::read_to_string(&wf).unwrap();
        for (i, line) in text.lines().enumerate() {
            let sweeps_crate = line.contains("cargo test -p sky")
                && line.contains("-- --ignored")
                && !line.contains("--test ");
            if sweeps_crate && !line.contains("--skip gcp_live_") {
                bad.push(format!("{}:{}: {}", wf.display(), i + 1, line.trim()));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "an `--ignored` sweep of the sky crate runs the paid gcp_live_* tests; add \
         `--skip gcp_live_`:\n{}",
        bad.join("\n")
    );
}

/// Every job that runs the `sky` crate's tests installs the `brotli` tool.
///
/// The precompress tests (`sky` unit tests, `spa_target_flow`'s `--ignored`
/// leg) compare Sky's `.br` assets with brotli's own output, through
/// `live_gate::required(Need::Brotli, …)`: without the tool they FAIL (live
/// tests never skip silently). A job that runs them without installing it goes
/// red for a reason that is not the code. The release gate jobs get it from the
/// `gate-setup` action (`postgres: 'true'`); the others install it themselves.
#[test]
fn every_job_running_the_sky_tests_installs_brotli() {
    let action = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../.github/actions/gate-setup/action.yml"
    ))
    .expect("read gate-setup");
    let setup_has_brotli = action.contains("brotli");
    let mut bad = Vec::new();
    for path in workflows() {
        let text = std::fs::read_to_string(&path).expect("read workflow");
        let doc: serde_json::Value = yaml::parse(&text).expect("parsed above");
        let Some(jobs) = doc.get("jobs").and_then(|j| j.as_object()) else {
            continue;
        };
        for (name, job) in jobs {
            let steps: Vec<&serde_json::Value> = job
                .get("steps")
                .and_then(|s| s.as_array())
                .into_iter()
                .flatten()
                .collect();
            let runs: Vec<&str> = steps
                .iter()
                .filter_map(|s| s.get("run").and_then(|r| r.as_str()))
                .collect();
            let runs_sky_tests = runs.iter().any(|r| {
                r.lines().any(|l| {
                    (l.contains("nextest run -p sky") || l.contains("cargo test -p sky"))
                        && !l.contains("--test native_shell_flow")
                        && !l.contains("--no-run")
                })
            });
            if !runs_sky_tests {
                continue;
            }
            let installs = runs.iter().any(|r| r.contains("brotli"));
            let via_setup = setup_has_brotli
                && steps.iter().any(|s| {
                    s.get("uses").and_then(|u| u.as_str()) == Some("./.github/actions/gate-setup")
                        && s.get("with")
                            .and_then(|w| w.get("postgres"))
                            .and_then(|p| p.as_str())
                            == Some("true")
                });
            if !installs && !via_setup {
                bad.push(format!(
                    "{}: {}",
                    path.file_name().unwrap().to_string_lossy(),
                    name.as_str()
                ));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "these jobs run the sky crate's tests without installing brotli (the \
         precompress tests then fail on Need::Brotli):\n  {}",
        bad.join("\n  ")
    );
}

/// The full build-speed measure, as the nightly runs it: the app at both
/// sizes and examples/13-skyshop, every scenario, every budgeted key.
const FULL_BENCH: &str = "bash scripts/bench-build.sh --reps 3 --cases \"app skyshop\" \
     --out build-perf.json --write-budget build-budget.proposed.json \
     --budget docs/perf/build-budget.json";

/// The per-push and pull-request measure in rust-ci.yml: the 50-field app
/// against its own budget keys, one target per job (`build-perf` measures
/// `web`, `build-perf-2` measures `web:app`; together they are the script's
/// default targets, so the per-push scope is unchanged by the split).
/// `--budget-subset` requires every budgeted key of the measured case and
/// still fails on a rise.
const SUBSET_BENCH_JOBS: [(&str, &str); 2] = [("build-perf", "web"), ("build-perf-2", "web:app")];

fn subset_bench(target: &str) -> String {
    format!(
        "bash scripts/bench-build.sh --reps 3 --cases app --sizes 50 --targets {target} \
         --out build-perf.json --budget docs/perf/build-budget.json --budget-subset"
    )
}

/// The only condition rust-ci.yml's measure may carry: the in-job path
/// filter. Anything else (an event or branch test, `false`) is a skip.
const RUST_CI_BENCH_IF: &str = "steps.paths.outputs.run == 'true'";

/// The `build-perf` job of a parsed workflow, or why it is unusable.
fn build_perf_job<'a>(
    file: &str,
    doc: &'a serde_json::Value,
) -> Result<&'a serde_json::Value, String> {
    named_build_perf_job(file, doc, "build-perf")
}

/// The named build-speed job of a parsed workflow, or why it is unusable.
fn named_build_perf_job<'a>(
    file: &str,
    doc: &'a serde_json::Value,
    name: &str,
) -> Result<&'a serde_json::Value, String> {
    let job = &doc["jobs"][name];
    if job.is_null() || job_is_disabled(job) {
        return Err(format!("{file}: no enabled {name} job"));
    }
    Ok(job)
}

/// The steps of a job that run scripts/bench-build.sh.
fn bench_steps(job: &serde_json::Value) -> Vec<&serde_json::Value> {
    job["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| {
            s["run"]
                .as_str()
                .is_some_and(|r| r.contains("scripts/bench-build.sh"))
        })
        .collect()
}

/// What is wrong with the nightly's `build-perf` job: it must run exactly
/// the full measure, in one step with no condition of its own.
fn nightly_build_perf_problems(doc: &serde_json::Value) -> Vec<String> {
    let file = "nightly-sweep.yml";
    let job = match build_perf_job(file, doc) {
        Ok(j) => j,
        Err(e) => return vec![e],
    };
    let mut problems = Vec::new();
    let benches = bench_steps(job);
    if benches.len() != 1 {
        problems.push(format!(
            "{file}: build-perf has {} bench-build steps, want 1",
            benches.len()
        ));
    }
    for s in benches {
        let run = s["run"].as_str().unwrap_or("").trim();
        if run != FULL_BENCH {
            problems.push(format!(
                "{file}: build-perf runs `{run}`, want exactly `{FULL_BENCH}`"
            ));
        }
        if !s["if"].is_null() {
            problems.push(format!(
                "{file}: the full build-perf step carries `if: {:?}`; it must run every night",
                s["if"]
            ));
        }
    }
    problems
}

/// What is wrong with rust-ci.yml's `build-perf` job: on every event it must
/// run exactly the 50-field subset, gated only by the in-job path filter, and
/// that filter must say `run=true` when a build-speed input changes.
fn rust_ci_build_perf_problems(doc: &serde_json::Value) -> Vec<String> {
    let file = "rust-ci.yml";
    let mut problems = Vec::new();
    for (name, target) in SUBSET_BENCH_JOBS {
        let want = subset_bench(target);
        let job = match named_build_perf_job(file, doc, name) {
            Ok(j) => j,
            Err(e) => {
                problems.push(e);
                continue;
            }
        };
        if !job["if"].is_null() {
            problems.push(format!(
                "{file}: {name} carries a job-level `if: {:?}`; ci-green treats a \
                 skipped job as a failure, and the path filter lives inside the job",
                job["if"]
            ));
        }
        let benches = bench_steps(job);
        if benches.len() != 1 {
            problems.push(format!(
                "{file}: {name} has {} bench-build steps, want 1 (the full measure \
                 belongs in the nightly; it does not fit the T1 tier budget)",
                benches.len()
            ));
        }
        for s in benches {
            let run = s["run"].as_str().unwrap_or("").trim();
            if run != want {
                problems.push(format!(
                    "{file}: {name} runs `{run}`, want exactly `{want}`"
                ));
            }
            let cond = s["if"].as_str().map(str::trim);
            if cond != Some(RUST_CI_BENCH_IF) {
                problems.push(format!(
                    "{file}: the {name} measure runs under `if: {cond:?}`, want \
                     {RUST_CI_BENCH_IF:?} (the path filter only, on every event)"
                ));
            }
        }
        // The path filter must exist, set `run=true`, and match the compiler,
        // runtime, stdlib, bench script and budget. A filter that never says
        // `run=true` is a skip in disguise.
        let paths = job["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|s| s["id"].as_str() == Some("paths"));
        match paths.and_then(|s| s["run"].as_str()) {
            None => problems.push(format!("{file}: {name} has no `id: paths` step")),
            Some(run) => {
                for needle in [
                    "echo \"run=true\" >> \"$GITHUB_OUTPUT\"",
                    "rust/crates/(project|sky|codegen|lower|ty|hir|skydb)/",
                    "runtime-go/",
                    "sky-stdlib/",
                    "scripts/bench-build\\.sh$",
                    "docs/perf/build-budget\\.json$",
                ] {
                    if !run.contains(needle) {
                        problems.push(format!("{file}: the {name} path filter lacks `{needle}`"));
                    }
                }
            }
        }
    }
    problems
}

fn read_workflow(file: &str) -> serde_json::Value {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let text = std::fs::read_to_string(root.join(".github/workflows").join(file))
        .unwrap_or_else(|e| panic!("read {file}: {e}"));
    yaml::parse(&text).unwrap_or_else(|e| panic!("{file} does not parse: {e}"))
}

/// The bench-build step of a job, for a mutation in the tests below.
fn bench_step_mut<'a>(doc: &'a mut serde_json::Value) -> &'a mut serde_json::Value {
    doc["jobs"]["build-perf"]["steps"]
        .as_array_mut()
        .expect("build-perf has steps")
        .iter_mut()
        .find(|s| {
            s["run"]
                .as_str()
                .is_some_and(|r| r.contains("scripts/bench-build.sh"))
        })
        .expect("build-perf has a bench-build step")
}

/// Per push and per pull request, the 50-field app; every night, the full set.
///
/// The full measure (both app sizes and examples/13-skyshop, every scenario)
/// takes about 30 minutes on a runner. On a push to main it made build-perf
/// the slowest setup-independent job, 1776 s against the 990 s T1 tier budget
/// (rust-ci run 38837799531). So rust-ci.yml measures the 50-field app on
/// every event, against its own budget keys, and the nightly measures the full
/// set. This pins both invocations, and pins that rust-ci's measure is
/// skipped only by its path filter.
#[test]
fn build_speed_measures_the_50_field_app_per_push_and_the_full_set_nightly() {
    let mut problems = rust_ci_build_perf_problems(&read_workflow("rust-ci.yml"));
    problems.extend(nightly_build_perf_problems(&read_workflow(
        "nightly-sweep.yml",
    )));
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The nightly check above goes red on the shapes that would shrink the full
/// measure, and the rust-ci check goes red on a skip or a changed scope.
#[test]
fn the_full_build_speed_check_catches_a_shrunk_measure() {
    let nightly = read_workflow("nightly-sweep.yml");
    assert!(
        nightly_build_perf_problems(&nightly).is_empty(),
        "the nightly is not in its pinned shape"
    );
    let set_run = |d: &mut serde_json::Value, run: &str| {
        bench_step_mut(d)["run"] = serde_json::Value::String(run.into());
    };
    let mut cases: Vec<(&str, serde_json::Value)> = Vec::new();
    let mut d = nightly.clone();
    set_run(&mut d, &FULL_BENCH.replace("\"app skyshop\"", "app"));
    cases.push(("nightly: skyshop dropped", d));
    let mut d = nightly.clone();
    set_run(
        &mut d,
        &FULL_BENCH.replace("--reps 3", "--reps 3 --sizes 50"),
    );
    cases.push(("nightly: one app size", d));
    let mut d = nightly.clone();
    set_run(&mut d, &format!("{FULL_BENCH} --budget-subset"));
    cases.push(("nightly: --budget-subset", d));
    let mut d = nightly.clone();
    set_run(&mut d, &subset_bench("web"));
    cases.push(("nightly: the per-push subset", d));
    let mut d = nightly.clone();
    bench_step_mut(&mut d)["if"] = serde_json::Value::String("false".into());
    cases.push(("nightly: the step is skipped", d));
    let mut d = nightly.clone();
    d["jobs"]["build-perf"]["if"] = serde_json::Value::Bool(false);
    cases.push(("nightly: the job is disabled", d));
    for (what, d) in &cases {
        assert!(
            !nightly_build_perf_problems(d).is_empty(),
            "the check missed: {what}"
        );
    }

    let ci = read_workflow("rust-ci.yml");
    assert!(
        rust_ci_build_perf_problems(&ci).is_empty(),
        "rust-ci.yml is not in its pinned shape"
    );
    let mut cases: Vec<(&str, serde_json::Value)> = Vec::new();
    let mut d = ci.clone();
    set_run(&mut d, FULL_BENCH);
    cases.push(("rust-ci: the full measure per push", d));
    let mut d = ci.clone();
    set_run(&mut d, &subset_bench("web").replace(" --budget-subset", ""));
    cases.push(("rust-ci: no --budget-subset", d));
    let mut d = ci.clone();
    set_run(
        &mut d,
        &subset_bench("web").replace(" --budget docs/perf/build-budget.json", ""),
    );
    cases.push(("rust-ci: no --budget", d));
    let mut d = ci.clone();
    bench_step_mut(&mut d)["if"] = serde_json::Value::String("false".into());
    cases.push(("rust-ci: the step is skipped", d));
    let mut d = ci.clone();
    bench_step_mut(&mut d)["if"] =
        serde_json::Value::String(format!("{RUST_CI_BENCH_IF} && github.event_name != 'push'"));
    cases.push(("rust-ci: skipped on a push", d));
    let mut d = ci.clone();
    d["jobs"]["build-perf"]["if"] = serde_json::Value::String("false".into());
    cases.push(("rust-ci: the job is disabled", d));
    let mut d = ci.clone();
    for s in d["jobs"]["build-perf"]["steps"]
        .as_array_mut()
        .expect("steps")
        .iter_mut()
    {
        if s["id"].as_str() == Some("paths") {
            let run = s["run"].as_str().expect("paths run").replace(
                "echo \"run=true\" >> \"$GITHUB_OUTPUT\"",
                "echo \"run=false\" >> \"$GITHUB_OUTPUT\"",
            );
            s["run"] = serde_json::Value::String(run);
        }
    }
    cases.push(("rust-ci: the path filter never says run=true", d));
    let mut d = ci.clone();
    d["jobs"]
        .as_object_mut()
        .expect("jobs")
        .remove("build-perf-2");
    cases.push(("rust-ci: the web:app half is gone", d));
    let mut d = ci.clone();
    for s in d["jobs"]["build-perf-2"]["steps"]
        .as_array_mut()
        .expect("steps")
        .iter_mut()
    {
        if s["run"]
            .as_str()
            .is_some_and(|r| r.contains("scripts/bench-build.sh"))
        {
            s["run"] = serde_json::Value::String(subset_bench("web"));
        }
    }
    cases.push(("rust-ci: both halves measure web", d));
    for (what, d) in &cases {
        assert!(
            !rust_ci_build_perf_problems(d).is_empty(),
            "the check missed: {what}"
        );
    }
}

/// Every file under `.github/` that a job runs: the workflows and the local
/// composite actions.
fn workflows_and_actions() -> Vec<PathBuf> {
    let mut out = workflows();
    let actions = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../.github/actions"
    ));
    for entry in std::fs::read_dir(&actions)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", actions.display()))
        .flatten()
    {
        for name in ["action.yml", "action.yaml"] {
            let p = entry.path().join(name);
            if p.is_file() {
                out.push(p);
            }
        }
    }
    out
}

/// Does this line name a numbered PostgreSQL package or install path
/// (`postgresql-16`, `/usr/lib/postgresql/16`, `/usr/share/postgresql/16`)?
fn names_a_postgresql_major(line: &str) -> bool {
    [
        "postgresql-",
        "/usr/lib/postgresql/",
        "/usr/share/postgresql/",
    ]
    .iter()
    .any(|prefix| {
        line.match_indices(prefix).any(|(i, _)| {
            line[i + prefix.len()..]
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_digit())
        })
    })
}

#[test]
fn the_postgresql_major_detector_sees_every_spelling() {
    for hit in [
        "sudo apt-get install -y -qq postgresql-16 sqlite3",
        "sudo apt-get install -y -qq postgresql-18-pgvector",
        "SKY_POSTGRES_BIN: /usr/lib/postgresql/16/bin",
        "[ -f /usr/share/postgresql/16/extension/vector.control ]",
    ] {
        assert!(names_a_postgresql_major(hit), "missed: {hit}");
    }
    for miss in [
        "apt_install postgresql",
        "apt_install \"postgresql-$major-pgvector\"",
        "for d in /usr/lib/postgresql/*/bin; do",
        "image: postgres:16",
    ] {
        assert!(!names_a_postgresql_major(miss), "false hit: {miss}");
    }
}

/// Does this step resolve PostgreSQL for the steps after it?
fn resolves_postgres(step: &serde_json::Value) -> bool {
    let run = step.get("run").and_then(|r| r.as_str()).unwrap_or("");
    if run.contains("scripts/ci/resolve-postgres.sh") {
        return true;
    }
    step.get("uses").and_then(|u| u.as_str()) == Some("./.github/actions/gate-setup")
        && step
            .get("with")
            .and_then(|w| w.get("postgres"))
            .and_then(|p| p.as_str())
            == Some("true")
}

/// Does this run line need a real PostgreSQL on the runner? The workspace and
/// `sky` crate tests (the shared-cluster live tests, `db_*_flow`), the
/// `--ignored` real-DB leg, the rt race run (the embedded supervisor) and the
/// harness T1 / T3 tiers (Layer-2 apps) all stand up their own cluster from
/// SKY_POSTGRES_BIN.
fn needs_runner_postgres(run: &str) -> bool {
    run.lines().any(|l| {
        l.contains("cargo test --workspace")
            || l.contains("nextest run -p sky")
            || (l.contains("cargo test -p sky") && l.contains("--ignored"))
            || (l.contains("go test -race") && l.contains("./rt/"))
            || (l.contains("go-test-shard.sh") && l.contains("./rt/") && l.contains("-race"))
            || l.contains("harness --tier t1")
            || l.contains("harness --tier t3")
    })
}

/// The PostgreSQL major is a fact about the runner image, never a literal.
///
/// Every job used to `apt-get install postgresql-16` and set
/// `SKY_POSTGRES_BIN: /usr/lib/postgresql/16/bin`. That held only while
/// `ubuntu-latest` meant Ubuntu 24.04: the 26.04 image ships PostgreSQL 18 and
/// its archive has no `postgresql-16`, so every live-test job would have died
/// on an apt error the day the label moved. `scripts/ci/resolve-postgres.sh`
/// now discovers the major (the image's own, else the distribution default)
/// and exports SKY_POSTGRES_BIN, so:
///
///   * no workflow or composite action names a numbered PostgreSQL package or
///     a `/usr/lib/postgresql/<n>` path,
///   * no `env:` map sets SKY_POSTGRES_BIN (a literal would override the
///     resolver for that step), and
///   * every Linux job that runs a PostgreSQL-backed test resolves it in an
///     EARLIER step, so the test cannot reach its "PostgreSQL is missing" path.
#[test]
fn postgresql_comes_from_the_resolver_never_a_hardcoded_major() {
    let mut bad = Vec::new();
    for path in workflows_and_actions() {
        let text = std::fs::read_to_string(&path).expect("read");
        let file = path.display().to_string();
        for (n, line) in text.lines().enumerate() {
            if names_a_postgresql_major(line) {
                bad.push(format!(
                    "{file}:{}: hardcoded PostgreSQL major: {}",
                    n + 1,
                    line.trim()
                ));
            }
        }
        let doc: serde_json::Value = yaml::parse(&text).expect("parses");
        let mut envs: Vec<(String, &serde_json::Value)> = Vec::new();
        if let Some(e) = doc.get("env") {
            envs.push(("workflow".into(), e));
        }
        let mut job_steps: Vec<(String, &serde_json::Value, Vec<&serde_json::Value>)> = Vec::new();
        if let Some(jobs) = doc.get("jobs").and_then(|j| j.as_object()) {
            for (name, job) in jobs {
                let name = name.as_str().to_string();
                if let Some(e) = job.get("env") {
                    envs.push((format!("job {name}"), e));
                }
                let steps: Vec<&serde_json::Value> = job
                    .get("steps")
                    .and_then(|s| s.as_array())
                    .into_iter()
                    .flatten()
                    .collect();
                for s in &steps {
                    if let Some(e) = s.get("env") {
                        envs.push((format!("job {name} step"), e));
                    }
                }
                job_steps.push((name, job, steps));
            }
        }
        if let Some(steps) = doc
            .get("runs")
            .and_then(|r| r.get("steps"))
            .and_then(|s| s.as_array())
        {
            for s in steps {
                if let Some(e) = s.get("env") {
                    envs.push(("composite step".into(), e));
                }
            }
        }
        for (where_, env) in envs {
            if env.get("SKY_POSTGRES_BIN").is_some() {
                bad.push(format!(
                    "{file}: {where_} sets SKY_POSTGRES_BIN in `env:`; it comes from scripts/ci/resolve-postgres.sh"
                ));
            }
        }
        for (name, job, steps) in job_steps {
            let linux = job
                .get("runs-on")
                .and_then(|r| r.as_str())
                .is_some_and(|r| r.contains("ubuntu"));
            if !linux || job_is_disabled(job) {
                continue;
            }
            for (i, s) in steps.iter().enumerate() {
                let run = s.get("run").and_then(|r| r.as_str()).unwrap_or("");
                if needs_runner_postgres(run) && !steps[..i].iter().any(|p| resolves_postgres(p)) {
                    bad.push(format!(
                        "{file}: job {name} step {:?} needs a runner PostgreSQL but no earlier step \
                         runs scripts/ci/resolve-postgres.sh (or gate-setup with postgres: 'true')",
                        s.get("name").and_then(|n| n.as_str()).unwrap_or("?")
                    ));
                }
            }
        }
    }
    assert!(
        bad.is_empty(),
        "PostgreSQL pinned outside the resolver:\n  {}",
        bad.join("\n  ")
    );

    let resolver = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../scripts/ci/resolve-postgres.sh"
    ))
    .expect("read resolve-postgres.sh");
    for must in [
        "SKY_POSTGRES_BIN=",
        "GITHUB_ENV",
        "::error::",
        "apt_install postgresql\n",
    ] {
        assert!(
            resolver.contains(must),
            "scripts/ci/resolve-postgres.sh lost `{}`: it must install the distribution's \
             unnumbered `postgresql`, fail with ::error:: on a missing binary, and export \
             SKY_POSTGRES_BIN to $GITHUB_ENV",
            must.trim()
        );
    }
}

/// The Linux release binaries link against a pinned glibc floor, and each
/// build leg proves it before anything is uploaded.
///
/// The legs run on the CURRENT Ubuntu runners so a breaking image change shows
/// up early. A binary linked normally needs the build host's glibc (24.04 gives
/// 2.39, which Debian 12, Ubuntu 22.04 and RHEL 9 cannot run), so the legs
/// build with `cargo zigbuild --target <triple>.$SKY_GLIBC_FLOOR`, and two
/// steps before `Package` check the result: the highest GLIBC_x.y symbol
/// version against the floor, and `--version` inside debian:12.
#[test]
fn linux_release_binaries_link_against_the_glibc_floor_and_prove_it() {
    let doc = read_workflow("release.yml");
    let floor = doc["env"]["SKY_GLIBC_FLOOR"]
        .as_str()
        .expect("release.yml declares env.SKY_GLIBC_FLOOR as a string");
    let is_version = floor
        .strip_prefix("2.")
        .is_some_and(|minor| !minor.is_empty() && minor.bytes().all(|b| b.is_ascii_digit()));
    assert!(
        is_version,
        "SKY_GLIBC_FLOOR must be a glibc version like 2.35, got {floor:?}"
    );

    let build = &doc["jobs"]["build"];
    assert!(
        !build.is_null() && !job_is_disabled(build),
        "release.yml has no enabled build job"
    );
    let legs = build["strategy"]["matrix"]["include"]
        .as_array()
        .expect("build.strategy.matrix.include");
    let linux: Vec<&serde_json::Value> = legs
        .iter()
        .filter(|l| {
            l["artifact"]
                .as_str()
                .is_some_and(|a| a.starts_with("sky-linux-"))
        })
        .collect();
    assert_eq!(
        linux.len(),
        2,
        "expected the sky-linux-x64 and sky-linux-arm64 legs"
    );
    for leg in &linux {
        let artifact = leg["artifact"].as_str().unwrap();
        let target = leg["rust-target"].as_str().unwrap_or("");
        assert!(
            target.ends_with("-unknown-linux-gnu"),
            "{artifact}: rust-target must be a *-unknown-linux-gnu triple (zigbuild appends the \
             floor), got {target:?}"
        );
        let os = leg["os"].as_str().unwrap_or("");
        assert!(
            os == "ubuntu-latest" || os == "ubuntu-24.04-arm",
            "{artifact}: the Linux legs run on the current runners (ubuntu-latest / \
             ubuntu-24.04-arm); the glibc floor comes from zigbuild, not an old image. Got {os:?}"
        );
    }

    let steps = build["steps"].as_array().expect("build steps");
    let run_of = |s: &serde_json::Value| s["run"].as_str().unwrap_or("").to_string();
    let idx = |pred: &dyn Fn(&serde_json::Value) -> bool, what: &str| {
        steps
            .iter()
            .position(|s| pred(s))
            .unwrap_or_else(|| panic!("release.yml build job has no {what} step"))
    };
    let compile = idx(
        &|s| {
            let r = run_of(s);
            r.contains("scripts/ci/build-release-sky.sh \"$target\"")
                && r.contains("${{ matrix.rust-target }}.${SKY_GLIBC_FLOOR}")
        },
        "`build-release-sky.sh <rust-target>.$SKY_GLIBC_FLOOR` (cargo zigbuild)",
    );
    // The script the build step runs links with zigbuild at that target.
    let script = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../scripts/ci/build-release-sky.sh"),
    )
    .expect("read scripts/ci/build-release-sky.sh");
    assert!(
        script.contains("cargo zigbuild --release --locked -p sky --target \"$target\""),
        "build-release-sky.sh must build with `cargo zigbuild --target \"$target\"`"
    );
    let symbols = idx(
        &|s| {
            let r = run_of(s);
            r.contains("SKY_GLIBC_FLOOR")
                && r.contains("objdump -T")
                && r.contains("sky-ffi-inspect-")
        },
        "glibc symbol-version check (objdump -T against SKY_GLIBC_FLOOR, both binaries)",
    );
    let debian = idx(
        &|s| {
            let r = run_of(s);
            r.contains("docker run") && r.contains("debian:12") && r.contains("--version")
        },
        "`--version` inside debian:12",
    );
    let package = idx(&|s| s["name"].as_str() == Some("Package"), "Package");
    let upload = idx(
        &|s| {
            s["uses"]
                .as_str()
                .is_some_and(|u| u.starts_with("actions/upload-artifact@"))
        },
        "upload-artifact",
    );
    for (i, what) in [(symbols, "glibc symbol check"), (debian, "debian:12 run")] {
        let step = &steps[i];
        assert_eq!(
            step["if"].as_str(),
            Some("matrix.rust-target != ''"),
            "the {what} must run on exactly the Linux legs"
        );
        assert!(
            compile < i && i < package && i < upload,
            "the {what} must run after the build and BEFORE Package and upload-artifact, so a \
             binary that fails it never reaches the publish job"
        );
        assert!(
            step.get("continue-on-error").is_none(),
            "the {what} must fail the leg"
        );
    }
}

/// Every step of a parsed workflow (`jobs.*.steps`) or composite action
/// (`runs.steps`), with the name of the job it sits in.
fn all_steps(doc: &serde_json::Value) -> Vec<(String, &serde_json::Value)> {
    let mut out = Vec::new();
    if let Some(jobs) = doc.get("jobs").and_then(|j| j.as_object()) {
        for (k, job) in jobs {
            let name = k.as_str().to_string();
            for s in job["steps"].as_array().into_iter().flatten() {
                out.push((name.clone(), s));
            }
        }
    }
    for s in doc["runs"]["steps"].as_array().into_iter().flatten() {
        out.push(("(composite)".to_string(), s));
    }
    out
}

/// What breaks the "only main saves a cache" rule in one parsed file.
fn cache_discipline_problems(file: &str, doc: &serde_json::Value) -> Vec<String> {
    let main_only = |cond: &str| cond.contains("github.ref == 'refs/heads/main'");
    let mut problems = Vec::new();
    for (job, s) in all_steps(doc) {
        let uses = s["uses"].as_str().unwrap_or("");
        let with = &s["with"];
        let at = format!("{file} `{job}`");
        if uses.starts_with("actions/cache@") {
            problems.push(format!(
                "{at}: `{uses}` saves on every ref; use actions/cache/restore and a \
                 main-only actions/cache/save"
            ));
        }
        if uses.starts_with("actions/cache/save@") && !s["if"].as_str().is_some_and(main_only) {
            problems.push(format!(
                "{at}: actions/cache/save without `if: ... github.ref == 'refs/heads/main'`"
            ));
        }
        if uses.starts_with("Swatinem/rust-cache@") {
            let save = match &with["save-if"] {
                serde_json::Value::String(v) => v.trim().to_string(),
                serde_json::Value::Bool(b) => b.to_string(),
                _ => String::new(),
            };
            if save != "false" && !main_only(&save) {
                problems.push(format!(
                    "{at}: rust-cache `save-if: {save:?}`; it must be 'false' or main-only \
                     (a missing save-if saves on every ref)"
                ));
            }
        }
        if uses.starts_with("actions/setup-go@") {
            let cache_off = matches!(&with["cache"], serde_json::Value::Bool(false))
                || with["cache"].as_str() == Some("false");
            if !cache_off {
                problems.push(format!(
                    "{at}: actions/setup-go without `cache: false` saves its own cache on \
                     every ref; restore the main-only Go family instead"
                ));
            }
        }
        if with["cache-to"]
            .as_str()
            .is_some_and(|c| c.contains("type=gha"))
        {
            problems.push(format!(
                "{at}: a docker `type=gha` cache-to saves on every ref"
            ));
        }
    }
    problems
}

/// Only `refs/heads/main` saves a cache. Every other ref restores.
///
/// # Why this exists
///
/// GitHub gives a repository 10 GB of Actions cache, evicted least recently
/// used. Every branch, tag and pull request saved its own entries: on
/// 2026-10-16 the repository held 31 entries (10.5 GB), 26 of them from one
/// branch, and main's entries were evicted. A branch can restore main's caches
/// but not another branch's, so every run started cold: rust-cache found
/// nothing, and the Go build caches were missing in rust-ci run 38764872817 and
/// release run 38764879819. With main as the only writer, each family has one
/// entry, the total stays far under the budget, and every ref restores it.
///
/// Parsed, not grepped: a comment cannot vouch for a step.
#[test]
fn caches_are_saved_on_main_only() {
    let mut problems = Vec::new();
    for path in workflows_and_actions() {
        let text = std::fs::read_to_string(&path).expect("read");
        let doc: serde_json::Value = yaml::parse(&text).expect("parses");
        let file = path.file_name().unwrap().to_string_lossy().to_string();
        let file = if file.starts_with("action.") {
            path.parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or(file)
        } else {
            file
        };
        problems.extend(cache_discipline_problems(&file, &doc));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The check above goes red on each shape that saves a cache off main.
#[test]
fn the_cache_discipline_check_catches_a_branch_save() {
    let cases = [
        ("save-always cache", "jobs:\n  a:\n    steps:\n      - uses: actions/cache@v6\n        with:\n          path: x\n          key: k\n"),
        ("unguarded save", "jobs:\n  a:\n    steps:\n      - uses: actions/cache/save@v6\n        with:\n          path: x\n          key: k\n"),
        ("rust-cache default", "jobs:\n  a:\n    steps:\n      - uses: Swatinem/rust-cache@v2\n        with:\n          workspaces: rust\n"),
        ("rust-cache true", "jobs:\n  a:\n    steps:\n      - uses: Swatinem/rust-cache@v2\n        with:\n          save-if: 'true'\n"),
        ("setup-go cache", "jobs:\n  a:\n    steps:\n      - uses: actions/setup-go@v7\n        with:\n          go-version: '1.26'\n"),
        ("docker gha", "jobs:\n  a:\n    steps:\n      - uses: docker/build-push-action@v7\n        with:\n          cache-to: type=gha,mode=max\n"),
        ("composite save", "runs:\n  using: composite\n  steps:\n    - uses: actions/cache@v6\n      with:\n        path: x\n        key: k\n"),
    ];
    for (what, yaml) in cases {
        let doc: serde_json::Value = yaml::parse(yaml).expect(what);
        assert!(
            !cache_discipline_problems("t.yml", &doc).is_empty(),
            "the check missed: {what}"
        );
    }
    let ok = "jobs:\n  a:\n    steps:\n      - uses: actions/cache/restore@v6\n        with:\n          path: x\n          key: k\n      - uses: actions/cache/save@v6\n        if: always() && github.ref == 'refs/heads/main'\n        with:\n          path: x\n          key: k\n      - uses: Swatinem/rust-cache@v2\n        with:\n          save-if: ${{ github.ref == 'refs/heads/main' }}\n      - uses: actions/setup-go@v7\n        with:\n          cache: false\n";
    let doc: serde_json::Value = yaml::parse(ok).unwrap();
    assert_eq!(
        cache_discipline_problems("t.yml", &doc),
        Vec::<String>::new()
    );
}

/// Every `scripts/ci/go-test-shard.sh K/N <packages> -- <flags>` split, in
/// either workflow, runs all N shards exactly once, with the same packages and
/// flags, in jobs that gate the result (`ci-green` needs them in rust-ci.yml,
/// `release` needs them in release.yml).
///
/// The race run of the Go runtime tests is split by test across two jobs
/// (rust-ci `integration-postgres` / `-2`, release `gate-race-1` / `-2`). The
/// script derives each shard from one sorted list, so the shards are disjoint
/// and total once every K in 1..=N runs (go_test_shards_are_disjoint_and_total.rs
/// proves the partition). Deleting a job, or two jobs naming the same shard,
/// would leave half the tests unrun while every job reports green.
#[test]
fn go_test_shards_run_every_shard_once_in_a_gating_job() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let mut splits_seen = 0;
    for (file, fan_in) in [("rust-ci.yml", "ci-green"), ("release.yml", "release")] {
        let text = std::fs::read_to_string(root.join(".github/workflows").join(file))
            .expect("read workflow");
        let doc: serde_json::Value = yaml::parse(&text).expect("parses");
        let jobs = doc.get("jobs").and_then(|j| j.as_object()).expect("jobs");
        let gating: Vec<String> = doc["jobs"][fan_in]["needs"]
            .as_array()
            .map(|s| {
                s.iter()
                    .filter_map(|v| v.as_str())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        // (packages and flags) -> [(k, n, job)]
        let mut splits: std::collections::BTreeMap<String, Vec<(u32, u32, String)>> =
            Default::default();
        for (name, job) in jobs {
            let name = name.as_str();
            if job_is_disabled(job) {
                continue;
            }
            for step in job["steps"].as_array().into_iter().flatten() {
                let run = step["run"].as_str().unwrap_or("");
                for line in run.lines().map(str::trim).filter(|l| !l.starts_with('#')) {
                    let toks: Vec<&str> = line.split_whitespace().collect();
                    let Some(i) = toks.iter().position(|t| t.ends_with("go-test-shard.sh")) else {
                        continue;
                    };
                    let spec = toks.get(i + 1).copied().unwrap_or("");
                    let (k, n) = spec.split_once('/').unwrap_or_else(|| {
                        panic!("{file} `{name}`: bad shard `{spec}` in `{line}`")
                    });
                    let key = toks[i + 2..].join(" ");
                    splits.entry(key).or_default().push((
                        k.parse().expect("K"),
                        n.parse().expect("N"),
                        name.to_string(),
                    ));
                }
            }
        }
        assert!(
            !splits.is_empty(),
            "{file}: no go-test-shard.sh split found"
        );
        for (key, shards) in &splits {
            splits_seen += 1;
            let n = shards[0].1;
            assert!(
                shards.iter().all(|(_, m, _)| *m == n),
                "{file} `{key}`: shards disagree on N: {shards:?}"
            );
            let mut ks: Vec<u32> = shards.iter().map(|(k, _, _)| *k).collect();
            ks.sort();
            assert_eq!(
                ks,
                (1..=n).collect::<Vec<u32>>(),
                "{file} `{key}`: shards must be 1..={n}, each exactly once: {shards:?}"
            );
            let ungated: Vec<&String> = shards
                .iter()
                .map(|(_, _, j)| j)
                .filter(|j| !gating.contains(j))
                .collect();
            assert!(
                ungated.is_empty(),
                "{file} `{key}`: shard job(s) {ungated:?} are not in `{fan_in}: needs:`"
            );
        }
    }
    assert!(splits_seen >= 2);
}

/// A `strategy.matrix.shard` job runs shards `0..N` where N is the total its
/// commands name (`${{ matrix.shard }}/N`, `SWEEP_SHARD_TOTAL: 'N'`).
///
/// The release sweeps run as matrix jobs (`gate-buildrun`, `gate-sweep`) and
/// their shard counts are tuned to fit the concurrency cap. Changing the total
/// in the commands but not the matrix list (or the reverse) would leave
/// shards that no leg runs, or legs that select nothing, with every leg green.
#[test]
fn every_matrix_shard_list_matches_the_total_its_commands_name() {
    let mut seen = 0;
    for file in ["release.yml", "rust-ci.yml", "nightly-sweep.yml"] {
        let doc = read_workflow(file);
        let jobs = doc["jobs"].as_object().expect("jobs");
        for (name, job) in jobs {
            let name = name.as_str();
            let Some(list) = job["strategy"]["matrix"]["shard"].as_array() else {
                continue;
            };
            seen += 1;
            let legs: Vec<u64> = list.iter().filter_map(|v| v.as_u64()).collect();
            let text = serde_json::to_string(job).expect("re-serialise");
            let mut totals: Vec<u64> = Vec::new();
            for (i, _) in text.match_indices("${{ matrix.shard }}/") {
                let rest = &text[i + "${{ matrix.shard }}/".len()..];
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(n) = digits.parse() {
                    totals.push(n);
                }
            }
            if let Some(t) = job["steps"]
                .as_array()
                .into_iter()
                .flatten()
                .find_map(|s| s["env"]["SWEEP_SHARD_TOTAL"].as_str())
            {
                totals.push(t.parse().expect("SWEEP_SHARD_TOTAL is a number"));
            }
            assert!(!totals.is_empty(), "{file} `{name}`: no shard total found");
            for n in &totals {
                assert_eq!(
                    legs,
                    (0..*n).collect::<Vec<u64>>(),
                    "{file} `{name}`: matrix.shard is {legs:?}, but its commands name a total of {n}"
                );
            }
        }
    }
    assert!(
        seen >= 2,
        "found {seen} matrix-sharded jobs; the parse is wrong"
    );
}

/// `ci-green`'s tier-budget lists match the job graph: SETUP_INDEPENDENT_JOBS
/// names exactly the Linux jobs that do not `needs: setup`, and MACOS_JOBS
/// names exactly the macOS jobs. A job missing from both lists is charged as
/// setup-dependent (setup + its time), and a stale name hides nothing but
/// misreports the tier; either way the budget the assertion prints is wrong.
#[test]
fn the_tier_budget_lists_match_the_job_graph() {
    let doc = read_workflow("rust-ci.yml");
    let jobs = doc["jobs"].as_object().expect("jobs");
    let env_list = |key: &str| -> std::collections::BTreeSet<String> {
        doc["jobs"]["ci-green"]["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(|s| s["env"][key].as_str())
            .unwrap_or_else(|| panic!("ci-green sets no {key}"))
            .split_whitespace()
            .map(str::to_string)
            .collect()
    };
    let independent = env_list("SETUP_INDEPENDENT_JOBS");
    let macos = env_list("MACOS_JOBS");
    let mut want_independent = std::collections::BTreeSet::new();
    let mut want_macos = std::collections::BTreeSet::new();
    for (name, job) in jobs {
        let name = name.as_str().to_string();
        // `plan` is the tier's root: every job needs it and the budget
        // ignores it (`IGNORE_JOBS`), as it ignores the fan-in.
        if name == "setup" || name == "ci-green" || name == "plan" {
            continue;
        }
        let runs_on = job["runs-on"].as_str().unwrap_or("");
        let needs_setup = match &job["needs"] {
            serde_json::Value::String(s) => s == "setup",
            serde_json::Value::Array(v) => v.iter().any(|x| x.as_str() == Some("setup")),
            _ => false,
        };
        if runs_on.starts_with("macos") {
            want_macos.insert(name);
        } else if !needs_setup {
            want_independent.insert(name);
        }
    }
    assert_eq!(independent, want_independent, "SETUP_INDEPENDENT_JOBS");
    assert_eq!(macos, want_macos, "MACOS_JOBS");
}

/// The exact `go-cache` job output every Go-restoring Linux job in rust-ci.yml
/// declares, which `ci-green` turns into COLD_JOBS.
const GO_CACHE_OUTPUT: &str = "${{ steps.go-cache.outputs.cache-hit == 'true' && 'warm' || format('cold:{0}', steps.go-cache.outputs.cache-primary-key) }}";

/// Every Linux job in rust-ci.yml that restores the `go-linux-` cache reports
/// whether that restore was an exact key hit, and `ci-green` hands the cold
/// ones to the tier budget with a pinned, measured cold ceiling.
///
/// # Why this exists
///
/// Only main saves a cache. A branch that bumped the Go toolchain (1.27.4 to
/// 1.27.5) restored the old entry by prefix, recompiled every Go package, and
/// `test-sky` took 1159 s against the 990 s warm ceiling (rust-ci run
/// 48829974710). Main could not warm the new key, because a merge needs
/// ci-green first, so every Go security bump deadlocked. A job missing from
/// this wiring would be held to the warm ceiling on a cold run (the deadlock
/// again); a job that claimed `cold` without a restore step would loosen a
/// warm budget. Both values are pinned here so a change to either is a
/// visible edit to this test, never silent drift.
#[test]
fn every_go_restoring_linux_job_reports_its_cache_state() {
    let doc = read_workflow("rust-ci.yml");
    assert_eq!(
        doc["env"]["T1_CEILING_SECONDS"].as_str(),
        Some("900"),
        "the warm T1 ceiling moved; it is the budget this gate exists to hold"
    );
    assert_eq!(
        doc["env"]["T1_COLD_CEILING_SECONDS"].as_str(),
        Some("1200"),
        "the cold ceiling moved; take it from a new measured cold run and cite its run id in rust-ci.yml"
    );
    let jobs = doc["jobs"].as_object().expect("jobs");
    let mut problems = Vec::new();
    let mut seen = 0;
    for (name, job) in jobs {
        let name = name.as_str();
        let restores: Vec<&serde_json::Value> = job["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|s| {
                s["uses"]
                    .as_str()
                    .is_some_and(|u| u.starts_with("actions/cache/restore@"))
                    && s["with"]["key"]
                        .as_str()
                        .is_some_and(|k| k.starts_with("go-linux-"))
            })
            .collect();
        let output = job["outputs"]["go-cache"].as_str();
        if restores.is_empty() {
            if output.is_some() {
                problems.push(format!(
                    "`{name}` reports `go-cache` but restores no go-linux cache"
                ));
            }
            continue;
        }
        seen += 1;
        if restores.len() != 1 || restores[0]["id"].as_str() != Some("go-cache") {
            problems.push(format!(
                "`{name}`: expected one go-linux restore step with `id: go-cache`"
            ));
        }
        if output != Some(GO_CACHE_OUTPUT) {
            problems.push(format!(
                "`{name}`: `outputs.go-cache` must be `{GO_CACHE_OUTPUT}`, found {output:?}"
            ));
        }
        let needs = doc["jobs"]["ci-green"]["needs"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|n| n.as_str() == Some(name));
        if !needs {
            problems.push(format!(
                "`{name}` is not in ci-green `needs`, so its output is unread"
            ));
        }
    }
    // 17 since the 18 sky test jobs became one 12-leg matrix job (`test-sky`)
    // running a nextest archive.
    assert!(
        seen >= 15,
        "found {seen} go-linux restoring jobs; the parse is wrong"
    );
    let step = doc["jobs"]["ci-green"]["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| s["name"].as_str() == Some("Assert the T1 tier budget"))
        .expect("ci-green has the T1 tier budget step");
    let run = step["run"].as_str().unwrap_or("");
    if step["env"]["NEEDS_JSON"].as_str() != Some("${{ toJSON(needs) }}") {
        problems.push("the tier budget step does not read NEEDS_JSON from `needs`".into());
    }
    for want in [
        "outputs[\"go-cache\"]",
        "export COLD_JOBS",
        "assert-tier-budget.sh",
    ] {
        if !run.contains(want) {
            problems.push(format!("the tier budget step does not contain `{want}`"));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// `scripts/ci/assert-tier-budget.sh` on synthetic payloads: a warm run over
/// the warm ceiling is red, a cold run under the cold ceiling is green and
/// says COLD, a cold run over the cold ceiling is red, a warm job is never
/// covered by another job being cold, and COLD_JOBS with no cold ceiling is
/// refused. The ceilings are read from rust-ci.yml, so this tests the numbers
/// the workflow actually uses.
#[test]
fn the_tier_budget_script_holds_warm_jobs_to_the_warm_ceiling() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let script = root.join("scripts/ci/assert-tier-budget.sh");
    let jq_ok = std::process::Command::new("jq")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    assert!(
        jq_ok,
        "jq is not installed; assert-tier-budget.sh needs it (install jq: `brew install jq` / `apt-get install jq`)"
    );
    let doc = read_workflow("rust-ci.yml");
    let env = |k: &str| {
        doc["env"][k]
            .as_str()
            .unwrap_or_else(|| panic!("rust-ci.yml env {k}"))
            .to_string()
    };
    let (warm, grace, cold) = (
        env("T1_CEILING_SECONDS"),
        env("T1_GRACE_PERCENT"),
        env("T1_COLD_CEILING_SECONDS"),
    );
    let warm_allowed: u64 =
        warm.parse::<u64>().unwrap() * (100 + grace.parse::<u64>().unwrap()) / 100;
    let cold_allowed: u64 =
        cold.parse::<u64>().unwrap() * (100 + grace.parse::<u64>().unwrap()) / 100;
    let dir = std::env::temp_dir().join(format!("sky-tier-budget-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let iso = |s: u64| {
        format!(
            "2026-01-01T{:02}:{:02}:{:02}Z",
            s / 3600,
            (s / 60) % 60,
            s % 60
        )
    };
    // (job, elapsed seconds); every job starts at 00:00:00.
    let run = |label: &str, jobs: &[(&str, u64)], cold_jobs: &str, cold_ceiling: Option<&str>| {
        let payload = serde_json::json!({
            "jobs": jobs.iter().map(|(n, s)| serde_json::json!({
                "name": n, "started_at": iso(0), "completed_at": iso(*s)
            })).collect::<Vec<_>>()
        });
        let path = dir.join(format!("{label}.json"));
        std::fs::write(&path, payload.to_string()).unwrap();
        let mut cmd = std::process::Command::new("bash");
        cmd.arg(&script)
            .arg(&path)
            .env("T1_CEILING_SECONDS", &warm)
            .env("T1_GRACE_PERCENT", &grace)
            .env("SETUP_INDEPENDENT_JOBS", "test-sky test-rest")
            .env("COLD_JOBS", cold_jobs)
            .env("CHECKOUT_MAX_SECONDS", env("CHECKOUT_MAX_SECONDS"))
            .env("CHECKOUT_WARN_SECONDS", env("CHECKOUT_WARN_SECONDS"))
            .env_remove("T1_COLD_CEILING_SECONDS")
            .env_remove("MACOS_JOBS");
        if let Some(c) = cold_ceiling {
            cmd.env("T1_COLD_CEILING_SECONDS", c);
        }
        let out = cmd.output().expect("run bash");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), text)
    };
    let cold_key = "test-sky\tgo-linux-abc-1.27.5";

    let (ok, text) = run(
        "warm-under",
        &[("setup", 20), ("test-sky", warm_allowed - 20)],
        "",
        Some(&cold),
    );
    assert!(ok, "warm run under the warm ceiling must pass:\n{text}");
    assert!(
        !text.contains("COLD"),
        "a warm run must not report COLD:\n{text}"
    );

    let (ok, text) = run(
        "warm-over",
        &[("setup", 20), ("test-sky", warm_allowed + 1)],
        "",
        Some(&cold),
    );
    assert!(
        !ok && text.contains("T1 TIER BUDGET EXCEEDED"),
        "warm run over the warm ceiling must fail:\n{text}"
    );

    let (ok, text) = run(
        "cold-under",
        &[("setup", 20), ("test-sky", cold_allowed - 1)],
        cold_key,
        Some(&cold),
    );
    assert!(ok, "cold run under the cold ceiling must pass:\n{text}");
    assert!(
        text.contains("COLD: Go cache key go-linux-abc-1.27.5 not on main"),
        "a cold run must name its key:\n{text}"
    );

    let (ok, text) = run(
        "cold-over",
        &[("setup", 20), ("test-sky", cold_allowed + 1)],
        cold_key,
        Some(&cold),
    );
    assert!(
        !ok && text.contains("T1 COLD TIER BUDGET EXCEEDED"),
        "cold run over the cold ceiling must fail:\n{text}"
    );

    let (ok, text) = run(
        "warm-over-beside-cold",
        &[
            ("setup", 20),
            ("test-sky", cold_allowed - 1),
            ("test-rest", warm_allowed + 1),
        ],
        cold_key,
        Some(&cold),
    );
    assert!(
        !ok && text.contains("T1 TIER BUDGET EXCEEDED: "),
        "a warm job over the warm ceiling must fail even when another job is cold:\n{text}"
    );

    let (ok, text) = run(
        "cold-no-ceiling",
        &[("setup", 20), ("test-sky", 100)],
        cold_key,
        None,
    );
    assert!(
        !ok && text.contains("T1_COLD_CEILING_SECONDS is not set"),
        "COLD_JOBS without a cold ceiling must be refused:\n{text}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// #523: a job's `actions/checkout` step is a fetch from GitHub's git
/// service, not work this repository controls, so the tier budget measures a
/// job from the end of its checkout. A 406 s fetch stall (rust-ci run
/// 52306583132, `repro-2`) failed a commit whose own work was inside the
/// ceiling. The stall is still named in a `::warning::`, and a job whose own
/// work is over the ceiling is still red.
#[test]
fn the_tier_budget_does_not_charge_a_checkout_stall() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let script = root.join("scripts/ci/assert-tier-budget.sh");
    let doc = read_workflow("rust-ci.yml");
    let warm: u64 = doc["env"]["T1_CEILING_SECONDS"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let grace: u64 = doc["env"]["T1_GRACE_PERCENT"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let allowed = warm * (100 + grace) / 100;
    // The bound the workflow sets. Passed explicitly: CI exports the
    // workflow env into this test's own environment.
    let cmax: u64 = doc["env"]["CHECKOUT_MAX_SECONDS"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let dir = std::env::temp_dir().join(format!("sky-tier-checkout-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let iso = |s: u64| {
        format!(
            "2026-01-01T{:02}:{:02}:{:02}Z",
            s / 3600,
            (s / 60) % 60,
            s % 60
        )
    };
    let step = |name: &str, from: u64, to: u64| serde_json::json!({ "name": name, "started_at": iso(from), "completed_at": iso(to) });
    let checkout = "Run actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1";
    // repro-2: a 406 s checkout, then `own` seconds of the job's own steps.
    let run = |label: &str, own: u64| {
        let total = 1 + 406 + own;
        let payload = serde_json::json!({ "jobs": [
            { "name": "setup", "started_at": iso(0), "completed_at": iso(20),
              "steps": [ step("Set up job", 0, 1), step(checkout, 1, 5), step("build", 5, 20) ] },
            { "name": "repro-2", "started_at": iso(0), "completed_at": iso(total),
              "steps": [ step("Set up job", 0, 1), step(checkout, 1, 407), step("gate", 407, total),
                         step(&format!("Post {checkout}"), total, total) ] }
        ]});
        let path = dir.join(format!("{label}.json"));
        std::fs::write(&path, payload.to_string()).unwrap();
        let out = std::process::Command::new("bash")
            .arg(&script)
            .arg(&path)
            .env("T1_CEILING_SECONDS", warm.to_string())
            .env("T1_GRACE_PERCENT", grace.to_string())
            .env("SETUP_INDEPENDENT_JOBS", "repro-2")
            .env("COLD_JOBS", "")
            .env("CHECKOUT_MAX_SECONDS", cmax.to_string())
            .env("CHECKOUT_WARN_SECONDS", "60")
            .env_remove("T1_COLD_CEILING_SECONDS")
            .env_remove("MACOS_JOBS")
            .output()
            .expect("run bash");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), text)
    };
    // The job's own work, plus the stall time past the bound, fits; with the
    // whole stall the job's elapsed does not.
    let own = allowed - 10 - 406u64.saturating_sub(cmax);
    assert!(
        1 + 406 + own > allowed,
        "the fixture must exceed the ceiling with the stall"
    );
    let (ok, text) = run("stall", own);
    assert!(
        ok,
        "a checkout stall must not fail the tier budget:\n{text}"
    );
    assert!(
        text.contains("::warning::") && text.contains("checkout") && text.contains("406s"),
        "a slow checkout must be named in a warning:\n{text}"
    );
    let (ok, text) = run("own-over", allowed + 1);
    assert!(
        !ok && text.contains("T1 TIER BUDGET EXCEEDED"),
        "a job whose own work is over the ceiling must still fail:\n{text}"
    );
    // Past CHECKOUT_MAX_SECONDS the checkout is charged again: with a 406 s
    // checkout and a 200 s bound, 206 s is charged, which takes `own` over
    // the ceiling.
    let out = {
        let total = 1 + 406 + own;
        let payload = serde_json::json!({ "jobs": [
            { "name": "setup", "started_at": iso(0), "completed_at": iso(20) },
            { "name": "repro-2", "started_at": iso(0), "completed_at": iso(total),
              "steps": [ step(checkout, 1, 407), step("gate", 407, total) ] }
        ]});
        let path = dir.join("bounded.json");
        std::fs::write(&path, payload.to_string()).unwrap();
        std::process::Command::new("bash")
            .arg(&script)
            .arg(&path)
            .env("T1_CEILING_SECONDS", warm.to_string())
            .env("T1_GRACE_PERCENT", grace.to_string())
            .env("SETUP_INDEPENDENT_JOBS", "repro-2")
            .env("COLD_JOBS", "")
            .env("CHECKOUT_MAX_SECONDS", "200")
            .env("CHECKOUT_WARN_SECONDS", "60")
            .env_remove("T1_COLD_CEILING_SECONDS")
            .env_remove("MACOS_JOBS")
            .output()
            .expect("run bash")
    };
    assert!(
        !out.status.success(),
        "checkout time past CHECKOUT_MAX_SECONDS must be charged:\n{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// #523 review: the checkout bounds have no default. A workflow that does not
/// set `CHECKOUT_MAX_SECONDS` (or `CHECKOUT_WARN_SECONDS`) once ran on a
/// silent 600 s, twice the 300 s rust-ci.yml chose. A missing, empty or
/// non-numeric bound must fail loudly and name the variable.
#[test]
fn the_tier_budget_refuses_a_missing_checkout_bound() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let script = root.join("scripts/ci/assert-tier-budget.sh");
    let dir = std::env::temp_dir().join(format!("sky-tier-bound-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("jobs.json");
    let payload = serde_json::json!({ "jobs": [
        { "name": "setup", "started_at": "2026-01-01T00:00:00Z", "completed_at": "2026-01-01T00:00:20Z" },
        { "name": "test-sky", "started_at": "2026-01-01T00:00:00Z", "completed_at": "2026-01-01T00:01:40Z" }
    ]});
    std::fs::write(&path, payload.to_string()).unwrap();
    let run = |max: Option<&str>, warn: Option<&str>| {
        let mut cmd = std::process::Command::new("bash");
        cmd.arg(&script)
            .arg(&path)
            .env("T1_CEILING_SECONDS", "900")
            .env("T1_GRACE_PERCENT", "10")
            .env("SETUP_INDEPENDENT_JOBS", "test-sky")
            .env("COLD_JOBS", "")
            .env_remove("CHECKOUT_MAX_SECONDS")
            .env_remove("CHECKOUT_WARN_SECONDS")
            .env_remove("T1_COLD_CEILING_SECONDS")
            .env_remove("MACOS_JOBS");
        if let Some(v) = max {
            cmd.env("CHECKOUT_MAX_SECONDS", v);
        }
        if let Some(v) = warn {
            cmd.env("CHECKOUT_WARN_SECONDS", v);
        }
        let out = cmd.output().expect("run bash");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), text)
    };
    let (ok, text) = run(Some("300"), Some("60"));
    assert!(ok, "a run with both bounds set must pass:\n{text}");
    for (label, max, warn, key) in [
        ("no max", None, Some("60"), "CHECKOUT_MAX_SECONDS"),
        ("empty max", Some(""), Some("60"), "CHECKOUT_MAX_SECONDS"),
        ("no warn", Some("300"), None, "CHECKOUT_WARN_SECONDS"),
    ] {
        let (ok, text) = run(max, warn);
        assert!(
            !ok && text.contains(&format!("{key} is not set")),
            "{label}: a missing bound must fail and name {key}:\n{text}"
        );
    }
    let (ok, text) = run(Some("5m"), Some("60"));
    assert!(
        !ok && text.contains("CHECKOUT_MAX_SECONDS must be a whole number"),
        "a non-numeric bound must be refused:\n{text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// #523: the tier budget leaves out the time of a step whose REST name is
/// `Run actions/checkout@...`. Only this repository's own pinned, unnamed
/// checkout may have that name: a step NAMED like it would hide real work,
/// and a checkout of another repository or with LFS is not the shallow
/// fetch the exclusion is for.
#[test]
fn only_the_plain_checkout_is_left_out_of_the_tier_budget() {
    let doc = read_workflow("rust-ci.yml");
    let mut problems = Vec::new();
    // The bounds of the left-out time are pinned: raising one loosens the
    // budget, which is the drift the tier gate exists to stop.
    for (key, want) in [
        ("CHECKOUT_MAX_SECONDS", "300"),
        ("CHECKOUT_WARN_SECONDS", "60"),
    ] {
        if doc["env"][key].as_str() != Some(want) {
            problems.push(format!(
                "rust-ci.yml env {key} is {:?}, pinned to {want}; change it only from measured runs",
                doc["env"][key]
            ));
        }
    }
    for (job, s) in all_steps(&doc) {
        if let Some(name) = s["name"].as_str() {
            if name.trim_start().starts_with("Run actions/checkout") {
                problems.push(format!(
                    "`{job}`: a step named `{name}` would not be charged"
                ));
            }
        }
        if s["uses"]
            .as_str()
            .is_some_and(|u| u.starts_with("actions/checkout@"))
        {
            if s["name"].as_str().is_some() {
                problems.push(format!("`{job}`: a checkout step with a `name:`"));
            }
            for key in ["repository", "lfs"] {
                if !s["with"][key].is_null() {
                    problems.push(format!("`{job}`: a checkout with `{key}:`"));
                }
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// What breaks the "pin every action to a commit" rule in one parsed file.
fn unpinned_actions(file: &str, doc: &serde_json::Value) -> Vec<String> {
    let pinned = |uses: &str| {
        uses.starts_with("./")
            || uses.starts_with("docker://")
            || uses.rsplit_once('@').is_some_and(|(_, r)| {
                r.len() == 40
                    && r.bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            })
    };
    let mut problems = Vec::new();
    let mut check = |at: String, uses: &str| {
        if !pinned(uses) {
            problems.push(format!(
                "{at}: `{uses}` is not pinned to a commit SHA; write `owner/repo@<40-hex sha> # <tag>`"
            ));
        }
    };
    if let Some(jobs) = doc.get("jobs").and_then(|j| j.as_object()) {
        for (k, job) in jobs {
            if let Some(u) = job["uses"].as_str() {
                check(format!("{file} `{}`", k.as_str()), u);
            }
        }
    }
    for (job, s) in all_steps(doc) {
        if let Some(u) = s["uses"].as_str() {
            check(format!("{file} `{job}`"), u);
        }
    }
    problems
}

/// Every action a workflow or composite action uses is pinned to a commit SHA.
///
/// # Why this exists
///
/// A tag such as `@v4` or a branch such as `@stable` can be moved by whoever
/// controls the action's repository. The release jobs run actions next to
/// `DOCKERHUB_TOKEN` and a `contents: write` token, so a moved tag on a
/// compromised action reads those secrets (this happened to
/// `tj-actions/changed-files` in March 2025). A commit SHA cannot be moved.
/// Dependabot (`.github/dependabot.yml`) proposes each update as a reviewed PR.
///
/// Parsed, not grepped: a comment cannot vouch for a step.
#[test]
fn every_action_is_pinned_to_a_commit_sha() {
    let mut problems = Vec::new();
    for path in workflows_and_actions() {
        let text = std::fs::read_to_string(&path).expect("read");
        let doc: serde_json::Value = yaml::parse(&text).expect("parses");
        problems.extend(unpinned_actions(&path.display().to_string(), &doc));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The check above goes red on each unpinned shape and passes a pinned one.
#[test]
fn the_pin_check_catches_a_tag_or_branch_ref() {
    let cases = [
        (
            "tag",
            "jobs:\n  a:\n    steps:\n      - uses: actions/checkout@v7\n",
        ),
        (
            "branch",
            "jobs:\n  a:\n    steps:\n      - uses: dtolnay/rust-toolchain@stable\n",
        ),
        (
            "short sha",
            "jobs:\n  a:\n    steps:\n      - uses: actions/checkout@3d3c42e\n",
        ),
        (
            "subpath tag",
            "jobs:\n  a:\n    steps:\n      - uses: actions/cache/restore@v6\n",
        ),
        (
            "reusable workflow",
            "jobs:\n  a:\n    uses: org/repo/.github/workflows/x.yml@main\n",
        ),
        (
            "composite",
            "runs:\n  using: composite\n  steps:\n    - uses: actions/setup-node@v7\n",
        ),
    ];
    for (what, yaml) in cases {
        let doc: serde_json::Value = yaml::parse(yaml).expect(what);
        assert!(
            !unpinned_actions("t.yml", &doc).is_empty(),
            "the check missed: {what}"
        );
    }
    let ok = "jobs:\n  a:\n    steps:\n      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1\n      - uses: ./.github/actions/gate-setup\n      - uses: docker://alpine:3\n";
    let doc: serde_json::Value = yaml::parse(ok).unwrap();
    assert_eq!(unpinned_actions("t.yml", &doc), Vec::<String>::new());
}

/// The `NAME="value"` assignments of a shell script, in order.
fn shell_pins(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            let ok = !k.is_empty()
                && k.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
            let v = v.strip_prefix('"')?.strip_suffix('"')?;
            ok.then(|| (k.to_string(), v.to_string()))
        })
        .collect()
}

/// What is wrong with the trainer bundle workflow and the sources it pins.
fn trainer_bundle_problems(
    doc: &serde_json::Value,
    script: &str,
    build_sh: &str,
    cmake: &str,
    pins_go: &str,
) -> Vec<String> {
    let mut p = Vec::new();
    // The two platforms, each on its runner: linux on ubuntu-22.04 (the glibc
    // floor 2.35), darwin on an arm64 macOS runner.
    let build = &doc["jobs"]["build"];
    let legs: Vec<(String, String)> = build["strategy"]["matrix"]["include"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| {
            (
                m["platform"].as_str().unwrap_or("").to_string(),
                m["os"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    if !legs.contains(&("linux-x64".into(), "ubuntu-22.04".into())) {
        p.push(format!(
            "build: no linux-x64 leg on ubuntu-22.04 ({legs:?})"
        ));
    }
    if !legs
        .iter()
        .any(|(pl, os)| pl == "darwin-arm64" && os.starts_with("macos-") && !os.contains("intel"))
    {
        p.push(format!(
            "build: no darwin-arm64 leg on an arm64 macOS runner ({legs:?})"
        ));
    }
    // In each leg: the bundle is built, then the unpacked archive passes
    // test-trainer.sh, then it is uploaded. The test step has no `if`, so the
    // linux leg runs it.
    let steps: Vec<&serde_json::Value> = build["steps"].as_array().into_iter().flatten().collect();
    let run = |s: &serde_json::Value| s["run"].as_str().unwrap_or("").to_string();
    let at = |f: &dyn Fn(&serde_json::Value) -> bool| steps.iter().position(|s| f(s));
    let built = at(&|s| run(s).contains("build-trainer-bundle.sh"));
    let tested = at(&|s| run(s).contains("test-trainer.sh --trainer"));
    let uploaded = at(&|s| {
        s["uses"]
            .as_str()
            .unwrap_or("")
            .starts_with("actions/upload-artifact@")
    });
    match (built, tested, uploaded) {
        (Some(b), Some(t), Some(u)) if b < t && t < u => {
            let s = steps[t];
            if !s["if"].is_null() {
                p.push("build: the test-trainer.sh step is conditional; every leg must run it".into());
            }
            let r = run(s);
            for need in ["shasum -a 256 -c", "tar -xzf", "--device cpu"] {
                if !r.contains(need) {
                    p.push(format!("build: the test step does not run `{need}` (the archive is what is tested)"));
                }
            }
        }
        other => p.push(format!(
            "build: the steps are not build, then test-trainer.sh on the unpacked archive, then upload ({other:?})"
        )),
    }
    // Reproducible: the archive is packed by pack-bundle.sh at the commit's
    // time (SOURCE_DATE_EPOCH, the SBOM's creation time too), and each leg
    // packs the unpacked bundle again and compares the bytes before upload.
    let repacked = at(&|s| {
        let r = run(s);
        r.contains("pack-bundle.sh") && r.contains("[ \"$one\" = \"$two\" ]")
    });
    match (repacked, uploaded) {
        (Some(r), Some(u)) if r < u && steps[r]["if"].is_null() => {}
        other => p.push(format!(
            "build: no unconditional step packs the bundle again and compares the bytes before the upload ({other:?})"
        )),
    }
    for need in [
        "\"$HERE/pack-bundle.sh\" \"$BUNDLE\" \"$ARCHIVE\" \"$SOURCE_DATE_EPOCH\"",
        "export SOURCE_DATE_EPOCH",
        "gmtime($ARGV[0]))' \"$SOURCE_DATE_EPOCH\")\"",
    ] {
        if !script.contains(need) {
            p.push(format!(
                "script: no `{need}` (the archive and the SBOM take the commit's time)"
            ));
        }
    }
    // Publishing: after every leg, from a tag named by the pin, the two
    // platforms only (never the JIT measurement), with SHA256SUMS.
    let publish = &doc["jobs"]["publish"];
    let needs: Vec<String> = match &publish["needs"] {
        serde_json::Value::String(s) => vec![s.clone()],
        v => v
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect(),
    };
    if needs != ["build"] {
        p.push(format!("publish: needs {needs:?}, want [build]"));
    }
    // A branch push builds and tests only: publish runs on the tag, or on a
    // dispatch that sets publish. The condition is exactly this one, so no
    // extra clause can let a branch push through.
    let cond: String = publish["if"]
        .as_str()
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let want =
        "(github.event_name == 'push' && startsWith(github.ref, 'refs/tags/sky-trainer-v')) \
                || (github.event_name == 'workflow_dispatch' && inputs.publish)";
    if cond != want {
        p.push(format!(
            "publish: runs when `{cond}`; want `{want}`, so a branch push never publishes"
        ));
    }
    let seq = |v: &serde_json::Value| -> Vec<String> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect()
    };
    let push = &doc["on"]["push"];
    if seq(&push["tags"]) != ["sky-trainer-v*"] {
        p.push(format!(
            "on.push.tags is {:?}, want [sky-trainer-v*]",
            seq(&push["tags"])
        ));
    }
    // A branch push runs only when the trainer changes: the filter covers the
    // workflow, the trainer sources and the pins, and nothing else widens it.
    let paths = seq(&push["paths"]);
    for need in [
        ".github/workflows/ai-trainer-bundles.yml",
        "scripts/ai/trainer/**",
        "runtime-go/rt/ai_pins.go",
    ] {
        if !paths.iter().any(|x| x == need) {
            p.push(format!("on.push.paths {paths:?} does not include {need}"));
        }
    }
    if !push["branches"].is_null() && paths.is_empty() {
        p.push("on.push.branches has no paths filter".into());
    }
    let publish_runs: String = publish["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| run(s))
        .collect::<Vec<_>>()
        .join("\n");
    for need in [
        "aiTrainerVersion",
        "for p in darwin-arm64 linux-x64",
        "SHA256SUMS",
        "gh release create",
    ] {
        if !publish_runs.contains(need) {
            p.push(format!("publish: no `{need}`"));
        }
    }
    if !pins_go.contains("releases/download/sky-trainer-v\" + aiTrainerVersion") {
        p.push("ai_pins.go: aiTrainerReleaseURL does not download from sky-trainer-v<aiTrainerVersion>".into());
    }
    // The sources: each pinned by URL and a full SHA-256, MLX and mlx-c at
    // the versions build.sh and CMakeLists.txt build, OpenBLAS static.
    let sp = shell_pins(script);
    let get = |k: &str| sp.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    for dep in ["MLX", "MLXC", "JSON", "FMT", "METALCPP", "OPENBLAS"] {
        match get(&format!("{dep}_SHA256")) {
            Some(s)
                if s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) => {}
            other => p.push(format!("script: {dep}_SHA256 is {other:?}, not a SHA-256")),
        }
        if !get(&format!("{dep}_URL")).is_some_and(|u| u.starts_with("https://")) {
            p.push(format!("script: {dep}_URL is not an https URL"));
        }
    }
    let bp = shell_pins(build_sh);
    let bget = |k: &str| bp.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let (mlx, mlxc) = (get("MLX_PIN"), get("MLXC_PIN"));
    if mlx.is_none() || mlx != bget("MLX_PIN") {
        p.push(format!(
            "MLX_PIN: script {mlx:?}, build.sh {:?}",
            bget("MLX_PIN")
        ));
    }
    if mlxc.is_none() || mlxc != bget("MLXC_PIN") {
        p.push(format!(
            "MLXC_PIN: script {mlxc:?}, build.sh {:?}",
            bget("MLXC_PIN")
        ));
    }
    if let Some(v) = &mlx {
        if !cmake.contains(&format!("set(SKY_MLX_PIN \"{v}\")")) {
            p.push(format!("CMakeLists.txt does not pin MLX {v}"));
        }
        if !get("MLX_URL").is_some_and(|u| u.ends_with(&format!("/v{v}.tar.gz"))) {
            p.push(format!("MLX_URL is not the v{v} source"));
        }
    }
    match (get("MLXC_COMMIT"), &mlxc) {
        (Some(c), Some(pin)) if c.len() == 40 && c.starts_with(pin.as_str()) => {
            if !get("MLXC_URL").is_some_and(|u| u.contains(&c)) {
                p.push("MLXC_URL is not the MLXC_COMMIT source".into());
            }
        }
        other => p.push(format!(
            "MLXC_COMMIT is not the full commit of MLXC_PIN ({other:?})"
        )),
    }
    // Linux links OpenBLAS statically, and MLX's own downloads are pointed at
    // the checked sources.
    for need in [
        "NO_SHARED=1",
        "-DBLA_STATIC=ON",
        "-DFETCHCONTENT_FULLY_DISCONNECTED=ON",
    ] {
        if !script.contains(need) {
            p.push(format!("script: no `{need}`"));
        }
    }
    p
}

struct TrainerBundleInputs {
    debs: String,
    doc: serde_json::Value,
    script: String,
    build_sh: String,
    cmake: String,
    pins: String,
}

fn trainer_bundle_inputs() -> TrainerBundleInputs {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let read =
        |p: &str| std::fs::read_to_string(root.join(p)).unwrap_or_else(|e| panic!("read {p}: {e}"));
    TrainerBundleInputs {
        debs: read("scripts/ai/trainer/gcc13-debs.txt"),
        doc: read_workflow("ai-trainer-bundles.yml"),
        script: read("scripts/ai/trainer/build-trainer-bundle.sh"),
        build_sh: read("scripts/ai/trainer/build.sh"),
        cmake: read("scripts/ai/trainer/CMakeLists.txt"),
        pins: read("runtime-go/rt/ai_pins.go"),
    }
}

/// The trainer bundles are built in CI only, from sources pinned by SHA-256,
/// and published only after the unpacked linux and darwin archives pass the
/// trainer's contract (test-trainer.sh on the tiny model).
///
/// # Why this exists
///
/// `sky ai provision --train mlx` installs whatever the `sky-trainer-v<version>`
/// release holds, checked only against the digest pinned in ai_pins.go. So
/// the release is the last point where a broken bundle (a host BLAS left
/// linked, a source that drifted from build.sh's pin, a step reordered so the
/// test runs after the upload) can be stopped. Parsed, not grepped.
#[test]
fn the_trainer_bundles_are_pinned_tested_and_published_from_the_pin() {
    let i = trainer_bundle_inputs();
    let problems = trainer_bundle_problems(&i.doc, &i.script, &i.build_sh, &i.cmake, &i.pins);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The check above goes red on each broken shape.
#[test]
fn the_trainer_bundle_check_catches_each_broken_shape() {
    let i = trainer_bundle_inputs();
    let check = |doc: &serde_json::Value, script: &str, build_sh: &str| {
        trainer_bundle_problems(doc, script, build_sh, &i.cmake, &i.pins)
    };
    assert!(check(&i.doc, &i.script, &i.build_sh).is_empty());
    let test_step = |doc: &serde_json::Value| {
        doc["jobs"]["build"]["steps"]
            .as_array()
            .unwrap()
            .iter()
            .position(|s| {
                s["run"]
                    .as_str()
                    .unwrap_or("")
                    .contains("test-trainer.sh --trainer")
            })
            .expect("a test step")
    };
    // The test step is removed.
    let mut d = i.doc.clone();
    let t = test_step(&d);
    d["jobs"]["build"]["steps"]
        .as_array_mut()
        .unwrap()
        .remove(t);
    assert!(
        !check(&d, &i.script, &i.build_sh).is_empty(),
        "missed: no test step"
    );
    // The test step runs after the upload.
    let mut d = i.doc.clone();
    let t = test_step(&d);
    let steps = d["jobs"]["build"]["steps"].as_array_mut().unwrap();
    let s = steps.remove(t);
    steps.push(s);
    assert!(
        !check(&d, &i.script, &i.build_sh).is_empty(),
        "missed: test after upload"
    );
    // The test step is skipped on linux.
    let mut d = i.doc.clone();
    let t = test_step(&d);
    d["jobs"]["build"]["steps"][t]["if"] = "matrix.platform == 'darwin-arm64'".into();
    assert!(
        !check(&d, &i.script, &i.build_sh).is_empty(),
        "missed: test skipped on linux"
    );
    // The linux leg moves off ubuntu-22.04.
    let mut d = i.doc.clone();
    for m in d["jobs"]["build"]["strategy"]["matrix"]["include"]
        .as_array_mut()
        .unwrap()
    {
        if m["platform"] == "linux-x64" {
            m["os"] = "ubuntu-24.04".into();
        }
    }
    assert!(
        !check(&d, &i.script, &i.build_sh).is_empty(),
        "missed: linux off 22.04"
    );
    // Publishing waits on nothing, or also takes the JIT measurement.
    let mut d = i.doc.clone();
    d["jobs"]["publish"]["needs"] =
        serde_json::Value::Array(vec!["build".into(), "measure-metal-jit".into()]);
    assert!(
        !check(&d, &i.script, &i.build_sh).is_empty(),
        "missed: publish needs the JIT build"
    );
    // The reproducibility check is removed.
    let mut d = i.doc.clone();
    let r = d["jobs"]["build"]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .position(|s| s["run"].as_str().unwrap_or("").contains("pack-bundle.sh"))
        .expect("a repack step");
    d["jobs"]["build"]["steps"]
        .as_array_mut()
        .unwrap()
        .remove(r);
    assert!(
        !check(&d, &i.script, &i.build_sh).is_empty(),
        "missed: no repack check"
    );
    // The SBOM takes the wall clock again.
    let clock = i.script.replace(
        "gmtime($ARGV[0]))' \"$SOURCE_DATE_EPOCH\")\"",
        "gmtime(time))')\"",
    );
    assert_ne!(clock, i.script, "the mutation applies");
    assert!(
        !check(&i.doc, &clock, &i.build_sh).is_empty(),
        "missed: a wall-clock SBOM time"
    );
    // A branch push reaches publish.
    for cond in [
        "always()",
        "startsWith(github.ref, 'refs/tags/sky-trainer-v') || inputs.publish || github.event_name == 'push'",
        "(github.event_name == 'push' && startsWith(github.ref, 'refs/tags/sky-trainer-v')) || (github.event_name == 'workflow_dispatch' && inputs.publish) || startsWith(github.ref, 'refs/heads/')",
    ] {
        let mut d = i.doc.clone();
        d["jobs"]["publish"]["if"] = cond.into();
        assert!(!check(&d, &i.script, &i.build_sh).is_empty(), "missed: publish on `{cond}`");
    }
    // The paths filter drops the trainer sources, or the pins.
    for gone in ["scripts/ai/trainer/**", "runtime-go/rt/ai_pins.go"] {
        let mut d = i.doc.clone();
        let paths = d["on"]["push"]["paths"].as_array_mut().unwrap();
        paths.retain(|x| x.as_str() != Some(gone));
        assert!(
            !check(&d, &i.script, &i.build_sh).is_empty(),
            "missed: paths without {gone}"
        );
    }
    // A source pin is cut short, or build.sh moves to another MLX.
    let short = i.script.replacen("MLX_SHA256=\"0", "MLX_SHA256=\"", 1);
    assert_ne!(short, i.script, "the mutation applies");
    assert!(
        !check(&i.doc, &short, &i.build_sh).is_empty(),
        "missed: a short digest"
    );
    let moved = i
        .build_sh
        .replacen("MLX_PIN=\"0.32.4\"", "MLX_PIN=\"0.33.0\"", 1);
    assert_ne!(moved, i.build_sh, "the mutation applies");
    assert!(
        !check(&i.doc, &i.script, &moved).is_empty(),
        "missed: build.sh on another MLX"
    );
    let dynamic = i.script.replace("-DBLA_STATIC=ON", "-DBLA_STATIC=OFF");
    assert!(
        !check(&i.doc, &dynamic, &i.build_sh).is_empty(),
        "missed: a dynamic BLAS"
    );
}

/// The published darwin bundle compiles its Metal kernels ahead of time
/// (MLX_METAL_JIT=OFF), and docs/ai/train.md records the measurement and the
/// reason. The JIT build exists only as the unpublished measurement leg.
///
/// # Why this exists
///
/// The choice was measured (run 40333010053): the JIT archive is 6.2 MB
/// against 43.6 MB, and its first launch on a Mac GPU took 8.9 s against
/// 4.2 s. A later edit that flips the flag, or publishes the JIT archive,
/// changes what every user downloads and how long their first step takes; it
/// must change the recorded decision with it.
#[test]
fn the_published_darwin_bundle_is_ahead_of_time_metal() {
    let i = trainer_bundle_inputs();
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let doc = std::fs::read_to_string(root.join("docs/ai/train.md")).expect("train.md");
    let mut p = Vec::new();
    if !i
        .script
        .contains("else MLX_FLAGS+=(-DMLX_METAL_JIT=OFF); fi")
    {
        p.push(
            "build-trainer-bundle.sh: the default darwin build is not MLX_METAL_JIT=OFF"
                .to_string(),
        );
    }
    let steps = i.doc["jobs"]["build"]["steps"].as_array().expect("steps");
    for s in steps {
        if s["run"].as_str().unwrap_or("").contains("--metal-jit") {
            p.push("the build job (the published legs) passes --metal-jit".into());
        }
    }
    let section = doc
        .split("### Metal kernels: ahead of time")
        .nth(1)
        .map(|s| s.split("\n#").next().unwrap_or(""))
        .unwrap_or("");
    for need in ["MLX_METAL_JIT", "6.2 MB", "43.6 MB", "8.9 s", "4.2 s"] {
        if !section.contains(need) {
            p.push(format!("docs/ai/train.md: the \"Metal kernels: ahead of time\" section does not record `{need}`"));
        }
    }
    assert!(p.is_empty(), "{}", p.join("\n"));
}

/// What is wrong with the pinned linux toolchain: every package of
/// gcc13-debs.txt at an exact version, the workflow installing exactly that
/// list, and the bundle script refusing a toolchain that differs.
fn gcc_pin_problems(debs: &str, doc: &serde_json::Value, script: &str) -> Vec<String> {
    let mut p = Vec::new();
    let pins: Vec<(&str, &str)> = debs
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.split_once('=').unwrap_or((l, "")))
        .collect();
    for (name, version) in &pins {
        let exact = !version.is_empty()
            && version.bytes().next().is_some_and(|b| b.is_ascii_digit())
            && !version.contains('*');
        if !exact {
            p.push(format!(
                "gcc13-debs.txt: {name} has no exact version ({version:?})"
            ));
        }
    }
    for need in [
        "gcc-13",
        "g++-13",
        "libstdc++-13-dev",
        "libstdc++6",
        "libgcc-s1",
    ] {
        if !pins.iter().any(|(n, _)| *n == need) {
            p.push(format!("gcc13-debs.txt does not pin {need}"));
        }
    }
    let runs: Vec<String> = doc["jobs"]["build"]["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["run"].as_str().map(str::to_string))
        .collect();
    let installs: Vec<&String> = runs
        .iter()
        .filter(|r| r.contains("apt-get install"))
        .collect();
    if !installs
        .iter()
        .any(|r| r.contains("scripts/ai/trainer/gcc13-debs.txt"))
    {
        p.push("the build job does not install the toolchain from gcc13-debs.txt".into());
    }
    for r in &installs {
        for line in r.lines().filter(|l| l.contains("apt-get install")) {
            if line
                .split_whitespace()
                .any(|w| w.starts_with("gcc-") || w.starts_with("g++-"))
            {
                p.push(format!(
                    "the build job installs an unpinned compiler: `{}`",
                    line.trim()
                ));
            }
        }
    }
    for need in [
        "done < \"$HERE/gcc13-debs.txt\"",
        "dpkg-query -W -f='${Version}' \"$pkgname\"",
        "STDCXX_PKG=\"$(runtime_version libstdc++.so.6)\"",
    ] {
        if !script.contains(need) {
            p.push(format!("build-trainer-bundle.sh: no `{need}` (the toolchain check, or the SBOM's runtime version)"));
        }
    }
    p
}

/// The linux bundle's compiler is pinned package by package, and the build
/// fails when an installed version differs.
///
/// # Why this exists
///
/// The PPA that provides GCC 13 on ubuntu-22.04 also replaces libstdc++6 and
/// libgcc-s1 with its newest runtime (a GCC 16 snapshot in run 40339193271),
/// and the bundle ships those two libraries. An unpinned install would change
/// what every linux user runs, with no change in this tree.
#[test]
fn the_linux_trainer_toolchain_is_pinned_and_checked() {
    let i = trainer_bundle_inputs();
    let p = gcc_pin_problems(&i.debs, &i.doc, &i.script);
    assert!(p.is_empty(), "{}", p.join("\n"));
    // Each broken shape goes red.
    let floating = i.debs.replace("g++-13=13.4.0-6ubuntu1~22~ppa2", "g++-13");
    assert_ne!(floating, i.debs, "the mutation applies");
    assert!(
        !gcc_pin_problems(&floating, &i.doc, &i.script).is_empty(),
        "missed: an unversioned pin"
    );
    let unpinned = i.debs.replace("libstdc++6=", "# libstdc++6=");
    assert!(
        !gcc_pin_problems(&unpinned, &i.doc, &i.script).is_empty(),
        "missed: libstdc++6 unpinned"
    );
    let unchecked = i
        .script
        .replace("done < \"$HERE/gcc13-debs.txt\"", "done < /dev/null");
    assert!(
        !gcc_pin_problems(&i.debs, &i.doc, &unchecked).is_empty(),
        "missed: no version check"
    );
    let mut d = i.doc.clone();
    for s in d["jobs"]["build"]["steps"].as_array_mut().unwrap() {
        if let Some(r) = s["run"].as_str() {
            if r.contains("gcc13-debs.txt") {
                s["run"] = r.replace("grep -Ev '^(#|$)' scripts/ai/trainer/gcc13-debs.txt | xargs sudo apt-get install -y --allow-downgrades ninja-build", "sudo apt-get install -y ninja-build gcc-13 g++-13").into();
            }
        }
    }
    assert!(
        !gcc_pin_problems(&i.debs, &d, &i.script).is_empty(),
        "missed: an unpinned install"
    );
}

/// What is wrong with how a training job gets its trainer.
fn training_job_problems(
    file: &str,
    doc: &serde_json::Value,
    job: &str,
    platform: &str,
    test: &str,
) -> Vec<String> {
    let mut p = Vec::new();
    let j = &doc["jobs"][job];
    if j.is_null() {
        return vec![format!("{file}: no job `{job}`")];
    }
    if j["permissions"]["actions"].as_str() != Some("read") {
        p.push(format!(
            "{file} `{job}`: no `permissions: actions: read` (the bundle artifact)"
        ));
    }
    let steps: Vec<&serde_json::Value> = j["steps"].as_array().into_iter().flatten().collect();
    let trainer = steps.iter().position(|s| {
        s["uses"].as_str() == Some("./.github/actions/sky-trainer")
            && s["with"]["platform"].as_str() == Some(platform)
    });
    let tested = steps.iter().position(|s| {
        s["run"]
            .as_str()
            .unwrap_or("")
            .contains(&format!("--test {test}"))
    });
    match (trainer, tested) {
        (Some(a), Some(b)) if a < b => {}
        other => p.push(format!(
            "{file} `{job}`: the {platform} trainer (.github/actions/sky-trainer) does not come before `--test {test}` ({other:?})"
        )),
    }
    for s in &steps {
        let key = format!("{:?}", s["with"]["key"]);
        if key.contains("ai_train_assets") {
            p.push(format!("{file} `{job}`: a cache key still hashes ai_train_assets ({key}); key it on the trainer pins (ai_pins.go)"));
        }
    }
    p
}

/// The training jobs take the native trainer from .github/actions/sky-trainer
/// (the pinned bundle once ai_pins.go pins it, else the newest bundle
/// workflow artifact), key their caches on the pins, and the linux jobs run
/// the Unsloth driver's Python suites under the pinned CPython.
///
/// # Why this exists
///
/// Before this, `ai-train-mlx-live` and `gate-ai-train-mlx` failed on every
/// run: CI had no sky-trainer. The same jobs must keep working, unchanged,
/// when the bundles are pinned, so the action is a no-op for a pinned
/// platform rather than a branch-only workaround.
#[test]
fn the_training_jobs_get_their_trainer_from_the_bundle() {
    let rust_ci = read_workflow("rust-ci.yml");
    let release = read_workflow("release.yml");
    let mut p = Vec::new();
    p.extend(training_job_problems(
        "rust-ci.yml",
        &rust_ci,
        "ai-train-live",
        "linux-x64",
        "ai_train_live",
    ));
    p.extend(training_job_problems(
        "rust-ci.yml",
        &rust_ci,
        "ai-train-mlx-live",
        "darwin-arm64",
        "ai_train_native_live",
    ));
    p.extend(training_job_problems(
        "release.yml",
        &release,
        "gate-ai-train",
        "linux-x64",
        "ai_train_live",
    ));
    p.extend(training_job_problems(
        "release.yml",
        &release,
        "gate-ai-train-mlx",
        "darwin-arm64",
        "ai_train_native_live",
    ));
    for (file, doc, job) in [
        ("rust-ci.yml", &rust_ci, "ai-train-live"),
        ("release.yml", &release, "gate-ai-train"),
    ] {
        let runs: String = doc["jobs"][job]["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s["run"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if !runs
            .contains("go test -tags ailive ./rt -run TestTheDriverSuitesPassUnderThePinnedCPython")
        {
            p.push(format!(
                "{file} `{job}`: the Unsloth driver's Python suites do not run"
            ));
        }
    }
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let action = std::fs::read_to_string(root.join(".github/actions/sky-trainer/action.yml"))
        .unwrap_or_default();
    for need in [
        "grep -qF \"\\\"$file\\\"\" <<<\"$(sed -n '/^var aiTrainerAssets = /,/^}/p' \"$pins\")\"",
        "shasum -a 256 -c \"$file.sha256\"",
        "echo \"SKY_AI_TRAINER_BIN=$bin\" >> \"$GITHUB_ENV\"",
    ] {
        if !action.contains(need) {
            p.push(format!(".github/actions/sky-trainer: no `{need}`"));
        }
    }
    assert!(p.is_empty(), "{}", p.join("\n"));
}

/// One command per logical line of a `run:` body: comments and blank lines
/// dropped, backslash continuations joined, whitespace collapsed, and the
/// cargo flags that only change HOW a command is built (`--release`,
/// `--locked`, `-q`) removed, so the nightly's `cargo run -q -p xtask -- x`
/// and the release's `cargo run --release --locked -q -p xtask -- x` are one
/// command.
fn normalised_commands(run: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for raw in run.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(head) = line.strip_suffix('\\') {
            cur.push_str(head.trim_end());
            cur.push(' ');
            continue;
        }
        cur.push_str(line);
        let words: Vec<&str> = cur
            .split_whitespace()
            .filter(|w| !matches!(*w, "--release" | "--locked" | "-q"))
            .collect();
        // `--manifest-path rust/Cargo.toml` is `cd rust` spelled differently.
        let joined = words
            .join(" ")
            .replace(" --manifest-path rust/Cargo.toml", "")
            // The release adds `--require-proofs`: a stricter form of the same gate.
            .replace(" --require-proofs", "");
        out.push(joined);
        cur.clear();
    }
    out
}

/// A nightly command that is not a check, so the release need not repeat it.
/// Every entry says why. A command that IS a check never belongs here: it
/// belongs in a release `gate-*` job (CLAUDE.md section 0.2.1).
const NIGHTLY_ONLY_COMMANDS: &[(&str, &str)] = &[
    // The prefix match is on the normalised command line.
    ("echo ", "prints a message"),
    ("set -", "shell options"),
    ("source ", "shell library load"),
    ("mkdir ", "directory setup"),
    ("cd ", "directory change"),
    ("df ", "disk report"),
    ("sudo apt-get", "OS package install"),
    ("sudo rm -rf", "runner disk reclaim"),
    ("sudo ", "runner setup"),
    ("npx playwright install", "browser download"),
    (
        "bash \"$GITHUB_WORKSPACE/scripts/ci/",
        "CI tool or dependency setup",
    ),
    ("bash scripts/ci/", "CI tool, cache or dependency setup"),
    (
        "bash \"$GITHUB_WORKSPACE/scripts/ci/playwright-deps.sh\"",
        "browser dependency setup",
    ),
    (
        "command -v ",
        "tool presence probe with an install fallback",
    ),
    ("type -P ", "tool presence probe with an install fallback"),
    (
        "cargo run -p xtask -- harness --verify-falsifiers --all",
        "the release proves falsifiers in the jobs `xtask ci-shards` packs, split \
         by --only, with `$FALSIFIER_MODE` (`--all` on a tag); \
         `the_release_workflow_is_the_full_suite` requires it and that the union \
         of the lists is every registered gate",
    ),
    (
        "cargo run -p xtask -- harness --tier ",
        "a suite run of a tier's gates. The release runs every registered gate as \
         the baseline of its falsifier proof, which `suite-verdict` requires green \
         with the exact assertion count (the baseline IS the verdict, the same \
         `classify`); `the_release_workflow_is_the_full_suite` requires the union of \
         the release's falsifier lists to be the registry",
    ),
    (
        "cargo run -p xtask -- leak-gate --profile soak",
        "the leak gate's long soak (40 rounds of 50 sessions per app); the release \
         runs the same gate as `leak-gate --profile release` in gate-leak, and \
         `the_leak_gate_runs_per_commit_at_release_and_nightly` pins both",
    ),
    ("go version", "toolchain version print"),
    (
        "node scripts/ci/playwright-cache-platform.mjs",
        "browser cache key setup",
    ),
    ("npm ci", "dependency install"),
    (
        "CGO_ENABLED=0 go build ./...",
        "an informational build whose failure is ignored (`|| true`), not a gate",
    ),
    ("gh issue", "files or updates the nightly failure issue"),
    ("gh run", "reads the nightly run for the failure issue"),
    ("gh api", "reads the nightly run for the failure issue"),
    ("exit ", "shell control flow"),
    ("fi", "shell control flow"),
    ("done", "shell control flow"),
    ("else", "shell control flow"),
    ("then", "shell control flow"),
    ("}", "shell control flow"),
    ("tee ", "log capture"),
    ("install_binary ", "compiler install helper"),
    (
        "cargo build -p sky",
        "compiler build, a prerequisite not a check",
    ),
    (
        "cargo build -p sky ",
        "compiler build, a prerequisite not a check",
    ),
    (
        "sky-out/sky --version",
        "version print after the compiler install",
    ),
    (
        "bash scripts/build.sh",
        "compiler build, a prerequisite not a check",
    ),
    (
        "./scripts/build.sh",
        "compiler build, a prerequisite not a check",
    ),
];

/// CLAUDE.md section 0.2.1: a check that runs only nightly still gates the
/// release. Every command of every nightly job must also run in an enabled
/// release `gate-*` job, or be listed in `NIGHTLY_ONLY_COMMANDS` with a reason.
#[test]
fn nightly_commands_are_gated_by_the_release() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let load = |f: &str| -> serde_json::Value {
        let t = std::fs::read_to_string(root.join(".github/workflows").join(f))
            .unwrap_or_else(|e| panic!("read {f}: {e}"));
        yaml::parse(&t).unwrap_or_else(|e| panic!("{f} parses: {e}"))
    };
    let release = load("release.yml");
    let nightly = load("nightly-sweep.yml");

    let mut release_cmds: std::collections::BTreeSet<String> = Default::default();
    for run in expanded_runs(&release, |n, j| {
        n.starts_with("gate-") && !job_is_disabled(j)
    }) {
        release_cmds.extend(normalised_commands(&run));
    }
    // Emulator-runner steps carry their command in `with.script`.
    for (k, job) in release.get("jobs").and_then(|j| j.as_object()).unwrap() {
        if !k.starts_with("gate-") {
            continue;
        }
        for step in job
            .get("steps")
            .and_then(|s| s.as_array())
            .into_iter()
            .flatten()
        {
            if let Some(s) = step
                .get("with")
                .and_then(|w| w.get("script"))
                .and_then(|s| s.as_str())
            {
                release_cmds.extend(normalised_commands(s));
            }
        }
    }

    let mut missing = Vec::new();
    for run in expanded_runs(&nightly, |_, _| true) {
        for cmd in normalised_commands(&run) {
            if NIGHTLY_ONLY_COMMANDS
                .iter()
                .any(|(p, _)| cmd.starts_with(p))
            {
                continue;
            }
            if !release_cmds.contains(&cmd) {
                missing.push(cmd);
            }
        }
    }
    missing.sort();
    missing.dedup();
    assert!(
        missing.is_empty(),
        "nightly-sweep.yml runs commands that no enabled release gate-* job runs \
         (CLAUDE.md 0.2.1: a nightly-only check still gates the release). Add the \
         command to a release gate job, or to NIGHTLY_ONLY_COMMANDS with a reason:\n  {}",
        missing.join("\n  ")
    );
}

/// The number of jobs one release run has, with each matrix expanded: a list
/// matrix is the product of its lists, minus `exclude`, and an `include` entry
/// that sets no listed key adds a leg (an include-only matrix is one leg per
/// entry).
fn release_run_job_count(doc: &serde_json::Value) -> usize {
    let jobs = doc
        .get("jobs")
        .and_then(|j| j.as_object())
        .expect("release.yml has jobs");
    let mut total = 0;
    for (_, job) in jobs {
        let Some(matrix) = job
            .get("strategy")
            .and_then(|s| s.get("matrix"))
            .and_then(|m| m.as_object())
        else {
            total += 1;
            continue;
        };
        let mut keys: Vec<String> = Vec::new();
        let mut product = 1usize;
        for (k, v) in matrix {
            let k = k.as_str();
            if k == "include" || k == "exclude" {
                continue;
            }
            let n = v
                .as_array()
                .unwrap_or_else(|| panic!("matrix key `{k}` is not a literal list"))
                .len();
            keys.push(k.to_string());
            product *= n;
        }
        let list = |name: &str| {
            matrix
                .get(name)
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default()
        };
        let legs = if keys.is_empty() {
            list("include").len()
        } else {
            let added = list("include")
                .iter()
                .filter(|e| !keys.iter().any(|k| e.get(k.as_str()).is_some()))
                .count();
            product - list("exclude").len() + added
        };
        total += legs;
    }
    total
}

/// `scripts/preflight-ci.py` refuses a release run whose job set is not
/// exactly `EXPECTED_SUCCESS` green jobs plus the skipped `PUBLISHERS`. The
/// count was a constant nobody tied to the workflow: v0.29.9 added four gate
/// jobs, the release run was green with 54, and the tag preflight refused it
/// (`incomplete-job-set`) because the script still said 50.
#[test]
fn the_tag_preflight_expects_every_job_the_release_runs() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let doc: serde_json::Value = yaml::parse(
        &std::fs::read_to_string(root.join(".github/workflows/release.yml"))
            .expect("read release.yml"),
    )
    .expect("parse release.yml");
    let script = std::fs::read_to_string(root.join("scripts/preflight-ci.py"))
        .expect("read preflight-ci.py");
    let expected: usize = script
        .lines()
        .find_map(|l| l.strip_prefix("EXPECTED_SUCCESS = "))
        .expect("preflight-ci.py has `EXPECTED_SUCCESS = <n>`")
        .trim()
        .parse()
        .expect("EXPECTED_SUCCESS is a number");
    let publishers: Vec<String> = script
        .lines()
        .find_map(|l| l.strip_prefix("PUBLISHERS = {"))
        .expect("preflight-ci.py has `PUBLISHERS = {...}`")
        .trim_end_matches('}')
        .split(',')
        .map(|s| s.trim().trim_matches('"').to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let jobs = doc.get("jobs").and_then(|j| j.as_object()).unwrap();
    for p in &publishers {
        assert!(
            jobs.contains_key(p.as_str()),
            "preflight-ci.py PUBLISHERS names `{p}`, which release.yml does not have"
        );
    }
    let total = release_run_job_count(&doc);
    assert_eq!(
        expected + publishers.len(),
        total,
        "release.yml runs {total} jobs (matrices expanded), but preflight-ci.py \
         expects EXPECTED_SUCCESS = {expected} plus {} publishers: set \
         EXPECTED_SUCCESS = {}",
        publishers.len(),
        total - publishers.len()
    );
}

/// `scripts/ci/playwright-deps.sh` retries a slow or unreachable Ubuntu mirror
/// on the next one: up to one attempt per mirror, each bounded by
/// `SKY_APT_ATTEMPT_SECS`, with a bounded wait for the dpkg lock between them.
/// That fallback only works when the step (or, with no step limit, the job)
/// that runs the script gives it time for every attempt. The nightly
/// `web-runtime` job ran it under 10 and 15 minute step limits against a
/// 3 × 600 s worst case, so on 2026-11-11 (run 43031741615) a mirror that
/// could not be resolved used the whole step on the first attempt and the
/// fallback never ran. On 2026-11-05 and 2026-11-10 the same slow mirror
/// pushed a gate past its own limit. This test keeps the budgets in step.
#[test]
fn every_playwright_deps_caller_gives_the_mirror_fallback_its_time() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let script = std::fs::read_to_string(root.join("scripts/ci/playwright-deps.sh"))
        .expect("scripts/ci/playwright-deps.sh exists");
    let default_secs: u64 = script
        .lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix("attempt_secs=\"${SKY_APT_ATTEMPT_SECS:-")
                .and_then(|r| r.strip_suffix("}\""))
                .map(|n| n.parse().expect("the default attempt time is a number"))
        })
        .expect("playwright-deps.sh sets attempt_secs from SKY_APT_ATTEMPT_SECS");
    let mirrors = {
        let start = script
            .lines()
            .position(|l| l.trim() == "mirrors=(")
            .expect("playwright-deps.sh lists its mirrors");
        script
            .lines()
            .skip(start + 1)
            .take_while(|l| l.trim() != ")")
            .filter(|l| l.trim_start().starts_with('"'))
            .count() as u64
    };
    assert!(mirrors >= 2, "the mirror list was not parsed ({mirrors})");
    // Each attempt can also wait up to ~64 s for the dpkg lock and run
    // `dpkg --configure -a`; three more minutes cover `npm ci` and the
    // browser download that follow in the same step.
    let budget = |secs: u64| (mirrors * (secs + 70)).div_ceil(60) + 3;

    let env_secs = |v: &serde_json::Value| -> Option<u64> {
        v.get("env")?
            .get("SKY_APT_ATTEMPT_SECS")
            .and_then(|s| match s {
                serde_json::Value::Number(n) => n.as_u64(),
                serde_json::Value::String(s) => s.parse().ok(),
                _ => None,
            })
    };
    let minutes = |v: &serde_json::Value| v.get("timeout-minutes").and_then(|t| t.as_u64());

    let mut callers = 0;
    let mut short = Vec::new();
    for path in workflows() {
        let text = std::fs::read_to_string(&path).expect("readable");
        let doc: serde_json::Value = yaml::parse(&text).expect("parsed above");
        let Some(jobs) = doc.get("jobs").and_then(|j| j.as_object()) else {
            continue;
        };
        for (name, job) in jobs {
            let job_name = name.as_str();
            let Some(steps) = job.get("steps").and_then(|s| s.as_array()) else {
                continue;
            };
            for step in steps {
                let runs = step.get("run").and_then(|r| r.as_str()).unwrap_or("");
                let uses = step.get("uses").and_then(|r| r.as_str()).unwrap_or("");
                if !runs.contains("playwright-deps.sh") && !uses.contains("playwright-setup") {
                    continue;
                }
                callers += 1;
                let secs = env_secs(step)
                    .or_else(|| env_secs(job))
                    .unwrap_or(default_secs);
                let need = budget(secs);
                // No step limit: the job limit bounds it (GitHub's default is 360).
                let (limit, of) = match minutes(step) {
                    Some(m) => (m, "step"),
                    None => (minutes(job).unwrap_or(360), "job"),
                };
                if limit < need {
                    short.push(format!(
                        "{}: job `{job_name}`, step `{}`: {of} timeout-minutes {limit} < {need} \
                         ({mirrors} attempts of {secs}s plus the lock wait and the browser download)",
                        path.file_name().unwrap().to_string_lossy(),
                        step.get("name").and_then(|n| n.as_str()).unwrap_or(uses),
                    ));
                }
            }
        }
    }
    assert!(
        callers > 0,
        "no workflow step runs playwright-deps.sh: the scan is wrong"
    );
    assert!(
        short.is_empty(),
        "a step stops the apt mirror fallback before it can try every mirror:\n  {}",
        short.join("\n  ")
    );
}

/// A workflow that cancels an in-flight run must scope that to one ref. The
/// nightly sweep used the global group `nightly-sweep` with
/// `cancel-in-progress: true`, so a `workflow_dispatch` on a fix branch
/// cancelled the scheduled run on main (2026-11-12, run 43240758445).
#[test]
fn a_cancelling_concurrency_group_is_scoped_to_its_ref() {
    // Groups that guard one shared deploy target, where the newest run must win
    // whatever its ref: (workflow file, group).
    const ONE_TARGET: &[(&str, &str)] = &[
        // GitHub Pages holds one site; a newer deploy supersedes an older one.
        ("docs-site.yml", "pages"),
    ];
    let mut global = Vec::new();
    for path in workflows() {
        let text = std::fs::read_to_string(&path).expect("readable");
        let doc: serde_json::Value = yaml::parse(&text).expect("parsed above");
        let mut groups = vec![("workflow".to_string(), doc.get("concurrency").cloned())];
        if let Some(jobs) = doc.get("jobs").and_then(|j| j.as_object()) {
            for (name, job) in jobs {
                groups.push((
                    format!("job `{}`", name.as_str()),
                    job.get("concurrency").cloned(),
                ));
            }
        }
        for (owner, c) in groups {
            let Some(c) = c else { continue };
            let cancels = c.get("cancel-in-progress").and_then(|v| v.as_bool()) == Some(true);
            let group = c.get("group").and_then(|g| g.as_str()).unwrap_or("");
            let file = path.file_name().unwrap().to_string_lossy().to_string();
            if ONE_TARGET.contains(&(file.as_str(), group)) {
                continue;
            }
            if cancels && !group.contains("github.ref") && !group.contains("github.head_ref") {
                global.push(format!(
                    "{} ({owner}): group `{group}`",
                    path.file_name().unwrap().to_string_lossy()
                ));
            }
        }
    }
    assert!(
        global.is_empty(),
        "a cancel-in-progress group not scoped to a ref lets a branch run cancel main's:\n  {}",
        global.join("\n  ")
    );
}

/// The memory and CPU leak gate (docs/tooling/leak-gate.md) runs in all three
/// tiers, each in a job its fan-in waits on:
///
/// * per commit: a `rust-ci.yml` job in `ci-green.needs` runs the harness gate
///   `leak-idle` (the short profile);
/// * at release: a `release.yml` `gate-*` job in `release: needs:` runs
///   `leak-gate --profile release`;
/// * nightly: an enabled `nightly-sweep.yml` job runs `leak-gate --profile
///   soak`, and a manual dispatch can name it.
///
/// A tier that drops out passes nothing: the leak it was there to catch ships.
#[test]
fn the_leak_gate_runs_per_commit_at_release_and_nightly() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let load = |name: &str| -> (String, serde_json::Value) {
        let text = std::fs::read_to_string(root.join(".github/workflows").join(name))
            .unwrap_or_else(|e| panic!("read {name}: {e}"));
        let doc = yaml::parse(&text).unwrap_or_else(|e| panic!("{name} parses: {e}"));
        (text, doc)
    };
    // The enabled jobs of `doc` with a step whose command contains `needle`.
    let jobs_running = |doc: &serde_json::Value, needle: &str| -> Vec<String> {
        let jobs = doc
            .get("jobs")
            .and_then(|j| j.as_object())
            .expect("`jobs` mapping");
        jobs.iter()
            .filter(|(_, job)| !job_is_disabled(job))
            .filter(|(_, job)| {
                job.get("steps")
                    .and_then(|s| s.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|st| st.get("run").and_then(|r| r.as_str()))
                    .any(|r| {
                        r.lines()
                            .any(|l| l.contains(needle) && !l.trim_start().starts_with('#'))
                    })
            })
            .map(|(k, _)| k.to_string())
            .collect()
    };
    let needs_of = |doc: &serde_json::Value, fan_in: &str| -> Vec<String> {
        doc.get("jobs")
            .and_then(|j| j.get(fan_in))
            .and_then(|j| j.get("needs"))
            .and_then(|n| n.as_array())
            .unwrap_or_else(|| panic!("`{fan_in}` declares a `needs` list"))
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    };

    // Per commit.
    let (_, ci) = load("rust-ci.yml");
    let per_commit = jobs_running(&ci, "harness --only leak-idle");
    let ci_needs = needs_of(&ci, "ci-green");
    assert!(
        per_commit.iter().any(|j| ci_needs.contains(j)),
        "no rust-ci.yml job that `ci-green` needs runs `harness --only leak-idle` \
         (found in: {per_commit:?}); the per-commit leak gate is gone"
    );

    // The apps-relay security probes ride on the same per-commit job
    // (docs/plans/2026-12-29-security-effects-coverage.md).
    let relay = jobs_running(&ci, "harness --only leak-idle,apps-relay");
    assert!(
        relay.iter().any(|j| ci_needs.contains(j)),
        "no rust-ci.yml job that `ci-green` needs runs the apps-relay gate per commit \
         (`harness --only leak-idle,apps-relay`; found in: {relay:?})"
    );

    // Release.
    let (_, rel) = load("release.yml");
    let release = jobs_running(&rel, "leak-gate --profile release");
    let rel_needs = needs_of(&rel, "release");
    assert!(
        release
            .iter()
            .any(|j| j.starts_with("gate-") && rel_needs.contains(j)),
        "no release.yml gate-* job in `release: needs:` runs `leak-gate --profile \
         release` (found in: {release:?})"
    );

    // Nightly.
    let (text, nightly) = load("nightly-sweep.yml");
    let soak = jobs_running(&nightly, "leak-gate --profile soak");
    assert!(
        !soak.is_empty(),
        "no enabled nightly-sweep.yml job runs `leak-gate --profile soak`"
    );
    for job in &soak {
        assert!(
            text.contains(&format!("\"{job}\"]'), inputs.only)"))
                && text
                    .lines()
                    .any(|l| l.contains("options: [") && l.contains(job.as_str())),
            "the nightly soak job `{job}` must gate on its own `inputs.only` value and be \
             offered in the dispatch options"
        );
    }
}

/// A step's working directory: the step's own, else the job's
/// `defaults.run`, else the workflow's `defaults.run`, else the checkout root.
fn default_wd(v: &serde_json::Value) -> Option<String> {
    v.get("defaults")?
        .get("run")?
        .get("working-directory")?
        .as_str()
        .map(str::to_string)
}

/// The relative script paths a `run:` text hands to `bash` / `sh` before any
/// `cd`, e.g. `bash scripts/ci/x.sh setup` gives `scripts/ci/x.sh`. A path that
/// starts with `$` or `/` is resolved by the shell, not by the working
/// directory, and is not checked.
fn relative_scripts(run: &str) -> Vec<String> {
    let mut out = Vec::new();
    let cleaned: String = run
        .chars()
        .map(|c| {
            if matches!(c, ';' | '&' | '|' | '(' | ')') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    for (i, w) in words.iter().enumerate() {
        if *w == "cd" || *w == "pushd" {
            break;
        }
        if (*w == "bash" || *w == "sh") && i + 1 < words.len() {
            let p = words[i + 1].trim_matches('"').trim_matches('\'');
            if (p.ends_with(".sh") || p.ends_with(".bash"))
                && !p.starts_with('$')
                && !p.starts_with('/')
                && !p.starts_with('-')
            {
                out.push(p.to_string());
            }
        }
    }
    out
}

/// Every `bash <script>` in a `run:` step names a file that exists from that
/// step's working directory. rust-ci.yml sets `defaults.run.working-directory:
/// rust`, so `bash scripts/ci/crash-evidence.sh` in a step with no
/// `working-directory` looked for `rust/scripts/ci/crash-evidence.sh` and the
/// postgres race jobs died with exit 127 before running a test.
#[test]
fn every_bash_script_path_resolves_from_its_working_directory() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let mut bad = Vec::new();
    let mut checked = 0usize;
    for path in workflows() {
        let text = std::fs::read_to_string(&path).expect("read workflow");
        let doc: serde_json::Value = yaml::parse(&text).expect("parse workflow");
        let wf_wd = default_wd(&doc);
        let Some(jobs) = doc.get("jobs").and_then(|j| j.as_object()) else {
            continue;
        };
        for (jname, job) in jobs {
            let job_wd = default_wd(job).or_else(|| wf_wd.clone());
            let Some(steps) = job.get("steps").and_then(|s| s.as_array()) else {
                continue;
            };
            for step in steps {
                let Some(run) = step.get("run").and_then(|r| r.as_str()) else {
                    continue;
                };
                let wd = step
                    .get("working-directory")
                    .and_then(|w| w.as_str())
                    .map(str::to_string)
                    .or_else(|| job_wd.clone())
                    .unwrap_or_else(|| ".".to_string());
                if wd.contains("${{") || wd.starts_with('$') {
                    continue;
                }
                for script in relative_scripts(run) {
                    checked += 1;
                    if !root.join(&wd).join(&script).is_file() {
                        bad.push(format!(
                            "{} job `{}`: `bash {}` from `{}` does not exist",
                            path.file_name().unwrap().to_string_lossy(),
                            jname.as_str(),
                            script,
                            wd
                        ));
                    }
                }
            }
        }
    }
    assert!(
        checked > 0,
        "no `bash <script>` step found: the scan is wrong"
    );
    assert!(
        bad.is_empty(),
        "workflow step(s) run a script that does not exist from the step's working \
         directory (the job dies with exit 127):\n  {}\nUse \
         \"$GITHUB_WORKSPACE/<path>\" or set `working-directory`.",
        bad.join("\n  ")
    );
}

#[test]
fn the_script_path_scan_sees_a_relative_bash_call() {
    assert_eq!(
        relative_scripts("bash scripts/ci/x.sh setup \"$T\""),
        vec!["scripts/ci/x.sh".to_string()]
    );
    assert!(relative_scripts("bash \"$GITHUB_WORKSPACE/scripts/x.sh\"").is_empty());
    assert!(relative_scripts("cd runtime-go && bash scripts/x.sh").is_empty());
}

// ---------------------------------------------------------------------------
// Supply-chain gates (v0.33.0, P1a)
// ---------------------------------------------------------------------------

/// Every `run:` body of a job, joined, so a test can ask what a job runs.
fn job_runs(job: &serde_json::Value) -> String {
    job["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["run"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every `uses:` of a job's steps.
fn job_uses(job: &serde_json::Value) -> Vec<String> {
    job["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["uses"].as_str().map(str::to_string))
        .collect()
}

fn continue_on_error_is_set(v: &serde_json::Value) -> bool {
    match v.get("continue-on-error") {
        None => false,
        Some(serde_json::Value::Bool(b)) => *b,
        // An expression may evaluate true; treat anything but a literal false
        // as set.
        Some(_) => true,
    }
}

/// The supply-chain gates a release waits on. Each is a release-workflow job,
/// in `release: needs:`, enabled, and runs what it is named for.
const SUPPLY_CHAIN_RELEASE_GATES: [(&str, &str); 3] = [
    ("gate-supply-chain", "scripts/ci/supply-chain.sh release"),
    ("gate-codeql", "github/codeql-action/analyze@"),
    ("gate-image", "trivy"),
];

fn supply_chain_release_problems(doc: &serde_json::Value) -> Vec<String> {
    let mut bad = Vec::new();
    let jobs = &doc["jobs"];
    let needs: Vec<String> = jobs["release"]["needs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_str().map(str::to_string))
        .collect();
    for (name, marker) in SUPPLY_CHAIN_RELEASE_GATES {
        let job = &jobs[name];
        if job.is_null() {
            bad.push(format!("release.yml has no `{name}` job"));
            continue;
        }
        if !needs.iter().any(|n| n == name) {
            bad.push(format!("`{name}` is not in `release: needs:`"));
        }
        if job_is_disabled(job) {
            bad.push(format!("`{name}` is disabled"));
        }
        let text = format!("{}\n{}", job_runs(job), job_uses(job).join("\n"));
        if !text.contains(marker) {
            bad.push(format!("`{name}` does not run `{marker}`"));
        }
    }
    // gate-supply-chain proves its gates can fail. The repository settings
    // are checked by the tag preflight instead (see
    // `the_tag_preflight_checks_the_repository_security_settings`).
    let sc = job_runs(&jobs["gate-supply-chain"]);
    for want in ["scripts/ci/supply-chain-falsify.sh", "scripts/ci/sbom.sh"] {
        if !sc.contains(want) {
            bad.push(format!("`gate-supply-chain` does not run {want}"));
        }
    }
    // gate-codeql analyses every language the brief names, and its go leg runs
    // the CodeQL falsifier.
    let langs: Vec<String> = jobs["gate-codeql"]["strategy"]["matrix"]["include"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l["language"].as_str().map(str::to_string))
        .collect();
    for want in ["go", "rust", "javascript-typescript", "actions"] {
        if !langs.iter().any(|l| l == want) {
            bad.push(format!("`gate-codeql` does not analyse {want}"));
        }
    }
    if !job_runs(&jobs["gate-codeql"]).contains("supply-chain-falsify.sh codeql") {
        bad.push("`gate-codeql` does not run the CodeQL falsifier".to_string());
    }
    // The verdict is the shared script, reading the one reasoned
    // false-positive file: no inline filter, no other suppression path.
    if !job_runs(&jobs["gate-codeql"])
        .contains("scripts/ci/codeql-gate.py codeql-sarif .github/codeql/false-positives.toml")
    {
        bad.push(
            "`gate-codeql` does not judge its SARIF with scripts/ci/codeql-gate.py and \
             .github/codeql/false-positives.toml"
                .to_string(),
        );
    }
    // The release attests its SBOMs; the docker job attests the pushed digest.
    if !job_uses(&jobs["release"])
        .iter()
        .any(|u| u.starts_with("actions/attest-sbom@"))
    {
        bad.push("the `release` job has no actions/attest-sbom step".to_string());
    }
    let docker = job_uses(&jobs["docker"]);
    for want in ["actions/attest-build-provenance@", "actions/attest-sbom@"] {
        if !docker.iter().any(|u| u.starts_with(want)) {
            bad.push(format!("the `docker` job has no {want} step"));
        }
    }
    bad
}

/// The repository's security settings (secret scanning, push protection,
/// Dependabot security updates) are outside the tree, and the workflow token
/// cannot read them. The tag preflight checks them with the maintainer's own
/// gh login, before it verifies the release run, so a tag cannot be cut while
/// one is off and no admin token is stored as a secret.
#[test]
fn the_tag_preflight_checks_the_repository_security_settings() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let pre = std::fs::read_to_string(root.join("scripts/preflight-tag.sh"))
        .expect("read scripts/preflight-tag.sh");
    let ci_run = pre
        .find("--ci-run|--ci-run=*)")
        .expect("preflight-tag.sh has a --ci-run branch");
    let branch = &pre[ci_run..];
    let check = branch
        .find("scripts/ci/repo-settings-check.sh")
        .expect("the --ci-run branch of preflight-tag.sh runs scripts/ci/repo-settings-check.sh");
    let verify = branch
        .find("preflight-ci.py")
        .expect("the --ci-run branch runs preflight-ci.py");
    assert!(
        check < verify,
        "preflight-tag.sh must check the repository settings before it verifies the release run"
    );
}

/// The supply-chain gates block a release: each is in `release: needs:`,
/// enabled, and runs its scan.
#[test]
fn the_supply_chain_gates_are_in_release_needs() {
    let doc = read_workflow("release.yml");
    let bad = supply_chain_release_problems(&doc);
    assert!(
        bad.is_empty(),
        "the supply-chain release gates are incomplete:\n  {}",
        bad.join("\n  ")
    );
}

#[test]
fn the_supply_chain_release_check_catches_a_dropped_gate() {
    let mut doc = read_workflow("release.yml");
    if let Some(needs) = doc["jobs"]["release"]["needs"].as_array_mut() {
        needs.retain(|n| n.as_str() != Some("gate-image"));
    }
    assert!(
        supply_chain_release_problems(&doc)
            .iter()
            .any(|p| p.contains("gate-image") && p.contains("release: needs")),
        "dropping gate-image from release: needs went unnoticed"
    );
}

/// The parts `scripts/ci/supply-chain.sh release` runs (`RELEASE_PARTS`).
fn supply_chain_release_parts() -> Vec<String> {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let text = std::fs::read_to_string(root.join("scripts/ci/supply-chain.sh")).unwrap();
    let line = text
        .lines()
        .find_map(|l| l.strip_prefix("RELEASE_PARTS=\""))
        .expect("supply-chain.sh has no RELEASE_PARTS=\"…\" line");
    line.trim_end_matches('"')
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

/// #543: gate-supply-chain (release.yml) and the nightly `supply-chain` job
/// run `supply-chain.sh release <part>` as matrix legs. Every part the
/// script's `release` runs is a leg, once, so no scan is dropped by the split;
/// the scan step runs in every leg (no `if:`), the job cannot be soft
/// (`continue-on-error`), and the falsifiers and the SBOMs run in the `deps`
/// leg.
fn supply_chain_parts_problems(job: &serde_json::Value, parts: &[String]) -> Vec<String> {
    let mut bad = Vec::new();
    let legs: Vec<String> = job["strategy"]["matrix"]["part"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str().map(str::to_string))
        .collect();
    // A leg dropped by `exclude`, or added or reshaped by `include`, is not
    // visible in `part`, so neither key is allowed.
    for key in ["exclude", "include"] {
        if !job["strategy"]["matrix"][key].is_null() {
            bad.push(format!(
                "the supply-chain matrix has `{key}`, which can drop a leg"
            ));
        }
    }
    let mut sorted_legs = legs.clone();
    sorted_legs.sort();
    sorted_legs.dedup();
    if sorted_legs.len() != legs.len() {
        bad.push(format!("gate-supply-chain names a part twice: {legs:?}"));
    }
    let mut want = parts.to_vec();
    want.sort();
    if sorted_legs != want {
        bad.push(format!(
            "gate-supply-chain's matrix parts {legs:?} are not the parts supply-chain.sh \
             release runs {parts:?}"
        ));
    }
    // The history leg fetches every commit. A bare `0` is falsy in a GitHub
    // expression, so `&& 0 || 1` would give every leg a shallow clone.
    let depth_ok = job["steps"].as_array().into_iter().flatten().any(|st| {
        st["uses"]
            .as_str()
            .is_some_and(|u| u.starts_with("actions/checkout@"))
            && match &st["with"]["fetch-depth"] {
                serde_json::Value::Number(n) => n.as_u64() == Some(0),
                serde_json::Value::String(e) => {
                    e == "0" || e == "${{ matrix.part == 'history' && '0' || '1' }}"
                }
                _ => false,
            }
    });
    if !depth_ok {
        bad.push("the supply-chain history leg does not fetch the full history".to_string());
    }
    let runs = job_runs(job);
    let scan = "scripts/ci/supply-chain.sh release \"${{ matrix.part }}\"";
    if !runs.contains(scan) {
        bad.push("gate-supply-chain does not run `supply-chain.sh release <part>`".to_string());
    }
    if continue_on_error_is_set(job) {
        bad.push("the supply-chain job is continue-on-error".to_string());
    }
    for step in job["steps"].as_array().into_iter().flatten() {
        let run = step["run"].as_str().unwrap_or("");
        if run.contains(scan) && (!step["if"].is_null() || continue_on_error_is_set(step)) {
            bad.push("the supply-chain scan step does not run in every leg".to_string());
        }
        if run.contains("supply-chain-falsify.sh") || run.contains("scripts/ci/sbom.sh") {
            if continue_on_error_is_set(step) {
                bad.push(format!(
                    "gate-supply-chain step `{run}` is continue-on-error"
                ));
            }
            if step["if"].as_str() != Some("matrix.part == 'deps'") {
                bad.push(format!(
                    "gate-supply-chain runs `{run}` outside the deps leg"
                ));
            }
        }
    }
    if !parts.iter().any(|p| p == "deps") {
        bad.push("supply-chain.sh has no `deps` part for the falsifiers and SBOMs".to_string());
    }
    bad
}

#[test]
fn the_supply_chain_legs_cover_every_release_part() {
    let parts = supply_chain_release_parts();
    assert!(parts.len() >= 3, "{parts:?}");
    // Every part `release_part` handles is in RELEASE_PARTS, and back: a
    // part missing from the list would never run in a bare `release`.
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let sh = std::fs::read_to_string(root.join("scripts/ci/supply-chain.sh")).unwrap();
    let body = &sh[sh.find("release_part() {").expect("release_part")..];
    let body = &body[..body.find("\n}\n").unwrap()];
    let mut labels: Vec<String> = body
        .lines()
        .filter_map(|l| l.trim().strip_suffix(')'))
        .filter(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_lowercase()))
        .map(str::to_string)
        .collect();
    labels.sort();
    let mut want = parts.clone();
    want.sort();
    assert_eq!(
        labels, want,
        "release_part's case labels differ from RELEASE_PARTS"
    );
    for (file, job) in [
        ("release.yml", "gate-supply-chain"),
        ("nightly-sweep.yml", "supply-chain"),
    ] {
        let doc = read_workflow(file);
        let bad = supply_chain_parts_problems(&doc["jobs"][job], &parts);
        assert!(bad.is_empty(), "{file} {job}: {}", bad.join("\n"));
        // Falsifiers: a dropped leg, and a scan step that a leg skips, are found.
        let mut doc = read_workflow(file);
        if let Some(a) = doc["jobs"][job]["strategy"]["matrix"]["part"].as_array_mut() {
            a.retain(|p| p.as_str() != Some("go"));
        }
        assert!(
            !supply_chain_parts_problems(&doc["jobs"][job], &parts).is_empty(),
            "{file}: a dropped `go` leg went unnoticed"
        );
        let mut doc = read_workflow(file);
        for st in doc["jobs"][job]["steps"].as_array_mut().unwrap() {
            if st["run"]
                .as_str()
                .is_some_and(|r| r.contains("supply-chain.sh release"))
            {
                st["if"] = serde_json::json!("matrix.part != 'go'");
            }
        }
        assert!(
            !supply_chain_parts_problems(&doc["jobs"][job], &parts).is_empty(),
            "{file}: a skipped scan step went unnoticed"
        );
        let mut doc = read_workflow(file);
        for st in doc["jobs"][job]["steps"].as_array_mut().unwrap() {
            if !st["with"]["fetch-depth"].is_null() {
                st["with"]["fetch-depth"] =
                    serde_json::json!("${{ matrix.part == 'history' && 0 || 1 }}");
            }
        }
        assert!(
            !supply_chain_parts_problems(&doc["jobs"][job], &parts).is_empty(),
            "{file}: a shallow history leg went unnoticed"
        );
        let mut doc = read_workflow(file);
        doc["jobs"][job]["strategy"]["matrix"]["exclude"] = serde_json::json!([{ "part": "go" }]);
        assert!(
            !supply_chain_parts_problems(&doc["jobs"][job], &parts).is_empty(),
            "{file}: a leg dropped by `exclude` went unnoticed"
        );
    }
}

/// Is this job a security gate? It runs a supply-chain script or scanner.
fn is_security_job(name: &str, job: &serde_json::Value) -> bool {
    let runs = job_runs(job);
    let uses = job_uses(job);
    // `supply-chain.sh tools` only installs a pinned tool (the docker publisher
    // uses it to write an SBOM); every other subcommand is a scan.
    let scans = [
        "supply-chain.sh per-commit",
        "supply-chain.sh release",
        "supply-chain.sh govulncheck",
        "supply-chain.sh deny",
        "supply-chain.sh osv",
        "supply-chain.sh gitleaks",
        "scripts/ci/supply-chain-falsify.sh",
    ];
    name.contains("supply-chain")
        || name.contains("codeql")
        || name == "gate-image"
        || scans.iter().any(|s| runs.contains(s))
        || runs.contains("scripts/ci/repo-settings-check.sh")
        || runs.contains("scripts/ci/go-test-module-ban.sh")
        || runs.contains("scripts/ci/advisory-expiry-check.sh")
        || uses.iter().any(|u| u.starts_with("github/codeql-action/"))
}

fn security_continue_on_error(file: &str, doc: &serde_json::Value) -> Vec<String> {
    let mut bad = Vec::new();
    for (name, job) in doc["jobs"].as_object().into_iter().flatten() {
        let name = name.as_str();
        if !is_security_job(name, job) {
            continue;
        }
        if continue_on_error_is_set(job) {
            bad.push(format!("{file}: job `{name}` is continue-on-error"));
        }
        for (i, step) in job["steps"].as_array().into_iter().flatten().enumerate() {
            if continue_on_error_is_set(step) {
                bad.push(format!(
                    "{file}: job `{name}` step {} (`{}`) is continue-on-error",
                    i + 1,
                    step["name"].as_str().unwrap_or("?")
                ));
            }
        }
    }
    bad
}

/// A security gate that cannot fail its job is no gate. No job that runs a
/// supply-chain scan, the settings check or CodeQL may be (or hold a step
/// that is) `continue-on-error`. The per-commit CodeQL workflow is
/// non-blocking by declaration (NON_BLOCKING_PER_COMMIT_WORKFLOWS, with its
/// reason), never by swallowing its failure.
#[test]
fn no_security_gate_is_continue_on_error() {
    let mut bad = Vec::new();
    let mut seen = 0;
    for path in workflows() {
        let file = path.file_name().unwrap().to_string_lossy().to_string();
        let doc: serde_json::Value = yaml::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        seen += doc["jobs"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(n, j)| is_security_job(n.as_str(), j))
            .count();
        bad.extend(security_continue_on_error(&file, &doc));
    }
    assert!(
        seen >= 5,
        "only {seen} security job(s) found; the scan is wrong (want supply-chain, \
         gate-supply-chain, gate-codeql, gate-image and the CodeQL workflow)"
    );
    assert!(
        bad.is_empty(),
        "security gate(s) cannot fail:\n  {}",
        bad.join("\n  ")
    );
}

#[test]
fn the_continue_on_error_check_catches_a_soft_gate() {
    let mut doc = read_workflow("release.yml");
    doc["jobs"]["gate-supply-chain"]["continue-on-error"] = serde_json::Value::Bool(true);
    assert!(!security_continue_on_error("release.yml", &doc).is_empty());
}

/// The per-commit `supply-chain` job runs on every commit, inside the
/// `ci-green` fan-in, alongside setup (not after it), so it adds nothing to
/// the T1 critical path.
#[test]
fn supply_chain_job_is_in_ci_green() {
    let doc = read_workflow("rust-ci.yml");
    let job = &doc["jobs"]["supply-chain"];
    assert!(!job.is_null(), "rust-ci.yml has no `supply-chain` job");
    let needs: Vec<&str> = doc["jobs"]["ci-green"]["needs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_str())
        .collect();
    assert!(
        needs.contains(&"supply-chain"),
        "`supply-chain` is not in ci-green needs"
    );
    assert!(
        job["needs"].is_null(),
        "`supply-chain` must not wait on another job"
    );
    assert!(
        job_runs(job).contains("scripts/ci/supply-chain.sh per-commit"),
        "`supply-chain` does not run the per-commit tier"
    );
    let limit = timeout_minutes(job).expect("`supply-chain` has a timeout-minutes");
    let ceiling: u64 = doc["env"]["T1_CEILING_SECONDS"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .expect("T1_CEILING_SECONDS");
    assert!(
        limit * 60 <= ceiling,
        "`supply-chain` may run {limit} min, past the {ceiling} s T1 ceiling"
    );
}

/// The untrusted-input decoder fuzz targets (v0.33.0 P15a1,
/// `runtime-go/rt/fuzz_*_test.go`) run as a coverage-guided search at the
/// release and the nightly, through `scripts/ci/fuzz-targets.sh`:
///
/// * three release jobs `gate-fuzz-1..3`, one shard each of `K/3`, with
///   `SKY_FUZZ_TIME` 60 s, every one in `release: needs:` and none allowed to
///   fail (`continue-on-error`);
/// * one nightly matrix job over the same three parts with `SKY_FUZZ_TIME`
///   10 min, so the nightly runs the release's command, only longer;
/// * at least one `Fuzz*` function in the fuzz files for each decoder family
///   the release promises, so a deleted target is not a quietly smaller gate;
/// * `sky fuzz` over `tests/fuzz/markdown` (Std.Markdown is Sky source) in
///   gate-fuzz-3 and in the nightly.
#[test]
fn the_decoder_fuzz_targets_run_at_release_and_nightly() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let load = |f: &str| -> serde_json::Value {
        let t = std::fs::read_to_string(root.join(".github/workflows").join(f))
            .unwrap_or_else(|e| panic!("read {f}: {e}"));
        yaml::parse(&t).unwrap_or_else(|e| panic!("{f} parses: {e}"))
    };
    let release = load("release.yml");
    let needs: Vec<String> = release["jobs"]["release"]["needs"]
        .as_array()
        .expect("release: needs: is a list")
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    for k in 1..=3 {
        let name = format!("gate-fuzz-{k}");
        let job = &release["jobs"][name.as_str()];
        assert!(job.is_object(), "release.yml has no `{name}` job");
        assert!(
            needs.contains(&name),
            "`{name}` is not in `release: needs:`; a crash it finds would not stop the tag"
        );
        assert!(
            !job_is_disabled(job),
            "`{name}` is switched off with `if: false`"
        );
        assert!(
            job["continue-on-error"].is_null()
                && job["steps"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .all(|s| s["continue-on-error"].is_null()),
            "`{name}` may not continue on error: a fuzz crash must fail the release"
        );
        assert_eq!(
            job["env"]["SKY_FUZZ_TIME"].as_str(),
            Some("60s"),
            "`{name}` must fuzz each target for 60 s"
        );
        assert!(
            job_runs(job).contains(&format!("bash scripts/ci/fuzz-targets.sh {k}/3")),
            "`{name}` does not run shard {k}/3 of scripts/ci/fuzz-targets.sh"
        );
        assert!(
            timeout_minutes(job).is_some(),
            "`{name}` has no timeout-minutes"
        );
    }

    let nightly = load("nightly-sweep.yml");
    let job = &nightly["jobs"]["decoder-fuzz"];
    assert!(
        job.is_object(),
        "nightly-sweep.yml has no `decoder-fuzz` job"
    );
    assert_eq!(
        job["env"]["SKY_FUZZ_TIME"].as_str(),
        Some("10m"),
        "the nightly fuzzes each target for 10 min"
    );
    let parts: Vec<&str> = job["strategy"]["matrix"]["part"]
        .as_array()
        .expect("`decoder-fuzz` has a `part` matrix")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(parts, ["1", "2", "3"], "the nightly runs the three parts");
    assert!(
        job_runs(job).contains("bash scripts/ci/fuzz-targets.sh ${{ matrix.part }}/3"),
        "`decoder-fuzz` does not run scripts/ci/fuzz-targets.sh over its shards"
    );

    // Std.Markdown is Sky source: `sky fuzz` drives tests/fuzz/markdown in
    // gate-fuzz-3 and in the nightly's third shard.
    let md = "sky fuzz src/Main.sky --iters \"$SKY_MARKDOWN_FUZZ_ITERS\"";
    let fuzz3 = &release["jobs"]["gate-fuzz-3"];
    assert!(
        job_runs(fuzz3).contains(md),
        "gate-fuzz-3 does not run `sky fuzz` over tests/fuzz/markdown"
    );
    assert!(
        job_runs(job).contains(md),
        "the nightly `decoder-fuzz` does not run `sky fuzz` over tests/fuzz/markdown"
    );
    assert!(
        root.join("tests/fuzz/markdown/src/Main.sky").is_file(),
        "tests/fuzz/markdown/src/Main.sky is missing"
    );

    // The decoder families the gate promises each have a target.
    let rt = root.join("runtime-go/rt");
    let mut fuzz_src = String::new();
    for entry in std::fs::read_dir(&rt).expect("read runtime-go/rt") {
        let p = entry.expect("dir entry").path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with("fuzz_") && name.ends_with("_test.go") && name != "fuzz_canary_test.go"
        {
            fuzz_src.push_str(&std::fs::read_to_string(&p).expect("read a fuzz file"));
        }
    }
    let targets: Vec<&str> = fuzz_src
        .lines()
        .filter_map(|l| l.strip_prefix("func Fuzz"))
        .filter_map(|l| l.split('(').next())
        .collect();
    for family in [
        "JsonDecode",
        "Encodings",
        "UuidAndTime",
        "DecimalMoney",
        "Csv",
        "StrictJwt",
        "PemKeys",
        "HtmlAttr",
        "Xml",
        "Zip",
        "Office",
        "Compression",
        "Image",
        "Gif",
        "Font",
        "LiveEvent",
        "SpaWire",
        "Cookies",
        "Forms",
        "WebSocketFrames",
        "NoiseCpace",
    ] {
        assert!(
            targets.contains(&family),
            "runtime-go/rt/fuzz_*_test.go has no `Fuzz{family}` target; the release \
             promises one (v0.33.0 P15a1). Found: {targets:?}"
        );
    }
}

/// v0.33.0 P15a2. The three gates that prove an app gets the security
/// defaults with nothing configured run where a release waits for them:
///
/// * `scripts/prod-defaults-e2e.sh` (a Sky.Live app and an API server on
///   0.0.0.0 with ENV unset: console and metrics 401; a Sky.Spa backend with
///   no session secret refuses to start) in a release.yml `gate-*` job in
///   `release: needs:`;
/// * the route attack matrix and the goroutine recover gate, which are Go
///   tests in `runtime-go/rt`: a rust-ci.yml job in `ci-green.needs` runs
///   `go test ./rt/...`, and a release.yml `gate-*` job in `release: needs:`
///   runs the rt tests under the race detector.
#[test]
fn the_production_defaults_gates_run_at_release() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let load = |name: &str| -> serde_json::Value {
        let text = std::fs::read_to_string(root.join(".github/workflows").join(name))
            .unwrap_or_else(|e| panic!("read {name}: {e}"));
        yaml::parse(&text).unwrap_or_else(|e| panic!("{name} parses: {e}"))
    };
    let jobs_running = |doc: &serde_json::Value, needle: &str| -> Vec<String> {
        doc.get("jobs")
            .and_then(|j| j.as_object())
            .expect("`jobs` mapping")
            .iter()
            .filter(|(_, job)| !job_is_disabled(job))
            .filter(|(_, job)| {
                job.get("steps")
                    .and_then(|s| s.as_array())
                    .into_iter()
                    .flatten()
                    .filter(|st| {
                        st.get("continue-on-error").and_then(|v| v.as_bool()) != Some(true)
                    })
                    .filter_map(|st| st.get("run").and_then(|r| r.as_str()))
                    .any(|r| {
                        r.lines()
                            .any(|l| l.contains(needle) && !l.trim_start().starts_with('#'))
                    })
            })
            .map(|(k, _)| k.to_string())
            .collect()
    };
    let needs_of = |doc: &serde_json::Value, fan_in: &str| -> Vec<String> {
        doc.get("jobs")
            .and_then(|j| j.get(fan_in))
            .and_then(|j| j.get("needs"))
            .and_then(|n| n.as_array())
            .unwrap_or_else(|| panic!("`{fan_in}` declares a `needs` list"))
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    };

    let rel = load("release.yml");
    let rel_needs = needs_of(&rel, "release");
    for needle in ["scripts/prod-defaults-e2e.sh", "go-test-shard.sh"] {
        let found = jobs_running(&rel, needle);
        assert!(
            found
                .iter()
                .any(|j| j.starts_with("gate-") && rel_needs.contains(j)),
            "no release.yml gate-* job in `release: needs:` runs `{needle}` \
             (found in: {found:?})"
        );
    }
    let ci = load("rust-ci.yml");
    let ci_needs = needs_of(&ci, "ci-green");
    let per_commit = jobs_running(&ci, "go test ./rt/...");
    assert!(
        per_commit.iter().any(|j| ci_needs.contains(j)),
        "no rust-ci.yml job that `ci-green` needs runs `go test ./rt/...` \
         (found in: {per_commit:?}); the route attack matrix and the goroutine \
         gate would run nowhere per commit"
    );
}

/// The `(major, minor, patch)` entries of `SECURE_FLOOR` in
/// rust/crates/project/src/go_floor.rs, read from its source.
fn secure_go_floor() -> Vec<(u32, u32, u32)> {
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../project/src/go_floor.rs"
    ))
    .expect("read go_floor.rs");
    let line = src
        .lines()
        .find(|l| l.starts_with("pub const SECURE_FLOOR"))
        .expect("go_floor.rs declares SECURE_FLOOR on one line");
    let body = &line[line.rfind("&[").expect("a slice literal") + 2..];
    body.split('(')
        .skip(1)
        .map(|t| {
            let nums: Vec<u32> = t
                .split(')')
                .next()
                .unwrap()
                .split(',')
                .map(|n| n.trim().parse().expect("a number"))
                .collect();
            (nums[0], nums[1], nums[2])
        })
        .collect()
}

/// Every `actions/setup-go` step builds with exactly the Go that
/// `runtime-go/go.mod` pins (`go-version-file`, which reads its `toolchain`
/// line: the newest secure Go, GO-2026-7037). The one exception is
/// release.yml `gate-stress`, which proves the older supported minor at its
/// secure floor (the first `SECURE_FLOOR` entry) with `GOTOOLCHAIN: local`.
/// A floating `go-version: '1.26'` let a runner's cached, vulnerable 1.26.x
/// pass for the pinned toolchain.
#[test]
fn setup_go_builds_with_the_pinned_secure_toolchain() {
    let floor = secure_go_floor();
    assert!(floor.len() >= 2, "SECURE_FLOOR parsed as {floor:?}");
    let oldest = floor[0];
    let oldest = format!("{}.{}.{}", oldest.0, oldest.1, oldest.2);
    let mut problems = Vec::new();
    let mut older_legs = 0;
    for path in workflows_and_actions() {
        let text = std::fs::read_to_string(&path).expect("read");
        let doc: serde_json::Value = yaml::parse(&text).expect("parses");
        let file = path.display().to_string();
        let is_release = path.ends_with(".github/workflows/release.yml");
        for (job, s) in all_steps(&doc) {
            if !s["uses"]
                .as_str()
                .unwrap_or("")
                .starts_with("actions/setup-go@")
            {
                continue;
            }
            let with = &s["with"];
            if is_release && job == "gate-stress" {
                older_legs += 1;
                if with["go-version"].as_str() != Some(oldest.as_str()) {
                    problems.push(format!(
                        "{file} `{job}`: the older-minor leg must use go-version '{oldest}'"
                    ));
                }
                if doc["jobs"][&job]["env"]["GOTOOLCHAIN"].as_str() != Some("local") {
                    problems.push(format!("{file} `{job}`: needs env GOTOOLCHAIN: local"));
                }
                continue;
            }
            if with["go-version-file"].as_str() != Some("runtime-go/go.mod")
                || !with["go-version"].is_null()
            {
                problems.push(format!(
                    "{file} `{job}`: setup-go must use `go-version-file: runtime-go/go.mod` \
                     and no go-version"
                ));
            }
        }
    }
    assert_eq!(
        older_legs, 1,
        "release.yml gate-stress has one setup-go step"
    );
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// #418: a patch release carries no breaking change. `xtask patch-semver`
/// refuses a patch whose CHANGELOG section has a Breaking heading (its unit
/// tests are the falsifier). This keeps it wired: release.yml has a job that
/// runs it on every run (no `if:`), and `release:` needs that job, so a
/// refused patch publishes nothing. The build legs do not need it (round 5:
/// they are queued at minute 0), and the same check on a copy of the workflow
/// whose `release:` drops it must fail.
fn patch_semver_problems(doc: &serde_json::Value) -> Vec<String> {
    let Some(jobs) = doc.get("jobs").and_then(|j| j.as_object()) else {
        return vec!["release.yml has no jobs".into()];
    };
    let checkers: Vec<&String> = jobs
        .iter()
        .filter(|(_, j)| job_runs(j).contains("xtask -- patch-semver"))
        .map(|(n, _)| n)
        .collect();
    if checkers.len() != 1 {
        return vec![format!(
            "release.yml must have one job that runs `xtask -- patch-semver`, found {checkers:?}"
        )];
    }
    let checker = checkers[0];
    let mut bad = Vec::new();
    if jobs[checker.as_str()].get("if").is_some() {
        bad.push(format!(
            "`{checker}` must run on every release run; an `if:` can skip it"
        ));
    }
    let needs: Vec<String> = match jobs.get("release").and_then(|r| r.get("needs")) {
        Some(serde_json::Value::String(s)) => vec![s.clone()],
        Some(serde_json::Value::Array(a)) => a
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    };
    if !needs.iter().any(|n| n == checker) {
        bad.push(format!(
            "`release` must need `{checker}`, so a patch with a Breaking heading publishes nothing"
        ));
    }
    bad
}

#[test]
fn the_release_refuses_a_breaking_patch_before_it_publishes() {
    let doc = read_workflow("release.yml");
    let bad = patch_semver_problems(&doc);
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    let mut mutated = doc.clone();
    if let Some(needs) = mutated["jobs"]["release"]["needs"].as_array_mut() {
        needs.retain(|n| n.as_str() != Some("patch-semver"));
    }
    assert!(
        patch_semver_problems(&mutated)
            .iter()
            .any(|p| p.contains("`release` must need")),
        "dropping patch-semver from release: needs went unnoticed"
    );
}

/// gate-emit-diff measures every example, examples/11-fyne-stopwatch included,
/// and that example builds Fyne with cgo against the Linux desktop headers
/// (GLFW 3.4's X11 and Wayland back ends, OpenGL). Release run 48781804221
/// failed the gate on `wayland-client-core.h: No such file or directory`
/// because the job installed none of them. The job must run
/// scripts/ci/install-desktop-build-deps.sh, and before the first step that
/// runs `emit-diff` (its `--install` already inspects the Fyne packages).
#[test]
fn the_emit_diff_job_installs_the_desktop_headers_first() {
    let path = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../.github/workflows/release.yml"
    ));
    let text = std::fs::read_to_string(&path).expect("read release.yml");
    let doc: serde_json::Value = yaml::parse(&text).expect("release.yml parses");
    let steps = doc
        .pointer("/jobs/gate-emit-diff/steps")
        .and_then(|s| s.as_array())
        .expect("release.yml has a gate-emit-diff job with steps");
    let runs: Vec<&str> = steps
        .iter()
        .filter_map(|s| s.get("run").and_then(|r| r.as_str()))
        .collect();
    let install = runs
        .iter()
        .position(|r| r.contains("scripts/ci/install-desktop-build-deps.sh"))
        .expect(
            "gate-emit-diff does not run scripts/ci/install-desktop-build-deps.sh: \
             examples/11-fyne-stopwatch cannot build on the runner without it",
        );
    let first_gate = runs
        .iter()
        .position(|r| r.contains("emit-diff"))
        .expect("gate-emit-diff runs no `emit-diff` step");
    assert!(
        install < first_gate,
        "gate-emit-diff installs the desktop headers after its first emit-diff step"
    );
    let script = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../scripts/ci/install-desktop-build-deps.sh"
    ));
    assert!(script.is_file(), "{} is missing", script.display());
}

/// gate-reproducible-build (#409) rebuilds sky-linux-x64 from another checkout
/// path and requires the shipped bytes. Release run 48781804221 failed it: zig
/// compiles the glibc start files and libunwind at link time with the
/// linker's working directory as DW_AT_comp_dir, and rustc's
/// `--remap-path-prefix` never reaches those C and assembly files, so the
/// rebuilt binary carried `.../second-checkout/sky/rust` five times (80 bytes
/// longer). build-release-sky.sh must map them through clang's
/// CCC_OVERRIDE_OPTIONS (the one input every clang zig runs reads), fix the
/// compilation directory, map the checkout, CARGO_HOME and zig's own lib
/// directory, and start from an empty zig cache.
#[test]
fn the_release_build_maps_the_paths_zig_compiles_into_c_debug_info() {
    let script = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../scripts/ci/build-release-sky.sh"),
    )
    .expect("read scripts/ci/build-release-sky.sh");
    let line = script
        .lines()
        .find(|l| l.starts_with("export CCC_OVERRIDE_OPTIONS="))
        .expect("build-release-sky.sh exports CCC_OVERRIDE_OPTIONS");
    for want in [
        "\"# ",
        "+-fdebug-compilation-dir=/build/sky/rust",
        "+-ffile-prefix-map=$ROOT=/build/sky",
        "+-ffile-prefix-map=$cargo_home=/build/cargo",
        "+-ffile-prefix-map=$zig_dir=/build/zig",
    ] {
        assert!(
            line.contains(want),
            "CCC_OVERRIDE_OPTIONS in build-release-sky.sh lacks `{want}`: {line}"
        );
    }
    assert!(
        script.contains("--remap-path-prefix=$ROOT=/build/sky"),
        "the rustc mapping and the C mapping must name the same /build/sky"
    );
    assert!(
        script
            .lines()
            .any(|l| l.starts_with("ZIG_GLOBAL_CACHE_DIR=\"$(mktemp -d)\"")),
        "build-release-sky.sh must give zig an empty cache, so a start file cached by an \
         earlier build at another path cannot reach the binary"
    );
}

/// The `job -> group` map of `scripts/ci/ci-plan.py` (its JOB_GROUPS block).
fn ci_plan_job_groups() -> std::collections::BTreeMap<String, String> {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let text =
        std::fs::read_to_string(root.join("scripts/ci/ci-plan.py")).expect("read ci-plan.py");
    let begin = text
        .find("# JOB_GROUPS: BEGIN")
        .expect("ci-plan.py has a JOB_GROUPS: BEGIN line");
    let end = text
        .find("# JOB_GROUPS: END")
        .expect("ci-plan.py has a JOB_GROUPS: END line");
    let mut out = std::collections::BTreeMap::new();
    for line in text[begin..end].lines() {
        let t = line.trim().trim_end_matches(',');
        let Some((k, v)) = t.split_once(':') else {
            continue;
        };
        let (k, v) = (k.trim().trim_matches('"'), v.trim().trim_matches('"'));
        if k.is_empty() || k.contains(' ') || k.starts_with('#') || k == "JOB_GROUPS = {" {
            continue;
        }
        out.insert(k.to_string(), v.to_string());
    }
    assert!(
        out.len() > 30,
        "parsed {} job group(s) from ci-plan.py",
        out.len()
    );
    out
}

/// Every rust-ci job runs under exactly the group `scripts/ci/ci-plan.py`
/// gives it, so the plan's `deselected` list (the only skips `ci-green`
/// accepts) names exactly the jobs a pull request leaves out. A job missing
/// from the map, or with another `if:`, fails here: otherwise a job could be
/// skipped without the plan knowing, or run on a docs-only change the plan
/// thinks it left out.
#[test]
fn every_rust_ci_job_runs_under_its_planned_group() {
    let doc = read_workflow("rust-ci.yml");
    let jobs = doc["jobs"].as_object().expect("jobs");
    let groups = ci_plan_job_groups();
    let mut problems = Vec::new();
    for (name, job) in jobs {
        let name = name.as_str();
        if name == "plan" || name == "ci-green" {
            continue;
        }
        let Some(g) = groups.get(name) else {
            problems.push(format!("{name}: not in ci-plan.py JOB_GROUPS"));
            continue;
        };
        let cond = job.get("if").and_then(|v| v.as_str());
        let needs: Vec<String> = match &job["needs"] {
            serde_json::Value::String(s) => vec![s.clone()],
            serde_json::Value::Array(v) => v
                .iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect(),
            _ => vec![],
        };
        if g == "always" {
            if cond.is_some() {
                problems.push(format!("{name}: group `always` but has `if: {cond:?}`"));
            }
            continue;
        }
        let want = format!("needs.plan.outputs.{g} == 'true'");
        if cond != Some(want.as_str()) {
            problems.push(format!(
                "{name}: `if:` is {cond:?}, the plan gives `{want}`"
            ));
        }
        if !needs.iter().any(|n| n == "plan") {
            problems.push(format!("{name}: does not `needs: plan`"));
        }
    }
    for name in groups.keys() {
        if !jobs.contains_key(name) {
            problems.push(format!(
                "ci-plan.py names `{name}`, which rust-ci.yml has no job for"
            ));
        }
    }
    // A docs-group job may skip its NON-docs steps on a documentation-only
    // pull request (`if: needs.plan.outputs.linux == 'true'`), and nothing
    // else may: a step-level plan condition anywhere else would skip a check
    // on a run whose job reports green.
    for (name, job) in jobs {
        for step in job["steps"].as_array().into_iter().flatten() {
            let Some(c) = step["if"].as_str() else {
                continue;
            };
            if !c.contains("needs.plan") {
                continue;
            }
            let ok = groups.get(name.as_str()).map(String::as_str) == Some("docs")
                && c == "needs.plan.outputs.linux == 'true'";
            if !ok {
                problems.push(format!("{name}: step-level plan condition `{c}`"));
            }
        }
    }
    // ci-green waits on the plan, and takes the skips it accepts from it.
    let cg = &doc["jobs"]["ci-green"];
    if !cg["needs"]
        .as_array()
        .is_some_and(|n| n.iter().any(|x| x == "plan"))
    {
        problems.push("ci-green does not need `plan`".into());
    }
    let reads = cg["steps"].as_array().into_iter().flatten().any(|s| {
        s["env"]["DESELECTED"].as_str() == Some("${{ needs.plan.outputs.deselected }}")
            && s["run"].as_str().is_some_and(|r| r.contains("DESELECTED"))
    });
    if !reads {
        problems.push("ci-green does not read the plan's `deselected` output".into());
    }
    // The plan selects everything on main.
    let plan_run = doc["jobs"]["plan"]["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["run"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if !plan_run.contains("scripts/ci/ci-plan.py --event \"$EVENT\"") {
        problems.push("the plan job does not run scripts/ci/ci-plan.py with the event".into());
    }
    assert!(
        problems.is_empty(),
        "rust-ci plan groups:\n  {}",
        problems.join("\n  ")
    );
}

/// A job takes a build artefact (the sky test archive, a gate binary) only
/// from its OWN run. `actions/download-artifact` with `run-id` or
/// `github-token` reads another run's artifact, which an untrusted run could
/// have written; no CI workflow does that.
#[test]
fn build_artefacts_come_only_from_the_same_run() {
    for file in ["rust-ci.yml", "release.yml"] {
        let doc = read_workflow(file);
        for (name, job) in doc["jobs"].as_object().expect("jobs") {
            for step in job["steps"].as_array().into_iter().flatten() {
                let uses = step["uses"].as_str().unwrap_or("");
                if !uses.starts_with("actions/download-artifact@") {
                    continue;
                }
                let w = &step["with"];
                assert!(
                    w.get("run-id").is_none() && w.get("github-token").is_none(),
                    "{file}: {name} downloads an artifact of ANOTHER run: {step}"
                );
            }
            // No `run:` reads another run's artifacts either, except the two
            // scripts that fetch proof ledgers and the rust-ci verdict (never
            // a binary): scripts/ci/fetch-reuse-proofs.sh, rust-ci-reuse.py.
            for step in job["steps"].as_array().into_iter().flatten() {
                let r = step["run"].as_str().unwrap_or("");
                assert!(
                    !(r.contains("gh run download") || r.contains("/artifacts")),
                    "{file}: {name} fetches another run's artifacts in a run step: {r}"
                );
            }
        }
    }
}

/// The iOS device engine is cached under a CONTENT key: written only by the
/// nightly on main (`ios-engine-cache`), restored (never saved) by the
/// release's gate-ai-device-native, which builds it itself on a miss. The two
/// keys must be the same text, or the release never hits and the cache is
/// dead weight; and the key must name the build script, or a changed script
/// would be tested with an engine built by the old one.
#[test]
fn the_ios_engine_cache_is_written_on_main_and_read_by_the_same_key() {
    let key_of = |doc: &serde_json::Value, job: &str, uses_prefix: &str| -> Vec<String> {
        doc["jobs"][job]["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|s| {
                s["uses"]
                    .as_str()
                    .is_some_and(|u| u.starts_with(uses_prefix))
            })
            .filter_map(|s| s["with"]["key"].as_str().map(str::to_string))
            .filter(|k| k.starts_with("ios-engine-"))
            .collect()
    };
    let nightly = read_workflow("nightly-sweep.yml");
    let release = read_workflow("release.yml");
    let written = key_of(&nightly, "ios-engine-cache", "actions/cache/save@");
    let read = key_of(&release, "gate-ai-device-native", "actions/cache/restore@");
    assert_eq!(
        written.len(),
        1,
        "the nightly writes the engine once: {written:?}"
    );
    assert_eq!(
        read, written,
        "the release reads the key the nightly writes"
    );
    assert!(
        written[0].contains("scripts/ai/device/**"),
        "the key names the build script"
    );
    let save_if = nightly["jobs"]["ios-engine-cache"]["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| {
            s["uses"]
                .as_str()
                .is_some_and(|u| u.starts_with("actions/cache/save@"))
        })
        .and_then(|s| s["if"].as_str())
        .unwrap_or("");
    assert!(
        save_if.contains("github.ref == 'refs/heads/main'"),
        "saved on main only: {save_if}"
    );
    for (name, job) in release["jobs"].as_object().unwrap() {
        for s in job["steps"].as_array().into_iter().flatten() {
            let u = s["uses"].as_str().unwrap_or("");
            assert!(
                !(u.starts_with("actions/cache/save@")
                    && s["with"]["key"]
                        .as_str()
                        .is_some_and(|k| k.starts_with("ios-engine-"))),
                "release job {name} writes the iOS engine cache"
            );
        }
    }
}

/// `ci-green`'s verdict step, run on synthetic upstream results: a skip the
/// plan deselected passes, a skip it did not deselect fails, a failure fails.
/// The first version read `.key` inside `$d | contains(...)` and errored on
/// every pull request that skipped a job (docs probe run 51937659647).
#[test]
fn ci_green_accepts_only_the_skips_the_plan_deselected() {
    let doc = read_workflow("rust-ci.yml");
    let run = doc["jobs"]["ci-green"]["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| s["name"].as_str() == Some("Assert every upstream job succeeded"))
        .and_then(|s| s["run"].as_str())
        .expect("ci-green's verdict step")
        .to_string();
    if std::process::Command::new("jq")
        .arg("--version")
        .output()
        .is_err()
    {
        panic!("jq is not installed; ci-green's verdict needs it (brew install jq / apt-get install jq)");
    }
    let verdict = |needs: &str, deselected: &str| -> bool {
        std::process::Command::new("bash")
            .arg("-c")
            .arg(&run)
            .env("NEEDS_JSON", needs)
            .env("DESELECTED", deselected)
            .output()
            .expect("run bash")
            .status
            .success()
    };
    let ok = r#"{"plan":{"result":"success"},"test-sky":{"result":"success"},"macos-runtime":{"result":"skipped"}}"#;
    assert!(verdict(ok, "macos-runtime"), "a deselected skip passes");
    assert!(!verdict(ok, ""), "a skip the plan did not deselect fails");
    assert!(
        !verdict(ok, "macos-runtime-2"),
        "a near name is not a match"
    );
    let bad = r#"{"plan":{"result":"success"},"test-sky":{"result":"failure"}}"#;
    assert!(
        !verdict(bad, "test-sky"),
        "a failure fails even when deselected"
    );
}

/// `verify-ci-green` only waits for the per-commit ci-green. Started with the
/// gates it held a runner idle for 46 min (release run 51937605338) while the
/// gates queued for runners. It must start after the proofs are assembled,
/// and `release:` must still need it.
#[test]
fn verify_ci_green_waits_at_the_end_of_the_run() {
    let doc = read_workflow("release.yml");
    let v = &doc["jobs"]["verify-ci-green"];
    assert_eq!(
        v["needs"].as_str(),
        Some("suite-verdict"),
        "verify-ci-green: {v}"
    );
    let rel = doc["jobs"]["release"]["needs"]
        .as_array()
        .expect("release needs");
    assert!(
        rel.iter().any(|n| n == "verify-ci-green"),
        "release must need verify-ci-green"
    );
}

/// The key a command is matched by across rust-ci and the release: the
/// normalised command without the flags that only split one command's work
/// across jobs (`--shard=k/n`, nextest's `--partition` and `-E` filter).
fn reuse_key_of(cmd: &str) -> String {
    // `${{ matrix.x }}` holds spaces: make it one token first.
    let mut flat = String::new();
    let mut rest = cmd;
    while let Some(at) = rest.find("${{") {
        flat.push_str(&rest[..at]);
        let end = rest[at..]
            .find("}}")
            .map(|e| at + e + 2)
            .unwrap_or(rest.len());
        flat.push_str("EXPR");
        rest = &rest[end..];
    }
    flat.push_str(rest);
    let mut out: Vec<&str> = Vec::new();
    let mut it = flat.split_whitespace().peekable();
    while let Some(w) = it.next() {
        if w.starts_with("--shard=") {
            continue;
        }
        if w == "--partition" {
            it.next();
            continue;
        }
        if w == "-E" {
            // the filter is one quoted argument, possibly with spaces
            let mut f = it.next().unwrap_or("").to_string();
            while !(f.ends_with('"') && f.len() > 1) {
                match it.next() {
                    Some(n) => f = format!("{f} {n}"),
                    None => break,
                }
            }
            continue;
        }
        out.push(w);
    }
    out.join(" ")
}

/// The commands of one `run:` body, with the release's corpus loop
/// (`for g in a b; do … xtask -- "$g"; done`) expanded and the shell lines
/// that run nothing (`set`, `echo`, `do`, `done`) left out.
fn commands_of(run: &str) -> Vec<String> {
    let cmds = normalised_commands(run);
    let mut out = Vec::new();
    let mut loop_items: Option<Vec<String>> = None;
    for c in cmds {
        if let Some(rest) = c.strip_prefix("for g in ") {
            let items = rest.trim_end_matches("; do").trim_end_matches(';').trim();
            loop_items = Some(items.split_whitespace().map(str::to_string).collect());
            continue;
        }
        if c == "done" {
            loop_items = None;
            continue;
        }
        if c.starts_with("set ") || c.starts_with("echo ") || c == "do" {
            continue;
        }
        match &loop_items {
            Some(items) if c.contains("\"$g\"") => {
                for g in items {
                    out.push(c.replace("\"$g\"", g));
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// A release step that stands on rust-ci (`if: needs.ci-reuse.outputs.<g> !=
/// 'true'`) may skip ONLY commands the rust-ci jobs of its group run on the
/// same tree (scripts/ci/rust-ci-reuse.json): every command of the step, by
/// its split-insensitive key, is a command of those jobs, or a command whose
/// listed rust-ci equivalents all are. The sky tests are split two ways in
/// rust-ci (the heavy filter and its complement), so both halves must run.
/// A tag run and a cold dispatch never reuse (`REUSE_ALLOWED`).
#[test]
fn release_reuses_rust_ci_only_for_the_same_commands() {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let spec: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("scripts/ci/rust-ci-reuse.json")).expect("map"),
    )
    .expect("map parses");
    let release = read_workflow("release.yml");
    let rust_ci = read_workflow("rust-ci.yml");
    assert_eq!(
        release["env"]["REUSE_ALLOWED"].as_str(),
        Some("${{ (startsWith(github.ref, 'refs/tags/v') || inputs.cold) && 'false' || 'true' }}"),
        "a tag run and a cold dispatch must reuse nothing"
    );
    let reuse_job = &release["jobs"]["ci-reuse"];
    assert!(
        job_runs(reuse_job).contains("--allowed \"$REUSE_ALLOWED\""),
        "ci-reuse must pass REUSE_ALLOWED to scripts/ci/rust-ci-reuse.py"
    );
    let groups = spec["groups"].as_object().expect("groups");
    let equivalent = spec["equivalent"].as_object().expect("equivalent");
    let mut guarded = 0;
    for (gname, gjobs) in groups {
        let mut have: std::collections::BTreeSet<String> = Default::default();
        for j in gjobs.as_array().expect("job list") {
            let j = j.as_str().unwrap();
            let job = &rust_ci["jobs"][j];
            assert!(
                job.is_object(),
                "rust-ci.yml has no job `{j}` (group {gname})"
            );
            for step in job["steps"].as_array().into_iter().flatten() {
                if let Some(r) = step["run"].as_str() {
                    have.extend(commands_of(r).iter().map(|c| reuse_key_of(c)));
                }
            }
            assert!(
                reuse_job["outputs"][gname.as_str()].is_string(),
                "ci-reuse has no output `{gname}`"
            );
        }
        let guard = format!("needs.ci-reuse.outputs.{gname} != 'true'");
        for (jname, job) in release["jobs"].as_object().unwrap() {
            for step in job["steps"].as_array().into_iter().flatten() {
                if !step["if"].as_str().is_some_and(|c| c.contains(&guard)) {
                    continue;
                }
                guarded += 1;
                let Some(r) = step["run"].as_str() else {
                    continue;
                };
                for c in commands_of(r) {
                    // Tool installs and CI helpers test nothing.
                    if c.starts_with("curl ") || c.contains("scripts/ci/") {
                        continue;
                    }
                    let k = reuse_key_of(&c);
                    let covered = have.contains(&k)
                        || equivalent
                            .get(&k)
                            .and_then(|v| v.as_array())
                            .is_some_and(|v| {
                                v.iter().all(|e| have.contains(e.as_str().unwrap_or("")))
                            });
                    assert!(
                        covered,
                        "release `{jname}` skips `{c}` when rust-ci group `{gname}` is green, \
                         but no job of that group runs it (key `{k}`)"
                    );
                }
                if gname == "sky" && r.contains("nextest run") {
                    let sky_runs: Vec<String> = ["test-sky", "test-sky-heavy"]
                        .iter()
                        .flat_map(|j| {
                            rust_ci["jobs"][*j]["steps"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|s| s["run"].as_str().map(str::to_string))
                                .collect::<Vec<_>>()
                        })
                        .collect();
                    assert!(
                        sky_runs.iter().any(|r| r.contains("-E \"not ($SKY_HEAVY_TESTS)\""))
                            && sky_runs.iter().any(|r| r.contains("-E \"$SKY_HEAVY_TESTS\"")),
                        "rust-ci must run both halves of the sky tests for the release to stand on them"
                    );
                }
            }
        }
    }
    assert!(guarded >= 10, "found only {guarded} guarded release steps");
    // rust-ci writes the verdict the reuse reads, after every job is green.
    let green = &rust_ci["jobs"]["ci-green"];
    let names: Vec<&str> = green["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap_or(""))
        .collect();
    let assert_at = names
        .iter()
        .position(|n| *n == "Assert every upstream job succeeded")
        .expect("ci-green asserts its upstream jobs");
    let record_at = names
        .iter()
        .position(|n| *n == "Record the verdict for a release check of this tree")
        .expect("ci-green records the verdict");
    assert!(
        record_at > assert_at,
        "the verdict is recorded only after the assertion"
    );
}

/// The artifact client fails at once on a DNS error (`ENOTFOUND`) and does not
/// retry it (#507: release run 52169856232). So every upload in the release
/// and rust-ci workflows is tried once more on failure, except in the jobs
/// whose tests forbid any `continue-on-error` (security scans, fuzzers).
#[test]
fn every_upload_is_retried_once_on_failure() {
    for file in ["release.yml", "rust-ci.yml"] {
        let doc = read_workflow(file);
        for (name, job) in doc["jobs"].as_object().unwrap() {
            if is_security_job(name, job) || name.starts_with("gate-fuzz-") {
                continue;
            }
            let steps: Vec<&serde_json::Value> =
                job["steps"].as_array().into_iter().flatten().collect();
            for (i, s) in steps.iter().enumerate() {
                if !s["uses"]
                    .as_str()
                    .is_some_and(|u| u.starts_with("actions/upload-artifact@"))
                {
                    continue;
                }
                if s["name"]
                    .as_str()
                    .is_some_and(|n| n.starts_with("Retry the upload once"))
                {
                    continue;
                }
                let id = s["id"].as_str().unwrap_or_else(|| {
                    panic!(
                        "{file}: `{name}` upload step {} has no id for its retry",
                        i + 1
                    )
                });
                assert_eq!(
                    s["continue-on-error"],
                    serde_json::json!(true),
                    "{file}: `{name}` {id}"
                );
                let next = steps
                    .get(i + 1)
                    .unwrap_or_else(|| panic!("{file}: `{name}` {id}: no retry"));
                assert!(
                    next["if"]
                        .as_str()
                        .is_some_and(|c| c.contains(&format!("steps.{id}.outcome == 'failure'"))),
                    "{file}: `{name}`: the step after {id} must retry it on failure"
                );
                assert!(
                    next["continue-on-error"].is_null(),
                    "{file}: `{name}`: the retry must not be soft"
                );
                assert_eq!(
                    next["uses"], s["uses"],
                    "{file}: `{name}`: the retry uploads the same way"
                );
                let mut w = next["with"].clone();
                assert_eq!(
                    w["overwrite"],
                    serde_json::json!(true),
                    "{file}: `{name}`: retry overwrites"
                );
                w.as_object_mut().unwrap().remove("overwrite");
                let mut orig = s["with"].clone();
                orig.as_object_mut().unwrap().remove("overwrite");
                assert_eq!(
                    w, orig,
                    "{file}: `{name}`: the retry uploads the same files"
                );
            }
        }
    }
}

// ── CI round 4 (docs/plans/2026-12-28-ci-round-4.md): runner contention ─────

/// The release check's concurrency, as problems over a parsed release.yml.
fn release_concurrency_problems(doc: &serde_json::Value) -> Vec<String> {
    let mut p = Vec::new();
    let c = &doc["concurrency"];
    let group = c["group"].as_str().unwrap_or("");
    if !group.contains("github.ref") {
        p.push(format!(
            "the group `{group}` is not per ref: every check queues behind every other, \
             and GitHub keeps one pending run per group, cancelling the rest"
        ));
    }
    if c["cancel-in-progress"].as_str()
        != Some("${{ github.event_name == 'workflow_dispatch' && !startsWith(github.ref, 'refs/tags/') }}")
    {
        p.push(format!(
            "cancel-in-progress must be exactly `${{{{ github.event_name == 'workflow_dispatch' && \
             !startsWith(github.ref, 'refs/tags/') }}}}` (a newer dispatch on a branch supersedes \
             an older one; nothing on a tag ref is cancelled, not even by a dispatch on the tag, \
             which shares the tag run's group), found {}",
            c["cancel-in-progress"]
        ));
    }
    let guard = doc["jobs"]["reuse-proofs"]["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["run"].as_str())
        .any(|r| {
            r.contains("scripts/ci/one-check-per-tree.py")
                && r.contains("--event")
                && r.contains("--ref \"$GITHUB_REF\"")
                && r.contains("--reuse-allowed \"$REUSE_ALLOWED\"")
        });
    if !guard {
        p.push("reuse-proofs does not run scripts/ci/one-check-per-tree.py".into());
    }
    if doc["jobs"]["reuse-proofs"].get("needs").is_some() {
        p.push("reuse-proofs has `needs:`; the per-tree guard must run at minute 0".into());
    }
    p
}

/// A newer dispatch on a ref supersedes the older check, a tag run is never
/// cancelled, and a second check of the same tree on another ref defers to
/// the first (scripts/ci/one-check-per-tree.py).
#[test]
fn a_release_check_is_one_per_ref_and_a_tag_run_is_never_cancelled() {
    let doc = read_workflow("release.yml");
    let p = release_concurrency_problems(&doc);
    assert!(p.is_empty(), "{}", p.join("\n"));
    // The check catches the global group and a cancel that reaches tags.
    let mut global = doc.clone();
    global["concurrency"]["group"] = serde_json::json!("release");
    assert!(!release_concurrency_problems(&global).is_empty());
    let mut tags = doc.clone();
    tags["concurrency"]["cancel-in-progress"] = serde_json::json!(true);
    assert!(!release_concurrency_problems(&tags).is_empty());
    // A dispatch on a tag ref shares the tag run's group: it must not cancel.
    let mut tag_dispatch = doc.clone();
    tag_dispatch["concurrency"]["cancel-in-progress"] =
        serde_json::json!("${{ github.event_name == 'workflow_dispatch' }}");
    assert!(!release_concurrency_problems(&tag_dispatch).is_empty());
}

/// The release's fan-in, as problems over a parsed release.yml.
fn fan_in_problems(doc: &serde_json::Value) -> Vec<String> {
    let mut p = Vec::new();
    let sv = &doc["jobs"]["suite-verdict"];
    let steps: Vec<&serde_json::Value> = sv["steps"].as_array().into_iter().flatten().collect();
    for s in &steps {
        let uses = s["uses"].as_str().unwrap_or("");
        if uses == "./.github/actions/gate-setup"
            || uses.contains("rust-toolchain")
            || uses.contains("rust-cache")
        {
            p.push(format!(
                "suite-verdict sets up a toolchain ({uses}); it must compile nothing"
            ));
        }
        let run = s["run"].as_str().unwrap_or("");
        if run.lines().any(|l| l.contains("cargo ")) {
            p.push(format!("suite-verdict runs cargo: {run}"));
        }
    }
    let needs: Vec<&str> = sv["needs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_str())
        .collect();
    if !needs.contains(&"verdict-tools") {
        p.push("suite-verdict does not need verdict-tools".into());
    }
    // The hash comes from verdict-tools' job output, not from the artifact
    // that carries the binary.
    let checks_sha = steps.iter().any(|s| {
        s["env"]["WANT"].as_str() == Some("${{ needs.verdict-tools.outputs.sha256 }}")
            && s["run"]
                .as_str()
                .is_some_and(|r| r.contains("sha256sum -c"))
    });
    if !checks_sha {
        p.push(
            "suite-verdict does not check the xtask against verdict-tools' SHA-256 output".into(),
        );
    }
    // A re-run of suite-verdict alone must still find the binary.
    if steps.iter().any(|s| {
        s["with"]["name"]
            .as_str()
            .is_some_and(|n| n.starts_with("verdict-xtask") && n.contains("run_attempt"))
    }) {
        p.push(
            "suite-verdict reads a per-attempt verdict-xtask; a re-run of it alone fails".into(),
        );
    }
    let vt = &doc["jobs"]["verdict-tools"];
    if vt.get("needs").is_some() {
        p.push("verdict-tools has `needs:`; it builds at minute 0".into());
    }
    let builds = vt["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["run"].as_str())
        .any(|r| {
            r.contains("cargo build --release --locked")
                && r.contains("-p xtask")
                && r.contains("sha256sum \"$bin\"")
                && r.contains("sha256=$1")
        });
    if !builds {
        p.push(
            "verdict-tools does not build the release xtask from this checkout and hash it".into(),
        );
    }
    if vt["outputs"]["sha256"].as_str() != Some("${{ steps.build.outputs.sha256 }}") {
        p.push("verdict-tools does not publish the xtask SHA-256 as a job output".into());
    }
    p
}

/// `suite-verdict` sits on the critical path at the end of the run, so it
/// compiles nothing: `verdict-tools` builds xtask at minute 0 of the same run
/// and the fan-in checks the binary's SHA-256 (release run 52210917791: 4.0
/// min with gate-setup and a `cargo run`).
#[test]
fn the_release_fan_in_compiles_nothing() {
    let doc = read_workflow("release.yml");
    let p = fan_in_problems(&doc);
    assert!(p.is_empty(), "{}", p.join("\n"));
    let mut bad = doc.clone();
    bad["jobs"]["suite-verdict"]["steps"]
        .as_array_mut()
        .unwrap()
        .insert(
            1,
            serde_json::json!({"uses": "./.github/actions/gate-setup"}),
        );
    assert!(
        !fan_in_problems(&bad).is_empty(),
        "a set-up step in the fan-in is caught"
    );
}

/// Jobs that read `reuse-proofs-<attempt>` without `needs: reuse-proofs`.
fn late_queued_problems(doc: &serde_json::Value) -> (Vec<String>, usize) {
    let mut p = Vec::new();
    let mut readers = 0;
    for (name, job) in doc["jobs"].as_object().unwrap() {
        let needs: Vec<String> = match &job["needs"] {
            serde_json::Value::String(s) => vec![s.clone()],
            serde_json::Value::Array(a) => a
                .iter()
                .filter_map(|n| n.as_str().map(str::to_string))
                .collect(),
            _ => vec![],
        };
        if needs.iter().any(|n| n == "reuse-proofs") {
            p.push(format!(
                "{name} needs reuse-proofs, so it is queued behind every job created at minute 0"
            ));
        }
        let steps: Vec<&serde_json::Value> =
            job["steps"].as_array().into_iter().flatten().collect();
        for (i, s) in steps.iter().enumerate() {
            let reads = s["uses"]
                .as_str()
                .is_some_and(|u| u.starts_with("actions/download-artifact@"))
                && s["with"]["name"]
                    .as_str()
                    .is_some_and(|n| n == "reuse-proofs");
            if !reads {
                continue;
            }
            readers += 1;
            let wait = steps[..i].iter().find(|e| {
                e["run"].as_str().is_some_and(|r| {
                    r.contains("scripts/ci/await-run-artifact.sh") && r.contains("\"reuse-proofs\"")
                })
            });
            let Some(wait) = wait else {
                p.push(format!(
                    "{name} downloads the reuse candidates without awaiting them first"
                ));
                continue;
            };
            // Round 5: a queued reuse-proofs lets the job go on without the
            // candidates (`--or-none`), and the download runs only when the
            // wait found them, so waiters never hold the runners it needs.
            let id = wait["id"].as_str().unwrap_or("");
            let run = wait["run"].as_str().unwrap_or("");
            let cond = s["if"].as_str().unwrap_or("");
            // #545: `--all` (a tag, a cold dispatch) reuses no proof, so the
            // wait (up to its 3-minute queued bound: 194 s on the v0.35.3 tag
            // run) is skipped there.
            if wait["if"].as_str() != Some("env.FALSIFIER_MODE != '--all'") {
                p.push(format!(
                    "{name}: the reuse wait must be `if: env.FALSIFIER_MODE != '--all'`: \
                     an --all run reuses no proof and must not wait for candidates"
                ));
            }
            if id.is_empty()
                || !run.contains("await-run-artifact.sh --or-none \"reuse-proofs\"")
                || cond != format!("steps.{id}.outputs.found == 'true'")
            {
                p.push(format!(
                    "{name}: the reuse wait must be `--or-none` with an id, and the download \
                     must be `if: steps.<id>.outputs.found == 'true'` (found `{cond}`)"
                ));
            }
        }
    }
    (p, readers)
}

/// A proving job reads this run's reuse candidates by artifact, after
/// awaiting them, not by `needs:`: a job with `needs:` is created only when
/// its dependency ends and joins the end of the runner queue (release run
/// 52210917791: created at 0.7 min, started at 6.6 to 11.3).
#[test]
fn proving_jobs_are_queued_at_minute_zero() {
    let doc = read_workflow("release.yml");
    let (p, readers) = late_queued_problems(&doc);
    assert!(p.is_empty(), "{}", p.join("\n"));
    assert!(
        readers >= 20,
        "found {readers} reader(s) of the reuse candidates: the parse is wrong"
    );
    let mut bad = doc.clone();
    bad["jobs"]["gate-emit-diff"]["needs"] = serde_json::json!("reuse-proofs");
    assert!(
        !late_queued_problems(&bad).0.is_empty(),
        "a `needs: reuse-proofs` is caught"
    );
    let mut bad = doc.clone();
    for s in bad["jobs"]["gate-emit-diff"]["steps"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
    {
        if s["with"]["name"].as_str() == Some("reuse-proofs") {
            s.as_object_mut().unwrap().remove("if");
        }
    }
    assert!(
        late_queued_problems(&bad)
            .0
            .iter()
            .any(|p| p.contains("gate-emit-diff") && p.contains("--or-none")),
        "an unconditional download of the reuse candidates is caught"
    );
    let mut bad = doc.clone();
    for s in bad["jobs"]["gate-emit-diff"]["steps"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
    {
        if s["id"].as_str() == Some("reuse-wait") {
            s.as_object_mut().unwrap().remove("if");
        }
    }
    assert!(
        late_queued_problems(&bad)
            .0
            .iter()
            .any(|p| p.contains("gate-emit-diff") && p.contains("FALSIFIER_MODE")),
        "a reuse wait that also runs on an --all run is caught"
    );
    // The on-device leg needs nothing at all and proves nothing.
    let od = &doc["jobs"]["gate-ai-device-ondevice"];
    assert!(od.get("needs").is_none(), "gate-ai-device-ondevice: {od}");
    assert!(
        od.get("strategy").is_none(),
        "gate-ai-device-ondevice is one job"
    );
}

/// Round 5 (docs/plans/2026-12-28-ci-round-5.md): gate-reproducible-build and
/// gate-image read only the sky-linux-x64 archive, so neither waits for the
/// whole `build` matrix (its macOS leg waited for one of five macOS slots and
/// set the last 3.6 min of release run 52235828602). The reproducible build
/// rebuilds first and then waits for the archive with
/// scripts/ci/await-run-artifact.sh, naming the Linux leg's job exactly as
/// GitHub names a matrix job (its non-empty values, in order).
fn linux_archive_problems(doc: &serde_json::Value) -> Vec<String> {
    let mut p = Vec::new();
    let needs = |job: &serde_json::Value| -> Vec<String> {
        match &job["needs"] {
            serde_json::Value::String(s) => vec![s.clone()],
            v => v
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect(),
        }
    };
    let leg = doc["jobs"]["build"]["strategy"]["matrix"]["include"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| m["artifact"].as_str() == Some("sky-linux-x64"));
    let Some(leg) = leg else {
        return vec!["build has no sky-linux-x64 leg".into()];
    };
    let value = |k: &str| match &leg[k] {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        _ => String::new(),
    };
    let name = format!(
        "build ({}, {}, {}, {})",
        value("os"),
        value("artifact"),
        value("rust-target"),
        value("timeout")
    );
    let await_line = format!("--after-job \"sky-linux-x64\" 35 \"{name}\"");
    for job_name in ["gate-reproducible-build", "gate-image"] {
        let job = &doc["jobs"][job_name];
        if needs(job).iter().any(|n| n == "build") {
            p.push(format!("{job_name}: needs `build` (the whole matrix)"));
        }
        let steps: Vec<&serde_json::Value> =
            job["steps"].as_array().into_iter().flatten().collect();
        let at = |pred: &dyn Fn(&serde_json::Value) -> bool| steps.iter().position(|s| pred(s));
        let wait = at(&|s| {
            s["run"].as_str().is_some_and(|r| {
                r.contains("scripts/ci/await-run-artifact.sh") && r.contains(&await_line)
            })
        });
        let download = at(&|s| {
            s["uses"]
                .as_str()
                .is_some_and(|u| u.starts_with("actions/download-artifact"))
                && s["with"]["name"].as_str() == Some("sky-linux-x64")
        });
        match (wait, download) {
            (Some(w), Some(d)) if w < d => {}
            _ => p.push(format!(
                "{job_name}: must run await-run-artifact.sh {await_line} before it downloads sky-linux-x64"
            )),
        }
        if job_name == "gate-reproducible-build" {
            let rebuild = at(&|s| {
                s["run"]
                    .as_str()
                    .is_some_and(|r| r.contains("scripts/ci/build-release-sky.sh"))
            });
            if !matches!((rebuild, wait), (Some(r), Some(w)) if r < w) {
                p.push(format!(
                    "{job_name}: the second build must run before the wait for the archive"
                ));
            }
        } else if needs(job) != ["gate-reproducible-build"] {
            p.push(format!(
                "{job_name}: needs {:?}, want [gate-reproducible-build]",
                needs(job)
            ));
        }
    }
    // A re-run of the Linux leg alone re-runs `release:` (it needs `build`)
    // and not these gates: `release:` must publish only the archive the
    // reproducible build checked.
    let repro_out = doc["jobs"]["gate-reproducible-build"]["outputs"]["archive-sha256"]
        .as_str()
        .unwrap_or("");
    if !repro_out.contains("steps.compare.outputs.archive-sha256") {
        p.push("gate-reproducible-build: no archive-sha256 output".into());
    }
    let release_checks = doc["jobs"]["release"]["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|s| {
            s["env"]["CHECKED"].as_str()
                == Some("${{ needs.gate-reproducible-build.outputs.archive-sha256 }}")
                && s["run"]
                    .as_str()
                    .is_some_and(|r| r.contains("sha256sum release/sky-linux-x64.tar.gz"))
        });
    if !release_checks {
        p.push("release: does not check the archive against gate-reproducible-build".into());
    }
    p
}

#[test]
fn the_linux_archive_gates_do_not_wait_for_the_whole_build_matrix() {
    let doc = read_workflow("release.yml");
    let bad = linux_archive_problems(&doc);
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    let mut m = doc.clone();
    m["jobs"]["gate-reproducible-build"]["needs"] = "build".into();
    assert!(
        linux_archive_problems(&m)
            .iter()
            .any(|p| p.contains("needs `build`")),
        "a `needs: build` went unnoticed"
    );
    let mut m = doc.clone();
    m["jobs"]["build"]["strategy"]["matrix"]["include"][0]["timeout"] = 31.into();
    assert!(
        linux_archive_problems(&m)
            .iter()
            .any(|p| p.contains("before it downloads sky-linux-x64")),
        "a renamed Linux leg went unnoticed"
    );
    let mut m = doc.clone();
    let steps = m["jobs"]["gate-reproducible-build"]["steps"]
        .as_array_mut()
        .unwrap();
    let r = steps
        .iter()
        .position(|s| {
            s["run"]
                .as_str()
                .is_some_and(|r| r.contains("build-release-sky.sh"))
        })
        .unwrap();
    let step = steps.remove(r);
    steps.push(step);
    assert!(
        linux_archive_problems(&m)
            .iter()
            .any(|p| p.contains("second build must run before")),
        "a rebuild after the wait went unnoticed"
    );
    let mut m = doc.clone();
    for s in m["jobs"]["release"]["steps"].as_array_mut().unwrap() {
        if s["env"]["CHECKED"].is_string() {
            s["env"]["CHECKED"] = "".into();
        }
    }
    assert!(
        linux_archive_problems(&m)
            .iter()
            .any(|p| p.contains("release: does not check")),
        "a release that publishes an unchecked archive went unnoticed"
    );
}

/// #533: the per-commit conformance step checks the case count. It runs
/// `conformance.sh --json` and hands the manifest to `xtask
/// conformance-count`, which applies the harness gate's own verdict
/// (CONFORMANCE_EXPECTED). Before, the count was compared only in the release
/// and nightly tiers, so a suite that gained cases merged green.
#[test]
fn the_per_commit_conformance_step_checks_the_case_count() {
    let doc = read_workflow("rust-ci.yml");
    let steps = doc["jobs"]["behaviour-docs"]["steps"]
        .as_array()
        .expect("behaviour-docs has steps");
    let runs: Vec<&str> = steps
        .iter()
        .filter_map(|s| s["run"].as_str())
        .filter(|r| r.contains("scripts/conformance.sh"))
        .collect();
    assert_eq!(
        runs.len(),
        1,
        "one conformance step in behaviour-docs: {runs:#?}"
    );
    let run = runs[0];
    let lines: Vec<&str> = run.lines().map(str::trim).collect();
    let suite = lines
        .iter()
        .position(|l| l.contains("scripts/conformance.sh --json \"$RUNNER_TEMP/conformance.json\""))
        .unwrap_or_else(|| panic!("the conformance run writes its manifest:\n{run}"));
    let count = lines
        .iter()
        .position(|l| l.contains("-p xtask -- conformance-count \"$RUNNER_TEMP/conformance.json\""))
        .unwrap_or_else(|| panic!("the step checks the case count of that manifest:\n{run}"));
    assert!(
        suite < count,
        "the count is checked after the suites run:\n{run}"
    );
    // Every line of a `run:` block runs under `bash -e`: a red suite stops the
    // step before the count, and a wrong count fails it.
    assert!(
        !run.contains("|| true") && !run.contains("set +e"),
        "the conformance step must fail on either check:\n{run}"
    );
}

/// Every test in an `integration`-tagged runtime file is selected by the
/// `-run` pattern of the PostgreSQL job in rust-ci and in the release gate.
/// The pattern was `Postgres`, so `TestPgListParam_*`, `TestPgIntCast_*` and
/// the #535 `TestPgSecretParameterIsRefused` were never run in CI.
#[test]
fn every_postgres_integration_test_is_selected_in_ci() {
    const RUN: &str = "go test -tags integration ./rt/ -run 'Postgres|^TestPg' -v";
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    for wf in ["rust-ci.yml", "release.yml"] {
        let text = std::fs::read_to_string(root.join(".github/workflows").join(wf)).unwrap();
        let runs: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("go test -tags integration ./rt/"))
            .collect();
        assert!(!runs.is_empty(), "{wf} runs the integration tests");
        for l in runs {
            assert!(l.contains(RUN), "{wf}: `{}` must use `{RUN}`", l.trim());
        }
    }
    let mut missed = Vec::new();
    for e in std::fs::read_dir(root.join("runtime-go/rt"))
        .unwrap()
        .flatten()
    {
        let p = e.path();
        let src = std::fs::read_to_string(&p).unwrap_or_default();
        if !p.to_string_lossy().ends_with("_test.go")
            || !src.lines().any(|l| l.trim() == "//go:build integration")
        {
            continue;
        }
        for l in src.lines() {
            let Some(rest) = l.strip_prefix("func Test") else {
                continue;
            };
            let name = format!("Test{}", rest.split('(').next().unwrap_or(""));
            if !name.contains("Postgres") && !name.starts_with("TestPg") {
                missed.push(format!("{}: {name}", p.display()));
            }
        }
    }
    assert!(
        missed.is_empty(),
        "integration tests CI never selects: {missed:#?}"
    );
}
