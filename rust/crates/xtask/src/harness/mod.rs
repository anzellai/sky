//! `xtask harness` — the gate harness.
//!
//! Phase 1 of the CI/test overhaul (`docs/ci-test-architecture-v2.md` §7).
//!
//! **Built, not adopted.** The BlueDB gate registry on `feat/bluedb-v2` was the
//! proposed precedent for wholesale adoption; measured, it is 41 of 48 gates
//! stubbed, 7 of 48 mutations ever verified, a shell-out path where every
//! `Command` is `git`, a timeout that detaches a thread and kills nothing, and
//! a mutation probe with no timeout at all. What is adopted is the *shape* —
//! a static registry, a small closed set of states, a permanent canary, and the
//! const-evaluated non-empty `Mutations` constructor that makes a gate without
//! a falsifier a **build** error. Every behaviour is built here, with a
//! demonstration for each.
//!
//! # What the harness guarantees
//!
//! * **Rows come from the registry, not from the run.** A gate cannot vanish by
//!   not executing; it renders `NOT RUN`, and `NOT RUN` exits non-zero.
//! * **Bodies run in a child process group**, so a budget overrun is enforced
//!   by `killpg` and cannot leak a server holding a port into the next gate.
//! * **Results are generation-stamped**, so a straggler can never be read as a
//!   later gate's verdict.
//! * **`PASS` requires `assertions > 0`** and an exact expected count, so the
//!   `0/0 … GATE: PASS` and `>= 13`-against-63 classes are inexpressible.
//! * **A canary** proves the falsifier runner can say "this proved nothing".
//!
//! # Concurrency
//!
//! Gates run **sequentially**. That is a deliberate Phase-1 choice, not an
//! oversight: the measured failure that motivated this mandate is a parallel
//! sweep spawning thousands of `xcrun` processes and exhausting the per-uid
//! process table (2,167 of 2,472), which kills mem-guard's ability to fork. The
//! persistent-semaphore design of v2 §7.6 belongs with the Phase-6 topology
//! work, when there are measured runner numbers to budget against.

pub mod assemble;
pub mod bodies;
pub mod child;
pub mod falsify;
pub mod layer2;
pub mod proof_inputs;
pub mod registry;
pub mod state;

use child::{result_path, run_gate_in_child, ChildResult};

/// Set to `1` by the falsifier on a MUTATED run only (never on a baseline or a
/// suite run, where it is removed from the child's environment). See
/// [`mutated_run`].
pub const MUTATED_ENV: &str = "SKY_HARNESS_MUTATED";

/// This process is a falsifier's MUTATED run. A long gate body may then stop at
/// its first failed assertion: the mutated run exists only to show the gate goes
/// red, and red is red after one failure. The baseline of the same proof checks
/// every case and must report the gate's exact assertion count, so the
/// verdict, the count and the proof are unchanged; only the time a mutated run
/// spends after its first failure is saved.
pub fn mutated_run() -> bool {
    std::env::var(MUTATED_ENV).is_ok_and(|v| v == "1")
}
use falsify::FalsifyOpts;
use registry::{Expect, Gate, GateCtx, Platform, Tier, GATES};
use state::{GateState, SuiteVerdict};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long a recorded falsification proof stays fresh.
///
/// Beyond this, a passing gate renders `UNPROVEN` under `--require-proofs`:
/// the proof is unrevalidated, not known-broken (v2 §4.3's `UNVERIFIED-SINCE`).
const PROOF_WINDOW_DAYS: u64 = 30;

const PROOF_LEDGER: &str = "docs/coverage/falsifier-proofs.json";

/// Redirects the proof ledger away from the tracked file.
///
/// `--verify-falsifiers` records what it proved, which is correct for the
/// COMMAND and wrong for a TEST: `tests/harness_e2e.rs` runs the canary through
/// the real binary, so an ordinary `cargo test -p xtask` rewrote
/// `docs/coverage/falsifier-proofs.json` and left the working tree dirty. A
/// checked-in proof that any test run refreshes is not evidence of anything —
/// it is a timestamp that follows the observer around, and it means `git status`
/// after a test run can never be trusted to be clean.
///
/// Set this to a scratch path and the run banks its proofs there instead.
const PROOF_LEDGER_ENV: &str = "SKY_PROOF_LEDGER";

/// Where this process should read and write the proof ledger.
fn proof_ledger_path(root: &Path) -> PathBuf {
    match std::env::var(PROOF_LEDGER_ENV) {
        Ok(p) if !p.trim().is_empty() => PathBuf::from(p),
        _ => root.join(PROOF_LEDGER),
    }
}

pub struct Report {
    pub gate: &'static str,
    pub state: GateState,
    pub assertions: u64,
    pub expected: u64,
    pub elapsed_s: f64,
    pub detail: String,
}

pub fn run(args: &[String], root: &Path) -> i32 {
    let opts = match Opts::parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("xtask harness: {e}\n{USAGE}");
            return 2;
        }
    };

    if opts.help {
        println!("{USAGE}");
        return 0;
    }

    // ---- child mode -------------------------------------------------------
    if let Some(gate_name) = &opts.exec_gate {
        return exec_gate(gate_name, &opts, root);
    }

    // ---- crash recovery, BEFORE anything is measured ----------------------
    // A previous `--verify-falsifiers` killed by a signal (budget `killpg`, CI
    // cancellation, an operator's ^C) leaves its mutation applied — `Drop` does
    // not run on a signal. Every later run then measures the mutation instead
    // of the change under test, and reports it as a compiler failure. Replay any
    // journal left behind, and say so loudly: a silently self-repairing harness
    // hides the fact that a previous run died mid-mutation.
    let restored = falsify::restore_orphans(root);
    if !restored.is_empty() {
        eprintln!(
            "xtask harness: a previous falsifier run died mid-mutation; \
             restored {} file(s) from the mutation journal:",
            restored.len()
        );
        for r in &restored {
            eprintln!("  {r}");
        }
    }

    if opts.list {
        return list(root);
    }

    if let Some(g) = &opts.explain_inputs {
        return explain_inputs(g, root);
    }

    if let Some(dir) = &opts.assemble {
        return assemble::run(
            root,
            dir,
            opts.run_id.as_deref(),
            opts.json.as_deref(),
            opts.merged_out.as_deref(),
            opts.require_cold,
        );
    }

    if opts.verify_falsifiers {
        return run_falsifiers(&opts, root);
    }

    run_suite(&opts, root)
}

const USAGE: &str = "\
usage: xtask harness [options]

  --tier <T0|T1|T2|T3|T4|self>   run the gates declared for this tier (default T1)
  --only <name[,name...]>        run exactly these gates; every other gate renders
                                 NOT APPLICABLE (deliberate selection is not an unknown)
  --json <path>                  write the machine-readable run report
  --require-proofs               a gate whose falsification proof is missing or older
                                 than the declared window renders UNPROVEN
  --fail-fast                    stop after the first FAIL; gates not reached render
                                 NOT RUN, so the suite renders UNKNOWN
  --verify-falsifiers            apply each gate's declared mutation and prove the gate
                                 goes red; records proofs to docs/coverage/. Sweeps the
                                 whole registry, or the gates of `--tier`/`--only` when
                                 given, so nightly can verify one tier at a time.
                                 INCREMENTAL: a gate is re-proven only when the digest
                                 of its proof inputs changed (see --explain-inputs), or
                                 its proof is missing, not as declared, or out of the
                                 window. Every other gate is CARRIED and reported so.
  --all                          with --verify-falsifiers: re-prove every selected gate,
                                 carrying nothing (nightly and release use this)
  --mutation <id[,id...]>        with --verify-falsifiers and --only: a gate that declares
                                 one of these mutations applies only those (after its
                                 baseline), so one gate's proof can be split across CI
                                 jobs. A partial run records no proof.
  --assemble <dir>               the release verdict on the proofs: read every proof
                                 ledger under <dir> (the falsifier jobs' artifacts) and
                                 require, for every registered gate, exactly one proof
                                 taken IN THIS RUN, as declared, whose inputs digest
                                 equals this checkout's. Writes --json like a suite run
  --run-id <id>                  with --assemble: the run whose proofs count
                                 (default: $GITHUB_RUN_ID)
  --merged-out <path>            with --assemble: write the committed ledger with this
                                 run's accepted proofs laid over it
  --require-cold                 with --assemble: refuse a proof that carried anything
                                 (not taken with --all). Tag and nightly runs pass it
  --reuse                        with --verify-falsifiers: carry a gate's recorded proof
                                 ONLY when its full input digest (`reuse_digest`: the
                                 proof inputs, the environment fingerprint and the
                                 toolchain) equals this checkout's and this host's
                                 exactly, and stamp the carried record into this run
                                 (cold: false, reused_from: the run it came from), so
                                 `--assemble` counts it. A dispatched release check
                                 passes it; a tag run passes --all instead. The shared
                                 part of the digest is the compiler, runtime, stdlib and
                                 fixtures, not the code only some gates read
  --reuse-from <dir>             with --reuse: also consider the proof ledgers under
                                 <dir> (earlier release checks' records), each carried
                                 on the same exact-digest rule
  --plan-only                    with --verify-falsifiers: print `prove=<n>` and
                                 `carry=<n>` (the gates this run would re-prove and carry)
                                 and exit 0, proving and writing nothing
  --no-final-rebuild             with --verify-falsifiers: skip the rebuild after the
                                 LAST revert (every earlier one still runs before the
                                 next child run). For a CI job whose later steps run no
                                 binary of the tree
  --explain-inputs <gate>        print the files and digest a gate's proof depends on
  --list                         print the registry and exit
  -h, --help

exit codes: 0 PASS · 1 FAIL · 3 UNKNOWN (a NOT RUN or UNPROVEN gate) · 2 usage";

#[derive(Default)]
struct Opts {
    tier: Option<Tier>,
    only: Vec<String>,
    json: Option<PathBuf>,
    require_proofs: bool,
    fail_fast: bool,
    verify_falsifiers: bool,
    all: bool,
    mutations: Vec<String>,
    explain_inputs: Option<String>,
    assemble: Option<PathBuf>,
    run_id: Option<String>,
    merged_out: Option<PathBuf>,
    require_cold: bool,
    reuse: bool,
    reuse_from: Option<PathBuf>,
    plan_only: bool,
    no_final_rebuild: bool,
    list: bool,
    help: bool,
    exec_gate: Option<String>,
    generation: u64,
    result: Option<PathBuf>,
}

impl Opts {
    fn parse(args: &[String]) -> Result<Opts, String> {
        fn value(args: &[String], i: &mut usize, flag: &str) -> Result<String, String> {
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| format!("{flag} requires a value"))
        }

        let mut o = Opts::default();
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--tier" => {
                    let v = value(args, &mut i, "--tier")?;
                    o.tier = Some(Tier::parse(&v).ok_or_else(|| format!("unknown tier `{v}`"))?);
                }
                "--only" => o.only.extend(
                    value(args, &mut i, "--only")?
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                ),
                "--json" => o.json = Some(PathBuf::from(value(args, &mut i, "--json")?)),
                "--result" => o.result = Some(PathBuf::from(value(args, &mut i, "--result")?)),
                "--generation" => {
                    o.generation = value(args, &mut i, "--generation")?
                        .parse()
                        .map_err(|_| "--generation must be a number".to_string())?
                }
                "--exec-gate" => o.exec_gate = Some(value(args, &mut i, "--exec-gate")?),
                "--require-proofs" => o.require_proofs = true,
                "--fail-fast" => o.fail_fast = true,
                "--verify-falsifiers" => o.verify_falsifiers = true,
                "--all" => o.all = true,
                "--mutation" => o.mutations.extend(
                    value(args, &mut i, "--mutation")?
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                ),
                "--explain-inputs" => {
                    o.explain_inputs = Some(value(args, &mut i, "--explain-inputs")?)
                }
                "--assemble" => {
                    o.assemble = Some(PathBuf::from(value(args, &mut i, "--assemble")?))
                }
                "--run-id" => o.run_id = Some(value(args, &mut i, "--run-id")?),
                "--require-cold" => o.require_cold = true,
                "--reuse" => o.reuse = true,
                "--plan-only" => o.plan_only = true,
                "--reuse-from" => {
                    o.reuse_from = Some(PathBuf::from(value(args, &mut i, "--reuse-from")?))
                }
                "--no-final-rebuild" => o.no_final_rebuild = true,
                "--merged-out" => {
                    o.merged_out = Some(PathBuf::from(value(args, &mut i, "--merged-out")?))
                }
                "--list" => o.list = true,
                "-h" | "--help" => o.help = true,
                other => return Err(format!("unknown option `{other}`")),
            }
            i += 1;
        }
        // An unknown gate name in `--only` must be an ERROR, never an empty
        // selection that trivially passes. This is the same class as `xtask`
        // exiting 0 on an unknown subcommand.
        if o.all && !o.verify_falsifiers {
            return Err("--all only applies to --verify-falsifiers".into());
        }
        if (o.reuse || o.no_final_rebuild) && !o.verify_falsifiers {
            return Err("--reuse and --no-final-rebuild only apply to --verify-falsifiers".into());
        }
        if o.plan_only && !o.verify_falsifiers {
            return Err("--plan-only only applies to --verify-falsifiers".into());
        }
        if o.reuse_from.is_some() && !o.reuse {
            return Err("--reuse-from only applies to --reuse".into());
        }
        if o.reuse && o.all {
            return Err("--reuse and --all contradict each other: --all carries nothing".into());
        }
        if o.assemble.is_none() && (o.run_id.is_some() || o.merged_out.is_some() || o.require_cold)
        {
            return Err(
                "--run-id, --merged-out and --require-cold only apply to --assemble".into(),
            );
        }
        if o.assemble.is_some()
            && (o.verify_falsifiers || o.require_proofs || o.tier.is_some() || !o.only.is_empty())
        {
            // The verdict is over the WHOLE registry, from the proofs alone. A
            // selection would let a gate drop out of it.
            return Err(
                "--assemble takes no --tier/--only/--require-proofs/--verify-falsifiers: \
                 it judges every registered gate"
                    .into(),
            );
        }
        // A mutation id that names nothing must be an ERROR for the same reason:
        // an empty filter would silently run every mutation, or none.
        if !o.mutations.is_empty() {
            if !o.verify_falsifiers {
                return Err("--mutation only applies to --verify-falsifiers".into());
            }
            for id in &o.mutations {
                let owner = GATES
                    .iter()
                    .find(|g| g.mutations.as_slice().iter().any(|m| m.id == id));
                match owner {
                    None => {
                        return Err(format!(
                            "unknown mutation `{id}` (see `xtask harness --list`)"
                        ))
                    }
                    Some(g) if !o.only.iter().any(|n| n == g.name) => {
                        return Err(format!(
                            "--mutation `{id}` belongs to gate `{}`, which --only must name",
                            g.name
                        ))
                    }
                    Some(_) => {}
                }
            }
        }
        for name in o.only.iter().chain(o.explain_inputs.iter()) {
            if registry::find(name).is_none() {
                return Err(format!(
                    "unknown gate `{name}` (see `xtask harness --list`)"
                ));
            }
        }
        Ok(o)
    }
}

/// Is this gate selected to actually run?
fn selected(g: &Gate, o: &Opts) -> bool {
    if !g.platforms.contains(Platform::current()) {
        return false;
    }
    if !o.only.is_empty() {
        // Deliberate selection overrides the tier — including for self-test
        // gates, which is how they are exercised at all.
        return o.only.iter().any(|n| n == g.name);
    }
    g.tier == o.tier.unwrap_or(Tier::T1)
}

// ---------------------------------------------------------------------------
// child mode — run ONE body and write a generation-stamped result
// ---------------------------------------------------------------------------

fn exec_gate(name: &str, o: &Opts, root: &Path) -> i32 {
    let Some(gate) = registry::find(name) else {
        eprintln!("xtask harness: unknown gate `{name}`");
        return 2;
    };
    let Some(result) = &o.result else {
        eprintln!("xtask harness: --exec-gate requires --result");
        return 2;
    };

    let ctx = GateCtx {
        repo_root: root.to_path_buf(),
    };

    // A panicking body must produce a FAIL with the panic text, not silence.
    // Silence would render NOT RUN, which is true but much less useful than
    // "this body panicked, here is where".
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (gate.body)(&ctx)));

    // Every result is stamped with the generation we were asked to answer for.
    // The parent discards anything carrying a different one, which is what
    // stops a straggler from a previous run being read as this gate's verdict.
    let r = match outcome {
        Ok(out) => ChildResult {
            generation: o.generation,
            passed: out.passed,
            assertions: out.assertions,
            detail: out.detail,
        },
        Err(p) => ChildResult {
            generation: o.generation,
            passed: false,
            assertions: 0,
            detail: format!("gate body PANICKED: {}", panic_text(p.as_ref())),
        },
    };

    if let Err(e) = child::write_result(result, &r) {
        eprintln!("xtask harness: cannot write result: {e}");
        return 2;
    }
    if r.passed {
        0
    } else {
        1
    }
}

fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-string panic payload>".into()
    }
}

// ---------------------------------------------------------------------------
// suite mode
// ---------------------------------------------------------------------------

fn run_suite(o: &Opts, root: &Path) -> i32 {
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("xtask harness: cannot locate own binary: {e}");
            return 2;
        }
    };
    let scratch = bodies::scratch(root);
    let proofs = Proofs::load(root);
    // A proof whose inputs changed since it was taken proves nothing about the
    // gate as it now is. Digests are computed only when they are consulted.
    let digests = if o.require_proofs {
        let sel: Vec<&Gate> = GATES.iter().filter(|g| selected(g, o)).collect();
        proof_inputs::fingerprint(root, &sel)
    } else {
        Default::default()
    };
    let mut generation = 0u64;
    let mut reports: Vec<Report> = Vec::new();
    let mut aborted = false;

    // THE registry is the row source. Every gate gets a row whether or not it
    // ran — a gate cannot disappear by not executing.
    for g in GATES {
        if !selected(g, o) {
            reports.push(Report {
                gate: g.name,
                state: GateState::NotApplicable,
                assertions: 0,
                expected: g.expected,
                elapsed_s: 0.0,
                detail: not_applicable_reason(g, o),
            });
            continue;
        }
        // A declared block is decided BEFORE the gate is spawned, and before
        // --fail-fast, because whether the gate CAN run is a property of the
        // declaration, not of this run. Expiry is checked here so the block
        // turns itself into a FAIL on its deadline with nobody in the loop.
        if let Some(b) = registry::block_for(g.name) {
            let expired = registry::block_is_expired(b, registry::today_epoch_day());
            reports.push(Report {
                gate: g.name,
                state: if expired {
                    GateState::Fail
                } else {
                    GateState::Blocked
                },
                assertions: 0,
                expected: g.expected,
                elapsed_s: 0.0,
                detail: if expired {
                    format!(
                        "BLOCK EXPIRED {} — {} ({}). A block is a deadline, not a parking space: \
                         unblock the gate or re-declare the block with a new date and a reason \
                         that survives review.",
                        b.expires, b.reason, b.issue
                    )
                } else {
                    format!(
                        "blocked until {} — {} ({}). Never renders PASS; its surfaces count as \
                         UNCOVERED in the coverage ledger.",
                        b.expires, b.reason, b.issue
                    )
                },
            });
            if expired && o.fail_fast {
                aborted = true;
            }
            continue;
        }
        if aborted {
            // --fail-fast stopped us before reaching this gate. It is
            // registered and selected, and we do not know its verdict.
            reports.push(Report {
                gate: g.name,
                state: GateState::NotRun,
                assertions: 0,
                expected: g.expected,
                elapsed_s: 0.0,
                detail: "not reached — the run stopped at an earlier FAIL (--fail-fast)".into(),
            });
            continue;
        }

        generation += 1;
        // Progress on stderr as each gate starts and ends (see the matching
        // note in the falsifier loop): a job cancelled at its ceiling then
        // shows which gate was running and how long the others took.
        eprintln!("harness: running {} (budget {}s) …", g.name, g.budget_s);
        let run = run_gate_in_child(
            &exe,
            root,
            g.name,
            generation,
            Duration::from_secs(g.budget_s),
            &result_path(&scratch, g.name, generation),
        );

        let (mut st, detail) = classify(g, &run);
        eprintln!(
            "harness: {} -> {:?} ({:.0}s)",
            g.name,
            st,
            run.elapsed.as_secs_f64()
        );

        // A passing gate whose falsification is unproven is NOT a pass.
        let digest = digests.get(g.name).and_then(|d| d.as_ref().ok());
        if st == GateState::Pass && o.require_proofs && !proofs.fresh(g.name, digest) {
            st = GateState::Unproven;
        }

        let assertions = run.result.as_ref().map(|r| r.assertions).unwrap_or(0);
        if st == GateState::Fail && o.fail_fast {
            aborted = true;
        }
        reports.push(Report {
            gate: g.name,
            state: st,
            assertions,
            expected: g.expected,
            elapsed_s: run.elapsed.as_secs_f64(),
            detail: if st == GateState::Unproven {
                format!(
                    "{detail} — but no falsification proof within {PROOF_WINDOW_DAYS}d \
                     whose inputs match the tree (`harness --verify-falsifiers --only {}`)",
                    g.name
                )
            } else {
                detail
            },
        });
    }

    render(&reports);
    let verdict = SuiteVerdict::of(reports.iter().map(|r| r.state));
    println!("\nHARNESS VERDICT: {}", verdict.label());
    if verdict == SuiteVerdict::Unknown {
        println!(
            "  a run that cannot say whether a gate passed has not passed; \
             see the NOT RUN / UNPROVEN rows above"
        );
    }

    if let Some(p) = &o.json {
        if let Err(e) = write_json(p, &reports, verdict) {
            eprintln!("xtask harness: cannot write {}: {e}", p.display());
            return 2;
        }
    }
    verdict.exit_code()
}

fn not_applicable_reason(g: &Gate, o: &Opts) -> String {
    if !g.platforms.contains(Platform::current()) {
        format!(
            "declared for {} — this host is {}",
            g.platforms.labels().join("/"),
            Platform::current().label()
        )
    } else if !o.only.is_empty() {
        "not in --only".into()
    } else {
        format!(
            "declared {} — this run is {}",
            g.tier.label(),
            o.tier.unwrap_or(Tier::T1).label()
        )
    }
}

/// Turn a supervised run into a gate state.
///
/// The ordering is the contract:
/// * a **timeout is a FAIL**, and it is decided BEFORE the result file is
///   consulted — a body that wrote a green result and then hung must not be
///   able to buy its way out of its budget;
/// * a **spawn failure is a FAIL** (a run that could not fork tested nothing);
/// * `assertions == 0` or `!= expected` is a **FAIL** (vacuity, and shrinkage);
/// * "no usable result" is **NOT RUN** — genuinely unknown, never rounded up.
fn classify(g: &Gate, run: &child::ChildRun) -> (GateState, String) {
    if let Some(e) = &run.spawn_error {
        return (
            GateState::Fail,
            format!("could not spawn the gate body: {e}"),
        );
    }
    if run.timed_out {
        return (
            GateState::Fail,
            format!(
                "BUDGET EXCEEDED: killed at {}s (process group terminated)",
                g.budget_s
            ),
        );
    }
    if run.generation_mismatch {
        return (
            GateState::NotRun,
            "a result was found but stamped with another generation; it was DISCARDED".into(),
        );
    }
    let Some(r) = &run.result else {
        // The body died before it could say anything. Its output went straight
        // to the CI log (stdout/stderr are inherited, not piped — see
        // child.rs), so the evidence is above this table rather than in it.
        return (
            GateState::NotRun,
            format!(
                "the body produced no result (exit {:?}) — see its output above",
                run.exit_code
            ),
        );
    };
    if r.assertions == 0 {
        return (
            GateState::Fail,
            format!("VACUOUS: the gate reported zero assertions ({})", r.detail),
        );
    }
    if r.assertions != g.expected {
        return (
            GateState::Fail,
            format!(
                "expected EXACTLY {} assertions, got {} — {}",
                g.expected, r.assertions, r.detail
            ),
        );
    }
    if !r.passed {
        return (GateState::Fail, r.detail.clone());
    }
    (GateState::Pass, r.detail.clone())
}

fn render(reports: &[Report]) {
    let w = reports
        .iter()
        .map(|r| r.gate.len())
        .max()
        .unwrap_or(4)
        .max(4);
    println!(
        "{:<w$}  {:<14}  {:>10}  {:>8}  DETAIL",
        "GATE",
        "STATE",
        "ASSERTIONS",
        "ELAPSED",
        w = w
    );
    println!("{}", "-".repeat(w + 50));
    for r in reports {
        let a = if r.state == GateState::NotApplicable {
            "-".to_string()
        } else {
            format!("{}/{}", r.assertions, r.expected)
        };
        println!(
            "{:<w$}  {:<14}  {:>10}  {:>7.1}s  {}",
            r.gate,
            r.state.label(),
            a,
            r.elapsed_s,
            r.detail,
            w = w
        );
    }
}

fn write_json(path: &Path, reports: &[Report], verdict: SuiteVerdict) -> std::io::Result<()> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    let rows: Vec<serde_json::Value> = reports
        .iter()
        .map(|r| {
            serde_json::json!({
                "gate": r.gate,
                "state": r.state.label(),
                "assertions": r.assertions,
                "expected": r.expected,
                "elapsed_s": r.elapsed_s,
                "detail": r.detail,
            })
        })
        .collect();
    let doc = serde_json::json!({
        "verdict": verdict.label(),
        "exit_code": verdict.exit_code(),
        "platform": Platform::current().label(),
        "gates": rows,
    });
    std::fs::write(path, serde_json::to_vec_pretty(&doc)?)
}

fn list(_root: &Path) -> i32 {
    let w = GATES.iter().map(|g| g.name.len()).max().unwrap_or(4);
    println!(
        "{:<w$}  {:<5}  {:<18}  {:>7}  {:>8}  {:<11}  SUMMARY",
        "GATE",
        "TIER",
        "PLATFORMS",
        "BUDGET",
        "EXPECTED",
        "FALSIFIER",
        w = w
    );
    println!("{}", "-".repeat(w + 70));
    for g in GATES {
        println!(
            "{:<w$}  {:<5}  {:<18}  {:>6}s  {:>8}  {:<11}  {}",
            g.name,
            g.tier.label(),
            g.platforms.labels().join(","),
            g.budget_s,
            g.expected,
            match g.expect {
                Expect::Falsifiable => "must-go-red",
                Expect::Vacuous => "MUST-BE-VACUOUS",
            },
            g.summary,
            w = w
        );
        for m in g.mutations.as_slice() {
            println!("{:<w$}    ↳ {}: {}", "", m.id, m.description, w = w);
        }
    }
    0
}

// ---------------------------------------------------------------------------
// falsifier mode
// ---------------------------------------------------------------------------

fn run_falsifiers(o: &Opts, root: &Path) -> i32 {
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("xtask harness: cannot locate own binary: {e}");
            return 2;
        }
    };
    let fopts = FalsifyOpts {
        exe,
        repo_root: root.to_path_buf(),
        scratch: bodies::scratch(root),
    };
    let mut generation = 1000u64;
    let mut all = Vec::new();
    falsify::defer_final_rebuild(o.no_final_rebuild);

    let selection = falsifier_selection(o);

    // Digest every selected gate's proof inputs NOW, before any mutation is
    // applied, so a digest always describes the clean tree. A reverted mutation
    // restores byte-identical content, so a later digest would agree — but
    // "later" would be taken while a sibling's mutation could be journalled.
    let digests = proof_inputs::fingerprint(root, &selection);
    let proofs = Proofs::load(root);
    // `--reuse-from DIR`: the proof ledgers earlier release checks recorded
    // (scripts/ci/fetch-reuse-proofs.sh downloads them). Each is only a
    // CANDIDATE: a record is carried on exactly the rule a committed one is
    // (`decide_reuse`, the full input digest), never because of where it came
    // from. An unreadable file adds nothing.
    let foreign = o
        .reuse_from
        .as_deref()
        .map(candidate_ledgers)
        .unwrap_or_default();
    let mut adopted: Vec<(&'static str, serde_json::Value)> = Vec::new();
    let now = now_unix();
    let mut carried: Vec<(&'static str, u64)> = Vec::new();
    let mut reproved: Vec<(&'static str, String)> = Vec::new();

    // `--reuse`: this host's full reuse key, joined per gate with its sources.
    let reuse_env = o.reuse.then(|| (env_fingerprint(root), toolchain()));
    for g in selection {
        let digest = digests.get(g.name).and_then(|d| d.as_ref().ok());
        let decision = match &reuse_env {
            Some((env, tc)) => {
                let key = digest.map(|d| reuse_key(root, d, env, tc));
                let committed = decide_reuse(proofs.entries.get(g.name), g, key.as_deref(), now);
                match (&committed, best_candidate(&foreign, g, key.as_deref(), now)) {
                    (Decision::Carry { .. }, _) | (_, None) => committed,
                    (_, Some((entry, proven_at))) => {
                        adopted.push((g.name, entry.clone()));
                        Decision::Carry { proven_at }
                    }
                }
            }
            None => decide(proofs.entries.get(g.name), g, digest, now, o.all),
        };
        match decision {
            Decision::Carry { proven_at } => {
                carried.push((g.name, proven_at));
                continue;
            }
            Decision::Reprove(why) => {
                let why = match digests.get(g.name) {
                    Some(Err(e)) => format!("{why} (inputs unresolvable: {e})"),
                    _ => why,
                };
                reproved.push((g.name, why));
            }
        }
        if o.plan_only {
            continue;
        }
        // Progress on stderr as each gate finishes. The table below prints only
        // at the end, so a CI job cancelled at its ceiling used to leave no
        // trace of which gate was slow.
        eprintln!("harness: proving {} …", g.name);
        let started = std::time::Instant::now();
        let reports =
            falsify::verify_gate(with_mutations(g, &o.mutations), &fopts, &mut generation);
        for r in &reports {
            eprintln!(
                "harness: {} / {} -> {} ({}s)",
                r.gate,
                r.mutation,
                r.outcome.label(),
                started.elapsed().as_secs()
            );
        }
        all.extend(reports);
    }

    if o.plan_only {
        // `--plan-only`: what a run with these options would do, and no more.
        // A CI job reads `prove=` to skip the compiler build when every one
        // of its gates is carried (`prove=0`). It writes nothing.
        for (g, why) in &reproved {
            eprintln!("  would re-run {g}: {why}");
        }
        for (g, _) in &carried {
            eprintln!("  would carry  {g}");
        }
        // The canary is re-run every time and drives no compiler, so it does
        // not count as a gate that needs the build.
        let need_build = reproved
            .iter()
            .filter(|(g, _)| registry::find(g).is_some_and(|g| g.expect != Expect::Vacuous))
            .count();
        println!("prove={need_build}");
        println!("carry={}", carried.len());
        return 0;
    }
    let w = all.iter().map(|r| r.gate.len()).max().unwrap_or(4).max(4);
    println!(
        "{:<w$}  {:<28}  {:<13}  DETAIL",
        "GATE",
        "MUTATION",
        "OUTCOME",
        w = w
    );
    println!("{}", "-".repeat(w + 60));
    for r in &all {
        println!(
            "{:<w$}  {:<28}  {:<13}  {}",
            r.gate,
            r.mutation,
            r.outcome.label(),
            r.detail,
            w = w
        );
    }

    // A `--mutation` run applies only some of a gate's mutations. That is half a
    // proof: recording it would replace a full record with one that lists only
    // the mutations this run applied. So such a gate records nothing; its
    // verdict still counts below, and the release runs every half.
    let partial: Vec<&'static str> = GATES
        .iter()
        .filter(|g| mutations_to_run(g, &o.mutations).len() < g.mutations.as_slice().len())
        .map(|g| g.name)
        .collect();
    let (recordable, unrecorded): (Vec<_>, Vec<_>) =
        all.into_iter().partition(|r| !partial.contains(&r.gate));
    for g in &partial {
        if unrecorded.iter().any(|r| r.gate == *g) {
            println!("  partial    {g}: --mutation applied a subset; no proof recorded");
        }
    }
    // Record proofs BEFORE deciding, so a partial run still banks what it proved.
    if let Err(e) = Proofs::record_with(
        root,
        &recordable,
        &digests,
        &Provenance::from_env(root, o.all),
    ) {
        eprintln!("xtask harness: cannot write {PROOF_LEDGER}: {e}");
    }
    // A proof carried from an earlier release check joins this run's ledger
    // first, so the stamp below finds it.
    if !adopted.is_empty() {
        if let Err(e) = Proofs::adopt(root, &adopted) {
            eprintln!("xtask harness: cannot write {PROOF_LEDGER}: {e}");
        }
    }
    // `--reuse`: a carried proof is stamped into this run, so the release
    // verdict (`--assemble`, which counts only this run's records) counts it.
    // It says it was not taken cold and which run took it.
    if o.reuse && !carried.is_empty() {
        let names: Vec<&str> = carried.iter().map(|(g, _)| *g).collect();
        if let Err(e) = Proofs::stamp_reused(root, &names, &Provenance::from_env(root, false)) {
            eprintln!("xtask harness: cannot write {PROOF_LEDGER}: {e}");
        }
    }
    let all: Vec<falsify::FalsifyReport> = recordable.into_iter().chain(unrecorded).collect();
    let bad: Vec<&falsify::FalsifyReport> = all.iter().filter(|r| !r.as_declared).collect();

    println!(
        "\nRE-RUN {} gate(s), CARRIED {} gate(s){}",
        reproved.len(),
        carried.len(),
        if o.all {
            " (--all: nothing carried)"
        } else if o.reuse {
            " (--reuse: full input digest equal to the recorded proof's)"
        } else {
            " (inputs unchanged since their recorded proof)"
        }
    );
    for (g, why) in &reproved {
        println!("  re-run     {g}: {why}");
    }
    for (g, at) in &carried {
        println!(
            "  carried    {g}: proof taken {}d ago, inputs digest unchanged",
            now.saturating_sub(*at) / 86_400
        );
    }

    if bad.is_empty() {
        println!(
            "\nFALSIFIER GATE: PASS  ({} mutation(s) behaved as declared, canary included; \
             {} gate(s) carried)",
            all.len(),
            carried.len()
        );
        0
    } else {
        println!("\nFALSIFIER GATE: FAIL");
        for r in &bad {
            println!(
                "  {} / {}: expected {}, got {} — {}",
                r.gate,
                r.mutation,
                match registry::find(r.gate).map(|g| g.expect) {
                    Some(Expect::Vacuous) => "VACUOUS",
                    _ => "PROVEN",
                },
                r.outcome.label(),
                r.detail
            );
        }
        1
    }
}

/// Print the inputs a gate's proof depends on, and their digest.
fn explain_inputs(name: &str, root: &Path) -> i32 {
    let Some(g) = registry::find(name) else {
        eprintln!("xtask harness: unknown gate `{name}`");
        return 2;
    };
    match proof_inputs::inputs_for(root, g) {
        Ok(inp) => {
            println!("proof inputs of `{name}`:");
            for p in &inp.paths {
                println!("  {p}");
            }
            println!(
                "  + the registration and the body closure ({} bytes of source)",
                inp.registration.len()
            );
            println!(
                "  body closure: {}",
                inp.items.iter().cloned().collect::<Vec<_>>().join(", ")
            );
            println!(
                "  reuse key: + the shared tree{} + environment + toolchain",
                if inp.crate_tests {
                    " WITH the crates' tests/ (the gate runs cargo test targets)"
                } else {
                    " (no crate tests/, no xtask code outside its closure, no scripts/ci)"
                }
            );
        }
        Err(e) => {
            println!("proof inputs of `{name}` cannot be resolved: {e}");
            println!("  an incremental run re-proves this gate every time");
            return 1;
        }
    }
    match proof_inputs::fingerprint(root, &[g]).remove(name) {
        Some(Ok(d)) => println!("digest {} over {} tracked file(s)", d.hash, d.files),
        Some(Err(e)) => println!("digest unavailable: {e}"),
        None => {}
    }
    0
}

/// Whether a falsifier run re-proves a gate or carries its recorded proof.
#[derive(Debug, PartialEq, Eq)]
enum Decision {
    Carry { proven_at: u64 },
    Reprove(String),
}

/// The carry rule. A proof is carried ONLY when every one of these holds:
/// `--all` is not set; it is not the canary (the runner's own self-check runs
/// every time, and costs nothing); the ledger has a record; the record is as
/// declared, against a mutation the registry still declares; it is within the
/// freshness window; and its recorded inputs digest equals the digest of the
/// tree now. A missing digest on EITHER side (a legacy record, or inputs that
/// cannot be resolved) re-proves.
fn decide(
    entry: Option<&serde_json::Value>,
    g: &Gate,
    digest: Option<&proof_inputs::Digest>,
    now: u64,
    force_all: bool,
) -> Decision {
    if force_all {
        return Decision::Reprove("--all".into());
    }
    if g.expect == Expect::Vacuous {
        return Decision::Reprove("the canary is re-run by every falsifier run".into());
    }
    let Some(e) = entry else {
        return Decision::Reprove("no recorded proof".into());
    };
    if e.get("outcome").and_then(|o| o.as_str()) != Some("as-declared") {
        return Decision::Reprove("the recorded proof is not as declared".into());
    }
    if !recorded_mutations_declared(e, g) {
        return Decision::Reprove("the recorded mutation(s) differ from the registry".into());
    }
    let at = e
        .get("proven_at_unix")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if now.saturating_sub(at) > PROOF_WINDOW_DAYS * 86_400 {
        return Decision::Reprove(format!("the proof is older than {PROOF_WINDOW_DAYS}d"));
    }
    let Some(d) = digest else {
        return Decision::Reprove("the inputs digest cannot be computed".into());
    };
    match e.get("inputs_hash").and_then(|h| h.as_str()) {
        None => Decision::Reprove("the proof records no inputs digest".into()),
        Some(h) if h != d.hash => Decision::Reprove("its inputs changed since the proof".into()),
        Some(_) => Decision::Carry { proven_at: at },
    }
}

/// The `--reuse` rule. A proof is carried ONLY when: it is not the canary; the
/// ledger has a record, as declared, against exactly the declared mutations,
/// within the freshness window; and its `reuse_digest` equals `key`, this
/// checkout's and this host's full input digest (proof inputs, environment
/// fingerprint, toolchain). A record with no `reuse_digest` (older than the
/// field) is re-proven: equal sources on another image or toolchain are
/// another key.
fn decide_reuse(
    entry: Option<&serde_json::Value>,
    g: &Gate,
    key: Option<&str>,
    now: u64,
) -> Decision {
    if g.expect == Expect::Vacuous {
        return Decision::Reprove("the canary is re-run by every falsifier run".into());
    }
    let Some(e) = entry else {
        return Decision::Reprove("no recorded proof".into());
    };
    if e.get("outcome").and_then(|o| o.as_str()) != Some("as-declared") {
        return Decision::Reprove("the recorded proof is not as declared".into());
    }
    if !recorded_mutations_declared(e, g) {
        return Decision::Reprove("the recorded mutation(s) differ from the registry".into());
    }
    let at = e
        .get("proven_at_unix")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if now.saturating_sub(at) > PROOF_WINDOW_DAYS * 86_400 {
        return Decision::Reprove(format!("the proof is older than {PROOF_WINDOW_DAYS}d"));
    }
    let Some(key) = key else {
        return Decision::Reprove("the inputs digest cannot be computed".into());
    };
    match e.get("reuse_digest").and_then(|h| h.as_str()) {
        None => Decision::Reprove("the proof records no full input digest".into()),
        Some(h) if h != key => Decision::Reprove(
            "its full input digest (sources, environment, toolchain) differs".into(),
        ),
        Some(_) => Decision::Carry { proven_at: at },
    }
}

/// Every proof record under `dir` (any depth): the `gates` map of each
/// `*.json` ledger an earlier release check uploaded. Sorted by path, so the
/// choice among equal candidates is stable.
fn candidate_ledgers(dir: &Path) -> Vec<serde_json::Map<String, serde_json::Value>> {
    let mut files = Vec::new();
    let mut work = vec![dir.to_path_buf()];
    while let Some(d) = work.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                work.push(p);
            } else if p.extension().is_some_and(|x| x == "json") {
                files.push(p);
            }
        }
    }
    files.sort();
    files
        .iter()
        .filter_map(|f| std::fs::read_to_string(f).ok())
        .filter_map(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .filter_map(|v| v.get("gates").and_then(|g| g.as_object()).cloned())
        .collect()
}

/// The newest candidate record of `g` that [`decide_reuse`] carries under
/// `key`, with its proof time.
fn best_candidate<'a>(
    ledgers: &'a [serde_json::Map<String, serde_json::Value>],
    g: &Gate,
    key: Option<&str>,
    now: u64,
) -> Option<(&'a serde_json::Value, u64)> {
    ledgers
        .iter()
        .filter_map(|l| l.get(g.name))
        .filter_map(|e| match decide_reuse(Some(e), g, key, now) {
            Decision::Carry { proven_at } => Some((e, proven_at)),
            Decision::Reprove(_) => None,
        })
        .max_by_key(|(_, at)| *at)
}

/// The full input digest of a gate: the hash [`Proofs::record_with`] stores
/// as `reuse_digest`.
fn reuse_key(root: &Path, d: &proof_inputs::Digest, env: &str, toolchain: &str) -> String {
    let key = reuse_digest_text(&d.hash, env, toolchain, d.crate_tests);
    proof_inputs::hash_text(root, &key).unwrap_or(key)
}

/// Every mutation id the ledger entry records is one the gate still declares,
/// and — when the entry lists them all — it lists every declared one.
fn recorded_mutations_declared(e: &serde_json::Value, g: &Gate) -> bool {
    let declared: Vec<&str> = g.mutations.as_slice().iter().map(|m| m.id).collect();
    if let Some(list) = e.get("mutations").and_then(|m| m.as_array()) {
        let recorded: Vec<&str> = list.iter().filter_map(|v| v.as_str()).collect();
        return declared.iter().all(|d| recorded.contains(d))
            && recorded.iter().all(|r| declared.contains(r));
    }
    let one = e
        .get("mutation")
        .and_then(|m| m.as_str())
        .unwrap_or_default();
    // A legacy single-mutation record only vouches for a single-mutation gate.
    declared.len() == 1 && declared[0] == one
}

/// The mutations of `gate` a falsifier run applies: all of them, or, when the
/// `--mutation` filter names any of the gate's own ids, exactly those.
///
/// It exists so one gate's proof can be split across CI jobs. The `corpus`
/// gate's proof is a cold baseline plus two mutated runs, each a build and run
/// of every behavioural case (1,256 s in one job, release run 38764879819).
/// One job per mutation runs the baseline twice but halves the longest job. A
/// partial run never records a proof (see `run_falsifiers`).
fn mutations_to_run(gate: &Gate, filter: &[String]) -> Vec<registry::Mutation> {
    let all = gate.mutations.as_slice();
    let named: Vec<registry::Mutation> = all
        .iter()
        .filter(|m| filter.iter().any(|f| f == m.id))
        .copied()
        .collect();
    if named.is_empty() {
        all.to_vec()
    } else {
        named
    }
}

/// `gate`, or, when `--mutation` narrows its mutations, a copy of it that
/// declares only those. The falsifier runner (`falsify.rs`, a proof input of
/// every gate) is unchanged: it is handed a gate whose declared set is the
/// filtered one. The copy lives for the rest of the process, as a registry
/// entry does.
fn with_mutations(gate: &'static Gate, filter: &[String]) -> &'static Gate {
    let ms = mutations_to_run(gate, filter);
    if ms.len() == gate.mutations.as_slice().len() {
        return gate;
    }
    let ms: &'static [registry::Mutation] = Box::leak(ms.into_boxed_slice());
    Box::leak(Box::new(Gate {
        name: gate.name,
        tier: gate.tier,
        // The selection already kept this gate for the platform the run is on,
        // and the runner never reads `platforms`; the copy names that one.
        platforms: registry::Platforms::new(Box::leak(Box::new([Platform::current()]))),
        budget_s: gate.budget_s,
        expected: gate.expected,
        mutations: registry::Mutations::new(ms),
        expect: gate.expect,
        body: gate.body,
        summary: gate.summary,
    }))
}

/// The gates a falsifier run considers, in registry order.
fn falsifier_selection(o: &Opts) -> Vec<&'static Gate> {
    let mut out = Vec::new();
    for g in GATES {
        if !g.platforms.contains(Platform::current()) {
            continue;
        }
        // A blocked gate has no green baseline to falsify — by declaration it
        // does not run. Its own falsifying property (the expiry flipping it to
        // FAIL) is harness logic, not a gate assertion, and is proven by
        // `registry`'s and `state`'s unit tests instead of by a mutation run.
        if registry::block_for(g.name).is_some() {
            continue;
        }
        // The canary proves the RUNNER can say "this proved nothing". It runs
        // in every falsifier run, whatever the selection — it is instant, and a
        // run whose runner is broken must not be able to report PASS.
        if g.expect == Expect::Vacuous {
            out.push(g);
            continue;
        }
        if !o.only.is_empty() {
            // Deliberate selection overrides everything, as for `run_suite`.
            if !o.only.iter().any(|n| n == g.name) {
                continue;
            }
        } else if let Some(tier) = o.tier {
            // `--tier` scopes the sweep to one tier, so a nightly job can verify
            // the falsifiers of exactly the gates it has the environment for —
            // the full-registry sweep needs every gate's world (Neovim, real
            // servers, a cold FFI install) at once and cannot fit one runner.
            // Applied ONLY when a tier is named: a bare `--verify-falsifiers`
            // with no `--tier` and no `--only` still sweeps the whole registry,
            // which is the behaviour `tests/harness_e2e.rs` and the release
            // path depend on.
            if g.tier != tier {
                continue;
            }
        }
        // The hang self-test never passes by design, so its baseline can never
        // be green and falsifying it is meaningless. It is exercised by the
        // harness's own tests instead.
        if g.name == "selftest-hang" && o.only.is_empty() {
            continue;
        }
        out.push(g);
    }
    out
}

/// The falsification-proof ledger.
struct Proofs {
    entries: serde_json::Map<String, serde_json::Value>,
}

impl Proofs {
    fn load(root: &Path) -> Proofs {
        let entries = std::fs::read_to_string(proof_ledger_path(root))
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| v.get("gates").cloned())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        Proofs { entries }
    }

    /// Is this gate's falsification proven within the window, AGAINST A
    /// MUTATION THE REGISTRY STILL DECLARES?
    ///
    /// The last clause is not decoration. A proof is evidence about a
    /// (gate, mutation) pair; renaming or replacing the mutation retires the
    /// evidence with it. Reading only `observed` let `config-matrix` render
    /// PROVEN under `--require-proofs` on a record taken against
    /// `config-matrix.claim-a-dead-builder-is-alive`, which commit `4a118e39`
    /// had deleted — the same defect the coverage ledger carried.
    fn fresh(&self, gate: &str, digest: Option<&proof_inputs::Digest>) -> bool {
        let Some(e) = self.entries.get(gate) else {
            return false;
        };
        if e.get("outcome").and_then(|o| o.as_str()) != Some("as-declared") {
            return false;
        }
        let recorded = e
            .get("mutation")
            .and_then(|m| m.as_str())
            .unwrap_or_default();
        let declared = registry::GATES
            .iter()
            .find(|g| g.name == gate)
            .is_some_and(|g| g.mutations.as_slice().iter().any(|m| m.id == recorded));
        if !declared {
            return false;
        }
        let at = e
            .get("proven_at_unix")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let now = now_unix();
        if now.saturating_sub(at) > PROOF_WINDOW_DAYS * 86_400 {
            return false;
        }
        // A proof that records the digest of its inputs vouches only for a tree
        // whose inputs still hash the same. A proof taken before digests were
        // recorded has nothing to compare and is judged by its age alone.
        match e.get("inputs_hash").and_then(|h| h.as_str()) {
            None => true,
            Some(h) => digest.is_some_and(|d| d.hash == h),
        }
    }

    /// Bank a run's outcomes, ONE record per gate.
    ///
    /// A gate with several mutations used to get one record per mutation, each
    /// overwriting the last — so a gate whose FIRST mutation stayed green and
    /// whose second went red was recorded as proven. The record is now the
    /// conjunction: as declared only when every mutation was.
    #[cfg(test)]
    fn record(
        root: &Path,
        reports: &[falsify::FalsifyReport],
        digests: &std::collections::BTreeMap<String, Result<proof_inputs::Digest, String>>,
    ) -> std::io::Result<()> {
        Proofs::record_with(root, reports, digests, &Provenance::default())
    }

    /// Bank a run's outcomes, ONE record per gate, stamped with `prov`: the run
    /// it was taken in, the baseline's assertion count, and the environment of
    /// the baseline and of every mutated run. `harness --assemble` reads these
    /// stamps to give the release its verdict from the proofs of the same run.
    fn record_with(
        root: &Path,
        reports: &[falsify::FalsifyReport],
        digests: &std::collections::BTreeMap<String, Result<proof_inputs::Digest, String>>,
        prov: &Provenance,
    ) -> std::io::Result<()> {
        let path = proof_ledger_path(root);
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        let mut map = Proofs::load(root).entries;
        let now = now_unix();
        let mut order: Vec<&'static str> = Vec::new();
        for r in reports {
            if !order.contains(&r.gate) {
                order.push(r.gate);
            }
        }
        for gate in order {
            let rs: Vec<&falsify::FalsifyReport> =
                reports.iter().filter(|r| r.gate == gate).collect();
            let inconclusive = |r: &falsify::FalsifyReport| {
                matches!(r.outcome, falsify::Falsified::Inconclusive(_))
            };
            // Real evidence against the gate: a mutation that ran and did not
            // behave as declared. It always overwrites.
            let defect = rs.iter().find(|r| !r.as_declared && !inconclusive(r));
            // AN INCONCLUSIVE RUN MUST NOT ERASE A RECORDED PROOF.
            //
            // `INCONCLUSIVE` means the run could not establish anything —
            // typically because the gate's BASELINE was red for an
            // environmental reason. It is not evidence that the mutation fails
            // to falsify; it is the absence of evidence either way.
            //
            // Demonstrated on this branch: a full `--verify-falsifiers` sweep on
            // a host with no `SKY_TEST_POSTGRES_DSN` reported INCONCLUSIVE for
            // `apps-ledger-postgres` and `apps-fleet` — correctly, they cannot
            // run without a server — and then OVERWROTE their `PROVEN` records
            // with `NOT-as-declared`. `--require-proofs` would then have
            // rendered both UNPROVEN and the coverage ledger would have scored
            // their surfaces down, all because of a missing env var on a
            // laptop. That is the same class as a `--bless` dropping a row for
            // a project that did not emit locally: an environment-dependent run
            // destroying a measurement taken somewhere it WAS possible.
            //
            // The existing record is left alone instead — including its inputs
            // digest, which describes the tree it WAS taken on, so an
            // incremental run re-attempts the gate next time rather than
            // carrying it. It carries its own 30-day freshness window, so a
            // proof that is never re-established still expires on its own.
            // Only the timestamp of the failed attempt is noted, so the attempt
            // is visible rather than silent.
            if defect.is_none() {
                if let Some(first_inconclusive) = rs.iter().find(|r| inconclusive(r)) {
                    if let Some(existing) = map.get_mut(gate) {
                        if existing.get("outcome").and_then(|o| o.as_str()) == Some("as-declared") {
                            if let Some(obj) = existing.as_object_mut() {
                                obj.insert(
                                    "last_inconclusive_at_unix".into(),
                                    serde_json::json!(now),
                                );
                            }
                            continue;
                        }
                    }
                    let mut entry = serde_json::json!({
                        "mutation": first_inconclusive.mutation,
                        "mutations": rs.iter().map(|r| r.mutation).collect::<Vec<_>>(),
                        "observed": first_inconclusive.outcome.label(),
                        "outcome": "NOT-as-declared",
                        "proven_at_unix": now,
                    });
                    prov.stamp(&mut entry, &rs);
                    map.insert(gate.to_string(), entry);
                    continue;
                }
            }
            let (head, as_declared) = match defect {
                Some(d) => (*d, false),
                None => (rs[0], true),
            };
            let mut entry = serde_json::json!({
                "mutation": head.mutation,
                "mutations": rs.iter().map(|r| r.mutation).collect::<Vec<_>>(),
                "observed": head.outcome.label(),
                "outcome": if as_declared { "as-declared" } else { "NOT-as-declared" },
                "proven_at_unix": now,
            });
            // The digest of the inputs this proof was taken against. Absent when
            // it could not be computed, which makes the next incremental run
            // re-prove the gate and `--require-proofs` judge it by age.
            if let Some(Ok(d)) = digests.get(gate) {
                entry["inputs_hash"] = serde_json::json!(d.hash);
                entry["inputs_files"] = serde_json::json!(d.files);
            }
            prov.stamp(&mut entry, &rs);
            // THE REUSE KEY: the gate's full input digest. It joins the proof
            // inputs (sources), the environment of the baseline (runner image,
            // tools, services) and the toolchain. A later digest-reuse path may
            // carry a result only when this key matches exactly; equal sources
            // on another image or toolchain are another key.
            if let (Some(Ok(d)), Some(env)) = (
                digests.get(gate),
                entry["baseline"]["env"].as_str().map(str::to_string),
            ) {
                // Named `reuse_digest`, not `reuse_key`: gitleaks' generic-api-key
                // rule reads `"reuse_key": "<hex>"` in the committed ledger as
                // a secret (release run 51901667285).
                entry["reuse_digest"] = serde_json::json!(reuse_key(root, d, &env, &toolchain()));
            }
            map.insert(gate.to_string(), entry);
        }
        write_ledger(&path, map)
    }
}

impl Proofs {
    /// Put records carried from an earlier release check (`--reuse-from`) into
    /// this checkout's ledger, replacing what it held for those gates.
    fn adopt(root: &Path, records: &[(&str, serde_json::Value)]) -> std::io::Result<()> {
        let mut map = Proofs::load(root).entries;
        for (g, e) in records {
            map.insert(g.to_string(), e.clone());
        }
        write_ledger(&proof_ledger_path(root), map)
    }

    /// Stamp the carried records of `gates` into this run (`--reuse`): `run`
    /// becomes this run, `cold` false, and `reused_from` names the run that
    /// took the proof. Everything else (the digests, the baseline, the
    /// evidence) is the recorded proof, unchanged.
    fn stamp_reused(root: &Path, gates: &[&str], prov: &Provenance) -> std::io::Result<()> {
        let mut map = Proofs::load(root).entries;
        for g in gates {
            let Some(entry) = map.get_mut(*g) else {
                continue;
            };
            stamp_reused_entry(entry, prov);
        }
        write_ledger(&proof_ledger_path(root), map)
    }
}

/// [`Proofs::stamp_reused`] for one record.
fn stamp_reused_entry(entry: &mut serde_json::Value, prov: &Provenance) {
    let from = entry.get("run").cloned().unwrap_or(serde_json::Value::Null);
    if let Some(id) = &prov.run_id {
        entry["run"] = serde_json::json!({
            "id": id,
            "attempt": prov.run_attempt,
            "job": prov.job.clone().unwrap_or_default(),
        });
    }
    entry["cold"] = serde_json::json!(false);
    entry["reused_from"] = from;
}

/// Write a proof ledger: `gates` under the fixed note and window.
fn write_ledger(
    path: &Path,
    map: serde_json::Map<String, serde_json::Value>,
) -> std::io::Result<()> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    {
        let doc = serde_json::json!({
            "note": "Written by `xtask harness --verify-falsifiers`. A gate absent here, \
                     older than the declared window, or whose `inputs_hash` no longer \
                     matches its proof inputs (`harness --explain-inputs <gate>`), \
                     renders UNPROVEN under `--require-proofs` and is re-proven by the \
                     next incremental run. The release does not read this file: its \
                     `suite-verdict` job (`harness --assemble`) checks the proofs the \
                     release's own falsifier jobs took, and offers the merged result as \
                     a pull request.",
            "window_days": PROOF_WINDOW_DAYS,
            "gates": map,
        });
        std::fs::write(path, serde_json::to_vec_pretty(&doc)?)
    }
}

/// Where and in what environment a proof was taken.
///
/// The run identity comes from the CI runner (`GITHUB_RUN_ID`,
/// `GITHUB_RUN_ATTEMPT`, `GITHUB_JOB`). A local run has none, so its records
/// carry no `run` stamp and no release verdict can count them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Provenance {
    pub run_id: Option<String>,
    pub run_attempt: u64,
    pub job: Option<String>,
    /// The proof was taken with nothing carried (`--all`). A tag run and the
    /// nightly require it (`harness --assemble --require-cold`), so a later
    /// digest-reuse path can never stand in for a cold run there.
    pub cold: bool,
}

impl Provenance {
    fn from_env(_root: &Path, cold: bool) -> Provenance {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        Provenance {
            run_id: var("GITHUB_RUN_ID"),
            run_attempt: var("GITHUB_RUN_ATTEMPT")
                .and_then(|a| a.parse().ok())
                .unwrap_or(0),
            job: var("GITHUB_JOB"),
            cold,
        }
    }

    /// Add the run stamp, the baseline and the per-mutation evidence of one
    /// gate's reports to its ledger entry.
    fn stamp(&self, entry: &mut serde_json::Value, rs: &[&falsify::FalsifyReport]) {
        if let Some(id) = &self.run_id {
            entry["run"] = serde_json::json!({
                "id": id,
                "attempt": self.run_attempt,
                "job": self.job.clone().unwrap_or_default(),
            });
        }
        entry["platform"] = serde_json::json!(Platform::current().label());
        entry["cold"] = serde_json::json!(self.cold);
        entry["toolchain"] = serde_json::json!(toolchain());
        if let Some(first) = rs.first() {
            entry["baseline"] = serde_json::json!({
                "assertions": first.measured.baseline_assertions,
                "elapsed_s": first.measured.baseline_s,
                "env": first.measured.baseline_env,
            });
        }
        entry["evidence"] = serde_json::json!(rs
            .iter()
            .map(|r| serde_json::json!({
                "mutation": r.mutation,
                "observed": r.outcome.label(),
                "mutated_assertions": r.measured.mutated_assertions,
                "mutated_timed_out": r.measured.mutated_timed_out,
                "env": r.measured.mutated_env,
                "phases_s": {
                    "baseline": r.measured.baseline_s,
                    "rebuild": r.measured.rebuild_s,
                    "mutated": r.measured.mutated_s,
                    "revert_rebuild": r.measured.revert_rebuild_s,
                },
            }))
            .collect::<Vec<_>>());
    }
}

/// The parts of this process's environment a gate's verdict can depend on,
/// hashed. It names the runner image and which tools and services are present
/// (presence only: never a value, never a secret). It excludes the run, the
/// job and the time, so two runs on the same image with the same tools agree.
///
/// A falsifier proof takes it before the baseline and before each mutated run.
/// `harness --assemble` refuses a proof whose mutated run saw another
/// environment than its green baseline: a gate that went red because a tool
/// was missing has not been falsified.
pub(crate) fn env_fingerprint(root: &Path) -> String {
    let text = env_fingerprint_text(&|k| std::env::var_os(k), &toolchain());
    proof_inputs::hash_text(root, &text).unwrap_or(text)
}

/// The text `env_fingerprint` hashes, over an environment lookup (so a test
/// can give it a fixed environment).
fn env_fingerprint_text(
    var: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    toolchain: &str,
) -> String {
    // Runner identity: the image, not the job or the run.
    const IDENTITY: &[&str] = &["RUNNER_OS", "RUNNER_ARCH", "ImageOS", "ImageVersion"];
    // Services and tools a gate may need, by PRESENCE only.
    const PRESENT: &[&str] = &[
        "SKY_POSTGRES_BIN",
        "SKY_TEST_POSTGRES_DSN",
        "SKY_PG_MAJOR",
        "SKY_LIVE_TESTS",
    ];
    const TOOLS: &[&str] = &[
        "git", "go", "cargo", "rustc", "node", "npx", "nvim", "psql", "pg_ctl", "initdb",
        "sqlite3", "brotli", "docker", "xcrun", "java", "adb", "emulator", "zig",
    ];
    let mut t = format!(
        "platform={}\ntoolchain={toolchain}\n",
        Platform::current().label()
    );
    for k in IDENTITY {
        let v = var(k)
            .map(|v| v.to_string_lossy().into_owned())
            .unwrap_or_default();
        t.push_str(&format!("{k}={v}\n"));
    }
    for k in PRESENT {
        t.push_str(&format!("{k}:{}\n", var(k).is_some_and(|v| !v.is_empty())));
    }
    let path = var("PATH").unwrap_or_default();
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    for tool in TOOLS {
        let found = dirs.iter().any(|d| d.join(tool).is_file());
        t.push_str(&format!("tool:{tool}:{found}\n"));
    }
    t
}

/// The text the reuse digest hashes: the gate's own inputs, the shared tree
/// its verdict reads, the environment and the toolchain.
fn reuse_digest_text(inputs_hash: &str, env: &str, toolchain: &str, crate_tests: bool) -> String {
    reuse_digest_text_with(
        inputs_hash,
        env,
        toolchain,
        &verdict_tree_digest(crate_tests),
    )
}

/// [`reuse_digest_text`] over an explicit shared-tree digest.
///
/// v3 (2026-12-28): `tree` is the [`verdict_tree_digest`], not every tracked
/// file. Under v2 the whole tree was the key, and the only recorded proofs
/// came from main's tag runs, so a dispatched check reused almost nothing
/// (release run 52183159563: 0 of 73 gates carried; every record "differs").
fn reuse_digest_text_with(inputs_hash: &str, env: &str, toolchain: &str, tree: &str) -> String {
    format!(
        "sky-gate-reuse-v3\ninputs={inputs_hash}\ntree={tree}\nenv={env}\ntoolchain={toolchain}\n"
    )
}

/// Tracked paths whose content decides no gate's verdict, left out of the
/// source-tree digest: documentation a reader reads (not the error pages the
/// compiler links, not the ledgers and budgets gates read), the workflows,
/// and the records the release writes as outputs (the proof ledger, the
/// coverage ledger generated over it, the measured CI costs).
fn verdict_inert(path: &str) -> bool {
    const OUTPUTS: &[&str] = &[
        "docs/coverage/falsifier-proofs.json",
        "docs/coverage/ledger.json",
        "docs/coverage/ledger.md",
        "docs/perf/ci-gate-costs.json",
        "docs/perf/ci-timings.md",
    ];
    if OUTPUTS.contains(&path) || path.starts_with(".github/") {
        return true;
    }
    if !path.ends_with(".md") {
        return false;
    }
    if !path.contains('/') {
        return true;
    }
    if let Some(rest) = path.strip_prefix("docs/") {
        return !(rest.starts_with("errors/")
            || rest.starts_with("coverage/")
            || rest.starts_with("perf/"));
    }
    false
}

/// Tracked paths that only SOME gates read, and that a gate which reads them
/// already has in its own proof inputs (`inputs_hash`: the body closure, the
/// `xtask` modules it calls, every path its literals and scripts name). They
/// are left out of the SHARED part of the reuse key, so a change to one gate's
/// code, a crate's tests or a CI helper does not re-prove every other gate.
///
/// * `rust/crates/xtask/src/**` but `harness/mod.rs`: a gate runs only the
///   modules its closure calls (in its inputs), the runner (`falsify.rs`,
///   `child.rs`, in every gate's inputs) and the verdict rule (`classify`, in
///   `harness/mod.rs`, kept here).
/// * `rust/crates/xtask/tests/**`: the workflow and repo-shape tests no gate
///   runs (a gate that reads a file there names it).
/// * `rust/crates/<c>/tests/**`, unless `crate_tests`: a crate's test targets
///   and fixtures. A gate that runs `cargo test --test …` keeps every crate's
///   tests in its key; a fixture a gate builds is named in its inputs.
/// * `scripts/ci/**`: workflow helpers. A gate that runs one names it.
/// * `runtime-go/**/*_test.go` and `runtime-go/**/testdata/**`: Go test code,
///   compiled into no Sky app. The Go runtime gates name `runtime-go` and so
///   carry it all in their inputs.
fn verdict_gate_specific(path: &str, crate_tests: bool) -> bool {
    if path.starts_with("rust/crates/xtask/src/") {
        return path != "rust/crates/xtask/src/harness/mod.rs";
    }
    if path.starts_with("rust/crates/xtask/tests/") || path.starts_with("scripts/ci/") {
        return true;
    }
    if path.starts_with("runtime-go/")
        && (path.ends_with("_test.go") || path.contains("/testdata/"))
    {
        return true;
    }
    if !crate_tests {
        let parts: Vec<&str> = path.splitn(5, '/').collect();
        if parts.len() >= 5 && parts[0] == "rust" && parts[1] == "crates" && parts[3] == "tests" {
            return true;
        }
    }
    false
}

/// The SHARED part of the reuse key: a hash of every tracked file (path, mode,
/// blob) but the [`verdict_inert`] and [`verdict_gate_specific`] ones. A
/// gate's proof inputs (`inputs_hash`) name what its MUTATION depends on; its
/// VERDICT also depends on the compiler, the stdlib, the runtime and every
/// fixture it builds, which the proof inputs leave out on purpose (`--all`
/// covers them). This digest is that toolchain. `dirty-<pid>` (never reused)
/// when the tree cannot be read or the working tree differs from the index
/// outside the inert paths.
fn verdict_tree_digest(crate_tests: bool) -> String {
    static D: [std::sync::OnceLock<String>; 2] =
        [std::sync::OnceLock::new(), std::sync::OnceLock::new()];
    D[usize::from(crate_tests)]
        .get_or_init(|| {
            let root = crate::repo_root();
            let git = |args: &[&str]| {
                std::process::Command::new("git")
                    .arg("-C")
                    .arg(&root)
                    .args(args)
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            };
            let Some(list) = git(&["ls-files", "-s"]) else {
                return "unreadable".into();
            };
            let dirty = git(&["diff", "--name-only", "HEAD"]).map(|d| {
                d.lines()
                    .filter(|p| !p.trim().is_empty() && !verdict_inert(p.trim()))
                    .count()
            });
            if dirty != Some(0) {
                // A tree the index does not describe: a digest of it would vouch
                // for files it never hashed. A unique value never matches.
                return format!("dirty-{}", std::process::id());
            }
            proof_inputs::hash_text(&root, &verdict_tree_text(&list, crate_tests))
                .unwrap_or_else(|_| "unhashable".into())
        })
        .clone()
}

/// The `git ls-files -s` lines [`verdict_tree_digest`] hashes.
fn verdict_tree_text(ls_files: &str, crate_tests: bool) -> String {
    ls_files
        .lines()
        .filter(|l| {
            l.split_once('\t')
                .is_some_and(|(_, p)| !verdict_inert(p) && !verdict_gate_specific(p, crate_tests))
        })
        .map(|l| format!("{l}\n"))
        .collect()
}

/// The Rust and Go toolchains this process builds with, read once.
fn toolchain() -> String {
    static T: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let out = |cmd: &str, args: &[&str]| {
            std::process::Command::new(cmd)
                .args(args)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_else(|| "absent".into())
        };
        format!(
            "rustc={}; go={}",
            out("rustc", &["--version"]),
            out("go", &["env", "GOVERSION"])
        )
    })
    .clone()
}

#[cfg(test)]
mod provenance_tests {
    use super::*;

    /// The fingerprint names the runner image, the toolchain, and which tools
    /// and services are PRESENT. It never carries a value of a service
    /// variable (a DSN holds a password), and never the run or the job, so two
    /// jobs on one image agree.
    #[test]
    fn the_environment_fingerprint_names_presence_never_a_value() {
        let env = |k: &str| -> Option<std::ffi::OsString> {
            match k {
                "ImageVersion" => Some("20261220.1".into()),
                "SKY_TEST_POSTGRES_DSN" => Some("postgres://u:hunter2@h/db".into()),
                "GITHUB_JOB" => Some("gate-falsifiers-1".into()),
                "GITHUB_RUN_ID" => Some("42".into()),
                _ => None,
            }
        };
        let t = env_fingerprint_text(&env, "rustc=1; go=go1.27.5");
        assert!(t.contains("ImageVersion=20261220.1"), "{t}");
        assert!(t.contains("toolchain=rustc=1; go=go1.27.5"), "{t}");
        assert!(t.contains("SKY_TEST_POSTGRES_DSN:true"), "{t}");
        assert!(!t.contains("hunter2"), "a service value leaked: {t}");
        assert!(!t.contains("gate-falsifiers-1") && !t.contains("42"), "{t}");
        let other = env_fingerprint_text(&env, "rustc=2; go=go1.27.5");
        assert_ne!(t, other, "a toolchain change must change the fingerprint");
    }

    /// The reuse key changes with each of its three parts.
    #[test]
    fn the_reuse_digest_joins_sources_environment_and_toolchain() {
        let k = reuse_digest_text("src", "env", "tc", false);
        assert_ne!(k, reuse_digest_text("src2", "env", "tc", false));
        assert_ne!(k, reuse_digest_text("src", "env2", "tc", false));
        assert_ne!(k, reuse_digest_text("src", "env", "tc2", false));
    }

    /// A run with a run id stamps it; a cold (`--all`) run says so.
    #[test]
    fn a_ci_record_carries_its_run_and_whether_it_was_cold() {
        let prov = Provenance {
            run_id: Some("7".into()),
            run_attempt: 2,
            job: Some("gate-falsifiers-3".into()),
            cold: true,
        };
        let mut e = serde_json::json!({});
        prov.stamp(&mut e, &[]);
        assert_eq!(e["run"]["id"], "7");
        assert_eq!(e["run"]["attempt"], 2);
        assert_eq!(e["run"]["job"], "gate-falsifiers-3");
        assert_eq!(e["cold"], true);
        let mut local = serde_json::json!({});
        Provenance::default().stamp(&mut local, &[]);
        assert!(
            local.get("run").is_none(),
            "a local run must carry no run stamp"
        );
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod proof_ledger_tests {
    use super::*;
    use falsify::{Falsified, FalsifyReport};

    fn report(gate: &'static str, outcome: Falsified) -> FalsifyReport {
        let as_declared = matches!(outcome, Falsified::Proven);
        FalsifyReport {
            gate,
            mutation: "m",
            outcome,
            as_declared,
            detail: String::new(),
            measured: Default::default(),
        }
    }

    fn write_ledger(dir: &Path, body: &str) {
        std::fs::create_dir_all(dir.join("docs/coverage")).unwrap();
        std::fs::write(dir.join(PROOF_LEDGER), body).unwrap();
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sky-proof-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// THE REGRESSION. An INCONCLUSIVE run must not erase a recorded proof.
    ///
    /// Observed for real: a full `--verify-falsifiers` sweep on a host with no
    /// `SKY_TEST_POSTGRES_DSN` overwrote `apps-ledger-postgres`' and
    /// `apps-fleet`'s `PROVEN` records with `NOT-as-declared`, because their
    /// baselines could not run at all. `--require-proofs` would then have
    /// rendered both UNPROVEN, and the coverage ledger would have scored their
    /// surfaces down — over a missing environment variable on a laptop.
    #[test]
    fn an_inconclusive_run_does_not_erase_a_recorded_proof() {
        let root = scratch_dir("keeps");
        write_ledger(
            &root,
            r#"{"gates":{"apps-fleet":{"mutation":"m","observed":"PROVEN",
                "outcome":"as-declared","proven_at_unix":1786369944}}}"#,
        );

        Proofs::record(
            &root,
            &[report(
                "apps-fleet",
                Falsified::Inconclusive("no DSN".into()),
            )],
            &Default::default(),
        )
        .unwrap();

        let after = Proofs::load(&root);
        let e = after
            .entries
            .get("apps-fleet")
            .expect("the row must survive");
        assert_eq!(e["outcome"], "as-declared", "the proof was erased");
        assert_eq!(e["observed"], "PROVEN");
        assert_eq!(
            e["proven_at_unix"], 1786369944,
            "the proof's age must not be refreshed"
        );
        // The failed attempt is visible rather than silent.
        assert!(e.get("last_inconclusive_at_unix").is_some());
    }

    /// The other direction: INCONCLUSIVE must still be RECORDED when there is
    /// no prior proof to protect. Silence would read as "never attempted".
    #[test]
    fn an_inconclusive_run_is_recorded_when_there_is_no_prior_proof() {
        let root = scratch_dir("fresh");
        write_ledger(&root, r#"{"gates":{}}"#);

        Proofs::record(
            &root,
            &[report(
                "apps-fleet",
                Falsified::Inconclusive("no DSN".into()),
            )],
            &Default::default(),
        )
        .unwrap();

        let after = Proofs::load(&root);
        let e = after.entries.get("apps-fleet").expect("must be recorded");
        assert_eq!(e["outcome"], "NOT-as-declared");
        assert!(
            !after.fresh("apps-fleet", None),
            "INCONCLUSIVE must never render a gate proven"
        );
    }

    /// A real VACUOUS on a `Falsifiable` gate is a genuine defect finding and
    /// MUST overwrite a prior proof — it is evidence, not the absence of it.
    /// Only INCONCLUSIVE is protective.
    #[test]
    fn a_vacuous_result_still_overwrites_a_prior_proof() {
        let root = scratch_dir("vacuous");
        write_ledger(
            &root,
            r#"{"gates":{"roundtrip":{"mutation":"m","observed":"PROVEN",
                "outcome":"as-declared","proven_at_unix":1786369944}}}"#,
        );

        Proofs::record(
            &root,
            &[report("roundtrip", Falsified::Vacuous)],
            &Default::default(),
        )
        .unwrap();

        let after = Proofs::load(&root);
        let e = after.entries.get("roundtrip").unwrap();
        assert_eq!(e["observed"], "VACUOUS");
        assert_eq!(e["outcome"], "NOT-as-declared");
        assert!(!after.fresh("roundtrip", None));
    }
}

#[cfg(test)]
mod incremental_tests {
    use super::*;
    use falsify::{Falsified, FalsifyReport};
    use proof_inputs::Digest;

    const NOW: u64 = 2_000_000_000;

    fn gate(name: &str) -> &'static Gate {
        registry::find(name).expect("registered")
    }

    fn digest(h: &str) -> Digest {
        Digest {
            hash: h.into(),
            files: 1,
            crate_tests: false,
        }
    }

    fn proof(mutation: &str, hash: Option<&str>, at: u64) -> serde_json::Value {
        let mut v = serde_json::json!({
            "mutation": mutation,
            "observed": "PROVEN",
            "outcome": "as-declared",
            "proven_at_unix": at,
        });
        if let Some(h) = hash {
            v["inputs_hash"] = serde_json::json!(h);
        }
        v
    }

    /// `--reuse` carries a proof only on an EXACT full input digest: equal
    /// sources on another environment or toolchain re-prove, and a record from
    /// before the field re-proves.
    #[test]
    fn reuse_carries_only_on_an_exact_full_input_digest() {
        let g = gate("reject");
        let ids: Vec<&str> = g.mutations.as_slice().iter().map(|m| m.id).collect();
        let mut e = proof("reject.neutralise-axis", Some("abc"), NOW - 60);
        e["mutations"] = serde_json::json!(ids);
        assert!(
            matches!(
                decide_reuse(Some(&e), g, Some("k1"), NOW),
                Decision::Reprove(_)
            ),
            "a record with no reuse_digest must re-prove"
        );
        e["reuse_digest"] = serde_json::json!("k1");
        assert_eq!(
            decide_reuse(Some(&e), g, Some("k1"), NOW),
            Decision::Carry {
                proven_at: NOW - 60
            }
        );
        assert!(matches!(
            decide_reuse(Some(&e), g, Some("k2"), NOW),
            Decision::Reprove(_)
        ));
        assert!(matches!(
            decide_reuse(Some(&e), g, None, NOW),
            Decision::Reprove(_)
        ));
        // Out of the window, or not as declared: re-prove.
        assert!(matches!(
            decide_reuse(
                Some(&e),
                g,
                Some("k1"),
                NOW + PROOF_WINDOW_DAYS * 86_400 + 61
            ),
            Decision::Reprove(_)
        ));
        let mut bad = e.clone();
        bad["outcome"] = serde_json::json!("NOT-as-declared");
        assert!(matches!(
            decide_reuse(Some(&bad), g, Some("k1"), NOW),
            Decision::Reprove(_)
        ));
        // The canary always runs.
        assert!(matches!(
            decide_reuse(Some(&e), gate("canary"), Some("k1"), NOW),
            Decision::Reprove(_)
        ));
    }

    /// Only documentation, the workflows and the release's own output records
    /// are inert; code, the error pages, the ledgers gates read and the
    /// templates all count.
    #[test]
    fn the_source_tree_digest_leaves_out_only_inert_paths() {
        for p in [
            "README.md",
            "CHANGELOG.md",
            "docs/skyui/overview.md",
            ".github/workflows/release.yml",
            "docs/coverage/falsifier-proofs.json",
            "docs/perf/ci-gate-costs.json",
        ] {
            assert!(verdict_inert(p), "{p} should be inert");
        }
        for p in [
            "rust/crates/ty/src/infer.rs",
            "sky-stdlib/Sky/Core/List.sky",
            "docs/errors/E2001.md",
            "docs/coverage/removals.toml",
            "docs/perf/build-budget.json",
            "templates/CLAUDE.md",
            "rust/crates/ty/README.md",
            "scripts/build.sh",
        ] {
            assert!(!verdict_inert(p), "{p} decides verdicts");
        }
        let a = reuse_digest_text_with("i", "e", "t", "tree1");
        assert_ne!(a, reuse_digest_text_with("i", "e", "t", "tree2"));
    }

    /// The shared part of the reuse key leaves out what only some gates read
    /// (and those gates carry in their own inputs), and keeps the compiler,
    /// the runtime, the stdlib, the fixtures and the verdict rule.
    #[test]
    fn the_shared_verdict_tree_leaves_out_only_gate_specific_paths() {
        for p in [
            "rust/crates/xtask/src/ci_shards.rs",
            "rust/crates/xtask/src/harness/bodies.rs",
            "rust/crates/xtask/tests/workflows_parse.rs",
            "rust/crates/sky/tests/cli_verb_flow.rs",
            "rust/crates/ty/tests/reject/corpus/a.sky",
            "scripts/ci/ci-plan.py",
            "runtime-go/rt/image_gif_test.go",
            "runtime-go/rt/testdata/fuzz/FuzzImage/x",
        ] {
            assert!(verdict_gate_specific(p, false), "{p} is gate-specific");
        }
        for p in [
            "rust/crates/xtask/src/harness/mod.rs",
            "rust/crates/sky/src/main.rs",
            "rust/crates/ty/src/infer.rs",
            "rust/Cargo.lock",
            "runtime-go/rt/image_gif.go",
            "runtime-go/go.mod",
            "sky-stdlib/Sky/Core/List.sky",
            "examples/01-hello-world/src/Main.sky",
            "scripts/build.sh",
            "scripts/lib/with-timeout.sh",
            "rust/crates/xtask/coerce_floor.golden",
        ] {
            assert!(!verdict_gate_specific(p, false), "{p} is shared");
        }
        // A gate that runs `cargo test --test …` keeps the crates' tests.
        assert!(!verdict_gate_specific(
            "rust/crates/sky/tests/cli_verb_flow.rs",
            true
        ));
        assert!(verdict_gate_specific(
            "rust/crates/xtask/tests/workflows_parse.rs",
            true
        ));
        let ls = "100644 aaa 0\trust/crates/ty/src/infer.rs\n\
                  100644 bbb 0\trust/crates/sky/tests/a_flow.rs\n\
                  100644 ccc 0\tscripts/ci/ci-plan.py\n\
                  100644 ddd 0\tREADME.md\n";
        assert_eq!(
            verdict_tree_text(ls, false),
            "100644 aaa 0\trust/crates/ty/src/infer.rs\n"
        );
        assert_eq!(
            verdict_tree_text(ls, true),
            "100644 aaa 0\trust/crates/ty/src/infer.rs\n100644 bbb 0\trust/crates/sky/tests/a_flow.rs\n"
        );
    }

    /// A record from an earlier release check is carried on the same rule as
    /// a committed one: only its full input digest decides, and the newest
    /// matching record wins.
    #[test]
    fn a_candidate_from_an_earlier_check_is_carried_only_on_its_digest() {
        let g = gate("reject");
        let ids: Vec<&str> = g.mutations.as_slice().iter().map(|m| m.id).collect();
        let mut old = proof("reject.neutralise-axis", Some("abc"), NOW - 600);
        old["mutations"] = serde_json::json!(ids);
        old["reuse_digest"] = serde_json::json!("k1");
        let mut new = old.clone();
        new["proven_at_unix"] = serde_json::json!(NOW - 60);
        let mut other = old.clone();
        other["reuse_digest"] = serde_json::json!("k2");
        other["proven_at_unix"] = serde_json::json!(NOW - 1);
        let ledger = |e: &serde_json::Value| {
            let mut m = serde_json::Map::new();
            m.insert("reject".into(), e.clone());
            m
        };
        let ls = vec![ledger(&old), ledger(&new), ledger(&other)];
        let (_, at) = best_candidate(&ls, g, Some("k1"), NOW).expect("a match");
        assert_eq!(at, NOW - 60);
        assert!(best_candidate(&ls, g, Some("k3"), NOW).is_none());
        assert!(best_candidate(&ls, g, None, NOW).is_none());
        assert!(best_candidate(&[], g, Some("k1"), NOW).is_none());
        let dir = std::env::temp_dir().join(format!("sky-reuse-from-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("falsifier-proofs-gate-x-1")).unwrap();
        std::fs::write(
            dir.join("falsifier-proofs-gate-x-1/falsifier-proofs.json"),
            serde_json::json!({"gates": {"reject": new}}).to_string(),
        )
        .unwrap();
        std::fs::write(dir.join("junk.json"), "not json").unwrap();
        let found = candidate_ledgers(&dir);
        assert_eq!(found.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The reuse key joins the three parts, so each one changes it.
    #[test]
    fn the_reuse_key_moves_with_sources_environment_and_toolchain() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let k = reuse_key(&root, &digest("src"), "env", "tc");
        assert_ne!(k, reuse_key(&root, &digest("src2"), "env", "tc"));
        assert_ne!(k, reuse_key(&root, &digest("src"), "env2", "tc"));
        assert_ne!(k, reuse_key(&root, &digest("src"), "env", "tc2"));
        assert_eq!(k, reuse_key(&root, &digest("src"), "env", "tc"));
        // A gate that runs crate tests reads another shared tree.
        let mut ct = digest("src");
        ct.crate_tests = true;
        // (The two shared trees differ by `verdict_tree_text`, tested below;
        // this checkout may be dirty, which makes both `dirty-<pid>`.)
        let _ = reuse_key(&root, &ct, "env", "tc");
    }

    /// A reused record is stamped into this run, marked not cold, and names
    /// the run that took it; the proof itself is unchanged.
    #[test]
    fn a_reused_record_is_stamped_into_this_run_and_is_never_cold() {
        let mut e = proof("reject.neutralise-axis", Some("abc"), NOW - 60);
        e["run"] = serde_json::json!({"id": "111", "attempt": 1, "job": "gate-x"});
        e["cold"] = serde_json::json!(true);
        e["baseline"] = serde_json::json!({"assertions": 9, "env": "E"});
        let prov = Provenance {
            run_id: Some("222".into()),
            run_attempt: 2,
            job: Some("gate-y".into()),
            cold: false,
        };
        stamp_reused_entry(&mut e, &prov);
        assert_eq!(e["run"]["id"], "222");
        assert_eq!(e["cold"], false);
        assert_eq!(e["reused_from"]["id"], "111");
        assert_eq!(e["inputs_hash"], "abc");
        assert_eq!(e["baseline"]["assertions"], 9);
    }

    /// `--reuse` cannot be combined with `--all`, and both new flags belong
    /// to `--verify-falsifiers`.
    #[test]
    fn reuse_and_the_final_rebuild_flag_are_falsifier_options() {
        let a = |v: &[&str]| Opts::parse(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert!(a(&["--verify-falsifiers", "--reuse"]).is_ok());
        assert!(a(&["--verify-falsifiers", "--all", "--no-final-rebuild"]).is_ok());
        assert!(a(&["--verify-falsifiers", "--reuse", "--all"]).is_err());
        assert!(a(&["--verify-falsifiers", "--reuse", "--reuse-from", "d"]).is_ok());
        assert!(a(&["--verify-falsifiers", "--all", "--reuse-from", "d"]).is_err());
        assert!(a(&["--verify-falsifiers", "--reuse", "--plan-only"]).is_ok());
        assert!(a(&["--plan-only"]).is_err());
        assert!(a(&["--reuse"]).is_err());
        assert!(a(&["--no-final-rebuild"]).is_err());
    }

    /// An unchanged input set carries the recorded proof: no re-run.
    #[test]
    fn an_unchanged_input_carries_the_proof() {
        let g = gate("reject");
        let mut e = proof("reject.neutralise-axis", Some("abc"), NOW - 60);
        // The record names every mutation the gate declares (`reject` has
        // more than one since v0.33.0 P2's `reject.tuple-covers`), read from
        // the registry so a new mutation does not break this test.
        let ids: Vec<&str> = g.mutations.as_slice().iter().map(|m| m.id).collect();
        e["mutations"] = serde_json::json!(ids);
        assert_eq!(
            decide(Some(&e), g, Some(&digest("abc")), NOW, false),
            Decision::Carry {
                proven_at: NOW - 60
            }
        );
    }

    /// A changed input forces a re-proof.
    #[test]
    fn a_changed_input_forces_a_reproof() {
        let g = gate("reject");
        let e = proof("reject.neutralise-axis", Some("abc"), NOW - 60);
        assert!(matches!(
            decide(Some(&e), g, Some(&digest("abd")), NOW, false),
            Decision::Reprove(_)
        ));
    }

    /// A missing proof is re-proven.
    #[test]
    fn a_missing_proof_is_reproven() {
        assert!(matches!(
            decide(None, gate("reject"), Some(&digest("abc")), NOW, false),
            Decision::Reprove(_)
        ));
    }

    /// Every other way a carry could be wrong re-proves instead.
    #[test]
    fn anything_short_of_a_matching_current_proof_is_reproven() {
        let g = gate("reject");
        let m = "reject.neutralise-axis";
        let d = digest("abc");
        let mut not_declared = proof(m, Some("abc"), NOW);
        not_declared["outcome"] = serde_json::json!("NOT-as-declared");
        let cases: Vec<(&str, serde_json::Value, Option<&Digest>, bool)> = vec![
            ("--all", proof(m, Some("abc"), NOW), Some(&d), true),
            ("legacy record", proof(m, None, NOW), Some(&d), false),
            (
                "uncomputable digest",
                proof(m, Some("abc"), NOW),
                None,
                false,
            ),
            (
                "out of window",
                proof(m, Some("abc"), NOW - (PROOF_WINDOW_DAYS + 1) * 86_400),
                Some(&d),
                false,
            ),
            (
                "retired mutation",
                proof("reject.gone", Some("abc"), NOW),
                Some(&d),
                false,
            ),
            ("not as declared", not_declared, Some(&d), false),
        ];
        for (why, e, dg, all) in cases {
            assert!(
                matches!(decide(Some(&e), g, dg, NOW, all), Decision::Reprove(_)),
                "{why}: must re-prove"
            );
        }
    }

    /// The canary is never carried: it is the runner's own self-check, and a
    /// narrowed run still runs it.
    #[test]
    fn the_canary_is_never_carried() {
        let e = proof("canary.no-op", Some("abc"), NOW);
        assert!(matches!(
            decide(Some(&e), gate("canary"), Some(&digest("abc")), NOW, false),
            Decision::Reprove(_)
        ));
        let o = Opts {
            only: vec!["reject".into()],
            ..Default::default()
        };
        assert!(
            falsifier_selection(&o).iter().any(|g| g.name == "canary"),
            "a narrowed run must still run the canary"
        );
    }

    /// A multi-mutation gate is recorded as the CONJUNCTION of its mutations.
    /// Before, the last mutation's record overwrote the first's, so a gate
    /// whose first mutation stayed green could be recorded as proven.
    #[test]
    fn a_gate_is_proven_only_when_every_mutation_is() {
        let root = std::env::temp_dir().join(format!("sky-proof-conj-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mk = |mutation: &'static str, proven: bool| FalsifyReport {
            gate: "spa-diff-fuzz",
            mutation,
            outcome: if proven {
                Falsified::Proven
            } else {
                Falsified::Vacuous
            },
            as_declared: proven,
            detail: String::new(),
            measured: Default::default(),
        };
        let mut digests = std::collections::BTreeMap::new();
        digests.insert("spa-diff-fuzz".to_string(), Ok(digest("abc")));

        let first_vacuous = [
            mk("spa-diff-fuzz.drop-msgarg-rename", false),
            mk("spa-diff-fuzz.drop-read-field", true),
        ];
        Proofs::record(&root, &first_vacuous, &digests).unwrap();
        let after = Proofs::load(&root);
        let e = &after.entries["spa-diff-fuzz"];
        assert_eq!(e["outcome"], "NOT-as-declared");
        assert_eq!(e["mutation"], "spa-diff-fuzz.drop-msgarg-rename");
        assert!(!after.fresh("spa-diff-fuzz", Some(&digest("abc"))));

        // Both proven: as declared, with the digest recorded and honoured.
        let both = [
            mk("spa-diff-fuzz.drop-msgarg-rename", true),
            mk("spa-diff-fuzz.drop-read-field", true),
            mk("spa-diff-fuzz.condition-read-dropped", true),
            mk("spa-diff-fuzz.async-arm-drops-write", true),
            mk("spa-diff-fuzz.async-arm-sends-on-keep", true),
        ];
        Proofs::record(&root, &both, &digests).unwrap();
        let after = Proofs::load(&root);
        assert_eq!(after.entries["spa-diff-fuzz"]["inputs_hash"], "abc");
        assert!(after.fresh("spa-diff-fuzz", Some(&digest("abc"))));
        assert!(
            !after.fresh("spa-diff-fuzz", Some(&digest("abd"))),
            "--require-proofs must not accept a proof whose inputs changed"
        );
        assert!(matches!(
            decide(
                after.entries.get("spa-diff-fuzz"),
                gate("spa-diff-fuzz"),
                Some(&digest("abc")),
                now_unix(),
                false
            ),
            Decision::Carry { .. }
        ));
    }
}

#[cfg(test)]
mod proof_ledger_location_tests {
    use super::{proof_ledger_path, PROOF_LEDGER, PROOF_LEDGER_ENV};
    use std::path::Path;

    /// All three cases in ONE test, deliberately.
    ///
    /// `std::env::set_var` mutates process-wide state, and cargo runs tests in
    /// the same process on multiple threads — as three separate tests these
    /// raced and two failed, which is a flaky gate rather than a broken
    /// behaviour. One sequential test is the honest shape for a process-global.
    #[test]
    fn the_proof_ledger_honours_an_explicit_path_and_nothing_else() {
        // 1. Default: the tracked file. Production behaviour must not change
        //    just because a redirect exists.
        std::env::remove_var(PROOF_LEDGER_ENV);
        assert_eq!(
            proof_ledger_path(Path::new("/repo")),
            Path::new("/repo").join(PROOF_LEDGER),
            "with no override the proof ledger must stay the checked-in file"
        );

        // 2. Redirected. This is what stops `cargo test -p xtask` rewriting a
        //    TRACKED file: `tests/harness_e2e.rs` drives `--verify-falsifiers`
        //    against the real repo, and recording a proof is correct for the
        //    command. Before the redirect, an ordinary test run left
        //    `docs/coverage/falsifier-proofs.json` modified, so `git status`
        //    after testing was never clean — and a dirty tree is how 1928 build
        //    artefacts were swept into a commit earlier in this cycle.
        std::env::set_var(PROOF_LEDGER_ENV, "/tmp/scratch-ledger.json");
        assert_eq!(
            proof_ledger_path(Path::new("/repo")),
            Path::new("/tmp/scratch-ledger.json"),
            "an explicit ledger path must be honoured, or the e2e suite writes \
             to the tracked file again"
        );

        // 3. An empty value is NOT a redirect. Otherwise `SKY_PROOF_LEDGER=` in
        //    a shell profile would silently send proofs to the filesystem root —
        //    the same shape as the `CARGO_TARGET_DIR` pointing at a binary
        //    directory that produced three false diagnoses this cycle.
        std::env::set_var(PROOF_LEDGER_ENV, "");
        assert_eq!(
            proof_ledger_path(Path::new("/repo")),
            Path::new("/repo").join(PROOF_LEDGER),
            "an empty override must fall back, not redirect to nowhere"
        );

        std::env::remove_var(PROOF_LEDGER_ENV);
    }
}

#[cfg(test)]
mod mutation_filter_tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    /// `--mutation` must name a real mutation of a gate `--only` selects, and
    /// only applies to a falsifier run. Each misuse is an error, never a silent
    /// run of every mutation (or of none).
    #[test]
    fn a_mutation_filter_must_name_a_selected_gates_mutation() {
        assert!(Opts::parse(&args(
            "--verify-falsifiers --all --only corpus-1 --mutation corpus-1.wrong-expected-value"
        ))
        .is_ok());
        for bad in [
            "--verify-falsifiers --only corpus-1 --mutation corpus-1.no-such-mutation",
            "--verify-falsifiers --only reject --mutation corpus-1.wrong-expected-value",
            "--verify-falsifiers --mutation corpus-1.wrong-expected-value",
            "--only corpus-1 --mutation corpus-1.wrong-expected-value",
        ] {
            assert!(Opts::parse(&args(bad)).is_err(), "accepted: {bad}");
        }
    }

    /// The two halves of a split proof are the whole proof: each filter picks
    /// exactly its own mutation, their union is every declared mutation, and a
    /// gate the filter does not name runs all of its mutations.
    #[test]
    fn the_halves_of_a_split_proof_cover_every_mutation_once() {
        let corpus = registry::find("corpus-1").expect("corpus-1 is registered");
        let declared: Vec<&str> = corpus.mutations.as_slice().iter().map(|m| m.id).collect();
        assert!(declared.len() >= 2, "corpus-1 declares {declared:?}");
        let mut union: Vec<&str> = Vec::new();
        for id in &declared {
            let ran: Vec<&str> = mutations_to_run(corpus, &[id.to_string()])
                .iter()
                .map(|m| m.id)
                .collect();
            assert_eq!(
                with_mutations(corpus, &[id.to_string()])
                    .mutations
                    .as_slice()
                    .len(),
                1
            );
            assert_eq!(ran, vec![*id]);
            union.extend(ran);
        }
        union.sort();
        let mut want = declared.clone();
        want.sort();
        assert_eq!(union, want);

        let reject = registry::find("reject").expect("reject is registered");
        assert_eq!(
            mutations_to_run(reject, &["corpus-1.wrong-expected-value".into()]).len(),
            reject.mutations.as_slice().len(),
            "a gate the filter does not name runs every mutation"
        );
        assert_eq!(
            mutations_to_run(corpus, &[]).len(),
            declared.len(),
            "no filter runs every mutation"
        );
    }
}
