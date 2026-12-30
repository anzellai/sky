# Sky.Spa wasm memory: bound the size of each generated Go function (#547)

Type: fix

## Goal

A large Sky.Spa (`web:app`) client starts with a very large wasm linear
memory: a large production web:app measured 350 MB on its public sign-in page
right after hydration, in Chromium and WebKit. Safari for Mac reloads such a
tab first under memory pressure, and the user loses unsaved typing. The target
is well under 150 MB for a large app after hydration, with a release gate that
keeps it there. This ships in v0.35.4.

## Facts

Measured on this branch's base (main f6d17ca26, Sky 0.35.3), with
`scripts/spa-memory-verify.mjs` (Playwright; an init script wraps
`WebAssembly.instantiate` / `instantiateStreaming`, waits for
`data-sky-hydrating` to clear, waits 3 s, reads `memory.buffer.byteLength`).

- Minimal `App.app` counter (`rust/crates/sky/tests/fixtures/spa-memory-counter`):
  7.5 MB in Chromium and WebKit. The Spa runtime's own base is small.
- Large production web:app, its public sign-in page: 350 MB (Chromium and WebKit). The wasm
  module's declared minimum memory is 321 MB: its data segments end at 320 MB.
  The Go heap after boot is 3.5 MB live (`runtime.ReadMemStats`), Go `Sys` 31.6
  MB. So 92% of the memory is static data, not heap.
- The static data is one `gclocals·…` symbol of 297 MB in the main package
  object (`go tool nm -size` on the export file): the stack-map table of
  `Update_update__skyrec`, the app's `update` with about 2,500 arms. A stack
  map has one bit per pointer word of the frame and one bitmap per distinct
  set of live locals at a call, so it grows with the square of the function's
  size. Go does not share frame slots between address-taken locals, and an
  arm's variant binder captured by a closure is address-taken. A wasm module
  keeps its whole read-only data in linear memory.
- The giant function comes from `shape::flatten_tail_blocks`
  (`rust/crates/lower/src/shape.rs`), which splices tail-position IIFEs into
  their parent so the Go inliner does not copy nested closures (a compile
  memory fix). A TCO'd `update` is one `for {}` loop whose arms are inline
  statements (`emit_case` tail mode, `lower.rs`).
- The same shape is a build failure on a larger app: the public fixture with
  2,500 arms does not build for `web:app` with Sky 0.35.3 (`function too big:
  main.Main_update exceeds 65536 blocks`, the Go wasm backend's limit).
- CAFs are lazy (`rt.LazyCaf`, `lower_def`, doc 07 "A CAF's initialiser is a
  named function"): the content tables are not evaluated at start. The heap
  after boot is 3.5 MB.
- Server-only modules are already backend-only (auto-split §17; the large app
  has 27 such modules).
- GC settings do not change the number: `debug.SetGCPercent(25)`,
  `debug.SetMemoryLimit(32 MiB)` and `runtime.GC()` + `debug.FreeOSMemory()`
  after hydration all measured 86 MB on the first fixed build (the same as
  without them). Linear memory never shrinks, and the live heap is 4.4 MB.
- SSR seed (`#sky-model`) on that page: 23.9 KB of JSON; saved model: 24.8 KB.
  Decoding the seed allocates 1.2 MB in total (`TotalAlloc` before and after
  `spaBootFromSSRModel`), restoring the saved model 0.14 MB. The decode is the
  app's model decoder through `sky_call` (floor, doc 14 §4), unchanged here.

Architecture consult (CLAUDE.md §0.3). The change is not a runtime-narrowing
tactic: it adds and removes no `rt.Coerce`, touches no R1-R11 origin of doc 14
§3, and does not change the TEA `sky_call` boundary, the wire decoders or
`rt.SkyADT`. Its mechanism is an IR-to-IR shape pass in the lowerer, after
`flatten_tail_blocks` (doc 07 §"Go-shape passes"; `shape.rs` module docs),
which keeps the meaning of the emitted Go and changes only the boundaries of
Go functions. The gate that goes red if it regresses is
`scripts/spa-memory-e2e.sh` (memory and the large build) plus the `shape.rs`
unit tests.

## Design

1. **Outline large branch bodies.** In a Go function or closure whose body is
   over `OUTLINE_FUNC_BUDGET` (2,000) IR nodes, every branch body of at least
   `OUTLINE_MIN_BLOCK` (4) nodes that is a Go terminating statement list and
   holds no `continue` becomes `return rt.Outline(func() T { … })`. Captured
   locals are by reference, so reads and assignments keep their meaning.
   `rt.Outline` is `//go:noinline`, so the Go inliner cannot copy the body
   back.
2. **Outline a TCO jump's argument work.** The straight-line statements before
   a `continue` move into `rt.Outline(func() struct{} { …; return struct{}{} })`.
   The closure assigns the loop parameters through the capture.
3. **Chunk long runs of arms.** A run of consecutive `if` statements over
   `OUTLINE_CHUNK` (240) nodes is cut into chunks; each becomes
   `_oN := rt.OutlineStep(func() rt.Step[T] { … })` then `if _oN.K == 1 {
   return _oN.V }` and, when the chunk jumps, `if _oN.K == 2 { continue }`.
   Inside, `return e` is `rt.StepReturn[T](e)`, `continue` is
   `rt.StepJump[T]()`, the end is `rt.StepNext[T]()`. This moves the arms'
   variant binders out of the dispatch function.
4. **Nested and chained shapes** (design review round 1). An outlined
   closure still over the budget gets the same three steps (so a nested `case`
   of 1,000 arms inside one outer arm is chunked inside its closure);
   `chunk_runs` also walks the branches of an `if`; a long `else if` chain is
   first rewritten `if c { A } else { rest }` → `if c { A }; rest` when `A`
   terminates, so it becomes a flat run of `if`s and not closures nested once
   per arm; a list that terminated before chunking gets a trailing
   `panic(rt.Unreachable("chunk"))` so Go still sees it terminate; a run of
   one statement, or one holding a loop or a bare `return`, is not chunked;
   a comment (a coverage marker) joins a run (round 2). Not covered: an
   `else if` chain whose every `else` declares a name keeps one scope per arm
   (no run forms); no measured app has that shape.
   Not covered, measured as not dominant (the large app's remaining
   stack-map tables are 10.6 MB in all): a giant single expression (a content
   table) and the pre-rendered `GoItem::Raw` functions. New closures get no
   `rt.StackGuard` (the guarded frames around them still measure the stack).
5. **No GC builder.** Measured: no GC percent or memory limit lowers the
   number, so the Spa boot sets none (zero config).
6. **`__skyMemStats()`** in the wasm client returns runtime memory numbers
   (numbers only) so the gate can split Go heap, stacks and runtime.
7. **Release gate** `scripts/spa-memory-e2e.sh`: builds the counter and two
   generated public large clients (`scripts/spa-memory-fixture.mjs`), measures
   each in Chromium and WebKit, fails over 12 / 32 / 40 MB, and drives the
   large clients (a record update, a TCO jump, a lookup) to check values.
   Wired into `release.yml` `gate-web-4` part 2 and the nightly.

## Risks and rollback

- A wrong rewrite would change what an arm returns or where a jump goes. The
  unit tests pin each rewrite, and the gate drives a jump and a return on the
  real wasm. Every outlined form is valid Go only if it terminates, which Go
  checks at build.
- An extra indirect call per executed arm (a few nanoseconds).
- Rollback: remove the `outline_large_branches` call in `lower.rs`; the
  runtime helpers are then unused.

## Tests

- `rust/crates/lower/src/shape.rs` tests: large arms outlined, short arms of a
  long dispatch outlined, a jump or fall-through arm stays inline, the outlined
  body keeps its statements and result type, a TCO jump's work is outlined,
  a long run becomes chunks with the right step returns.
- `rust/crates/sky/tests/outline_shape_flow.rs`: one program with a nested
  1,000-arm `case` and a TCO jump, a 240-arm `else if` chain, a generic
  function, a `()` function, a non-tail `case`, and a 600-arm self-recursive
  `case` whose arms jump from inside chunks (`rt.StepJump`), all over the
  budget; it
  must `go build`, contain `rt.Outline` and `rt.OutlineStep`, and print the
  value the source computes.
- `runtime-go/rt/outline_test.go`: `Outline` / `OutlineStep` keep the inline
  meaning; `spaMemStatsJSON` is numbers only.
- `scripts/spa-memory-e2e.sh`: red on Sky 0.35.3 (the large client does not
  build; the wide client is 48 MB, over 32), green on this branch.

## Done criteria

- `cargo test -p lower --lib shape` passes.
- `go test ./rt/ -run 'TestOutlineAndStep|TestSpaMemStatsJSON'` passes.
- `scripts/spa-memory-e2e.sh` passes locally and in the release workflow.
- The large production web:app measures well under 150 MB on its sign-in
  page locally, in Chromium and WebKit.

## Progress log

- 2026-12-30: measured (Facts), implemented 1-3 and 5, measured the large
  production web:app at 50.5 MB (Chromium) and 50 MB (WebKit) on its sign-in
  page.
- 2026-12-30: final build (outlining, jump tails, chunks). The large
  production web:app, sign-in page: 49.5 MB in Chromium and WebKit (Go heap
  3.6 MB live, Go `Sys` 13.8 MB, stacks 0.3 MB; the rest is static data). Its
  backend and frontend build and serve. Gate run: counter 7.5 / 7.5 MB, wide
  19 / 19 MB, large 24.6 / 25.5 MB (Chromium / WebKit); on Sky 0.35.3 the wide
  client is 48 MB and the large one does not build.
- 2026-12-30: design review rounds 1 and 2 fixes in. Final build: the large
  production web:app, sign-in page, 49 MB (Chromium) and 50.5 MB (WebKit).
