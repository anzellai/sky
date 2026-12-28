# The gate harness (`xtask harness`)

The harness runs the repo's CI gates and decides, for each one, whether it
**passed**, **failed**, **did not run**, or **is unproven** — and refuses to
report success in any case where it cannot tell.

Design authority: [`docs/ci-test-architecture-v2.md`](../ci-test-architecture-v2.md) §7.
This page is the operator's view.

```bash
cargo run --release -p xtask -- harness --list          # the registry
cargo run --release -p xtask -- harness                 # run the T1 gates
cargo run --release -p xtask -- harness --only reject   # run one
cargo run --release -p xtask -- harness --verify-falsifiers        # incremental
cargo run --release -p xtask -- harness --verify-falsifiers --all  # re-prove every gate
cargo run --release -p xtask -- harness --explain-inputs conformance
scripts/gates-for-change.sh --dry-run                             # which gates a change needs
```

## Why it exists

The v0.19.13 release burned nine consecutive preflight attempts, none for a
product reason, and the audit that followed found **23 gate defects**. The
shape of almost all of them was the same: *a gate that could not fail*.

- `xtask` exited **0** on an unknown subcommand — a typo'd gate name in CI was a
  permanently green no-op.
- `verify-all-web.sh` used `if node … | tail -8; then`, testing `tail`'s exit
  status. The console e2e gate could not fail.
- `grep -qE "0 fail"` matched inside `"10 fail"`, so a run ending
  `0 pass / 12 fail` passed.
- `SKIP` counted as `pass`; nightly reported `29 passed, 0 failed` with three
  examples never built.
- `doc-examples.sh` with `total=0` printed `0/0 … GATE: PASS`.
- `ty/tests/reject.rs` asserts `>= 13` against an actual 63 — deleting 50
  corpus files keeps it green.

Every rule below is a direct answer to one of those.

## States

| State | Meaning | Suite effect |
|---|---|---|
| `PASS` | ran, every assertion held, `assertions > 0`, **and the count matched exactly** | PASS |
| `FAIL` | an assertion broke, the budget was exceeded, the gate was vacuous, or the body could not be spawned | FAIL (exit 1) |
| `NOT RUN` | registered and selected, but no usable verdict | **UNKNOWN (exit 3)** |
| `UNPROVEN` | passed, but its falsifying mutation is unproven or stale | **UNKNOWN (exit 3)** |
| `NOT APPLICABLE` | outside the selected tier/platform, or deselected by `--only` | none |
| `BLOCKED` | declared unrunnable, with an issue and an expiry | none — **until the expiry, then FAIL** |

Three properties follow, and they are the point:

- **A suite containing `NOT RUN` or `UNPROVEN` can never render `PASS`.** A run
  that cannot say whether a gate passed has not passed.
- **`--only` produces `NOT APPLICABLE`, never `NOT RUN`.** Deliberate selection
  is not an unknown. Conflating them makes local runs emit `UNKNOWN` constantly,
  which trains people to ignore the one state that means "we do not know".
- **Rows come from the registry, not from the run.** A gate cannot disappear by
  not executing. This kills "SKIP counted as pass" at the root.

## Ordering: prove falsifiers BEFORE regenerating the coverage ledger

`docs/coverage/falsifier-proofs.json` is an **input** to `xtask coverage-ledger`
— a surface covered by a gate whose mutation is recorded `PROVEN` scores
`Falsified` (4) rather than `Asserted` (3). So proving a falsifier legitimately
changes the ledger, and running the two in the wrong order leaves the checked-in
ledger stale.

```sh
cargo run --release -q -p xtask -- harness --verify-falsifiers   # 1. prove
cargo run --release -q -p xtask -- coverage-ledger               # 2. regenerate
cargo run --release -q -p xtask -- coverage-ledger --check       # 3. confirm
```

This is not a wrinkle to work around — it is the ledger noticing that the
coverage claim actually improved. `--check` reporting STALE after a falsifier
sweep is the mechanism working.

## `BLOCKED` — a deadline, not a parking space

A soft skip is a gate that quietly stops asserting and keeps reporting
non-failure for ever. That is the class this harness exists to kill, which is
why `BLOCKED` did not exist here at first even though the design declared it.
It is admitted only with four teeth, all enforced in code:

```rust
pub static BLOCKED: &[Blocked] = &[Blocked::new(
    "gate-name",
    "https://github.com/anzellai/sky/issues/NNN",  // required, non-empty
    "2026-12-31",                                  // required, YYYY-MM-DD
    "the structural obstacle — not \"flaky\", not \"todo\"",
)];
```

1. **Declared at compile time.** `Blocked::new` is `const fn`; an empty issue,
   a missing reason or a non-`YYYY-MM-DD` expiry fails the **build**, exactly as
   `Mutations::new(&[])` does.
2. **It expires by itself.** From the declared date the gate renders `FAIL`,
   with nobody in the loop to forget. A **malformed** date reads as *expired*,
   not far-future — a typo must not buy an unbounded block.
3. **It never renders `PASS`.**
4. **Its surfaces count as UNCOVERED in the coverage ledger**
   (`GateState::counts_as_cover()` is false). This is the property that removes
   the incentive: blocking never preserves a coverage number, it lowers one.

The suite verdict is *neutral* before expiry, deliberately. A state that turns
CI permanently red is a state people delete rather than fix, and deleting the
row restores exactly the invisible absence that rendering rows from the registry
was meant to end.

A registry test forbids blocking any **product-tier** gate. Blocking a T0-T4
gate silently removes coverage, so it must land together with the ledger row
that shows the surface going uncovered, and the test relaxed deliberately in the
same commit.

`selftest-blocked` is a permanent witness whose body *would* pass — so what it
proves is that a gate which would pass still does not render `PASS` while it is
blocked. With an empty `BLOCKED` list nothing would exercise the mechanism and
it would rot like the gates it polices.

## Every gate declares a falsifier, and the compiler enforces it

```rust
mutations: Mutations::new(&[Mutation {
    id: "reject.neutralise-axis",
    description: "neutralise the axis under test so the file type-checks",
    kind: MutationKind::ReplaceOnce { path: "…", from: "add 1 2 3", to: "add 1 2" },
}]),
```

`Mutations::new` is a `const fn` whose `assert!` is const-evaluated, so an empty
set fails the **build**:

```
error[E0080]: evaluation panicked: every gate must declare at least one
              falsifying mutation (a gate that cannot fail is worse than no gate)
```

`--verify-falsifiers` then proves the mutation actually bites:

1. run the gate — the baseline **must** be green, or the result is
   `INCONCLUSIVE` (a red baseline says nothing about what the mutation did);
2. apply the mutation — exact-once replacement; a pattern that is missing or
   ambiguous is **refused**, because a mutation that silently did nothing would
   report `VACUOUS` and be misread as a gate defect;
3. run again under the same `killpg`-backed budget — red ⇒ `PROVEN`, green ⇒
   `VACUOUS`;
4. revert, guaranteed — the patch reverts in `Drop`, including on panic.

Proofs are recorded in `docs/coverage/falsifier-proofs.json`, one record per
gate: as declared only when **every** declared mutation behaved as declared (a
gate with two mutations used to be recorded by whichever ran last). A gate whose
proof is missing, older than the window, or whose inputs changed since it was
taken renders `UNPROVEN` under `--require-proofs` (a local and nightly check;
the release checks proofs in the same run, see "Where the proofs are checked").

Each record also carries what the release's verdict and the CI cost plan read:

- `run` — the CI run, attempt and job it was taken in (`GITHUB_RUN_ID`,
  `GITHUB_RUN_ATTEMPT`, `GITHUB_JOB`). A local run has none.
- `baseline` — the baseline's assertion count, seconds and environment
  fingerprint. `evidence` — per mutation, the observed outcome, the mutated
  run's assertion count, whether it timed out, its environment fingerprint and
  the seconds of each phase (baseline, rebuild of `xtask`, mutated run,
  rebuild after the revert). The phases are also printed on stderr as
  `harness: phases <gate> / <mutation>: ...`, which
  `scripts/ci/gate-costs-from-run.py` reads into `docs/perf/ci-gate-costs.json`.
- The **environment fingerprint** hashes the runner image (`ImageOS`,
  `ImageVersion`, `RUNNER_OS`, `RUNNER_ARCH`), the Rust and Go toolchains, which
  tools are on `PATH` and which service variables are set (presence only, never
  a value). It leaves out the run and the job, so two jobs on one image agree.
- `cold` — the proof carried nothing (`--all`). `toolchain`, and `reuse_digest`:
  a hash of the inputs digest, the shared verdict tree, the baseline's
  environment fingerprint and the toolchain. The shared tree is every tracked
  file but the documentation, the workflows, the release's output records and
  what only some gates read (the `xtask` code outside a gate's closure, the
  `xtask` tests, `scripts/ci/`, Go test files and, unless the gate runs
  `cargo test --test …`, the crates' `tests/` trees); a gate that reads one of
  those has it in its own inputs. `--reuse-from <dir>` adds the ledgers earlier
  release checks recorded (`scripts/ci/fetch-reuse-proofs.sh`) as candidates,
  carried on the same rule. `--plan-only` prints `prove=<n>` so a job with
  nothing to prove builds no compiler. `--verify-falsifiers --reuse` carries a recorded proof only when
  this full key matches the gate's key on this checkout and this host exactly,
  and stamps the carried record into the run (`cold: false`, `reused_from`:
  the run that took it), so `--assemble` counts it. A dispatched release check
  passes `--reuse`; a tag run and the nightly never carry (`--all`, and
  `--assemble --require-cold`).
- **Mutated runs stop at the first failure.** The falsifier runs a mutated
  gate with `SKY_HARNESS_MUTATED=1` (a baseline and a suite run have it
  removed). A mutated run only has to show the gate goes red, so the long
  bodies (`illtyped`, `illtyped-deep`, `corpus-reject`, the corpus shards,
  `shared-world`) stop taking cases after the first one that fails the gate by
  itself (a BLOCKED corpus case never stops it). The baseline checks every
  case and must report the exact assertion count, so the verdict, the count
  and the proof are unchanged.
- **The rebuild after a revert runs before the next child run.** A
  Rust-source mutation is compiled into `xtask` (and a gate may build `sky`
  under it); after the revert the harness rebuilds them before the next
  baseline or mutated run, never later. With `--no-final-rebuild` the rebuild
  after the LAST revert is skipped (the reverted source keeps a new mtime, so
  any later cargo build recompiles it); only a CI job whose later steps run no
  binary of the tree passes it
  (`workflows_parse::no_binary_runs_after_a_proof_that_skips_its_final_rebuild`).

### Incremental proofs — a proof is re-taken only when its inputs change

A full sweep re-proves every gate: each baseline and each mutated run, with an
`xtask` rebuild per Rust-source mutation. Measured locally it is over an hour,
and almost all of it re-establishes proofs nothing touched. So a local
`--verify-falsifiers` is **incremental**. Each record carries an `inputs_hash`,
the digest of everything that decides whether the proof still holds:

- the gate's **registration** — name, tier, platforms, budget, exact assertion
  count, expectation, and every mutation's id, description, target, `from` and
  `to` text;
- the **mutation targets**, byte for byte;
- the gate's **body source** — its function and the transitive closure of the
  helper items it calls in `harness/bodies.rs`, `harness/layer2.rs` and
  `main.rs` (comments stripped, so an edited comment does not force a re-proof),
  plus every `xtask` module it calls into (`crate::corpus::…` is all of
  `src/corpus/`);
- its **fixtures and scripts** — every tracked path named by a string literal in
  that closure or in those modules, and every tracked path a named script names
  in turn (one level: `conformance.sh` pulls in the `lib/*.sh` it sources and
  the suites it runs). A script's references into the toolchain (`rust/`,
  `runtime-go/`, `sky-stdlib/`, `docs/`, …) are not followed — the compiler as a
  whole is what `--all` is for;
- the **falsifier runner** (`harness/falsify.rs`, `harness/child.rs`).

Only tracked files count, by their working-tree content, so a digest is a
function of what a commit contains and CI computes the same one. The proof
ledger itself is never an input (the `coverage-ledger` gate reads it).

A run **re-proves** a gate when its digest changed, when it has no record, when
the record is not as declared or names a retired mutation, when it is out of the
window, or when either side has no digest (a legacy record, or inputs that could
not be resolved — an error always means "do the work"). Every other gate is
**carried**, and the run says so:

```
RE-RUN 2 gate(s), CARRIED 39 gate(s) (inputs unchanged since their recorded proof)
  re-run     canary: the canary is re-run by every falsifier run
  re-run     apps-ledger: its inputs changed since the proof
  carried    roundtrip: proof taken 0d ago, inputs digest unchanged
```

The canary runs in every falsifier run, whatever the selection. `--all` carries
nothing; the nightly and the release pass it, so a whole-system interaction the
digest does not model is still re-proven before a tag.
`--explain-inputs <gate>` prints a gate's input paths, its body closure and its
digest — use it to see why a gate re-proved, or to check a new gate's inputs.

The release does **not** read the committed ledger. A change to a gate's
inputs no longer needs a re-proved ledger committed before the release can be
green: the release proves every gate itself and checks those proofs in the same
run (next section). Locally, the incremental `--verify-falsifiers` is still the
last step `scripts/gates-for-change.sh` plans; committing its ledger keeps local
runs incremental, and the release's merged ledger supersedes it.

### Where the proofs are checked

A recorded proof is evidence about a **(gate, mutation)** pair, and two things
can rot it. Both are now caught, at two depths:

- **From-pattern drift, statically, per-PR.** If a mutation's `ReplaceOnce.from`
  string drifts out of its target file (a literal reworded, a `!= nil` flipped
  to `nil !=`), the recorded `PROVEN` credits a falsification that can no longer
  be reproduced. `coverage-ledger --check` asserts every proven proof's `from`
  still occurs **exactly once** in its target — a grep over the cited files, no
  build — so a drift reddens the per-PR `config-gates` job, not just a release.

- **Does-it-still-bite, deeply, nightly.** `--verify-falsifiers` actually applies
  each mutation and confirms the gate reddens. It rebuilds `xtask` per
  Rust-source mutation and runs every selected gate **twice** (baseline +
  mutated), so it is the deepest and slowest check here. It runs with `--all`
  in the nightly `falsifier-verification` job (`nightly-sweep.yml`, `--tier
  t1`) and in the release workflow's `gate-falsifiers-*` jobs, whose `--only`
  lists together cover every registered gate of every tier. Those jobs are
  generated: `xtask ci-shards --write` packs the gates by their measured proof
  cost (`docs/perf/ci-gate-costs.json`, best fit decreasing under a per-job
  cap, the PostgreSQL-service gates in their own jobs) into a marked block of
  `release.yml`, and `ci-shards --check` (in the release's `gate-corpus` job
  and in `cargo test -p xtask`) fails when the block, or a `needs:` list that
  waits on it, differs from the plan. The proof's baseline is the gate's
  verdict, so the release runs no `--tier` line. It accepts
  `--tier` / `--only` to verify one slice at a time; with neither it sweeps the
  whole registry. Locally it is incremental (above).

- **The release verdict, from the proofs of the same run.** Each release job
  that runs `--verify-falsifiers` uploads its ledger as
  `falsifier-proofs-<job>-<attempt>`. The `suite-verdict` job runs
  `xtask harness --assemble <dir>` (with `--require-cold` on a tag), and
  `release:` needs it. With
  the registry as the row source it requires, for every registered gate (the
  self-tests apart, the canary included): exactly one record from this run
  (`--run-id`, default `GITHUB_RUN_ID`; a re-run job counts at its latest
  attempt, two different jobs proving one gate are refused), as declared
  against exactly the declared mutations, taken cold on a tag (on a
  dispatched check, cold or reused on an exact full input digest), with an inputs digest
  equal to the digest `suite-verdict` computes on its own checkout of the same
  commit, a baseline with the exact assertion count, and each mutated run in
  the same environment fingerprint as its green baseline (so a run that went
  red because a tool was missing is not a falsification). A gate with no
  record is `NOT RUN`, a stale or refused record `UNPROVEN`, a falsifier that
  did not bite `FAIL`. So a release is green only if every gate was proven able
  to fail against exactly these inputs in this run. The tier lines carry no
  `--require-proofs`.

  `suite-verdict` then writes the merged ledger (`--merged-out`: the committed
  ledger with this run's accepted records laid over it), regenerates the
  coverage ledger over it (the ratchet must hold) and uploads both as
  `falsifier-proofs-merged`. A tag run pushes them to the branch
  `chore/falsifier-proofs` (`record-proofs`; Actions may not open a pull
  request here, so a maintainer opens it); for a dispatched run,
  `scripts/ci/adopt-proofs.sh <run-id>`
  lays them into the tree. The committed ledger is an output of the release.
  `workflows_parse::the_release_verdict_comes_from_the_proofs_of_the_same_run`
  fails the build if a proving job leaves `suite-verdict: needs:`, stops
  uploading its ledger, or a release tier line reads the committed ledger
  again.

## Which gates to run: the narrow set locally, the full suite at merge and release

- **Per change, locally:** `scripts/gates-for-change.sh`. It diffs against a
  base (default `origin/main`; committed, staged, unstaged and untracked paths
  all count), maps each path to the narrowest gates that exercise it, prints the
  plan and runs it (`--dry-run` prints only). For example: `runtime-go/rt/**` →
  `go test ./rt/...` + the browser tier + the Sky.Live client e2e;
  `rust/crates/project/src/spa_*` → `cargo test -p project` + the Sky.Spa e2e +
  `spa-diff-fuzz`; `rust/crates/{syntax,hir,ty,lower,codegen}/**` → the crate's
  tests + the corpus gates + coerce-floor + T2 + build-run + the example sweep +
  conformance; `docs/**` → `doc-examples.sh`; `examples/<x>/**` → roundtrip +
  `build-run --only=<x>` + the sweep. A path no rule claims is printed as
  `UNMAPPED`. The last step is always the incremental falsifier run.
- **At a merge to `main` or a release tag:** the release workflow's full suite
  (`.github/workflows/release.yml`), which must be green before the tag. It runs
  every tier — workspace tests, T1-T4, every falsifier proof with `--all`, the
  census `--check`s, the full clean-slate example sweep (build **and** run),
  build-run, conformance, verify-cli, the browser tier, every e2e script, the doc
  examples and `go test -race` — in concurrent jobs that `release:` waits on.
  Nothing is deferred to the nightly. `tests/workflows_parse.rs` fails the build
  if a `gate-*` job is disabled or drops out of `release: needs:`.

### The gate build cache

The sweep, the browser gate, the ui-showcase gate, the e2e scripts and
`build-run`'s `sky build` paths share `scripts/lib/gate-build-cache.sh`, a
content-addressed cache of built projects. The key is the compiler binary's
hash (which carries the baked embed fingerprint), the project's absolute path
and full content (everything but build output and run-time state), the `sky`
arguments and artefact paths, `go version` plus the Go env that changes codegen,
and the `SKY_*` / `CGO_*` environment. A hit restores what a **clean** build of
identical inputs stored (an APFS clone on macOS); anything else builds.

It never serves what a fresh build would not produce: a changed source file, a
rebuilt compiler, other arguments or another toolchain miss; only a `--clean`
build stores; a project with floating `[go.dependencies]` (network-resolved
"latest") is never cached; the callers still refuse a stale compiler
(`require_fresh_compiler`). `SKY_GATE_CACHE=off` disables it (the default on a
GitHub Actions runner, where each job builds a project once),
`SKY_GATE_CACHE_DIR` moves it, `SKY_GATE_CACHE_MAX_MB` (default 8192) bounds
it, oldest-used first, and nothing is stored while the disk has under
`SKY_GATE_CACHE_MIN_FREE_MB` (default 20480) free. e2e fixtures build in stable per-worktree directories
under the cache directory, because the key includes the project path.

`scripts/build.sh` no longer wipes the Go build cache on every run past 5 GB;
it wipes it only under disk pressure (over 5 GB with under 30 GB free), or past
20 GB — the policy `example-sweep.sh` already used.

## The emitted-Go identity gate (`emit-diff`)

`xtask emit-diff` (harness gate `emit-diff`, T4, `rust/crates/xtask/src/emit_diff.rs`)
proves that a compiler change emits the same Go. It builds each project twice
from one scratch path, once with a BASE `sky` and once with the tree's `sky`
(built fresh, as `config-matrix` does), and compares every text file the build
leaves, byte for byte. The projects: every example (each with its `sky.toml`
target, the hand-written split sub-projects included) and the large Sky.Spa app
of the build memory gate (`bench-gen --spa`) at N = 24 and 160 for `web:app`,
whose generated `.split` Sky sources are compared too. One assertion per
project.

- The build identity is pinned (`SKY_BUILD_COMMIT`, `SKY_BUILD_EPOCH`) and
  precompression is off for both builds. Not compared: `skybuildinfo/` (it
  names the compiler version), binary and precompressed assets, hidden files
  and the caches. The hashed wasm name `main.<hash>.wasm` is normalised.
- The gate prints which base it uses and why. It never falls back silently:
  a base it cannot get is a FAIL. The base is `--base <sky>`, else
  `SKY_EMIT_DIFF_BASE` (either must embed this tree's runtime and stdlib).
  Else, when `runtime-go/` and `sky-stdlib/` are unchanged between
  `emit_diff::BASE_TAG` and `HEAD`, it is the release binary of that tag for
  the host, fetched once and checked against the release's `checksums.txt`.
  Else it is the `BASE_TAG` compiler built with `HEAD`'s `runtime-go/` and
  `sky-stdlib/`: a `sky` binary embeds both (`rust/crates/ffi/build.rs`), so
  an older release would differ in every `sky-out/rt/` for a reason that is
  not the compiler. The gate adds a `git worktree` of the tag under
  `~/.cache/sky/emit-diff/<tag>-overlay/`, puts `HEAD`'s committed trees in
  it, builds `sky` there with its own target directory, keeps the binary
  (keyed by the trees' git ids) and removes the worktree. Uncommitted changes
  in those trees are refused, and a checkout without the tag fetches it.
  `xtask emit-diff --prepare-base` does only this step: the release job runs
  it in its own bounded step before the falsifier.
- A difference made on purpose is accepted only by an exact entry of
  `rust/crates/xtask/emit-diff-accepted.toml`: `[[accept]]` with `base_tag`,
  `project`, `file`, the exact `old` and `new` line, and a `reason` naming the
  test that proves the change. The two texts must have the same number of
  lines, and every changed line pair must match an entry. An entry that no
  compared project uses FAILS, an entry whose `base_tag` is not `BASE_TAG`
  FAILS (so the ledger empties when `BASE_TAG` moves to a release that has the
  change), and so does an entry for a project the gate does not build.
  A rule entry (`project = "*"`) is judged only by a run over every project:
  an `--only` subset notes a rule it did not use and does not fail on it.
- A Sky.Spa split output that changes in many places at once (promotion and
  signed values rewrite the generated `.split` sources and their Go) is pinned
  whole by `[[accept_file]]`: `base_tag`, `project`, `file`, `old_sha256` (the
  SHA-256 of the base's whole compared text, or `"absent"` when the base writes
  no such file), `new_sha256` (the tree's) and `reason`. It accepts the file
  only when both hashes match exactly, so one changed byte fails. Only a file
  under a `.split/` directory, or `spa-trust.json`, may be pinned this way; the
  ledger refuses any other path, so the Go of an ordinary example is always
  compared line by line. A stale or unused `[[accept_file]]` entry fails as an
  `[[accept]]` entry does. When such a file differs and no entry accepts it,
  the gate prints its first differing line, keeps both full texts under
  `~/.cache/sky/emit-diff/review/<project>/{base,tree}/` and prints the
  ready-to-paste `[[accept_file]]` entry with both hashes: read the diff, check
  each change is owned by a test, then pin it with a reason that names them.
- An FFI example with no generated surface FAILS, naming `(cd <dir> && sky
  install)`; `xtask emit-diff --install` installs every one.
  `SKY_LIVE_TESTS=skip` reports such a project as UNMEASURED, and the gate then
  misses its exact count, so a skip never passes.
- A run stops after three projects differ. `--propose <file>` compares every
  project instead and writes a ready entry (both line hashes, the first
  characters of each line, a reason to fill in) for each changed line no entry
  accepts, and a whole-file entry for a split output. The run still fails:
  read each proposal and give it the reason and the tests that own the change
  before copying it into the ledger.
- Locally, run a subset: `xtask emit-diff --only
  examples/01-hello-world,examples/09-live-counter,bench-spa-24`
  (`scripts/gates-for-change.sh` plans it for a change to `ty`, `lower` or
  `codegen`). The release job `gate-emit-diff` installs the FFI surfaces, runs
  the falsifier (a Go comment added to a line every `main.go` carries) and then
  the gate over every project.

## The canary

One gate — `canary` — is deliberately vacuous and paired with a **no-op** patch.
A correct runner must report it `VACUOUS`. Reporting `PROVEN` means the harness
applied its patch somewhere the gate never read, or is not reading the verdict
from the run it just performed — in which case every other `PROVEN` is worthless.

It is the only place a *passing* gate is the success signal, and the only
construction that catches a verifier whose every answer is "green".

## Budgets are enforced by `killpg`, not by hope

Gate bodies run in a **child process** placed in its own process group
(`process_group(0)`). On budget expiry the harness sends `SIGTERM` then
`SIGKILL` to the **group**.

This is not stylistic. Gates spawn `go build`s, servers, PTYs and browsers:

- A thread's children are not reachable as a group, so "kill the process group"
  is unimplementable from a thread — a timeout would leak a process holding a
  port into every later gate.
- An orphaned worker can write a result *after* its gate was recorded FAIL,
  corrupting a **later** gate's verdict — a wrong *green*, attributed to the
  wrong gate. Results are therefore **generation-stamped**, and a result whose
  generation does not match the gate being awaited is discarded.

Measured negative control: replacing the `killpg` with a plain `kill` of the
direct child leaves the body's `sleep 600` grandchild **alive**.

Timeouts live in the harness and never in GNU `timeout`, which is absent on
every macOS runner — the exact hole that left `conformance.sh` unbounded there.

## Wrapped verifiers emit JSON; the gate reads the file

No verifier is rewritten. Each gains a `--json <path>` mode, and the gate asserts
on the **file** — never on scraped stdout, which is where the unanchored-`grep`
class comes from.

- `scripts/conformance.sh --json <path>` writes a manifest of
  `(suite, exit_code, per-suite Sky.Test report)` and deliberately does **not**
  aggregate. It emits only values it controls and never parses JSON; a shell
  that parses its own output is how `grep -qE "0 fail"` came to match `"10 fail"`.
  The `conformance` gate aggregates in a real JSON parser.
- `scripts/verify-cli.sh --json <path> --rebuild` writes one record per entry.
  **`--rebuild` is mandatory for gate use**: without it the script only builds an
  example whose binary is missing, so it certifies whatever artefact an earlier
  run left behind, and no source mutation can falsify it.

Per-case data comes from the `Sky.Test` JSON reporter — see
[`testing.md`](testing.md#machine-readable-output-sky_test_json).

## Assertion counts are exact

Every gate pins an **exact** expected count, never a `>=`. A corpus that shrinks
is a failure with an actionable message, not a quieter green.

### A sharded gate keeps every rule per shard: the behavioural corpus

The behavioural corpus (every generated case built **and** run) outgrew one
runner. On 2026-10-14 the single `corpus` gate was killed at its 4000 s budget
near case 350 of 554, about 11.4 s of wall clock per case on a CI runner with
the Go build cache restored. A runner's cores already bound the per-case
`go build`, so the only lever that adds hardware is more runners.

It now runs as four registered gates, `corpus-1` … `corpus-4`. Shard gate
`corpus-{k+1}` runs every behavioural case whose index is `k` mod 4
(`corpus::shard_slice`, interleaved like `xtask repro --shard=I/N`, so each
shard holds part of every family). `xtask corpus --run --shard=I/N` runs one
slice by hand. Each shard is a gate of its own, so each keeps every rule above:

- **An exact count.** `bodies::corpus_shard_expected(k)` derives each shard's
  count from `CORPUS_BEHAVIOURAL_EXPECTED` (139 / 139 / 138 / 138 at 554), and
  the gate reports the number of cases that produced a verdict, so a shard that
  drops a case fails.
- **A budget per shard.** 3600 s each: about 139 cases × 11.4 s ≈ 1,590 s,
  which is 44 %. A shard reaches 50 % at about 158 cases (about 630 in all);
  add a shard before then rather than raise the budget.
- **A falsifier per shard.** Each declares `corpus-k.wrong-expected-value`
  (the `record_update` expectation) and `corpus-k.wrong-stdlib-expectation` (the
  expectation of every Family S case). Both corrupt a whole family, because a
  single-case mutation bites one shard only and leaves the others `VACUOUS`.
  `corpus::tests::every_shard_holds_the_families_its_falsifiers_corrupt` asserts
  each shard holds both families.
- **The union is the corpus.** `corpus::tests::shards_are_disjoint_and_total`
  checks the partition for many sizes, a registry test checks the shard gates'
  counts sum to the whole corpus, and `tests/workflows_parse.rs` fails the build
  if a T2 gate (a shard included) runs in no release job or no nightly leg, or
  if a shard's falsifier is proven in no release job.

The coverage ledger scores the shards as one logical gate, `corpus`, at the
strength of the **weakest** shard: the corpus counts as `Falsified` only when
every shard's falsifier is proven.

In CI each shard has its own release job (`gate-t2-corpus-1` … `-4`) and
falsifier job (`gate-falsifiers-4-1` … `-4`), and the nightly `behaviour-corpus`
job is a matrix with one leg per shard plus one for the rest of T2.

Pinning exact counts found a real discrepancy on its first run: v2 §5.4 records
conformance at **772** cases, from a static count of `Test.test` leaves. The
harness measured **770**. Both are correct about different things —
`StoreConformanceTest.sky:75` and `StoreCrudConformanceTest.sky:68` each declare
a `Test.test "setup"` leaf inside the `Err` arm of `case setup () of`, which
materialises only when the DB setup fails. The gate pins the number that *runs*.

## Concurrency

Gates run **sequentially**. Deliberate: the failure that motivated this whole
mandate is a parallel sweep spawning thousands of `xcrun` processes and
exhausting the per-uid process table (measured 2,167 of 2,472), which kills
mem-guard's ability to fork. Parallelism and the persistent semaphore belong
with the CI-topology phase, when there are measured runner numbers to budget
against.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | PASS |
| 1 | FAIL |
| 2 | usage error (including an unknown gate name — never an empty selection that passes) |
| 3 | UNKNOWN — a `NOT RUN` or `UNPROVEN` gate |
