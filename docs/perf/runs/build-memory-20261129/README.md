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

## P2: a union-find snapshot shares its slots (#350, cause 1b)

The slots of the union-find now live in chunks of 16Ki behind an `Arc`. A
snapshot (`UnionFind::clone`, taken before a trial the checker may undo)
copies the chunk pointers, and the first write to a chunk that a snapshot
still shares copies that chunk. Two new counters: `uf_clones` (snapshots
taken) and `uf_copied` (slots deep-copied, by a snapshot before P2 and by a
chunk copy after it). Same app, N = 16 / 160 / 320:

| Phase | `uf_clones` | `uf_copied`, v0.32.3 + P1 | `uf_copied`, P2 |
|---|---|---|---|
| split | 57 | 33054 at every N | 13868 at every N |
| backend | 520 | 241030 / 242246 / 243556 | 81114 / 82330 / 83640 |
| frontend | 519 | 240684 at every N | 80768 at every N |

The snapshots of this app are of small stores, a constant number at every
size, so the peak heap of every phase did not move (within 1%).

## P3: frozen ground sub-trees (#350, cause 1a)

Every maximal ground sub-tree of two or more nodes in an instantiated type is
one frozen descriptor instance, with the same postorder ids as the
node-by-node build, so `uf_slots` does not change. A new counter, `uf_frozen`,
counts the slots stored frozen:

| Phase | `uf_slots` at N = 320 | `uf_frozen` at N = 320 |
|---|---|---|
| parent | 411215 | 371297 (90%) |
| split | 123174 | 113824 (92%) |
| backend | 2941913 | 2676955 (91%) |
| frontend | 1527367 | 1232306 (81%) |

The peak heap of every phase did not move (parent 78.4 MB to 78.2 MB at
N = 320, the legs byte for byte the same). So the peak of each phase is not
set by the per-definition union-find, which a definition drops when it is
done. It is set by what the phase keeps (the world's signatures, the checked
tables, and in a leg the lowered program and its Go). The `uf_slots` and
`record_fields` growth ratios stay superlinear (3.1 to 3.7), so they are
still printed and not asserted.

## The heavier generator and the tighter process-tree bound

The v0.32.4 `--spa` app is heavier per field and per arm: an `Org` field
four aliased records deep (`Org` > `Account` > `Billing` > `Address`, and
`Org` > `Settings` > `Theme` / `Limits`), a pure arm that rewrites it at every
level, whole-model server audit arms (each with its own `auditK : Model ->
String` over six fields of every kind), and the gates build it with 16
modules. The in-process gate runs at N = 24 / 160 / 320 (the generator needs
at least 18 arms), and its baseline holds these figures (P1 + P2 + P3):

| Phase | N = 24 | N = 160 | N = 320 | growth ratio |
|---|---|---|---|---|
| parent | 54.0 MB | 72.3 MB | 109.5 MB | 3.03 |
| split | 1.5 MB | 12.8 MB | 38.9 MB | 3.31 |
| backend leg | 73.0 MB | 125.2 MB | 223.3 MB | 2.88 |
| frontend leg | 66.0 MB | 115.6 MB | 223.4 MB | 3.17 |

Linear work has the ratio 2.18 at these sizes. The byte ratchet allows 5%,
so a rise of 20% in any phase fails.

The process-tree gate, test profile `sky`, the heavier app:

| N | Tree peak | Largest processes | Wall |
|---|---|---|---|
| 1000 | 2182 MB | Go compile 2048 MB, leg `sky` 1583 / 1582 / 1500 MB | 192 s |
| 1400 | 2876 MB | Go compile 2831 MB, leg `sky` 2739 / 2238 / 1972 MB | 320 s |

The gate builds N = 1400 and bounds the tree at 3300 MB, the measured peak
plus 15%, so a rise of 20% fails. The production app of #350 peaked at
3.6 GB with a leg `sky` at 3.5 GB: the synthetic leg `sky` processes are now
2.2 to 2.7 GB, where the old app at N = 1000 had 0.66 to 0.99 GB. The bound
was measured on this Mac. The release job runs on ubuntu-latest, whose
figures for the same build can differ.
