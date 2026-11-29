# Build memory peak of a large Sky.Spa app (issue #350)

Issue #350: the release build (`sky build --target web:app`) of a large
production Sky.Spa app peaked near 6 GB RSS and starved 7 GB CI runners.
This run finds the phase that holds the peak, and measures it before and
after the v0.32.2 fix.

- **before**: commit `b1de8e1` (v0.32.2 in progress, before the fix).
- **after**: branch `fix/split-shared-type-imports` with the fix.
- **machine**: Apple silicon Mac, 8 CPUs, 16 GB, macOS, go1.27.3,
  darwin/arm64, 2026-11-28. `SKY_GO_BUILD_JOBS=1` (`go build -p 1`) for
  every build, so each Go figure is one process.
- **app**: "a large production app": 188,650 lines of Sky in 90 modules, a
  Model of about 330 fields, about 440 server branches, and a reachable
  `Std.Nav` scroll (so the returned-scroll wire is on).

Figures are the maximum resident set size from `/usr/bin/time -l`, the
`--timings` peak RSS column, or (for one Go compile) a `-toolexec` wrapper
that runs `/usr/bin/time -l` on each Go tool. GB is 10^9 bytes, MB 2^20.

## Where the peak was

| Phase | Before | After |
|---|---|---|
| Split (`sky spa-split`, the whole app analysed) | 3.84 GB (80 s) | 3.46 GB |
| Backend leg, Sky to Go (`sky build` in `backend/`) | 4.08 GB | 3.83 GB |
| Backend leg, `go tool compile` of `main` | 4.86 GB at `-c=8`, 4.27 GB at `-c=2` | 2.99 GB |
| Frontend leg, Sky to Go | 4.09 GB | 4.06 GB |
| Frontend leg, wasm `go tool compile` of `main` | 4.63 GB at `-c=8`, 4.66 GB at `-c=2`, 41 s | 3.24 GB, 22 s |
| Link (backend) | 1.19 GB | not changed |
| Precompression (parent, brotli max) | about 1.9 GB for the process tree, 37 s | not changed |

The largest single process of the build was the `go tool compile` of each
leg's generated `main` package. Its peak did not follow the size of
`main.go`: removing 5.6 MB of simple handler code from the backend (17.6 MB
to 12 MB) left it at 4.9 GB at `-c=8`, and stubbing the four largest
functions changed nothing. A `GODEBUG=gctrace=1` run shows why: the live heap
grows through `compilefuncs` (0.7 GB after the front end, 2.5 GB at the
end) and the GC goal doubles it. The compiler keeps every compiled
function's machine code, pc tables and DWARF until it writes the object,
and each concurrent SSA backend adds one function's SSA on top. Go 1.27
gives one backend per CPU (`-c=8` here). On the backend `main`:

| Flags on `main` | Peak | Wall |
|---|---|---|
| `-c=8` (Go's default here) | 4.86 GB | 21 s |
| `-c=4` | 4.34 GB | 22 s |
| `-c=8 -dwarf=false` | 4.01 GB | 19 s |
| `-c=4 -dwarf=false` | 3.23 GB | 20 s |
| `-c=2 -dwarf=false` | 3.18 GB | 25 s |
| `-l` (no inlining, not used: it changes run-time speed) | 2.92 GB | 12 s |

The wasm client was different. Its `update` was one 6.5 MB Go function: the
split wrote each whole-model answer of a branch that also returns a scroll as
a flat record, so each of 432 `Applied` arms folded 330 fields back one at a
time (and each of 397 backend handlers built the answer one field at a time,
11 KB of Sky per handler). The wasm compile spent 17.7 s inlining in that one
function and peaked at 4.6 to 5.3 GB whatever its flags were. The generated
`Update.sky` was 5.5 MB, the backend `Main.sky` 5.4 MB.

## The whole build

`SKY_GO_BUILD_JOBS=1 sky build --timings --target web:app src/Main.sky`,
with a sampler that adds up the resident set of the build's process tree
every half second:

| | Before | After |
|---|---|---|
| Largest sum over the process tree | 4.97 GB (the backend `main` compile) | 4.0 GB (the frontend leg's `sky`) |
| Largest Go tool process | 4.91 GB | 2.85 GB |
| Parent `sky` (front half and split) | 4.01 GB | 3.26 GB |
| Wall | 351 s | 301 s |

In the after run the wasm `main` came from the Go cache (an earlier
measurement compiled the same source), so its 3.24 GB from the table above
is not in the sampled figure.

## The fix

1. `rust/crates/project/src/spa_split.rs` (`embeds_whole_model_response`): a
   whole-model answer with extra fields (`spaScroll_`, `spaFollow_`) carries
   the Model as one embedded record (`spaWholeModel_`), encoded with
   `Codec.inline`, so the JSON is the same bytes. The handler writes
   `spaWholeModel_ = m2` and the client arm takes `resp.spaWholeModel_`.
   Backend `Main.sky` 5.4 MB to 0.9 MB, client `Update.sky` 5.5 MB to 0.8 MB,
   backend `main.go` 17.6 MB to 12 MB, client `main.go` 13 MB to 7.9 MB,
   client `update` 6.5 MB to 0.9 MB.
2. `rust/crates/project/src/go_cmd.rs` (`MAIN_GCFLAGS`): the generated
   `main` package compiles with `-c=2 -dwarf=false` (DWARF stays in a build
   without `-trimpath`, such as `sky run --profile`). Neither flag changes the
   compiled code.

## What did not change

The Sky front end of each leg still peaks at 3.8 to 4.1 GB, in `check world`
(2.3 to 2.7 GB in 5 s) and lowering. Its types are owned trees
(`ty::Ty::Record(Vec<(Name, Ty)>, …)`), so every mention of the 330-field
Model is a full copy (the typecheck counter `record_fields` is 158 million on
the backend leg). Sharing them is a change to the type representation, not a
patch. A `malloc_zone_pressure_relief` call after the front end was tried and
dropped: the leg's `sky` process stayed at 3.7 GB when its `go build`
started, the same as without it.

## The gates

- `rust/crates/project/tests/spa_whole_model_response.rs`: a synthetic app
  (Model fields = server branches = N, a reachable scroll) split at N = 80
  and 160. The generated legs grew 1.98x after the fix and 3.09x before it;
  the bound is 2.5x. It also pins `spaWholeModel_ = m2`,
  `resp.spaWholeModel_` and the `Codec.inline` codec.
- `rust/crates/sky/tests/spa_whole_model_compile_peak.rs`: the same app at
  N = 800, split, its backend leg built twice (the second build compiles only
  `main` and links), and the largest Go tool process bounded at 1000 MB.
  Measured: 675 MB after the fix, 1243 MB with the flat answers back, 2565 MB
  with the `main` flags also gone.

## v0.32.3 (2026-11-29): causes 2 and 4 of the deep dive

Same app and machine, `SKY_TIMINGS=1 /usr/bin/time -l sky build --target
web:app src/Main.sky`, the process tree sampled every 0.25 s. Before:
v0.32.2. After: branch `fix/v0323-build-memory`. Go's default `-p` in both
runs, and in both runs the legs ran in order (frontend, then backend), as the
leg plan decided from the machine's free memory.

| | v0.32.2 | v0.32.3 |
|---|---|---|
| Largest sum over the process tree | 6363 MB | 3566 MB |
| Largest leg `sky` process | 5319 MB | 3556 MB |
| Largest RSS of a leg `sky` while a Go tool ran | 3974 MB | 41 MB |
| Parent `sky`, largest | 3598 MB | 3205 MB |
| `check world` phase, backend leg | 2264 MB | 1282 MB |
| `check world` phase, frontend leg | 2677 MB | 1532 MB |
| `/usr/bin/time -l` maximum resident set size | 5585 MB | 3262 MB |
| `/usr/bin/time -l` peak memory footprint | 4099 MB | 1860 MB |

The wall times (264 s before, 349 s after) do not compare: the before run
took the wasm `main` from the Go cache (its wasm `go build` took 0.34 s), the
after run compiled it (22.6 s) and the backend twice (once before the wasm
name, once after).

What changed:

1. `rust/crates/ty/src/sig.rs`: the routed page carriers moved from
   `WorldDecls` to the `World` shell, and `World` has no `DerefMut`. The
   check world's body passes used to write the carriers through
   `Arc::make_mut`, which copied the whole declaration core that the
   `type_world_query` memo still held. Gate:
   `rust/crates/skydb/tests/check_world_shares_decls.rs`.
2. `rust/crates/project/src/go_phase.rs` and `sky __spa-legs`
   (`rust/crates/sky/src/main.rs`): once the Go is written, `sky build`
   replaces its process with a fresh `sky` for the `go build`, and the
   split's parent replaces its process with a fresh `sky` for the legs. In
   the after run the parent stayed at 6 to 9 MB while the legs built; it rose
   to about 1.8 GB only at the end, for the bundle's brotli compression,
   after both legs had ended. Gate:
   `rust/crates/sky/tests/split_build_process_tree.rs`.

The largest process is now a leg's Sky front end (3.4 to 3.6 GB). Causes 1,
3, 5 and 6 of the deep dive (ground types copied into the union-find,
expanded schemes as owned trees, the lowerer's per-def type tables, the
parent's unsplit lowering) are not in this patch.
