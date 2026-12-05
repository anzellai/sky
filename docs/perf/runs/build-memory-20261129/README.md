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
- **machine**: a developer workstation (arm64), go1.27.3, darwin/arm64,
  2026-11-29. Other builds ran on the same machine at times, so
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
was measured on the developer workstation. The release job runs on ubuntu-latest, whose
figures for the same build can differ.

## v0.32.5 P0: the census counters and the emitted-Go identity gate

v0.32.5 changes how the type layer stores types (#350 causes 1, 3 and 5).
Before any of it, P0 adds the counters that measure those causes and a gate
that proves the emitted Go does not change.

The counters (`rust/crates/ty/src/counters.rs`) count in payload units: 1 plus
the number of children, per node, so `Int -> Int` is 5 and a record of n
fields is n + 1 at its own node.

| Counter | What it counts |
|---|---|
| `decl_nodes` | payload of the scheme trees each built world's declaration core holds (cause 3) |
| `body_table_nodes` | payload of each def body table built (cause 5) |
| `sig_materialised_nodes` | payload of the owned types the lowerer builds from a world signature |
| `infer_runs` | executions of a def's lowering-path body inference |
| `uf_peak_slots` | the most slots one union-find store held (a gauge, per phase) |
| `infer_max_per_def` | the most body inferences of one def (a gauge, per phase) |

`rust/crates/skydb/tests/census_counters.rs` pins each on a tiny program with
a known count. The in-process gate prints them per phase and asserts none of
them yet: the phase that makes one linear asserts it. The baseline on the developer workstation
(N = 24 / 160 / 320, fields = arms = N, 16 modules, P0 tree = v0.32.4 plus the
counters):

| Counter | parent | split | backend | frontend |
|---|---|---|---|---|
| `decl_nodes` | 185887 / 409873 / 859717 (3.01) | 0 | 196529 / 638157 / 1535641 (3.03) | 196945 / 710561 / 1771207 (3.07) |
| `body_table_nodes` | 0 | 519 / 791 / 1111 (2.18) | 27244 / 79316 / 181739 (2.97) | 13280 / 36133 / 73258 (2.62) |
| `sig_materialised_nodes` | 0 | 0 | 0 | 0 |
| `infer_runs` | 0 | 25 / 25 / 25 | 790 / 1144 / 1562 (2.18) | 465 / 651 / 869 (2.17) |
| `uf_peak_slots` | 2144 / 95761 / 332153 (3.53) | 1965 / 93860 / 328755 (3.56) | 2144 / 95761 / 332153 (3.53) | 4051 / 138002 / 462877 (3.43) |
| `infer_max_per_def` | 0 | 1 | 1 | 1 |

Linear work has the ratio 2.18. `decl_nodes` grows superlinearly (3.0, about
N² once the constant stdlib part is taken off), as cause 3 predicts: every
whole-model signature holds its own expanded `Model`. `uf_peak_slots` grows
about N² too: one def's union-find holds a whole `Model` per whole-model use.
`sig_materialised_nodes` is 0 because no def of this app has a numeric shape;
the later lowerer change counts what it materialises in the same counter.
Each def is inferred at most once per phase.

`xtask bench-gen --distinct-types` gives each payload builder (`stampK`,
`auditK`) its own type, `Model -> { outK : String }`, so a store that shares
equal types cannot pass a growth bound just by sharing one signature. Without
the flag the output is byte for byte as before (a digest test in
`bench_gen.rs`).

`xtask emit-diff` (the harness gate `emit-diff`, `docs/tooling/gate-harness.md`)
builds every example and this app at N = 24 and 160 for `web:app` with a base
compiler and with the tree's compiler, and fails on any byte of difference in
the emitted Go or the `.split` Sky sources. On the developer workstation, against the v0.32.4
release binary: `01-hello-world`, `09-live-counter`, `20-cli-counter` and the
app at N = 24 are identical; with the gate's falsifying mutation applied (a Go
comment on a line every `main.go` carries), each differs at that line.

## P2a + P2b: schemes in a hash-consed store (cause 3)

A world's scheme channels now point into one hash-consed store per channel
set (`ty::declstore`; the declaration channels in the core, the body-derived
channels in the shell). The store is canonicalised as the last step of each
build, so equal worlds have equal node arrays and backdating still holds. Same
workstation, same sizes:

| Counter | parent | split | backend | frontend |
|---|---|---|---|---|
| `decl_nodes` | 27487 / 28031 / 28671 (2.18) | 0 | 27814 / 29137 / 30723 (2.20) | 27736 / 29221 / 31011 (2.21) |
| `sig_materialised_nodes` | 0 | 0 | 30373 / 420159 / 1272197 (3.19) | 17616 / 269694 / 743862 (2.88) |

`decl_nodes` is linear and is now asserted by the in-process gate (bound 2.3).
`sig_materialised_nodes` now counts every declared signature the lowerer
rebuilds from the store (once per def); it stays superlinear until the
lowerer reads a signature spine without rebuilding it (P2d). The peak heap
fell in every phase except `split` (unchanged): parent 50 / 58 / 78 MB (was 54
/ 72 / 109), backend 67 / 117 / 214 MB (was 72 / 125 / 223), frontend 60 / 100
/ 185 MB (was 65 / 115 / 223). The gate's baseline was lowered to these
figures. `emit-diff` on `01-hello-world`, `09-live-counter`, `20-cli-counter`
and the app at N = 24 is identical against v0.32.4.

## P2c: instantiation reads the store (cause 3)

Inference instantiates a declared scheme straight from the store
(`Infer::instantiate_sig`): the walk visits the nodes in the order the owned
walk visits them, makes a fresh variable for each `any` occurrence, keeps a
record's fields in declaration order, and freezes a ground sub-tree from the
ground count the store keeps per node. The descriptor of a ground node is
built once per inference run, keyed by the store node. No scheme is cloned
on the instantiation path any more. A kernel scheme's `()` parameters are
relaxed during the walk, not by a rewritten copy.

Same workstation, same sizes: every counter of P2b is unchanged (`uf_peak_slots`
parent and backend 2144 / 95761 / 332153, frontend 4051 / 138002 / 462877;
`sig_materialised_nodes` backend 30373 / 420159 / 1272197, frontend 17616 /
269694 / 743862), as a change that allocates the same variables must leave
them. Peak heap: parent 50 / 58 / 78 MB, backend 67 / 122 / 229 MB, frontend
60 / 103 / 194 MB.

The P2b baseline was under what P2b measures on a fresh build: the same
in-process run with the owned instantiation restored (a one-line A/B in
`instantiate_sig`) gives backend 229 MB and frontend 196 MB at N = 320, over
the P2b baseline of 214 and 185 MB. So the baseline is reset to the P2c
figures above, which are the P2b figures or lower. `emit-diff` on
`01-hello-world`, `09-live-counter`, `20-cli-counter` and the app at N = 24 is
identical against v0.32.4.

## P2d: the lowerer reads a signature spine (cause 3)

The lowerer no longer rebuilds each def's declared signature. `ty::SigSpines`
reads it as a spine, the def's parameter types and the type after them, and
materialises each distinct stored node it is asked for once per lowering, so
`Model` is one allocation that every def taking or returning it shares. A
spine asks for disjoint parts of its scheme (never the arrow nodes), so the
lowering materialises no more than the owned schemes of the defs it reads,
which is what v0.32.4's owned world held for them (`sigspine.rs` tests assert
it). A def with a numeric shape rebuilds its own signature once and splits it
without a copy. `lower_def` borrows the declared result instead of cloning it.

Same workstation, same sizes:

| Counter | backend | frontend |
|---|---|---|
| `sig_materialised_nodes` | 8518 / 57670 / 100298 (1.87) | 6681 / 55833 / 98461 (1.87) |
| `sig_materialised_nodes`, `--distinct-types` | 8530 / 57784 / 100532 (1.87) | 6681 / 55833 / 98461 (1.87) |
| `decl_nodes`, `--distinct-types` | 27834 / 29327 / 31113 (2.20) | 27756 / 29411 / 31401 (2.20) |
| `uf_peak_slots` | 2144 / 95761 / 332153 (3.53) | 4051 / 138002 / 462877 (3.43) |

Before P2d, `sig_materialised_nodes` was 30373 / 420159 / 1272197 (3.19) in
the backend and 17616 / 269694 / 743862 (2.88) in the frontend. It is now
linear and asserted by the in-process gate (bound 2.3), on the plain app and
on the app with `distinct` payload types, where `decl_nodes` is asserted too
(parent 2.18, backend 2.20, frontend 2.20). `uf_peak_slots` is unchanged: it
is cause 1 (1d), not this phase. Peak heap: backend 67 / 109 / 186 MB (was
67 / 122 / 229), frontend 60 / 95 / 171 MB (was 60 / 103 / 194), parent and
split unchanged. The baseline is lowered to these figures. `emit-diff` on
`01-hello-world`, `09-live-counter`, `20-cli-counter` and the app at N = 24 is
identical against v0.32.4.

## P1: a def's result and signature in its own table (cause 5a)

A def's body table kept its result type and its full signature as owned trees
beside the hash-consed table, so a whole-model def held its `Model` once in
the table and again in the result. Both are now references into the def's
own table. Same workstation, same sizes:

| Counter | split | backend | frontend |
|---|---|---|---|
| `body_table_nodes` | 525 / 797 / 1117 (2.18) | 29346 / 81778 / 184606 (2.96) | 14160 / 37031 / 74156 (2.62) |
| `infer_max_per_def` | 1 | 1 | 1 |

`body_table_nodes` rises a little (the result and the signature are now in the
table, which the counter measures) and stays superlinear: each def's table
still holds its own `Model` (P3). Every other counter is unchanged. Peak heap:
backend 66 / 87 / 114 MB (was 67 / 109 / 186), frontend 59 / 78 / 116 MB
(was 60 / 95 / 171), parent and split unchanged. The baseline is lowered to
these figures. `emit-diff` on `01-hello-world`, `09-live-counter`,
`20-cli-counter` and the app at N = 24 is identical against v0.32.4.

## P3: one type table for every def of a lowering (cause 5)

A build that drops its database after the lowering (the CLI build, each
Sky.Spa leg) now lowers one-shot (`LowerConfig::one_shot`): each reachable
def is inferred once without the `infer` memo (`TyDb::body_types_one_shot`),
its table is re-interned into one lowering-wide builder in DefId order
(`ty::BodyTableIntake`) and dropped, and the builder is frozen into one table
that every def's `BodyTypes` points into. A def's expression and local maps
are the same; only the table behind them is shared, so `Model` is one record
node for the whole lowering. The LSP, the Sky.Spa split (which reads the
parent's `infer` memo) and `front_half_loaded` keep the memo.
`body_table_nodes` now counts the tables a build keeps: each memo table
once (a def whose types were pinned used to count twice), or the one shared
table of a one-shot lowering. Same workstation, same sizes:

| Counter | split | backend | frontend |
|---|---|---|---|
| `body_table_nodes` | 525 / 797 / 1117 (2.18) | 9313 / 18057 / 28123 (2.15) | 6441 / 15121 / 25278 (2.17) |
| `body_table_nodes`, `--distinct-types` | 545 / 987 / 1507 (2.18) | 9333 / 18247 / 28513 (2.15) | 6441 / 15121 / 25278 (2.17) |
| `infer_max_per_def` | 1 | 1 | 1 |

Before P3 (after P1), `body_table_nodes` was 29346 / 81778 / 184606 (2.96)
in the backend and 14160 / 37031 / 74156 (2.62) in the frontend. It is now
linear and asserted by the in-process gate (bound 2.3) on the plain app and
on the app with `distinct` payload types, and the gate asserts that the
split and both legs infer each def at most once. `goty` is unchanged (the
lowerer maps the same types). `uf_peak_slots`, `readback`, `record_fields`
and `owned_rebuild` are unchanged: they are the per-def inference (cause 1,
1d), not the tables it leaves. Peak heap: backend 65 / 85 / 110 MB (was
66 / 87 / 114), frontend 59 / 77 / 116 MB (was 59 / 78 / 116), parent and
split unchanged. The heap peak of a leg is set by the inference of its
largest def and the lowered program, not by the kept tables, so the drop is
small. The baseline is lowered to these figures. `emit-diff` on
`01-hello-world`, `09-live-counter`, `20-cli-counter` and the app at N = 24 is
identical against v0.32.4.

## 1d / 1c: a ground type is one slot per use (cause 1)

Each use of a ground type (a declared type with no variable) stored one
union-find slot per node, so a def whose N uses each take an N-field `Model`
held about N² slots (`uf_peak_slots`, ratio 3.53). An instance now keeps its
logical ids but stores only its root: the interior ids are a frozen range of
virtual ids, read as the frozen node each stands for, and stored only when
something writes one (a thaw, counted in `uf_thawed`). Read-back and the
variable walks of generalisation read a frozen node straight from its
descriptor. Two classes holding equal frozen sub-trees (a frozen node, or one
read one level whose children are, class by class, its own children) unify by
linking their roots (`uf_ground_links`); the dropped side's interior is a run
matched by offset to the kept side, linked into its class on first exposure,
so every class, type, error and obligation is the one a node-by-node unify
gives (the `infer_readback_tests` differential, ranges and links on and off,
on every corpus and example def and the whole `World`, plus a seeded property
test of random ground shapes). The earlier finding (P3 froze 81-92% of the
slots and no phase peak moved) was the frozen slots still being stored one
per node.

Same workstation, same sizes:

| Counter | parent | split | backend | frontend |
|---|---|---|---|---|
| `uf_peak_slots` | 734 / 5439 / 9851 (1.94) | 1101 / 6703 / 13010 (2.13) | 1715 / 26567 / 45822 (1.77) | 2094 / 26572 / 45827 (1.79) |
| `uf_peak_slots`, `--distinct-types` | 750 / 5439 / 10163 (2.01) | 1101 / 6855 / 13322 (2.12) | 1715 / 26567 / 45822 (1.77) | 2094 / 26572 / 45827 (1.79) |
| `uf_slots` | 9103 / 39942 / 71970 (2.04) | 4510 / 10343 / 16650 (2.08) | 102847 / 278812 / 461229 (2.04) | 83537 / 355736 / 625129 (1.99) |
| `uf_thawed` | 1700 / 14066 / 25214 (1.90) | 1140 / 3645 / 6056 (1.96) | 17788 / 43588 / 70920 (2.06) | 12614 / 44712 / 75059 (1.95) |

Before (P3), `uf_peak_slots` was 2144 / 95761 / 332153 (3.53) in the parent and
the backend, 1965 / 93860 / 328755 (3.56) in the split and 4051 / 138002 /
462877 (3.43) in the frontend. It is now asserted linear (bound 2.3) in every
phase, on the plain app and on the app with `distinct` payload types. The
largest union-find of a leg is now the generated model codec def
(`spaSsrModelJson_`), not `update`. `uf_frozen` (nodes of the frozen instances,
not slots) stays about N²: those nodes are no longer stored. Peak heap: parent
50 / 53 / 59 MB (was 50 / 58 / 78), frontend 59 / 77 / 105 MB (was 59 / 77 /
116), split and backend unchanged. The baseline is lowered to these figures.

## C2: a ground descriptor is a DAG shared by the check (cause 1)

On the app with `--distinct-types` (and `--point-free`), each of the N
builders has a signature of its own that inlines `Model`. A ground descriptor
was a flat list of the expanded nodes, one per signature, so the parent phase
built N copies of `Model` and its peak grew 50 / 60 / 89 MB. A descriptor is
now a DAG: one node with its children as shared sub-descriptors, hash-consed
by the exact node (names as written, record fields in stored order). An
instance keeps the flat postorder ids, found by offset (`locate`), so every
id, frozen range and ground link is unchanged. A check and a one-shot
lowering open one descriptor cache (`ty::ground_shape_scope`) for all their
inference runs. It keys a declaration-store node by `SigKey` only for a store
it keeps alive, and it is dropped at the end. A ground instance too large for
the id space is now a diagnostic, not the id-limit panic.

New counter `ground_shape_nodes`: cumulative payload units of the descriptor
nodes allocated. `owned_rebuild` is split into `scheme_rebuild` (from the
scheme store) and `body_rebuild` (from body tables). `uf_frozen` is a logical
count (ids of frozen instances), not storage. Same workstation, same sizes:

| Counter | parent | split | backend | frontend |
|---|---|---|---|---|
| `ground_shape_nodes` | 1084 / 1900 / 2860 (2.18) | 1763 / 2035 / 2355 (2.18) | 17981 / 22769 / 28469 (2.19) | 16790 / 22582 / 29490 (2.19) |
| `ground_shape_nodes`, `--distinct-types` | 1104 / 2090 / 3250 (2.18) | 1783 / 2225 / 2745 (2.18) | 18021 / 23149 / 29249 (2.19) | 16798 / 22658 / 29646 (2.19) |
| `ground_shape_nodes`, `--point-free` | 1104 / 2090 / 3250 (2.18) | 1783 / 2225 / 2745 (2.18) | 17896 / 21286 / 25444 (2.23) | 16685 / 20909 / 26075 (2.22) |
| `scheme_rebuild` | 171816 / 937464 / 2603437 (3.18) | 5775 / 19478 / 31246 (1.86) | 360744 / 4366975 / 13671637 (3.32) | 292779 / 2416961 / 6629873 (2.98) |
| `body_rebuild` | 37 / 71 / 111 (2.18) | 551 / 5688 / 10099 (1.86) | 90102 / 2157672 / 7180014 (3.43) | 42690 / 1275638 / 4031880 (3.24) |

`ground_shape_nodes` is asserted linear (bound 2.3) in every phase on all
three shapes. A unit test pins the cause: one inference run instantiating
K distinct `Model -> { outK : String }` signatures allocated 2010 payload
units at N = K = 30 with the flat descriptor (bound 4 × (N + K) = 240), and
is within the bound now. `scheme_rebuild` and `body_rebuild` are printed, not
asserted (C3 to C5). Peak heap, parent phase:

| Shape | before (MB) | after (MB) |
|---|---|---|
| plain | 50 / 53 / 59 | 50 / 53 / 57 |
| `--distinct-types` | 50 / 60 / 89 | 50 / 53 / 58 |
| `--point-free` | 50 / 60 / 89 | 50 / 53 / 58 |

The other phases are unchanged within 2 MB. The baseline adds
`distinct-parent` and `pointfree-parent`, and the plain parent at N = 320 is
lowered to the new figure. The whole in-process gate ran in 74.8 s before and
72.8 s after.

## C3: one table per one-shot lowering and per check, read once (causes 1, 3 and 5)

A frozen ground node is read back into a table once per table, not once per
read: `GroundShape::intern_memo` walks a descriptor node once and keeps its
reference with the descriptor (`ReadBackTarget`). A one-shot lowering reads
every def straight into its one table (`TyDb::body_types_into`): no def has a
table of its own and nothing is re-interned. The checker reads every def's
recorded types into one table for the check. A def's result and signature are
read by reference, not interned from owned trees. The annotation pins of the
lowering view refine by reference. Pass 2 expands each alias application into
the declaration store once per module (`World::expand_in_store`), so N
signatures that name `Model` no longer intern N copies of it.

`record_fields` is split into `record_clones` (field maps copied: a `content`
clone, a row folded in by `normalize_record`, a frozen record thawed into a
map) and `record_compares` (field pairs unified or linked). The interning of
the lowerer's Go-type memo keys (`lower::goty`'s `GotyCache`) is counted apart
as `goty_keys`: the lowerer's work, not the type layer's. Same workstation, same sizes:

| Counter | parent | split | backend | frontend |
|---|---|---|---|---|
| `intern` before | 113314 / 381541 / 947747 (3.11) | 1024 / 10137 / 18136 (1.88) | 335248 / 4696575 / 14839332 (3.33) | 228082 / 2007450 / 5413629 (2.91) |
| `intern` | 62414 / 74102 / 86672 (2.08) | 358 / 2571 / 4630 (1.93) | 79186 / 118883 / 162703 (2.10) | 72257 / 111285 / 153227 (2.07) |
| `goty_keys` | 0 | 0 | 141247 / 2801103 / 8936437 (3.31) | 76434 / 960174 / 2473124 (2.71) |
| `readback` before | 5848 / 30690 / 71056 (2.62) | 2322 / 9052 / 15327 (1.93) | 67380 / 251877 / 608788 (2.93) | 48875 / 154896 / 286203 (2.24) |
| `readback` | 5848 / 30690 / 71056 (2.62) | 1997 / 5311 / 8656 (2.01) | 63667 / 238606 / 578415 (2.94) | 46923 / 147757 / 274163 (2.25) |
| `record_clones` | 4608 / 50836 / 125011 (2.60) | 933 / 7223 / 18275 (2.76) | 29102 / 296048 / 913084 (3.31) | 28411 / 241674 / 445032 (1.95) |
| `record_compares` | 1660 / 17271 / 33538 (2.04) | 243 / 2173 / 6797 (3.40) | 6457 / 24122 / 50530 (2.49) | 5639 / 26010 / 45334 (1.95) |
| `occurs` | 5711 / 34908 / 81810 (2.61) | 2786 / 78179 / 271819 (3.57) | 66307 / 449195 / 1394522 (3.47) | 58344 / 566315 / 1767056 (3.36) |

`intern` is now linear and asserted by the in-process gate (bound 2.3) on the
plain, `--distinct-types` and `--point-free` apps (the same figures within
0.5% on the other two shapes). Before C3 the type layer interned each def's
`Model` once per def (the frozen sub-tree walked as a tree, the result and
signature interned from owned trees, each def table re-interned into the
lowering's table), and each annotation's expanded `Model` into the store.
`goty_keys` is the lowerer interning an owned type per `go_ty` call (each
record node rebuilt per def); it is the Go-type cache work of C4 and is
printed, not asserted.

`readback`, `record_clones`, `record_compares` and `occurs` are printed, not
asserted. They are not linear, and C3 does not make them linear. The cause,
measured with call-site probes at N = 320: a def that reads a field of the
model or updates it (`stampK model = … model.f5`, a handler's
`{ m | session = … }` passed to `update`) exposes an interior id of the frozen
`Model`, and `expose_ground_id` (1d) thaws each frozen ancestor into a map of
its field ids, so the def's `Model` class is no longer a frozen root. Its
read-back then walks every field once per def (backend: 449 k of the 578 k
frames are table read-back frames, the largest share in the generated
handler defs `saveKHandlerInner_`, `auditKHandlerInner_`, `foldKHandlerInner_`;
parent: the `stampK` / `auditK` defs, about 340 frames each), and the thaw and
the read-back copy the field map (backend `record_clones` by call site: thaw
on exposure 237 k, read-back `content` 319 k, the generic unify 81 k). With N such defs the
work is N × |Model|. An attempt to read a field access through the descriptor
without thawing changed nothing, because the exposure rule thaws the record
on the next use of the field id; making these linear needs a frozen root to
survive the exposure of its interior ids (or a record content shared between
defs), a change to the 1d soundness rule that C3 does not make.
`record_compares` in the split and the backend is the handlers' record
unifications: a non-frozen `{ m | … }` record against a frozen `Model` is not
a 1c link (its children are another instance's interior ids, not its own),
so it is unified field by field; 1c does not cover that equal ground pair.

`occurs` attribution at N = 320 (a one-off probe, not a counter): backend
1394522 steps are 361656 frozen nodes (no children), 728967 ordinary stored
roots and 303899 thawed interior ids; 767913 of the steps are fields pushed by
record nodes. Frontend: 233741 frozen, 731278 ordinary, 802037 thawed;
1119553 record fields. Split: 264403 of 271819 steps are thawed interior ids
and 249120 are record fields. So the occurs walk is dominated by the record
nodes the thaws above create.

Peak heap is unchanged within 1 MB in every phase and shape (parent 50 / 53 /
57 MB, split 1 / 12 / 38, backend 65 / 85 / 109, frontend 59 / 77 / 105). The
whole in-process gate ran in 67.7 s (C2: 72.8 s).

## C3b: a frozen node is never thawed, and occurs bounds (cause 1)

A frozen node stays frozen when an interior id is used (doc 06, "A frozen
node is never thawed"), and the occurs check prunes by a bound per root
(doc 06, "Occurs bounds"). `readback`, `record_clones`, `record_compares` and
`occurs` are now asserted linear (bound 2.3) in every phase of the plain,
`--distinct-types` and `--point-free` apps. Same workstation, N = 24 / 160 / 320:

| Counter | parent | split | backend | frontend |
|---|---|---|---|---|
| `readback` | 4778 / 18041 / 33764 (2.19) | 1458 / 2748 / 4268 (2.18) | 50933 / 132169 / 227559 (2.17) | 40632 / 114685 / 201645 (2.17) |
| `record_clones` | 1977 / 15659 / 27519 (1.87) | 26 / 60 / 96 (2.06) | 11685 / 65493 / 109113 (1.81) | 17245 / 168702 / 287020 (1.78) |
| `record_compares` | 1633 / 15957 / 28350 (1.87) | 159 / 486 / 866 (2.16) | 5965 / 17907 / 30460 (2.05) | 5562 / 24177 / 41398 (1.93) |
| `occurs` before the bounds | 4262 / 11242 / 19606 (2.20) | 1756 / 3111 / 4687 (2.16) | 61396 / 316603 / 934135 (3.42) | 49669 / 303803 / 920275 (3.43) |
| `occurs` | 2774 / 7325 / 12744 (2.19) | 1782 / 2921 / 4249 (2.17) | 41478 / 83527 / 132404 (2.16) | 29429 / 64638 / 105707 (2.17) |

The superlinear `occurs` before the bounds was the generated whole-model wire
codec `spaModelWireFields_` in each leg: `SpaCodec_.object (\w0 … wN ->
{ … })` and N `|> SpaCodec_.field` steps, each binding a fresh variable to
the rest of the constructor's N-arrow chain (701871 of the 934135 backend
steps at N = 320 were walks of more than 64 nodes). With the bounds the walk
stops at the chain's first node, whose bound is below the fresh variable's
level. `occurs` includes the steps that lower bounds (`lower_hi`).

`scheme_rebuild`, `body_rebuild`, `dictkey`, `goty_keys` and `uf_frozen`
stay printed, not asserted (`uf_frozen` counts logical ids, not storage).

Peak heap is unchanged within 1 MB (parent 50 / 53 / 57 MB, split 1 / 12 /
38, backend 65 / 85 / 109, frontend 59 / 77 / 105): the bound fits in the
padding of `Slot::Root`, which stays 64 bytes. The whole in-process gate ran
in 75.5 s (C3: 67.7 s). The red run of the same gate on the same tree just
before the bounds took 73.3 s, so most of the difference is run to run
noise on the developer workstation; the debug build also checks each pruned occurs answer
against the whole walk.

## C4: the lowerer keeps Go types, not Sky types (causes 3 and 5)

Wall time first. C3b reported the in-process gate at 75.5 s against 67.7 s at
C3. The same gate built at `ec4274094` (C3) and at `46d38a649` (C3b), run three
times each, alternating, on one workstation: medians 81.5 s and 81.6 s (71.6 / 81.5 /
83.7 s and 71.7 / 83.0 / 81.6 s). There is no slowdown. Another process used
the CPU at times, so the absolute times move between runs.

The lowerer mapped each def's types to Go one def at a time, and each def
rebuilt the parts it shares with other defs: each record node of the one
table once per def (`goty_ref`), the inferred parameter and result types of
each def for the row-polymorphism flags, each callee's parameter and result
types at every call site (`goty_in`, an owned `Model` interned as a memo key
each time), and the type of each fold closure (`closure_elem_positions`).
Now (doc 07 §3.1):

* `GoMemo`, one per lowering, holds the Go type of each record node of a
  body table per module, of each signature leaf per module, and of each
  def's parameter and result slot per module. The other table nodes are still
  mapped per def and dropped with it.
* `def_param_tys` / `def_result_tys` hold sources (`TySrc`: a spine part, a
  body table reference, a small built type), not owned types. The row
  polymorphism flags and the fold closure positions read table references.
* A signature part is split at a tuple and an application (`ty::SigPart`),
  so a distinct result over `Model` shares its `Model` leaf.

New counters: `body_rebuild_retained` (nodes of owned types rebuilt from a
body table and kept for the lowering) and `body_rebuild_transient` (the rest of
`body_rebuild`). New shape: `xtask bench-gen --tuple-results`
(`stampK : Model -> ( Model, { outK : String } )`), in the gate with the
`tuple-parent` ratchet. Same workstation, N = 24 / 160 / 320:

| Counter | backend before | backend after | frontend before | frontend after |
|---|---|---|---|---|
| `goty_keys` | 141247 / 2801103 / 8936437 (3.31) | 50481 / 387004 / 726951 (2.01) | 76434 / 960174 / 2473124 (2.71) | 42760 / 356793 / 677887 (2.02) |
| `body_rebuild` | 61278 / 1283492 / 4267689 (3.44) | 5366 / 27398 / 46324 (1.86) | 32478 / 649298 / 2003113 (3.19) | 4892 / 33032 / 57216 (1.86) |
| `body_rebuild_retained` | 290 / 1998 / 3463 (1.86) | 0 / 0 / 0 | 197 / 1905 / 3370 (1.86) | 0 / 0 / 0 |
| `sig_materialised_nodes` | 6047 / 45488 / 79568 (1.86) | 2486 / 15331 / 26461 (1.87) | 5015 / 44456 / 78536 (1.86) | 1846 / 14691 / 25821 (1.87) |
| `goty_keys`, `--tuple-results` | 144030 / 3220478 / 10510479 (3.37) | 50055 / 375426 / 706296 (2.02) | 75653 / 1023182 / 2744735 (2.82) | 41932 / 343191 / 653765 (2.03) |
| `sig_materialised_nodes`, `--tuple-results` | 7088 / 182834 / 591294 (3.32) | 2379 / 13168 / 22654 (1.88) | 4775 / 39867 / 70387 (1.87) | 1727 / 12414 / 21780 (1.88) |

The "before" column is the red run of the new assertions on `46d38a649`.
`goty_keys`, `body_rebuild`, `body_rebuild_retained` and
`body_rebuild_transient` are now asserted linear (bound 2.3) in every phase on
the plain, `--distinct-types`, `--point-free` and `--tuple-results` apps. On
these apps the retained part was already linear before (the kept owned types
were small inferred results); it is now zero. The gate also checks that each
leg lowers once, one-shot (`lower::lowerings`).

A first version kept every node memo for the whole lowering and raised the
backend peak at N = 320 from 109 to 119 MB. Only the record nodes are now kept
for the lowering. Peak heap (MB, N = 24 / 160 / 320): backend 65 / 85 / 108,
frontend 59 / 76 / 102, split 1 / 12 / 38 (point-free and tuple results
1 / 14 / 43), parent 50 / 53 / 57 to 58. All within the ratchet; the baseline
adds `tuple-parent`. The whole gate (four shapes now) ran in 87.1 s; the three
shapes of before took 65.6 s of it (21.0 + 20.6 + 20.6 s plus the warm-up),
against the 81.5 s median above.

Printed and not asserted, as before (C5 and C6): `scheme_rebuild` (checker
readers rebuild owned schemes), `dictkey` (the `[E2008]` scan), `uf_frozen`
(logical ids, not storage).

## C5: the checker reads declared schemes in the store (cause 3)

`scheme_rebuild` counts the owned type nodes rebuilt from a world's scheme
store, cumulative over a phase. Call-site attribution at N = 160 / 320 (a
one-off probe, `#[track_caller]` on the rebuild entry points) named the
readers that rebuilt a whole-model scheme once per def or once per use:

| Site | backend at N = 160 / 320 |
|---|---|
| `World::caller_scheme`, per `Res::Def` use (`Infer::infer_res`, the routed-page tie test) | 1939657 / 6121753 |
| `numeric_scheme`, per `Res::Def` in a body (`compute_numeric_elaboration`) | 1091182 / 3588362 |
| the check's annotation gate (`check.rs`, `infer_def_against`) | 212821 / 646710 |
| the check's `[E2008]` scan of the annotation | 212821 / 646710 |
| pass 6's `any` test of every annotation (`sig.rs`) | 212821 / 646710 |
| the lowering's annotation pins (`db.rs`, `pin_param_types`) | 210647 / 636875 |

Each now reads a `SchemeView` (doc 06, "The checker reads a declared scheme
in the store"): the annotation gate peels and instantiates in the store
(`Infer::infer_def_against_sig`), a caller's scheme is read for its variables
(`World::caller_scheme_view`), the routed-page tie reads a callee's scheme only
for a carrier, the `any` and bound-variable tests skip ground nodes, and the
`[E2008]` scan reads an annotation per stored node with a memo for the check
(`dictkey::unsupported_keys_sig`), which also makes `dictkey` linear. Same workstation,
N = 24 / 160 / 320:

| Counter | parent | split | backend | frontend |
|---|---|---|---|---|
| `scheme_rebuild` before | 171816 / 937464 / 2603437 (3.18) | 5109 / 11980 / 17888 (1.86) | 327726 / 3930498 / 12371204 (3.34) | 273057 / 2131656 / 5858682 (3.01) |
| `scheme_rebuild` | 316 / 316 / 316 | 330 / 3785 / 6763 (1.86) | 4882 / 34541 / 60201 (1.87) | 4393 / 39176 / 69231 (1.86) |
| `dictkey` before | 4978 / 113000 / 334340 (3.05) | 0 | 9802 / 215877 / 652394 (3.12) | 9213 / 220288 / 659906 (3.08) |
| `dictkey` | 322 / 458 / 618 (2.18) | 0 | 1128 / 3705 / 6792 (2.20) | 930 / 3719 / 7062 (2.20) |

The "before" rows are the red run of the new assertions on `407b5d088`.
`scheme_rebuild` and `dictkey` are now asserted linear (bound 2.3) in every
phase on the plain, `--distinct-types`, `--point-free` and `--tuple-results`
apps (the largest ratio on any shape is 1.87 and 2.22). What `scheme_rebuild`
still counts: the lowerer's signature spines (`sigspine.rs`), the declared
closed record of an updated parameter (`declared_param_record`), a top-level
value whose annotation the relaxed value restriction reads, and the split's
codec reads; each is once per def at most.

The owned path stays as the `cfg(test)` reference (`FORCE_OWNED_SCHEMES`).
`checker_diagnostics_match_owned_schemes` compares the checker's diagnostics,
text and order, on the reject and accept corpora, the generated programs and
every example; the `infer_readback_tests` differential compares each run in
the check, tooling and lowering modes; `caller_scheme_view_keeps_the_lookup_precedence`
pins the caller precedence. With a mutation of the stored arity gate the
checker differential fails.

`uf_frozen` stays printed, not asserted: it counts the logical ids of frozen
instances (the expanded nodes each ground use stands for), not storage. Each
instance stores one root slot (`uf_slots`, `uf_peak_slots`, both linear).

Peak heap is unchanged within 1 MB in every phase and shape (parent 50 / 53 /
58 MB, split 1 / 12 / 38, backend 65 / 85 / 108, frontend 59 / 76 / 102).

## C6: what holds the split's peak

The split phase (`project::spa_split::generate_with` over the parent's
program) peaked 1.5 / 13.0 / 39.9 MB at N = 24 / 160 / 320, growth ratio 3.36
on the plain app (3.37 on `--point-free` and `--tuple-results`). Its type
counters are linear (`scheme_rebuild` 1.86, `body_table_nodes` 2.18,
`uf_peak_slots` 2.13), and the generated `.sky` sources are linear (660817
bytes at N = 160, 1380998 at N = 320, 34 files), so neither the type layer
nor the output holds it.

A one-off heap probe (a copy of the gate's counting allocator that keeps a
size histogram of the live blocks at the phase peak, and a backtrace of each
sampled block) at N = 320:

* 15.2 MB of the 38 MB were blocks of 128 to 255 bytes (4.7 MB at N = 160,
  ratio 3.2). 95% of the sampled ones were `ty::Ty` nodes cloned by
  `<ModelFieldTy as Clone>::clone` in `spa_split::build_wire`: every
  whole-model branch (63 at N = 320) copies the Model's field list
  (`model_fields.to_vec()`), and each `ModelFieldTy` held an owned copy of
  its field's type, the nested `Org` record included. A ground type copied
  per use: cause 1, in the split's wire model.
* 3.1 MB were the 63 field-list buffers themselves (`build_wire`).

C6b: `ModelFieldTy::ty` is an `Arc<ty::Ty>`, so a wire's field shares the
type the analysis read once. Split peak, N = 24 / 160 / 320:

| Shape | before (MB) | after (MB) | ratio before | ratio after |
|---|---|---|---|---|
| plain | 1.5 / 13.0 / 39.9 | 1.5 / 7.2 / 19.4 | 3.36 | 3.13 |
| `--distinct-types` | 1 / 12 / 38 | 1 / 6 / 18 | 3.36 | 3.13 |
| `--point-free` | 1 / 14 / 43 | 1 / 6 / 17 | 3.37 | 2.99 |
| `--tuple-results` | 1 / 14 / 43 | 1 / 6 / 17 | 3.37 | 2.98 |

The `split` lines of the byte ratchet are lowered to these figures. The
growth ratio is still above 2.3, so it is printed, not asserted. A second
probe after C6b, bytes by allocation site at N = 160 and 320 (sampled 1 in
16, scaled):

| Site | N = 160 | N = 320 | growth |
|---|---|---|---|
| `build_wire` (the per-branch field lists, names, codecs) | 0.46 MB | 2.21 MB | 4.8x |
| `CodecResolver::resolve` and `ProjectShapes::type_ref` from `build_wire` (a codec and surface string per field per branch) | 0.17 MB | 0.76 MB | 4.5x |
| `spa_partition::hold_free_pairs` (a `Vec` of Msg name pairs) | 0.23 MB | 0.90 MB | 3.9x |
| `generate_inner` (the generated text and its edits) | 0.82 MB | 2.14 MB | 2.6x |
| the parse of the generated sources (`generated_source_parses`) | 2.0 MB | 4.4 MB | 2.2x |

What still grows faster than N is the split's own wire model, not a type:
each whole-model branch keeps its own `Vec<ModelFieldTy>` of the N Model
fields with a resolved codec and surface string per field, and the hold-free
analysis keeps one pair per held and free Msg. These are causes of their own,
outside causes 1, 3 and 5. Making them linear means one resolved Model field
list shared by every whole-model wire (`Wire` would hold the Model prefix by
reference, and `CodecResolver::resolve` would run once per Model field), and
a pair set the generated code reads without listing every pair.

The iOS and Android shells: doc 07 §3.1 said they build through a child `sky
build`. They do not: `build_ios_app_in` runs `build-app.sh` (swiftc) and
`build_android_apk_in` runs aapt2, javac and d8. Neither runs a Sky front
end; the Sky client they show is the Sky.Spa frontend leg. Doc 07 is
corrected, and `every_build_lowering_is_one_shot` checks that neither
function runs `sky`, a front half or a lowering.


## C7: the split's peak is linear

A new probe (`c7` in the run's scratch: the gate's counting allocator with a
header on each block, so the probe's own backtraces are not counted) named
what the split holds at its peak, N = 160 / 320, after C6b:

| Site | N = 160 | N = 320 |
|---|---|---|
| the parse of the frontend entry, whose `Spa.withHoldFree` list has one string per `(hold, input)` pair (2994 / 11626 pairs, 56 / 225 KB of the 139 / 386 KB file) | 2.8 MB | 7.2 MB |
| nine copies of the frontend entry, one per text pass (each `let` shadowed the one before) | 1.2 MB | 3.3 MB |
| the per-branch Model field lists (`build_wire`, the `spaScroll_` push that doubled each list, the codecs and surfaces) | 0.7 MB | 3.3 MB |
| `hold_free_pairs` (a `Vec` of `String` pairs) | 0.23 MB | 0.90 MB |

The generated files grow faster than N only in that list: holds × inputs.
They must stay byte for byte as they are, so the list stays in the file. The
split no longer holds or parses it more than once (doc 07 §3.2):

* `build_wire` resolves the Model's fields once (`ModelWireCache`) and each
  whole-model wire holds them as a shared prefix (`WireFields`). The passes
  that collect a set from the wire fields read the prefix once.
* `spa_partition::hold_free_table` holds the relation as one bit per hold and
  input. `spa_hold_free_table.rs` compares it with `hold_free_pairs` on the
  gate's app (four shapes, N = 24 and 160), the Sky.Spa examples and the
  Sky.Spa fixtures.
* `gen_frontend` writes the `Spa.withHoldFree` step with its first pair, and
  the whole list goes in as the file is written, after the text passes and
  the parse check (`expand_hold_free`). A list of one plain string literal
  parses exactly when a list of many does.
* Each text pass on a generated module drops the text before it.
* `syntax::parse` lays the tokens out once on a clean parse (the second
  layout, for `explain_errors`, runs only when there are error sites). Every
  parse in the compiler holds one token list less while it builds the tree.

Peak MB at N = 24 / 160 / 320 and growth ratio, red (the new assertion on
`0bf88ae1a`) and green, same workstation:

| Phase | Shape | red | green |
|---|---|---|---|
| split | plain | 1 / 6 / 18 (3.13) | 1 / 4 / 7 (2.22) |
| split | `--distinct-types` | 1 / 6 / 18 (3.13) | 1 / 4 / 7 (2.22) |
| split | `--point-free` | 1 / 6 / 16 (2.99) | 1 / 4 / 7 (2.23) |
| split | `--tuple-results` | 1 / 6 / 16 (2.99) | 1 / 4 / 7 (2.23) |
| backend | plain | 65 / 85 / 108 (2.23) | 65 / 85 / 108 (2.23) |
| backend | `--distinct-types` | 65 / 85 / 109 (2.22) | 65 / 85 / 109 (2.22) |
| backend | `--point-free` | 65 / 84 / 107 (2.23) | 65 / 84 / 107 (2.23) |
| backend | `--tuple-results` | 65 / 84 / 107 (2.23) | 65 / 84 / 107 (2.23) |
| parent | plain | 50 / 53 / 58 (2.38) | 50 / 53 / 58 (2.38) |
| parent | other three | 50 / 53 / 58 (2.35) | 50 / 53 / 58 (2.35) |
| frontend | plain | 59 / 76 / 102 (2.60) | 59 / 76 / 102 (2.60) |
| frontend | `--distinct-types` | 59 / 76 / 103 (2.59) | 59 / 76 / 103 (2.59) |
| frontend | `--point-free` | 59 / 74 / 99 (2.56) | 59 / 74 / 99 (2.56) |
| frontend | `--tuple-results` | 59 / 75 / 99 (2.56) | 59 / 75 / 99 (2.56) |

The split's peak in bytes: 1.48 / 7.22 / 19.45 MB before, 1.20 / 4.34 / 8.20
MB after. `BYTES_ASSERTED` is now `split` and `backend`. The split's peak is
now one parse of the largest generated module (the backend entry, 271 KB at
N = 320), which grows with N.

Not asserted, and not made linear by C7:

* `frontend` (2.56 to 2.60). The frontend leg checks and lowers the
  generated client, and the client's `Spa.withHoldFree` list grows with
  holds × inputs. With the list cut to its first pair (a probe, not a build)
  the leg's ratio is 2.44 (59.4 / 74.9 / 97.4 MB): the list is part of the
  cause, and the rest is in the leg's front end (at N = 160 the largest live
  sites are the parse trees the database keeps, 13.5 MB, and the resolver's
  HIR body vectors, 10.3 MB). It is not located further: the probe at
  N = 320 ran out of memory symbolising its backtraces.
* `parent` (2.35 to 2.38). Not located by C7.

## C8: the parent and the frontend leg are linear

A new probe (`c8` in the run's scratch) keeps the gate's counting allocator
and its header per block, samples one block in eight (and every block of
8 KB or more), and stores the raw return addresses of each sampled block
(libc `backtrace`, up to 256 frames) instead of a `std::backtrace`. The
symbols are resolved after the run, offline, with `atos` on a `dsymutil`
copy of the test binary, so the probe holds no symbol table and does not run
out of memory at N = 320. Each phase is probed at N = 24, 160 and 320, and
each allocation site gets the excess over linear growth,
`(x(320) - x(24)) - 2.18 (x(160) - x(24))`.

**The parent is not noise.** The gate counts live bytes, not RSS, and three
runs gave the same peaks to the byte (50.368 / 53.703 / 58.306 MB, ratio
2.380 each time). The site with the largest excess was the resolver's record
alias field declarations (`register_locals`, `FieldDecl::siblings`): each
field of a record alias held its own copy of every field name of the alias,
so the Model of N fields held N × N names. 0.36 / 0.98 / 2.48 MB at
N = 24 / 160 / 320. The list is now one `Arc<[Name]>` per alias
(`hir/tests/field_decl_siblings.rs`). The same Model is in every leg, so the
frontend leg's ratio fell from 2.58 to 2.47 with it.

**The frontend leg** had two more causes:

* A memo of Go types copied each of the N suffixes of the Model's curried
  constructor (`Int -> String -> … -> Model`, one `Func` per field). The
  lowerer maps a table type to Go node by node and memoises each node
  (`sky_ty_ref_to_go_with`, one memo per def), and the owned path does the
  same (`TypeEnv::goty_cache`). A memo entry is an owned copy, so the memo
  held N²/2 Go type nodes: the `GoTy` clones were 0.27 / 2.29 / 7.67 MB of
  the leg's peak. Now, when a memo keeps a Go type of more than 64 nodes
  (`GoTy::MEMO_MAX_NODES`), it drops the large copies of that node's direct
  children, which the parent's copy holds already. A child asked for again by
  itself is computed again, to the same value. `lower/tests/goty_memo_linear.rs`
  checks both memos stay linear on a chain of 400 arrows (160803 nodes
  before, at most 3204 now) and give the same Go types as the plain owned path.
  The backend leg holds the same constructor, and its peak at N = 320 fell
  from 108 to 103 MB.
* The `Spa.withHoldFree` list had one string per `(hold, input)` pair:
  11626 strings, 225 KB at N = 320, which the leg parses, resolves, checks
  and lowers (`lower_list` alone held 0.08 / 0.74 / 2.21 MB). The relation
  is dense, but most holds allow the same inputs: 97 holds have 9 distinct
  input sets at N = 320. The split now writes one entry per group of holds
  with the same inputs, `"<Hold> … | <Input> …"` (`HoldFreeTable::entries`),
  and the client (`spaSched.setHoldFree`) allows every listed input during
  every listed hold. The list at N = 24 / 160 / 320 is 4 / 6 / 9 entries,
  0.4 / 3.3 / 9.6 KB.

**The output change and why it is the same table.** The only generated text
that changes is the frontend entry's `Spa.withHoldFree` line, and the string
list in the frontend's `main.go` that it lowers to. `xtask emit-diff` against
a base built from `54f5cdc53` with this change's runtime and stdlib (the
v0.32.4 release binary embeds the old runtime, so every project differs from
it in `sky-out/rt/spa_core.go` and `spa_rpcqueue.go`, the comments and the
reader of the list): `01-hello-world`, `09-live-counter` and `20-cli-counter`
are identical, and `bench-spa-24` and `bench-spa-160` differ in those two
lines only. At N = 160 the base lists 2995 pairs and the tree 6 entries that
allow the same 2995 pairs. Three checks hold the reading of the list:

* `spa_hold_free_table.rs` reads the entries of every table as the client
  does (`spa_partition::hold_free_allowed`) and compares the pairs with
  `hold_free_pairs`, on the gate's app in its four shapes (N = 24 and 160),
  every Sky.Spa example and every Sky.Spa fixture, for each guard and
  `App.withRpcError` variant.
* `TestSetHoldFreeEntries` (runtime-go/rt/spa_typing_test.go) and
  `the_client_reads_grouped_and_pair_entries` (spa_split.rs) check the same
  cases, grouped, one pair and malformed, in Go and in Rust, and that a
  grouped entry gives the table of its pairs.
* `spa_hold_free_table_reaches_the_client` (spa_split_flow.rs) builds the
  `spa-typing-hold` fixture and finds the grouped line in the client.

Peak MB at N = 24 / 160 / 320 and growth ratio, red (`parent` and `frontend`
added to `BYTES_ASSERTED` on `54f5cdc53`) and green, same workstation:

| Phase | Shape | red | green |
|---|---|---|---|
| parent | plain | 50 / 53 / 58 (2.38) | 49 / 52 / 55 (2.03) |
| parent | `--distinct-types` | 50 / 53 / 58 (2.35) | 49 / 52 / 55 (2.01) |
| parent | `--point-free` | 50 / 53 / 58 (2.35) | 49 / 52 / 55 (2.01) |
| parent | `--tuple-results` | 50 / 53 / 58 (2.35) | 49 / 52 / 55 (2.02) |
| frontend | plain | 59 / 76 / 102 (2.60) | 58 / 73 / 89 (2.12) |
| frontend | `--distinct-types` | 59 / 76 / 103 (2.59) | 58 / 73 / 89 (2.12) |
| frontend | `--point-free` | 59 / 74 / 99 (2.56) | 58 / 72 / 86 (2.09) |
| frontend | `--tuple-results` | 59 / 75 / 99 (2.56) | 58 / 72 / 87 (2.09) |
| backend | plain | 65 / 85 / 108 (2.23) | 65 / 83 / 103 (2.11) |
| backend | other three | 65 / 84-85 / 107-109 (2.22-2.23) | 65 / 82-83 / 102-103 (2.11) |
| split | all | 1 / 4 / 7 (2.22-2.23) | 1 / 4 / 7 (2.23) |

The frontend leg's ratio after each fix (plain, a probe run): 2.58 before,
2.47 with the shared field names, 2.30 with the Go type memo, 2.13 with the
grouped list. `BYTES_ASSERTED` is now `parent`, `split`, `backend` and
`frontend`, and the baseline is lowered to the green figures. The gate ran in
92.8 s (74.8 s of test).

## C10: the tree gate measures the legs in order

Release run 46975970320 (on `936c1a820`) failed `spa_build_tree_peak`: the
tree peaked at 3904 MB against the 3300 MB bound, although every process was
smaller than on v0.32.4. The two CI runs, `ubuntu-latest`, N = 1400:

| Build | Tree peak | Largest processes | Wall |
|---|---|---|---|
| v0.32.4 (run 46376949233) | 2781 MB | leg `sky` 2772 / 2555, Go compile 2416 / 1632 / 1631, `sky` 1465 | 547.5 s |
| `936c1a820` (run 46975970320) | 3904 MB | Go compile 2280 / 1661 / 1622, `sky` 1459, link 868 | 183.2 s |

3904 MB is the wasm `main` compile (2280 MB) and the backend's `main`
compile (1622 MB) at the same time. The legs ran beside each other. The leg
plan (`sky/src/leg_plan.rs`) runs them in parallel when the available memory
holds both legs' estimates plus a 1 GB reserve, and it estimates each leg
from its generated source. C8's grouped hold-free list shrank the frontend
leg's source at N = 1400 from 6.0 MB to 2.0 MB (the backend's stayed at
2.2 MB), so the plan's estimate fell, as the build prints it on the developer workstation:

| Build | Plan line (estimated from sources) |
|---|---|
| v0.32.4 | backend ~1.0 GB + 3.0 GB Go, frontend ~2.3 GB + 7.5 GB Go: needs 14.8 GB |
| v0.32.5 | backend ~1.0 GB + 3.0 GB Go, frontend ~0.9 GB + 2.7 GB Go: needs 8.6 GB |

On the 16 GB release runner the first does not fit and the second does, so
the legs went from serial to parallel and the wall fell from 547 s to 183 s.
The parallel choice is correct by the plan's own rule (the estimate, 8.6 GB,
is above the 3.9 GB the tree used), and a machine with less memory still
builds in order. But the gate then measured the runner's memory, not the
compiler. It now builds with `SKY_BUILD_SERIAL=1` and asserts the plan line
says serial, so it bounds the peak that a machine short of memory, the
runner of #350, sees. The plan's decision keeps its own unit tests
(`leg_plan::tests`).

Legs in order, `sky build --target web:app`, N = 1400, the developer workstation (release
binaries, sampled every 250 ms, `c10/sample.py` in the run's scratch, then
the gate itself, test profile):

| Build | Tree peak | Largest processes | Wall |
|---|---|---|---|
| v0.32.4 (`86d99cedf`), sample | 3006 MB | leg `sky` 2991 / 2589, Go compile 2706, parent `sky` 2150 | 264.6 s |
| v0.32.5, sample | 2659 MB | Go compile 2586 / 1549 / 1488, parent `sky` 2067 (brotli), leg `sky` under 0.4 GB | 130.1 s |
| v0.32.5, the gate, cold `GOCACHE` | 2556 MB | Go compile 2473 / 1581 / 1466 | 140.5 s |
| v0.32.5 with C10b, the gate, cold `GOCACHE` | 2695 MB | Go compile 2612 / 1523 / 1515 | 119.6 s |

The serial peak is now the wasm `main` compile alone, and it moves by about
140 MB between two cold runs of the same Go. The gate's bound is lowered to
the first measured 2556 MB plus 15%, 2940 MB.

### C10b: the time a deep ground type costs, and gate-core

The same release run cancelled `gate-core` at its 25 min limit. Its log,
against the v0.32.4 release run (46376949233), shows three test binaries
that grew:

| Test binary | v0.32.4 | `936c1a820` |
|---|---|---|
| `ty` unit tests | 60.9 s | over 298 s (cancelled) |
| `project` unit tests | 21.1 s | 208.3 s |
| `sky-lsp` `deep_expression` | 2.7 s | 143.5 s |

`deep_expression`'s 12 000-field codec is a type-checker slowdown, not
test weight. A sample of the test (macOS `sample`) put the time in two
places, both added by 1d (a ground type is one slot per use):

* `GroundShape::locate` walked from the root one level at a time. The
  codec's curried constructor is an arrow chain 12 000 levels deep, so
  reading each of its ids cost the depth: 144 million steps for one walk
  down the chain. A node more than 32 levels high now keeps its heavy path
  (the highest child, then its highest child, and so on), built once, and
  `locate` jumps along it with one binary search, then descends into a
  light child. The same node, first offset and parent at every offset
  (`deep_descriptors_locate_as_the_level_by_level_descent`, chains, chains
  of chains, shared and turning paths), and at most 4 steps per id on a
  12 000-arrow chain, 144 036 001 before
  (`a_deep_chain_is_located_in_few_steps_per_id`).
* `Slots::gap` found the frozen range of an id with a binary search over
  every gap of the run (tens of thousands here), and a record's occurs
  bound (`content_hi`, `settle_hi`) looked each field up three times. The
  codec binds a fresh variable to its 12 000-field record at each of its
  12 000 steps. The slots now keep, per block of 256 ids, the first gap
  that ends after the block (`gap_index`, copy-on-write like the slots),
  so a lookup starts in its block, and `Slots::class_hi` looks each field
  up once (`the_gap_index_finds_the_binary_searchs_gap` checks every id of
  random stores and snapshots against the binary search).

User CPU of the 12 000-field case alone, debug profile, the developer workstation: 115 s
before, 19.1 s with the spine and the gap index, 10.1 s with `class_hi`.
v0.32.4 ran all four cases in 2.2 s. The rest is the occurs bound itself:
a bind of a variable to a record reads the bound of every field, which
v0.32.4 did not keep.

The `ty` unit tests are the #350 differentials, each a whole check of the
stdlib, every corpus program and every example several ways (one test
alone, the developer workstation, debug: `checker_diagnostics_match_owned_schemes` 161 s,
`world_is_the_same_with_and_without_fast_paths` 89 s,
`table_readback_matches_owned_readback_corpora_and_generated` 55 s,
`caller_scheme_view_keeps_the_lookup_precedence` 49 s,
`one_shot_numbering_is_the_reintern_numbering` 44 s,
`table_readback_matches_owned_readback_examples` 34 s). They parse the
stdlib once now (it was once per program, 44 ms each, hundreds of
programs), and the diagnostics differential checks each program twice in
one database (106 s). They keep every program and every mode. The `ty`
crate now runs in its own release job, `gate-core-ty`, as `rust-ci.yml`
runs it in `test-ty`: `cargo test -p ty` took 319 s here, all tests at
once.

The same run would have failed `emission_never_iterates_table_numbers`:
C8's `GotyCache::value_nodes` summed the TyRef-keyed map's values. The
probe now counts on insert and remove, only when a test turns it on
(`count_values`), and the map is looked up only.

## C11: the occurs bound of a settled record, and the default leg plan gated

### A bind to a settled record reads its bound, not each field

C10b left the 12 000-field codec of `sky-lsp`'s `deep_expression` at
10.1 s, against 1.05 s in v0.32.4. The remaining time was the occurs
bounds of C3b: at each of the codec's 12 000 steps an accessor `.fI` is
unified with the record (`unify_consumable_accessor_record`), and the write
of the merged record read the bound of every field twice (`content_hi`,
then `settle_hi`), 24 000 reads per step.

A root outside an open `union_lazy` window is settled: no child has a bound
above its own. The roots an open window wrote are listed
(`UnionFind::lazy_roots`), so a structure moved out of any other root takes
that root's bound for its children, and only the children that can be above
it are lowered: none for a variable bound to the structure, the accessor's
value and its new row for an accessor (doc 06, "A settled root's bound
covers its children"). The answers are unchanged: the debug oracle
(`reaches_unpruned`) checks every pruned answer, the
`FORCE_NO_OCCURS_PRUNE` differentials of the `ty` tests pass, and
`binding_a_wide_record_reads_no_field_per_bind` counts the bound reads
(`HI_CHILD_READS`): at most 16 per bind of a 2000-field record, 8 024 000
in all with the settled move turned off (its falsifier). The thawed-id
shards and the window list use FxHash, and the slot lookups are inlined
(the debug oracle costs about 0.1 s of the debug figures).

User CPU of each case, the minimum of 5 runs, the developer workstation:

| Case | v0.32.4 debug | before debug | C11 debug | v0.32.4 release | before release | C11 release |
|---|---|---|---|---|---|---|
| 4000-step pipeline | 0.22 s | 0.24 s | 0.24 s | 0.20 s | 0.22 s | 0.22 s |
| 1500-field codec | 0.27 s | 0.43 s | 0.29 s | 0.24 s | 0.39 s | 0.25 s |
| 3000-field codec | 0.34 s | 0.96 s | 0.37 s | 0.31 s | 0.89 s | 0.33 s |
| 12 000-field codec | 1.05 s | 10.1 s | 0.92 s | 1.01 s | 9.70 s | 0.82 s |
| all four | 1.88 s | 11.8 s | 1.82 s | 1.74 s | 11.2 s | 1.62 s |

"before" is `d74bdd7b7`. The three smaller cases stay 0.01 to 0.03 s above
v0.32.4: the frozen ranges of 1d add a gap lookup to each slot read. The
memory gate is unchanged in shape: `occurs` stays linear in every phase
(backend 42031 / 84824 / 134646, ratio 2.16; C3b: 41478 / 83527 /
132404), and `cargo test -p ty` passes (6 min 7 s here).

### The default leg plan is gated again

C10 made `spa_build_tree_peak` build with `SKY_BUILD_SERIAL=1`, so the gate
no longer measured the build users get. It now builds the app twice, each
freshly written with its own cold Go cache: once with the legs in order
(bounded by 2940 MB, as in C10), then with the default plan. The default
build's peak must be at most the plan's own estimate of both legs (the four
figures its plan line prints, each `sky` and Go peak, without the 1 GB
reserve, each read at the top of its 0.1 GB rounding) and at most
4490 MB, the release runner's 3904 MB parallel peak plus 15%. A parallel
build therefore cannot use more memory than the plan believed it had. On a
machine without the memory for both legs the default plan is serial, and
the same bounds hold. The developer workstation, N = 1400, test profile:

| Build | Plan | Tree peak | Plan's estimate | Wall |
|---|---|---|---|---|
| legs in order | serial (`SKY_BUILD_SERIAL`) | 2677 MB | | 117.9 s |
| default | serial (6.8 GB available < 7.6 GB + 1 GB reserve) | 2696 MB | 7987 MB | 119.3 s |
| forced parallel, once, by hand | parallel (`SKY_BUILD_PARALLEL`) | 3075 MB | (7987 MB) | 89.6 s |

The release runner (16 GB) chooses parallel. Its peak there was 3904 MB,
about half the plan's estimate. The estimate is conservative, so a machine
that the plan sends to parallel has memory to spare.

