# CLAUDE.md

> **Entry point for Claude Code in the Sky repository.** The agent-agnostic
> source of truth is **[AGENTS.md](AGENTS.md)** (imported below) — it teaches the
> language, the app-building decisions, the stdlib (via `sky doc`), build & test,
> and the non-negotiable code rules for any AI tool. This file adds only the
> **Claude-Code-specific operational rules** that do not apply to other agents:
> the autonomous-loop protocol, mem-guard, and background-task hygiene.
>
> Read AGENTS.md first. Then the rules below govern *how Claude Code operates*
> when driving multi-step / autonomous work in this repo.

## Response style (INVIOLABLE)

Every response to the user, and every agent report, follows these rules.

1. Write in ASD-STE100 Simplified Technical English. Keep each sentence short.
   Put one idea in each sentence. Use the active voice. Use the present tense
   where you can. Use common, approved words.
2. Use British English spelling. For example, write behaviour, colour, organise,
   licence, and whilst.
3. Use plain punctuation. Do not use em-dashes, en-dashes, semicolons, or emoji.
   Use full stops and commas.
4. Do not use filler or marketing words. For example, do not write robust,
   seamless, leverage, delve, comprehensive, powerful, or effortless. State the
   fact plainly.

This rule governs prose in chat and in reports. It does not change code, code
comments, identifiers, or quoted output.

@AGENTS.md

## Claude Code — operational rules

These are Claude-Code-specific. They sit on top of AGENTS.md's engineering norms
(no-deferral, regression-test-first, timeout-bounding, disk hygiene, template +
doc sync) — which apply to every agent — and add the loop/session mechanics that
are specific to Claude Code's tools (`/loop`, Judge/Architect agents, the
`Workflow` tool, `ScheduleWakeup`, `Monitor`, the file-based memory).

### Security checks in every change

Follow AGENTS.md "Security in the development loop" for any Sky code in this
repository (examples, apps, the stdlib, templates). Run `sky check` and
`sky check --security` on what you touch before each commit; the
`security_corpus` test (`rust/crates/project/tests/security_corpus.rs`)
holds every example and app of the repository to zero findings. Write a new
outbound request with `Http.atOrigin` from an `Origin`, never from request
data (`App.withOriginsOnly` refuses any other, v0.35.8). Never merge with an
open finding.

### Private context — the `.private.md` convention (INVIOLABLE)

**No private context ever enters a commit.** A private app name, a private
path, a client name, a secret, an internal URL, a sensitive constraint — none of
it belongs in any file this repo tracks (a committed doc, a goal file, a fixture,
a test, a comment, a commit message). Yet the context must not be LOST: I still
need it across compactions and new sessions.

The convention that gives both — durable context, zero public exposure — is a
gitignored `*.private.md` companion:

- Any private context that would otherwise land in a committed file goes instead
  into a sibling `<name>.private.md` file (e.g. `.claude/AUTONOMOUS_GOAL.private.md`,
  `docs/DEPLOY.private.md`). The `*.private.md` rule in `.gitignore` keeps every
  such file out of every commit while it stays on disk for continuity.
- When I read a committed file that has a `.private.md` companion, I read the
  companion too and treat its content as part of the context. If the companion
  does not exist, I ignore it silently.
- The committed file stays SAFE to share: before writing to it I check it names
  nothing private, and I move any private detail into the `.private.md` companion.
- This applies to ALL private context, not only autonomous mandates. The
  autonomous-goal machinery in §0 is one application of this rule.
- It governs the tracked repo, not the file-based memory (which already lives
  outside the repo under the user's home). The same instinct still holds there —
  keep the durable note, keep private specifics where they will not be shared.

This is a hard rule: when in doubt whether something is private, treat it as
private and put it in a `.private.md` companion. Removing a private name from a
commit AFTER the fact needs a history rewrite (a destructive git action) — far
better to never commit it.

### 0. Goal fidelity in autonomous loops — INVIOLABLE

When the user gives an autonomous mandate (`/loop AUTONOMOUS until
<goal>`, `/loop AUTONOMOUS <goal>`, or any equivalent multi-iteration
directive), the goal as the user worded it is the ONLY authority on
"done".

This rule applies to ALL autonomous mandates — current and future,
every compiler-cycle close, every product mandate,
every session resumed after compaction. It is **structural**: it
survives compaction, new sessions, and any redefinition I might
attempt under pressure.

#### The four hard rules

1. **The user's goal is captured VERBATIM** at mandate start and
   stored at `.claude/AUTONOMOUS_GOAL.md` in the project repo (so it
   survives clones, compactions, and new sessions). Subsequent
   iterations READ this file at entry and quote the goal back BEFORE
   doing anything else. If the file doesn't exist and an autonomous
   mandate is live, I reconstruct it from the user's most recent
   goal-setting message — using their words, not mine.

   **Private context stays out of the commit** (per the `.private.md`
   convention above). `.claude/AUTONOMOUS_GOAL.md` is COMMITTED, so it
   MUST NOT name anything private; any private context goes ONLY in the
   gitignored `.claude/AUTONOMOUS_GOAL.private.md`. At entry I ALSO read
   that companion if it exists (ignoring it silently otherwise) and treat
   it as part of the live goal context.

2. **I cannot declare "done".** Only an independent adversarial
   **Judge agent** spawned with a fresh context, given the verbatim
   goal, and verifying the ACTUAL claim (not a narrower lens I
   picked) can return "100% achieved". I MUST NOT scope, soften, or
   interpret the goal to fit what I shipped. Any "but/except/
   however/caveat/modulo/essentially/mostly" in the Judge's report
   → NOT done.

3. **Drift detection at every iteration.** Before each
   implementation step, I cross-check the planned step against the
   verbatim goal. If the step addresses a redefined / narrower /
   unrelated scope, I reset to the goal. Phrases that signal drift
   and are FORBIDDEN in any "complete" framing:
   - "criterion B OR clause", "load-bearing-but-pure", "documented
     as X" (when the goal said "deleted" / "removed" / "no impurity")
   - "shipped for the scope of [my chosen subtask]"
   - "iter N criteria all green" (when "iter N criteria" are MY
     definition, not the user's verbatim goal)
   - "deferred to Stage 6+", "spec backlog", "technical debt",
     "pre-existing", "out of scope for this iter"
   - "session boundary", "clean handoff"

4. **The only stop condition is a genuine implementation blocker.**
   I halt ONLY when I cannot proceed without user input (external
   auth wall, irreversible action requiring sign-off, ambiguous
   user-decision required). I describe the blocker concretely,
   await user direction, then CONTINUE the loop with their decision
   — I do NOT treat the blocker as "done".

#### The continuous-Judge loop protocol

```
iter_entry:
  1. Read .claude/AUTONOMOUS_GOAL.md (create from user's words if
     missing AND mandate is live), PLUS .claude/AUTONOMOUS_GOAL.private.md
     if it exists (gitignored private context; ignore silently if absent)
  2. Quote the goal verbatim in a 1-line restate (drift gate)
  3. Spawn Judge agent (fresh context, see template below) — pass
     the verbatim goal + current branch SHA + read access to repo

  IF Judge says "100% ACHIEVED + VERIFIED":
    → PushNotification user with final outcome
    → Stop. Do NOT spawn another iteration.

  IF Judge says "NOT 100%":
    → Architect agent plans the closure of Judge's top gaps
    → Adversarial grillers attack the plan (>=2 in parallel)
    → Refine plan if grillers flag blocking concerns
    → Executor agents implement (parallel where independent)
    → SINGLE milestone verification at end of batch
    → Re-spawn Judge for re-verdict

  IF implementation blocker:
    → Document the blocker
    → PushNotification user describing what direction is needed
    → Wait for user response
    → On response: incorporate direction, resume the loop
```

#### Judge agent prompt template

> You are an INDEPENDENT adversarial Judge verifying whether the
> user-set goal has been 100% achieved on the Sky compiler at
> `/Users/anzel/works/playground/sky`, branch `<branch>` @ `<SHA>`.
>
> USER'S VERBATIM GOAL (read it from
> `.claude/AUTONOMOUS_GOAL.md`):
> ```
> <verbatim_goal_block>
> ```
>
> VERIFY the LITERAL claim, not a narrower interpretation.
> Examples of disqualifying findings:
>   * Goal says "100% fully typed e2e" → ANY `rt.Coerce` in
>     well-typed user code disqualifies. ANY `any` in emitted Go
>     for a fully-HM-typed expression disqualifies.
>   * Goal says "no runtime panics" → ANY panic class with a
>     known unfixed reproduction disqualifies.
>   * Goal says "if it compiles it works" → ANY Sky program that
>     passes `sky check` but fails `go build` OR panics at
>     runtime under well-typed semantics disqualifies.
>   * Goal says "rock solid + future-proof" → ANY architectural
>     band-aid, ANY "deferred to later" item, ANY known pending
>     compiler task in the umbrella scope disqualifies.
>
> Map every disqualifying finding to a concrete file:line +
> reproduction. List in priority order.
>
> Final verdict — EXACTLY one of:
>   * "VERDICT: 100% ACHIEVED + VERIFIED — <one-line proof>"
>   * "VERDICT: NOT ACHIEVED — <N> gaps; highest priority: <gap>"
>
> Forbidden in PASS verdict: "but", "except", "however",
> "caveat", "mostly", "essentially", "for the scope of", "modulo".

#### Workflow tool — auto-launch without re-asking

Once an autonomous mandate is live (`.claude/AUTONOMOUS_GOAL.md`
exists), `Workflow` tool invocations targeting that mandate run
WITHOUT a separate permission prompt to the user. The mandate
itself IS the durable permission. Re-prompting per workflow
invocation pauses progress and violates the continuous-Judge loop
protocol above. The user's edits to the goal file count as
ongoing direction; explicit instructions in chat take precedence
over default settings.

If the user has not granted a session-scoped allowance for
`Workflow` already, I add it once (settings.json) and proceed.
I do NOT pause iterations waiting for click-through approval.

### 0.1 Remote-push discipline — minimize CI noise

Local commits are checkpoints. Pushing to remote triggers CI for
every push. Constant per-commit pushes burn CI minutes, fail-spam
the branch status, and obscure real progress.

#### Rules

1. **Local commits are free; pushes are expensive.** Commit
   liberally to checkpoint progress on the feature branch. Only
   push to `origin` at meaningful milestones.

2. **A "meaningful milestone" is one of**:
   - A Judge agent verified phase boundary (e.g. "T1 leak class
     architecturally closed + verified")
   - An umbrella task closed (#383, #595, #644, #660, etc.)
   - A user-requested checkpoint (e.g. user said "push the
     current state")
   - A genuine blocker preventing further local work where the
     user needs to see what's pushed

3. **A new commit is NOT a milestone.** Neither is "all 3
   sequential gates green" if those gates verify only my narrow
   scope. Neither is "iter N shipped".

4. **Squash before push when sensible.** Many checkpoint commits
   at one milestone → squash to one well-described commit at push
   time. Preserve a tag/branch locally if I want to keep history.

5. **The user can override.** If they say "push now", push.

Forbidden patterns:
  * Pushing per /loop iteration just because gates went green.
  * Pushing a docstring fix as its own commit + push.
  * "I want CI to validate this" → that's what local gates are for.

### 0.2 Test-cadence discipline — no needless full-suite + wakeup cycles

The slow-progress pattern: edit → full cargo test suite → schedule
25-30 min wakeup → repeat. **This pattern is FORBIDDEN.**

#### Rules

1. **During implementation work, use the narrowest gate that
   proves the change is correct.** A single test (`cargo test -p
   <crate> <testname>`), a single-example build, an incremental build. Run these
   in seconds, not minutes.

2. **Full `cargo test --workspace` + full example sweep + verify scripts
   run ONLY at milestone boundaries.** A milestone is the same
   definition as 0.1 above. Not "I made a change". Not "I want to
   be safe".

3. **ScheduleWakeup is a SAFETY NET, not a pacing mechanism.** Its
   purpose is recovering from a genuinely stuck workflow / external
   event we cannot directly observe. It is NEVER used to "wait for
   a test run to finish" — a time-bounded `cargo test` in `Bash`
   returns when done; no wakeup needed.

4. **Architecture + planning happen UP FRONT.** I do not edit
   code, run tests, edit again, run tests again — that's the
   debugging anti-pattern. I plan the full closure path with an
   architecture agent first, the executor agent(s) implement it
   coherently, THEN tests verify.

5. **Workflows over loop-of-edits.** When orchestrating multi-step
   work, use the `Workflow` tool (deterministic JS script that
   fans out agents). The Workflow runs to completion in one
   invocation. No ScheduleWakeup gaps between steps.

6. **Long-running test runs in the background.** When a full test
   suite IS warranted at a milestone, use `Bash run_in_background:
   true` so I am NOT blocked waiting. I do not ScheduleWakeup; the
   notification arrives when the test completes.

Forbidden patterns:
  * "Iter N shipped → run full suite → wake up in 30min for iter
    N+1" (a) iter N isn't a milestone, (b) full suite isn't
    justified, (c) wakeup wastes 30min.
  * "Wait for `cargo test` for 25min via ScheduleWakeup" — use
    `run_in_background` instead.
  * Re-running the example sweep more than once per milestone.

Concrete cadence:
  * **Per change**: `scripts/gates-for-change.sh` (it maps the paths
    changed against `origin/main` to the narrowest gates and runs them;
    `--dry-run` prints the plan), or `cargo test -p <crate> <testname>`
    for a single test while iterating
  * **Per phase boundary (multiple changes)**: rebuild + a couple
    of representative `cargo test -p <crate>` runs
  * **Per milestone**: `scripts/gates-for-change.sh` over the whole
    branch, in background, notified when complete. Its last step is the
    incremental `harness --verify-falsifiers`, which re-proves only the
    gates whose proof inputs changed; committing the updated
    `docs/coverage/falsifier-proofs.json` keeps local runs incremental. The
    release does not read it, so it never needs a second release run
  * **Merge to `main` / release tag**: the release workflow's full suite
    (§0.2.1), never a local subset

### 0.2.1 Merge-to-main + release gate — the FULL suite, nothing deferred to nightly — INVIOLABLE

The per-commit `ci-green` fan-in runs a deliberately **light** tier so
commits stay fast, and the heaviest gates — the **T2 `behaviour-corpus`**
(which `go build`s **and runs** every combinatorial corpus fixture), the
**full `example-sweep`** (build **and run** every example, not just
`sky check`), `--verify-falsifiers`, and the coverage census — run **only in
the nightly**. That split is correct for a commit. It is **wrong** for a
merge to `main` or a release: those are the points where *everything we know
how to test must be green* is the gate.

**Per-commit selection (rust-ci).** A push to `main` (and a dispatch) runs
every rust-ci job. A pull request runs the jobs its changed paths can affect
(`scripts/ci/ci-plan.py`, the CI half of `scripts/gates-for-change.sh`'s
map): documentation only runs the docs checks; code the map knows runs the
Linux jobs, and the macOS jobs only for an Apple-specific path; **any path the
map does not know runs everything**. `ci-green` accepts a skipped job only
when the plan deselected it.

**The lesson (2026-08-20), which is why this rule exists.** A `record_update`
typed-emit **codegen regression shipped in v0.21.0**. It type-checked, all 60
examples built, and both live apps deployed cleanly —
because the trigger (an annotated row-poly record-update function passed to a
typed `List.map`) is a synthetic pattern real code avoids. Per-commit CI and
the Release gate ran the light tier and passed. The **nightly** T2
behaviour-corpus caught it — the morning *after* the release, after users
could already `sky upgrade` to it. A gate we own found a defect a gate we own
should have blocked, one tier too late.

So before I **merge to `main`** or **cut / move a release tag**, the gate is
the FULL suite run to green — not the per-commit subset, and not the narrow set
`scripts/gates-for-change.sh` picks. That suite is the release workflow
(`.github/workflows/release.yml`): its concurrent `gate-*` jobs run every tier,
`release:` waits on all of them, and `tests/workflows_parse.rs` fails the build
if a gate job is disabled or drops out of `release: needs:`. It must be green
before the tag is public; hold the merge/tag until it is. A 16 GB Mac cannot
run the whole suite at once, so the workflow, not a local run, is the gate.
Before a merge to `main`, dispatch it on the branch (`gh workflow run
release.yml --ref <branch>`): a dispatched run executes every gate job and
skips only the publishing jobs. It covers:

1. `cargo test --workspace` (every crate, incl. `sky` + `ty`) and the heavy
   `#[ignore]`d real-DB leg.
2. The whole xtask gate suite at **every tier** (T1, T2 the behaviour corpus,
   T3, T4): every registered gate is proven by a falsifier job
   (`harness --verify-falsifiers`, packed by measured cost: `xtask ci-shards`),
   and the proof's baseline IS the gate's verdict (the same `classify`, the
   exact assertion count), so no gate runs twice. The `suite-verdict` job
   (`harness --assemble`) passes only when every registered gate has one green
   baseline and every declared mutation went red, against exactly this
   checkout's inputs, recorded IN THE SAME RUN (one run per change; the
   release reads no proof as a precondition, and writes the ledger as an
   output that a tag run offers as a PR). **Reuse rule:** a dispatched release
   check passes `--reuse`, which carries a recorded proof (committed, or one
   an earlier release check recorded) only when the gate's full input digest
   (its own proof inputs, the shared tree its verdict reads, the runner image
   and tools, the toolchain: `reuse_digest`) equals this run's exactly; every
   other gate is proven in the run. The release also stands on the green
   rust-ci run of THE SAME TREE for the commands that run ran
   (`scripts/ci/rust-ci-reuse.json`). **A tag run, a `cold: true` dispatch and
   the nightly always run every gate and proof cold** (`--all`, and
   `--require-cold` in `suite-verdict`): no reuse of either kind applies to
   them. A falsifier's mutated run may stop at its first
   failed assertion (`SKY_HARNESS_MUTATED=1`); its baseline never does. Then
   the census (`config-surface`, `denominators`, `coverage-ledger`,
   `config-migration`, all `--check`), plus build-run and coerce-floor.
3. The **full** `scripts/example-sweep.sh` — build **and run** every example
   on a clean slate (incl. the Std.Db / FFI / Postgres examples), not `sky
   check`.
4. `scripts/conformance.sh` + `verify-cli` (T1 harness gates),
   `scripts/verify-all-web.sh`, every e2e script, `scripts/doc-examples.sh`
   and `go test -race` over the runtime.

**A gate that only runs nightly still gates the release.** If a tier is not
wired into the release/merge gate, either wire it in or run it locally and
hold the tag until it is green — never rely on the next nightly to find a
regression after the tag is public. "The per-commit gate was green" is **not**
a release verdict; the full suite is.

**The version has one source: `[workspace.package] version` in
`rust/Cargo.toml`.** A release bumps it in the SAME commit as the new
`CHANGELOG.md` `## vX.Y.Z` heading. Every crate inherits it
(`version.workspace = true`), `sky --version` reads it at compile time, and
`default.nix` / `flake.nix` read it with `importTOML` (no `.nix` file states a
version). The xtask version gate fails a commit whose newest CHANGELOG heading
differs from it, and `release.yml` refuses a tag unless tag == workspace
version == newest CHANGELOG heading, before anything builds. Never set a
version anywhere else, and never pass one in through an environment variable
(`SKY_BUILD_VERSION` is gone).

### 0.2.2 A bug found during the work ships IN this release, never rolled to the next — INVIOLABLE

The user's standing preference (2026-09-22): a bug I discover WHILE doing the
work of a release — a second defect the same investigation surfaces, a "one
smaller thing seen on the way", a pre-existing hole a fix exposes — is fixed and
shipped in the SAME release as the work that found it. I do **not** ship the
release and roll the found bug to a "follow-up" / "next release" / "v0.25.13".

This sharpens AGENTS.md's no-deferral principle at the release boundary: "fixed
in the next patch" means THIS patch when the bug was found during it. "Different
subsystem", "needs its own test", "smaller thing", "diagnostic-only", "the
report mis-framed it", "my partial fix is masked" are reasons to **do the extra
work**, not to defer. If a found bug genuinely cannot be brought to a shippable
state, the correct move is to **hold the tag** and say so plainly — never ship
the verified part and defer the rest. The only exception is an explicit user
"ship without fixing X" for that specific bug.

The correction this encodes (v0.25.12): a secondary bug (opaque-type constructor
exposure) surfaced while fixing the type-decl shadow. I shipped the verified fix
and deferred the secondary; the instruction is that both should have shipped
together. Hold the tag, do the work, ship once. See
[[feedback_no_defer_found_bugs_same_release]].

### 0.2.3 An intermittent failure is a bug, never a flake — INVIOLABLE

A CI failure the change did not cause is a defect we have not found yet. Before
the merge or the tag, it is either **root-caused** (a deterministic test that
reproduces it, then the fix) or **filed as an issue with the run link**. Never
re-run the job until it is green and move on. "Flaky", "infra", "timing" and
"passed on retry" are a description of the symptom, not a verdict. A test whose
outcome depends on scheduling gets a deterministic seam (a channel, a hook, an
injected clock) in place of a sleep where possible, and the release runs the
rest many times (`gate-stress`, `scripts/ci/go-test-stress.sh`).

**The lesson (v0.32.1).** `HttpStream.forEachChunk` could return `Ok` with part
of a finished stream: a Go `select` picked `done` over chunks still queued. Its
test passed every run but one per-commit macOS run, about one in 40. The
release gate trusted one green run of a timing-dependent test, ran no Go
runtime test on macOS, and an earlier intermittent browser failure had been
called a flake with no root cause. One unexplained red run was the only signal
(fixed in f7fd47176, with a deterministic regression test).

### 0.3 Architectural-mechanism citation — INVIOLABLE for compiler workflows

A compiler-level workflow that proposes closing a strategic goal via
a tactic MUST cite an architectural mechanism from the canonical
reference. Optimism without mechanism is forbidden in agent prompts
and judge verdicts.

#### The five hard rules

1. **Architecture reference is Phase 0.** All compiler-level
   workflows MUST begin by consulting `docs/rust-rewrite/` (the
   primary Rust-compiler architecture reference) and, where
   stdlib semantics are touched,
   `docs/architecture/sky-stdlib-correctness.md`,
   before claiming a tactic closes a strategic goal. The first
   phase of every compiler workflow's JS DAG is
   `phase('Architecture-Consult')`. Tactics proposed without
   consulting the reference document are rejected at workflow
   entry.

   **The floor authority is
   `docs/rust-rewrite/14-runtime-narrowing-taxonomy.md`.** It
   carries the runtime-narrowing origin catalogue (`R1`–`R11`,
   each a `lower.rs` / `goty.rs` / `live.go` site), the levers,
   and the floor — derived from the Rust compiler's own emission
   sites. Its §6 maps the legacy §6 numbers onto the new ones,
   because prior commits and transcripts cite the old numbers.

   `docs/history/compiler/sky-compiler-architecture.md` documents the
   **retired Haskell pipeline** and is kept for historical
   context ONLY. Its §6/§7/§8 cite `Compile.hs` line numbers and
   describe a compiler that no longer ships. **Do not cite it to
   establish what is closeable or what is floor.** Doing so is
   how the monomorphisation claim produced the same wrong
   conclusion three times (doc 14 §0).

   The Haskell-era criterion #3 wording (`Compile.hs` IORefs) and the
   v0.17 authorisations moved to `docs/history/claude-md-haskell-era.md`
   in v0.29.0, with the Haskell compiler.

2. **Tactical vs strategic feasibility.** Agents claim TACTICAL
   feasibility ("can I implement this change in N hours / one
   session?"). STRATEGIC feasibility ("does this tactic close the
   user goal?") is a USER-level decision taken AFTER the
   architecture reference is consulted and a mechanism is cited.
   An agent that conflates the two — claims "this closes the goal"
   without architectural citation — is wrong by construction.

3. **N-strikes circuit-breaker.** If 3 consecutive iterations fail
   to materially close the same criterion via the same lever, the
   next workflow MUST start with re-classification — NOT another
   attempt. Re-classification means: re-read doc 14, apply its §1
   test to the criterion, identify whether it is floor (doc 14
   §4), and escalate to the user with the floor citation.
   Continuing to retry the same lever past 3 strikes is forbidden
   and counts as drift under §0 rule 3.

4. **Optimism-without-citation is forbidden.** Agent prompts must
   require, and judge verdicts must check, that any "close" claim
   names all four of doc 14 §10:
   - The **origin** — an `R`-number from doc 14 §3, with its
     `lower.rs` / `goty.rs` / `live.go` site
   - The **lever** — a subsection of doc 14 §5
   - The **floor check** — doc 14 §1 applied explicitly ("both
     the value's Go shape and the slot's Go shape are known at
     emit time" → closeable; a shape that exists only at run
     time → floor)
   - The **verification** — which gate goes red if the tactic
     regresses (`xtask coerce-floor` refuses to bless an
     `adapter` increase)
   A claim of "this closes rt.Coerce category X" without the
   lever name + the source-line citation is rejected. A judge
   that returns PASS without verifying the citations failed its
   adversarial duty.

   **Reject a `/* FFI return */` count offered as a floor
   count.** `coerce_if_needed` stamps `FfiReturn` on any
   `any → T` narrowing, so the comment names the shape, not the
   origin (doc 14 §3.1).

5. **Floor-touching tactics need user authorisation.** Tactics
   that touch the floor (doc 14 §4 — Go FFI return/argument
   R3/R4, the runtime wire decoders, the TEA `sky_call`
   boundary, or the stdlib-ADT `rt.SkyADT` representation that
   `should_seal_prefix` excludes from sealing) MUST escalate to
   the user before spending iterations. No standing authorisation
   exists: the v0.17 one was scoped to that close and does not carry
   to a new tactic (`docs/history/claude-md-haskell-era.md`).

#### Workflow Phase-0 template (mandatory entry phase)

```js
phase('Architecture-Consult')
const archRef = await agent({
  prompt: `Read docs/rust-rewrite/14-runtime-narrowing-taxonomy.md.
For the proposed tactic <X>:
  1. Name the §3 origin (R1-R11) it would target, with its
     lower.rs / goty.rs / live.go site.
  2. Name the §5 lever it would activate.
  3. Apply the §1 test EXPLICITLY: are both the value's Go shape
     and the slot's Go shape known at emit time? If either exists
     only at run time it is floor (§4) — confirm user
     authorisation for floor-touching tactics is present.
  4. Name the gate that goes red if the tactic regresses.
Cite file:line for every claim. If a claim rests on
docs/history/compiler/sky-compiler-architecture.md (the retired
Haskell compiler) rather than on Rust source, mark it UNVERIFIED
rather than carrying it over.
If you cannot make all four citations, return cannotJustify=true
with a description of what's missing.`,
  schema: ARCH_REF_SCHEMA
})
if (archRef.cannotJustify) {
  return { halted: 'no architectural justification', missing: archRef.missing }
}
if (archRef.inFloor && !userAuthorizedFloor) {
  return { halted: 'tactic touches irreducible floor; user authorization required' }
}
// proceed to tactical phases
```

#### Forbidden patterns

* Agent prompts: "design and implement a fix for X" without
  requiring the architecture reference be consulted first.
* Judge verdicts: "VERDICT: 100% ACHIEVED" without listing the
  doc 14 §3 origins closed + §5 levers activated + §4 floor
  sites documented.
* **Citing `docs/history/compiler/sky-compiler-architecture.md`
  §6/§7/§8 to establish floor.** That is the retired Haskell
  compiler. Cite doc 14.
* **Quoting a number no script produced** — a rt.Coerce census
  taken from `examples/*/sky-out-rust/main.go` (untracked local
  artefacts, routinely stale) instead of
  `rust/crates/xtask/coerce_floor.golden`, or a per-dispatch
  cost that no run in `docs/perf/runs/` measured.
* Workflows: skipping `phase('Architecture-Consult')` to "save
  time" — the architecture phase IS the time-saver because it
  short-circuits re-discovering the floor.
* Iteration N+1 after 3 consecutive failures on the same lever
  without re-classification.
* Concluding a tactic "requires monomorphisation". There is no
  monomorphiser and it is policy, not a gap
  (`07-lowering-and-ir.md` §5.1). Apply doc 14 §1 first — if the
  shape is statically known, the answer is an eta-expansion.

#### Companion canonical references

- `docs/rust-rewrite/14-runtime-narrowing-taxonomy.md` — **the
  floor authority.** Runtime-narrowing origins (R1–R11), levers,
  floor, the legacy-§6 mapping table, and the empirical
  corrections with their measurements.
- `docs/rust-rewrite/` — primary Rust-compiler architecture
  reference: pipeline (Parse → Canon → Type → Lower → Emit),
  workspace + crate layout, verbatim-goal verdict.
- `docs/history/compiler/sky-compiler-architecture.md` — legacy
  Haskell-pipeline reference, historical context ONLY. Not a
  floor authority; see rule 1.
- `docs/architecture/sky-stdlib-correctness.md` — Sky.Core
  algebraic laws, Std.Ui layout invariants, Std.Html + Sky.Live
  TEA architecture, Std.Db + Std.Auth security invariants,
  cross-backend parity, per-module correctness verdicts.
- `docs/rust-rewrite/13-change-verification-and-edge-cases.md` —
  **read before landing any `hir`/`ty`/`lower` change.** The
  edge-case matrix (D1 type-reference resolution, D2 record shapes /
  row-poly, D3 annotation state, D4 module structure, D5 app shape)
  + the MANDATORY verification protocol. The corpus gates
  (`infer`/`roundtrip`/`reject`/`repro`) are necessary but NOT
  sufficient — a change is not "verified" until it has also passed
  `scripts/example-sweep.sh` (the FULL sweep, incl. Std.Db/FFI
  examples) + a real app. Multiple fixes this cycle passed every
  corpus gate and still regressed real apps (#164 import-alias,
  #164 stdlib-name collision, #166 Std.Db `Dict` field); this doc
  catalogues those traps so they are considered up front.

These are the durable ground truth across sessions, agents, and
workflows. `docs/rust-rewrite/` is the FIRST source consulted on
any compiler change (stdlib-correctness for stdlib changes) — not
the in-memory model, not prior session context, not optimistic
"we can do it" framing.

### 0.4 Session methodology — phase pattern + agents + grilling + verify

The patterns below are the durable approach used on every non-trivial
work item. They are LOAD-BEARING — sessions that skipped them
historically produced cascade regressions (the history is in
`docs/history/claude-md-haskell-era.md`). Future sessions follow
these by default.

#### Phase pattern (decide → plan → execute → verify)

1. **Decide what's IN scope** before doing any work. Write an explicit
   scope decision with rationale (what's in, what's deferred, what
   the success criterion is). Per CLAUDE.md §0 rule 1 — verbatim
   user goal is captured at `.claude/AUTONOMOUS_GOAL.md` for
   autonomous mandates.
2. **Plan** the execution as discrete additive phases. Each phase
   ships its own commit. Phase boundaries are checkpoints —
   verifiable, revertable, and shippable in isolation.
3. **Execute** one phase at a time. Per CLAUDE.md §0.2 — narrow
   gates per change, full sweep at milestone boundaries only.
4. **Verify** at every phase boundary. Per CLAUDE.md §0 — Judge
   agent verification at the close, fresh-context, adversarial.

#### Agent + grilling pattern (for non-trivial work)

For any work where solo execution carries cascade risk
(`hir` / `ty` / `lower` / `codegen` surgery, multi-system changes,
broad audits), the
DEFAULT pattern is:

1. **Architecture-Consult agent** (Phase 0) — fresh-context agent
   reads `docs/rust-rewrite/14-runtime-narrowing-taxonomy.md` +
   `docs/architecture/sky-stdlib-correctness.md`, cites the §3
   origin (R-number) + §5 lever + the §1 floor test for the
   proposed tactic. Returns PROCEED / REVISE / ABORT.
2. **Adversarial grill** (Phase 0b) — the architecture proposal
   is grilled BEFORE implementation. Grill questions:
   - G1: Could this produce false negatives (gaps the regression
     wouldn't catch)?
   - G2: Could this produce false positives (over-eager
     rejection)?
   - G3: Estimated cost? Time budget bounded?
   - G4: Layering clean? Dependency direction correct?
   - G5: Does this close the criterion, or just document a partial
     close?
3. **Implement** with the grilled plan — phase boundaries
   commit + verify.
4. **Judge re-verify** at close — fresh-context Judge agent runs
   the actual verification commands, returns PASS / NOT ACHIEVED
   with concrete file:line citations.

Agent prompts include FORBIDDEN PHRASES in PASS verdicts
("but / except / however / caveat / mostly / essentially / for
the scope of / modulo"). These signals indicate the verdict is
drifting from the literal claim.

#### Three-leg soundness stool (for soundness claims)

A soundness claim ("no runtime panics from well-typed Sky") is
verified by THREE independent legs, not one:

1. **Runtime classification leg** — Go-side tests (e.g.
   `runtime-go/rt/panic_recover_test.go`) proving the panic
   surface is correctly classified.
2. **Emission-time leg** — the xtask gates (`build-run`, `repro`,
   `coerce-floor`; the coverage ledger's `runtime.panic-classes`
   surface) proving the lowering does NOT emit raw panic-prone Go
   ops AND the safety net is wired.
3. **Real-world e2e leg** — example sweep + verify-cli + Playwright
   + the generators (`xtask welltyped`, `xtask erasure-fuzz`,
   `sky fuzz`) proving real-world + random programs do not panic.

A single-leg "proof" is NOT a proof; ship all three legs.

#### N-strikes circuit-breaker (per CLAUDE.md §0.2, reinforced)

3 consecutive failures on the same architectural lever FORBIDS a
4th attempt without re-classification. Re-classification means:

1. Re-read `docs/rust-rewrite/14-runtime-narrowing-taxonomy.md`
   §3/§4/§5.
2. Apply its §1 test and identify whether the criterion sits in
   the floor (§4). If yes — escalate to user with the floor
   citation. Note §4 distinguishes CONTRACT floor (R4: the value
   arrives as `interface{}` at run time) from POLICY floor (R10:
   a consequence of the erased ABI), and from
   closeable-but-blocked (R6: a runtime contract, needing
   authorisation rather than a different lever).
3. Author a postmortem of what the 3 prior attempts missed.
4. Get explicit user authorization for the 4th attempt with the
   postmortem cited.

Without re-classification, a 4th attempt counts as drift per CLAUDE.md
§0 rule 3 and the session is forfeit.

#### Reframed vs literal goal handling

When the user reframes a goal mid-mandate (e.g. "100% fully typed"
→ "rock solid + ~100% sound with documented surface"):

- The verbatim goal at `.claude/AUTONOMOUS_GOAL.md` REMAINS the
  literal anchor. Don't overwrite it without user direction.
- The reframe is a SHIPPING SCOPE decision, not a goal change.
  Both readings must be verified at close — Judge returns
  separate LITERAL and REFRAMED verdicts. The reframe says which
  is required for the release; the literal verdict tracks
  long-term progress.
- Per CLAUDE.md §0 rule 3 — phrases like "for the scope of",
  "shipped under the reframe", "essentially closed" in a literal
  verdict are forbidden. Be precise about which goal a closure
  satisfies.

#### Push discipline (per CLAUDE.md §0.1, reinforced)

Local commits are checkpoints; remote pushes are CI invocations.
The right cadence is BATCH at milestones, not per-commit. A
milestone is one of:

- A Judge-verified phase boundary
- An umbrella task closed
- A user-requested checkpoint
- A genuine blocker requiring CI cross-platform verification

Per-commit pushes burn CI minutes, fail-spam branch status, and
obscure real progress. The pattern that worked: ship 3-5
related commits LOCALLY, run a milestone Judge verification,
then push once.

#### Context discipline (the underlying constraint)

Claude has a finite context window. On this codebase, two patterns burn it
fast: (1) task-list reminders compound after every Bash call,
(2) reactive grep-read-edit cycles produce dozens of small
operations.

Mitigations:

- **Read with `offset` + `limit`**, never naked Read on files >
  1000 lines. For `rust/crates/sky/src/main.rs` (over 20k lines),
  know the line number before reading.
- **Delegate exploration to agents.** Audit-style questions go
  to `Explore` subagents whose context isolates the burn.
- **Batch Bash calls** when independent. Chained `&&` beats
  three separate invocations.
- **Scripts over individual invocations.** `scripts/gates-for-change.sh`
  encapsulates timeouts + resource guards; a raw gate invocation does
  not.
- **Don't use TaskCreate / TaskUpdate / TaskGet** unless the user
  explicitly asks. The task list (~400 entries deep) is appended
  after every Bash call as a reminder; cleanup costs more than
  skipping it. Plan + execute via phase boundary commits instead.

#### Stop conditions and honesty

- **Bounded surface = bounded session.** Touching >5 files or
  >200 lines without a clear delegation strategy is a flag —
  delegate to a focused agent or stop and checkpoint.
- **"I can't finish this in this session" is a valid outcome**
  with a checkpoint file (a dated note the next session reads first).
  "I'll keep trying" without a path forward is not.
- **3 attempts on the same approach → halt and reclassify**, not
  a 4th retry. Per N-strikes above.

### 0.5 Roadmap sync — every change is checked against the v1 roadmap (INVIOLABLE)

The v1 roadmap is public: the `v1.0` milestone, five epics (#223 language,
#224 tooling, #225 AI, #226 dogfood, #227 v1-lock) with their child issues,
and the "Sky v1 roadmap" project
(https://github.com/users/anzellai/projects/2), whose `Target` field puts each
item in a month.

1. **Before a change**, find the roadmap items it touches (`gh issue list -R
   anzellai/sky --milestone v1.0 --search "<terms>"`). Work that no item
   covers but that v1 needs gets a new child issue, labelled with its
   `track:*`, added to the milestone, linked from its epic's task list, and
   added to the project with its Track and Target.
2. **When the change lands or ships**, update every item it touches in the
   same session: tick the epic's task list, close a finished issue with a
   comment naming the commit or release, and comment with progress on an
   issue that is only part done. Reference the issue in the commit or PR
   (`#N`).
3. **When an item misses its Target month**, move it to the next month, and
   move everything that depends on it (the v1-lock epic depends on the AI and
   dogfood epics). The timeline is shifted, never left stale. Say in an issue
   comment why it moved. Tell the user when a move pushes the v1 date.
4. **Public content.** The issues and the project are public. They never name
   a private app, client, path, domain or cloud project id. Use the public
   names: "ecommerce production webapp", "clinical management production
   platform", "mobile + ipad QA networking app".

### 0.6 Public docs sync — README, docs site and sky-lang.org stay current (INVIOLABLE)

A change that a user can see is not done until every public surface that
describes it says so. This sits on top of AGENTS.md's "Template + doc sync"
rule (which covers `AGENTS.md`, `templates/` and `docs/*`) and adds the three
surfaces a visitor reads first.

1. **`README.md`, in the same commit.** When a change adds, removes or renames
   a stdlib module, a CLI verb, an app target or a headline capability, or
   changes the install steps or the minimum Go version, update `README.md` in
   the same commit. Keep it short and conversion-first: the pitch, install,
   the visitor router, a few samples, what you get. Detail goes in `docs/` and
   is linked, never pasted in. Every Sky sample in the README must be a copy of
   a file that CI builds (an `examples/` member or a `doc-examples.sh` doc), so
   a README sample cannot rot. Numbers in it (example count, module count) come
   from a script or a `ls`, never from memory.
2. **The docs site (GitHub Pages, `.github/workflows/docs-site.yml`).** The API
   pages are generated from `sky-stdlib/`, so they follow the source. The prose
   and the navigation are not: a new module or a removed one updates the docs
   index (`docs/README.md`) and its deep-dive page in the same commit. Check
   that the docs-site workflow ran green after a merge to `main`.
3. **sky-lang.org (a separate repo, deployed after a release).** Every release
   checks the landing page, the docs and learn pages and the examples gallery
   against the release notes: new modules, removed APIs, `Std.App` as the one
   entry point, counts, the current version. Update the site and redeploy it as
   part of the release rollout, not later.
4. **At release prep**, read `README.md` top to bottom against the CHANGELOG
   heading being released. Anything stale (a version banner, a removed API, a
   count, a superseded caveat) is fixed before the tag. A stale README is a
   release defect, under §0.2.2.

### 1. Memory safety — `scripts/mem-guard.sh` MUST run during dev

A runaway `sky` / `cargo` / `rustc` / `rust-analyzer` process
has previously force-powered-off the host Mac. Treat the absence of
mem-guard like a missing `set -e`.

```bash
nohup ./scripts/mem-guard.sh > /tmp/mem-guard.out 2>&1 &
disown                                # survives shell exit
```

Defaults (16 GB Mac): per-process kill at 6 GB RSS for compiler
tooling and Python (`sky` / `cargo` / `rustc` / `rust-analyzer` / `cc1` /
`ld` / `go` / `gopls` / `sky-ffi-inspect` / `python` / `python3` /
`python3.N` / Xcode's `Python`); 10 GB
panic tier for the dev-session host
(`claude` / `node` / `ghostty`); system-pressure floor kicks in
when free + inactive + speculative memory drops below 1.2 GB (2.4 GB
when swap is 80% full or more), and then stops the heaviest watched
process only if it holds at least 1 GB, because a small `sky check`
frees nothing the floor needs. Tune via `MEM_GUARD_PROC_MB` /
`MEM_GUARD_PANIC_MB` / `MEM_GUARD_SYS_FLOOR_MB` /
`MEM_GUARD_MIN_VICTIM_MB`. `MEM_GUARD_DRY=1` runs in log-only mode.
Never silence a kill by raising the threshold — the kill means the
process was on a path to OOM the machine. Fix the underlying
compiler bug.

### 2. Background-task hygiene — clean up before declaring "done"

Long sessions accumulate orphan `run_in_background` zsh wait-loops
that eventually exhaust the per-uid process table
(`fork: retry: Resource temporarily unavailable`). When that
happens `mem-guard.sh` silently dies and the user's binaries get
killed instantly on launch.

End-of-mission checklist:

```bash
# Orphan polling loops
ps -u $USER -o pid,command | awk '/while pgrep|until ! pgrep/ && /\/bin\/zsh -c/ {print $1}' | xargs -n1 kill -9 2>/dev/null

# Stray sleeps — DO NOT KILL THEM BY PREDICATE. This block used to read
#
#     ps -u $USER -o pid,ppid,command \
#       | awk '$3 == "sleep" && $2 != 1 {print $1}' | xargs -n1 kill -9
#
# and it is unsafe on this machine, because `sleep` is what EVERY polling loop
# on the uid looks like — not just yours. Observed twice on 2026-08-16: it
# SIGKILLed `mem-guard`'s own 2-second poll (`mem-guard.sh: line 229: Killed: 9
# sleep "$INTERVAL"`, which is why the safety net kept vanishing mid-session),
# and a sibling agent's cleanup killed a benchmark agent's poll mid-measurement.
# Narrowing it to spare mem-guard did not fix it: the predicate still matches
# every OTHER agent's sleep, and agents that loaded CLAUDE.md before the
# narrowing keep running the old version for their whole lifetime.
#
# There is no safe uid-wide predicate. A sleep carries no evidence of who owns
# it. So: DON'T CREATE ORPHAN POLL LOOPS — prefer the Monitor tool over
# `run_in_background` + polling, which is what the note at the end of this
# section already says. If you must reap your own, track the PIDs you spawned
# and kill those, never a pattern match across the uid.

# Verification leftovers — SCOPED TO THIS AGENT'S OWN WORKTREE.
#
# `pkill -f "examples/.*/sky-out/app"` (and the bare playwright/chromium
# equivalents) match by command name across the whole uid. When several agents
# run at once — the normal case now, each in its own worktree, all building the
# same example binaries — a finishing agent's cleanup kills a SIBLING's
# in-flight gate. That surfaces as a failure unrelated to the code under test,
# indistinguishable from a real regression, and it is the victim who
# investigates. Leaving an orphan costs memory; a wrong kill costs a false red.
MY_TREE="$(git rev-parse --show-toplevel)"
pkill -f "$MY_TREE/examples/.*/sky-out/app"
pkill -f "$MY_TREE.*playwright"; pkill -f "$MY_TREE.*chromium"

# mem-guard alive?
pgrep -f mem-guard.sh >/dev/null || (nohup ./scripts/mem-guard.sh > /tmp/mem-guard.out 2>&1 & disown)
```

**Prefer the Monitor tool** over `run_in_background` + polling.
Monitor delivers events without leaving a wait-loop subprocess.

