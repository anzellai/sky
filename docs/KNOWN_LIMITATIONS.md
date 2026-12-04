# Known limitations (v0.32.x)

Active limitations users still hit at HEAD. Each entry explains the gap,
why it exists, and the workaround. Closures across the v0.15 / v0.16 /
v0.17 cycle (parametric record aliases, polymorphic re-instantiation,
wildcard-`any` soundness, panic-class hardening, head-alias unfolding,
auto-TCO for all list ops, negative literal args, multi-line signatures,
zero-arg call shapes, Css keyword constants, FFI interface satisfaction,
Dict typed-key inference, Sky.Live init request shape, URL-driven route
Navigate Msg) are recorded in `CHANGELOG.md` and the per-version archives
under `docs/history/`. This file lists ONLY what's still active at HEAD.

## Language (design floor — by intent)

1. **No higher-kinded types.** No `Functor` / `Monad` / `Applicative`
   classes. Sky's type system is Hindley-Milner (intentional). Use
   concrete types and explicit `andThen` / `map` per ADT. A bind line in a
   `let` block (`p <- e`, v0.32.0) chains with the `andThen` of the type of
   `e`, chosen when the program compiles: it needs no type class, and one
   block chains one type (`docs/language/syntax.md`, "Bind lines").

2. **No `where` clauses.** Use `let…in` instead. Intentional —
   one bindings construct, two would be a needless surface.

3. **No custom operators.** Only built-in operators (`|>`, `<|`, `++`,
   `::`, arithmetic, comparison). Intentional — reading other people's
   code stays predictable.

4. **CLOSED — row-polymorphic annotations parse.** `{ r | field : T }`
   works in annotations and in aliases (`type alias Named r = { r | age :
   Int }`), and the checker keeps the other fields of the record.

## Compiler (defensive bounds)

5. **CLOSED in v0.32.6 — the checker has a step budget.** Each checker
   run (one definition) counts its steps: type variables made, unify
   calls, instantiation nodes and read-back frames
   (`rust/crates/ty/src/infer.rs`, `Infer::over_budget`). Past the
   budget the definition is `[E2017]` "too complex to type-check", naming
   it, and the run stops in bounded time and memory. The default is
   250 000 steps and 64 more for each expression of the definition (so a
   definition that is only large, such as a 12 000-field record codec, checks);
   the base is ten times the largest definition measured over the
   examples, the Layer-2 apps, the bundled apps and the `sky init`
   templates (`examples/13-skyshop`, 24 178 steps);
   `sky check --check-budget <steps>` changes it for one run (no
   environment variable). Before v0.32.6 there was no budget: a
   definition chain whose type doubles at each step (`p1 x = p0 (p0 x)`)
   ran without limit and could exhaust the host's memory. The cargo test
   `rust/crates/ty/tests/check_budget.rs` checks a 30-step chain under a
   2 GiB memory watchdog. See `docs/errors/E2017-type-too-complex.md`.

   A very large module still costs memory in proportion to its size (the
   budget bounds one definition, not a module). Splitting a heavy view
   module across files (`examples/19-skyforum`'s pattern) keeps each
   check small.

11. **v0.32.6 — non-tail recursion has a depth limit; two gaps remain.** Go
    has no tail calls and caps a goroutine stack at 1 GB; past the cap it
    stops the whole process with `fatal error: stack overflow`, which no
    handler sees. A self-recursion whose every self-call is in tail position
    is a loop (no stack growth). Every other recursive group (a top-level
    function, a cycle of top-level functions, a recursive `let` function)
    now carries a hidden depth argument (`rust/crates/lower/src/lower/rec_depth.rs`),
    and a call past the limit is the classified `RecursionLimit`
    (`runtime-go/rt/rec_depth.go`): a 500 for the request in a server, exit 1
    with a structured log in a CLI. The process lives.

    The limit is 1,262,626 levels: 1 GB / (528 bytes × 3/2), where 528 bytes
    is the largest stack cost of one level that the frame measurement found
    (`rust/crates/sky/tests/recursion_depth_guard_flow.rs`, go1.26
    darwin/arm64: list sum, numeric sum, mutual recursion, `let` recursion
    and a `Task.map` chain 64 bytes, a record-building tree render 320
    bytes, a six-field record rebuilt per level 528 bytes; darwin/amd64 the
    same or smaller). `App.withRecursionLimit n` raises it in code;
    `SKY_RECURSION_LIMIT` may only lower it.

    What it does not cover:
    - **Recursion through a function value is not counted.** A call inside a
      lambda, a partial application or a callback (`List.map render
      children`, `\_ -> loop (n + 1)`) starts a new count at 0. Such a call
      can run later on a shallow stack (a `Task.andThen` continuation runs on
      the stack-safe Task trampoline), and counting it would refuse a loop
      that cannot overflow. A deep recursion that goes only through function
      values can still reach Go's cap. Write the recursive call directly
      (`renderChildren cs = case cs of … c :: rest -> render c :: renderChildren rest`)
      to have it counted.
    - **A function with a very large frame.** The limit leaves room for 792
      bytes of stack per level. A function whose own frame is larger (many
      large records alive across the recursive call) can reach Go's cap
      before the limit. Make it tail-recursive or move the work after the
      call into a helper.

    Cost: one inlined load and compare per guarded call and one more integer
    argument (`go test -bench`, darwin/arm64, 10,000-deep recursions,
    median of three interleaved rounds of nine runs, guard off then on, µs
    per call: list sum 117 / 103, mutual recursion 91 / 94, `let`
    recursion 122 / 129). The difference is inside the noise of the host
    (load average 9 on 8 cores at the time); the inlined check is one
    atomic load, one compare and one add per level.

## rt.Coerce residual surface (documented sound — not a soundness gap)

6. **`rt.Coerce`-family narrowing calls remain at typed boundaries**
   (sealed-iface ctor narrowing, parametric record alias, typed list,
   container, primitive, tuple, map/dict, generic-param erasure).
   **200 call sites** on the canonical `examples/26-ui-showcase`
   benchmark — `26-ui-showcase  adapter=0  dispatch=0  narrow=200` in
   `rust/crates/xtask/coerce_floor.golden`, which is the gate's own
   census over exactly this `rt.Coerce`/`rt.As*`/`rt.Field`/`rt.SkyCall`
   set.

   > This entry said **214**, and the next sentence said #677 "would drop
   > ~476 of these sites" — more sites than the count it had just given.
   > The 214 was never re-derived after the golden landed. Quote the
   > golden, not a remembered number: `grep 26-ui-showcase
   > rust/crates/xtask/coerce_floor.golden`.
   **All sites are documented sound** with explicit per-class
   soundness proofs in `docs/history/v0.17/rt-coerce-residual-surface.md`. The
   synchronous-panic gate (`defer rt.LogPanicAndExit()`) catches any
   panic that does fire and routes it to an `Err`-classified clean
   exit. Sealed-interface ADT emission (#677) would drop more of these
   sites; it is on the roadmap below, not scheduled.

## Sky.Live + Std.Ui (active items tracked for v0.17.x)

7. **`SKY_LIVE_BASE_PATH` mounted sub-apps share session-store
   namespace.** When two Sky.Live apps mount under the same parent,
   they currently share the parent's session ID space (the `sky_sid`
   cookie). For multi-tenant deployments use separate cookie names
   per sub-app via the `[live]` cfg.

## Stdlib

8. **`Dict` keys must be a primitive to survive iteration.** A `Dict k v`
   is a Go `map[string]V` at runtime: every key is encoded to a string on
   the way in. Lookup (`get` / `member` / `insert` / `remove`) encodes
   the probe the same way and therefore works for ANY key type, but the
   operations that let the key back OUT — `toList`, `keys`, `values`,
   `foldl`, `map` — have to decode it. `String`, `Int`, `Float`, `Char`
   and `Bool` decode, and they do so wherever they are used, including
   inside a key-polymorphic helper (`f : Dict k v -> …`), because the
   encoded key carries its own type tag. One case does not:

   - **Composite keys** (tuple, list, record, custom type) — now a
     COMPILE-TIME rejection, `[E2008]`, not a runtime failure. Their
     stringification is not injective — `("a b", "c")` and
     `("a", "b c")` both render `{a b c}` — so no decoder could be
     correct, and a defect that can never be fixed downstream belongs
     to the type checker rather than to the runtime. `sky check` (and
     the LSP, live in the editor) refuses `Dict ( Int, Int ) v` with
     the offending key type, the five that do work, and the workaround;
     the old `UnsupportedDictKey` panic is now unreachable from code
     that type-checks. The check resolves through type aliases
     (`type alias Coord = ( Int, Int )` is rejected too) and fires only
     when the key type is CONCRETE — a key-polymorphic `Dict k v` is
     ordinary Sky and stays accepted, with a call site that
     instantiates `k` to a composite rejected at that call site.
     **Workaround**: key by a primitive rendering of the composite
     (e.g. `String.fromInt a ++ ":" ++ String.fromInt b`) and keep the
     structured form in the value, or hold the entries as a
     `List ( k, v )` of pairs if you do not need lookup.

   Making that one WORK would mean changing what a composite key is
   *encoded* as, not how it is decoded — a wider change than the decode
   side. It is closed in the other direction instead: rejected at check
   time, so it can no longer reach the runtime at all.

9. **CLOSED in v0.27.0 — recursion through `Task.andThen` is stack-safe.**
   Before v0.27.0 each `andThen` step nested Go frames (`AnyTaskAndThen`
   forced the outer task and then the continuation's task inside the same Go
   call), so

   ```elm
   count n =
       if n == 0 then Task.succeed 0
       else Task.succeed n |> Task.andThen (\_ -> count (n - 1))
   ```

   died at two million iterations with the fatal `goroutine stack exceeds
   1000000000-byte limit`. A Task is now data (`rt.SkyTask` holds a task
   node) run by one interpreter (`runtime-go/rt/task_trampoline.go`), which
   pops a bind before it runs the task the continuation returns. The loop
   above, recursion through `Task.onError`, and `Task.sequence` over a long
   list run at a constant Go stack (regression tests:
   `runtime-go/rt/task_trampoline_test.go` at a 1 MB stack cap, and
   `rust/crates/sky/tests/task_trampoline_flow.rs` end to end).
   What remains, by design:
   - A recursive call that is not behind a continuation,
     `step n = step (n - 1) |> Task.map f`, is evaluated while the task is
     BUILT. That is ordinary strict recursion and grows the Go stack as it
     does in Elm; put the recursive call inside `andThen`.
   - A recursion that maps its own result, `\_ -> step (n + 1) |> Task.map
     f`, keeps one pending `map` per level until the innermost step
     finishes. Those frames live on the heap, not the Go stack, and the
     semantics require them.
   `Task.loop` (explicit state) and `Task.forever` (a service loop) stay the
   clearest forms for a long loop.

10. **`Std.Time` reads the host's zone files first.** The IANA zone
    database is embedded in every Sky binary, so every zone works with no
    files on the host, and the Sky.Spa client in a browser uses only the
    embedded copy. On a host that has zone files (`/usr/share/zoneinfo`),
    Go's `time.LoadLocation` reads those first. The server can then use a
    newer or older release of the data than the client. The two disagree
    only for a rule that changed between the two releases. The embedded
    release is the one of the Go toolchain that builds the app (Go 1.26 has
    tzdata 2025c). `Time.zones` lists the names of that release, and a new
    zone appears in it when Sky moves to a newer Go. Workaround: to make the
    server use the embedded copy only, run it with no zone files (a
    `distroless` or `scratch` image), or set `ZONEINFO` to the toolchain's
    `lib/time/zoneinfo.zip`. Two more limits, by design: there are no leap
    seconds (`fromParts` refuses second 60), and `Parts.offsetMinutes`
    drops the seconds of a local mean time offset before about 1900 (use
    `zoneOffset`, which gives seconds).

## Sky.Spa

Sky.Spa (client-side TEA compiled to wasm) is a supported feature; these are its
current scope boundaries — documented so they are not mistaken for bugs. Full
context: `docs/skyspa/overview.md` + `docs/skyspa/design.md`.

* **Web bundle weight → desktop/mobile-embed only.** A real Sky.Spa app is a
  standard Go→wasm bundle of ~9.5 MB raw / ~2.5 MB gzip
  (`examples/60-spa-todos`, measured) — fine for a one-time desktop/mobile-embed
  download, **too heavy for production web** (Elm ≈30 KB). Inherent to Sky's
  reflection-native dispatch (`sky_call` / `reflect.MakeFunc`).

* **Production web (TinyGo / Sky→JS) = v2.** TinyGo cannot compile
  `reflect.MakeFunc`, so shrinking the bundle needs a reflection-free core or a
  Sky→JS backend — both are v2, not built (`docs/skyspa/design.md` §0/§9).

* **The auto-derived client/server split is built.** `sky build` on a `Spa.app`
  entry or a `web:app` target splits the app into a wasm client and a native
  backend (`docs/skyspa/auto-split.md`). What the split cannot carry (a server
  arm it cannot read, two wire records of one name, a model field with no wire
  form) is a build error, and `sky check` reports the same error.

* **Client effect surface is bounded.** Client effects run through a
  single-threaded wasm interpreter: `Cmd.perform` (sync kernels inline; async
  `Http` via `fetch`) and `Sub.every` timers only. `Cmd.publish` is a documented
  client no-op (no session bus in a single tab); `Sub.subscribeTopic` streams
  from the backend's `/_sky/sub` endpoint, and `Sky.Core.WebSocket` uses the
  browser WebSocket API; `Http.Stream` subscriptions are not wired on the
  client.

* **Browser coverage.** The client runs in Chromium and WebKit in the release
  gate's browser e2e scripts (`scripts/spa-*-e2e.sh`); other browsers are not
  tested.

## Roadmap (not active bugs, just deferred)

* **Install-time Go-binding generation deferral.** `sky install`
  currently emits the full `.skycache/go/<pkg>_bindings.go` (Stripe:
  76k FFI symbols, ~330k lines). A future build-time, reachable-only
  generation pass would drop Stripe install from ~8 min to ~10 s.

* **Sub-app Sky-side API.** `MountSubApp` is currently Go-side
  (`rt.MountSubApp` in generated `main.go`). A Sky-side sub-apps
  builder on `Std.App` (e.g. `App.withSubApps [...]` composed onto
  `App.app`) is on the v0.17.x list.

* **Lambda-typed OUTPUT for ALL call sites.** Typed routing for
  `List.map` / `Maybe.map` etc. uses `rt.List_mapT[A, any]` — input
  typed, output `any`. Forcing `B` to concrete would need per-call-site
  monomorphisation that doesn't conflict with Sky's curry shape.

* **Sealed-interface ADT emission (#677).** Would drop the
  rt.Coerce/AsListT floor by ~75 % on UI-heavy examples. Multi-session
  work per CLAUDE.md §0.2 N-strikes circuit-breaker (3 prior swap
  attempts produced regressions — requires re-classification before a
  4th attempt). Not scheduled.

## What was closed in v0.17.0

(Reference for users upgrading from v0.16.x.)

- Negative literal arguments (`f -1` parses correctly as `f (-1)`)
- Multi-line function signatures (both `: T` and `-> T` continuation)
- Zero-arg call shape arity gate (StrictHmArityGate, code `[E2007]`)
- `Css.*` keyword constants are bare values (`Css.zero` not
  `Css.zero ()`)
- `Dict.toList` typed-key inference works inline AND let-bound
- `sky check` empirically validates Go interface satisfaction
- Non-tail-recursive list operations now CPS / accumulator-rewritten
  (13/13 List/Maybe/Result list ops on constant Go stack)
- 3-tuple literals at top-level parse correctly
- Sky.Live `init` receives full `Request` (path / query / method /
  headers / cookies)
- URL-driven route matches fire `Navigate` Msg

Full history in `CHANGELOG.md` + `docs/history/v0.17/`. (This line named
`docs/archive/v0.17-design-notes/`; no `docs/archive/` tree exists — frozen
material lives under `docs/history/`.)
