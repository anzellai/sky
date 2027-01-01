# AGENTS.md

> Agent-agnostic guide for AI tools (Claude, Copilot, Cursor, Codex, …)
> working in the Sky repository. It is the **source of truth**; tool-specific
> files layer on top of it (Claude Code reads `CLAUDE.md`, which imports this
> file and adds Claude-Code-only operational rules).
>
> **Progressive disclosure.** This file is deliberately lean. It teaches the
> language, the app-building decisions, and the non-negotiable rules, then
> points you at two authoritative, always-current sources for depth:
>
> - **`sky doc <Module>`** — the live stdlib API (typed signatures + summaries +
>   examples), generated from the stdlib source, so it never drifts. Prefer it
>   over any hand-copied API table. `sky doc --list` enumerates every module;
>   `sky doc --serve` opens a browsable server.
> - **`docs/`** — deep dives (architecture, Sky.Live, Std.Db, Std.Ui, auth,
>   tooling). The map is in the [Deep dives](#deep-dives) table below.

## What Sky is

Sky is an Elm-family, purely-functional language that compiles to **typed Go**.
One language for the whole stack: web UIs (Sky.Live), HTTP/JSON APIs, CLIs, TUIs,
desktop apps, background jobs. The design goal is **"if it compiles, it works"** —
no user-written FFI, no nulls, no **silent** wrong answers, and no runtime panic
from well-typed code, clear errors, batteries-included stdlib.

**The one honest carve-out: partial arithmetic primitives fail LOUDLY, never
silently.** A well-typed `10.0 / 0.0` has no answer Sky can represent (there is
no `Inf`/`NaN` shape), so it raises a *classified* `DivisionByZero` — recovered
per-request to a 500 in a server, or exit(1) + a structured log in a CLI — and
is caught by the whole-app panic net (`docs/architecture/sky-stdlib-correctness.md`
§2.9; `classifyPanic` in `runtime-go/rt/panic_recover.go` names the thirteen panic
classes, `Unexpected` included; `docs/security/soundness.md` lists every place
well-typed code can still fail, with its guard and its gate). It is never a silent wrong value (integer `//`/`%` by zero *are* total
and return 0, matching Elm). `Json.Encode.encode` of a NaN or infinite `Float`
fails the same way, as a classified `JsonEncodeFailure`, never an empty
string, and `Decimal.toInt` / `toMinor` / `Money.toMinor` past the 64-bit Int
range (or `Decimal.toFloat` past the Float range) fails as a classified
`NumericOverflow`, never a wrapped number. Int arithmetic is checked the same
way (v0.33.0): `+`, `-`, `*`, `^`, negation, `minInt // -1` and `abs minInt`
past the 64-bit range, and `round` / `floor` / `ceil` / `trunc` of NaN, an
infinity or an out-of-range Float, fail as `NumericOverflow`; code that wants
wrap-around (a hash, a seed) says so with `Math.wrapAdd` / `wrapSub` /
`wrapMul` / `wrapNegate`. A recursion that uses
more stack than its budget (min(448 MiB, GOMEMLIMIT / 4); a non-tail call, a
recursion through a callback such as `List.map render children`, or a walk of a
deep value by `==`, `Json.encode` or a view render; `App.withRecursionLimit`
raises the budget in code) fails as a classified `RecursionLimit`, never a
fatal Go stack overflow that ends the process (`docs/KNOWN_LIMITATIONS.md`
#11). Code that divides by a value it does not control should zero-guard the
divisor; a fallible `Maybe`-returning division is an offered convenience, not a
soundness requirement. "No runtime panic" therefore means *no UNCLASSIFIED panic and no
silent corruption* — the property a service actually needs.

The compiler is the **Rust rewrite** (cargo workspace at `rust/`). The retired
Haskell compiler, once its byte-for-byte differential oracle, was removed from
the tree in v0.29.0 (`docs/history/legacy-compilers.md`; tag `v0.28.1` is the
last that has it). Current line: **v0.35.x**.

Decimal places and computed exponents are bounded to -100000 through 100000.
Outside this range they fail as `NumericOverflow`. `Money.allocate` requires
1 to 10000000 parts. A smaller count fails as `DivisionByZero`, a larger one
as `NumericOverflow`. Validate external counts before the operation.

## Language essentials

Sky's surface is Elm. If your training on Elm is thin, read this section
carefully — it is the part that catches models out.

```elm
module Main exposing (main)

import Sky.Core.Prelude exposing (..)      -- Result/Maybe/identity/… autoloaded
import Sky.Core.List as List
import Std.Log exposing (println)

type alias User = { name : String, age : Int }   -- record alias
type Msg = Increment | Decrement                 -- tagged union (ADT)

greet : User -> String                            -- type annotation (optional but preferred)
greet u =
    "Hi " ++ u.name

update : Msg -> Int -> Int
update msg count =
    case msg of                                   -- case is exhaustiveness-checked
        Increment -> count + 1
        Decrement -> count - 1

main =
    println (greet { name = "Ada", age = 40 })
```

Core syntax you must get right:

- **Pipelines**: `x |> f |> g` (left-to-right), `f <| x` (right-to-left).
- **Lambdas**: `\x -> x + 1`. **Cons**: `head :: tail`. **Lists**: `[ 1, 2, 3 ]`.
  **Operator sections** (v0.34.4): `(op)` is `\a b -> a op b`, as in Elm:
  `List.map2 (::) heads tails`, `List.foldl (+) 0 xs`.
- **`let … in`** for locals; **`case … of`** for pattern matching (must be exhaustive
  at every depth: `Ok (Just v)` with `Err e` misses `Ok Nothing`, and a
  `case ( msg, page )` must cover every pair; `[E3001]` shows a missing value,
  add that branch or a `_ ->`).
  A name is defined once per `let` block (`[E1002]` names both lines,
  v0.35.7); an inner `let`, lambda or `case` arm may shadow it.
  A let-bound function is polymorphic, like a top-level one (let-generalisation
  under the value restriction, `docs/language/types.md`). Local functions of one
  `let` may call each other (mutual recursion), in any source order. Tail calls
  among them are one loop (v0.34.5), so a deep walk between them does not hit
  `RecursionLimit`; top-level mutual tail calls still use one Go frame each.
  Numeric polymorphism selects Int or Float before arithmetic runs. Partial
  application evaluates supplied arguments once. Captured values stay fixed
  across a caller's tail-recursive iterations.
  A `()` parameter preserves inferred numeric bounds. Discarded arguments
  are evaluated too, including in a tail call.
  Unannotated recursive peers share monomorphic types before generalisation.
  Forward references preserve inferred bounds through the full helper chain.
- **Bind lines** (v0.32.0): inside a `let` block, `user <- fetchUser id` runs the
  Task (or `Result`, `Maybe`, decoder) and names its result for the lines below;
  the `andThen` comes from the type of the expression. `name = task` names the
  Task itself. `<-` is valid only as a `let` line (`[E0001]` elsewhere), and one
  block chains one type. See "Effect and control-flow style" below.
- **Field access**: `model.user.name`; `Shape.origin.x` is field `x` of the
  qualified value `Shape.origin`.
- **Record update**: `{ user | age = 41 }` (keeps every other field).
- **Import aliasing**: `import Std.Db as Db exposing (Store)`.
- **Multiline strings**: triple-quoted with `{{expr}}` interpolation; `\{{` escapes.
- **Negative literal args**: `f -1` parses as `f (-1)`; `f - 1` is subtraction.
- **Int to Float**: `toFloat n` (Prelude, as in Elm). Float to Int: `Math.round` / `floor` / `ceil` / `trunc`.
- **Reserved words**: `module exposing import as type alias if then else case of let in`.
  One of them used as a name is one parse error that names it. `foreign`, `where`
  and `port` are ordinary names.
- **JSON**: `Pipeline.optional name dec default` gives `default` only when the
  field is absent or `null`; a present value `dec` rejects is an `Err` (since
  v0.27.12). `Decode.nullable` / `Decode.maybe` / `Decode.null` are as in Elm.
  An object with keys not known in advance reads with `Decode.dict` /
  `Decode.keyValuePairs` (byte-wise key order) and writes with `Encode.dict`;
  `Decode.lazy` / `Codec.lazy` name a recursive decoder or codec (v0.31.0).
  JSON text that repeats a key in one object is an `Err` naming the key, in
  every decoder (`Codec`, `Codec.auto`, Sky.Spa, a Store JSON column), since
  v0.31.0. `Codec.dict` with a scalar key (String, Int, Float, Bool, Char, enum) writes a JSON
  object, byte for byte what `Codec.auto` writes, and still reads the older
  `[key, value]` pairs array.
- **Ordering (v0.35.0, as in Elm)**: `type Order = LT | EQ | GT` and `compare :
  comparable -> comparable -> Order` are in scope with no import, and
  `List.sortWith` takes a comparator that returns an `Order`:
  `List.sortWith (\a b -> compare a.age b.age) people` (swap `a` and `b` to sort
  descending). `Decimal.compare` gives an `Order` and `Money.compare` a `Result
  Error Order`. An `Int` comparator is `[E2001]` with the fix. A module that
  declares its own `LT` / `EQ` / `GT` uses its own; an imported one used bare is
  `[E1017]` (qualify it), two `exposing (..)` imports of one are `[E1012]`.
- No custom operators, no `where` clauses (use `let`), no higher-kinded types (HM only):
  a type variable with arguments (`f : m Int -> m String`) is the error `[E1019]`
  (v0.35.0; the warning `[W1019]` in v0.34.5): write the concrete type.

**Collection costs (v0.29.0) — every `List` / `Dict` / `Set` / `Array` /
`String` function states its cost in a `-- Cost:` line (`sky doc`).** `x :: xs`
is amortised O(1), so the accumulator loop `go (x :: acc) rest` plus one
`List.reverse` is O(n); replacing a head or consing twice onto one shared tail
copies (O(n)). To build a string, cons the pieces and call `String.concat
(List.reverse pieces)` once (`++` in a loop is O(n²)). Walk a string with
`String.uncons` / `foldl` / `toList`; every String index counts code points.
Use `Sky.Core.Array` for indexed access (`get` / `set` O(log32 n), `push`
amortised O(1); `insertAt` / `removeAt` / `append` / `slice` O(log n) with the
old array shared, so a text buffer of lines with an undo history is an
`Array String`). A `Dict` write copies the map (O(n)): for many entries build
a list and call `Dict.fromList` once. Go code reached through FFI must treat a
list argument as read-only (`docs/ffi/boundary-philosophy.md`).

**Effect boundary — the single most important rule.** Every observable side
effect returns `Task Error a`. Pure code is bare `a`; fallible-pure is
`Result e a` / `Maybe a`; effects are `Task Error a`. Never use `String` as an
error type — always `Result Error a` / `Task Error a`.

```elm
-- pure          : String.length, List.map, Crypto.sha256
-- fallible-pure : String.toInt : String -> Maybe Int
--                 Encoding.base64Decode : String -> Result Error String
-- effect        : File.readFile, Http.get, Db.query, Time.now → Task Error a
-- Go FFI        : any `sky add` binding                   → Result Error a
```

**Go FFI is the one exception, on purpose.** A `sky add` binding returns
`Result Error a`, not a Task: the Go call runs where the expression is
evaluated, and the Result reports Go errors, conversion failures, nil-receiver
access and recovered panics as `Err`. Pointers to plain data use `Maybe`; an
opaque Go nil handle may be returned and forwarded to another Go binding.
It is not ordinary Sky data; accessing it through a method or field yields
`Err`. Handling it at each call site marks where the code leaves Sky's
guarantees, so prefer the stdlib and keep FFI for what it does not cover.
To run a call later, off `update`, wrap it yourself:
`Task.lazy (\_ -> Pkg.call args) |> Task.andThen Task.fromResult`. The checker
enforces the `Result` from the binding's pinned signature (v0.27.0): using a
call's result as the bare value is an `[E2001]` type error, and `Sky.Ffi`
(`kernel` / `call` / `callPure` / `callTask`) is stdlib-only (`[E1011]`, under
any qualifier: `Webview.kernel` is refused too): call the typed stdlib function
or a `sky add` binding. A fetched `.skydeps` package is type-checked like your
own code on every build and gets no `Sky.Ffi`. The Go surface (format 3, from
`sky install`) types every value by its Go type: a Go value with no Sky form is
its own nominal type (`Pkg.Router`), never usable at another type; a Go pointer
to a non-opaque type is a `Maybe` (nil is `Nothing`) in every position; a map
keeps its `int` / `float` / `bool` key type; a callback is typed from the Go
signature, result included; an integer out of range across the boundary is an
`Err`; and a Sky value where Go wants an interface is `[E2013]`. See
`docs/ffi/boundary-philosophy.md`.

**Stability and semver.** `docs/policy/stability.md` says what a version
number promises: a patch never needs a code change (the release refuses a patch
whose CHANGELOG section says "Breaking"), and a minor only adds, from v1. Each
stdlib module is **stable** or **experimental** (a `-- @stability` line above
its `module` header; `sky doc` and the LSP hover on an import show it,
`sky doc --list` groups the experimental ones, and a build that imports one
prints a one-line note). An experimental module (`sky doc --list` names them, and the table in
`docs/policy/stability.md` lists each with its reason) can change in any
release. A new stdlib module states its tier, or `cargo test`
fails.

**Upgrading a v0.34 project?** `docs/migration/v0.35.md` lists every change.
`compare` returns an `Order` (`LT | EQ | GT`) and `List.sortWith` takes an
`Order` comparator (`[E2001]` with the fix), `Decimal.compare` / `Money.compare`
follow, and a type variable with arguments is `[E1019]`.

**Upgrading a v0.34 project?** `docs/migration/v0.35.md` lists every change.
`compare` returns Elm's `Order` (`LT | EQ | GT`, in scope with no import), and
`List.sortWith` takes a comparator that returns one: an `Int` comparator or a
`compare a b < 0` is `[E2001]`, and the error shows
`List.sortWith (\a b -> compare a.age b.age) people`. `Decimal.compare` gives
an `Order` and `Money.compare` a `Result Error Order`. A module's own `LT` /
`EQ` / `GT` win in that module; an imported one used bare is `[E1017]` (qualify
it). A type variable with arguments (`m Int`) is the error `[E1019]` (the
warning `[W1019]` in v0.34.5).

**Upgrading a v0.33 project?** `docs/migration/v0.34.md` lists every change.
The connection URL decides TLS to PostgreSQL and Redis, and nothing is
refused: in production a remote PostgreSQL URL with no `sslmode` whose
connection is not verified TLS gets a start-up warning (write
`sslmode=verify-full`, or declare `sslmode=disable` behind a service mesh).

**Upgrading a v0.32 project?** `docs/migration/v0.33.md` lists every change.
v0.33.0 is a security release with breaking changes. Among them: every
password and token argument of `Std.Auth`, `Jwt.decode`,
`Middleware.withBasicAuth` and `Std.Email` is a `Secret` (`[E2001]`: write
`Auth.login db form.email (Secret.fromString form.password)` in the server
arm); a Sky.Spa (`web:app`) backend refuses a request value the page could
not have sent (no builder needed; `App.withPublicRpc` / `withClientInput` are
deprecated no-ops, `[W1105]`); a 32-bit Go target is
refused; `==` on a shape that holds a `Secret` or a key is `[E2018]`; a number
that does not fit its typed slot at a call or decode boundary is
`NumericOverflow`, not a wrapped value; a `Middleware.withCors` origin counts
on its own route only; and test mode refuses a public bind.

**Upgrading a v0.31 project?** `docs/migration/v0.32.md` lists every change.
Among them: `Std.Db.Decode` has its own `Decoder` type, and the bare `Decoder`
(written with no import) is the JSON decoder, so a row, TOML or XML decoder
written as the bare `Decoder` is `[E2001]` (write `DbDecode.Decoder`,
`Config.Decoder`, `XmlDecode.Decoder`). A pattern in a lambda or
function parameter or a `let` destructure must match every value: `\(Just x)
-> x` is `[E3001]`, use `case`. Bind lines (`p <- e` in a `let` block) are new,
and `<-` outside a `let` block is now the parse error `[E0001]` (it was
`[E1014]`). The new `Task.toResult` meets `Maybe.toResult`: under two
`exposing (..)` imports a bare `toResult` is `[E1012]`, so write
`Task.toResult` / `Maybe.toResult`. `Task.bestEffort` and `Task.unless` are new
as well.

**Upgrading a v0.30 project?** `docs/migration/v0.31.md` lists every change,
split into loud, loud at run time and silent. Among them: `Codec.dict` with a
scalar key writes a JSON object (it still reads the old pairs array), a JSON
key two times in one object is refused, `Time.fromParts` refuses an invalid
date and a local time the clocks skip or repeat (`fromPartsWith Compatible`
keeps the old answer), zone names are exact and `"Local"` is refused, and new
names (`dict`, `lazy`, `char`, `zones`, `withDocument`, the `Std.Time`
`Disambiguation` constructors, and in v0.31.1 the `Std.Bundle` names
`Encryption`, `ExemptEncryptionOnly`, `NonExemptEncryption`, `withEncryption`)
can be `[E1012]` under `exposing (..)`.

**Upgrading a v0.29 project?** `docs/migration/v0.30.md` lists every change,
split into loud (fails to compile, the error shows the fix) and silent. Among
them: a routed app's pages must have the type of the model's `page` field
(`[E2001]`, also through helpers and the raw `Live` / `Spa` routes, which now
take the page type: `Route page`), an undefined type name is `[E1001]`,
`HttpRequest` has the field `minRemaining`, new stdlib names (`Task.timeout`,
`Live.routeParam`, `Sub.viewport` and more) can be `[E1012]` under
`exposing (..)`, and a Sky.Spa app with a project module named `Shared` is
refused.

**Upgrading a v0.28 project?** `docs/migration/v0.29.md` lists every change,
split into loud (fails to compile, the error shows the fix), loud at run time
and silent. Among them: `Sky.Core.Regex` takes a compiled `Regex`
(`Regex.fromString` is the only constructor, a literal pattern is checked at
compile time, `[E2014]`), a new stdlib name that two `exposing (..)` imports
both export is `[E1012]` (qualify it), a value defined in terms of itself is
refused, every type variable in an annotation is rigid (v0.29.2: `init : a ->
…` whose body reads its argument as a `Dict` is `[E2001]`; write the type the
body uses), `Std.Image` refuses images over its decode limits, and a Sky.Live
session in a persistent store whose model holds a `Dict` starts fresh once
after the upgrade.

**Upgrading a v0.26 project?** `docs/migration/v0.27.md` lists every change
that stops the build (the error links its entry) and every change that
compiles but behaves differently, one bullet each. Among them: the value
restriction (`[E2012]`: a top-level value with no parameters is not
polymorphic inside a `Ref`, `Cache`, `Codec` or `Table`), `any` in your own
annotation is a hole the body fills (not a cast), ordering needs a
`comparable` type, `Codec.auto` / `App.withDurable` / `Auth.signToken` need an
encodable type (no function, `Secret`, key or handle), `Crypto.aesGcmEncrypt`
/ `chacha20Encrypt` return a `Task`, `Auth.verifyToken` returns `Result Error
Json.Value`, and a `Cookie` value goes through `Server.addCookie`.

A root `let _ = someTask` runs the Task once when its type is known
statically, including from an annotation. A wildcard inside a tuple pattern
discards Task data without running it. Ordinary function values and
unconstrained polymorphic discards stay latent. A top-level
zero-arg binding is **memoised** (a CAF — evaluated once, cached): `db =
Task.run (Db.connect ())` opens one shared pool; but `newId = Task.run Uuid.v4`
freezes to ONE uuid — for a fresh value per call make it a function
(`newId _ = …`; call `newId ()`). The compiler warns when a memoised binding
forces a fresh-value kernel (Uuid/Random/Time/Crypto.random).

Full effect surface, bridges (`Task.fromResult`, `Task.onError`, …), and the
two-level error pattern: `docs/stdlib.md` + `sky doc Sky.Core.Task`.

**Effect and control-flow style — bind lines, flat and named, not nested.**
A `let` block chains effects with **bind lines** (v0.32.0): `p <- e` runs `e`
and binds its result to `p` for the rest of the block, and the later lines and
the `in` body are the continuation (`e |> M.andThen (\p -> rest)`). The
`andThen` comes from the type of `e`: `Task`, `Result`, `Maybe`, a decoder
(`Json.Decode`, `Std.Db.Decode`, `Std.Config`, `Std.Xml.Decode`), or your own
type whose module exposes `andThen : (a -> T b) -> T a -> T b`. A plain
`x = someTask` line still binds the TASK value, not its result.

```elm
recordVisit : Ref Stats -> Task Error Stats
recordVisit ref =
    let
        stats <- Sync.get ref
        now <- Time.now ()
        next = { stats | visits = stats.visits + 1, lastSeen = now }
        _ <- Sync.set next ref
    in
        Task.succeed next
```

The rules: `=` and `<-` lines mix in any order; a bind line splits the block,
and a line cannot see a name defined below a bind line (`[E1001]`, the hint
says to move it up); all bind lines of one block chain ONE type, and the `in`
body has it too (a `Maybe` bind line in a `Task` block is `[E2001]`: bridge with
`Task.fromResult` / `Result.fromMaybe`); the pattern must match every value
(`(Just x) <- e` is `[E3001]`); the type of `e` must be known (`[E2015]`,
annotate the function) and have an `andThen` (`[E2016]`); no `x : T` line on a
bind line; `<-` outside a `let` block is `[E0001]`. Recursion through a Task
bind line is stack-safe, like `Task.andThen`. The levers, in order: **bind
lines** for a sequence whose later steps need earlier results; a flat
`t |> andThen step1 |> andThen step2 |> map finish` when each step only feeds
the next; a NAMED step function over a long inline lambda; `map` for the
terminal pure transform (never `andThen (\x -> succeed (f x))`); `map2` /
`andMap` for INDEPENDENT tasks; `sequence` / `parallel` for a LIST of effects
(`Task.sequence [ t1, t2, t3 ] |> Task.map (\_ -> ())`); `Task.bestEffort t`
(run `t`, ignore its error), `Task.unless cond t` (run `t` only when `cond` is
`False`) and `Task.toResult t` (the outcome of ONE step as a `Result`, so a
`case` handles that step's error and an `onError` does not swallow the errors
of the other steps). `templates/AGENTS.md` carries the worked before/after for
scaffolded projects.


**Recursion through `Task.andThen` is stack-safe; `Task.loop` is the clearer
form for a long loop.** Since v0.27.0 a Task is data run by one interpreter (the
Task trampoline, `runtime-go/rt/task_trampoline.go`), which pops an `andThen`
before it runs the task its continuation returns. So
`step n = work |> Task.andThen (\_ -> step (n + 1))` runs at a constant Go
stack, and two million iterations finish (before v0.27.0 they died with a fatal
stack overflow that no error handler saw). The same holds for recursion through
`Task.onError`, and for `Task.sequence` over a long list. Prefer
`Task.loop step initial` when the loop's state is explicit — `step : state ->
Task e (Step state a)` returns `Loop newState` to go again or `Done result` to
stop (`import Sky.Core.Task as Task exposing (Step(..))`) — and `Task.forever
task` for a loop that only stops on an error (a poller, a serve loop). Two limits
stay: a recursive call that is NOT behind a continuation (`step n = step (n - 1)
|> Task.map f`) is evaluated while the task is BUILT, which is ordinary strict
recursion and grows the stack as it does in Elm; and a recursion that maps its
own result (`\_ -> step (n + 1) |> Task.map f`) keeps one pending `map` per level
on the heap, which the semantics require.

**A Task program reads a WebSocket with Tasks, and can host a Live app.** Outside
a TEA loop, read a `Sky.Core.WebSocket` with `WebSocket.receive` /
`receiveWithin ms` / `forEachMessage` (a socket has one reader: a Sub or a Task,
never both). To serve a Sky.Live UI from a program that also does other work,
mark the app `App.withEmbedded` and `Task.spawn (App.run app)`: it then installs
no signal handler and never exits the process, and a failure to start is its
Task's `Err` (`docs/skylive/embedded.md`). To also STOP it, use `App.serve app`
(succeeds once listening, returns an `App.Running`), `App.address running`
(`host:port`; port `0` picks a free one) and `App.stop running` (graceful,
bounded, idempotent); each served app has its own session namespace (cookie
`sky_sid_<name>`, named by `App.withName "<name>"`, else by its port; port 0
with a durable store needs the name), and the Sky Console is one per process. A server that needs the frame type uses
`Ws.withOnFrame` (`Text` / `Binary`) instead of `withOnMessage`. A Sky.Spa
client (`web:app` and the other client targets) holds its own socket over the
browser WebSocket API: `WebSocket.connect "/ws"` runs in the client and is
same-origin (it passes `connect-src 'self'`); serve it with `App.api "GET /ws"`
and `Ws.upgrade`. A Sky.Spa client runs every Msg once, in arrival order, and
several server RPCs can be in flight together. A server arm whose model write
reads no server data runs async: the client makes that write when the Msg
runs, also through `case` / `if` / `let` and top-level helpers called with all
their arguments, and a `Cmd.none` branch sends no request and dispatches
nothing, as on Sky.Live. An arm whose model write needs server data (or reads
the signed session) holds later Msgs until it answers; the build prints a
`holds later Msgs` note naming each such arm and the change that makes it
async (`docs/skyspa/overview.md`, "Msg order and server calls"). While input
Msgs wait behind a hold, the client does not write that control's value (the
box keeps its letters and caret), and an input Msg the split proves commutes
with the hold (`Spa.withHoldFree`) runs at once. `App.withLatestRpc [ "Search" ]`
(v0.35.8) makes a Msg's server call latest-wins: a newer call of that Msg from
the same page cancels the older one (the client drops its answer, and its
outbound HTTP and database statement stop); list only a Msg whose arm may stop
part way, such as a search.
The client re-sends a transiently failing request by itself (no answer, a
30 s timeout, 408 / 425 / 429 / 502 / 503 / 504; full-jitter backoff, `Retry-After`
wins, in failure order, 8 attempts or 60 s), shows a quiet "Reconnecting…" only
after 3 s and the red Retry bar only once the budget is spent, so
`App.withRpcError` receives FINAL errors only: write no app-level network
banner. `Sub.connection` (`Online | Reconnecting | Offline { pending }`) is for
an app that wants its own indicator. `Sub.every` is a wake-up, not a clock:
use `Sub.everyWithTime` and read the time the tick carries; a tick whose
update calls the server is coalesced and held back while the page is hidden
(`docs/skyspa/overview.md`, "Network resilience").

**Request host and binary data.** A `Sky.Http.Server` handler, an `App.api`
route and the `App.withRequest` hook get `req.host`: the name the client used,
port included (`"a.localhost:8000"`), also in `req.headers` under `"Host"`. An
app that serves several domains reads it. Header names are case-insensitive:
`req.headers` (and an HTTP client's `resp.headers`) holds each name in canonical
form (`X-Sky-Api-Key`, `X-Real-Ip`) whatever case the client sent, so read a
header with `Server.header name req` / `Http.header name resp`, which ignore
case. `Dict.get "x-sky-api-key" req.headers` never matches, and `sky check` warns. `Server.bytes contentType bytes`
answers binary data byte for byte, and `File.writeBytes path bytes` writes it
(a `Bytes` is a `String` whose bytes need not be UTF-8, e.g. from
`Bytes.fromBase64`). `List.repeat n x` is `n` copies of `x`, as in Elm.

**A host that cannot keep cookies** (a native shell whose custom scheme drops
`Set-Cookie`, some embedded web views) uses `App.withSessionTransport
HeaderToken` (code only since v0.33.0): the Sky.Live session id
travels in the `X-Sky-Session` header, the server stores only its hash, and the
header is the CSRF defence. Sky.Live only (a `web:app` build refuses it), and a
full page reload starts a new session (`docs/skylive/architecture.md`).

## Writing a Sky app — interview first, then architect

**You are the front line. Lead with questions — do not guess.** When a user
says "build me X in Sky", your first job is not to write code; it's to
understand *what they are actually building* and *what it has to survive*, then
propose the scope + architecture. Production-grade code does not survive
guesswork, and over-engineering a weekend project wastes everyone's time. Ask
**one focused question per genuine ambiguity**, propose sensible defaults for
the rest, and confirm the shape before building beyond a proof of concept.

### Question 0 — what is this for? (the tier drives everything)

Ask this first. A single answer reshapes most of the decisions below:

| Tier | Meaning | Leads to |
|---|---|---|
| **Prototype / pet / internal** | one user or a trusted few, runs on one machine, "lost on restart is fine", ships today | `sqlite` (or `memory`) · session store `memory`/`sqlite` · auth optional · single local binary or one VM · local logs + the embedded console · **no** Postgres/Redis/K8s ceremony |
| **Production** | real users depend on it, must survive restarts + scale + failures, has an SLA | Postgres · **shared** session store (redis/postgres) · `Std.Auth` (or OAuth) · sticky sessions + cross-instance pub/sub if multi-replica · `ENV=production` gate · structured logs + OTel / console hub · file migrations committed |

Don't force production ceremony on a pet project, and don't let a "quick
internal tool" that's clearly headed for real users ship on `memory` sessions.
If the user is unsure, ask what happens if the process restarts and how many
people will use it — that usually settles the tier.

### The other decisions to confirm

Once the tier is known, most of these have an obvious default — surface the
non-obvious ones as questions:

1. **App shape** — the biggest fork. Web UI? headless API? terminal? desktop?
   one-shot job? (see the matrix below). Full-stack (server-driven UI) is Sky's
   sweet spot — **Sky.Live** — one language, no separate front-end. Reach for
   **Sky.Http.Server** only when there is no browser UI, **Sky.Tui** for a
   terminal UI, **Sky.Cli** for a job/CLI, **Sky.Webview** for desktop.
2. **Persistence** — SQLite (embeds, single-file — great default for tier-1) /
   PostgreSQL (multi-instance) / Firestore / Redis / none.
3. **Auth** — none / `Std.Auth` (you own users) / OAuth / external (Auth0/Clerk).
4. **Sky.Live session store** — memory (dev only) / sqlite / redis / postgres.
   *Required even when the primary DB differs.* Shared store the moment there is
   more than one replica.
5. **Deployment target** — local binary / Docker / Cloud Run / Kubernetes / VM.
   Ask what the host *is*, because a Sky.Live app plus its own embedded
   PostgreSQL fits comfortably in **1 GB**, and most people over-provision.
   The measured facts, each with its run, commit and caveats, are in
   **`docs/perf/sizing.md`** (moved there from this file in v0.29.0). The
   short form:

   - An idle app binary is **~21–27 MB**; a settled app under real traffic
     **~56 MB**. Embedded PostgreSQL adds **+21.9 MB** idle, **+28.4 MB** with
     sessions written through it. The whole machine before sessions measured
     **~382 MB** (app alone) and **~410 MB** (with embedded PostgreSQL).
   - PostgreSQL is a fixed block (a flat 6-connection pool), not a per-session
     tax.
   - **CPU binds ≈9–18× before memory.** An e2-micro holds ~450 sessions but
     is unusable past ~50; an e2-small sustains 64.3 int/s at 300 sessions
     (commit `3ed83c08`). Count physical cores, not vCPUs.
   - The runtime derives `GOMEMLIMIT` and sets `GOGC=400` under it; an explicit
     `GOGC` / `GOMEMLIMIT` always wins. There is no `sky.toml` knob.
   - On a burstable e2 instance the first run after idling overstates sustained
     capacity by ~2.7×. Plan with the sustained figure.
   - Interaction cost tracks view size (`view` re-runs in full), not the diff.
   - A single `--embed` instance has no replica and no backup timer: a
     `pg_dump` schedule is the operator's to add.

   Quote a per-session number **with its view size and its `GOGC`**, or it
   will be wrong. Never quote a number no run in `docs/perf/runs/` measured.
6. **Observability** — local logs + embedded console / central console hub /
   OTel collector (Honeycomb / Tempo / Datadog).

When in doubt, ask one focused question rather than heroically guessing — then
build with the stdlib defaults, which already make the app survive a restart,
scale horizontally, refuse cross-tenant reads, and emit traceable logs *when the
tier calls for it*.

### App-shape matrix

| User wants | Use | Entry point |
|---|---|---|
| Web app (forms, real-time, UI state) | **Sky.Live** | `App.app {…}` + `--target web` (default) |
| Client-rendered SPA / cross-platform client loop | **Sky.Spa** | `App.app {…}` + `--target web:app` (or `desktop`/`mobile`) |
| HTTP/JSON API (no browser UI) | **Sky.Http.Server** | `Server.listen 8000 [...]` (several ports: `Task.spawn (Server.listen 9001 [...])`; a failure to start is the Task's `Err`) |
| Background job / cron | **Sky.Cli** | `main = Task.run work` |
| Terminal UI | **Sky.Tui** | `App.app {…}` + `--target terminal:tui` |
| One-shot CLI | **Sky.Cli** | `main = Task.run cliCmd` |
| Desktop app | **Sky.Webview** | `App.app {…}` + `--target desktop` (macOS in v0.1) |
| WebSocket feed | **Sky.Http.Server.WebSocket** | `Server.upgrade req` |
| SSE / token stream | **Sky.Http.Server.Stream** | `Server.Stream.emit` |
| One source, many targets (web/terminal/desktop) | **Std.App** | `App.app { init, update, view, subscriptions }` + `--target` |

**`Std.App` — the unified builder (the cross-platform default; `Std.Ui` view).**
For an app that should run across several shapes from ONE source, write
`app = App.app { init, update, view : model -> Element msg, subscriptions }
|> App.withNotFound … |> …` and `main = App.run app`; a build-time `--target
family[:variant]` picks the backend (optional — bare defaults to `web`). You never
import `Std.Live`/`Spa`/`Tui`/`Cli`/`Webview` yourself. Delivery = family, native =
platform: `web` · `tablet` → **Sky.Live**; `desktop` → Sky.Live in a native
window; `terminal:tui|cli` → **Sky.Tui/Cli**; `web:app` · `desktop:mac|windows|
linux` · `tablet:ipad|android` · `mobile:ios|android` → **Sky.Spa** (client wasm).
An app that uses `Std.Ai.Device` is refused on `desktop:windows|linux` (the
desktop device engine runs behind the macOS window only): use `web:app` there.
The build rewrites `App.run` → the target's `run<Backend>` (DCE prunes the rest)
and, for the Spa targets, **synthesises a `Spa.app` from your `App.app`** and feeds
the existing auto-split — so client targets need **no** separate `Std.Spa` entry.
The native shells (`mobile:ios|android`, `desktop:<os>`) load the backend at
`App.withAppUrl "https://app.example.test/"` (a literal or top-level `String`
constant, read at build time), else `SKY_APP_URL` at build time (which wins over
the builder), else the dev default `localhost` / `10.0.2.2` / `127.0.0.1` on
`PORT` (8951). A client that needs no server (every `update` arm client-only, no
`App.api`, no server push, no signed session) can instead carry its client
INSIDE the app with `App.withBundledClient` (v0.34.3): the shell serves it from
a private in-app origin (`sky-app://app/` on iOS, `https://appassets.androidplatform.net/`
on Android, a loopback listener in the desktop window), so no remote origin can
drive `Native.*` and the app opens offline. The build fails, naming each arm,
if the split finds anything that needs the server, and `withBundledClient` with
`withAppUrl` or `SKY_APP_URL` is an error (`docs/skyapp/native.md`). A device that must hold its own end-to-end keys (Noise, CPace,
Kx, Sign, Kdf) opts in with `App.withClientCrypto`: those run in the wasm client
and the build refuses any flow that would send a key to the server (a key field
must be a `Maybe`, which the first paint and the saved model leave out); see
`docs/skyspa/client-crypto.md`. Permissions carry their purpose string
(`Bundle.withUsage Bundle.Camera "…"`; a `Native.authenticate` / `capturePhoto`
/ `geolocation` / `scanCode` call without its permission fails the iOS and
Android builds, naming the `bundle` binding),
entitlements are typed (`Bundle.withEntitlement (Bundle.AppGroup "group.…")`),
`Native.secureSet`/`secureGet`/`secureRemove` (a `Secret`, Keychain / Android
Keystore, `Err Unavailable` in a browser, never `localStorage`) and
`Native.authenticate` (biometrics) and `Native.scanCode` (a QR code or barcode
from the camera: VisionKit on iOS, ZXing on Android; `Err Unavailable` in a
browser and on the iOS simulator) reach the device, and `sky package --release
--target mobile:ios|mobile:android|desktop:mac` makes the signed store artefact
(signing from `SKY_IOS_*` / `SKY_ANDROID_*` / `SKY_MACOS_*`; the dev backend
address is refused); `--upload testflight` then validates and uploads the
signed `.ipa` to App Store Connect with `xcrun altool` (API key from
`SKY_ASC_KEY_ID` / `SKY_ASC_ISSUER_ID` / `SKY_ASC_KEY_PATH`; needs
`Bundle.withId` and a `Bundle.withBuild` that rises per upload;
`Bundle.withEncryption Bundle.ExemptEncryptionOnly` answers export compliance). See
`docs/skyapp/native.md`. An editor's "Insert" menu puts text at a textarea's
caret with `Native.insertAtCursor "body" "{{first_name}}"` (`Task Error String`,
the control's new value; it uses the selection the person left when focus moved
to the menu; a Sky.Spa client only, `Err Unavailable` on Sky.Live).
`Native.selection "body"` reads a control's selection (`{ start, end, text }`,
in characters) and `Native.setSelection "body" s e` sets it, with the same rules.
`web` requires `App.withNotFound` (compile-enforced). Invalid combos are rejected
at parse time (`web:ios` → *"did you mean `mobile:ios`?"*). `sky check` checks
the same target a bare `sky build` builds (`--target`, else `[app] target`, else
`web`), so check ≡ build. For a `Std.Html` view use
`App.web` instead of `App.app` (same builders, HTML family only); for a
hand-authored terminal `view : model -> String` use **`App.cli`** (line-oriented)
or **`App.tui`** (full-screen) — terminal-only, so pin the backend with `[app]
target = "terminal:cli"` (or `"terminal:tui"`) in `sky.toml` and a bare `sky
build`/`run` picks it. A full-screen app gets Ctrl-Z as a key: return
`App.suspend` from `update` to suspend to the shell (`Sub.onResume msg` when
it runs again; a no-op on Windows), and opt in to typed paste and mouse Msgs
with `App.withPaste` / `App.withMouse` (`App.MouseEvent`). The runtime turns
every mouse and paste mode off on every exit and while suspended. See
`docs/skyapp/overview.md` + `sky doc Std.App`.

### Pinned defaults — the preferred way to write Sky

**Default to these. Deviate only when the user explicitly asks for something
else, or the use case genuinely rules the default out.** They are what keep
AI-written Sky consistent, secure, portable, and reviewable — each was chosen
for UX/DX/security/scalability, not by accident.

| Concern | Default (and why) |
|---|---|
| **View layer** | `Std.Ui` — the typed, no-CSS layout DSL — **not** `Std.Html`. The same `Element` view renders across **Sky.Live (web), Sky.Tui (terminal), and Sky.Webview (desktop)**, so one view function is cross-platform; `Std.Ui` also HTML-escapes everything. Reach for `Std.Html` *only* to wrap raw markup `Std.Ui` can't express. `Ui.text` outside a paragraph is its own wrapping box (`Ui.textNoWrap` keeps one line). **`Std.Ui.Canvas`** draws typed 2D scenes (SVG on Sky.Live, a batched `<canvas>` on the Sky.Spa client, Braille cells on a terminal; pointer events in scene units; `label` required). **`Std.Ui.Terminal`** binds a `Process.withPty` child to a built-in terminal widget (Sky.Live and desktop; a `web:app` build refuses it) — gate it behind sign-in. See `docs/skyui/overview.md`. |
| **Database** | **Tier-driven.** Pet / prototype / simple / single-instance → **SQLite** (embeds, single file, zero ops). Production / multi-instance → **PostgreSQL**. (Future: **BlueDB** — the Sky-native reactive data layer, WIP — will become the default once it lands; prefer it when it ships.) Always model records through **`Std.Db.Store` + `Std.Codec`** (one codec drives JSON + dialect-safe DB); grouped aggregates (`groupBy` + `aggregate`), projections (`select`), the newest row per key (`latestPer`), escaped text match (`contains` / `startsWith` / `endsWith` / `eqCi`), JSON keys (`jsonText`), joins of two stores (`join` / `leftJoin` → `toPairs` / `toPairsMaybe`) and subquery conditions (`inQuery` / `notInQuery` with `column`, `exists` / `notExists` with `correlate`), the atomic "claim once" (`insertOrIgnore`), counter and partial upserts (`upsertWith` with `addExcluded` / `keepMin` / `keepMax` / `setExcluded`), expression updates (`updateSet` with `setCol` / `setWhen`), insert from a query (`copyInto`) and RETURNING (`insertReturning` / `updateFieldsReturning` / `deleteWhereReturning`) are Store builders with checked names; indexes are builders (`index`, `uniqueOn`, `uniqueWhere`), and `Store.migrate` and `sky db migrate --gen` follow one rule (a `Maybe` field is nullable, any other field `NOT NULL DEFAULT` its declared default else zero, an existing column is never altered); `defaultWith` / `defaultNow` / `touchOnUpdate` / `default*` / `generated` may name an external column (one the table has and the codec does not carry, such as `created_at`), which the Store writes and never creates, adds or drops; a builder problem fails every verb, is logged at ERROR level and fails `sky verify`, and `sky check` warns about a literal column name the codec does not have (v0.29.2); a JSON field on a `BYTEA` / `BLOB` column (`Schema.blob` through `createSchema`) is refused by `migrate`, and so is a `Codec.decimal` / `Codec.moneyIn` field on a `Codec.auto` JSON-text column (convert the column with the statement the error names, then switch the codec); a column named with an SQL keyword (`order`) is refused, since the Store writes names unquoted: map it with `Codec.field "sort_order" .order Codec.int`; drop to raw `Std.Db` only for transactions / SQL the builders do not model (a join of three tables, a CTE). A time column read as text (a `String` field, `Db.getField`, no `::text` in the SQL) is PostgreSQL's own text on a UTC server, on every host (v0.29.1): `timestamptz` as `2026-11-01 02:13:48.987333+00`, `timestamp` without the offset, `date` as `2026-11-01`; SQLite gives the same shapes, and the text writes back unchanged as a parameter. The *same app code* works on SQLite and Postgres — only the driver differs. |
| **Auth** | The internal **`Std.Auth`** module by default (Argon2id passwords + HS256 JWT cookies — you own the users). New hashes are Argon2id (19 MiB, 2 passes; `Auth.hashPasswordWith (Auth.argon2id \|> Auth.withMemoryKiB n)` only raises it); old bcrypt hashes verify and are re-hashed at the next sign-in. Sign in with **`Auth.loginWith (Auth.loginOptions \|> Auth.fromClient ip \|> Auth.withAttemptLimit 5 900)`** (per-address, per-email limits in the app's DB; plain `login` has only the per-email ceiling); unknown email, wrong password and disabled account get one refusal. `verifyToken` takes HS256 only, needs `exp` (30 s skew); `verifyTokenWith { audience, issuer }` checks `aud` / `iss`. HS256 secrets are at least 32 bytes. Every password and token argument is a `Secret` (v0.33.0): `Auth.login db form.email (Secret.fromString form.password)` in the server arm (a `Ui.form` field stays a `String`), and `verifyToken` / `Jwt.decode` take the token as a `Secret`. Second factor (v0.34.0): **`Std.Auth.Totp`** (`Totp.totp db key issuer`, then `enrol` / `confirm` / `verify`, single-use codes, ten hashed recovery codes) and **`Std.Auth.Passkey`** (experimental WebAuthn: `beginRegistration` / `finishRegistration`, `beginSignIn` / `finishSignIn`, the browser half is the island `Passkey.islandName` with the script `Passkey.scriptUrl`); 5 failed tries per user per 15 minutes, and every factor change writes a `Std.Audit` event. OAuth (Google/GitHub) or external (Auth0/Clerk) only when the user needs them. Never `fmt.Sprintf("%v", secret)` — secrets are typed. |
| **Audit trail** | **`Std.Audit`** (v0.34.0) for who did what, to what, when, from where and with what outcome (PCI DSS 10.2, SOC 2 CC7.2). Never use logs or telemetry as the audit trail (they are sampled and redacted). `log = Task.run (Audit.config (Audit.store db) \|> Audit.withSink (Audit.jsonLines path) \|> Audit.open)` once at the top level, `Audit.install log` so Std.Auth and the Sky Console write there too, then `Audit.event actor "invoice.void" target Audit.Success \|> Audit.withSource (Server.clientIp req) \|> Audit.record log` BEFORE the action counts as done. Each sink is a hash chain (`Audit.withKey secret` makes it HMAC-SHA256); `Audit.verify sink` gives `Intact count head` or `Broken seq reason`. Events are never sampled or dropped: a full queue fails the record (`FailAfter ms`, default 2000, or `Wait`, per action with `Audit.withPressure "payment.*"`), so treat an `Err` from `record` as a reason not to go ahead. Std.Auth writes `auth.signIn` / `signOut` / `register` / `roleChange` / account and second-factor events itself. With no `Audit.install` these runtime events go to stdout as JSON lines (v0.34.2; no file, no table; while a terminal:tui / terminal:cli loop owns the screen, to a redirected stderr or else a rotated file under `~/.sky/audit/terminal/`, named on exit, v0.35.7); refused sign-ins that carry a client address are merged per account and address (an IPv6 client by its /64) into one event a minute with a `count`, and console reads per session into one per five minutes. `Audit.store db` keeps 400 days (`Audit.withRetention` / `Audit.keepForever`; pruned in batches behind a checkpoint `verify` starts from); `Audit.jsonLines path` rotates at 64 MB keeping 5 files (`Audit.withRotation`). Only `Audit.withKey` makes a chain tamper-evident against someone who can rewrite it. See `docs/security/audit-log.md`. |
| **Serialization** | `Std.Codec` (`Codec.auto blank`) for record↔JSON+DB from one definition. Raw `Json.Encode/Decode` only for a shape a codec can't express (legacy/third-party wire formats). The same codec reads and writes XML: `Codec.toXml "root" codec value` / `Codec.fromXml "root" codec text` (server side). |
| **XML / ZIP** | Read XML with **`Std.Xml`** (`parse` → a `Node`; safe by default: no DOCTYPE, no entities, bounded size / depth / nodes / attributes, UTF-8 / Latin-1 / Windows-1252) and decode it with **`Std.Xml.Decode`** (`Json.Decode` style, by local name, errors carry a path such as `/feed/entry[3]`); write it with **`Std.Xml.Encode`** (`element` / `text` / `cdata`, `encode` is total, `encodeStrict` refuses). Read and write archives with **`Std.Zip`** (`read` / `readEntry` / `list` / `write`, `Result` not `Task`; refuses zip-slip names, symlinks, encrypted entries and zip bombs under `Limits`; `write` is deterministic). All run on the server (a Sky.Spa split sends them to the backend). Failures are `InvalidInput` with the domain `"xml"` / `"zip"` and a code. |
| **Excel / Word files** | **`Std.Office.Xlsx`** reads a workbook (`read` → sheets of `Cell`: `Text` / `Number` / `Boolean` / `Date` / `Formula` with its cached value / `Failure` / `Empty`; rows keep their index; hidden sheets, merges, frozen panes, column widths and list validations read back; dates from the number format, 1904 workbooks) and writes one (`write` of `SheetSpec`s built from `text` / `number` / `date` / `formula` cells styled with `bold` / `fill` / `numberFormat` / …; formulas carry no cached value and ask to be computed on open, which LibreOffice does (tested); deterministic bytes). **`Std.Office.Docx`** reads and writes a document as `Block`s (`Heading` / `Paragraph` / `ListItem` / `Table`, runs with bold, italic and links; `toText` for search). Both are `Result`s on the ZIP and XML readers above, bounded by `Limits` (sheets, rows, cells, columns; blocks, depth), never read macros or embedded objects, and refuse an unsafe link or a sheet name Excel would refuse. Server side. Failures are `InvalidInput` with the domain `"office"` and a code. Bytes come from `File.readFile` or an upload. |
| **Images** | **`Std.Image`** resizes, crops, trims and keys out a background (`resizeToFit` / `thumbnail` / `crop` / `trim` / `toAlpha`) as JPEG, PNG, `Gif` or `WebpLossless`; an animated GIF stays animated under `Gif` / `Preserve` (every frame composed, delays and loop kept; `frames`, `reduceFrames` to drop frames). **`Std.Image.Canvas`** draws on the server: a display list of shapes, masks, pasted images, blur, resize and text (TTF/OTF, `defaultFont` built in), written by `encode` (`pasteExact` copies pixels byte for byte, no blending); `pixelDiff` compares two images in tests. Decoding refuses an image over 100 megapixels, a GIF over 1,000 frames or 250 million frame pixels, and a GIF whose screen is over 16 megapixels and 64 times its first frame, before it decodes (`InvalidInput`, domain `"image"`). Server side. |
| **Money / decimals** | `Std.Money` on `Std.Decimal`. **Never** raw `Float` for currency. Store one currency with `Codec.moneyIn GBP` (an exact decimal column a `Std.Db.Store` sums, orders and compares: `NUMERIC` on PostgreSQL, `TEXT` + an exact collation on SQLite), an amount with `Codec.decimal`, any currency with `Codec.moneyObject` (JSON). Every operation that combines two Money values (`add`, `sub`, `sum`, `compare`, `lt`…) returns `Result Error _`, an `Err` for two currencies; `eq` is plain `Bool`. Exchange rates are an explicit `Money.rates` value passed to `Money.convert`. |
| **Dates, times and zones** | **`Std.Time`** has the full IANA time zone database, embedded in every Sky binary, on the server and in the Sky.Spa client. Use it, and never write your own table of zones or offsets. `zones` lists the canonical zone names, `isZone` checks a name (case-sensitive, links such as `"Asia/Calcutta"` accepted), `toParts zone ms` gives every part of a local time (`weekday` 1 Monday to 7 Sunday, `offsetMinutes`, `abbreviation`). `fromParts` refuses 31 April and the local times that do not exist or exist twice when the clocks change (v0.31.0). `fromPartsWith Compatible|Earlier|Later|Reject` chooses an instant, with the meaning of JavaScript Temporal. A scheduler finds when "09:00 local" moves with `nextTransition` / `previousTransition`. Errors are `InvalidInput`, domain `"time"`. |
| **Translated text / locales** | **`Std.I18n`** + **`Std.I18n.Format`** (v0.31.0). List the locales in `sky.toml` (`[i18n] locales = ["en-GB", "zh-Hans"]`, `default = "en-GB"`, `catalogues = "i18n"`) and keep messages in `i18n/<locale>/*.json` (a JSON object of key to message; nested objects make dotted keys; an object of plural categories selects by `count`). `sky check` checks every catalogue (E5001 to E5008, `docs/errors/i18n-catalogues.md`): bad JSON, a key twice, a message that does not parse, an unknown MF2 function, a key or placeholder the default locale lacks, plural forms that do not fit CLDR. Messages are a subset of MessageFormat 2.0 (`{name}` = `{$name}`, `:number`, `:integer`, `:string`, `.match`). Render with `I18n.t loc "key" [ ( "count", I18n.int n ) ]`; store a `Text` (`I18n.text key args`), never a sentence, in a model or a server refusal. `I18n.negotiate` reads `Accept-Language`; `I18n.tag` and `I18n.direction` give `lang` and `dir`. Format numbers, money, dates, lists and relative time with `Std.I18n.Format` (CLDR 49, half-even rounding); the binary carries the CLDR data of the listed locales only, and another locale is an `Err` naming the `sky.toml` fix. Never the browser `Intl` API, never hand-written plural `if`s. `en-XA` in `locales` adds the pseudo-locale. See `docs/i18n.md`. |
| **Regex / text patterns** | `Sky.Core.Regex` (v0.29.0): compile once with `Regex.fromString` (`Result Error Regex`; `import Sky.Core.Regex as Regex exposing (Regex)`), then `Regex.contains re s` / `find` / `findAll` / `replace` / `split`. Write the pattern triple-quoted so a backslash stays (`"""\d+"""`); a literal pattern is checked at compile time (`[E2014]`). There is no String-pattern form. |
| **Secrets and sensitive values** | Any value that grants access is a `Secret` (`import Sky.Core.Secret as Secret exposing (Secret)`), never a `String`, from the moment it enters the program: a password, an API key or token, a signing or encryption key, a session or webhook secret, a database password. Read it with `Secret.fromEnv "VAR"`, `Cli.readPassword` or `Native.secureGet`, or wrap a request value at the server boundary with `Secret.fromString`. Keep it a `Secret` in records, arguments and `Ref`s, and pass it to the stdlib functions that take one (`Http.withBearer`, `Http.withApiKey`, `Auth.signToken`, the `Crypto` keys). Call `Secret.reveal` only at the one call that needs the text, never to log, compare or store it. A `Secret` redacts itself in logs and JSON, and the build refuses it in a `Codec`, a `web:app` model, a Msg or a topic. Compare two secrets with `Crypto.constantTimeEqual`. To store one: hash a password with `Std.Auth` (Argon2id), and seal any other secret with `Crypto.xchachaSeal` before it reaches the database. Other personal data (email, phone, address) is not a `Secret`, but keep it out of logs, and in a `web:app` keep it in `Session` state unless the page shows it. `sky check` warns (`[E2021]`) on a record field or a function parameter of type `String` whose name is a credential (`apiKey`, `password`, `token`). Where the build refuses a `Secret` it names the pattern that works instead: a codec row stores the digest (`tokenDigest`) or a sealed value, a client app's model keeps the credential out (in `Std.Session` state), and a Msg payload, a form record or a parameter only passed into a Msg constructor does not warn (the server arm wraps it with `Secret.fromString`). A `Secret` as a SQL parameter (`Db.exec db sql [ token ]`) is `[E2022]`: pass `Secret.reveal token` at that call, or look the row up by a digest. |
| **Outbound HTTP** | The host of a request comes from configuration or the source, never from data. Make an `Origin` (`import Sky.Core.Http.Origin as Origin exposing (Origin)`) with `Origin.fromEnv "PAYMENTS_URL"` (one variable per environment; a literal name is checked when the program starts, and a missing or invalid value stops it: set it in `.env` for `sky run`), `Origin.fromEnvOr "PAYMENTS_URL" (Origin.fromString "http://127.0.0.1:8095")` for a local default, or `Origin.fromString "https://api.example.com"` (a literal only, `[E2023]`). Build the request with `Http.atOrigin origin [ "v1", "payments", id ]` (each segment encoded) and `Http.withQuery [ ( "q", text ) ]`: the runtime refuses it when its URL leaves the origin, when a segment is `.`, `..` or empty, when it carries a routing header (`l5d-dst-override`, `X-Forwarded-Host`) and when a redirect goes to another origin. Do not `withUrl` such a request. A URL that a user or a partner supplies (a webhook, a link preview) is `Http.defaultRequest url \|> Http.publicOnly`, or `App.withPublicEgress` for every request. Cloud metadata addresses are always refused. Never let request data choose the variable name of `Origin.fromEnv`. Strict mode (v0.35.8): `App.withOriginsOnly` (also `Live.` / `Server.`; `SKY_HTTP_EGRESS=origins` may only turn it on) refuses every request not built with `Http.atOrigin` (a socket: `WebSocket.connectAtOrigin origin [ "ws" ]`); the stdlib's own calls pass. See [`docs/security/check-security.md`](docs/security/check-security.md#sky-ssrf). |
| **SQL** | Records go through `Std.Db.Store` + `Std.Codec`. Raw SQL keeps the SQL text constant and puts each value in the parameter list: `Db.query db "SELECT * FROM users WHERE name = ?" [ name ]`. Choose a table or column name from a fixed list with `case`. Insert and update request data with `Db.insertRowOnly [ columns ]` / `Db.updateByIdOnly [ columns ]` (`sky/sql-injection`). |
| **Commands** | `Process.run` with a fixed program and each value as its own argument. Never a shell or a script interpreter (`sh -c`, `python3 -c`) with request data (`sky/command-injection`). |
| **File paths** | A name from a request goes through `File.resolveWithin root name` or `Path.safeJoin root name`; `Path.base` is not enough (`sky/path-traversal`). |
| **HTML** | `Std.Ui` / `Std.Html` elements, which escape every text. No `Html.raw` or `Server.html` with request data; escape built HTML text with `String.htmlEscape` (`sky/xss`). |
| **Redirects** | `Server.redirectLocal` for a target from a request (`sky/open-redirect`). |
| **Go FFI** | Use the stdlib for files, commands, SQL, templates and HTTP. Request data into a Go package that does those jobs (`os`, `os/exec`, `database/sql`, `net/http`, the template packages) is `sky/ffi-untrusted-input`. |
| **Encryption / signatures** | Encrypt with **`Crypto.xchachaSeal`** / `xchachaOpen` (XChaCha20-Poly1305, 24-byte random nonce; seal is a `Task`, open is pure). Only when a protocol fixes the nonce: `Crypto.chacha20Poly1305Seal` / `xchacha20Poly1305Seal` (caller nonce, pure; never reuse a nonce under one key). Keys are 32-byte `Secret`s: `Crypto.keyFromPasswordStrong { iterations, salt }` from a password (PBKDF2, at least 600 000 iterations and a 16-byte salt; `aesKeyFromPassword` is the older fixed-cost form), `Kdf.derive` (`Std.Crypto.Kdf`, HKDF) from key material. Sign with `Std.Crypto.Sign` (Ed25519), agree keys with `Std.Crypto.Kx` (X25519; refuses a low-order peer key). A key that must stay secret for years, also against a future quantum computer ("harvest now, decrypt later"): `Std.Crypto.Kx.Hybrid` (the X-Wing KEM, ML-KEM-768 + X25519; `keypair ()`, `encapsulate pub` gives `{ ciphertext, shared }`, `decapsulate sk ciphertext`; public key 1216 bytes, ciphertext 1120; feed `shared` to `Kdf.derive`). TLS already uses the hybrid `X25519MLKEM768`. An encrypted session with a pinned server key: `Std.Crypto.Noise` (IK; `Noise.initiatorHybrid` / `responderHybrid` add the X-Wing KEM with the Noise `hfs` modifier, for a session that must stay secret against a future quantum computer; both sides must choose it). A short pairing code: `Std.Crypto.Cpace` (a PAKE, **experimental: awaiting external review**, not for production data yet). A QR code for a pairing URL: `Std.Qr`. JWTs: `Sky.Core.Jwt` (`Jwt.eddsa` / `eddsaVerify` Ed25519 preferred for a token another service verifies; `hs256` needs a 32-byte secret; `rs256` signs and verifies with a 2048-bit key or more; make new keys 3072-bit or use `eddsa`; `es256` / `es256Verify` (v0.34.5) verify the ECDSA P-256 tokens identity providers and Apple sign, with a PEM or JWK key and the 64-byte `r || s` signature, a DER signature or another curve refused); `Jwt.decode` checks the header `alg` and needs an integer `exp` (`decodeWith` for `aud` / `iss` / leeway). Check a MAC with `Crypto.hmacSha256Verify` (constant time). `Crypto.legacySha1` / `legacyMd5` are for protocols that need them, never for security (`sha1` / `md5` are deprecated aliases). `Sky.Core.Random` draws from `crypto/rand`. Never a `String` secret key. |
| **Child processes / file watching** | Run a command to completion: `Process.run`, or `Process.runCommand` for `{ code, stdout, stderr }` with `withStdin` text (a non-zero exit is a result, not an `Err`). Talk to a long-running child: **`Process.spawn`** (`Process.command "x" \|> Process.withArgs [...]`, `withPty { cols, rows }` on Linux/macOS) with output in an offset-addressed ring (`readFrom` from a Task, or the `Process.events` Sub in a TEA app, never both), `write` / `closeStdin` / `resize` / `kill` (whole process group) / `wait` / `close`. Children are reaped, closed with their Sky.Live session, and killed on exit (a program with a child also ends them on SIGINT / SIGTERM / SIGHUP, exiting 130 / 143 / 129); `close` ends the child's whole tree (a descendant that clears its environment, leaves the session and double-forks is not found; on macOS, where an Apple program's environment cannot be read, such a descendant is found while it holds the child's output or terminal; on the BSDs close ends the process group only). A handle belongs to the Sky.Live session that opened it (another session gets `Err PermissionDenied`; open it in the session that uses it). PTY sizes are 1-500 columns by 1-200 rows. Watch files with **`Std.Watch`** (`watch` / `next` / `changes` Sub / `close`; coalesced batches, `Overflow` means rescan). |
| **Errors** | `Result Error a` / `Task Error a`. **Never** `String` as an error type. A domain's failure travels inside `Error` as the one open variant `Domain DomainFailure` (v0.28.0; domain, code, retryable flag, retry delay, string attributes, always with an `ErrorKind`): react generically with `Error.domain` / `Error.isRetryable` (the domain's flag wins) / `Error.retryAfter`, or through a domain's typed view (`Std.Ai.Failure.fromError`) with a `_ ->` branch. A `case` over `ErrorDetails` without `_ ->` is `[E3001]` with a hint. An app's own domain: `Error.failure "myapp.billing" "CardDeclined" \|> Error.withAttr "reason" r \|> Error.fromDomain Error.InvalidInput "…"`. See `docs/errors/error-system.md#domain-failures`. |
| **Concurrency** | `Cmd.batch` / `Task.parallel`; **`Task.parallelN limit tasks`** for bounded fan-out under load (`parallel` is unbounded — a goroutine/connection storm at scale); in-process pub/sub via typed topics (`PubSub.topic name codec`, `PubSub.topicOf key family`, `Cmd.publishTo` / `PubSub.publishTo` + `Sub.subscribeTo`; the string `Cmd.publish` / `Sub.subscribeTopic` take only a literal or top-level constant topic, a computed one is `[E2019]`). `==` on a function or a `Secret` is `[E2018]` (use `Crypto.constantTimeEqual`). Shared state between concurrent Tasks: **`Std.Sync`** (`Ref` with atomic `update` / `compareAndSwap`, `Mutex` + `withLock`, a bounded `Queue` with `push` / `pop` / `popWithin`); pure code needs none of it. A deadline: **`Task.timeout ms task`** fails with `Timeout` (domain `"task"`, code `"DeadlineExceeded"`) when the task is not done in time; the deadline travels into `parallel` / `spawn` / nested timeouts (the earliest wins), every outbound network call stops at it and refuses once it has passed (`Http`, an `Http.Stream` open, `WebSocket.connect`, `Email.send`, `Std.Ai` calls, `Std.Ai.Store`; `Http.withMinRemaining ms` refuses earlier, `"http"` / `"DeadlineTooShort"`), a stream or socket outlives its opener and each read (`forEachChunk`, `WebSocket.receive`) stops at its reader's deadline, `Sync.pop` / `popWithin` stop waiting at it, and `Task.remaining` reads it. A timed-out task is abandoned, not stopped: an effect already running finishes in the background. A port to another service: **`Std.Breaker`** (`Breaker.new "payments" Breaker.defaults`, then `Breaker.call breaker task`) opens after `failures` retryable failures within `windowMs`, refuses at once while open (`Unavailable`, domain `"breaker"`, code `"Open"`, `Error.retryAfter` until a trial; `Breaker.isOpenRefusal`), then lets `halfOpenProbes` trials through; its state is a per-process `Std.Sync.Ref` (not in a Sky.Live model, not shared between replicas). A path a client sends is kept inside a directory with `File.resolveWithin root path` (follows symlinks and `..`). |
| **Durable workflows** | **`Std.Durable`** for a multi-step process that must survive a restart (checkout / payment sagas, order fulfilment, onboarding, approvals). Mark side-effect boundaries with `Durable.step`; each step's result is journalled, so a resumed run replays completed steps instead of re-running them. `Durable.sleep` / `awaitSignal` suspend passively (a waiting run holds no process); a worker `Durable.poll` claims + advances due runs. **Worker versioning:** `registerVersioned` stamps a run's version at `start`, and `pollWith` reconciles a resumed run against the registered defs (`FailSafe` / `PinToStart`) for rolling deploys. **History compaction:** `Durable.compact db retentionMs` collapses terminal runs' journals while keeping their summary. **Zero-annotation durable TEA:** `App.withDurable db modelCodec` (or `App.withDurableId "<id>" db modelCodec`) makes any `Std.App` app durable with NO change to `model` / `msg` / `update` — the backend loop restores the Model on start and snapshots it after each update (Cli / Tui key by run id; Live keys by session id, covering a memory session store across a restart). The Model must be a `Codec`-serialisable data value (no function fields). The Model snapshot is at-most-once for an in-flight effect; use `Durable.step` when an effect needs exactly-once. (Substrate: `Durable.saveSnapshot`/`loadSnapshot`.) Postgres or SQLite; the code between steps must be deterministic. See `docs/design/durable-execution.md` + `docs/skyapp/overview.md`. |
| **LLM / agents** | **`Std.Ai`** (v1). `Std.Ai.Provider` — a swappable chat backend over `Sky.Core.Http`: `openai` and `compatible` (any OpenAI-compatible endpoint — a gateway, vLLM, or a local llama.cpp), a `router` (a `Provider` that picks a backend per call by a pure policy, and composes), typed `Message`/`Usage`/`ChatResponse`, and `cost` pricing a usage in `Std.Money`. `Std.Ai.Agent.oneShot` and `Agent.toolLoop` run an agent as a `Std.Durable` workflow, so every model call and tool call is a journalled step and is EXACTLY-ONCE across a resume (a crashed run does not re-call the paid model). `Std.Ai.Tool` is the prompt-based tool protocol; native OpenAI function-calling is also available (`Provider.chatTools` + `Agent.nativeToolLoop`). **Typed tools and structured answers:** `Tool.typed name desc codec exec` sends `Codec.jsonSchema codec` as the tool's parameters and decodes the model's arguments with the codec (bad arguments are handed back to the model, never run); `Provider.chatStructured (Provider.responseShape "name" codec) opts provider messages` sends an OpenAI-compatible `response_format` json_schema and decodes the answer into the codec's type (a mismatch is a `Decode` error; a `custom` provider refuses with `InvalidSetting`); `Agent.structuredToolLoop shape …` is the durable native loop with a typed final answer. **`Std.Ai.Policy` is the action firewall** — the model proposes a typed `Action`, a pure `Policy` returns a `Decision`, and only `Allow` runs the effect, so the LLM is never the authorisation boundary (`NeedsApproval` pairs with `Durable.awaitSignal` for human approval). **`Std.Ai.Trace`** is the lifecycle ledger: `Trace.tracedChat db (Trace.ledger run |> Trace.priced book) opts provider messages` records each model call (tokens, cost in `Std.Money` as an exact decimal, never a float, and what the call did: slot, tier `local`/`remote`, adapter, queue wait, start, latency, time to first token, tokens per second, draft acceptance, outcome `ok` or the `Failure` code; a failed call is a row too); `Agent.oneShotWith { trace = Just book }` (and `toolLoopWith` / `nativeToolLoopWith`) records an agent's calls once across a resume; an `Eval` run records its candidate and judge calls under `report.traceRun` (`Eval.withJudgePriceBook`); a `Train` run records its steps (`Trace.trainingSteps`) and one cost row (a Vertex run's measured spend, a local run unpriced). `totalCost` adds a run's priced rows and refuses to add two currencies, `runSummary` gives totals per currency, `costs` the whole ledger by kind. `Provider.measure` / `measureStream` / `measureTools` give the facts without recording them. See `docs/ai/trace.md`. **`Std.Ai.Memory.Pg`** is long-term memory on PostgreSQL + pgvector — `search` (vector nearest-neighbour) and `hybridSearch` (vector blended with a keyword score). **`Std.Ai.Endpoint`** (v0.28.0) names a model **slot** (`Endpoint.endpoint "chat"`) whose `withX` builders hold the local default and fall back to `<PREFIX>_AI_<SLOT>_<KEY>` (operator env > code > default; no `sky.toml` keys): a `URL` makes it remote, `withLocal` makes it a **managed local engine**, `MODE=local` with a `URL` is an error, a down remote never falls back to local, and each slot has a bounded queue (`Overloaded` / `Timeout`). **`Std.Ai.Local`** runs that engine: a pinned `llama-server` build and a pinned GGUF model (`Local.devModel` is Qwen2.5 0.5B, Apache-2.0), both verified by SHA-256 into one per-user AI home, a memory fit planned before loading (`ModelTooLarge`), `127.0.0.1` plus a per-run key file, a cleared environment, restart in development, idle unload, stopped with the app; `Local.withDraft` adds a pinned draft model (speculative decoding; a draft of another vocabulary is `InvalidSetting`), and `Local.withAdapters` loads several named LoRA adapters that each call picks with `Provider.Options`' `adapter` (an unknown name is `NotRegistered`, never a base-model answer). An AI variable that does not parse is `InvalidSetting` naming it (never skipped, never its secret value); a server refuses to start on one. Both yield an ordinary `Provider`; `Provider.chatWith` adds temperature / seed / max tokens / adapter and `Provider.embed` embeddings; `Provider.openStream` + `Provider.readStream` read an answer one piece per update (a TEA app), `Provider.chatStream` hands each piece to a callback (a Task program), on server slots, the built-in backends and device slots alike. `sky ai provision | pull | ps | start | stop` drive engines. See `docs/ai/local.md`. Every AI failure is typed: **`Std.Ai.Failure`** (`fromError` / `toError`; `NotConfigured`, `Unreachable`, `Overloaded`, `TimedOut`, `EngineCrashed`, `ModelTooLarge`, `NoAccelerator`, `NotProvisioned`, `ChecksumMismatch`, `RemoteRejected`, `BudgetExceeded`, `GateFailed`, …) inside the ordinary `Error`, each with an existing `ErrorKind` and a retryable flag. **`Std.Ai.Eval`** evaluates a model with Sky values: a `Suite` of `Case`s, scorers (`Exact`, `Contains`, `Matches`, `JsonShape` of a codec's shape, `CallsTool`, `Refuses`, `Rubric` by a judge, `Custom`, `AllOf`), the judge is the slot `"judge"` (a local pinned model by default, `SKY_AI_JUDGE_*` switches it), runs are seeded and repeatable (temperature 0, `seed + sample`), the `Report` has per-case results, scorer means, p95 latency and mean cost, `compare` pairs a baseline and a candidate (exact McNemar, a seeded bootstrap interval), and `check` / `gate` apply thresholds and return an opaque `Passed` or a `GateFailed` error; `toJunit` / `toMarkdown` for CI. Runs are kept in the database (`Eval.history`) and shown, with the slots, engines and recent calls, in the Sky Console's **AI** tab. Judge calls are journalled in the run's database (an unchanged verdict is asked once), `withCalibration` measures the judge's agreement with human labels (the gate refuses a judge below it) and `pairwise` asks the judge in both orders. See `docs/ai/eval.md`. **`Std.Ai.Registry`** holds fine-tuned adapters (LoRA / QLoRA, each pinned to its base model's digest) with their lineage and attached eval reports: records in the app's own database (`Std.Db`, SQLite or PostgreSQL), files in a `Std.Ai.Store` (local dir, GCS or S3, by SHA-256). `promote` needs an `Eval.Passed` for the version, every alias move is a logged compare-and-swap, `rollback` pops the alias's log, and a slot with `Endpoint.fromRegistry` + `withAdapter "registry:<name>@<alias>"` serves the alias and follows it. `sky ai promote | rollback | lineage`. See `docs/ai/registry.md` and `examples/71-ai-registry`. **`Std.Ai.Dataset`** is training and eval data as Sky values: typed rows (`Chat`, `Instruction`, `Preference` and their codecs) from `fromJsonl` (read in chunks), `fromCsv`, `fromStore` or `fromList`; steps `map` / `filter` / `dedupeBy` / `scrub` / `upTo`; `split` puts each row in `Train` / `Eval` / `Test` by a seeded SHA-256 of its key, so a row never moves between parts; `validate` checks chats (empty turns, role order, tokens, turns, duplicates) and fails with the typed `DatasetInvalid`; `freeze` writes canonical JSONL named by its SHA-256 plus a manifest (sources, steps, counts per split, scrub report, schema, consent basis, retention) and the same rows give the same digest, `load` re-checks it (`ChecksumMismatch`); `sky ai data freeze <file.jsonl>` does it from the CLI. **`Std.Ai.Dataset.Scrub`** replaces secrets, email, IBAN (mod 97), card numbers (Luhn), US SSN, UK NINO and phone numbers with placeholders and counts them (never the text). **`Std.Ai.Dataset.Synthetic`** generates rows with a teacher slot (`"teacher"`, the local pinned model by default, `SKY_AI_TEACHER_*` moves it): a pure seeded `plan` over topics and personas, dedupe, filters, the eval judge (`Eval.judgeAnswer`), a call limit and a cost budget, and a typed `Report`. See `docs/ai/dataset.md`; examples `68-ai-dataset`, `69-ai-scrub`, `70-ai-synthetic`. `dedupeBy` spills its key digests to disk past a bound, `withEngineTokenizer` counts tokens with the engine's `/tokenize` route (falling back offline), `Synthetic.withJournal db` makes a re-run with unchanged inputs call no model, and `Registry.registerDataset` records a frozen version as `<name>@<n>`. **`Std.Ai.Pipeline`** is the project's AI lifecycle in one value, `pipeline` in `src/Ai.sky` (`module Ai exposing (pipeline)`): `withSlot`, `withDataset` (`datasetOf codec build`, `withRegistered`), `withSuite` (`suiteOn slot suite`, `forModel`, `withThresholds`), `withTask`. The CLI builds it and runs it: `sky ai eval <suite> --candidate <model>@v<n> --against prod --promote-to prod` (compare with production, gate, JUnit, exit 1 on failure, promote only on a pass), `sky ai data freeze <dataset>`, `sky ai run <task>`, `sky ai start <slot>`; `sky ai promote` compares the evidence with the alias's version; `--test-mode` answers model calls from `tests/mocks/`. **`sky ai eval` is the merge gate for a model change; never `--promote-to` or `--force` past a red gate.** See `docs/ai/pipeline.md` and the full-stack flagship `examples/72-ai-support-desk`. **`Std.Ai.Train`** fine-tunes a LoRA / QLoRA adapter on a frozen `Dataset.Version` (`Train.lora Train.devBase version |> Train.withX …`). The backend is not in code: `Mlx` on Apple silicon, `Unsloth` on Linux + NVIDIA, `SKY_AI_TRAIN_BACKEND=mlx|unsloth|fake` overrides `withBackend` and detection, and a host that cannot run it is `NoAccelerator`. The trainer needs no Python: `Mlx` trains with `sky-trainer` (Sky's native LoRA trainer, C on MLX through mlx-c, a pinned and hash-checked bundle from `sky ai provision --train mlx`, or `SKY_AI_TRAINER_BIN`), `Fake` trains in the runtime itself (the program starts itself again as the trainer), and only `Unsloth` / `Vertex` run the Sky driver in a managed Python (pinned uv + CPython + hash-locked wheels). The run is a `Std.Durable` workflow (`drive` / `start` + `poll`): a detached trainer that outlives the program, relaunch from the newest verified safetensors checkpoint, `cancel` / `resume`, a Go GGUF converter (`withGgufExport`, adapter bound to its serving model, else `AdapterMismatch`), `withRegistry` registration with lineage, and `Local.withAdapter` to serve it. Test mode simulates the trainer (no Python, no model). `sky ai train | train status | runs | resume | cancel | export`. See `docs/ai/train.md` and `examples/73-ai-train`. **`Train.Vertex`** runs the same job on Google Cloud Vertex AI on one L4 under a `Std.Money` budget (`withBudget`, a dated price book, exactly-once launch, the budget as the job's hard runtime ceiling); **`Std.Ai.Serve`** runs one base and many LoRA adapters on one GPU behind vLLM, hot-loads each registry promotion with no failed request, and `Serve.deploy` puts it on Cloud Run (one L4, scales to zero, never public). Test both offline with `SKY_AI_GCP_ENDPOINT=http://sky-gcp.invalid` in `.env.test` (an emulator in the runtime). See `docs/ai/serve.md`, `docs/ai/deploy-gcp.md` and `examples/74-ai-cloud`. **`Std.Ai.Device`** (v0.28.0) runs a slot on the user's own device: the server's slot gets `Endpoint.withDevice (Device.spec Device.Auto)` (placement `Auto` / `DeviceOnly` / `ServerOnly` is required; `SKY_AI_<SLOT>_PLACEMENT`, `_DEVICE_MODEL`, `_DEVICE_ADAPTER`, `_DEVICE_THREADS`, `_DEVICE_GPU_LAYERS` override it; `Device.withThreads` / `withGpuLayers` are the expert engine settings, and GPU layers above 0 skip a backend with no GPU, typed, never silently), and a Sky.Spa client asks `Device.provider "<slot>"`, an ordinary `Provider` that answers on the device when it holds the model and can run it, else from the server (a `DeviceOnly` slot fails typed and never reaches the server). One engine everywhere, llama.cpp b11200 with Sky's core: WebGPU and CPU WebAssembly in a same-origin Web Worker (strict CSP; WebGPU only with JSPI and `shader-f16`, never a silent CPU run: `DeviceUnsupported`), `SkyLlama.xcframework` in the iOS app, `libskyllama.so` in the Android app, the managed `llama-server` in the Mac app; the same GGUF model and LoRA adapter (a `Std.Ai.Train` adapter included). Nothing downloads before the app calls `Device.prepare` after the user's consent (`Device.status` gives the size, then the progress); files come from the app's own server (`/_sky/ai/device/<slot>`, an allow-listed `/_sky/ai/blob/<sha256>`), checked by SHA-256 chunk and file. A call on the device sends nothing to the server, no prompt is stored and nothing is reported; a registry adapter runs on devices only after `Registry.allowOnDevice` (a scrubbed, registered dataset). `Device.recordPrompts` + `Eval.prompts` + `Device.replay` score one eval suite on the device and the server. Engines: `sky ai provision --device web|ios|android`; build flags `--ai-web-engine webgpu|cpu|both|none` and `--ai-embed <slot>`. See `docs/ai/device.md` and `examples/75-ai-everywhere`. Test it all offline with mock-by-default HTTP. The end-to-end capstone is `examples/66-slack-agent` (a durable Slack bot: @mention → durable run → firewall-gated threaded reply); `examples/72-ai-support-desk` shows a typed tool and a structured answer (`Assist.triage`, `Assist.ask`). |
| **Observability** | `Std.Log` structured logs; the dev console auto-mounts at `/_sky/console`; `OTEL_EXPORTER_OTLP_ENDPOINT` for an external collector. Telemetry **storage** is tunable via `Sky.Config.withTelemetry*` builders (or `SKY_TELEMETRY_*` env, which overrides them): counter/histogram coalescing windows to cut DB rows, and `withTelemetryDbCapacity` for the hourly size-report "near full" flag. Telemetry never records a raw request path, a query string, URL userinfo or a full client IP: paths are route templates (else data segments become `:redacted`), outbound spans drop the query, client IPs are anonymised. Keep safe query keys with `Sky.Config.withTelemetryQueryKeys [ "page" ]`; `Sky.Config.withTelemetryUrl UrlPath\|UrlFull` and `withTelemetryClientIp IpFull` widen it for a trusted collector. Widening is code only: `SKY_TELEMETRY_URL` / `_CLIENT_IP` / `_QUERY_KEYS` may only narrow it. See `docs/observability.md` + `sky doc Sky.Config`. |
| **Sky.Live navigation** | Every internal link is `sky-nav` (one persistent SSE per session). Bare `<a href>` only to deliberately leave the app. The URL fragment (`#…`) never reaches the server: read it with `Sub.onFragment toMsg` (at load and on every change; Sky.Live, Sky.Spa and the `Std.App` web targets). The query string is `Sub.onQuery toMsg` (a `Dict String String`, at load and on every change, untrusted input). A view that switches between a table and cards uses `Sub.onBreakpoint [ 600, 900 ] toMsg`: the largest listed width the viewport is at least (0 below all), at load and only when a resize crosses one. `Sub.viewport toMsg` gives the width itself in CSS pixels, at load and after a resize settles (on Sky.Live one server request per settled resize). To move the address bar from `update`, return `Nav.pushUrl "/path"` / `Nav.replaceUrl "/path"` / `Nav.clearFragment` (`Std.Nav`, same-origin only): it routes like a `sky-nav` link, with no reload. For an update-driven scroll, return `Nav.scrollIntoView "target-id"` (or `scrollIntoViewIfNeeded` / `scrollToTop`). It runs after the corresponding DOM commit, including a server answer. Use `Ui.htmlAttribute "id" "target-id"` on the target. No app JavaScript is needed. |
| **Document language** | Set `lang` and `dir` of the root `<html>` element from the model with `App.withDocument (\model -> [ Document.lang model.locale, Document.dir Document.Ltr ])` (`import Std.Html.Document as Document`; also `Document.class`, `Document.data`, `Document.translate`). Screen readers, browser translation, hyphenation and `:lang()` CSS read the language from `<html>`, not from an element in the view, so do not put `lang` on the root view element. Every web target writes the attributes on the first page and follows a change with no reload (Sky.Live sends the new set with the update that changed it, the Sky.Spa client sets it after the render). A `lang` that is not a well-formed BCP 47 tag, or a `data` name that starts with `sky-`, is not written and is logged once. The last value of a repeated attribute wins. A Sky.Spa page with no `lang` keeps `lang="en"`. Terminal targets ignore it. |
| **Password forms** | `Ui.form [Ui.onSubmit DoSignIn]` with a typed record; never per-keystroke `onInput` on a password field. The record's fields must be `String`/`Int`/`Float`/`Bool`/`Maybe` of those (`[E2010]`); each is decoded strictly from the control with the same `Ui.name`. |
| **Server-only data (Sky.Spa)** | Every model field of a client app reaches the browser (the seed, the saved model, the RPC answers). Data only the server may hold (a server-side price, a token of another service, a score) goes in **`Std.Session`**: one typed record per session, `App.withSessionState (Session.state codec fresh)` (or `Live.withSessionState`), read with `Session.get st` and changed with `Session.update f st` (atomic) in server arms, mapped to what the page shows before it reaches a Msg. It lives in the session store (`[live] store`), is keyed by the signed `sky_spa` cookie (Sky.Live: the server-side session), has no record before a server write, is at most 16 KiB (`Session.withMaxBytes`; `SKY_SESSION_STATE_MAX_BYTES` may only lower it) and ends at sign-out or a change of user. Errors (domain `"session"`): `StoreUnavailable` (fails closed), `TooLarge` (nothing written), `Contended`, `NoSession`. The state type in the model, a Msg or a topic is `[E2020]`; a `Secret` or a key in a server-rendered model stops the build. See `docs/skyspa/session-state.md`. |
| **No raw HTML/JS** | `Std.Ui` HTML-escapes everything. `data-sky-eval` is gone (no runtime path evaluates a string); use `data-sky-path` for URL sync. An attribute or tag name that is not a valid name, an inline `on…` handler and `srcdoc` are never written (v0.33.0): bind events with `Std.Html.Events` / `Ui.on…`. |
| **Third-party JS widgets** | A widget island: `Ui.island { name, id, props } attrs` (or `Html.island`) is an element the widget owns; the server never patches inside it and the client keeps it across re-renders. The widget registers from a same-origin file loaded with `<script defer>` (`window.Sky.island name { mount, update, command, destroy }`; no inline script, strict CSP). Its events arrive as typed Msgs through `Ui.onIslandEvent type decoder toMsg` (a rejected payload is logged and dropped); `Cmd.toIsland id name payload` sends it commands. Its state lives in the browser, so report what matters and feed it back through `props`: a remount starts from `props`. See `docs/skyui/overview.md` (Widget islands). |

The app-shape details (Sky.Live TEA loop, routing, session lifecycle, forms,
`Std.Ui` layout, Sky.Tui, Sky.Webview) live in `docs/skylive/`, `docs/skyui/`,
`docs/skytui/`, `docs/skywebview/`. Read the relevant one before building.

### Production gate (when the user says deploy / prod / Cloud Run / K8s)

**This is the same checklist the app prints on every dev start**, under its
`listening` line. One list, in two places, deliberately — see
`runtime-go/rt/startup_report.go`. `sky audit --posture --env-file <deploy env>`
checks most of it in CI, from the builders in code and the names (never the
values) of the deploy environment file.

- `ENV` set to anything that is **not** `dev` / `development` / `local` (the
  runtime tests for the dev spellings, not for the literal `production`). Locks
  the dev console + banner + metrics. A bind off loopback locks the console and
  `/_sky/metrics` whatever `ENV` says (v0.33.0), and a production app refuses
  to start with a test seam set (`SKY_TEST_*`, `SKY_EMAIL_DRY_RUN`, …).
- `SKY_CONSOLE_AUTH` = `token` \| `app` \| `oidc` \| `off`. `oidc` (v0.34.0, or
  `App.withConsoleOidc { issuer, clientId }` in code) signs in through an
  OpenID Connect provider (PKCE, checked ID token); `App.withConsoleOperators`
  names the operators, everyone else is read-only. Every console action
  writes a `Std.Audit` event, and a session idle for 15 minutes ends. With
  `token`, a second factor is optional: set **`SKY_CONSOLE_TOTP_SECRET`** (a
  base32 authenticator secret) and the token sign-in asks for its code.
  Without it the token alone signs in, and in production the startup report
  and `sky audit --posture` (a low finding) recommend `oidc` or the secret.
  With `token`, also set
  **`SKY_CONSOLE_TOKEN`** — without it the console falls back to an
  auto-generated `.sky/console-token`, which a container regenerates every boot
  and no operator can read. With `app`, the app's own signed-in admins open the
  console: add **`App.withConsoleAuth check`**, where `check : Request -> model
  -> Task Error (Maybe Console.Identity)` reads the signed-in model (or the
  app's own cookie) and returns `Just` an identity for an admin; everything else gets 403 (fail closed). `app` without
  `withConsoleAuth` refuses every console request. With `token`/`app` set and no
  console mounted the app **exits 1**; `off` is the way to declare the surface
  intentionally absent.
- `SKY_ADMIN_TOKEN` for the `/_sky/metrics` bearer. (`SKY_METRICS_TOKEN` and
  `SKY_CONSOLE_TOKEN_SECRET` are back-compat aliases for it, not separate
  settings.)
- Every shared secret is **32 bytes or more** in production, or the app
  refuses to start naming the variable: `SKY_CONSOLE_TOKEN`, `SKY_ADMIN_TOKEN`
  and its aliases, `SKY_CONSOLE_HUB_TOKEN`, `SKY_INGEST_TOKEN`,
  `SKY_CONSOLE_INTERNAL_TOKEN`, `SKY_AI_SERVE_TOKEN`. Make one with
  `openssl rand -hex 32`.
- Multi-replica → a **shared** session store (`redis`/`postgres`), sticky
  sessions (a proxy-issued affinity cookie; the session cookie is `sky_sid`,
  `__Host-sky_sid` over HTTPS, and its value changes at sign-in), and
  cross-instance pub/sub (`store=redis` or
  `SKY_LIVE_BROKER_URL`). `memory` and `sqlite` are single-instance only.
- TLS to the database and the store (v0.34.0): the connection URL decides,
  and the runtime never refuses a connection because of TLS. To require
  verified TLS write `sslmode=verify-full` (PostgreSQL) or `rediss://`
  (Redis), with `sslrootcert=/path/ca.pem` for a private CA. Behind a service
  mesh or on a private network, declare plaintext (`sslmode=disable`,
  `redis://`). In production, for a host that is not loopback, a PostgreSQL
  URL with no `sslmode` whose connection is not verified TLS gives one WARN
  and a start-up warning. A declared weaker choice gives an INFO note. See
  `docs/migration/v0.34.md`.
- Bursts: by default a burst of `/_rpc/<Msg>` or `App.api` requests queues
  inside the process. Bound them with `App.withAdmission (Admission.policy |>
  Admission.withLimit Admission.Rpc 64)` (`Std.Admission`; a hook can also
  answer 429 / 503 per request, keyed on the verified `load.session`, never
  a raw cookie); `SKY_ADMISSION_RPC_LIMIT` /
  `SKY_ADMISSION_API_LIMIT` may only lower the code's limit. A request over
  the limit gets 503 with `Retry-After` at once, and the Sky.Spa client
  re-sends it by itself. Request bodies have a limit per route kind (1 MiB
  for `App.api`, `App.withMaxBody` / `withMaxUpload` raise it; 413 names
  the builder), and a multipart body is parsed only on a
  `Server.withMaxUpload` route.
- Audit events (this item is in these docs only, not in the printed
  checklist, which keeps to six lines): with no `Audit.install`, the
  runtime's own events (Std.Auth, the Sky Console) go to **stdout**, one JSON
  line each (v0.34.2). For the retention a regulator asks for, ship stdout to
  durable storage, or install a log with `Audit.store db` (keeps 400 days,
  `Audit.withRetention`) and `Audit.withKey` so a pruned table stays
  tamper-evident. A file is opt-in: `SKY_AUDIT_PATH` (rotated at 64 MB, 5
  files kept).
- Health checks: probe **`/_sky/healthz`** (liveness, always 200) or
  **`/_sky/readyz`** (503 until the store and database answer, and while
  draining). Never probe a path the app does not declare (`/healthz`,
  `/health`): since v0.27.9 the app's `withNotFound` page is sent with **404**,
  so such a probe fails.
- Bind address: production binds **all interfaces** by design (containers,
  VMs and proxies need it); dev binds `127.0.0.1`. `SKY_HOST` overrides either
  (`SKY_HOST=127.0.0.1` to keep a production process on loopback behind a local
  proxy). The line under `listening` states the real bind, e.g. `bind
  0.0.0.0:8000  all interfaces (production default; SKY_HOST narrows)`. In
  production a loopback bind is not access control: the Host guard is off
  there, so put the proxy in front of it. A desktop window (`--target
  desktop`) binds loopback in every mode and mounts no console unless
  `SKY_CONSOLE_AUTH` names a mode.
- WebSocket upgrades (`Sky.Http.Server.WebSocket`) need
  `Ws.withOriginPatterns [...]` in production, or they get 403. A deploy that
  leaves `ENV` unset no longer accepts every origin: outside production only
  same-host, loopback and `SKY_ALLOWED_HOSTS` origins pass.
- Outside production only: the loopback listener refuses a request whose
  `Host` is not `localhost` / `*.localhost` / a loopback IP / `10.0.2.2` / the
  `SKY_APP_URL` host / a `SKY_PUBLIC_URL` host (anti DNS rebinding). A dev
  proxy name, a Codespaces URL or a LAN name needs `SKY_ALLOWED_HOSTS` (comma
  list, `*.app.github.dev` wildcards; `*` is refused since v0.33.0) or
  `SKY_PUBLIC_URL` (one exact https origin).
- Content-Security-Policy: every page Sky serves (Sky.Live, the Sky Console,
  Sky.Spa) works under `script-src 'self' 'wasm-unsafe-eval'` with **no hashes
  and no `'unsafe-inline'`** — the scripts are same-origin files
  (`/_sky/live.<hash>.js`, `spa-boot.<hash>.js`). Since v0.33.0 the runtime
  sends that strict policy by default, in every mode, with `nosniff`,
  `Referrer-Policy` and `frame-ancestors 'self'` (it never overwrites a header
  the app set). An inline `<script>` or a third-party host is blocked: put
  script in a same-origin file and add hosts in code,
  `App.withCsp (Csp.policy |> Csp.allowImages [ "https://img.example.com" ])`
  (`Std.Csp`: `allowImages` / `allowFrames` / `allowScripts` / `allowStyles` /
  `allowFonts` / `allowConnect` / `allowFormAction` add sources, `off` sends
  none, code only) and `App.withFrameAncestors [ "'self'" ]` for who may frame
  the app (code only; `SKY_CSP=off` and `SKY_LIVE_FRAME_ANCESTORS` are
  ignored). See `docs/sky-toml.md`.
- A POST, PUT, PATCH or DELETE to `Server.api` / `App.api` that carries a
  cookie and no `Authorization` header must come from the app's own origin,
  else 403. A browser origin the route serves is listed in
  `Middleware.withCors`; a cross-site callback route is marked
  `Server.crossSitePost`. CSRF is turned off only in code
  (`Sky.Config.withCsrf False`); `SKY_CSRF=off` is ignored.
- Security builders (v0.33.0, `Std.App`; `Std.Live` has a twin of each, and
  `Sky.Http.Server` has the server-wide ones in `listenWith settings`). Behind
  a proxy: `App.withTrustedProxies [ "10.0.0.0/8" ]` (or
  `withTrustedProxyHops 1` on Cloud Run), else `X-Forwarded-For` is ignored
  and every client has the proxy's address (`SKY_TRUSTED_PROXIES` /
  `SKY_TRUSTED_PROXY_HOPS` may only narrow the builder, and are refused when
  the code opens no trust: no non-empty list and no hop count above 0).
  Session length is code: the `ttl` field of `App.withConfig (WebConfig …)` or `Live.withTtl`; `SKY_LIVE_TTL` and
  `SKY_LIVE_IDLE_EVICT` may only shorten it. A slow upstream gets a longer
  `Http.withTimeout`; `SKY_HTTP_CLIENT_TIMEOUT` may only shorten it. HSTS (`max-age=31536000`) is on
  for production responses over HTTPS; `App.withHsts` changes it (`Std.Hsts`:
  `on`, `subdomains`, `off`, the last code only).
  Limits: `withMaxBody`, `withMaxUpload`, `withEventRate { perSecond, burst }`,
  `withMaxSessions`, `withRecursionLimit`, and
  `withServerTimeouts { readHeader, read, write, idle }` (milliseconds; a
  longer timeout is code only, `SKY_HTTP_*_TIMEOUT` may only shorten it).
  Outbound: `withPublicEgress`
  refuses private addresses for every request (`Http.allowPrivate` opens
  one); `withOriginsOnly` refuses every request not built with
  `Http.atOrigin` (`SKY_HTTP_EGRESS=origins` may only turn it on). A `web:app` server: `withSession
  "session"`; `withRpcErrorDetail` only while you debug. `withConsoleEmbedOrigin` names the
  one origin that may frame the console. A bad value stops the app at start
  with an `InvalidInput` error naming the builder. See
  `docs/skyapp/overview.md`, "Security builders".

> **`SKY_AUTH_TOKEN_SECRET` is not a runtime setting, and this gate used to say
> it was.** Nothing in `runtime-go/` reads it: `sky_sid` is unsigned random hex,
> and `Auth.signToken` takes its secret as a Sky-level *argument*. The name is a
> convention in user code (`System.getenvOr "SKY_AUTH_TOKEN_SECRET"`) that only
> `sky doctor` knows about. If you use `Std.Auth`, whatever variable you feed
> into `Auth.signToken` must be ≥ 32 bytes; if you don't, setting it changes
> nothing.

Env var reference: `docs/sky-toml.md` + `docs/skylive/architecture.md`.

### Security rules (v0.33.0)

Every default and the threat model are in **`docs/security/README.md`**. The
rules an agent must follow:

- **Configuration is code first.** In the maintainer's words: "remember we use
  withX pattern by default with fallback + env var at last or not at all. so
  code discovery is explicit rather than implicit". A setting is a `withX`
  builder. An env var is a fallback that only lowers a limit or turns
  security on. Weakening (`Csp.off`, `Hsts.off`, `withCsrf False`,
  `withFrameAncestors`, `withRpcErrorDetail`, `Http.allowPrivate`,
  `crossSitePost`, a higher limit) is code only. No `sky.toml` key. The
  exception: the telemetry exporter env (`OTEL_*`) and the `Std.Ai` endpoint
  env (`<PREFIX>_AI_<SLOT>_<KEY>`).
- **Sky.Spa trust checks.** An app that builds for Sky.Live builds for
  `web:app` with no extra builder. Every server arm is a `POST /_rpc/<Msg>`
  route, and the backend refuses what the page could not have sent: a signed
  value it did not send, an id in no element of a list it sent, a literal the
  view never sends, a Msg nothing builds. A client arm that computes a value
  a server arm reads runs on the server. What the build cannot check is a
  warning (`[W1100]`–`[W1108]`), never an error: read each one. Check who may
  run an arm (the session, an admin role) in the arm or with
  `App.withGuard guard`, as on Sky.Live. Name the signed session with
  `App.withSession "user"` (a server arm must write it). Do not write
  `App.withPublicRpc` / `App.withClientInput`: deprecated no-ops. The build
  writes `sky-out/spa-trust.txt` (`docs/skyspa/auto-split.md` §30). Never put
  a secret in the model: every field reaches the browser.
- **Outbound hosts.** Build a request to your own upstream with
  `Http.atOrigin origin segments` from an `Origin` (`Origin.fromEnv "VAR"`
  or a literal `Origin.fromString`, `[E2023]`), never from request data
  (the "Outbound HTTP" row above).
- **Untrusted data.** Fetch a URL a user gives with `Http.publicOnly`, or
  set `App.withPublicEgress` for every request (metadata and link-local addresses are always refused, with no opt-out). Check an XML signature over `Xml.sourceOf` the element you read
  (`Xml.parseWithSource`). Export user text to a spreadsheet with
  `Csv.encodeSafe`. Insert request data with `Db.insertRowOnly [ columns ]`
  and update with `Db.updateByIdOnly [ columns ]`.
  Compare secrets with `Crypto.constantTimeEqual` / `hmacSha256Verify` (`==`
  on a `Secret` is `[E2018]`).
- **Dependencies.** `sky audit` (and `sky verify`) checks the app's Go for
  known vulnerabilities. Fix what it names. Do not `--ignore` a finding
  without a reason and a near date.
- **Source check.** `sky check --security` follows request and page data to
  SQL text, commands, file paths, outbound URLs, raw HTML, redirects and
  dangerous Go packages, and finds revealed secrets in logs and secrets in
  the source (`--format sarif` for GitHub code scanning,
  `docs/security/check-security.md`). Fix what it names. Hide a finding only
  with `-- sky-security: ignore[<rule-id>] <reason>`.

### Security in the development loop

Security checks are part of every change, not a step before a release:

1. While you develop, and before every commit or pull request, run
   `sky check` and `sky check --security`, then `sky verify` (format, check,
   build, stores, `sky audit`, tests).
2. Fix every finding. When a finding is a reviewed false positive, hide only
   that one, on its line, with
   `-- sky-security: ignore[<rule-id>] <reason>`; a reviewer reads each new
   one in the pull request.
3. Never merge with an open finding of `sky check --security`, an open
   `sky audit` finding without a reason and a near date, or a red test.
4. Run the same checks in CI. Upload
   `sky check --security --format sarif --out sky-security.sarif` to code
   scanning, so each finding shows on its `.sky` line: copy the workflow in
   `docs/security/check-security.md` ("GitHub code scanning") to
   `.github/workflows/sky-security.yml`. Run `sky verify` in the same CI.
   Before a production deploy, run
   `sky audit --posture --env-file <deploy env>`.

The rules and their fixes: `docs/security/check-security.md`. The defaults
and the threat model: `docs/security/README.md`.

## Build & test

```bash
sky init [name] [--production]   # new project
sky build src/Main.sky           # compile → sky-out/app
sky run src/Main.sky [-- args]   # build + run; args after -- reach System.args (--profile for pprof)
sky check src/Main.sky           # type-check + go build  (≡ sky build)
sky check --security             # source security check, no go build (--format sarif for code scanning)
sky check --format json src/Main.sky   # NDJSON diagnostics on stdout (also build / test / fmt --check)
sky watch src/Main.sky           # file-watch rebuild + restart
sky verify                       # project pre-release gate: fmt + check + build + stores + audit + tests
sky audit [--offline] [--no-build] [--ignore <ID>=<YYYY-MM-DD>:<reason>]   # govulncheck + OSV (pinned, SHA-256 checked) over the app's generated Go; refuses a Go toolchain with a stdlib advisory
sky audit --vex FILE [--format openvex|cyclonedx]   # also write the findings as VEX: affected (called) | not_affected (no call path) | under_investigation | fixed
sky audit --licences [--policy FILE]   # licence of every linked Go module vs a policy (permissive + MPL-2.0 by default; no licence = refused); exit 1 on a refusal
sky audit --posture [--env-file FILE] [--policy FILE]   # production security posture from the builders in code + the NAMES (never values) of a deploy env file; exit 1 on a finding
sky fmt src/Main.sky             # opinionated formatter (idempotent)
sky test tests/MyTest.sky        # Sky.Test runner (SKY_TEST_JSON=<path> → per-case JSON report)
sky test tests/A.sky tests/B.sky --coverage[=dir]   # + function and case-arm coverage → .sky-coverage/
sky coverage report [dir] [--by-module] [--format json|text] [--all]   # per Sky module, function, case arm
sky fuzz src/Main.sky [--target web:app]   # coverage-guided no-panic model fuzz of update (any TEA app; --unguided, --coverage[=dir]); a Sky.Spa target adds the differential split oracle; --forge sends forged RPCs to the built backend
sky doc <Module>                 # stdlib docs (--serve / --tui / --list / --export <dir>)
sky doc --diagram <kind>         # audit-grade diagram: journey (behaviour+DFD) | components (C4) | wire (API & call-paths) | telemetry | audit (whole SOC2/ISO pack → --out <dir>); --format puml|md|svg
sky doc --api openapi            # OpenAPI 3.1 spec of the app's HTTP API, generated from the typed source; --format yaml|json, --no-rpc for declared routes only (proto/grpc/asyncapi planned)
sky doc --evidence sbom [--format cyclonedx|spdx] [--out FILE]   # SBOM of the last build (CycloneDX 1.6 / SPDX 2.3): every linked Go module, Go + Sky toolchains, SHA-256 of each output; same build, same bytes
sky doc --evidence posture [--env-file FILE] [--format md|json]   # the `sky audit --posture` report as a file (exit 0)
sky db init | migrate --gen | migrate | seed | status | push   # file-based migrations
sky db check [--sql [--write] | --code]                      # live DB vs the code (read-only; exit 1 on drift)
sky db start | stop [--all] | ps [--all]                       # local PostgreSQL cluster
sky db provision --embed                                       # fetch + pin a PostgreSQL bundle
sky db provision --shared [--service] [--app <name>]           # one host cluster, role-per-app
sky build --embed src/Main.sky   # bundle PostgreSQL INTO the binary; ./sky-out/app --embed
sky spa-split src/Main.sky --out .split --build   # explicit Sky.Spa split (advanced)
sky add <go/module> | remove | install | update                # Go FFI deps
sky add ./local/dir              # local path dep: go.mod → Go module, sky.toml/src → Sky package (type-checked with your code)
sky package --release --target mobile:ios|mobile:android|desktop:mac   # store artefact → sky-out/release/
sky package --release --target mobile:ios --upload testflight          # + validate and upload to TestFlight (SKY_ASC_*)
sky ai provision | pull | ps | start | stop                    # Std.Ai managed local model engines
sky ai promote <name> <v> --to <alias> | rollback <name>@<alias> | lineage <name>@<alias>   # Std.Ai.Registry
sky ai eval <suite> [--against <alias>] [--candidate <m>@v<n>] [--promote-to <alias>]   # the project's Std.Ai.Pipeline (src/Ai.sky)
sky ai data freeze <dataset> | run <task> [-- args] | members   # --test-mode answers model calls from tests/mocks/
sky ai provision --train mlx|unsloth|fake [--base <base>] | train --data <dir>/<name> [--base dev|hf:<org>/<repo>@<commit>|file:<dir> --serving <model>] | export <run>   # Std.Ai.Train
sky ai train --backend vertex --budget "USD 2.00" ... | image build --train|--tier   # Std.Ai.Train on Google Vertex AI (one L4)
sky ai serve | deploy --service <n> | teardown --service <n>|--run <k>|--all-sky | cloud ls | cloud prices   # Std.Ai.Serve GPU tier on Cloud Run
sky ai provision --device web|ios|android [--from <dir>]   # Std.Ai.Device engines; sky build --ai-web-engine / --ai-embed <slot>
sky doctor [--fix] | upgrade | upgrade-claude | clean
```

`sky db check --write` orders table creation, column additions and indexes for
both adoption and fresh replay. It refuses incompatible snapshot repairs and
constraint-index drops. A snapshot-only unique index can reuse an equivalent
ordinary UNIQUE constraint at application time. Explicit named indexes keep
their normal behaviour.

**Go toolchain floor (v0.33.4).** `sky build` / `check` / `run` / `test` /
`watch` / `verify` (v0.34.0) and `sky doctor` refuse a Go with a known stdlib flaw in what a Sky app
uses: Go older than 1.26, 1.26 below 1.26.12, 1.27 below 1.27.5
(GO-2026-7037 to GO-2026-7052, denial of service in `net/http`; v0.33.2 set
1.26.11 and 1.27.4 for GO-2026-6859). A newer minor passes. No
variable or flag weakens it. The table is `rust/crates/project/src/go_floor.rs`;
its newest entry is the `toolchain` line of `runtime-go/go.mod`, which CI builds
with.

**`sky test` never takes a database from `.env` (v0.29.1).** A test DSN comes
from `.env.test` or the environment, and test mode never loads `.env`, so a
`.env` that names a shared or production database cannot reach a test. A
project whose `.env` names a database runs in test mode even without a
`.env.test`, on the throwaway database (`docs/tooling/testing.md`).

**Sky.Spa entries auto-split.** `sky build src/Main.sky` on a `Spa.app` app
derives + builds the wasm frontend + native backend under `.split/` (no manual
`spa-split`); `sky run src/Main.sky` then runs the backend, which serves the
frontend + `/_rpc` same-origin. `--target desktop|ios|android` (frontend shell)
and `--embed` (bundle PostgreSQL into the backend) COMPOSE with the split, they
do not disable it. `sky check` runs the same split in a private directory and
checks both legs (`sky check` in each, no packaging), so it agrees with `sky
build` (v0.32.4); `sky
spa-split <entry> --out <dir>` is the explicit form when you want the artefacts
kept at a chosen path. (Recursion is impossible: the generated projects carry a
`[spa] generated = true` marker that `sky build`/`sky run` never re-split.)
Each `/_rpc/<Msg>` is a `Server.rpc` route: it takes only same-origin
`application/json` POSTs (403 otherwise; behind a proxy that rewrites `Host`,
set `SKY_PUBLIC_URL`), and `GET /_sky/sub` streams a topic only when the app's
own `subscriptions`, run on the verified session model, names it. A topic keyed
on a non-session model field is refused: key per-user topics on the session.
The split's session cookie is `sky_spa`, `__Host-sky_spa` over HTTPS (v0.33.0:
the plain one is refused on HTTPS, so a visitor signs in again once; over HTTP
an old `sky_sid` cookie moves over and a pre-v0.27.0 token is converted once), a signed
token with a session id: sign-out (the client
clearing its `Session` field, or a server branch that changes it) ends that id
in the session store, so a copy of the cookie from before sign-out is refused.
The cookie lives as long as the token (30 days; `App.withSessionLifetime`
sets it, and `SKY_SPA_SESSION_LIFETIME` may only shorten it), and `App.withPersistExclude [ … ]` names model
fields a reload never takes from an earlier page (server-owned values). The
client keeps a saved model of up to 3,000,000 bytes of JSON (v0.29.9). A write
the browser refuses keeps the copy saved before, warns once on the console and
never stops `update`.
A form submitted while the client hydrates (Enter, a phone's "Go" key, a
password manager) is held, and the client submits it once it is live (clicks
before then are not replayed). Text typed into a field before the client is
live reaches `update` once it is live, however it arrived (v0.29.7). A server-rendered
page's POST forms carry the `__sky_csrf` field, and a native form POST to a
page (no JavaScript, or a lost cookie) answers 303 to the same URL, on Sky.Spa
and Sky.Live, never a 403 JSON page (v0.29.1).
Several replicas need a shared store (`[live] store` / `SKY_LIVE_STORE` =
`postgres` or `redis`) as well as a shared `SKY_SPA_SESSION_SECRET`
(`docs/skyspa/auto-split.md` §25); production refuses to start with no store and
an unwritable data dir, and a development key (`spa-session-secret.dev`) is
never read in production. A link to a path with no client route (or a
`Spa.serverRoute` path) is a full page load. A handled client `Err` is never
logged as an RPC failure; call `Spa.reportRpcFailure` for a real unhandled one.
A `Dict k v` field crosses the wire through `Codec.dict`.

**Sky.Live direct-send is closed by default.** An event with a `Msg` name and
no handler id (the page's own JavaScript calling `window.__sky_send("Name", args)`) is accepted only for
the constructors named in `App.withDirectSend [ "Name" ]`; any other gets
403, and the default accepts none. Events the view binds carry a handler id
and need no declaration (`docs/skylive/architecture.md`, "Direct-send from
JavaScript").

**Serving the wasm — precompressed.** A Go→wasm client is multi-MB raw (~2.5 MB
brotli), so `sky build` precompresses the hashed `main.<hash>.wasm` + `wasm_exec.js`
in `frontend/dist` to `.gz` (`gzip -9`) and `.br` (brotli quality 11, written by
`sky` itself with the `brotli` crate in parallel parts: no tool needed, ~3x
quicker than `brotli -q 11` for a file within 1% of its size).
`--precompress=max|fast|off` (or `SKY_PRECOMPRESS`) picks the level: `fast` is
brotli 9 + gzip -6 (seconds, ~18% larger `.br`), `off` writes none
(`--no-precompress` is its alias, and every level first removes the assets'
earlier `.br` / `.gz`); `max` is the default, and becomes `fast` with a warning
when the available memory does not hold its parallel brotli. The Sky backend's static
mounts send them: a request that accepts `br` (else `gzip`; a fixed order, not
by q-value) gets the `.br` (else `.gz`) file as it is, with the original's
Content-Type and Last-Modified and an ETag per encoding, only when the build's
`dist/sky-precompress.json` lists it and the source and sidecar still have the
size and SHA-256 it records. A Range request that accepts the encoding ranges
over the sidecar (206 with Content-Encoding); one that does not, a file with no
listed variant, and a `.gz` / `.br` a user committed in their own static dir get
the raw file (gzipped on the fly as before; `runtime-go/rt/static_precompressed.go`).
Every static response says `Vary: Accept-Encoding`.
A separate static host serves them with Caddy `file_server { precompressed br gzip }`
(Caddy's `encode` has no brotli), or nginx `gzip_static` + `ngx_brotli`. The wasm
is content-hashed + `immutable`, so allow a CDN to cache `*.wasm` (Cloudflare does
not by default). Deploy-time `brotli` bridges are no longer needed — the build
emits `.br`/`.gz` itself (`rust/crates/sky/src/main.rs`, `precompress_web_asset`).

**Embedded PostgreSQL — dev/prod engine parity.** `Std.Db` is dialect-safe
across SQLite and Postgres, and that gap is a real tax (an exact decimal is
`NUMERIC` on PostgreSQL but `TEXT` with a Sky collation on SQLite, which raw
SQL and the `sqlite3` shell do not know). Running the same engine in
development that you run in production is now the easy path.

The rule that makes it work: **the app never knows which tier it is in.** It
consumes a DSN (`<PREFIX>_DB_PATH`, or `DATABASE_URL`) — only the provisioner
changes. `sky run` supervises a per-project cluster; `./app --embed` runs its
own; an operator sets a DSN; a shared host cluster issues one per app. Opt in
with `[database] embedded = true`. `--embed` alongside an explicit DSN is an
**error**, not a precedence rule.

> **Bundles are published.** `sky db provision --embed` resolves
> **`postgres-bundle-v18.6`** (built by `.github/workflows/postgres-bundle.yml`,
> cut 2026-08-19) and fetches a self-contained, licence-clean PostgreSQL 18.6
> tarball for the host platform — linux/darwin × amd64/arm64, each with an SBOM
> and verified against the release's `SHA256SUMS`. The tree vendors its
> permissive deps (openssl/icu/xml2/zstd/lz4/zlib) under `@rpath`/`$ORIGIN`, so
> it drops into a **glibc** image (debian-slim, distroless-base) with no host
> packages. `SKY_POSTGRES_BIN` or a system PostgreSQL still works for `sky db
> start` if you'd rather not fetch. Full design: `docs/skydb/embedded-postgres.md`.

**Where embedded PostgreSQL can run.** The bundle is glibc-linked and needs a
glibc userland (with `libstdc++`), a **durable writable data dir**, and the run
user in `/etc/passwd`. Verified empirically (`sky db provision --embed` + a Sky
app querying it, under Apple `container`):

| Target | Embedded PG |
|---|---|
| macOS / glibc-Linux laptop · EC2 / GCE / any glibc Linux VM | ✅ (a VM's persistent disk is ideal) |
| Container: `debian-slim` / `distroless-base` **+ a mounted volume** | ✅ (`server_version=18.6` returned) |
| Container: **Alpine** (musl) or **`FROM scratch`** | ❌ no glibc loader; `gcompat` still dies on libstdc++ + glibc-fortify symbols — needs a musl/static bundle |
| **Cloud Run** | ⚠️ warm single instance **+ a mounted volume** only (FS is in-memory/ephemeral) |
| **AWS Lambda / GCP Cloud Functions** | ❌ stateless/ephemeral — pair with managed PG |
| **Windows** (native) | ❌ no Windows bundle + the machinery is unix-socket only → WSL2 or a system PostgreSQL via `DATABASE_URL` |

Rule of thumb: durable, single-owner storage → embedded PG on a **VM or a
container-with-a-volume**; stateless serverless → **managed PG** (Cloud SQL /
RDS). Where the bundle cannot run the runtime **refuses loudly** (the "PostgreSQL
binaries do not run" check), it does not silently lose data.

**Build speed — what the build reuses.** Every `go build` goes through one
builder (`rust/crates/project/src/go_cmd.rs`) and passes `-trimpath`, so a
package compiled in one directory is a cache hit in any other (a new checkout,
each Sky.Spa leg, a desktop shell); `--no-trimpath` opts out and `sky run
--profile` builds without it. `go build -p` is sized from the dependency
compiles (`go_jobs.rs`; `main` compiles alone), `--go-jobs <n>` overrides it.
Exactly pinned Go FFI modules skip `go get` on a rebuild (`go_get_memo.rs`).
An SSR client build's backend leg builds beside its frontend leg and links the
wasm name through `skybuildinfo`, handed over on the backend's stdin
(`spa_wasm_handoff.rs`); the wasm client links a constant stamp, so its hashed
name changes only with its source. The bundle's `.gz` /
`.br` are compressed at once, beside the backend leg. Over its cap the Go cache
loses its least recently used entries, not everything. For CI, cache
`~/.sky/go-build`, `~/go/pkg/mod` and `~/.cache/sky/precompress` — not
`~/.cache/go-build`, which `actions/setup-go` caches — and never restore a
cache an untrusted job can write into a release job (`docs/tooling/cli.md`,
"Caching builds in CI").

**Never run `sky build` from the repo root** — it overwrites the compiler binary
in `sky-out/`. Always `cd` into the example/project dir first.

Compiler development (Rust): `cd rust && cargo build --release -p sky`. The
verification sweep — `cargo test --workspace` + the xtask gate suite
(`cargo run -p xtask -- <gate>` for roundtrip / resolve / infer / reject /
build-run / coerce-floor / repro / golden / fuzz) + the example sweep
(`scripts/example-sweep.sh`) + behavioural conformance (`scripts/conformance.sh`)
— is the source of truth. Green-everywhere is a hard release gate. Corpus gates
are necessary but **not sufficient**: a change is not verified until it also
passes the full example sweep + a real app (see
`docs/rust-rewrite/13-change-verification-and-edge-cases.md`).

**Live tests fail rather than skip.** Some tests need a real environment — a
PostgreSQL installation, a Go toolchain, the `sqlite3` client — and `cargo test`
**fails** when one is missing, naming what to install. That is deliberate:
fourteen tests covering the shared-cluster security boundary used to end their
probe with `eprintln!(…); return;`, and with and without a cluster they printed
byte-identical verdict lines (`ok. 14 passed`), so CI — which installed no
PostgreSQL in the only job that ran them — had never run one of them. If you
genuinely cannot provide the environment, say so out loud:

```bash
SKY_LIVE_TESTS=skip cargo test --workspace   # the ONLY way to skip a live test
```

New live tests gate through `rust/crates/sky/src/live_gate.rs`
(`live_gate::required(Need::Postgres, <your probe>)`), and
`rust/crates/xtask/tests/live_tests_are_not_silently_skipped.rs` fails the build
on the shapes that used to be written instead. The Go runtime's tests follow
the same rule and the same variable: a test that needs Node.js or PostgreSQL
calls `requireNode(t)` / `requirePgBinDir(t)` (`runtime-go/rt/live_gate_test.go`),
which fails naming what to install unless `SKY_LIVE_TESTS=skip`.

`xtask coerce-floor` takes the same variable for the same reason. Its golden
locks a runtime-narrowing floor **per project**, and a project whose generated
FFI surface is absent (`sky-ffi/` and `.skydeps/` are `.gitignore`d, so a fresh
checkout has neither) cannot be measured — which used to be filed under "did not
emit (not gated)" while the run reported PASS on the remainder, measuring 56 of
61 rows. An unmeasurable row now FAILS, naming the `(cd <project-dir> && sky
install)` that fixes it; `SKY_LIVE_TESTS=skip` downgrades it to a loud
`UNMEASURED` block, and `--bless` refuses under a shortfall rather than write a
golden mixing measured rows with carried-forward ones. Both verdict lines state
how many of the golden's rows the run actually covered.

`cargo run --release -p xtask -- harness` runs the registered gates through the
gate harness, which enforces each gate's budget by `killpg`, requires an exact
assertion count, and refuses to report PASS when it cannot establish a verdict
(`NOT RUN` / `UNPROVEN` → `UNKNOWN`, exit non-zero). Every registered gate
declares a falsifying mutation — an empty set fails the build — and
`--verify-falsifiers` proves the mutation makes the gate red — incrementally:
it re-proves only gates whose proof inputs changed (`--all` re-proves every
gate; the nightly and the release pass it). Per change, `scripts/gates-for-change.sh`
runs the narrowest gates for the paths you changed; the merge/release gate is
the release workflow's full suite. See `docs/tooling/gate-harness.md`.

## Non-negotiable code rules (enforced by `cargo test`)

These apply to any Sky code you write or any compiler change you make:

- **No `Result String a` / `Task String a`** in public surfaces — use `Error`.
- **No runtime panic from well-typed Sky code.** Every known panic class has a
  regression test (`runtime-go/rt/*_test.go` / `test/**Spec` / conformance).
- **No `Std.IoError`, no `RemoteData`** — both removed pre-v1.
- **No silent numeric coercion** — `AsIntChecked` is fallible; `OrZero` marks
  display-only lenient helpers.
- **No raw `.(T)` assertions on any-typed thunks** — route via `rt.Coerce[T]`.
- **Record field enumeration sorts by `_fieldIndex`** before order-dependent emission.
- **Secrets are typed** — every secret-bearing argument is the opaque
  `Sky.Core.Secret.Secret`, never `String`/`any`: `Auth.signToken`/`verifyToken`/
  `signSlidingToken`, `Jwt.hs256` and `Jwt.rs256` (the RSA *signing* key; the
  public verify key is `Jwt.rs256Verify : String`), the `Crypto` AEAD keys
  (`aesGcmEncrypt`/`Decrypt`, `chacha20*`, `aesKeyFromPassword` — which also
  *returns* a `Secret`), and `Http.withBearer`/`withApiKey`. Since v0.33.0 so
  is every password and token: `Auth.register`/`login`/`loginWith`/
  `hashPassword*`/`verifyPassword`/`passwordStrength`, the token of
  `Auth.verifyToken*`/`setSlidingCookie` and `Jwt.decode`/`decodeWith`, the
  password of `Middleware.withBasicAuth`, and the `Std.Email` keys and
  passwords. `Cli.readPassword` *returns* a `Secret`. A `Secret` redacts itself in every print/log/JSON path;
  wrap at the boundary (`Secret.fromEnv "VAR"` / `Secret.fromString runtimeStr`)
  and unwrap only via the greppable `Secret.reveal`. `Crypto.hmacSha256` stays a
  general `String`-keyed primitive (its key is not always a secret). The
  `Std.Crypto` key types (`Sign.SecretKey`, `Kx.SecretKey`) and protocol states
  (`Noise.Handshake`/`Transport`, `Cpace.Pending`) are opaque and redact
  themselves the same way; their bytes leave only as a `Secret`. See
  `docs/security/secret-migration.md`.
- **`sky check` ≡ `sky build`** — both invoke `go build` on the emitted Go.
- **Root-cause fixes only.** Never suppress a type error or warning; a defensive
  cover-up that hides a contract violation IS a violation.

### Engineering norms (repo work)

- **Run the formatter on every file you touch — before you commit.** A change to
  a Rust file runs `cargo fmt` (from `rust/`), a Go file `gofmt -w`, a Sky
  (`.sky`/`.skyi`) file `sky fmt`. This is not cosmetic: drift compounds, and a
  later blanket `cargo fmt`/`gofmt`/`sky fmt` then produces a huge diff that
  buries real changes and, worse, can silently break a source-scanning gate. A
  real example: an unrelated `cargo fmt` split a `cfg.extra_defaults.push(("DB_…"`
  call across lines, the config-surface detector (which matched a CONTIGUOUS
  literal) stopped seeing two DB env vars, they fell out of the census, and the
  config-matrix gate went red with a failure that pointed nowhere near the edit.
  Format-as-you-go keeps every layout-scanning gate honest and every diff small. For Sky source this is enforced: `cargo run -p xtask -- sky-fmt-check` (in `rust-ci`, and in `scripts/gates-for-change.sh` for any `.sky`/`.skyi` change) fails on any tracked `.sky`/`.skyi` file that `sky fmt --check` would change or cannot parse, apart from the entries in `rust/crates/xtask/sky-fmt-exclusions.txt`, each of which carries its reason.
  (Detectors that scan source for a literal must themselves be whitespace-robust
  — see `xtask/src/config_surface.rs::seeded_suffixes`.)
- **No-deferral principle.** A bug you spot — yours or pre-existing, in dev, CI,
  or a sweep — enters the pipeline immediately and is fixed in the next patch.
  "Pre-existing / defer / known issue" are not shipping excuses. The user may
  explicitly override with "ship without fixing X"; that is the only exception.
- **Every feature/bug becomes a regression test** before the fix lands — the
  failing test is the discovery artefact. Compile-time behaviour → cargo tests
  (`rust/crates/*/tests`, the `ty` corpora); runtime helpers → `runtime-go/rt/*_test.go`; stdlib semantics →
  `tests/**/*Test.sky`; behaviour → `tests/conformance/`.
- **Timeout-bound every long command — through the shim, never a bare
  `timeout`.** `cargo test` / xtask gates run under a 60 min ceiling. A test
  that hangs is a bug to bisect, not wait out. In a script,
  `source scripts/lib/with-timeout.sh` and call `with_timeout <secs> <cmd...>`;
  `rust/crates/xtask/tests/scripts_bound_time_portably.rs` fails the build on a
  bare `timeout`. GNU coreutils `timeout` is absent on stock macOS and was
  absent here when the nix shell supplying it went away — at which point
  `timeout 1200 go test -race ./rt/... | tail -8` printed `command not found`
  to stderr, took `tail`'s status, and reported **exit 0 having run nothing**.
  Where the bound only wraps `go test`, prefer its own `-timeout` (it dumps
  stacks and names the hung test) with `with_timeout` outside as the backstop.
- **A gate whose prerequisite is missing FAILS, naming what to install.** Never
  skip, never pass. Shell gates use `require_tool <name> <hint>` from
  `scripts/lib/require-tool.sh`; Rust live tests use
  `rust/crates/sky/src/live_gate.rs`. Both take the same opt-out —
  `SKY_LIVE_TESTS=skip` — and both treat any other value as an error rather
  than guessing.
- **A gate may not measure a compiler older than the tree.** `sky-out/sky` is
  installed by exactly one line (`scripts/build.sh:75`), so a bare
  `cargo build --release -p sky` leaves `rust/target/release/sky` fresh and
  `sky-out/sky` untouched — and every consumer then measures whatever
  `build.sh` last produced. Sixteen scripts read that path and none checked it.
  Source `scripts/lib/fresh-compiler.sh` and call
  `require_fresh_compiler "$SKY" "$ROOT"` (Node: `scripts/lib/fresh-compiler.mjs`;
  it runs the shell library rather than reimplementing it). It FAILS naming
  `./scripts/build.sh`, and unlike `require_tool` it has **no opt-out** — a tree
  that has the sources can always rebuild, so "I cannot fix this" is never true.
  The check is content-aware where content is provable: the build bakes a
  fingerprint of the embedded asset trees into the binary
  (`sky-embed-fp-v1:<sha256>`, `rust/crates/ffi/build.rs::fingerprint`), so a
  legitimate prebuilt binary under fresh-checkout mtimes passes when only
  embed-root mtimes moved and the content matches, and a `touch`ed binary whose
  embedded content is from another tree FAILS regardless of mtimes — never
  `touch sky-out/sky`. The compiler's own Rust sources carry no baked witness
  and remain mtime-compared.
  `rust/crates/xtask/tests/gates_measure_a_fresh_compiler.rs` fails the build on
  a new consumer that skips the check, on a script bash 3.2 cannot parse, on
  the root lists drifting from the `stage(…)` calls in
  `rust/crates/ffi/build.rs` (the staging authority — parsed, not copied), and
  on the shell and Rust fingerprint constructions disagreeing. The loud symptom
  cost a full diagnosis: a sweep after a bare `cargo build` reported 22 of 22
  conformance suites FAILED on a consistent tree. The quiet one is worse — a
  stale binary that PASSES certifies source it never compiled.
- **The embed never contains a hidden or gitignored file.** `build.rs` staging
  drops dot-files and dot-directories as a class: running a bundled console
  writes a runtime secret at `sky-bundled/<app>/.sky/console-token`
  (gitignored, 0600), and before the class rule it was staged into
  `embedded-assets/` and baked into every locally-built `sky` binary —
  recoverable by `grep` from the binary and re-materialised into
  `~/.cache/sky/assets/<hash>/` by any standalone run. Two gates in
  `gates_measure_a_fresh_compiler.rs` enforce it: staging a planted
  `.sky`/`.env`/`.skydata` fixture must drop them, and everything staged from
  the real repo is `git check-ignore`d. Consequence for contributors: a file a
  build must embed may not be hidden, and a hidden file is never a compiler
  input (the freshness walks skip them too, so a runtime-written token cannot
  turn gates red).
- **Disk hygiene.** `scripts/build.sh` + `scripts/example-sweep.sh` prune the Go
  build cache only under disk pressure (over 5 GB with under 30 GB free; build.sh
  also past 20 GB); the `xtask build-run` gate self-guards disk before the sweep;
  the gate build cache (`scripts/lib/gate-build-cache.sh`) is bounded by
  `SKY_GATE_CACHE_MAX_MB` (default 8192). Reclaim manually (`go clean -cache`,
  worktree cleanup) when under 5 GB free.
- **CLI shape: group by job, choose a kind with a flag argument.** A new CLI
  capability joins the command that owns its job (`sky doc` makes files,
  `sky audit` gates, `sky db` / `sky ai` act on their resource). A kind of output
  is the argument of a flag (`sky doc --diagram <kind>`, `--api <kind>`,
  `--evidence <kind>`, `sky build --target <kind>`), never a new top-level
  command. A command that makes files never also gates. Read "How the commands
  are grouped" in `docs/tooling/cli.md` before you add or rename a command or
  flag.
- **Template + doc sync (non-negotiable).** When stdlib / syntax / Sky.Live APIs /
  CLI verbs change, update **this file**, `templates/CLAUDE.md` (+ `templates/AGENTS.md`),
  and the matching `docs/*` in the **same commit** (see the [Deep dives](#deep-dives)
  table). There is ONE doc source for every stdlib module, kernel-only ones
  (`Std.Live`, `Std.Tui`, `Std.Jobs`, `Sky.Http.Server`) included: the `.sky`
  file under `sky-stdlib/`. Its `name : Type` lines and `--` doc comments feed
  the type checker, LSP hover and `sky doc` (`rust/crates/project/src/doc.rs`
  renders from the `.sky` alone). Drift fails CI in `xtask kernel-members` (the
  `hir` kernel tables match the runtime), `project/tests/kernel_surface.rs`
  (each `Ffi.kernel` alias names a real `rt` function),
  `kernel_signature_coverage.rs` (an advertised member has a signature) and
  `kernel_signature_runtime_arity.rs` (the signature arity matches the runtime).
  The public surfaces follow in the same commit too: `README.md` (when a module,
  CLI verb, target, install step or headline capability changes; every README
  sample is a copy of a file CI builds) and the docs index `docs/README.md`.
  The sky-lang.org site is checked and redeployed at each release.
- **Release = bump the version and write the notes in one commit, then the
  version claims follow.** The ONE version source is `[workspace.package]
  version` in `rust/Cargo.toml`: every crate inherits it, `sky --version` prints
  it (`sky v0.27.5`, plus ` (<commit>)` for a build from a source checkout), and
  `default.nix` / `flake.nix` read it. A release bumps it in the SAME commit as
  `CHANGELOG.md`'s new `## vX.Y.Z` heading;
  `rust/crates/xtask/tests/docs_state_the_current_version.rs` fails any commit
  where the two differ (or a crate or Nix file states its own version), and
  `release.yml` refuses a tag that differs from either before it builds. Files
  that state the CURRENT line — `README.md`'s status banner and this file's
  "Current line" — are checked by the same test, so a release that forgets them
  goes red. (`README.md` sat on "v0.19.x release candidate" through
  the whole v0.20 line before that gate existed: the first thing a reader or an
  agent learns about the project, a full minor out of date.) Historical mentions
  ("v0.17 closed …", "shipped in v0.16.6") are facts about the past and are
  deliberately NOT rewritten.
- **Live docs — examples can't rot.** `docs/` is *only* live reference; frozen
  per-version roadmaps and legacy material live under `docs/history/` (excluded
  from gating). `scripts/doc-examples.sh` is the live-docs gate: it `sky check`s
  every full-module (`module Main …`) Sky example in the live docs, so a doc
  example that stops compiling fails CI. Run it after touching docs; opt an
  intentionally-erroring example out with a `-- doc-example: skip` line. The
  stdlib API itself never drifts — it comes from `sky doc <Module>`, generated
  from source.

## Active limitations (verified against HEAD)

Real current constraints you must work around:

1. No higher-kinded types (HM only). 2. No `where` clauses (use `let`).
3. No custom operators.

Most historical limitations (negative-literal args, `Dict.toList` typed keys,
interface satisfaction, zero-arg call arity, recursive-list-op stack growth,
multi-line signatures, head-position alias unfolding, mixed-type SQL params,
`Maybe` SQL params) are **closed** in v0.17–v0.19. The authoritative,
version-tracked list is `docs/KNOWN_LIMITATIONS.md` — check it, not memory,
before assuming a limitation still holds.

## Deep dives

`sky doc <Module>` is the live API. These docs are the design + semantics behind it:

| Topic | Doc |
|---|---|
| Full stdlib reference | `docs/stdlib.md` (+ `sky doc <Module>`) |
| Collections and their costs (`List`, `Dict`, `Set`, `Array`, `String`), `Regex` | `docs/stdlib.md` (the `Array` and `Regex` sections; each function's `Cost:` line in `sky doc`) |
| XML and ZIP — `Std.Xml` (+ `Decode` / `Encode`), `Codec.toXml` / `fromXml`, `Std.Zip` | `docs/stdlib.md` (`sky doc Std.Xml` / `Std.Zip`) |
| Excel and Word — `Std.Office.Xlsx`, `Std.Office.Docx` | `docs/stdlib.md` (`sky doc Std.Office.Xlsx` / `Std.Office.Docx`) |
| Images — `Std.Image`, `Std.Image.Canvas` | `docs/stdlib.md` (`sky doc Std.Image` / `Std.Image.Canvas`) |
| Language + errors | `docs/language/`, `docs/errors/` |
| Compiler architecture (Rust, primary) | `docs/rust-rewrite/` |
| Change verification / edge cases | `docs/rust-rewrite/13-change-verification-and-edge-cases.md` |
| Runtime narrowing — origins, levers, **the floor authority** | `docs/rust-rewrite/14-runtime-narrowing-taxonomy.md` |
| Stdlib correctness (algebraic laws, invariants) | `docs/architecture/sky-stdlib-correctness.md` |
| Sky.Live runtime + architecture | `docs/skylive/overview.md`, `docs/skylive/architecture.md` |
| Sky.Spa — client-side TEA in wasm | `docs/skyspa/overview.md` (design: `docs/skyspa/design.md`, `docs/skyspa/auto-split.md`); server-only data for each session: `docs/skyspa/session-state.md` |
| `Std.App` — one builder, one `--target` | `docs/skyapp/overview.md` (design: `docs/design/unified-app-builder.md`) |
| `Std.Ui` layout DSL | `docs/skyui/overview.md` |
| Sky.Tui / Sky.Webview | `docs/skytui/`, `docs/skywebview/` |
| `Std.Auth` | `docs/skyauth/overview.md` |
| `Std.Db` / Codec / Store / migrations | `docs/skydb/overview.md` |
| Durable workflows — `Std.Durable` | `docs/design/durable-execution.md` |
| LLM agents — `Std.Ai` | `docs/design/std-ai.md`, `docs/ai/local.md`, `docs/ai/eval.md`, `docs/ai/dataset.md` (+ `sky doc Std.Ai.Provider` / `Agent` / `Tool` / `Policy` / `Trace` / `Memory.Pg`); capstone `examples/66-slack-agent` |
| Model slots + managed local engine — `Std.Ai.Endpoint` / `Std.Ai.Local` | `docs/ai/local.md` (design: `docs/design/std-ai-lifecycle.md`; `sky doc Std.Ai.Endpoint` / `Local`) |
| Typed AI failures and evals — `Std.Ai.Failure` / `Std.Ai.Eval` | `docs/ai/local.md#failures`, `docs/ai/eval.md` (`sky doc Std.Ai.Failure` / `Eval`) |
| Model registry — `Std.Ai.Registry` / `Std.Ai.Store` | `docs/ai/registry.md` (`sky doc Std.Ai.Registry` / `Store`); example `examples/71-ai-registry` |
| The project's AI pipeline — `Std.Ai.Pipeline`, `sky ai eval` | `docs/ai/pipeline.md` (`sky doc Std.Ai.Pipeline`); full-stack example `examples/72-ai-support-desk` |
| Training and eval data — `Std.Ai.Dataset`, `Dataset.Scrub`, `Dataset.Synthetic` | `docs/ai/dataset.md` (`sky doc Std.Ai.Dataset`); examples `68-ai-dataset`, `69-ai-scrub`, `70-ai-synthetic` |
| Fine-tuning adapters: `Std.Ai.Train` | `docs/ai/train.md` (`sky doc Std.Ai.Train`), example `examples/73-ai-train` |
| Cost and call ledger — `Std.Ai.Trace` | `docs/ai/trace.md` (`sky doc Std.Ai.Trace`) |
| Cloud training and the GPU tier: `Train.Vertex`, `Std.Ai.Serve`, `Std.Ai.Cloud.Google` | `docs/ai/serve.md`, `docs/ai/deploy-gcp.md` (`sky doc Std.Ai.Serve`); example `examples/74-ai-cloud` |
| On-device models: `Std.Ai.Device` | `docs/ai/device.md` (`sky doc Std.Ai.Device`), example `examples/75-ai-everywhere` |
| Testing the AI lifecycle (offline, local engine, live GCP) | `docs/ai/testing-guide.md` |
| CLI + LSP | `docs/tooling/cli.md`, `docs/tooling/lsp.md` |
| Testing: `sky test`, test mode + mocks, `sky fuzz` | `docs/tooling/testing.md` |
| `sky.toml` + env vars | `docs/sky-toml.md` |
| Internationalisation — `Std.I18n`, `Std.I18n.Format`, catalogues, CLDR data | `docs/i18n.md`, `docs/errors/i18n-catalogues.md` (`sky doc Std.I18n`); example `examples/78-i18n-booking` |
| Observability / console | `docs/observability.md` |
| Getting started | `docs/getting-started.md`, `README.md` |
| Upgrading between minors | `docs/migration/v0.27.md`, `v0.28.md`, `v0.29.md`, `v0.30.md`, `v0.31.md`, `v0.32.md`, `v0.33.md`, `v0.34.md`, `v0.35.md` (loud / loud at run time / silent) |
| Sizing: memory, CPU, sessions | `docs/perf/sizing.md` |

## The test corpus — two layers, and where `examples/` now sits

Three bodies of code carry regression duty, and they are not interchangeable.
Which one a change belongs in is decided by what the change can break.

| Layer | Where | What it is for |
|---|---|---|
| **Layer 1** — the combinatorial corpus | `corpus/manifest.toml` + `xtask corpus` | Systematic VARIATION of language + type shapes, generated, expected values *constructed* by the generator. Membership is the manifest; no gate calls `read_dir`. Every historical defect is a pinned coordinate whose distance-1 neighbourhood is expanded automatically. |
| **Layer 2** — real-world projects | `apps/manifest.toml` (`apps/ledger`, `apps/relay`, `apps/fieldbook`, `sky-bundled/`, `examples/13-skyshop`, `rust/crates/sky/tests/*_flow.rs`) | Surfaces exercised IN COMBINATION as a user would build them: session/SSE/CSRF lifecycle, a real SQL engine (**the only Postgres coverage in the repo**), multi-replica topology, cross-backend `Std.Ui`, the CLI verbs. The class Layer 1 is structurally blind to. |
| **`examples/`** | `examples/00`–`examples/78` (75 projects) | **Documentation samples** — and the standing corpus for the *compiler-facing* ratchets that key on them. |

### The `examples/` contract

`examples/` **keeps its path** (renaming would break every doc link for no gain)
and changes its **contract**:

- **Primary role: documentation.** An example exists to be *read*. It shows one
  coherent thing a user would build, and it is referenced from `docs/`.
- **Retained regression role: the compiler-facing ratchets only.** `roundtrip`,
  `infer`, `shared-world`, `coerce-floor` and the stdout goldens key on
  `examples/`, and those keys are load-bearing — `coerce-floor` locks a
  runtime-narrowing floor per project and the goldens pin whole-program stdout.
- **Product-facing regression duty moved to Layer 2.** "Does the session survive
  an idle SSE hold", "does `liveInto` actually deliver on Postgres", "does the
  app refuse to start when its shared store is unreachable" are asserted by
  `apps/*` gates, not by an example that happens to use the feature.
- **An example is not deleted to make CI faster.** It is deleted only when the
  coverage ledger shows every surface it owns is owned elsewhere. Several
  examples are the *sole* owner of a stdlib module or a `sky.toml` surface;
  `xtask coverage-ledger` generates that table and `--check` fails if a surface
  gets weaker without an accounted `[[weakening]]`.

`00-standard-libs` is the stdlib smoke test; `13-skyshop` the Stripe-SDK-scale
FFI benchmark (76k symbols) and Layer-2 member D; `19-skyforum` the canonical
multi-module Sky.Live form; `26-ui-showcase` every `Std.Ui` primitive. Each
builds clean from a wiped slate (`rm -rf sky-out .skycache .skydeps && sky
build`). Read the example closest to what you're building first.

### Coverage ledgers — three files, all generated

`docs/coverage/` is the accounting, and **no document, ledger or verdict may
quote a number a script did not produce**:

- `denominators.json` — `xtask denominators`. How much surface exists. A
  DECREASE fails unless `removals.toml` accounts for it with a `[[removal]]`.
- `ledger.json` / `ledger.md` — `xtask coverage-ledger`. How strongly each
  surface is covered, today versus under the new architecture, plus the
  mechanically generated sole-ownership table. A surface getting **weaker**
  fails unless `removals.toml` accounts for it with a `[[weakening]]`.
- `falsifier-proofs.json` — `xtask harness --verify-falsifiers`. Which gates
  have been proven able to fail, and when.

## Project layout

```
rust/                     Sky compiler (Rust, PRIMARY — cargo workspace)
  crates/{syntax,hir,ty,lower,codegen,ffi,fmt,sky-lsp,project,xtask,sky}
runtime-go/rt/            Go runtime (embedded)
sky-stdlib/               Sky-side stdlib (embedded)
sky-bundled/              Sky Console + doc-server mini-apps
templates/                `sky init` project templates (CLAUDE.md / AGENTS.md)
examples/                 example projects
docs/                     user + contributor documentation
```

`CLAUDE.md` holds a stricter loop for this repository. Where it and the PIV block below differ,
the stricter rule wins.

<!-- piv:begin contract=1.3 -->
## PIV

This repository follows PIV 1.3: plan, implement, validate. These rules are mandatory.
`piv` is the checker. Get it with:
`curl -fsSLo piv.pyz https://raw.githubusercontent.com/anzellai/piv/dist/v1/piv.pyz`
Run it with `python3 -I piv.pyz <command>`. `piv.pyz` is never committed.

Before the first commit of a task:
1. Run `python3 -I piv.pyz adopt --check`. If it reports drift, run `python3 -I piv.pyz adopt`
   and commit the result as `chore(piv): upgrade to contract <version>`.
2. Pick the change type from the commit subject. `piv` raises it from the diff when needed.

| Type | Plan in `docs/plans/` | Reviews |
|---|---|---|
| `docs`, `deps` from a bot | no | none |
| `fix`, `ci`, `build`, `chore`, `test`, `style` | no | final |
| `feat`, `refactor`, `perf`, more than 400 lines, CI, deploy, auth or `piv.toml` paths | yes | design and final |
| any type with `!` | yes, plus a record in `docs/decisions/` | design and final |

The loop:
1. Plan: write `docs/plans/YYYY-MM-DD-slug.md` from `python3 -I piv.pyz guide plan`.
2. Design review: a fresh agent reads only the plan. On APPROVE, run
   `python3 -I piv.pyz record design <plan path>`. On CHANGES, revise and ask again, at most 3 rounds.
3. Implement: test first. Logic tests run with the command in `piv.toml` `[test] logic`. Behaviour tests live in
   `tests/behaviour/` and run with the command in `piv.toml` `[test] behaviour`.
4. Validate: run `python3 -I piv.pyz validate` until it passes.
5. Final review: a fresh agent reads only the diff. On DONE, run `python3 -I piv.pyz record final`
   as the last commit. Any later commit needs a new final review.
6. Merge only when `piv/validate` is green on the host.

Commit subjects follow Conventional Commits, at most 100 characters.
Details: `python3 -I piv.pyz guide`.
<!-- piv:end -->
