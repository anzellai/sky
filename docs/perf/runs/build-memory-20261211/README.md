# The Go leg of a large Sky.Spa build: where the `main` compile's memory goes (issue #373)

Issue #373 (cause 7 of #350): the peak of a large release build is
max(Sky leg, Go compile of the generated `main` package), and for a large app
the Go compile sets it. This run measures the Go leg on the build-memory
gate's own app and tests which levers lower it. It changes no code.

- **code**: `wip/stable-373` at `0a09b0b43` (the stable line), release
  `sky` from `scripts/build.sh`.
- **machine**: a developer workstation (arm64, 16 GB), darwin/arm64,
  go1.27.5, 2026-12-11. Other programs ran on the machine, so the wall times
  are a guide only.
- **app**: the gate's app (`rust/crates/sky/tests/spa_build_tree_peak.rs`,
  `FIELDS = 1400`): `xtask bench-gen --spa --fields 1400 --arms 1400
  --modules 16 --seed 1`, built with `sky build --target web:app`,
  `SKY_BUILD_SERIAL=1`, a cold `GOCACHE`.
- **method**: the leg's own `go build` again, with the flags `sky` passes
  (`-trimpath -gcflags=sky-app/rt=-c=2 -gcflags=sky-app=-c=2 -dwarf=false`,
  wasm for the frontend), under a `-toolexec` wrapper that runs each
  `compile` and `link` under `/usr/bin/time -l` and records its maximum RSS.
  A comment line added to the leg's `.go` files makes `main` recompile. MB is
  2^20 bytes.

## The two legs

| Leg | Sky process peak | Go `main` compile peak | generated `main.go` |
|---|---|---|---|
| frontend (wasm) | 416 MB | 2578 MB (2744 MB in the build) | 5.5 MB |
| backend (native) | 537 MB | 2229 MB (2325 MB in the build) | 8.0 MB |

The Sky figures are the legs' `.sky-front-peak-bytes`, the in-build Go
figures their `.sky-go-peak-bytes`. Every other Go process of either leg is
under 700 MB (`sky-app/rt` 618 MB, the wasm link 937 MB). The whole build
peaked at 2744 MB (`/usr/bin/time -l`, the largest child) in 168.6 s. The Go
leg is five to six times the Sky leg: it sets the peak.

## What the frontend `main` compile holds

Each row compiles the same package with some function bodies replaced by
`panic("stub")`, so the declarations, types and the other bodies stay.

| Variant | bodies kept | `main` compile peak | wall |
|---|---|---|---|
| whole package | 5.5 MB | 2578 MB | 14.6 s |
| every body stubbed (declarations only) | 1.4 MB | 413 MB | 1.7 s |
| only `Main_update` kept (one 1.38 MB function, 1400 arms) | 2.8 MB | 1409 MB | 8.3 s |
| `Main_update` stubbed | 4.4 MB | 1822 MB | 8.5 s |
| the eight largest functions stubbed | 2.7 MB | 1390 MB | 6.1 s |
| only `Main_*` kept | 2.9 MB | 1407 MB | 9.0 s |
| `Main_*` stubbed | 4.4 MB | 1862 MB | 8.5 s |
| only app modules kept (`Main_`, `Shared_`, `State_`, codecs) | 4.1 MB | 1691 MB | 10.8 s |
| app modules stubbed (stdlib + domain modules kept) | 3.2 MB | 1436 MB | 6.1 s |

Backend, the same way: whole package 2229 MB, declarations only 375 MB, only
`Main_*` kept 1322 MB, `Main_*` stubbed 1325 MB.

Findings:

1. The memory is close to additive over function bodies. The declarations
   cost about 0.4 GB; `Main_update` alone adds 1.0 GB; the rest of the bodies
   add 1.4 GB; together 2.6 GB. The Go compiler keeps every compiled
   function's output until it writes the object, so the peak follows the
   package's size, not its largest function.
2. One very large function costs more per byte than the rest: `Main_update`
   is 757 MB per MB of source, the other bodies about 490 MB per MB.
   Outlining its 1400 arms into their own functions would save about 0.35 GB
   (14%), and still leave one package holding the whole program.
3. Fewer SSA backends do not help: `-c=1` gives 2595 MB (frontend) and
   2139 MB (backend). `-dwarf=false` is already on (Go's default backend count,
   with DWARF: 3632 MB).
4. A package that holds half the bodies compiles in about half the memory.
   A split of `main` into two packages along the module line (`Main` and the
   rest) would peak at about 1.86 GB (frontend) and 1.33 GB (backend), down
   28% and 40%, if Go compiles the two one after the other (`main` imports
   the others, so the package that holds `Main` compiles last and alone).
   With every Sky module its own package the peak is the largest module's
   package: on this app the `Main` module, about 1.4 GB.

## Garbage-collector settings for the compile

The live heap of the frontend compile at its peak is about 1.8 GB (the floor a memory limit reaches); the rest
of the 2.6 GB is the collector's headroom.

| `go build` environment | frontend `main` peak | wall |
|---|---|---|
| default (`GOGC=100`) | 2578 MB | 14.6 s |
| `GOGC=50` | 2213 MB | 15.8 s |
| `GOGC=25` | 2053 MB | 17.8 s |
| `GOMEMLIMIT=1500MiB` | 1829 MB | 26.0 s |
| `GOMEMLIMIT=1000MiB` | 1828 MB | 32.3 s |

Backend with `GOMEMLIMIT=1500MiB`: 1550 MB, 20.2 s (from 2229 MB, 17.2 s).
A memory limit lowers the peak by 29% (frontend) and 30% (backend) at 1.2 to
1.8 times the wall time, and changes no emitted code. It cannot go below the
live heap, which grows with the package.

## Why the package split is not landed here

The lever that lowers the live heap is a split of `main` into several Go
packages. Chunking `main.go` into several files of one package does not:
Go compiles a package as one unit. A split along Sky modules is acyclic
(Sky imports are), but it changes the emitted ABI in ways that reach past
codegen:

- **Persisted data.** Records and ADT variants are registered with
  `gob.Register` (`rt.RegisterSkyGobTypes`), which names a type by its Go
  package path. Sky.Live sessions in a durable store and `App.withDurable`
  snapshots carry `main.<Type>` names today; after a split they would carry
  the new package paths, so stored sessions and snapshots stop decoding at
  the upgrade unless the runtime registers the old names as aliases.
- **Runtime keys.** The frontend `main.go` holds 4617 `"main.<Type>"` string
  literals (`rt.RegisterAdtOwner` and friends), keyed on the reflect type
  name the runtime reads back (`runtime-go/rt/live.go` documents the
  matching `"main."` prefix). Every one must follow the type's new package.
- **Visibility and attribution.** `lower` hands codegen one flat
  `Vec<GoItem>` with no module on an item, and some items are raw strings.
  The generated codec helpers (`skyAutoDecS*`, `skyAutoAppS*`,
  `skyAutoTreeS*`) and 644 `init` functions are unexported and shared; each
  needs an owner package, and every cross-package reference a qualifier.
- **Tooling that reads `main.go`.** 23 non-test Rust sources name
  `main.go`: diagnostics remapping, coverage, the i18n probe, the `go_jobs`
  estimate and the Sky.Spa leg plan (which size memory from `main.go`'s
  bytes), the `coerce-floor` golden and the `emit-diff` goldens of every
  example.

The change is a new ABI with a persisted-data migration. It needs its own
design and an explicit decision, not a patch inside this issue.

## Options for a decision

1. **Per-module Go packages** (`sky-app/m/<Module>`): the full fix of #373.
   Peak on this app about 1.4 GB (from 2.6 GB). Also gives incremental
   builds a cache hit on every unchanged module's package. Needs the gob
   name aliases above, module attribution in `lower`, and a migration note.
2. **A memory limit on the `main` compile** (`GOMEMLIMIT` for the leg's
   `go build`, for example only when the leg plan runs short of memory): 29
   to 30% off now, no ABI change, slower builds. It does not meet the
   issue's "no single Go package holds the whole program".
3. **Outline the arms of very large `case` functions**: about 14% on this
   app, a `lower` change, no ABI change for persisted data.

Options 2 and 3 combine with 1.

## What v0.34.0 ships, and what moves

v0.34.0 ships option 2, without an ABI change:

- **An adaptive Go memory limit, with no setting.** `GoBuild::command`
  (`rust/crates/project/src/go_cmd.rs`) estimates the `main` compile from the
  size of `main.go`: 500 bytes per byte for a wasm client (2744 MB / 5.5 MB in
  the build above) and 300 for a native build (2325 MB / 8.0 MB). When the
  available memory (`project::memory::available_memory`, the helper the
  precompress level and the leg plan use) holds less than that plus the 1 GB
  reserve, the `go build` gets `GOMEMLIMIT` at the available memory less the
  reserve, at least 1000 MiB (the lowest limit measured above), and `sky`
  prints one line. A machine with enough memory, unknown memory, and a
  `GOMEMLIMIT` or `GOGC` the user set get no limit.
- **The build-memory gate bounds the Go leg.** `spa_build_tree_peak` runs
  the build with the legs in order under a `-toolexec` wrapper (the method
  above) and bounds the largest `main` compile of either leg at 3356 MB: the
  2918 MB `compile` of release run 48067334465 plus 15%.

What moves to a later item: option 1, one Go package per Sky module (the full
fix of #373, with the gob name aliases, module attribution in `lower` and a
migration note), and option 3, the outlined `case` arms.
