//! A live test may not decide on its own to do nothing.
//!
//! # What this is for
//!
//! Fourteen tests in `crates/sky/src/db_shared/live_tests.rs` cover the shared
//! PostgreSQL cluster's security boundary — "app A's credentials cannot reach
//! app B's database" among them. Each ended its environment probe with
//! `eprintln!(…); return;`. libtest captures `eprintln!` and prints the capture
//! only for tests that FAILED, so with a cluster and without one they printed
//! the same verdict line, differing in the wall clock and nothing else:
//!
//! ```text
//! test result: ok. 14 passed; 0 failed; 0 ignored; 0 measured; 167 filtered out; finished in 0.02s
//! test result: ok. 14 passed; 0 failed; 0 ignored; 0 measured; 167 filtered out; finished in 18.29s
//! ```
//!
//! `test-rest` is the only CI job that runs `cargo test --workspace` and it
//! installed no PostgreSQL, so the top line is what CI saw, every time.
//!
//! Four files had already worked this out and each grown its own `fn skip()`
//! writing to real stderr — the same six lines, four times, with one of them
//! carrying the comment "`integration-postgres` was green for months while
//! every live supervisor test in it skipped". That is the lesson learnt and
//! applied by hand, in four places, while fourteen other tests did not have it.
//! A convention that has to be remembered is not a mechanism.
//!
//! # The rules
//!
//! Each is a shape that has actually shipped in this repository, not a
//! hypothetical. They are deliberately about SHAPE rather than intent: a rule
//! that needs a judgement call is one somebody talks their way past.
//!
//! # What this does NOT catch
//!
//! A test that probes for an environment with a helper whose name is not in
//! [`PROBES`], and returns without printing anything at all, is invisible here —
//! there is nothing in the text to see. [`PROBES`] is therefore asserted to be
//! non-empty AND every entry asserted to still exist in the tree, so the list
//! rots loudly rather than quietly. Extending it is a one-line diff when the
//! next probe is written.

use std::path::{Path, PathBuf};

/// The one file allowed to define the skip mechanism.
const GATE_FILE: &str = "crates/sky/src/live_gate.rs";

/// This file. Every rule below has to name the shapes it forbids, so scanning
/// itself makes it report itself — a gate that fails on its own text is a gate
/// somebody deletes.
const SELF: &str = "crates/xtask/tests/live_tests_are_not_silently_skipped.rs";

/// Names by which a test asks whether a live environment is present. A test
/// body mentioning one of these is gating on the environment, and must do it
/// through the live gate.
const PROBES: &[&str] = &[
    "discover_pg_bins()",
    "find_pg_bin()",
    "postgres_is_discoverable(",
    "have_go()",
    "go_on_path()",
    "tool_on_path(",
];

/// A test body mentioning a probe satisfies the rule by mentioning one of
/// these: the gate itself, or a fixture constructor in the same file that is
/// gated internally.
const GATED_BY: &[&str] = &[
    "required(",
    "live_gate::",
    // `Fixture::new` / `fixture` in db_run_cluster_flow.rs and
    // db_cluster_flow.rs are deliberately NOT here: they return `Option` and
    // their callers do the gating, which rule 3 already sees directly. Listing
    // them would accept a call to a helper that gates nowhere.
    "provision_fixture(",
    // The two halves of the availability question, each gated internally and
    // each proved so by DELEGATES below. `provision_fixture` now reaches the
    // gate THROUGH them, which is why the chain has to be checked link by link
    // rather than only at its head.
    "pg_bins_or_gate(",
    "provision_or_gate(",
];

/// `Need::Network` is the one need the gate never enforces — an upstream that
/// is down is not a defect in this repository. That carve-out is exactly the
/// shape a future silent skip would be written in, so the sites that may use it
/// are listed rather than left to judgement. A third one is a reviewable diff.
const NETWORK_SITES: &[&str] = &[
    // `sky audit` fetches its pinned scanners and asks the Go and OSV
    // vulnerability databases; an upstream that is down is not a defect here.
    "crates/sky/tests/audit_flow.rs",
    "crates/sky/tests/cli_verb_flow.rs",
    "crates/sky/tests/ffi_verb_flow.rs",
    "crates/sky/tests/go_build_cache_flow.rs",
];

/// Where each delegating spelling in [`GATED_BY`] is proved to gate. See
/// `every_helper_that_satisfies_the_rule_by_delegation_gates_for_real`.
const DELEGATES: &[(&str, &str)] = &[
    (
        "provision_fixture",
        "crates/sky/src/db_shared/live_tests.rs",
    ),
    ("pg_bins_or_gate", "crates/sky/src/db_shared/live_tests.rs"),
    (
        "provision_or_gate",
        "crates/sky/src/db_shared/live_tests.rs",
    ),
];

/// The live gate's own contract test. It names every `Need` on purpose, so it
/// is exempt from the rules ABOUT `Need` — it is the thing that proves them.
const GATE_CONTRACT: &str = "crates/sky/tests/live_gate_contract.rs";

/// Tests that mention a probe for a reason that is not gating, with the reason
/// written down. Modelled on `workflows_parse.rs`'s
/// `NON_BLOCKING_PER_COMMIT_WORKFLOWS`: an exemption carries its justification
/// or it is a silent hole, and `every_probe_exemption_states_why` below asserts
/// both that the reason is real and that the test it names still exists.
const PROBE_NOT_A_GATE: &[(&str, &str, &str)] = &[(
    "crates/sky/tests/db_run_cluster_flow.rs",
    "an_explicit_dsn_alongside_embedded_refuses_to_run",
    "The claim is that `sky run` REFUSES an ambiguous [database] configuration, \
     which needs no cluster and no toolchain — the assertion is on the refusal \
     message and on `sky-out` not existing. `find_pg_bin()` appears only in the \
     cleanup, to stop a postmaster if the refusal failed to happen and one was \
     started anyway.",
)];

fn repo() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."))
}

/// Every `.rs` file under the Rust workspace's crates, as (repo-relative path,
/// contents). Generated trees are excluded; `target/` is enormous and none of
/// it is ours.
fn sources() -> Vec<(String, String)> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if p.is_dir() {
                if name != "target" && !name.starts_with('.') {
                    walk(&p, out);
                }
            } else if p.extension().and_then(|x| x.to_str()) == Some("rs") {
                out.push(p);
            }
        }
    }
    let root = repo().join("rust/crates");
    let mut files = Vec::new();
    walk(&root, &mut files);
    files.sort();
    files
        .into_iter()
        .map(|p| {
            let rel = p
                .strip_prefix(repo().join("rust"))
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            let text = std::fs::read_to_string(&p).unwrap_or_default();
            (rel, text)
        })
        .collect()
}

/// Split a file into `(test name, body)` for every `#[test]`. Crude on purpose:
/// a body runs to the next `\n}` at column zero, which is what `rustfmt`
/// guarantees for a top-level item and is enough to attribute a probe to a
/// test.
fn tests_in(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (i, _) in text.match_indices("#[test]") {
        let rest = &text[i..];
        let end = rest.find("\n}\n").map(|e| e + 3).unwrap_or(rest.len());
        let body = &rest[..end];
        let name = body
            .find("fn ")
            .map(|f| {
                let after = &body[f + 3..];
                after
                    .split(['(', '<', ' '])
                    .next()
                    .unwrap_or("<unnamed>")
                    .to_string()
            })
            .unwrap_or_else(|| "<unnamed>".into());
        out.push((name, body.to_string()));
    }
    out
}

/// The gate itself must exist where the rules say it does. Without this, a
/// rename turns every rule below into a check on nothing.
#[test]
fn the_live_gate_exists_and_the_probe_list_is_live() {
    assert!(
        repo().join("rust").join(GATE_FILE).is_file(),
        "{GATE_FILE} is missing — every rule in this file is then checking a \
         mechanism that does not exist"
    );
    assert!(
        !PROBES.is_empty(),
        "PROBES is empty; the probe rule inspects nothing"
    );
    let all: String = sources().iter().map(|(_, t)| t.as_str()).collect();
    for p in PROBES {
        assert!(
            all.contains(p),
            "the probe name `{p}` appears nowhere in the workspace. Either it was \
             renamed — in which case tests probing for a live environment under the \
             new name are no longer checked — or it is a typo that has been checking \
             nothing since it was written."
        );
    }
}

/// Rule 1 — the skip mechanism lives in exactly one place.
///
/// Four files had grown a private `fn skip()` with the same body. Four copies
/// of a convention is how fourteen tests came to be without it.
#[test]
fn no_file_defines_its_own_skip_helper() {
    let mut bad = Vec::new();
    for (path, text) in sources() {
        if path == GATE_FILE || path == SELF {
            continue;
        }
        if text.contains("fn skip(") {
            bad.push(path);
        }
    }
    assert!(
        bad.is_empty(),
        "these files define their own skip helper instead of using {GATE_FILE}:\n  {}\n\n\
         One mechanism, or it is a convention — and a convention is what fourteen \
         security tests were written without.",
        bad.join("\n  ")
    );
}

/// Rule 2 — a skip is never announced with `eprintln!`.
///
/// libtest captures it and prints the capture only for a test that FAILED, so
/// the announcement is invisible in precisely the runs it exists for.
#[test]
fn no_skip_is_announced_through_libtests_capture() {
    let mut bad = Vec::new();
    for (path, text) in sources() {
        if path == GATE_FILE
            || path == SELF
            || !path.contains("/tests/") && !path.contains("_tests.rs")
        {
            continue;
        }
        for (n, line) in text.lines().enumerate() {
            let l = line.to_lowercase();
            if l.contains("eprintln!") && (l.contains("skip") || l.contains("skipping")) {
                bad.push(format!("{path}:{}: {}", n + 1, line.trim()));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "a skip announced with `eprintln!` is announced into libtest's output \
         capture, which is printed only for tests that FAILED — so it says nothing \
         in exactly the runs where it matters:\n  {}\n\n\
         Use `live_gate::required(Need::…, <probe>)`, which fails by default and \
         writes to the process's own stderr when SKY_LIVE_TESTS=skip.",
        bad.join("\n  ")
    );
}

/// Rule 3 — a test that asks whether a live environment is present must ask
/// through the gate.
#[test]
fn every_test_that_probes_for_a_live_environment_goes_through_the_gate() {
    let mut bad = Vec::new();
    let mut checked = 0usize;
    for (path, text) in sources() {
        if path == GATE_FILE || path == SELF {
            continue;
        }
        for (name, body) in tests_in(&text) {
            if !PROBES.iter().any(|p| body.contains(p)) {
                continue;
            }
            checked += 1;
            let exempt = PROBE_NOT_A_GATE
                .iter()
                .any(|(f, t, _)| *f == path && *t == name);
            if !exempt && !GATED_BY.iter().any(|g| body.contains(g)) {
                bad.push(format!("{path}: {name}"));
            }
        }
    }
    assert!(
        checked >= 10,
        "only {checked} environment-probing test(s) found — the `#[test]` split is \
         wrong, and a rule that inspects nothing passes silently"
    );
    assert!(
        bad.is_empty(),
        "these tests decide for themselves whether their environment is present:\n  {}\n\n\
         Route the decision through `live_gate::required(Need::…, <probe>)`. A live \
         test that did not run has not passed, and `ok. 14 passed` said otherwise \
         for fourteen shared-cluster security tests in every CI job that ran them.",
        bad.join("\n  ")
    );
}

/// Rule 4 — the one need that is never enforced is used only where it was
/// agreed to be.
#[test]
fn the_network_carve_out_is_not_a_general_escape_hatch() {
    let mut found = Vec::new();
    for (path, text) in sources() {
        if path == GATE_FILE || path == SELF || path == GATE_CONTRACT {
            continue;
        }
        if text.contains("Need::Network") {
            found.push(path);
        }
    }
    found.sort();
    let mut want: Vec<String> = NETWORK_SITES.iter().map(|s| s.to_string()).collect();
    want.sort();
    assert_eq!(
        found, want,
        "`Need::Network` is the one need the live gate never enforces, so where it \
         is used is a decision and not a habit. Add the file to NETWORK_SITES with \
         the reason in the test's own comment, or gate on the thing that is really \
         missing."
    );
}

/// Rule 5 — an exemption carries its justification, and names something real.
///
/// `workflows_parse.rs` learnt this one first: an allowlist entry with an empty
/// reason is a silent exemption, which is the thing being prevented. A stale
/// entry is worse — it widens the hole it was carved for and reads like it is
/// still doing work.
#[test]
fn every_probe_exemption_states_why() {
    let files = sources();
    for (path, name, reason) in PROBE_NOT_A_GATE {
        assert!(
            reason.len() > 60,
            "`{path}: {name}` is exempted from the probe rule with no real reason \
             ({} chars). Write why the probe there is not a gate.",
            reason.len()
        );
        let Some((_, text)) = files.iter().find(|(p, _)| p == path) else {
            panic!("`{path}` is exempted but no such file exists — a stale exemption");
        };
        assert!(
            tests_in(text).iter().any(|(n, _)| n == name),
            "`{path}` has no test called `{name}`, but it is exempted from the probe \
             rule. Either it was renamed — in which case the test under the new name \
             is unchecked — or the exemption outlived what it was for."
        );
    }
}

/// Rule 6 — a helper that satisfies rule 3 by delegation must itself gate.
///
/// Rule 3 accepts `provision_fixture(…)` in a test body as evidence that the
/// test is gated, because the fixture constructor is where the probe lives.
/// That is only true while the constructor really does gate: strip the gate out
/// of `provision_fixture` and every caller still names it, so rule 3 stays
/// green over fourteen tests that once again decide for themselves. The
/// delegation is checked rather than assumed.
#[test]
fn every_helper_that_satisfies_the_rule_by_delegation_gates_for_real() {
    let files = sources();
    // Every entry of GATED_BY that is not the gate itself must appear here, so
    // adding a new delegating spelling forces a decision about where it is
    // proved rather than widening rule 3 by one line.
    for helper in GATED_BY {
        if *helper == "required(" || *helper == "live_gate::" {
            continue;
        }
        let name = helper.trim_end_matches('(');
        assert!(
            DELEGATES.iter().any(|(h, _)| *h == name),
            "`{helper}` is accepted by rule 3 as evidence that a test is gated, but \
             DELEGATES does not say where that gating lives, so nothing checks it."
        );
    }
    for (helper, path) in DELEGATES {
        let bare = helper.rsplit("::").next().unwrap_or(helper);
        let Some((_, text)) = files.iter().find(|(p, _)| p == path) else {
            panic!("`{path}` is named as the home of `{helper}` and does not exist");
        };
        let Some(at) = text.find(&format!("fn {bare}(")) else {
            panic!(
                "`{path}` is named as the home of `{helper}` but defines no \
                 `fn {bare}(` — a rename here silently un-checks every test that \
                 delegates to it"
            );
        };
        // The HELPER's own body, not the file's. A file-level check passes as
        // long as the live gate is named anywhere in it, and these files each
        // hold several gated tests alongside the helper — so stripping the gate
        // out of the helper alone left the file still mentioning it, and this
        // rule green over exactly the mutation it exists to catch.
        let rest = &text[at..];
        let body = &rest[..rest.find("\n}\n").map(|e| e + 3).unwrap_or(rest.len())];
        // The gate, or ANOTHER delegating helper whose own body this same loop
        // checks. `provision_fixture` reaches the gate through
        // `pg_bins_or_gate` / `provision_or_gate`, so the chain is verified
        // link by link — a helper may not point at itself, which would let a
        // cycle vouch for nothing.
        let via: Vec<&str> = DELEGATES
            .iter()
            .map(|(h, _)| *h)
            .filter(|h| *h != *helper && body.contains(&format!("{h}(")))
            .collect();
        assert!(
            body.contains("required(") || body.contains("live_gate::") || !via.is_empty(),
            "`{path}`'s `{helper}` is accepted by rule 3 as a gate, but its own body \
             names the live gate nowhere, and no other DELEGATES helper either. Every \
             test that delegates to it is unchecked, and the delegation is a claim with \
             nothing behind it."
        );
    }
    assert!(
        !DELEGATES.is_empty(),
        "DELEGATES is empty — this rule inspects nothing"
    );
}

/// Sites that START a cluster without routing the failure through the gate,
/// each with a reason.
///
/// The one legitimate case is a SECOND provision inside a test that already has
/// a cluster running: by then the environment has demonstrably provided one, so
/// a failure there is a defect in `provision_cluster` and must panic.
const UNGATED_CLUSTER_STARTS: &[(&str, &str)] = &[(
    "crates/sky/src/db_shared/live_tests.rs",
    "one site: the RE-provision inside \
     `an_app_is_refused_against_a_cluster_that_does_not_ask_for_a_password`, which runs \
     against a cluster the same test already started. The environment has answered by \
     then, so a failure is the code's.",
)];

/// Files that run `sky db start` and never need it to SUCCEED, each with a
/// reason.
///
/// The distinction is the whole point: a start whose failure is the assertion
/// cannot be gated, because gating it would skip the test it exists to be.
const CLI_START_WITHOUT_A_CLUSTER: &[(&str, &str)] = &[(
    "crates/sky/tests/db_provision_flow.rs",
    "its two `sky db start` invocations assert on DISCOVERY MESSAGES with an emptied \
     PATH — \"the provisioned cache is on the discovery path\" and \"a half-populated \
     cache reports no PostgreSQL binaries found\". Neither asserts the start succeeded, \
     and neither reaches initdb, so there is no postmaster for an exhausted host to \
     fail to start.",
)];

/// How many `provision_cluster(` call sites in `text` do NOT route their
/// failure through `provision_or_gate`.
///
/// The gated wrapper's OWN body is excised by span, not by a per-line pattern:
/// the call inside it reads `provision_cluster(opts)` and names nothing that
/// would distinguish it from any other call site. ONE derivation, used by both
/// the offence check and the staleness check — computing the staleness over the
/// raw text instead made every accounted entry look live for ever, because the
/// wrapper it is an exception to contains the very call being counted.
fn ungated_cluster_starts_in(text: &str) -> usize {
    let body = match text.find("fn provision_or_gate(") {
        Some(at) => {
            let rest = &text[at..];
            let end = rest.find("\n}\n").map(|e| at + e + 3).unwrap_or(text.len());
            format!("{}{}", &text[..at], &text[end..])
        }
        None => text.to_string(),
    };
    body.lines()
        .filter(|l| {
            let t = l.trim();
            !t.starts_with("//")
                && t.contains("provision_cluster(")
                && !t.contains("fn provision_cluster")
                && !t.contains("provision_or_gate")
        })
        .count()
}

/// A test that starts a cluster must route the failure through the gate.
///
/// # The defect
///
/// `provision_fixture` called `live_gate::required(Need::Postgres, false)` ONLY
/// inside the `else` of `discover_pg_bins()`. So availability was modelled as
/// BINARY DISCOVERY, and an unavailability the model does not contain could
/// never be counted.
///
/// Observed: a host whose 32 SysV shared-memory ids (`kern.sysv.shmmni`) were
/// all held by sibling processes. `discover_pg_bins()` succeeded, the gate was
/// bypassed, and thirteen of the fourteen shared-cluster SECURITY tests
/// panicked inside `initdb` with
/// `could not create shared memory segment: No space left on device`.
/// `SKY_LIVE_TESTS=skip` — which this module's own docs and `AGENTS.md` both
/// call the ONLY way to skip a live test — could not reach them, because the
/// code path that reads the mode was never entered. And thirteen red security
/// tests are indistinguishable from a real regression.
///
/// So: every `provision_cluster(` outside the gated wrapper is counted, and the
/// count is EXACT against an accounted table. A new one is a reviewable diff
/// rather than a fourth silent copy of the same mistake.
#[test]
fn every_cluster_start_routes_its_failure_through_the_gate() {
    let files = sources();
    let mut checked = 0usize;
    for (path, text) in &files {
        // TEST code only. `db_shared.rs` — the `sky db provision` implementation
        // itself — calls `provision_cluster` because it IS the verb; there is no
        // test to skip there, and an operator's failure must surface as a
        // failure.
        if path == SELF || !text.contains("#[test]") {
            continue;
        }
        let ungated = ungated_cluster_starts_in(text);
        if ungated == 0 {
            continue;
        }
        checked += 1;
        let allowed = UNGATED_CLUSTER_STARTS.iter().find(|(p, _)| p == path);
        assert!(
            allowed.is_some(),
            "`{path}` starts a cluster with `provision_cluster(` and does not route the \
             failure through `provision_or_gate`. An environment that cannot start a \
             postmaster then panics as though the code were wrong, and \
             `SKY_LIVE_TESTS=skip` cannot reach it. Route it, or add the file to \
             UNGATED_CLUSTER_STARTS with a reason."
        );
        assert_eq!(
            ungated, 1,
            "`{path}` has {ungated} ungated `provision_cluster(` call(s); \
             UNGATED_CLUSTER_STARTS accounts for exactly one. A second is not covered by \
             the first one's reason."
        );
    }
    // STALENESS, per entry and by PATH — not by count. Checked BEFORE the count
    // so the specific message wins.
    //
    // A count alone is satisfied when one entry goes stale and a new offender
    // appears in the same run: `checked` stays 1 and the gate passes over both.
    // That is precisely the defect the falsifier ledger carried — an accounted
    // table is itself a denominator, and a denominator nobody re-derives is the
    // shape this whole round exists to remove.
    for (path, reason) in UNGATED_CLUSTER_STARTS {
        // The SAME derivation the offence used — wrapper excised included.
        // Counting over the raw text would have made every entry look live for
        // ever, because `provision_or_gate`'s own body calls
        // `provision_cluster(opts)`: the accounting would then be checked
        // against the routing it was supposed to be an exception to.
        let still_offends = files
            .iter()
            .any(|(p, t)| p == path && ungated_cluster_starts_in(t) > 0);
        assert!(
            still_offends,
            "`{path}` is listed in UNGATED_CLUSTER_STARTS and no longer has an ungated \
             `provision_cluster(` call. An exclusion that outlives the thing it excused \
             is a hole nobody is holding open on purpose — delete the entry."
        );
        assert!(
            reason.trim().len() >= 80,
            "`{path}`: the reason is {} chars. \"it is fine\" is not a reason; say why a \
             failure there is the code's fault and not the machine's.",
            reason.trim().len()
        );
    }
    assert_eq!(
        checked,
        UNGATED_CLUSTER_STARTS.len(),
        "the scan found ungated cluster starts in {checked} file(s) and the table lists \
         {}. A file the scan cannot see means the scan broke.",
        UNGATED_CLUSTER_STARTS.len()
    );

    // The other spelling: a test file that drives the CLI verb rather than the
    // library. `provision_cluster(` cannot see `fx.sky(&["db", "start"])`, and
    // `db_cluster_flow.rs` and `db_run_cluster_flow.rs` both start clusters that
    // way — ten tests between them, all of which panicked with the postmaster's
    // shared-memory diagnostic under `SKY_LIVE_TESTS=skip`.
    //
    // This is a FILE-level rule, deliberately weaker than the one above: it
    // cannot tell a first start from a later one, so it asserts only that a file
    // which starts clusters knows the classifier exists. A file that forgets
    // entirely — the actual failure — goes red; a file that gates its first
    // start and not its fourth does not, and that limit is stated rather than
    // papered over.
    let mut cli_starters = 0usize;
    for (path, text) in &files {
        // INTEGRATION tests only — files under `tests/`, which are the ones
        // that spawn the `sky` BINARY. A `src/` file can contain the same
        // string as production argument-parsing (`db_provision.rs` matches
        // `"--shared"` because it is the code that reads the flag), and the
        // in-crate `src/db_shared/live_tests.rs` is already covered by the
        // `provision_cluster(` rule above.
        if path == SELF || !path.contains("/tests/") || !text.contains("#[test]") {
            continue;
        }
        // Both CLI spellings that reach `initdb`: `sky db start` and
        // `sky db provision --shared`. The second was found BY this rule —
        // `db_shared_flow.rs`'s only live test panicked with the postmaster's
        // diagnostic under `SKY_LIVE_TESTS=skip`, and it is the binary-level
        // twin of the fourteen shared-cluster security tests.
        if !text.contains("\"db\", \"start\"") && !text.contains("\"--shared\"") {
            continue;
        }
        cli_starters += 1;
        if CLI_START_WITHOUT_A_CLUSTER.iter().any(|(p, _)| p == path) {
            continue;
        }
        assert!(
            text.contains("gate_if_postgres_cannot_start"),
            "`{path}` runs `sky db start` and never names \
             `gate_if_postgres_cannot_start`. An environment that cannot start a \
             postmaster will panic there as though the code were wrong, and \
             `SKY_LIVE_TESTS=skip` cannot reach it."
        );
    }
    assert!(
        cli_starters >= 3,
        "found only {cli_starters} test file(s) driving `sky db start` — the scan is \
         wrong, and a rule that inspects nothing passes silently"
    );
    for (path, reason) in CLI_START_WITHOUT_A_CLUSTER {
        assert!(
            files
                .iter()
                .any(|(p, t)| p == path && t.contains("\"db\", \"start\"")),
            "`{path}` is exempted from the CLI-start rule and no longer runs \
             `sky db start`. A stale exemption is a hole nobody is holding open on \
             purpose."
        );
        assert!(
            reason.trim().len() >= 80,
            "`{path}`: the reason is {} chars. Say why the start is allowed to fail.",
            reason.trim().len()
        );
    }
}

/// The Go runtime's own live tests follow the same rule.
///
/// Eight `runtime-go/rt` tests that run the embedded browser clients under
/// Node.js, and nine that drive a real PostgreSQL, ended their probe with
/// `t.Skip(...)`; `go test` prints `ok` for a skipped test, so a job without
/// node reported the same green line as one that ran them. They now go through
/// `runtime-go/rt/live_gate_test.go` (`requireNode` / `requirePgBinDir`), which
/// fails the test naming what to install unless `SKY_LIVE_TESTS=skip`. The
/// probes may appear nowhere else, so a new test cannot reintroduce the skip.
#[test]
fn go_runtime_live_probes_go_through_the_go_live_gate() {
    let rt = repo().join("runtime-go/rt");
    let gate = std::fs::read_to_string(rt.join("live_gate_test.go"))
        .expect("runtime-go/rt/live_gate_test.go must exist");
    for helper in [
        "func requireNode(",
        "func requirePgBinDir(",
        "SKY_LIVE_TESTS",
    ] {
        assert!(gate.contains(helper), "live_gate_test.go lost `{helper}`");
    }
    // `livePgBinDir` is DEFINED in pg_embed_live_test.go; only the gate calls it.
    let probes: [(&str, &[&str]); 2] = [
        ("exec.LookPath(\"node\")", &["live_gate_test.go"]),
        (
            "livePgBinDir()",
            &["live_gate_test.go", "pg_embed_live_test.go"],
        ),
    ];
    let mut offenders = Vec::new();
    let mut scanned = 0;
    for e in std::fs::read_dir(&rt)
        .expect("read runtime-go/rt")
        .flatten()
    {
        let name = e.file_name().to_string_lossy().to_string();
        if !name.ends_with("_test.go") {
            continue;
        }
        scanned += 1;
        let text = std::fs::read_to_string(e.path()).unwrap_or_default();
        for (probe, allowed) in &probes {
            if allowed.contains(&name.as_str()) {
                continue;
            }
            if text.contains(probe) {
                offenders.push(format!("{name}: {probe}"));
            }
        }
    }
    assert!(scanned > 50, "only {scanned} rt test files found");
    // The definition file may contain only the definition, not a call.
    let def = std::fs::read_to_string(rt.join("pg_embed_live_test.go")).unwrap_or_default();
    assert_eq!(
        def.matches("livePgBinDir()").count(),
        1,
        "pg_embed_live_test.go may define livePgBinDir but not call it; gate through \
         requirePgBinDir(t)"
    );
    assert!(
        offenders.is_empty(),
        "these rt tests probe a live environment outside live_gate_test.go — call \
         requireNode(t) / requirePgBinDir(t) instead, so a missing tool fails the test:\n{}",
        offenders.join("\n")
    );
}

/// Every `t.Skip` in a `runtime-go/rt` test that is NOT a live-environment
/// probe, with the reason it may skip. A skip matches an entry when the entry's
/// file is the test's file and its text occurs on the skip's line.
const GO_SKIPS_ALLOWED: &[(&str, &str, &str)] = &[
    (
        "stack_guard_test.go",
        "no stackhi implementation on this target",
        "a platform fact, not an environment: the stack bound is read in assembly \
         on amd64, arm64 and wasm only; any other target keeps the depth counters, \
         which the same test asserts before it skips",
    ),
    (
        "stack_guard_test.go",
        "the stack is not measured on this target",
        "a platform fact, not an environment: the byte budget exists only where \
         the stack is measured (amd64, arm64, wasm); TestStackSelfTestPassesWhereImplemented \
         fails the run on such a target whose measurement does not hold",
    ),
    (
        "ai_train_test.go",
        "process group handling is Unix",
        "a platform fact, not an environment: the trainer runs in a session of its \
         own and is signalled by process group, which Windows does not have",
    ),
    (
        "ai_toolchain_test.go",
        "fake tools are shell scripts",
        "a platform fact, not an environment: the stand-in uv and CPython are POSIX \
         shell scripts, which Windows cannot execute",
    ),
    (
        "console_boot_test.go",
        "subprocess helper",
        "a helper test that only runs when its parent re-executes the binary",
    ),
    (
        "console_boot_test.go",
        "inside subprocess",
        "the parent half of a re-exec pair; the child half runs the assertion",
    ),
    (
        "identity_key_test.go",
        "no longer a %%v collision",
        "a stale fixture pair; the message names the fix, not a missing tool",
    ),
    (
        "live_embedded_test.go",
        "re-execs the test binary",
        "a helper body that runs only in the re-executed child process",
    ),
    (
        "tui_jobctl_stress_test.go",
        "helper: run by TestTuiStopSelfGivesOneStopPerSuspend",
        "a helper body that runs only in the child process its parent test starts",
    ),
    (
        "tui_jobctl_stress_test.go",
        "in the child",
        "the parent half of a re-exec pair; the child half runs the stops",
    ),
    (
        "server_listen_deferred_test.go",
        "the child of TestServerListen_PrintsListeningOnlyOnceBound",
        "a server body that runs only in the child process its parent test starts",
    ),
    (
        "gob_register_test.go",
        "gob.Register(nil) did not panic",
        "a Go-version-dependent failure path; nothing to install fixes it",
    ),
    (
        "db_inspect_special_postgres_integration_test.go",
        "NULLS NOT DISTINCT requires PostgreSQL 15 or later",
        "a server-version feature boundary: a connected PostgreSQL before 15 has no \
         NULLS NOT DISTINCT syntax. Missing PostgreSQL still fails through \
         requirePostgresDSN; the other catalogue tests run on that older server",
    ),
    (
        "register_sky_gob_types_test.go",
        "this gob version encoded",
        "a Go-version-dependent gap; nothing to install fixes it",
    ),
    (
        "pg_embed_socket_test.go",
        "cannot create a symlink here",
        "the filesystem refuses symlinks; not a missing tool",
    ),
    (
        "file_info_test.go",
        "symlinks need a privilege on Windows",
        "Windows without the symlink privilege",
    ),
    (
        "json_value_session_gob_test.go",
        "skipped under -short",
        "an explicit -short run asked for the re-exec test to be left out",
    ),
    (
        "live_store_adt_container_gob_test.go",
        "skipped under -short",
        "an explicit -short run asked for the re-exec test to be left out",
    ),
    (
        "live_store_restart_test.go",
        "skipped under -short",
        "an explicit -short run asked for the re-exec test to be left out",
    ),
    (
        "pg_embed_live_test.go",
        "no home directory",
        "no durable home directory exists at all on this host",
    ),
    (
        "ai_trainer_bundle_test.go",
        "the fake trainer is a shell script",
        "Windows runs no shell-script stand-in for sky-trainer; not a missing tool",
    ),
];

/// G-8: a Go runtime test may skip only through `live_gate_test.go` or for a
/// declared, non-environmental reason. A DSN-gated `t.Skip("SKY_TEST_POSTGRES_DSN
/// unset …")` printed `ok` everywhere the DSN was not set, outside the live
/// gate and outside the older guard (which looked only for the node and
/// pg_ctl probes). Such a test goes through a `requirePostgresDSN(t)` style
/// helper in `live_gate_test.go`, which fails naming what to set unless
/// `SKY_LIVE_TESTS=skip`.
#[test]
fn every_go_runtime_skip_is_declared() {
    let rt = repo().join("runtime-go/rt");
    let mut offenders = Vec::new();
    let mut used = vec![false; GO_SKIPS_ALLOWED.len()];
    for e in std::fs::read_dir(&rt)
        .expect("read runtime-go/rt")
        .flatten()
    {
        let name = e.file_name().to_string_lossy().to_string();
        if !name.ends_with("_test.go") || name == "live_gate_test.go" {
            continue;
        }
        let text = std::fs::read_to_string(e.path()).unwrap_or_default();
        for (i, line) in text.lines().enumerate() {
            let t = line.trim_start();
            if t.starts_with("//") {
                continue;
            }
            if !(t.contains(".Skip(") || t.contains(".Skipf(") || t.contains(".SkipNow(")) {
                continue;
            }
            match GO_SKIPS_ALLOWED
                .iter()
                .position(|(f, needle, _)| *f == name && line.contains(needle))
            {
                Some(k) => used[k] = true,
                None => offenders.push(format!("{name}:{}: {}", i + 1, t)),
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "runtime tests that skip outside live_gate_test.go with no declared reason \
         (use a require… helper from live_gate_test.go, or add an entry with the \
         reason):\n  {}",
        offenders.join("\n  ")
    );
    let stale: Vec<String> = GO_SKIPS_ALLOWED
        .iter()
        .zip(&used)
        .filter(|(_, u)| !**u)
        .map(|((f, n, _), _)| format!("{f}: {n}"))
        .collect();
    assert!(
        stale.is_empty(),
        "GO_SKIPS_ALLOWED entries that match no skip (remove them): {stale:?}"
    );
    for (f, _, why) in GO_SKIPS_ALLOWED {
        assert!(why.len() >= 30, "{f}: say why the skip is allowed");
    }
}
