//! The falsifier runner — "does this gate's assertion actually bite?"
//!
//! A gate that cannot fail is worse than no gate, because it consumes the
//! budget of a real one while certifying nothing. The audit behind this mandate
//! found eleven of them at once. So every gate declares a mutation, and this
//! runner proves the mutation makes it red.
//!
//! The protocol, per gate × mutation:
//!
//! ```text
//!   1. baseline run          → must PASS, else INCONCLUSIVE
//!                              ("both sides failing proves nothing", v2 §4.2)
//!   2. apply the mutation    → exact-once textual replacement, guarded
//!   3. run again             → FAIL ⇒ PROVEN, PASS ⇒ VACUOUS
//!   4. revert                → unconditional, including on panic
//! ```
//!
//! Two properties the BlueDB precedent lacks and that are load-bearing here:
//!
//! * **The mutation probe is timed out.** The precedent runs `cargo build` with
//!   no timeout at all. Here the mutated run is supervised by the same
//!   `killpg`-backed budget as the baseline.
//! * **The revert is guaranteed.** [`Patch`] restores in `Drop`, so a panic
//!   between apply and revert cannot leave a mutated source in the tree.

use super::child::{result_path, run_gate_in_child};
use super::registry::{Expect, Gate, Mutation, MutationKind};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Falsified {
    /// The gate went red under its mutation. The assertion is live.
    Proven,
    /// The gate stayed green under its mutation. For a normal gate this is a
    /// **defect**; for the canary it is the **required** answer.
    Vacuous,
    /// Nothing could be concluded — the baseline was not green, the mutation
    /// could not be applied, or the run could not be supervised.
    ///
    /// Deliberately distinct from both: "I could not tell" must never be
    /// rounded to "proven", and rounding it to "vacuous" would blame the gate
    /// for the harness's own inability to run.
    Inconclusive(String),
}

impl Falsified {
    pub fn label(&self) -> &'static str {
        match self {
            Falsified::Proven => "PROVEN",
            Falsified::Vacuous => "VACUOUS",
            Falsified::Inconclusive(_) => "INCONCLUSIVE",
        }
    }
}

pub struct FalsifyReport {
    pub gate: &'static str,
    pub mutation: &'static str,
    pub outcome: Falsified,
    /// Did the observed outcome match the gate's declared [`Expect`]?
    ///
    /// For every gate but the canary this is `outcome == Proven`. For the
    /// canary it is `outcome == Vacuous` — the one place where a *passing*
    /// gate is the success signal, and where `PROVEN` means the harness itself
    /// is broken.
    pub as_declared: bool,
    pub detail: String,
    /// What the runs measured: the time of each phase, and the evidence the
    /// release's `suite-verdict` reads (the baseline's assertion count, and
    /// how the mutated run went red).
    pub measured: Measured,
}

/// The measured facts of one (gate, mutation) proof.
///
/// The phase times exist so CI can be packed by cost (`docs/perf/ci-gate-costs.json`,
/// `scripts/ci/gate-costs-from-run.py`): a proof is a baseline, a rebuild of
/// `xtask` for a Rust mutation, the mutated run, and a rebuild after the
/// revert. Before they were printed, only the sum was visible, so the share of
/// rebuilds in the proof work could not be measured.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Measured {
    /// Seconds of the baseline run (shared by every mutation of the gate).
    pub baseline_s: f64,
    /// Seconds rebuilding `xtask` before the mutated run (Rust mutations).
    pub rebuild_s: f64,
    /// Seconds of the mutated run.
    pub mutated_s: f64,
    /// Seconds rebuilding after the revert.
    pub revert_rebuild_s: f64,
    /// The baseline's assertion count. A green baseline has exactly the
    /// gate's expected count; `suite-verdict` checks it against the registry.
    pub baseline_assertions: u64,
    /// The mutated run's assertion count, when it produced a result.
    pub mutated_assertions: Option<u64>,
    /// The mutated run was killed at its budget.
    pub mutated_timed_out: bool,
    /// The environment fingerprint (`super::env_fingerprint`) taken just before
    /// the baseline run, and just before the mutated run. A mutated run counts
    /// as red only against the environment its green baseline proved complete:
    /// `suite-verdict` refuses a proof whose two fingerprints differ, so a tool
    /// that went missing between the runs cannot pass for a falsification.
    pub baseline_env: String,
    pub mutated_env: String,
}

/// The stderr line that reports a proof's phase times. One line per
/// (gate, mutation), in a fixed shape `gate-costs-from-run.py` parses.
pub fn phase_line(gate: &str, mutation: &str, m: &Measured) -> String {
    format!(
        "harness: phases {gate} / {mutation}: baseline {:.0}s, rebuild {:.0}s, mutated {:.0}s, \
         revert-rebuild {:.0}s",
        m.baseline_s, m.rebuild_s, m.mutated_s, m.revert_rebuild_s
    )
}

/// The crash-recovery journal.
///
/// `Drop` restores on a panic, but it does **not** run when the process is
/// killed by a signal — and this runner exists to be killed: the harness enforces
/// budgets with `killpg`, CI cancels jobs, and operators interrupt long runs.
/// A run killed between apply and revert leaves a **mutated source file in the
/// working tree**, and the next run then measures the mutation instead of the
/// change under test.
///
/// That is not hypothetical. It happened during Phase 3 (2026-08-10): an
/// interrupted `--verify-falsifiers` left `MathConformanceTest.sky` mutated, and
/// the next two `harness` runs reported a `632/770` conformance count and a
/// spurious `min 3 7 == 3 … expected 4 but got 3` failure. Two runs were spent
/// chasing a compiler regression that did not exist.
///
/// So the original content is journalled to disk **before** the file is touched,
/// and [`restore_orphans`] replays any journal left behind before the next run
/// starts. The journal is removed on a clean revert, so its mere presence is the
/// signal that a previous run died mid-mutation.
const JOURNAL_DIR: &str = ".skycache/harness/mutation-journal";

/// Replay any mutation journal left by a previous run that died between apply
/// and revert. Returns the files restored, so the caller can say so out loud
/// rather than silently repairing.
pub fn restore_orphans(root: &Path) -> Vec<String> {
    let dir = root.join(JOURNAL_DIR);
    let mut restored = Vec::new();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return restored;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for entry in entries {
        if entry.extension().and_then(|e| e.to_str()) != Some("journal") {
            continue;
        }
        // The run that wrote a journal holds an exclusive lock on its target's
        // lock file (and on the journal itself) for as long as its mutation is
        // applied; the kernel drops the locks when that process dies, however
        // it dies. So a journal whose target lock we can take is an orphan, and
        // one we cannot is a LIVE run's, which reverts the file itself.
        //
        // Replaying a live journal is the bug this lock closes: a second
        // `xtask harness` started beside `--verify-falsifiers` wrote the
        // original back under the live run's feet. The mutated run then
        // measured the restored source (a false VACUOUS), and the replay
        // stamped the file "now", so the mutated Rust source
        // (`spa_partition.rs`, spa-diff-fuzz's mutation) looked newer than
        // `sky-out/sky` and every later `require_fresh_compiler` gate refused
        // a verdict.
        //
        // The target lock is a separate file that is never renamed or removed:
        // a lock on the journal alone left a window where a new run renamed
        // its journal over the one a replay held, and the replay then removed
        // the new run's journal (v0.29.2 Judge finding).
        let _target_lock = match lock_target(&entry) {
            Ok(l) => l,
            Err(LockBusy) => {
                eprintln!(
                    "xtask harness: WARNING — a falsifier run in progress in this tree \
                     holds {}; its mutation is applied, so this run may measure it. \
                     Run gates after it finishes.",
                    entry.display()
                );
                continue;
            }
        };
        if let Some(rel) = replay_journal(root, &entry) {
            restored.push(rel);
        }
    }
    restored
}

/// The target lock file is held by a live run.
struct LockBusy;

/// Take the exclusive lock of a journal's target (`<journal>.lock`, created on
/// first use, never removed). A filesystem with no locks gives a handle with no
/// lock, as before locks existed.
fn lock_target(journal: &Path) -> Result<Option<std::fs::File>, LockBusy> {
    let Ok(f) = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(journal.with_extension("lock"))
    else {
        return Ok(None);
    };
    // A lock that is busy for a moment is not a live run: a process that
    // forks (any test or gate that spawns a command) shares this process's
    // open lock files until its child execs, so a lock this process has just
    // released can still read as held for a few milliseconds (rust-ci run
    // 52345883556, `a_new_run_replays_an_orphan_on_its_target_before_mutating`).
    // A live run holds its lock for its whole mutation, far longer than this.
    let deadline = std::time::Instant::now() + LOCK_SETTLE;
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(Some(f)),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(std::fs::TryLockError::WouldBlock) => return Err(LockBusy),
            Err(std::fs::TryLockError::Error(_)) => return Ok(Some(f)),
        }
    }
}

/// How long [`lock_target`] waits for a busy target lock to come free before
/// it reports a live run.
const LOCK_SETTLE: std::time::Duration = std::time::Duration::from_secs(2);

/// Replay one orphan journal (the caller holds its target lock): write the
/// original back, put a non-Rust input's mtime back, remove the journal.
/// Returns the restored path. A journal still locked by a pre-v0.29.2 run (it
/// locked the journal only) is left alone.
fn replay_journal(root: &Path, entry: &Path) -> Option<String> {
    let mut f = std::fs::OpenOptions::new().read(true).open(entry).ok()?;
    match f.try_lock() {
        Ok(()) | Err(std::fs::TryLockError::Error(_)) => {}
        Err(std::fs::TryLockError::WouldBlock) => return None,
    }
    let mut blob = String::new();
    std::io::Read::read_to_string(&mut f, &mut blob).ok()?;
    // Format: a header line, a newline, then the original bytes. The header
    // is the relative path, optionally followed by a tab and `mtime_ns=`
    // (a journal written before v0.29.2 has the bare path only, and is
    // replayed as before).
    let Some((header, original)) = blob.split_once('\n') else {
        let _ = std::fs::remove_file(entry);
        return None;
    };
    let head = JournalHeader::parse(header);
    let target = root.join(head.rel);
    let mut out = None;
    if std::fs::write(&target, original).is_ok() {
        // Put the freshness clock back for a non-Rust input, whose content
        // is restored byte for byte (an embed root is also checked by its
        // baked fingerprint). A Rust source keeps "now" on purpose: the
        // dead run may have compiled the mutation into `xtask` or a
        // `rust/target` `sky`, and only a source newer than those
        // artefacts makes cargo rebuild them. The cost is a loud
        // `require_fresh_compiler` asking for `scripts/build.sh`, never a
        // stale binary passing.
        if !head.rel.ends_with(".rs") {
            if let Some(mt) = head.mtime {
                set_mtime(&target, mt);
            }
        }
        out = Some(head.rel.to_string());
    }
    let _ = std::fs::remove_file(entry);
    out
}

/// The first line of a mutation journal.
#[derive(Debug, PartialEq)]
struct JournalHeader<'a> {
    rel: &'a str,
    /// The target's mtime before the mutation.
    mtime: Option<std::time::SystemTime>,
}

impl<'a> JournalHeader<'a> {
    fn render(rel: &str, mtime: Option<std::time::SystemTime>) -> String {
        match mtime
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
        {
            Some(ns) => format!("{rel}\tmtime_ns={ns}"),
            None => rel.to_string(),
        }
    }

    fn parse(line: &'a str) -> JournalHeader<'a> {
        let mut parts = line.split('\t');
        let rel = parts.next().unwrap_or("");
        let mtime = parts
            .find_map(|p| p.strip_prefix("mtime_ns="))
            .and_then(|v| v.parse::<u64>().ok())
            .map(|ns| std::time::UNIX_EPOCH + Duration::from_nanos(ns));
        JournalHeader { rel, mtime }
    }
}

/// Write a mutation journal and return it LOCKED. It is written under a
/// temporary name, locked, filled, and only then renamed into place, so
/// [`restore_orphans`] never sees a `.journal` that is not yet locked or not
/// yet complete. The rename keeps the open handle and its lock.
fn write_locked_journal(jpath: &Path, contents: &str) -> std::io::Result<std::fs::File> {
    use std::io::Write;
    let tmp = jpath.with_extension("journal-tmp");
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&tmp)?;
    match f.try_lock() {
        Ok(()) | Err(std::fs::TryLockError::Error(_)) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            return Err(std::io::Error::other(
                "another falsifier run holds this mutation target's journal",
            ))
        }
    }
    f.write_all(contents.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, jpath)?;
    Ok(f)
}

/// A textual mutation applied to the working tree, reverted on drop **and**
/// journalled to disk so a signal-kill cannot leave it applied.
#[derive(Debug)]
struct Patch {
    path: PathBuf,
    original: String,
    /// The mutation target's mtime *before* we touched it. The revert restores
    /// byte-identical content, so the file is genuinely unchanged — and its
    /// freshness timestamp must be too. Without this, `fs::write` in `revert`
    /// stamps the file with "now", and a mutation on an embed-root source
    /// (`runtime-go/`, `sky-stdlib/`) makes `sky-out/sky` look STALE to a
    /// *sibling* gate that runs later and carries a fresh-compiler guard
    /// (`sky-suites`). That surfaced as a spurious INCONCLUSIVE — the harness
    /// perturbing its own downstream verdict.
    original_mtime: Option<std::time::SystemTime>,
    applied: bool,
    journal: Option<PathBuf>,
    /// The open, exclusively locked journal. Held for as long as the mutation
    /// is applied: it is how [`restore_orphans`] in another process tells this
    /// live run's journal from a dead run's (see [`write_locked_journal`]).
    journal_lock: Option<std::fs::File>,
    /// The exclusive lock of the target's `.lock` file, held from before the
    /// journal is written until after it is removed (see [`lock_target`]).
    target_lock: Option<std::fs::File>,
}

impl Patch {
    /// Apply an exact-once replacement.
    ///
    /// Refuses when the pattern is absent (the mutation has rotted — this is
    /// how "7 of 48 verified" happens) or occurs more than once (the mutation
    /// is ambiguous and might perturb something other than the axis under
    /// test).
    fn apply(root: &Path, rel: &str, from: &str, to: &str) -> Result<Patch, String> {
        let path = root.join(rel);
        // Lock the target BEFORE reading it. A live run holds the lock (refuse:
        // two falsifier runs never mutate one file). An orphan journal left by
        // a dead run is replayed first, under the lock, so this run journals the
        // true original and never the dead run's mutation, and no replay in
        // another process can remove the journal written below.
        let jdir = root.join(JOURNAL_DIR);
        let _ = std::fs::create_dir_all(&jdir);
        let jpath = jdir.join(format!("{}.journal", rel.replace(['/', '\\'], "_")));
        let target_lock = match lock_target(&jpath) {
            Ok(l) => l,
            Err(LockBusy) => {
                return Err(format!(
                    "another falsifier run holds mutation target {rel}; refusing to mutate it"
                ))
            }
        };
        if jpath.exists() {
            if let Some(r) = replay_journal(root, &jpath) {
                eprintln!("xtask harness: restored {r} from a dead run's mutation journal");
            }
        }
        let original = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read mutation target {rel}: {e}"))?;
        // Captured before the write so the revert can put the freshness clock
        // back exactly where it was — see the field docstring.
        let original_mtime = std::fs::metadata(&path)
            .ok()
            .and_then(|m| m.modified().ok());
        let hits = original.matches(from).count();
        if hits != 1 {
            return Err(format!(
                "mutation pattern {from:?} occurs {hits}x in {rel} (must be exactly 1)"
            ));
        }
        let mutated = original.replacen(from, to, 1);

        // Journal BEFORE touching the file — a crash between the write and the
        // journal would be exactly the hole this closes.
        let header = JournalHeader::render(rel, original_mtime);
        let (journal, journal_lock) =
            match write_locked_journal(&jpath, &format!("{header}\n{original}")) {
                Ok(lock) => (Some(jpath), Some(lock)),
                // A journal we cannot write is a refusal, not a warning: proceeding
                // would reintroduce the "killed run poisons the tree" class.
                Err(e) => {
                    return Err(format!(
                        "cannot journal mutation target {rel} ({e}); refusing to mutate \
                     a tree we could not guarantee restoring"
                    ))
                }
            };

        if let Err(e) = std::fs::write(&path, &mutated) {
            if let Some(j) = &journal {
                let _ = std::fs::remove_file(j);
            }
            return Err(format!("cannot write mutation to {rel}: {e}"));
        }
        Ok(Patch {
            path,
            original,
            original_mtime,
            applied: true,
            journal,
            journal_lock,
            target_lock,
        })
    }

    fn revert(&mut self) {
        if self.applied {
            let _ = std::fs::write(&self.path, &self.original);
            // Content is byte-identical to before the mutation, so the file is
            // genuinely unchanged — put its mtime back too, or a sibling gate's
            // fresh-compiler guard reads this self-inflicted "now" stamp as a
            // stale `sky-out/sky` and refuses a verdict (the sky-suites
            // INCONCLUSIVE). Best-effort: a failure here only reintroduces the
            // benign timestamp bump, never corrupts content.
            if let Some(mt) = self.original_mtime {
                if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&self.path) {
                    let _ = f.set_modified(mt);
                }
            }
            self.applied = false;
            // Restoring the SOURCE is not enough. The mutated run may have
            // emitted Go and built a binary FROM the mutation, and those
            // artifacts outlive the source restore — leaving an example whose
            // `sky-out/` disagrees with its own `.sky` file.
            //
            // This is the same defect the journal above exists to prevent, one
            // layer down, and it cost a release: `01-hello-world` printed
            // "Goodbye from Sky!" from a stale `sky-out/main.go` while its
            // source read "Hello from Sky!" and git reported the tree clean.
            // `preflight-tag.sh` failed the build-run gate on an oracle
            // divergence that did not exist. The dangerous version of this is
            // the mirror image: a stale artefact that happens to match, letting
            // a gate PASS over a compiler that never produced it.
            discard_build_artifacts(&self.path);
        }
        // Only after the content is back: the journal's presence means "a
        // mutation may still be applied", so it must outlive the restore.
        if let Some(j) = self.journal.take() {
            let _ = std::fs::remove_file(j);
        }
        // The locks go last: until the journal is gone, they mark this run live.
        self.journal_lock = None;
        self.target_lock = None;
    }
}

/// Delete the build output of the project a mutated file belongs to, so the
/// next gate re-emits from the restored source instead of reading what the
/// mutation produced.
///
/// Walks up from the mutated file to the nearest directory holding a
/// `sky.toml`, and removes that project's generated trees. Deleting them is
/// safe by construction: both are build artefacts, both are gitignored, and the
/// gates that need them rebuild them. Doing nothing is what is unsafe.
fn discard_build_artifacts(mutated: &Path) {
    let mut dir = mutated.parent();
    while let Some(d) = dir {
        if d.join("sky.toml").is_file() {
            for generated in ["sky-out", ".skycache"] {
                let p = d.join(generated);
                if p.exists() {
                    let _ = std::fs::remove_dir_all(&p);
                }
            }
            return;
        }
        dir = d.parent();
    }
}

impl Drop for Patch {
    fn drop(&mut self) {
        // Unconditional. A panic between apply and revert must not leave a
        // mutated source behind for the next gate — or for the developer.
        self.revert();
    }
}

pub struct FalsifyOpts {
    pub exe: PathBuf,
    pub repo_root: PathBuf,
    pub scratch: PathBuf,
}

/// Verify one gate's declared mutations.
pub fn verify_gate(
    gate: &'static Gate,
    opts: &FalsifyOpts,
    generation: &mut u64,
) -> Vec<FalsifyReport> {
    let budget = Duration::from_secs(gate.budget_s);
    let mut out = Vec::new();

    // ---- step 1: the baseline must be green -------------------------------
    //
    // "Both sides failing identically proves nothing" (v2 §4.2) generalises: a
    // gate that is already red tells us nothing about whether the MUTATION made
    // it red. Refusing here is what stops a broken tree from manufacturing a
    // wall of false PROVENs.
    // The tree's binaries must be clean before the baseline runs.
    settle_pending_rebuild();
    *generation += 1;
    let base_gen = *generation;
    let baseline_env = super::env_fingerprint(&opts.repo_root);
    let base = run_gate_in_child(
        &opts.exe,
        &opts.repo_root,
        gate.name,
        base_gen,
        budget,
        &result_path(&opts.scratch, gate.name, base_gen),
    );
    let base_green = baseline_green(gate, &base);
    let base_measured = Measured {
        baseline_s: base.elapsed.as_secs_f64(),
        baseline_assertions: base.result.as_ref().map(|r| r.assertions).unwrap_or(0),
        baseline_env,
        ..Measured::default()
    };

    if !base_green {
        let why = if base.timed_out {
            format!("baseline exceeded its {}s budget", gate.budget_s)
        } else {
            match &base.result {
                Some(r) => format!("baseline is red: {}", r.detail),
                None => "baseline produced no result".to_string(),
            }
        };
        for m in gate.mutations.as_slice() {
            out.push(FalsifyReport {
                gate: gate.name,
                mutation: m.id,
                outcome: Falsified::Inconclusive(why.clone()),
                as_declared: false,
                detail: why.clone(),
                measured: base_measured.clone(),
            });
        }
        return out;
    }

    // ---- steps 2-4: one mutation at a time --------------------------------
    for m in gate.mutations.as_slice() {
        *generation += 1;
        let mut r = verify_one(gate, m, opts, *generation, budget);
        r.measured.baseline_s = base_measured.baseline_s;
        r.measured.baseline_assertions = base_measured.baseline_assertions;
        r.measured.baseline_env = base_measured.baseline_env.clone();
        eprintln!("{}", phase_line(gate.name, m.id, &r.measured));
        out.push(r);
    }
    out
}

fn verify_one(
    gate: &'static Gate,
    m: &'static Mutation,
    opts: &FalsifyOpts,
    generation: u64,
    budget: Duration,
) -> FalsifyReport {
    // The rebuild after the previous mutation's revert runs first: this
    // mutated run must hold only its own mutation.
    let settled = settle_pending_rebuild();
    // Artefacts written after this instant may hold the mutation.
    let mutation_started = std::time::SystemTime::now();
    // The patch guard lives for exactly the mutated run.
    let _patch = match m.kind {
        MutationKind::ReplaceOnce { path, from, to } => {
            match Patch::apply(&opts.repo_root, path, from, to) {
                Ok(p) => Some(p),
                Err(e) => {
                    return FalsifyReport {
                        gate: gate.name,
                        mutation: m.id,
                        outcome: Falsified::Inconclusive(e.clone()),
                        as_declared: false,
                        detail: e,
                        measured: Measured::default(),
                    };
                }
            }
        }
        // The canary. Nothing is written; the tree is byte-identical.
        MutationKind::NoOp => None,
    };

    // A mutation to RUST SOURCE does nothing until the binary is rebuilt — the
    // child re-execs `opts.exe`, which is the pre-mutation image. Without this
    // step such a mutation is a silent no-op and the gate reports VACUOUS,
    // indistinguishable from a gate whose assertion is genuinely dead.
    //
    // Every gate registered before 2026-08-10 happened to mutate a DATA file
    // (a corpus `.sky`, an example, a test suite), so the hole never showed. The
    // Layer-1 corpus gates are driven by generator logic in Rust, so it shows
    // immediately. v2 §7.5 already costs falsification at "~13-24 s cold build
    // per mutation" — it assumed this rebuild; the harness had not implemented
    // it.
    // The settled rebuild of the previous revert counts as this run's rebuild.
    let mut measured = Measured {
        rebuild_s: settled,
        ..Measured::default()
    };
    if let MutationKind::ReplaceOnce { path, .. } = m.kind {
        if path.ends_with(".rs") {
            let t = std::time::Instant::now();
            let built = rebuild_xtask(&opts.repo_root, &opts.exe, budget);
            measured.rebuild_s += t.elapsed().as_secs_f64();
            if let Err(e) = built {
                return FalsifyReport {
                    gate: gate.name,
                    mutation: m.id,
                    outcome: Falsified::Inconclusive(e.clone()),
                    as_declared: false,
                    detail: e,
                    measured,
                };
            }
        }
    }

    measured.mutated_env = super::env_fingerprint(&opts.repo_root);
    // `mutated: true`: the body may stop at its first failed assertion
    // (`harness::mutated_run`). The canary's no-op run is a mutated run too,
    // and it must stay green, which a stop-at-first-failure body still does.
    let run = super::child::run_gate_in_child_as(
        &opts.exe,
        &opts.repo_root,
        gate.name,
        generation,
        budget,
        &result_path(&opts.scratch, gate.name, generation),
        true,
    );

    // A mutated run that times out IS red — the mutation broke it badly enough
    // to hang. That is a genuine falsification, and it is bounded, unlike the
    // precedent's untimed mutation probe.
    // NEGATIVE CONTROL, run 2026-08-09: hard-coding `went_red = true` here —
    // a runner whose every answer is "it went red" — makes the canary report
    // PROVEN, and the canary is the ONLY gate that notices, failing the whole
    // falsifier run. Every other gate's PROVEN looks identical either way.
    let went_red = mutated_went_red(gate, &run);
    measured.mutated_s = run.elapsed.as_secs_f64();
    measured.mutated_assertions = run.result.as_ref().map(|r| r.assertions);
    measured.mutated_timed_out = run.timed_out;

    let outcome = if went_red {
        Falsified::Proven
    } else {
        Falsified::Vacuous
    };

    let as_declared = match gate.expect {
        Expect::Falsifiable => outcome == Falsified::Proven,
        Expect::Vacuous => outcome == Falsified::Vacuous,
    };

    let detail = match (&outcome, gate.expect) {
        (Falsified::Proven, Expect::Falsifiable) => run
            .result
            .as_ref()
            .map(|r| format!("went red as declared: {}", r.detail))
            .unwrap_or_else(|| "went red (no result — timed out or crashed)".into()),
        (Falsified::Vacuous, Expect::Vacuous) => {
            "stayed green under a no-op patch, as a correct runner must".into()
        }
        (Falsified::Vacuous, Expect::Falsifiable) => {
            "STAYED GREEN under its mutation — this gate asserts nothing about the axis \
             it claims to cover"
                .into()
        }
        (Falsified::Proven, Expect::Vacuous) => {
            "CANARY WENT RED under a NO-OP patch — the harness is broken: it is reporting \
             falsification for a change that was never made (patch applied in the wrong \
             tree, or the verdict is not being read from this run)"
                .into()
        }
        (Falsified::Inconclusive(w), _) => w.clone(),
    };

    // Restore the tree NOW, then rebuild, so the next gate does not run a
    // binary built from mutated source. Reverting the FILE is not enough once a
    // mutation can reach the compiled image: the artefact outlives the patch.
    let rust_source = matches!(
        m.kind,
        MutationKind::ReplaceOnce { path, .. } if path.ends_with(".rs")
    );
    // A mutation of any compiler input (a Go runtime file, a stdlib module)
    // reaches a `sky` that the gate built under it: config-matrix builds the
    // release `sky` from the tree it judges. The revert puts the input's old
    // mtime back, so that binary looked fresh and the NEXT gate measured the
    // mutated compiler: config-matrix's own baseline came back red on a clean
    // tree (`live.port` builder "ignored", the inverted-provenance mutation).
    let built_under_mutation =
        !post_revert_targets(&opts.repo_root, &opts.exe, mutation_started).is_empty();
    let rebuilt_source = rust_source || built_under_mutation;
    // Capture the reverted file + its ORIGINAL mtime before the patch drops. The
    // revert restores byte-identical content AND puts the old mtime back (so a
    // sibling gate's fresh-compiler guard is unperturbed — see Patch::revert). But
    // that SAME restoration defeats the rebuild below: `cargo` compares mtimes, so
    // a source stamped OLDER than the artefacts the mutated run just built is read
    // as up-to-date and NOT recompiled — leaving `xtask` (and its `project` dep)
    // holding the MUTATION. That is a self-inflicted stale binary: a later gate
    // then FALSE-REDs on a compiler it did not build. Bump the reverted source to
    // "now" so cargo genuinely rebuilds from the clean content, then put the old
    // mtime back so the sibling fresh-compiler protection still holds.
    let restore_target: Option<(PathBuf, Option<std::time::SystemTime>)> = if rebuilt_source {
        _patch.as_ref().map(|p| (p.path.clone(), p.original_mtime))
    } else {
        None
    };
    drop(_patch);
    if rebuilt_source {
        if let Some((p, _)) = &restore_target {
            set_mtime(p, std::time::SystemTime::now());
        }
        // The rebuild runs before the NEXT child run of this process (a
        // baseline or a mutated run), not here: when nothing runs after this
        // mutation, a job that ends with it pays no rebuild. The reverted
        // source keeps its new mtime until then, so any cargo build in between
        // recompiles it from the clean content. See [`settle_pending_rebuild`].
        *PENDING.lock().expect("pending rebuild") = Some(PendingRebuild {
            root: opts.repo_root.clone(),
            exe: opts.exe.clone(),
            rust_source,
            since: mutation_started,
            restore_target,
            budget: rebuild_budget(budget),
            mutation: m.id,
        });
        measured.revert_rebuild_s = settle_unless_deferred();
    }

    FalsifyReport {
        gate: gate.name,
        mutation: m.id,
        outcome,
        as_declared,
        detail,
        measured,
    }
}

/// A post-revert rebuild not yet run: what [`settle_pending_rebuild`] needs.
struct PendingRebuild {
    root: PathBuf,
    exe: PathBuf,
    rust_source: bool,
    since: std::time::SystemTime,
    restore_target: Option<(PathBuf, Option<std::time::SystemTime>)>,
    budget: Duration,
    mutation: &'static str,
}

/// The rebuild owed after the last revert, if any. One process proves its
/// gates one after another, so one slot is enough.
static PENDING: std::sync::Mutex<Option<PendingRebuild>> = std::sync::Mutex::new(None);

/// Whether the rebuild after the LAST revert of this process may be left
/// undone (`harness --verify-falsifiers --no-final-rebuild`). Set only by a CI
/// job whose later steps run no binary of the tree (they upload the ledger).
static DEFER_FINAL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Let the rebuild after the last revert be skipped (`--no-final-rebuild`).
pub fn defer_final_rebuild(on: bool) {
    DEFER_FINAL.store(on, std::sync::atomic::Ordering::SeqCst);
}

/// Run the owed rebuild now, unless the final one may be deferred, in which
/// case the next child run settles it (or nothing does, at the end). Returns
/// the seconds spent here.
fn settle_unless_deferred() -> f64 {
    if DEFER_FINAL.load(std::sync::atomic::Ordering::SeqCst) {
        0.0
    } else {
        settle_pending_rebuild()
    }
}

/// Run the rebuild owed after the last revert, if one is owed, BEFORE any
/// further child run: a later baseline must measure the clean tree, and a
/// later mutated run must hold only its own mutation (a gate whose body runs
/// a binary another gate built under a mutation, without a cargo build of its
/// own, would otherwise go red for that other mutation). Returns the seconds
/// it took.
pub fn settle_pending_rebuild() -> f64 {
    let Some(p) = PENDING.lock().expect("pending rebuild").take() else {
        return 0.0;
    };
    let t = std::time::Instant::now();
    let rebuilt = rebuild_after_revert(&p.root, &p.exe, p.rust_source, p.since, p.budget);
    if let Err(e) = &rebuilt {
        eprintln!(
            "harness: WARNING — could not rebuild after reverting {}: {e}\n\
             The binary may still contain the mutation. The reverted source keeps \
             a new mtime, so the next cargo build recompiles it. Rebuild before \
             trusting any later result.",
            p.mutation
        );
    }
    // Put the freshness clock back where the revert left it, but only when
    // cargo has recompiled from the clean source. After a failed rebuild the
    // artefacts can hold the mutation: a mutated run that went over its
    // budget leaves a mutated rlib, and the old mtime makes cargo read that
    // rlib as fresh. A later plain `cargo run -p xtask -- kernel-members`
    // then measured the mutation on a clean tree ("ADD (real, missing):
    // sortWith"). The new mtime makes every later build recompile.
    if let Some((path, original)) = &p.restore_target {
        if let Some(mt) = mtime_after_rebuild(rebuilt.is_ok(), *original) {
            set_mtime(path, mt);
        }
    }
    let secs = t.elapsed().as_secs_f64();
    if secs >= 1.0 {
        eprintln!(
            "harness: rebuilt after reverting {} ({:.0}s)",
            p.mutation, secs
        );
    }
    secs
}

/// The shortest budget a post-revert rebuild gets. The rebuild is not the
/// gate: it restores the tree's binaries, so it may not inherit a gate budget
/// that a mutated build has already run over on a loaded machine.
const REBUILD_FLOOR: Duration = Duration::from_secs(30 * 60);

/// The budget of the rebuild after a revert: the gate's budget, but never less
/// than [`REBUILD_FLOOR`].
fn rebuild_budget(gate_budget: Duration) -> Duration {
    gate_budget.max(REBUILD_FLOOR)
}

/// The mtime to put back on the reverted source after the rebuild. `Some`
/// (the original) only when the rebuild succeeded. After a failed rebuild the
/// source keeps its new mtime, so a later cargo build does not read a mutated
/// artefact as fresh.
fn mtime_after_rebuild(
    rebuild_ok: bool,
    original: Option<std::time::SystemTime>,
) -> Option<std::time::SystemTime> {
    if rebuild_ok {
        original
    } else {
        None
    }
}

/// Best-effort set of a file's modified time. Used around the post-revert
/// rebuild to force cargo to recompile from the restored source (mtime bumped to
/// now) and then to put the freshness stamp back where the revert left it.
fn set_mtime(path: &Path, mt: std::time::SystemTime) {
    if let Ok(f) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = f.set_modified(mt);
    }
}

/// The cargo target directory that `exe` was built into: the parent of its
/// `release/` directory. `None` when `exe` does not sit in a `release/`
/// directory, so no `cargo build --release` can be pointed at it.
fn cargo_target_dir_of(exe: &Path) -> Option<PathBuf> {
    let release = exe.parent()?;
    if release.file_name()? != "release" {
        return None;
    }
    release.parent().map(Path::to_path_buf)
}

/// Rebuild the `xtask` binary in place, bounded.
///
/// Used when a mutation edits Rust source: the child re-execs the binary at
/// `exe`, so the mutation only exists once it has been compiled into that
/// path.
fn rebuild_xtask(root: &Path, exe: &Path, budget: Duration) -> Result<(), String> {
    cargo_build_into(
        root,
        exe,
        &["build", "--release", "-p", "xtask"],
        build_budget(budget),
    )
}

/// The bound on a rebuild around a mutated run. A rebuild compiles `xtask` or
/// `sky`; its cost is the compile, not the gate, so a gate whose own run is
/// short gets the same room to rebuild as any other: at least
/// [`REBUILD_MIN_S`], or the gate's budget when that is longer. The gate's
/// own runs (baseline and mutated) keep exactly the gate's budget.
/// kernel-members (budget 120 s) went INCONCLUSIVE in release run
/// 52162795310 because its 111 s rebuild of a previous run took 120 s there.
fn build_budget(gate_budget: Duration) -> Duration {
    gate_budget.max(Duration::from_secs(REBUILD_MIN_S))
}

/// See [`build_budget`]: a cold release build of `xtask` takes about 6 min on
/// a runner, so 20 min is far above any rebuild and still bounded.
const REBUILD_MIN_S: u64 = 1200;

/// The artefacts besides `xtask` that a gate builds for itself and may have
/// built UNDER a mutation, as `cargo` argument lists, in `target_dir`. The
/// `lsp` gate builds a debug `sky` (`cargo build -p sky`) from the tree it is
/// judging. After the revert the source carries its OLD mtime again, so that
/// build looks up to date and the next `lsp` run drives the MUTATED server:
/// observed as a false red of exactly the two hover cases the
/// `lsp.hover-echoes-the-token` mutation breaks, on a clean tree. Only an
/// artefact written since `since` (the mutated run started) is rebuilt, so a
/// mutation whose gate never built it pays nothing.
fn post_revert_rebuilds(
    target_dir: &Path,
    since: std::time::SystemTime,
) -> Vec<&'static [&'static str]> {
    let mut out: Vec<&'static [&'static str]> = Vec::new();
    let exe = if cfg!(windows) { "sky.exe" } else { "sky" };
    let built_since = |profile: &str| {
        std::fs::metadata(target_dir.join(profile).join(exe))
            .and_then(|m| m.modified())
            .is_ok_and(|t| t >= since)
    };
    if built_since("debug") {
        out.push(&["build", "-p", "sky"]);
    }
    // config-matrix builds the release `sky` it measures.
    if built_since("release") {
        out.push(&["build", "--release", "-p", "sky"]);
    }
    out
}

/// Rebuild what a reverted Rust-source mutation may have compiled into: the
/// running `xtask`, then every [`post_revert_targets`] artefact.
fn rebuild_after_revert(
    root: &Path,
    exe: &Path,
    rust_source: bool,
    since: std::time::SystemTime,
    budget: Duration,
) -> Result<(), String> {
    if rust_source {
        rebuild_xtask(root, exe, budget)?;
    }
    for (target_dir, args) in post_revert_targets(root, exe, since) {
        cargo_build_in(root, &target_dir, args, build_budget(budget))?;
    }
    Ok(())
}

/// Every `sky` a gate may have built under the mutation, as (target directory,
/// cargo arguments that rebuild it there). Gates build into two directories:
/// the one the running `xtask` lives in (`lsp` and `config-matrix` inherit its
/// `CARGO_TARGET_DIR`), and the in-tree `rust/target`, because the gates that
/// run `cargo test -p sky` (`cli-verbs`, `build-new-dir-compiles-nothing`,
/// `build-growth-linear`, `ai-device-partition`, `ai-device-ios-sim`) unset
/// `CARGO_TARGET_DIR` on purpose. When `xtask`
/// was built elsewhere, only the first used to be checked: the in-tree debug
/// `sky` kept the mutation (its source got its old mtime back, so cargo read
/// it as fresh), and the next run of the gate measured the mutated compiler.
/// Observed: `build-new-dir-compiles-nothing` red on a clean tree after
/// `--verify-falsifiers`, its copy recompiling every package as the
/// no-trimpath mutation does. Also observed: `ai-device-ios-sim` red on a
/// clean tree after `ai-device-partition`'s mutation (it drops `AiDevice` from
/// `CLIENT_EFFECT_KERNELS`) was compiled into the in-tree `project` crate.
fn post_revert_targets(
    root: &Path,
    exe: &Path,
    since: std::time::SystemTime,
) -> Vec<(PathBuf, &'static [&'static str])> {
    let mut dirs: Vec<PathBuf> = cargo_target_dir_of(exe).into_iter().collect();
    let in_tree = root.join("rust").join("target");
    let same = |a: &Path, b: &Path| match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    };
    if !dirs.iter().any(|d| same(d, &in_tree)) {
        dirs.push(in_tree);
    }
    dirs.into_iter()
        .flat_map(|d| {
            post_revert_rebuilds(&d, since)
                .into_iter()
                .map(move |args| (d.clone(), args))
        })
        .collect()
}

/// Run `cargo <args>` into the target directory `exe` lives in, bounded.
fn cargo_build_into(
    root: &Path,
    exe: &Path,
    args: &[&str],
    budget: Duration,
) -> Result<(), String> {
    // Build into the target directory `exe` lives in, whatever it is called.
    // Neither an inherited CARGO_TARGET_DIR nor the default `rust/target` is
    // right in general: a harness started from `rust/isolated-target` that
    // rebuilt into `rust/target` re-ran its own pre-mutation image, and the
    // gate came back VACUOUS although its assertion is live. When the
    // directory cannot be derived, say so: the mutation cannot reach the binary.
    let Some(target_dir) = cargo_target_dir_of(exe) else {
        return Err(format!(
            "cannot rebuild the running xtask at {}: it is not in a cargo `release` \
             directory, so a Rust-source mutation cannot be compiled into it",
            exe.display()
        ));
    };
    cargo_build_in(root, &target_dir, args, budget)
}

/// Run `cargo <args>` into `target_dir`, bounded.
fn cargo_build_in(
    root: &Path,
    target_dir: &Path,
    args: &[&str],
    budget: Duration,
) -> Result<(), String> {
    use std::process::{Command, Stdio};

    let mut cmd = Command::new("cargo");
    cmd.args(args)
        .current_dir(root.join("rust"))
        .env("CARGO_TARGET_DIR", target_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cargo spawn failed: {e}"))?;
    let deadline = std::time::Instant::now() + budget;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                if st.success() {
                    return Ok(());
                }
                let mut err = String::new();
                if let Some(mut s) = child.stderr.take() {
                    use std::io::Read;
                    let _ = s.read_to_string(&mut err);
                }
                let tail: Vec<&str> = err.lines().rev().take(8).collect();
                return Err(format!(
                    "cargo build failed under the mutation: {}",
                    tail.into_iter().rev().collect::<Vec<_>>().join(" | ")
                ));
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("cargo build exceeded the gate's budget".into());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(format!("cargo wait failed: {e}")),
        }
    }
}

/// Is the baseline green, by the SAME verdict a suite run gives the gate
/// (`super::classify`)?
///
/// This used to read only `passed && assertions > 0`, and ignored the exact
/// assertion count a suite run enforces. A gate that the suite reports as
/// `FAIL 157/155: expected EXACTLY 155 assertions` was therefore a green
/// baseline here, and its falsifier was recorded PROVEN on a red tree
/// (`shared-world`, v0.27.18). A falsifier proof must judge the gate the way
/// the suite does, or a PROVEN record certifies a gate that fails.
fn baseline_green(gate: &Gate, run: &super::child::ChildRun) -> bool {
    super::classify(gate, run).0 == super::state::GateState::Pass
}

/// Did the mutated run go red? Anything a suite run would not report as
/// PASS counts: a failed assertion, a timeout, a wrong assertion count, or no
/// usable result.
fn mutated_went_red(gate: &Gate, run: &super::child::ChildRun) -> bool {
    super::classify(gate, run).0 != super::state::GateState::Pass
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The phase line is a parse contract with `scripts/ci/gate-costs-from-run.py`
    /// (and its offline test, `scripts/ci/test-gate-costs-from-run.py`, which
    /// carries the same line). A change to its shape must change both.
    /// A rebuild around a mutated run is bounded by the compile, not by a short
    /// gate's budget; a long gate keeps its own.
    #[test]
    fn a_rebuild_gets_at_least_the_rebuild_minimum() {
        assert_eq!(
            build_budget(Duration::from_secs(120)),
            Duration::from_secs(REBUILD_MIN_S)
        );
        assert_eq!(
            build_budget(Duration::from_secs(2400)),
            Duration::from_secs(2400)
        );
    }

    #[test]
    fn the_phase_line_has_the_shape_the_cost_script_parses() {
        let m = Measured {
            baseline_s: 12.4,
            rebuild_s: 30.6,
            mutated_s: 11.0,
            revert_rebuild_s: 29.5,
            ..Measured::default()
        };
        assert_eq!(
            phase_line("reject", "reject.tuple-covers", &m),
            "harness: phases reject / reject.tuple-covers: baseline 12s, rebuild 31s, \
             mutated 11s, revert-rebuild 30s"
        );
    }

    fn run_with(passed: bool, assertions: u64) -> super::super::child::ChildRun {
        super::super::child::ChildRun {
            result: Some(super::super::child::ChildResult {
                generation: 1,
                passed,
                assertions,
                detail: String::new(),
            }),
            timed_out: false,
            exit_code: Some(0),
            elapsed: Duration::from_secs(1),
            spawn_error: None,
            generation_mismatch: false,
        }
    }

    // The v0.27.18 defect: `shared-world` reported 157 assertions against an
    // exact 155, the suite said FAIL, and the falsifier still took the
    // baseline as green and recorded PROVEN.
    #[test]
    fn a_failed_rebuild_leaves_the_reverted_source_newer() {
        let original = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        assert_eq!(mtime_after_rebuild(true, Some(original)), Some(original));
        assert_eq!(mtime_after_rebuild(false, Some(original)), None);
        assert_eq!(mtime_after_rebuild(true, None), None);
    }

    #[test]
    fn the_rebuild_never_inherits_a_short_gate_budget() {
        assert_eq!(rebuild_budget(Duration::from_secs(60)), REBUILD_FLOOR);
        let long = REBUILD_FLOOR + Duration::from_secs(1);
        assert_eq!(rebuild_budget(long), long);
    }

    #[test]
    fn a_baseline_with_the_wrong_assertion_count_is_not_green() {
        let gate = super::super::registry::find("shared-world").expect("registered");
        assert!(baseline_green(gate, &run_with(true, gate.expected)));
        assert!(!baseline_green(gate, &run_with(true, gate.expected + 2)));
        assert!(!baseline_green(gate, &run_with(false, gate.expected)));
        assert!(!baseline_green(gate, &run_with(true, 0)));
    }

    #[test]
    fn a_mutated_run_with_the_wrong_assertion_count_went_red() {
        let gate = super::super::registry::find("shared-world").expect("registered");
        assert!(!mutated_went_red(gate, &run_with(true, gate.expected)));
        assert!(mutated_went_red(gate, &run_with(true, gate.expected - 1)));
        assert!(mutated_went_red(gate, &run_with(false, gate.expected)));
        let mut hung = run_with(true, gate.expected);
        hung.timed_out = true;
        assert!(mutated_went_red(gate, &hung));
    }

    // A debug `sky` the `lsp` gate built under a mutation must be rebuilt
    // after the revert: its source gets its old mtime back, so cargo would
    // keep the mutated binary and the next `lsp` run false-reds. One built
    // before the mutated run started is left alone.
    #[test]
    fn a_debug_sky_built_under_the_mutation_is_rebuilt_after_the_revert() {
        let dir = std::env::temp_dir().join(format!("xtask-post-revert-{}", std::process::id()));
        let debug = dir.join("debug");
        std::fs::create_dir_all(&debug).unwrap();
        let sky = debug.join(if cfg!(windows) { "sky.exe" } else { "sky" });
        let before = std::time::SystemTime::now() - Duration::from_secs(60);
        assert!(
            post_revert_rebuilds(&dir, before).is_empty(),
            "nothing built yet"
        );
        std::fs::write(&sky, b"mutated").unwrap();
        assert_eq!(
            post_revert_rebuilds(&dir, before),
            vec![&["build", "-p", "sky"][..]],
            "built during the mutated run: rebuild it from the clean source"
        );
        let later = std::time::SystemTime::now() + Duration::from_secs(60);
        assert!(
            post_revert_rebuilds(&dir, later).is_empty(),
            "built before the mutated run: no rebuild"
        );
        // A release `sky` (config-matrix builds one) built under the mutation.
        let release = dir.join("release");
        std::fs::create_dir_all(&release).unwrap();
        std::fs::write(
            release.join(if cfg!(windows) { "sky.exe" } else { "sky" }),
            b"mutated",
        )
        .unwrap();
        assert_eq!(
            post_revert_rebuilds(&dir, before),
            vec![
                &["build", "-p", "sky"][..],
                &["build", "--release", "-p", "sky"][..]
            ],
            "a release sky built during the mutated run is rebuilt too"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // A debug `sky` that a `cargo test -p sky` gate built under the mutation
    // sits in the in-tree `rust/target` (those gates unset CARGO_TARGET_DIR),
    // not where the running `xtask` lives. It must be rebuilt there too.
    #[test]
    fn an_in_tree_sky_built_under_the_mutation_is_rebuilt_when_xtask_lives_elsewhere() {
        let root = tmp("in-tree");
        let elsewhere = tmp("xtask-target");
        let exe = elsewhere.join("release").join("xtask");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        let in_tree_debug = root.join("rust/target/debug");
        std::fs::create_dir_all(&in_tree_debug).unwrap();
        let before = std::time::SystemTime::now() - Duration::from_secs(60);
        assert!(post_revert_targets(&root, &exe, before).is_empty());
        std::fs::write(
            in_tree_debug.join(if cfg!(windows) { "sky.exe" } else { "sky" }),
            b"mutated",
        )
        .unwrap();
        assert_eq!(
            post_revert_targets(&root, &exe, before),
            vec![(root.join("rust/target"), &["build", "-p", "sky"][..])],
            "the in-tree debug sky was built during the mutated run"
        );
        // When xtask itself lives in rust/target, the directory is listed once.
        let exe_in_tree = root.join("rust/target/release/xtask");
        std::fs::create_dir_all(exe_in_tree.parent().unwrap()).unwrap();
        assert_eq!(post_revert_targets(&root, &exe_in_tree, before).len(), 1);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&elsewhere);
    }

    // The rebuild targets the directory the RUNNING binary lives in. A harness
    // run from `rust/isolated-target` once rebuilt into `rust/target`, re-ran
    // its own unmutated image, and reported a live gate as VACUOUS.
    #[test]
    fn rebuild_targets_the_running_binarys_own_target_dir() {
        assert_eq!(
            cargo_target_dir_of(Path::new("/r/rust/isolated-target/release/xtask")),
            Some(PathBuf::from("/r/rust/isolated-target"))
        );
        assert_eq!(
            cargo_target_dir_of(Path::new("/r/rust/target/release/xtask")),
            Some(PathBuf::from("/r/rust/target"))
        );
        assert_eq!(
            cargo_target_dir_of(Path::new("/r/rust/target/debug/xtask")),
            None
        );
        assert_eq!(cargo_target_dir_of(Path::new("xtask")), None);
        let err = rebuild_xtask(
            Path::new("/nonexistent"),
            Path::new("/r/target/debug/xtask"),
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(err.contains("not in a cargo `release` directory"), "{err}");
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "sky-falsify-{tag}-{}-{}",
            (u64::from(std::process::id()) << 32) | {
                static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_patch_reverts_on_drop() {
        let root = tmp("revert");
        std::fs::write(root.join("f.txt"), "hello world").unwrap();
        {
            let _p = Patch::apply(&root, "f.txt", "world", "mutant").unwrap();
            assert_eq!(
                std::fs::read_to_string(root.join("f.txt")).unwrap(),
                "hello mutant"
            );
        }
        assert_eq!(
            std::fs::read_to_string(root.join("f.txt")).unwrap(),
            "hello world",
            "the tree must be restored when the guard drops"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_patch_reverts_even_when_the_scope_panics() {
        let root = tmp("panic");
        std::fs::write(root.join("f.txt"), "hello world").unwrap();
        let r = root.clone();
        let _ = std::panic::catch_unwind(move || {
            let _p = Patch::apply(&r, "f.txt", "world", "mutant").unwrap();
            panic!("simulated failure mid-mutation");
        });
        assert_eq!(
            std::fs::read_to_string(root.join("f.txt")).unwrap(),
            "hello world",
            "a panic between apply and revert must not leave a mutated tree"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The signal-kill case `Drop` cannot cover, and the one that actually bit
    /// (Phase 3, 2026-08-10: an interrupted falsifier run left a conformance
    /// suite mutated and two later harness runs reported a failure that did not
    /// exist). `std::mem::forget` models the kill exactly: the guard's `Drop`
    /// never runs, the file stays mutated — and the journal is what gets it back.
    #[test]
    fn a_journal_restores_a_mutation_whose_guard_never_dropped() {
        let root = tmp("orphan");
        std::fs::write(root.join("f.txt"), "hello world").unwrap();

        let p = Patch::apply(&root, "f.txt", "world", "mutant").unwrap();
        kill(p); // the process was killed: no Drop, no revert
        assert_eq!(
            std::fs::read_to_string(root.join("f.txt")).unwrap(),
            "hello mutant",
            "precondition: the tree really is left mutated"
        );

        let restored = restore_after_kill(&root, 1);
        assert_eq!(restored, vec!["f.txt".to_string()]);
        assert_eq!(
            std::fs::read_to_string(root.join("f.txt")).unwrap(),
            "hello world",
            "the journal must restore a mutation no Drop ever reverted"
        );

        // Replaying an empty journal is a no-op, so recovery cannot itself
        // clobber a later legitimate edit.
        std::fs::write(root.join("f.txt"), "edited since").unwrap();
        assert!(restore_orphans(&root).is_empty());
        assert_eq!(
            std::fs::read_to_string(root.join("f.txt")).unwrap(),
            "edited since"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The v0.29.2 Judge race: a new run on a target whose dead run left an
    /// orphan journal read the still-mutated file as its "original" and
    /// renamed its journal over the orphan a replay in another process held;
    /// the replay then removed the new run's journal. A new run now takes the
    /// target lock and replays the orphan first, so it journals and restores
    /// the true original.
    #[test]
    fn a_new_run_replays_an_orphan_on_its_target_before_mutating() {
        let root = tmp("orphan-new");
        let f = root.join("f.txt");
        std::fs::write(&f, "hello world").unwrap();
        let dead = Patch::apply(&root, "f.txt", "world", "mutant").unwrap();
        kill(dead);
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "hello mutant");
        {
            let p = Patch::apply(&root, "f.txt", "hello", "howdy").unwrap();
            assert_eq!(
                p.original, "hello world",
                "the new run journalled the mutation"
            );
            assert_eq!(std::fs::read_to_string(&f).unwrap(), "howdy world");
        }
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "hello world");
        assert!(restore_orphans(&root).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A target lock released a moment after a run asks for it (as when a
    /// forked child of this process still shares the lock file until it
    /// execs) is taken, not reported as a live run.
    #[test]
    fn a_target_lock_released_a_moment_later_is_taken() {
        let root = tmp("settle");
        let journal = root.join("j.json");
        let holder = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(journal.with_extension("lock"))
            .unwrap();
        holder.lock().unwrap();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(holder);
        });
        assert!(
            matches!(lock_target(&journal), Ok(Some(_))),
            "a lock released after 200 ms must be taken"
        );
        t.join().unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// While a run holds a target, neither a replay nor a second run touches
    /// it, even when the journal file itself could be locked (the window the
    /// rename opened): the target lock is a file of its own.
    #[test]
    fn a_held_target_lock_keeps_replays_and_second_runs_out() {
        let root = tmp("target-lock");
        let f = root.join("f.txt");
        std::fs::write(&f, "hello world").unwrap();
        let mut p = Patch::apply(&root, "f.txt", "world", "mutant").unwrap();
        // Drop the journal lock alone: only the target lock marks the run live.
        p.journal_lock = None;
        assert!(
            restore_orphans(&root).is_empty(),
            "a replay took a live run's journal"
        );
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "hello mutant");
        assert!(
            Patch::apply(&root, "f.txt", "hello", "howdy").is_err(),
            "a second run mutated a held target"
        );
        drop(p);
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "hello world");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Model a signal kill: the kernel releases the journal lock when the
    /// process dies, and no `Drop` runs.
    /// `restore_orphans` after [`kill`], for a test binary whose other tests
    /// spawn processes. A `fork` copies every open descriptor, the closed
    /// journal locks included, and the child holds that copy (and so the
    /// `flock`) until its `exec` closes it. A restore in that window sees the
    /// journal as live and correctly leaves it. A killed run's locks are gone
    /// once its forked children exec, so retry for a bounded time.
    fn restore_after_kill(root: &Path, want: usize) -> Vec<String> {
        let mut restored = Vec::new();
        let start = std::time::Instant::now();
        loop {
            restored.extend(restore_orphans(root));
            if restored.len() >= want || start.elapsed() > Duration::from_secs(5) {
                return restored;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn kill(mut p: Patch) {
        p.journal_lock = None;
        p.target_lock = None;
        std::mem::forget(p);
    }

    fn mtime_of(p: &Path) -> std::time::SystemTime {
        std::fs::metadata(p).unwrap().modified().unwrap()
    }

    fn an_old_time() -> std::time::SystemTime {
        std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000)
    }

    /// The v0.29.2 report: a second `xtask harness` started beside
    /// `--verify-falsifiers` called `restore_orphans` at entry, took the LIVE
    /// run's journal for an orphan and wrote the original back, stamped "now".
    /// The mutated run then measured clean source, and the Rust source
    /// (`spa_partition.rs`) looked newer than `sky-out/sky`, so later
    /// `require_fresh_compiler` gates refused a verdict. A live run's journal
    /// is locked, and must be left alone; the live run's own revert then puts
    /// back both the content and the mtime.
    #[test]
    fn a_live_runs_journal_is_not_replayed_and_its_revert_keeps_the_mtime() {
        let root = tmp("live");
        let f = root.join("src.rs");
        std::fs::write(&f, "fn x() { a(); }").unwrap();
        set_mtime(&f, an_old_time());

        let p = Patch::apply(&root, "src.rs", "a()", "b()").unwrap();
        // Another harness process starting now must not touch the live mutation.
        assert!(
            restore_orphans(&root).is_empty(),
            "a live run's journal was replayed as an orphan"
        );
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "fn x() { b(); }");

        drop(p);
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "fn x() { a(); }");
        assert_eq!(
            mtime_of(&f),
            an_old_time(),
            "the revert must put the source's mtime back"
        );
        assert!(
            restore_orphans(&root).is_empty(),
            "the revert left a journal"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An orphan restore puts a non-Rust input's mtime back (its content is
    /// byte-identical), and leaves a Rust source "now", so cargo rebuilds any
    /// `xtask` / `sky` the dead run compiled from the mutation.
    #[test]
    fn an_orphan_restore_puts_back_the_mtime_except_for_rust_sources() {
        let root = tmp("orphan-mtime");
        let sky = root.join("Main.sky");
        let rs = root.join("lib.rs");
        std::fs::write(&sky, "x = 1").unwrap();
        std::fs::write(&rs, "fn a() {}").unwrap();
        set_mtime(&sky, an_old_time());
        set_mtime(&rs, an_old_time());

        kill(Patch::apply(&root, "Main.sky", "1", "2").unwrap());
        kill(Patch::apply(&root, "lib.rs", "a", "b").unwrap());
        let mut restored = restore_after_kill(&root, 2);
        restored.sort();
        assert_eq!(restored, vec!["Main.sky".to_string(), "lib.rs".to_string()]);

        assert_eq!(std::fs::read_to_string(&sky).unwrap(), "x = 1");
        assert_eq!(std::fs::read_to_string(&rs).unwrap(), "fn a() {}");
        assert_eq!(mtime_of(&sky), an_old_time());
        assert!(
            mtime_of(&rs) > an_old_time(),
            "a restored Rust source must stay newer than artefacts built from its mutation"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A journal written before v0.29.2 (a bare path line, no lock) is still
    /// replayed.
    #[test]
    fn a_legacy_journal_is_still_replayed() {
        let root = tmp("legacy");
        std::fs::write(root.join("f.txt"), "hello mutant").unwrap();
        let jdir = root.join(JOURNAL_DIR);
        std::fs::create_dir_all(&jdir).unwrap();
        std::fs::write(jdir.join("f.txt.journal"), "f.txt\nhello world").unwrap();
        assert_eq!(restore_orphans(&root), vec!["f.txt".to_string()]);
        assert_eq!(
            std::fs::read_to_string(root.join("f.txt")).unwrap(),
            "hello world"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A clean revert must leave no journal behind — otherwise every subsequent
    /// run would "recover" from a mutation that was already undone.
    #[test]
    fn a_clean_revert_leaves_no_journal() {
        let root = tmp("nojournal");
        std::fs::write(root.join("f.txt"), "hello world").unwrap();
        {
            let _p = Patch::apply(&root, "f.txt", "world", "mutant").unwrap();
        }
        std::fs::write(root.join("f.txt"), "edited since").unwrap();
        assert!(restore_orphans(&root).is_empty());
        assert_eq!(
            std::fs::read_to_string(root.join("f.txt")).unwrap(),
            "edited since",
            "a stale journal clobbered a later edit"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Reverting a mutated source must also discard what the mutated run BUILT.
    ///
    /// Restoring only the source leaves an example whose `sky-out/` was emitted
    /// from the mutation. That is not theoretical: `01-hello-world` printed
    /// "Goodbye from Sky!" from a stale `sky-out/main.go` while its source read
    /// "Hello from Sky!" and git called the tree clean — failing the release
    /// preflight on an oracle divergence that did not exist. The mirror image
    /// is worse: a stale artefact that happens to MATCH lets a gate pass over a
    /// compiler that never produced it.
    #[test]
    fn a_revert_discards_artifacts_built_from_the_mutation() {
        let root = tmp("artifacts");
        let proj = root.join("examples/ex");
        std::fs::create_dir_all(proj.join("src")).unwrap();
        std::fs::write(proj.join("sky.toml"), "name = \"ex\"\n").unwrap();
        std::fs::write(proj.join("src/Main.sky"), "println \"hello\"\n").unwrap();

        {
            let _p = Patch::apply(&root, "examples/ex/src/Main.sky", "hello", "goodbye").unwrap();
            // Stand in for what a mutated run emits and builds.
            std::fs::create_dir_all(proj.join("sky-out")).unwrap();
            std::fs::write(proj.join("sky-out/main.go"), "goodbye").unwrap();
            std::fs::create_dir_all(proj.join(".skycache")).unwrap();
        }

        assert_eq!(
            std::fs::read_to_string(proj.join("src/Main.sky")).unwrap(),
            "println \"hello\"\n",
            "source was not restored"
        );
        assert!(
            !proj.join("sky-out").exists(),
            "sky-out/ survived the revert — the next gate would read Go emitted \
             from the mutation"
        );
        assert!(!proj.join(".skycache").exists(), ".skycache/ survived");
        // The project itself must not be collateral damage.
        assert!(proj.join("sky.toml").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_mutation_whose_pattern_is_missing_is_refused() {
        // The "7 of 48 verified" failure mode: a literal gets reworded and the
        // mutation silently stops mutating. Refusing beats reporting VACUOUS.
        let root = tmp("missing");
        std::fs::write(root.join("f.txt"), "hello world").unwrap();
        let e = Patch::apply(&root, "f.txt", "absent", "x").unwrap_err();
        assert!(e.contains("occurs 0x"), "{e}");
        assert_eq!(
            std::fs::read_to_string(root.join("f.txt")).unwrap(),
            "hello world"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_ambiguous_mutation_is_refused() {
        let root = tmp("ambiguous");
        std::fs::write(root.join("f.txt"), "a a").unwrap();
        let e = Patch::apply(&root, "f.txt", "a", "b").unwrap_err();
        assert!(e.contains("occurs 2x"), "{e}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
