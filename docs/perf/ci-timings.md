# CI timings

Measured wall and job times of the per-commit workflow (`rust-ci.yml`) and the
release check (`release.yml`), before and after the CI speed-up of
`ci/fast-pipeline`. Every number comes from the GitHub Actions jobs API of the
run named next to it (`started_at`, `completed_at`). "Wall" is from the run's
first job created to its last job completed, so it includes the time jobs
waited for a free runner. "Span" leaves out the macOS jobs, which wait on
their own pool of at most 5 runners.

The account runs about 40 jobs at once, at most 5 of them on macOS (free
runners, no paid capacity). When several runs share them, jobs queue. Several
of the runs below shared the runners with each other and with other branches'
runs, which this table says each time.

## Before (v0.34.5)

| Run | What | Wall | Job-minutes | Slowest job |
|---|---|---|---|---|
| [51910210111](https://github.com/anzellai/sky/actions/runs/51910210111) | release check, dispatched | 68.2 min | 1269 (82 jobs) | gate-falsifiers-5, 51.2 min |
| [51918673397](https://github.com/anzellai/sky/actions/runs/51918673397) | rust-ci, PR | 73.3 min (contended) | 473 (59 jobs) | ai-train-mlx-live, 16.0 min |
| [51833268807](https://github.com/anzellai/sky/actions/runs/51833268807) | rust-ci | 31 min | 572 (58 jobs) | macos-behaviour, 21.6 min |

## After (ci/fast-pipeline)

| Run | What | Wall | Linux span | Job-minutes | Notes |
|---|---|---|---|---|---|
| [51936441066](https://github.com/anzellai/sky/actions/runs/51936441066) | rust-ci, PR #484 (workflow change: every job) | 58.1 min | 16.9 min | 387 (55 jobs; Linux 303) | the macOS jobs queued behind the release run below; ai-train-mlx-live started at minute 32 |
| [51942960322](https://github.com/anzellai/sky/actions/runs/51942960322) | rust-ci, docs-only PR (probe #488) | 13.7 min | 13.7 min | 8 jobs ran | behaviour-docs 5.0 min; about 6 min of the wall was queueing (a release run was in flight) |
| [51937659647](https://github.com/anzellai/sky/actions/runs/51937659647) | rust-ci, docs-only PR (probe #487), before the docs steps were split | 28.7 min | | | behaviour-docs ran whole (10 min); `ci-green` failed on a jq bug, fixed in 6d63ef647 |
| [51942963735](https://github.com/anzellai/sky/actions/runs/51942963735) | rust-ci, stdlib-only PR (probe #489) | 38.2 min (contended) | 38.2 min | 320 (47 jobs, macOS skipped) | jobs started as late as minute 24: the release run below and another branch's rust-ci held the runners; slowest job test-rest 12.6 min |
| [51947393413](https://github.com/anzellai/sky/actions/runs/51947393413) | rust-ci, compiler-only PR (probe #490, a `ty` change) | 21.7 min | 19.9 min | 321 (46 jobs, macOS skipped) | build-tests 5.6 min, then the 12 sky slices; they waited for runners (a full rust-ci run of #484 ran at the same time) until minute 12.8; slowest job lsp-fuzz 12.1 min |
| [51937605338](https://github.com/anzellai/sky/actions/runs/51937605338) | release check, dispatched, cold (no proof reused) | 77.9 min (contended) | | 1032 (90 jobs; 985 without verify-ci-green's 46.5 min wait) | illtyped-deep's job 14.6 min (was 51.2); proof work 15,175 s (was 21,607 s); every gate PROVEN in-run (`suite-verdict` PASS) |

## Free runners (no other run on anzellai/sky)

Taken after the second round of changes (16 sky slices, test-rest-3, five
macOS jobs, verify-ci-green at the end), with no other run of this
repository in flight.

| Run | What | Wall | Job-minutes | Notes |
|---|---|---|---|---|
| [52003501439](https://github.com/anzellai/sky/actions/runs/52003501439) | rust-ci, PR #484 (every job, macOS included) | 18.0 min | | the five macOS jobs ran at once; ai-train-mlx-live ~15 min |
| [52005899093](https://github.com/anzellai/sky/actions/runs/52005899093) | rust-ci, stdlib-only PR (probe #496) | 14.2 min | 351 (52 jobs, macOS skipped) | slowest jobs behaviour-docs 12.1 min, test-ty 12.0 min |
| [52007688907](https://github.com/anzellai/sky/actions/runs/52007688907) | rust-ci, compiler-only PR (probe #499) | 15.8 min | 357 (52 jobs) | sky slice 11 drew two 4-5 min tests and ran 8.6 min; those tests now run in a `heavy` leg |
| [52023773742](https://github.com/anzellai/sky/actions/runs/52023773742) | rust-ci, compiler-only PR (probe #499), with the heavy leg | 16.1 min | 372 (53 jobs) | 53 jobs is more than the ~40 that run at once: sky slice 14 waited until minute 7.3 for a runner, then ran 8.5 min |
| [52020840556](https://github.com/anzellai/sky/actions/runs/52020840556) | rust-ci, PR #484 (every job) | 24.0 min | 423 (58 jobs) | the five macOS jobs each 10-14 min; macos-determinism waited until minute 9.8 for a macOS runner |

The version bump of v0.35.1 changes `Cargo.lock`, so until main has saved
caches for it, a pull request's release builds are cold (build-perf-2's
compiler build: 141 s here, 2.4 min warm; 14.6 min on the slow runner of
#500).

## The floor on free runners

A run cannot be shorter than its job-minutes over the runners it gets at
once. The release check is now about 985 job-minutes of work: over about 35
Linux runners that is about 26 minutes, cold, with nothing else running. The
macOS lane (5 runners) holds about 80 minutes of jobs in the release, so it
needs at least about 16 minutes. The per-commit Linux jobs are about 303
job-minutes, about 9 minutes over 35 runners; their critical path (the test
archive, then a test slice) is about 13 minutes, so a full rust-ci run with
the runners free ends in about 14 to 17 minutes, as run 51936441066's Linux
span shows.

When a release check and a pull request run share the runners, both are
slower: the measured runs above were all taken that way.

## Compiler-only pull request under 15 minutes (ci/pr-under-15)

The v0.35.1 baseline and three probe runs of one compiler-only change (a comment in
`rust/crates/ty`), each with no other run of this repository in flight.
"Wall" is from the run's creation to its last job.

| Run | Change on top of v0.35.1 | Wall | Job-minutes | Slowest job |
|---|---|---|---|---|
| [52023773742](https://github.com/anzellai/sky/actions/runs/52023773742) | none (v0.35.1 baseline) | 16.1 min | 372 (53 jobs) | sky slice 14, 8.5 min after waiting until minute 7.2 |
| [52124894297](https://github.com/anzellai/sky/actions/runs/52124894297) | 12 sky slices + 4 heavy legs, stripped test archive | 14.6 min | 347 (52 jobs) | sky slice 11, 8.0 min |
| [52127264067](https://github.com/anzellai/sky/actions/runs/52127264067) | + 13 slices, archive crates built with `debug=0` | 15.1 min | 359 (53 jobs) | test-ty, 14.5 min (one 763 s test) |
| [52130100324](https://github.com/anzellai/sky/actions/runs/52130100324) | + that test checks its programs on one worker per core | 14.4 min | 358 (53 jobs) | test-sky-heavy 1, 9.4 min (a runner that took 176 s to download a 90 MB artifact) |

What each change did, measured in these runs:

- The sky test archive was 844 MB of zstd holding 4.0 GB of binaries, 90 %
  of it DWARF. Stripped of debug sections it is 90 MB (3793 MiB to 352 MiB
  of binaries); a leg extracts it in under 1 s (8-15 s before, 190 s on one
  runner). `build-tests` builds in 3 min 27 s with `debug=0` for the
  workspace crates, against 5 min 5 s with full debug info in run
  52124894297, and the archive step after it relinks nothing (0.13 s).
- The sky tests measured at 140 s or more run in `test-sky-heavy` (4 legs);
  every other sky test runs in 13 slices. The longest leg went from 430 s of
  test time to 293 s.
- `checker_diagnostics_match_owned_schemes` alone took 520-763 s and set
  `test-ty`'s length (up to 14.5 min). Checked on one worker per core, test-ty
  took 7.9 min.

What still sets the wall on a free runner: `build-perf-2` (9.6-13.7 min,
three repetitions of the web:app build measure, which scale with the
runner), `config-gates-2` (the shared-world gate, about 9.5 min after a
3 min compiler build), `lsp-fuzz` (the Neovim parity gate) and `test-ty-2`
(the ty integration test binaries, run one after another by `cargo test`),
each 10-13.7 min. A runner with slow disk or network adds minutes to
whichever job draws it.
