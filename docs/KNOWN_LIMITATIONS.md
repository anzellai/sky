# Known limitations (v0.34.x)

Active limitations users still hit at HEAD. Each entry explains the gap,
why it exists, and the workaround. Closures across the v0.15 / v0.16 /
v0.17 cycle (parametric record aliases, polymorphic re-instantiation,
wildcard-`any` soundness, panic-class hardening, head-alias unfolding,
auto-TCO for all list ops, negative literal args, multi-line signatures,
zero-arg call shapes, Css keyword constants, FFI interface satisfaction,
Dict typed-key inference, Sky.Live init request shape, URL-driven route
Navigate Msg) are recorded in `CHANGELOG.md` and the per-version archives
under `docs/history/`. This file lists ONLY what's still active at HEAD. Item numbers are
stable (other docs cite them), so a closed item's number is not reused.

## Language (design floor — by intent)

1. **No higher-kinded types.** No `Functor` / `Monad` / `Applicative`
   classes. Sky's type system is Hindley-Milner (intentional). Use
   concrete types and explicit `andThen` / `map` per ADT. A type variable
   with type arguments (`m a`) is the error `[E1019]` (v0.35.0; the
   warning `[W1019]` in v0.34.5, when its arguments were ignored, so
   `m Int -> m String` meant `m -> m`). A bind line in a
   `let` block (`p <- e`, v0.32.0) chains with the `andThen` of the type of
   `e`, chosen when the program compiles: it needs no type class, and one
   block chains one type (`docs/language/syntax.md`, "Bind lines").

2. **No `where` clauses.** Use `let…in` instead. Intentional —
   one bindings construct, two would be a needless surface.

3. **No custom operators.** Only built-in operators (`|>`, `<|`, `++`,
   `::`, arithmetic, comparison). Intentional — reading other people's
   code stays predictable.

## Compiler (defensive bounds)

5. **A very large module costs memory in proportion to its size.** Each
   definition has a step budget (`[E2017]`, v0.33.0,
   `docs/errors/E2017-type-too-complex.md`), but the budget bounds one
   definition, not a module.
   Workaround: split a heavy module across files.

   `examples/19-skyforum` splits its view module this way.

11. **v0.33.0 — deep recursion is bounded by a stack byte budget; two
    residuals remain.** Go has no tail calls, and past a goroutine's stack
    cap it stops the whole process with `fatal error: stack overflow`, which
    no handler sees. A self-recursion whose every self-call is in tail
    position is a loop (no stack growth), for a top-level function and,
    since v0.34.4, for a function defined in a `let` (also nested, and one
    that reads variables of the enclosing function). Since v0.34.5, `let`
    functions that call each other only in tail position (mutual tail
    recursion, `even k = … odd (k - 1)`) are one loop too, when their params
    are plain names and they return one Go type. Two TOP-LEVEL functions that
    call each other in tail position are not a loop: each call is a Go frame,
    and `isEven 10000000` written at the top level ends in `RecursionLimit`.
    Workaround: define the pair inside a `let`, or use `Task.loop`. Every
    other recursion is now
    bounded by the stack it USES, in bytes: `runtime-go/rt/stackhi` reads the
    goroutine's stack bound (assembly on amd64, arm64 and wasm), and
    `rt.StackGuard` raises the classified `RecursionLimit` when the stack in
    use passes the budget (`runtime-go/rt/stack_guard.go`): a 500 for the
    request in a server, exit 1 with a structured log in a CLI. The process
    lives.

    The budget is min(448 MiB, GOMEMLIMIT / 4), 112 MiB on wasm: 7/8 of the 512 MiB stack cap
    the runtime sets, or a quarter of the memory limit the runtime derives
    (or the operator sets), so a deep recursion is a classified error before
    its stack can get the process killed for memory on a small host.
    `App.withRecursionLimit n` raises it in code to what n levels of a
    792-byte level need, up to 448 MiB. No variable raises it;
    `SKY_RECURSION_LIMIT` may only lower the depth limit.

    Where the guard is: every recursive group of emitted functions has a
    depth twin whose `rt.RecGuard` measures the stack every 64 levels; every
    emitted function or closure that calls a function value, or hands a
    function to the runtime or a Go package, opens with `rt.StackGuard`
    (`rust/crates/lower/src/lower/rec_depth.rs`); and every runtime function
    in a recursive group of its call graph or making an indirect call opens
    with one too (the gate `runtime-stack-guards`, `tools/stackguard-lint`).
    Every cycle of calls passes one of them, so a recursion through
    `List.map`, `Maybe.map`, a function parameter or a record of functions,
    and a runtime walk of a deep value built by a fold (`==`, `Json.encode`,
    a view render, a session's encoding) are bounded the same way. A value
    handed to a recursive Go standard-library walk (`fmt`, `encoding/json`,
    gob, xml, `reflect.DeepEqual`, templates) is first checked to nest at most
    10,000 levels (`stackhi.Shallow`; 2,000 on wasm): deeper is
    `RecursionLimit` too. No
    stack frame, emitted or runtime, passes 64 KiB (the same gate, and
    `every_emitted_frame_is_at_most_64_kib`), so the 64 MiB left under the
    cap holds every frame between two checks. `Debug.toString` prints a deep
    value cut off at 64 levels, as before.

    On wasm (a Sky.Spa client) every Go call is also a call of the JS
    engine, whose own stack is far smaller than the Go budget (V8's default
    is 984 KiB, a browser about 1 MiB) and which ends a deep recursion with
    an unclassified `RangeError` that no handler sees. Go's wasm port unwinds
    the engine's stack at every goroutine switch, so the guard yields
    (`runtime.Gosched`) each time the Go stack has grown by 2 KiB since the
    last unwind (`runtime-go/rt/stackhi/host_wasm.go`): the engine's stack
    then holds at most about 150 KiB of Go frames, and the byte budget bounds
    the recursion as on every other target. The Go standard-library walks
    have no guard, so on wasm a value handed to one may nest at most 2,000
    levels (`shallow_limit_wasm.go`; the worst walk measured 6,237 levels in
    a 984 KiB engine stack). The release job proves both under Node at a
    984 KiB engine stack.

    What it does not cover:
    - **Go code reached through FFI that recurses on its own data.** A `sky
      add` binding's own Go recursion has no guard. The Sky side of a
      callback into Sky code is guarded.
    - **A host whose start-up self-test fails.** Every GOARCH Go supports
      reads the stack bound (`runtime-go/rt/stackhi/stackhi_*.s`; the
      release job runs it natively on amd64, arm64 and wasm and under
      qemu-user on riscv64, ppc64le, s390x and loong64). A host where the
      start-up self-test still fails says so loudly on stderr and keeps the
      depth counters only (677,867 levels): there a recursion through a function value,
      a runtime walk of a deep value, or a frame larger than about 790
      bytes per level can still reach Go's cap.
    - **Targets where the runtime does not build.** mips64, mips64le and
      big-endian ppc64 build no Sky app: the runtime's SQLite
      (`modernc.org/sqlite`) has no port for them. A 32-bit target is
      refused (item 12).

    Cost: one `rt.StackGuard` (about 2 ns) per call of a function or closure
    that calls a function value, so a function that calls its function
    argument once per element pays it per element, unless every function
    argument of the call is a leaf (a closure that calls no Sky function and
    no function value): such a call goes to an unguarded copy and costs what
    it did before the guard (`CHANGELOG.md` v0.33.0 and
    `docs/perf/runs/c4-guard-cost-20261205` have the measurements). The runtime's list kernels carry no guard: their
    callers do, so they stay inlinable.

12. **v0.33.0 — Sky does not build for a 32-bit Go target.** `sky build`,
    `sky check`, `sky run` and `sky test` refuse `GOARCH=386`, `arm`,
    `mips`, `mipsle` and every other GOARCH whose Go `int` is 32 bits:

    ```text
    sky build: Sky does not build for GOARCH=arm: Sky's Int is 64 bits and Go's int is 32 bits on this target.
    ```

    Why: Sky's `Int` is Go's `int`. On a 32-bit target it is 32 bits, so the
    same program overflows, or gives another answer, where a 64-bit build
    does not. The runtime's test suite assumes a 64-bit `Int` and does not
    compile there, so such a target is not tested. The decision reads the
    `GOARCH` environment variable (every `go build` inherits it), else
    `go env GOARCH` (`rust/crates/project/src/go_cmd.rs`, `int_width_refusal`).

    Workaround: build for `arm64` or `amd64`. A browser client
    (`GOOS=js GOARCH=wasm`) and `GOOS=wasip1 GOARCH=wasm` are not affected:
    Go's `int` is 64 bits on wasm. The runtime's stack-guard assembly for
    the 32-bit GOARCHes stays, and the release job still vets it.

## rt.Coerce residual surface (documented sound — not a soundness gap)

6. **`rt.Coerce`-family narrowing calls remain at typed boundaries**
   (sealed-iface ctor narrowing, parametric record alias, typed list,
   container, primitive, tuple, map/dict, generic-param erasure).
   **182 call sites** on the canonical `examples/26-ui-showcase`
   benchmark — `26-ui-showcase  adapter=0  dispatch=0  narrow=200` in
   `rust/crates/xtask/coerce_floor.golden`, which is the gate's own
   census over exactly this `rt.Coerce`/`rt.As*`/`rt.Field`/`rt.SkyCall`
   set.

   **All sites are documented sound** with explicit per-class
   soundness proofs in `docs/history/v0.17/rt-coerce-residual-surface.md`. The
   synchronous-panic gate (`defer rt.LogPanicAndExit()`) catches any
   panic that does fire and routes it to an `Err`-classified clean
   exit. A project's own custom types are emitted as sealed Go
   interfaces. The stdlib ADTs (`Sky.Core.*`, `Std.*`, `Sky.Http.*`, for
   example `Element` and `Attribute`) are not (`should_seal_prefix` in
   `rust/crates/lower/src/lower.rs`, doc 14 §4), and they hold most of the
   sites that remain.

## Sky.Live

7. **Two Sky.Live apps in separate processes behind one origin share the
   `sky_sid` cookie.** Each app writes `sky_sid` with `Path=/`, so a browser
   that uses both under one host name overwrites one session with the other.
   Apps served from one process have their own cookie (`sky_sid_<name>`,
   `App.withName`), and so does an in-process sub-app (`sky_<prefix>_sid`).
   Workaround: serve each app on its own host name, or from one process
   with `App.serve`.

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

9. **Two Task recursions still grow, by design.** Recursion through
   `Task.andThen` / `Task.onError` and `Task.sequence` over a long list run
   at a constant Go stack (the Task trampoline, v0.27.0,
   `runtime-go/rt/task_trampoline.go`).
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
    release is the one of the Go toolchain that builds the app (Go 1.27.5,
    which CI uses, has tzdata 2026c; Go 1.26 has 2025c). `Time.zones` lists the names of that release, and a new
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
  `Http` via `fetch`), the timers (`Sub.every`, `Sub.everyWithTime`), the
  browser subscriptions (`Sub.onFragment`, `onQuery`, `viewport`,
  `onBreakpoint`, `connection`), `Std.Nav` and widget islands
  (`docs/skyspa/overview.md` has the list). `Cmd.publish` is a documented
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

* **Typed output for every higher-order call.** `List.map f xs` emits
  `rt.List_mapT[A, B]` with both types where the lowering can prove them (a
  named function, for example). `Maybe.map` and other stdlib wrappers still
  pass `func(any) any`, which is a `rt.Coerce` site of item 6.

