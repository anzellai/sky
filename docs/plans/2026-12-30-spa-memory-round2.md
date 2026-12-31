# Sky.Spa client memory, round 2: signed in under 150 MB (#547)

Type: fix

## Goal

A large Sky.Spa (`web:app`) client must stay well under 150 MB in the
browser's memory snapshot, signed out and signed in. After v0.35.4 a large
production web:app measured 130 MB signed out and 198 MB signed in (a
Chromium heap snapshot, local build, fake local account). The snapshot counts
the wasm module (its wire bytes plus compiled code) and the wasm linear
memory. This round cuts the sign-in growth at its root and shrinks the module
and its static data for every client. It ships in v0.35.5, with a release gate
that measures a signed-in client.

## Facts

Measured on main 4f585910e (Sky 0.35.4), go1.27.5, darwin/arm64.

- Snapshot of the large app: WasmNativeModule 76 to 78 MB (the 70.7 MB wasm
  file plus compiled code), JSArrayBufferData (linear memory) 49.5 MB signed
  out and 114 MB signed in. JS heap, DOM and listeners under 5 MB.
- Sign-in growth: the Go heap live after a GC went from 2.5 to 31.2 MB. A heap
  profile puts 24 MB in `rt.listAppendBlock` under `Std_Codec_field`, under
  the request codec of a 380-field record. `Std.Codec.field`
  (`sky-stdlib/Std/Codec.sky`) builds a closure `\rec -> o.encFields rec ++ …`.
  The lowered Go closure names `v_3`, the whole previous builder record (with
  six field lists), and `v_2`, the whole field codec. A Go closure keeps alive
  every local it names, so every intermediate builder of the chain stayed
  alive: O(n^2) retained. The `cols ++ [ x ]` appends also allocated 113 MB
  during sign-in.
- The same retention holds for any Sky closure over a record: a user builder
  `{ enc = \x -> b.enc x + k, items = b.items ++ [ k ] }` kept 34 MB alive for
  2,000 steps (`rust/crates/sky/tests/closure_capture_memory_flow.rs`, built
  with Sky 0.35.4).
- Static data: the stack maps of `main` (`gclocals`) were 11.2 MB of the
  data section, read with `go tool nm -size` on the compiled package. Frame
  sizes (`-gcflags=-S`): the largest frames hold several copies of the Model
  record (a 380-field record with nested records, about 99 KB a copy).
  Without inlining in `main` the stack maps are 6.7 MB, because the inliner
  copies each callee's locals into every caller's frame.
- Smaller outline budgets (2,000 to 500 nodes, chunks 240 to 60) made the
  wasm 0.4 MB larger and the stack maps 0.07 MB smaller: the size of a
  function is not what drives them.
- Every client linked net/http, crypto/tls and crypto/x509 through three
  shared runtime files (`client_ip.go`, `live_core.go`, `static_gzip.go`) and
  their package init (RSA, ECDSA, ML-DSA, P-521 code): 0.92 MB of the
  smallest client's 12.5 MB wasm.
- 2,198 accessor getters in the large client were each an inline Go closure
  `func(_r any) any { return rt.Field(_r, "F") }` (`lower.rs`,
  `Expr::Accessor`).
- The split already shares one codec per wire shape across every request and
  response (`gen_shared`, `WireShapes::render` in `spa_split.rs`). The two
  remaining near-copies of the 380-field codec have different field sets (the
  Model plus one Msg argument, the Model plus `spaScroll_` / `spaFollow_`).
- The user saw 145 MB signed out and 209 MB signed in on the deployed QA
  build with DevTools open; the local build without DevTools measures 130 and
  198 MB, the same shape. All numbers here are the local procedure below.
- GC: `GOGC=50` lowers the large app's linear memory by 1.5 MB signed out and
  signed in (15.3 to 13.8 MB of Go heap after sign-in).

Architecture consult (CLAUDE.md §0.3, docs/rust-rewrite/07, 13, 14). No
lever is a runtime-narrowing tactic: none adds or removes an `rt.Coerce`,
touches an R1-R11 origin of doc 14 §3, the TEA `sky_call` boundary, the wire
decoders or `rt.SkyADT`, and the wire format does not change. The capture pass
is a Go-shape pass like `flatten_tail_blocks` (doc 07, "The Go it hands over
must be cheap"): it keeps the meaning of the emitted Go because a Sky record
is immutable and a Go struct value has no nil, so reading one of its fields is
pure, total and cannot panic. The gates that go red: the `capture.rs` unit
tests, `closure_capture_memory_flow.rs`, `TestWasmClientLinksNoServerOnlyPackage`,
the `go_cmd.rs` flag tests and `scripts/spa-memory-e2e.sh`. The
`coerce-floor` census moves only down (18 rows tightened, none rose):
`Std.Codec` uses typed helpers, not a generic one that the lowerer narrows
with `rt.AsListT[any]`, and `rt.FieldGetter` replaces the `rt.Field`
closures. `coerce_floor.golden` is re-blessed. `xtask emit-diff` accepts the
two emission changes by rule (`field-getter`, `closure-capture`), each with a
test that reads the new text back as the base's text exactly. A file pinned
whole (`[[accept_file]]`, the bench-spa Sky.Spa legs) is judged by its hashes
only, so those four pins are re-pinned after reading the diff: with the two
rules undone, no `_cf` or `FieldGetter` line is left, and the rest of the diff
is the one the earlier pins accepted.

`-l` applies to the compile of package `sky-app`, so it also stops runtime
helpers (`rt.StackGuard`, `rt.AddInt`, generic instantiations) being
inlined into the program's code: the runtime's own code keeps inlining, the
program's calls into it do not. The step-cost and deep-recursion e2e gates
(`scripts/spa-step-cost*-e2e.sh`, `scripts/spa-deep-recursion-e2e.sh`)
measure that cost and the stack depth; their results are in the progress log.

## Design

1. **Capture narrowing in lowering** (`rust/crates/lower/src/capture.rs`,
   run after `flatten_tail_blocks`, before `outline_large_branches`). For a
   closure that uses a captured local only through field reads (`o.f`), and
   whose Go type is a lowered Sky record struct (a `GoTypeDef::Struct`, a
   `RuntimeAlias`, a pre-rendered generic record, or an anonymous struct),
   each field read is read once into `_cfN := o.f` immediately before the
   statement that makes the closure, and the closure reads `_cfN`. A chain
   `o.a.b` is read to its leaf; a read whose leaf is itself a record is not
   hoisted (it would copy the struct at every closure creation), so the
   closure keeps `o`. Not applied: a whole use of the local, a local assigned
   anywhere in the function (TCO parameters, record-update temporaries, the
   root of a nested field assignment), a name the closure
   declares itself, a receiver of another type (FFI, `any`, a type
   parameter), an immediately called closure, the right operand of `&&` /
   `||`. Nested closures hoist outwards to the outermost creation point.
2. **Std.Codec builds by cons** (`sky-stdlib/Std/Codec.sky`). The object
   builder keeps each field list newest-first (cons, O(1)) and `buildObject`
   reverses once; `encStep` conses each field's pair after the fields before
   it, so encoding is O(n) and keeps the field order and evaluation order.
   `field` and `inline` name only the two functions their closures need
   (clear in the source, and independent of item 1, which the user-builder
   half of `closure_capture_memory_flow.rs` guards on its own). Its list
   helpers are typed (`namedChecksOnto`, `problemsOnto`). The JSON bytes, field
   order, schema and checks are unchanged. Audit: the other `++ [ x ]` uses
   in `sky-stdlib` are configuration builders with a few steps (App, Audit,
   Bundle, Store, Email); none scales with app size.
3. **Shared accessor getter.** `.field` passed as a function lowers to
   `rt.FieldGetter("Field")` (one `//go:noinline` runtime function whose
   closure body is shared) instead of one generated Go closure per use.
   Trade-off: each evaluation of the accessor allocates one small closure
   (it captures the field name), where the old inline closure was static.
4. **No net/http in the wasm client.** The three shared runtime files keep
   their net/http parts in `//go:build !js` files (`client_ip_http.go`,
   `live_request_host.go`; `static_gzip.go` is server-only; the js stub
   `csp_js.go` goes). `net/http`, `crypto/tls`, `crypto/x509`, `crypto/rsa`
   and `crypto/ecdsa` join `wasmServerOnlyPackages`. The client crypto of
   `App.withClientCrypto` (X-Wing, Noise, CPace, Ed25519) stays: it is a
   client feature, and splitting it behind a build tag reaches into
   `secret_sql_refusal.go` and `noise.go` for under 0.5 MB.
5. **No inlining in a wasm client's own package.** `go_cmd.rs` builds the
   `sky-app` package of a `Target::Wasm` build with
   `-gcflags=sky-app=-c=2 -dwarf=false -l` (`MAIN_GCFLAGS_WASM`). The
   runtime package keeps inlining inside itself; the program and its Sky
   stdlib (lowered into the same package) no longer inline, nor do their
   calls into the runtime. `-dwarf=false` holds for a no-trimpath wasm build
   too (the wasm link drops DWARF with `-s -w` anyway). Native builds are
   unchanged; a user `-gcflags` in
   `GOFLAGS` still replaces Sky's flags. Outlining smaller pieces of views
   and codec initialisers (the first idea for this lever) was measured and
   does not reduce the stack maps (Facts), so it is not done.
6. **Not done, measured.** `GOGC=50` after sign-in saves 1.5 MB of 125 MB
   and doubles GC work in a single-threaded client: not adopted (zero
   config, as in v0.35.4). Shorter generated Go names would cut part of the
   2.4 MB function-name table, but panic traces, the Sky origin map and
   pprof read those names: not done. The remaining near-duplicate codecs and
   the by-value copies of a large Model record in frames are a change of the
   partition and of the record representation at the TEA boundary (doc 14
   §4): reported, not done here.
7. **Release gate.** `scripts/spa-memory-fixture.mjs --signin` adds a
   server-side sign-in arm that sends the whole model.
   `scripts/spa-memory-e2e.sh` builds a fourth client (`--arms 300 --fields
   400 --signin`), and `spa-memory-verify.mjs --signin` presses sign-in,
   waits for the answer, settles and reads the memory again. Limits from the
   measured values with about a 1.4 times margin: 16 MB after hydration, 28
   MB after sign-in (Sky 0.35.4: 12 and 57 MB). The other three clients and
   their limits are unchanged (the generator writes the same bytes without
   `--signin`). The release and nightly steps get 18 minutes (7 measured
   locally for the four builds and eight browser runs). The gate limits
   linear memory only; the wasm size of items 3 to 5 is guarded by the
   dependency test and the flag test, not by a size limit.
8. **Release.** `[workspace.package] version` 0.35.5 in `rust/Cargo.toml`
   and `Cargo.lock`, the CHANGELOG `## Unreleased` section renamed to its
   `## v0.35.5` heading in the same commit (no Breaking heading), docs 07 and
   `docs/skyspa/overview.md` with the new numbers, and a progress comment on
   #547 (closed in v0.35.4) naming this release. No merge or tag here.

## Risks and rollback

- A wrong capture rewrite would read a field at a different time. The
  conditions in item 1 keep every read equal to the later one; the unit tests
  pin each excluded shape, and Go rejects a hoisted read of an undeclared
  name at build. Rollback: remove the `hoist_captured_fields` call.
- `Std.Codec` internals change shape (the builder record is opaque, never
  exposed). The codec conformance suites and every app codec cover the JSON.
- `-l` costs CPU in the client if a hot path relied on inlining in `main`.
  Measured on the large app: hydration, sign-in and route changes within the
  noise. Rollback: one constant in `go_cmd.rs`.
- A server-only runtime file that a client file starts to need fails the js
  build (loud), and `TestWasmClientLinksNoServerOnlyPackage` names it.

## Tests

- `rust/crates/lower/src/capture.rs` unit tests: a field read hoisted, a
  whole use kept, assigned / non-record / shadowed / IIFE / type-parameter
  shapes left alone, nested closures hoisted to the outermost creation, a
  struct-literal closure (the `Codec.field` shape) reached, a generic record.
- `rust/crates/sky/tests/closure_capture_memory_flow.rs`: a 400-field codec
  and a 2,000-step user builder; a Go test added to the emitted package reads
  the live heap after GC. Under 4 MB each (Sky 0.35.4: 32 MB and 34 MB; this
  change: 0.23 and 0.17 MB). Accessors are `rt.FieldGetter`.
- `runtime-go/rt/wasm_client_deps_test.go`: net/http, crypto/tls,
  crypto/x509, crypto/rsa and crypto/ecdsa are not in the js/wasm probe
  (red on the base runtime: it named all five).
- `rust/crates/project/src/go_cmd.rs`: a wasm build has
  `MAIN_GCFLAGS_WASM`, a native build does not, a user `-gcflags` wins.
- Codec conformance suites (`tests/conformance/tests/Codec*Test.sky`).
- `scripts/spa-memory-e2e.sh` with the signed-in client.

## Done criteria

- `cargo test -p lower --lib capture` passes.
- `cargo test -p sky --test closure_capture_memory_flow` passes.
- `cargo test -p project --lib go_cmd` and `cargo test -p sky --test
  go_build_cache_flow` pass.
- `go test ./rt/ -run 'TestWasmClientLinksNoServerOnlyPackage'` passes.
- `scripts/spa-memory-e2e.sh` passes locally and in the release workflow.
- Release item 8: `grep -q '^## v0.35.5 ' CHANGELOG.md`, `grep -q '^version
  = "0.35.5"' rust/Cargo.toml`, and `cargo test -p xtask --test
  docs_state_the_current_version` passes.
- The large-app measurement is re-run by the commands in the gitignored
  companion `docs/plans/2026-12-30-spa-memory-round2.private.md` (private
  app, same machine).
- `scripts/gates-for-change.sh` passes.
- The large production web:app (private, so measured locally and recorded
  here): a Chromium heap snapshot (CDP `HeapProfiler.takeHeapSnapshot`, the
  local build served by its own backend with a throwaway local PostgreSQL and
  a fake account) on `/signin` after hydration and 3 s, and on `/app` after
  sign-in and the dashboard load, totals at most 135 MB in each state (10
  per cent under 150). Measured: 123.2 MB signed out, 132.6 MB signed in
  (v0.35.4 build: 130.2 and 198 MB). Linear memory in WebKit: 47 and 53.5
  MB (v0.35.4: 49.5 and 103.3 MB).
- `cargo run -p xtask -- coerce-floor` passes with the re-blessed golden, and
  `cargo run -p xtask -- emit-diff --only
  examples/01-hello-world,examples/09-live-counter,bench-spa-24,bench-spa-160`
  passes.
- The release workflow (`gh workflow run release.yml --ref <branch> -f
  cold=true`) and rust-ci are green on the pushed head.

## Progress log

- 2026-12-30: implemented 1 to 5 and 7, measured 6.
- 2026-12-30: final build of the large app: snapshot 123.2 MB signed out,
  132.6 MB signed in (Chromium); linear memory 46 / 52.5 MB (Chromium), 47 /
  53.5 MB (WebKit); wasm 66.2 MB. Memory gate: counter 7.5, wide 19.5, large
  25.5, signed 12 and 20 after sign-in (Chromium and WebKit), PASS.
  coerce-floor: 18 rows tightened, none rose, re-blessed. Step-cost and
  deep-recursion e2e: the Chromium and WebKit runs pass locally (reference
  and incremental modes); this machine has no Playwright Firefox, so the
  Firefox runs are left to the release workflow.
- 2026-12-30: design review round 1 (CHANGES): numeric done criterion with
  the measured result, coerce-floor and emit-diff handled, `-l` scope stated,
  gate step budget raised, release item added.
- 2026-12-30: design review round 2 (CHANGES): bench-spa whole-file pins
  re-pinned, capture reads a chain to its leaf and never copies a record
  (unit tests), nested assignment roots count as assigned, release and
  private-measurement criteria added, gate-web-4 job budget 56 minutes,
  `rt.FieldGetter` allocation stated. emit-diff subset PASS.
- 2026-12-30: final build (leaf reads): the large app's snapshot 123.2 MB
  signed out and 133.1 MB signed in (Chromium); linear memory 46 / 53 MB
  (Chromium) and 46 / 52.5 MB (WebKit); wasm 66.2 MB. Release item 8 done
  (0.35.5, CHANGELOG heading); the #547 comment goes with the pull request.
- 2026-12-30: design review round 3: APPROVE (recorded). Its major on
  wrappers: a hoisted leaf must hold no struct inline (a function, slice, map,
  interface or scalar), so a `Maybe` / `Result` / tuple of a record is not
  copied either (unit test `a_wrapper_of_a_record_is_not_copied`); bench-spa
  backends re-pinned, emit-diff subset PASS, memory flow test PASS. The codec
  leaves are functions, so the large-app numbers above stand. Local gates run:
  fmt, capture / go_cmd / emit-diff / workflow / version tests,
  `closure_capture_memory_flow`, `go_build_cache_flow`, the rt deps test,
  Codec conformance, coerce-floor, emit-diff subset, spa-memory e2e, the
  Chromium and WebKit step-cost and deep-recursion runs. The rest of
  `gates-for-change.sh` (workspace tests, example sweep, verify-all-web,
  Firefox runs) is left to the release workflow, by the standing rule against
  a local sweep on this host. Expected on the user's QA build with DevTools
  open: about 11 to 15 MB above the local numbers, so roughly 135 to 140 MB
  signed out and 144 to 148 MB signed in.
- 2026-12-31: CI round fixes, each root-caused: the client-IP gate allows the
  server half `client_ip_http.go`; the wasm server-only gate counts 66
  assertions; denominators and the coverage ledger regenerated; the bundled
  console Go regenerated; the deep-recursion fixture's update recursion goes
  100 million levels (without inlining, 3 million small frames fit in the
  stack budget, so it finished and never hit the guard); the base compiler of
  emit-diff erased `List.reverse` of two Codec lists, so every builder list is
  reversed by a typed Sky helper (same Go in both compilers, no narrowing);
  the bench-spa and 60-spa-todos client whole-file pins re-pinned after
  reading the diff with the two rules undone. At c8f899a8e: rust-ci
  52873884642 success, release (cold) 52873890643 success; coerce-floor
  PASS, Codec conformance 174/174 locally.
