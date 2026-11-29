# Build memory of a large Sky.Spa app: the v0.32.4 gate (issue #350)

Issue #350: a large production Sky.Spa app's release build
(`sky build --target web:app`) peaked near 5 GB and was killed on 7 GB CI
runners. v0.32.2 and v0.32.3 fixed the Go side and the process layout
(`docs/perf/runs/build-peak-20261128`). v0.32.4 makes the Sky front end grow
in proportion to the app. This run records the baseline of the gate that
measures that work, on a synthetic app, before any v0.32.4 fix.

- **code**: branch `fix/v0324-build-memory` from `6a3532d28` (v0.32.3), with
  only the gate added (the P0 commit). The compiler code is v0.32.3's, plus one
  work counter (`ty::counters::UF_STORED_SLOTS`).
- **machine**: Apple silicon Mac, 16 GB, macOS, go1.27.3, darwin/arm64,
  2026-11-29. Another agent's app builds ran on the same machine at times, so
  the wall times are a guide only.
- **app**: `xtask bench-gen --spa --fields N --arms N --modules 8 --seed 1`: a
  `Std.App` app built for `web:app`, with a Model of N fields (one of each of
  eight kinds, then seeded), N `update` arms, a nested aliased `Account`
  record (`Profile` and `Billing`, both holding an `Address`), server arms that
  also return `Nav.scrollIntoView`, whole-model server arms that fold the model
  over server data with `List.foldl`, and eight modules.

## The in-process gate (`rust/crates/sky/tests/spa_split_front_end_memory.rs`)

Peak live heap per phase (a counting global allocator, so bytes the program
holds, not RSS), `cargo test` profile (`opt-level = 2` with debug
assertions). Each phase runs the function the build runs, on the input the
build gives it. MB is 2^20 bytes.

| Phase | N = 16 | N = 160 | N = 320 | growth ratio |
|---|---|---|---|---|
| parent (`front_half_loaded` on the staged entry) | 66.8 MB | 76.6 MB | 93.7 MB | 2.74 |
| split (`spa_split::generate_with`) | 0.8 MB | 8.5 MB | 26.8 MB | 3.37 |
| backend leg front end (`front_half_errors`) | 70.4 MB | 100.6 MB | 155.0 MB | 2.79 |
| frontend leg front end (`front_half_errors`) | 63.7 MB | 91.1 MB | 146.9 MB | 3.04 |

The growth ratio is `(x(320) - x(16)) / (x(160) - x(16))`. Linear work has
the ratio 2.11 at these sizes and quadratic work about 4. The exact bytes are
in `rust/crates/sky/tests/spa_split_front_end_memory.baseline`, the absolute
ratchet the test applies (5% tolerance both ways).

Work counters, the same ratio:

| Counter | parent | backend | frontend |
|---|---|---|---|
| `uf_slots` (union-find slots stored) | 3.29 | 3.46 | 3.13 |
| `record_fields` | 3.62 | 3.67 | 3.32 |
| `occurs` | 3.52 | 3.73 | 3.58 |
| `readback` | 3.48 | 3.61 | 3.20 |
| `intern` | 3.48 | 3.62 | 3.24 |
| `goty` (lowerer Go types) | 2.08 | 2.07 | 2.07 |

Only `goty` is linear today, so the gate asserts only `goty` (bound 2.3). The
others and the byte ratios are printed and not asserted: each v0.32.4 fix that
makes one linear adds it to the asserted list. The whole test runs in about
22 s and 300 MB.

## The process-tree gate (`rust/crates/sky/tests/spa_build_tree_peak.rs`)

A full `sky build --target web:app`, sampling every 250 ms the RSS of every
process under the `sky` it starts, as `memruns/sample.sh` did for #350.

| Build | N | Tree peak | Wall |
|---|---|---|---|
| test profile `sky`, the test | 330 | 1233 MB | 29 s |
| test profile `sky`, the test | 1000 | 1864 MB | 112 s (another build ran beside it) |
| v0.32.3 release `sky`, `sample.sh` | 1000 | 1140 MB, 1154 MB | 87 s, 56 s |

At N = 1000 the largest processes of the release build are the two Go
compiles of `main` (about 1.05 GB each, one per leg, not at once) and the leg
`sky` processes (0.66 to 0.99 GB). The gate builds N = 1000 and bounds the
tree at 4.5 GB. The production app of #350 has about 330 Model fields but far
more code per arm, and peaked at 3.6 GB: the synthetic app is lighter at the
same field count, so the gate uses a larger N.

## P1: the parent no longer lowers the unsplit app (#350, cause 6)

The parent of a split build ran the whole front half of the app (lowering
and Go emit included) before the split, only to report the app's own errors
at `src/…`, and threw the Go away: each leg lowers the project it builds.
The parent now stops at the checked program (`project::front_half_checked`).
An error only the lowering finds fails a leg or the split; the build then
runs the full front half of the app and reports that error as before.

The in-process gate's `parent` phase (now `front_half_checked`):

| Phase | N = 16 | N = 160 | N = 320 |
|---|---|---|---|
| parent, v0.32.3 (`front_half_loaded`) | 66.8 MB | 76.6 MB | 93.7 MB |
| parent, P1 (`front_half_checked`) | 53.3 MB | 59.4 MB | 74.8 MB |

The other phases did not move. The baseline file holds the new figures.

A release build of each compiler at N = 1000, sampled with
`memruns/sample.sh` (every 0.25 s, the whole process tree), one warm-up run
first, then the two compilers in turn:

| Compiler | Run | Tree peak | Wall |
|---|---|---|---|
| v0.32.3 | 1 | 1140 MB | 87.0 s |
| P1 | 1 | 1138 MB | 54.0 s |
| v0.32.3 | 2 | 1154 MB | 56.1 s |
| P1 | 2 | 1231 MB | 50.4 s |

From the parent's `SKY_TIMINGS` table (run 2): the `lower + emit Go` phase
(3.71 s, RSS 252 MB to 408 MB) is gone, and the parent's peak RSS before
the split fell from 408 MB to 251 MB (739 MB to 617 MB at the end of the
split). The tree peak did not change: it is set by the legs and their Go
compiles, which P1 does not touch. On the large production app of #350, a
v0.32.3 build's phase log (`SKY_PHASE`, one sampled run) shows this phase
raising the parent's peak RSS from 1.51 GB to 3.22 GB.
