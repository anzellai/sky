# Sky.Spa — client-side TEA (overview)

> **Status: supported feature.** Sky.Spa is the **client-wasm backend of
> [`Std.App`](../skyapp/overview.md)** — you write an `App.app` and select it
> with a client `--target` (`web:app` / `mobile:*` / `tablet:*`); `Std.Spa` is
> the low-level runtime the build drives, not a module you import. The runtime
> partition, the auto-split, and the `Std.Bundle` packaging story are built,
> tested, and stable. It targets **desktop / mobile-embed webview first**; the
> constraints below (e.g. web-as-a-first-class-target) are real current scope
> boundaries, not instability. This page documents what the Sky.Spa target *is*
> and what is **not yet** in scope.

Sky.Spa runs the Sky TEA loop **on the client**. You write the *same*
`Model / Msg / update / view` you would write for [Sky.Live](../skylive/overview.md),
over the *same* renderer-agnostic `Std.Ui.Element` — but instead of the loop
running server-side and streaming HTML patches over SSE, the whole loop compiles
to `GOOS=js GOARCH=wasm` and runs in the browser. Pure `update` branches run
client-side with **zero round-trip**; there is no per-user server `Model`, no
session, no SSE.

- **What it is:** one language for the whole stack, a client renderer over the
  cross-platform `Element`, and an *explicit, typed* server boundary that shares
  one `Std.Codec` with the backend.
- **Where it runs today:** desktop and mobile-embed (webview). Production **web is
  a v2 bet** — the wasm bundle is ~2.5 MB gzip (see [Honest limits](#honest-limits)).
- **Design of record:** [design.md](design.md) (thesis + the two grill findings +
  the staged plan) and [auto-split.md](auto-split.md) (the v2 compiler-derived
  split). Read those for the *why*; this page is the *how-to*.
- **Worked example:** [`examples/60-spa-todos`](../../examples/60-spa-todos) — a
  full-stack Sky.Spa Todos app (wasm client + stateless SQLite backend + one
  shared wire contract).

## Build & run — one command

An `App.app` entry built to a **client `--target`** (`web:app` / `mobile:*` /
`tablet:*`) selects the Sky.Spa backend, which auto-splits into a wasm frontend
+ a native backend by the normal verbs — you do not run the generator by hand:

```bash
sky run   --target web:app  src/Main.sky  # split → build wasm frontend + native backend → run it
sky build --target web:app  src/Main.sky  # split + build both (artefacts under .split/)
sky build --embed --target mobile:ios …   # flags COMPOSE: --embed → backend PostgreSQL, --target → frontend shell
```

Pin the target once in `sky.toml` (`[app]` → `target = "web:app"`) and a bare
`sky build` / `sky run` picks it. `sky run` starts the backend, which serves the
frontend + `/_rpc` + the dev console + metrics same-origin (one binary) — open
the printed `http://localhost:<port>/`. `sky check` type-checks the shared
source without splitting. The explicit generator (`sky spa-split <entry> --out
<dir>`) is the low-level form for when you want the
`frontend/`/`backend/`/`shared/` trees kept at a chosen path; see
[`docs/tooling/cli.md`](../tooling/cli.md) and [auto-split.md](auto-split.md).

## When to use Sky.Spa vs Sky.Live

Sky.Live keeps the loop on the server: per-user `Model`, a live SSE per session,
a full server-side re-render each interaction. It scales, but the ceiling is the
stateful fleet (sticky sessions, session store, SSE fan-out). Sky.Spa moves the
loop to the client, which changes the trade:

| | Sky.Live | Sky.Spa |
|---|---|---|
| Where `update` runs | server (trusted) | client (**untrusted** — see [Security](#security--the-untrusted-client-is-a-first-class-rule)) |
| Pure UI transition | round-trips to the server | **client-local, zero round-trip** |
| Backend | stateful (session + SSE per user) | **stateless** — auth + effects + durable data only |
| Scaling axis | sticky sessions / SSE fan-out | horizontal stateless API; DB is the only shared axis |
| First-paint cost | server HTML (light) | wasm bundle (~2.5 MB gzip today) |
| Target today | web, terminal, desktop | **desktop / mobile-embed**; web = v2 |

Reach for **Sky.Spa** when pure UI transitions should be instant and local (rich
client-side interaction), the backend can be a stateless API, and the delivery
target is a desktop/mobile-embed webview where a one-time wasm download is fine.
Stay on **Sky.Live** for a browser web app today — its first paint is server HTML,
not a multi-megabyte wasm blob.

## The programming model — same as Sky.Live

An app is written exactly like a Sky.Live / web `App.app`; only the build
`--target` (a client wasm backend) and a Model-shape convention change. The four
TEA fields go in `App.app`; routing and the server boundary are attached with
`App.withX` builders (exactly like the web target's optionals):

```elm
appDef =
    App.app
        { init = Model.init
        , update = Update.update      -- pure branches run on the CLIENT
        , view = View.view            -- Std.Ui Element, painted client-side to the DOM
        , subscriptions = Subs.subs   -- Sub.every timers, reconciled after each update
        }
        |> App.withRoutes
            [ App.route "/" All
            , App.route "/active" Active
            , App.route "/completed" Completed
            ]
        |> App.withNotFound NotFound


main =
    App.run appDef       -- built --target web:app  (runner-direct: App.runSpa appDef)
```

`view` is `Std.Ui` (the default — see the pinned defaults in
[AGENTS.md](../../AGENTS.md)), not `Std.Html`: the Sky.Spa client renderer paints
any `Element` tree to the DOM, so the *same* view could target Sky.Live (web),
Sky.Tui (terminal), or Sky.Webview (desktop).

## `Model = { ui, data }` — source of truth, not "where it lives"

In Sky.Spa the *entire* Model is client-owned (the loop runs on the client), so
the useful declaration is **source of truth**, expressed structurally:

```elm
type alias Model =
    { page : Page       -- the routed page (the router sets it)
    , ui   : Ui         -- client-owned, ephemeral, NEVER serialized (no codec)
    , data : DataCache  -- a cached projection of server truth (has a Std.Codec)
    }
```

The wire boundary falls out of the types: **things in `data` have a `Std.Codec`**
(they cross the network and hit the DB); **things in `ui` are plain Sky types with
no codec** (they never leave the client). "Has a codec ⇒ server-backed" *is* the
boundary. Sky removed `RemoteData` pre-v1, so model the fetch lifecycle with an
explicit ADT (`Loading | Loaded a | Failed Error | Stale a`) rather than a magic
wrapper.

> v1 does **not** auto-enforce the `{ ui, data }` split — that is the v2
> auto-split ([auto-split.md](auto-split.md)). v1 apps follow the discipline by
> hand, which keeps them forward-compatible with the v2 mechanism.

**Data the browser must not see goes in session state, not the model.** Every
model field reaches the browser (the seed, the saved model, the RPC answers).
A value that only server code uses (a server-side price, a fraud score, a
token of another service) goes into one typed record per session:
`App.withSessionState (Session.state codec fresh)`, read with `Session.get`
and changed with `Session.update` in server arms (v0.33.0). See
[session-state.md](session-state.md).

## The server boundary — generated, with an explicit low-level form

Under a client `--target` the auto-split derives the boundary for you: an
ordinary effectful `update` branch becomes a generated `POST /_rpc/<Msg>` (pure
→ client, any effect → server; see [auto-split.md](auto-split.md)) over a
`Std.Codec` shared with the backend — one type, one codec, one wire contract, no
OpenAPI/TS drift. The **low-level, explicit** form — talk to a stateless Sky
backend by hand with `Std.Spa.getJson` / `postJson`, decoding with that **same**
codec — is what the generated code uses under the hood:

```elm
Refresh ->
    ( { model | ui = setStatus Loading model.ui }
    , Spa.getJson todosCodec "/api/todos" GotTodos )

GotTodos (Ok todos) -> ( { model | data = { todos = todos } }, Cmd.none )
GotTodos (Err e)    -> ( { model | ui = setStatus (Failed e) model.ui }, Cmd.none )
```

The idiom that makes the wire contract literally one file: put the shared types +
codecs in a single `Shared.sky` and **symlink** it into both the client and
server projects. Add a field there and *both* the client and server stop
compiling — that is the whole point.

`getJson` / `postJson` are ordinary Sky over `Cmd.perform` + `Http` + `Codec`
(no new runtime kernel). They hand `update` a `Result Error a` directly (a 2xx +
decoded body, or an `Err` — a non-2xx status, a decode failure, and a network
failure are all `Err`), so the app writes one `case`, not two.

### How the client paints and handles events

The client renders with the same diff as Sky.Live
([input-authority protocol](../skylive/input-authority-protocol.md) §Patch
operations): children are matched by key (`Std.Ui.Keyed`, a `name`d field) or
by shape, and a matched child keeps its DOM node, so a focused input keeps its
focus, caret and typing when something is inserted above it. Event payloads
follow Sky.Live's convention: `onKeyDown` / `onKeyUp` / `onKeyPress` get
`event.key`, `onCheck` gets the checkbox's Bool, input / change get the value.
A control's value is written only when the rendered value changes (Elm
semantics): when `update` refuses an edit, the field keeps what the user typed. While an IME composition is
open the field's input events are not dispatched; the committed text is, once.
A server-painted first page is adopted (hydrated) only when it shows exactly
what the client's first view says; otherwise the client builds the page itself.
Adjacent texts (`text "Hello, "` next to `text name`) arrive as one browser
text node, and hydration splits that node at the client's boundaries; the
server's nodes stay in the page.

**A form submitted before the client is live (v0.29.1).** Until the wasm
client hydrates, `<html data-sky-hydrating>` is set and an overlay takes
clicks. A keyboard can still submit a form: Enter in a field, a phone's "Go"
key, or a password manager. The boot loader (`spa-boot.<hash>.js`) holds that
submit when the form is one the app handles (`Ui.onSubmit`). When the client
is live it sends the typed text to the app, then submits the form through the
app, so `update` runs once with what the person typed. Clicks before then are
not replayed:
the overlay takes them, and the element under the click is not known. A form
without `Ui.onSubmit` (a plain form to an `App.api` route) submits natively,
as before.

**Text typed before the client is live (v0.29.7).** The browser keeps, for
every form control, what the server rendered (`defaultValue`,
`defaultChecked`, `defaultSelected`) and what the control holds now. Before
its first paint the client reads each control where the two differ: the
person changed it. It keeps that value in the control through the paint, and
once it is live it sends the control its `input` and `change` events, so the
app's handlers run as if the person typed then. This is a check of state, not
a record of events: it does not depend on when or how the text arrived
(typing, paste, autofill, a password manager, a test driver) or on how long
the client took to start. A checkbox or a radio is clicked instead, because
Std.Ui binds its Msg to `click`. A control the person did not change sends
nothing. `<html data-sky-hydrating>` goes only after this step, so a page
without the marker is live and its model holds what the person typed: a test
waits for `html:not([data-sky-hydrating])`, not for an element to appear.
Sky.Live does the same when its client script starts.

Without JavaScript, or if the client never starts, a submit is a native POST
to the page's own URL. The server-rendered page carries the `__sky_csrf` field
in each POST form, and a page answers that POST with `303 See Other` to the
same URL, so the browser shows the page again. It is never the CSRF 403 JSON
page (before v0.29.1 it was). The body is not read. An `App.api "POST /path"`
route on a page's path keeps its POST.

A widget island (`Ui.island`, [Std.Ui overview](../skyui/overview.md#widget-islands--third-party-js-widgets))
works the same as on Sky.Live. The boot loader carries the island runtime, so a
widget file loaded with `<script defer>` can register before the wasm boots.
The client keeps the widget's element when it rebuilds the island's parent,
hands a widget event's `detail` to the Sky decoder, and delivers
`Cmd.toIsland` after the update (a microtask). A `Cmd.toIsland` returned by a
server branch cannot reach the browser: the backend logs
`SpaIslandCommandOnServer`. Any other `CustomEvent` with a `detail` reaches its
handler decoded the way the Sky.Live server decodes a wire argument.

`App.withHead` applies on every page. On an SSR page the backend renders it.
On the static `dist/index.html` shell (an app whose backend has no per-request
work, or a static host) the client applies it once at boot, from the first
model, as Sky.Live does on its first load. Before v0.27.0 the head was dropped
on the static shell.

`App.withDocument` (`Spa.withDocument`) sets the attributes of the root
`<html>` element from the model (`Std.Html.Document`). The SSR page writes them
on the first paint, with `data-sky-hydrating` after them. The client computes
the set once per render and sets it on `document.documentElement` only when it
differs from the set it applied last. A page whose list has no `lang` keeps
`lang="en"`, as every Sky.Spa page had before; an app with no
`withDocument` gets the page exactly as before.

## Msg order and server calls — the ordering contract

The client keeps Sky.Live's TEA contract: **every Msg's `update` runs exactly
once, in arrival order, and the Cmds it returns run.** A server branch (an
auto-split `POST /_rpc/<Msg>`) keeps that contract; it never makes another Msg
run twice or out of order, and it never drops a Cmd. There are two kinds, and
the split picks the kind from the arm (`runtime-go/rt/spa_rpcqueue.go`):

- **Async** (`Spa.rpc`) — the arm's own model write is empty or reads no server
  data. The client runs that write itself when the Msg runs, exactly as Sky.Live
  does, and sends the request at once. The arm may reach its `( model, cmd )`
  tuples through `case`, `if`, `let` and helper calls (v0.27.9; before, only a
  tuple written directly in the arm): the client runs the arm as written, with
  each command that needs the server replaced by the request, and a branch
  that returns `Cmd.none` sends no request and gets no `Applied<Msg>`, as
  Sky.Live performs nothing there. The response comes back later as a Msg of
  its own (`Applied<Msg>`, then the result Msg of a `Cmd.perform serverTask
  ResultMsg`) and runs in arrival order, like any `Cmd.perform` result. Msgs that
  arrive meanwhile run at once, once each, against the current model, with their
  Cmds. Several async RPCs can be in flight together, and their results run in
  the order they arrive.

  ```elm
  Poll ->                                    -- async: the client sets `polling`
      ( { model | polling = True }
      , Cmd.perform (Relay.read model.room) Got )

  Got (Ok data) ->                           -- a client arm: runs when the read
      ( { model | polling = False, inbox = data :: model.inbox }, Cmd.none )

  Select id ->                               -- async too: the client selects and
      selectTicket id model                  -- sets `busy` at once, the draft
                                             -- arrives as `Drafted`
  selectTicket id model =
      let
          opened = { model | selected = id }
      in
      case findTicket id opened of
          Just t ->
              ( { opened | busy = True }, Cmd.perform (Assist.draft t.body) Drafted )

          Nothing ->
              ( opened, Cmd.none )            -- no request on this branch
  ```

  A helper on the path must be a top-level function called with all its
  arguments (directly or through `|>`), in the module that declares `update` or
  in a module the client already uses. Every condition, `case` subject, `let`
  binding and model write the client runs must read no server data: keep the
  task inside the command (`Cmd.perform <task> <Msg>`).

- **Hold** (`Spa.rpcHold`) — the arm's own model write needs server data (an
  inline `Task.run`, a server-tainted value in the model, a condition or a
  `let`), its continuation arms settle on the server (a server-internal chain),
  it reads or writes the signed identity (the session field, see "Client persistence and identity",
  whose trusted value only the server holds), or the client cannot read its
  shape (a tuple bound to a name, a guard wrapper with a lambda, a recursive
  or partly applied helper, `update X model`). The build prints a note for
  every arm that holds, naming the arm, the reason and the change that would
  make it async. Sky.Live runs such an update as one
  synchronous step: nothing else runs on the session until it returns. The client
  does the same: Msgs that arrive while a hold RPC is in flight wait, in order,
  and run once each, with their Cmds, after its response. The response's
  follow-up Msgs (the results of the branch's own server Cmds) run first. So two
  quick `Inc` clicks count to 2, and a draft typed during a `Save` is applied
  after it.

  **Typing during a hold (v0.29.0).** A text box keeps taking letters while
  its keystroke Msgs wait behind a hold, so for that time the model is behind
  what the box shows. While a control's own input Msgs wait, the client does
  not write that control's value (or checked state): the box keeps every
  letter and its caret, and when the waiting Msgs have run the model equals
  the box and the render writes nothing. An arm that sets a different value
  (a trim, a reset) still writes it once the Msgs have run. Before v0.29.0 the
  render after the answer wrote the model's older text into the focused box
  and clamped the caret, and a word typed against a slow debounced search lost
  or swapped letters (a word such as "harbourside" came out scrambled).

  **Hold-free input Msgs (v0.29.0).** An input Msg runs at once during a hold,
  instead of waiting, when the split proves that running it early gives the
  same model. The build lists each such `(hold, input)` pair in the client
  config (`Spa.withHoldFree`, one entry per group of holds that allow the same
  inputs, `"<Hold> … | <Input> …"`). A pair is listed only when the input arm is
  client code that returns `Cmd.none`; it writes no field the hold's result
  or its follow-up arms read or write, and reads no field they write;
  `subscriptions` does not read both a field the input writes and a field the
  hold writes; and the app has no `App.withGuard` and no `App.withRpcError`.
  The client also runs it early only when no other Msg waits ahead of it, so
  it never overtakes a Msg the analysis did not check. `Spa.withHoldFree` is
  generated-only: a call in hand-written code is refused with `[E1011]`
  (docs/errors/E1011-not-exposed.md). A note box whose
  `SetNote` writes only `note` updates at once while a `Save` runs; a search
  box whose `SetQuery` feeds a debounced search that `subscriptions` reads
  waits, and the rule above keeps its letters.

What this rules out, and why it matters: before v0.27.0 the client applied Msgs
during an RPC and then re-ran them on top of the response. A client arm that
spends a single-use value (a `Noise.encrypt` on the model's transport) failed
the second time ("this state value was already used"), and a Msg that decided
on a field the response changed (a timer tick that starts a call when `busy`
is False) decided again, differently, and its new Cmd never ran.

Per-arm guarantees, in one list:

- a client arm runs once, when its Msg arrives, with its Cmds;
- an async server arm's own write runs in the client when its Msg arrives; its
  result runs when the response arrives;
- a hold server arm holds every later Msg until its response has run, except
  an input Msg the split lists as hold-free for it (it commutes with the
  hold); while a control's input Msgs wait, the client leaves that control's
  value alone;
- a server arm's continuation whose own arm is client (reaches no server
  effect) runs in the client when the task's result arrives, on the model the
  client holds then, never on the server from a send-time copy;
- a chain that passes through a server hop (a continuation that itself reads
  server data) settles whole on the server, in one hold RPC: one round trip,
  and no Msg runs between its hops;
- a request is built from the model the Msg ran on, and a retry re-sends the
  same request (the backend's dedupe cache answers it without running the
  effect twice);
- the request carries every model field the server branch reads, also a field
  read through a value derived from the model (`let m2 = { model | n = 0 } in
  if m2.flag …`), so the backend takes the branch Sky.Live takes (v0.27.9);
- a branch that returns `Cmd.none` dispatches nothing, as on Sky.Live. When the
  client runs the arm itself (an async arm, above: `if model.flag then ( model,
  Cmd.perform t Got ) else ( model, Cmd.none )`), it runs the arm's conditions
  and sends no request on a `Cmd.none` branch, and gets no `Applied<Msg>`. When
  the `Cmd.none` sits where the client cannot see it (a guard helper's reject
  path, a hold arm), the request goes out and the backend answers that no task
  ran; the client dispatches nothing. Before v0.27.9 that answer was an `Err`,
  and the client ran `Got (Err …)`;
- an async arm's client copy is checked: the frontend build compiles it, and a
  copy that does not compile makes that arm hold, with a note, instead of
  failing the build.

**Write a long wait as an async arm.** A long poll, a slow relay read or a
model call belongs in a `Cmd.perform` from an arm whose model write reads no
server data; the client then keeps running while it waits (a selection, a
"drafting" label and typed text show at once), and other server calls go out
beside it. An arm that writes a server value into the model holds the client
for its whole round trip. Read the build's `holds later Msgs` notes: each names
an arm that holds and the change that makes it async.

**Latest-wins server calls (v0.35.8).** A Msg sent often, whose older answers
are useless (a search box that calls the server on each keystroke), can be
listed in `App.withLatestRpc [ "SearchChanged" ]`. A newer call of that Msg
from the same page then cancels the older one. The client drops the older
answer (or its error), and releases its hold as for any answer. On the server
the older call's outbound HTTP stops, a call it has not sent yet is refused
(`rpc` / `Superseded`), and its database statement stops; its answer is `409`
with `X-Sky-Rpc-Superseded: 1`. A cancelled arm stops at its next outbound
call or statement, so list only a Msg whose arm may stop part way: a read or a
search, never a write. A Msg not listed runs every call to the end, as
before.

**A failed task is a result, not a console error.** A client-local
`Cmd.perform` whose task fails (`Task.fail`, a `Std.Native` call in a browser
with no native shell, a client `Http` call) delivers its `Err` to the Msg you
gave it, like an `Ok`; the client logs nothing. A server call that fails (a
5xx, a response the codec cannot decode) goes to `App.withRpcError` when the
app declares it. Without that handler the client keeps the model and writes
`[sky.spa] RPC failed; kept last good model (no app-level handler …)` once (the
generated `Applied<Msg> (Err e)` arm returns `Spa.reportRpcFailure e`). A
network error is re-sent by the runtime (see Network resilience below) and
shows the Retry bar only once its retry budget is spent.

## Network resilience — offline, sleep and overload are the runtime's job

A phone that switches apps, a laptop that sleeps, a radio that wakes up late,
a proxy that answers 503 for a second during a deploy: each fails one request
at the network level. The client handles this by itself; the app writes no
retry code and no network banner (v0.27.3, `runtime-go/rt/spa_retry.go`).

- **Transient or final.** No answer, a timeout (a request that does not settle
  in 30 s is aborted) and the statuses 408, 425, 429, 502, 503 and 504 are
  TRANSIENT. Every other answer is FINAL and reaches the app as before.
- **Re-sent by the runtime.** Every server call is safe to re-send: it carries
  a request id, and the backend answers a repeated id from its dedupe cache
  without running the effect again. A client `Http.get` is re-sent too; a
  client `Http.post` is not.
- **Response headers.** A client response's `headers` holds the response's
  headers under canonical names (`Content-Type`), as on the server, although
  the browser gives them in lower case (v0.29.1; before, the client Dict was
  empty). `Http.header name resp` reads one in any case. A cross-origin
  response shows only the headers its CORS policy exposes.
- **Schedule.** Full jitter: the wait before retry *n* is random in
  `[0, min(30 s, 1 s × 2^(n-1))]`. A `Retry-After` header (seconds or a date)
  wins. One request is re-sent at a time, in the order they failed, so a
  click made while offline runs once, in order, when the connection returns.
  A request gives up after 8 attempts or 60 s.
- **Running time, not wall time.** The 60 s budget and the 30 s timeout count
  only time the page could run. While the page is hidden no request is given
  up. A request that was on the wire when the page froze (a phone app switch,
  a laptop lid, a tab restored from the back/forward cache) is re-sent at once
  on resume with a fresh budget: it does not reach `App.withRpcError` because
  the time the page was away made it look old (v0.27.6).
- **Recovery signals.** `online`, the page becoming visible again, `pageshow`
  and `focus` re-send the head of the queue at once, with a fresh budget.
- **A page that is leaving sends nothing (v0.29.5).** From `beforeunload` (a
  link to a server page, a typed address, `location.assign`) the page counts
  as leaving for 10 s, and no request attempt starts, new or re-sent. WebKit
  cancels every request in flight when a navigation starts, and a request
  started on the unloading page is refused and reported as a page error. If
  the page goes away, nothing was sent. If it stays (a download, a 204), the
  request goes on when the window ends, or at once when the page comes back
  from the back/forward cache. The Sky.Live client holds its event re-sends
  the same way. Since v0.29.6 this also covers a navigation that starts
  before the client runs: the boot loader (`spa-boot.<hash>.js`) listens for
  `beforeunload` from the moment the page loads, so the first server call
  (`SpaInit_`) is held too, and a wasm download that WebKit cancels for the
  navigation raises no page error (the loader starts again if the page
  stays).
- **Bounding a burst on the server.** By default the backend runs every
  `/_rpc/<Msg>` call at once. `App.withAdmission` (`Std.Admission`) gives the
  RPC calls and the `App.api` routes a limit on the requests that run at the
  same time, and an optional hook that can answer 429 or 503 per request. The
  hook's `load.session` is the session id inside the request's session
  token (`sky_spa`, or a Spa token still in the legacy `sky_sid`, converted
  as an RPC converts it) after the backend verified it (`Nothing` for a
  forged, expired or
  signed-out cookie), so a per-session throttle cannot be dodged by editing
  the cookie. A
  call over the limit gets 503 with `Retry-After` before its body is read; the
  client treats it as transient and re-sends it after the `Retry-After`. The
  build carries the policy into the backend's boot (the argument must be a
  value the backend can compute). `SKY_ADMISSION_RPC_LIMIT` /
  `SKY_ADMISSION_API_LIMIT` may only lower the limits (v0.33.0). The limits are fixed: an
  adaptive limit is not provided.
- **Protecting a recovering server.** A retry token bucket per origin (10
  tokens; a failure costs 1, a success refunds 0.1; below 5 no automatic
  retry starts) and, after a 429 or 503, client-side adaptive throttling of
  new requests (the Google SRE formula over a 2-minute window).
- **What the user sees.** Nothing while an outage is shorter than 3 s. After
  that, a small non-blocking "Reconnecting…" indicator (taps still work). The
  red "Can't reach the server [Retry]" bar shows only once a request's budget
  is spent, and the indicator goes when the connection is back.
- **`App.withRpcError` receives FINAL errors only.** A blip or a short outage
  never reaches it, so remove any app-level "network error, try again"
  banner.
- **Your own indicator (optional).** `Sub.connection ConnectionChanged`
  delivers `Online | Reconnecting | Offline { pending : Int }` on every change
  (`import Std.Sub as Sub exposing (ConnectionState(..))`). On Sky.Live and
  terminal targets it never fires.

**`Sub.every` is a wake-up, not a clock: read the time the tick carries.** A
browser or a webview throttles timers in a background tab, so a counter of
ticks drifts. Use `Sub.everyWithTime 100 Tick` (`Tick : Int -> Msg` receives
the epoch milliseconds) and derive elapsed time from it. A tick whose update
calls the server is treated as a poll: it is skipped while its previous call is
unsettled, and while the page is hidden only its first call goes out; when the
page is visible again one fresh tick runs at once. A tick that only changes
the client model (a clock, a stopwatch) is never held back.

## WebSocket from the client

A Sky.Spa client can hold its own WebSocket: `Sky.Core.WebSocket` (`connect`,
`send`, `sendBinary`, `receive`, `receiveWithin`, `forEachMessage`, `close`,
and the `onOpen` / `onMessage` / `onClose` / `onError` Subs) runs in the wasm
client over the browser WebSocket API. The split classifies it as a client
effect, so an arm that connects or sends runs in the client, not behind an RPC.

```elm
Connect ->
    ( model, Cmd.perform (WebSocket.connect "/ws") Connected )

subscriptions model =
    case model.sock of
        Just s -> WebSocket.onMessage s Got
        Nothing -> Sub.none
```

A path URL (`"/ws"`) connects to the page's own origin (`ws:` or `wss:` after
the page's scheme), so it passes a strict `connect-src 'self'`. Serve it from
the backend with the server API, mounted with `App.api`:

```elm
wsHandler req =
    Ws.upgrade req (Ws.defaultCfg |> Ws.withOnFrame echo)

App.withRoutes [ App.route "/" Home, App.api "GET /ws" wsHandler ]
```

The upgrade's origin check admits the page's own origin; in production set
`Ws.withOriginPatterns`. What a browser socket cannot do returns an `Err`
instead of being ignored: request headers (`withHeaders`; the browser sends the
session cookie itself, or use a query parameter) and a close code other than
`Normal` or `Custom 3000-4999`. The browser answers pings itself, so
`withPingInterval` has no effect. One reader per socket, as on the server: a
Sub or a Task, not both. Proven in Chromium and WebKit by
`scripts/spa-websocket-e2e.sh`.

## Routing — `App.withRoutes` (History API)

Routing is opt-in via the `App.withX` builders (a single-view app needs none).
The names read exactly like the web target:

- `App.route path page` — register a static route (`App.route "/about" About`).
  Put literal routes before `:param` patterns.
- `App.routeParam path toPage` — a route whose `path` carries a `:param` segment
  (`App.routeParam "/thing/:id" ThingPage`, `ThingPage : String -> Page`),
  captured as a **String** and passed to the page constructor. The captured
  value is percent-DECODED (`/u/J%C3%B6rg` gives `"Jörg"`), identically on the
  client, in the server-side first paint and on Sky.Live. Parse it (e.g.
  `String.toInt`) inside the constructor or `view` when you need a typed id;
  route an id your app rejects to `App.withNotFound`.
- `App.withRoutes routes` — resolves `location.pathname` on mount, on an
  intercepted internal-link click, and on Back/Forward, setting `model.page`.
- `App.withNotFound page` — the page shown when nothing matches. The backend's
  server-rendered first paint of such a path is sent with HTTP 404 (the full
  page, which boots the client); a path that matches a route is 200. An app
  with no `App.withRoutes` shows its view for every path, as on Sky.Live: an
  unknown path gets the page `/` serves, with 404. A missing asset (a stale
  `main.<hash>.wasm`) is a plain 404 in both cases, never a page. A
  client-side navigation to an unknown route renders the page in the browser
  and sends no request.
- `App.withOnNavigate (page -> msg)` — fired after the route is applied, so the
  app can run an effect per navigation.

Internal `<a href>` clicks are intercepted (History `pushState`, no reload);
Back/Forward (`popstate`) is honoured; an external host, `target="_blank"`, a
`download`, a `sky-external` mark, or a modified click is left to the browser.

A same-origin link to a path the server owns is a full browser navigation, not a
client route: a path no client route matches, a path under `/_sky/` or
`/_rpc/`, and a path registered with `Spa.serverRoute "GET /admin/logout"`
(for a path that is both a client route and a server route). A sign-out link,
the Sky Console and a static file then reach the server. `Nav.pushUrl` and
`Nav.replaceUrl` follow the same rule. One click runs only the handlers of the
view it was delivered to; a nested outer `onClick` carries the Msg of that
view.

The full surface (typed signatures + summaries) is `sky doc Std.App`.

## Client persistence and identity

A `web:app` client writes its whole model to `localStorage` after each
`update` and restores it on a full page load, so a reload keeps client scratch
state (a form draft, a counter, a dismissed banner). `localStorage` is shared by
every tab of the origin, and it holds ONE model: the last one any tab wrote.

**Size and quota (v0.29.9).** A saved model is at most 3,000,000 bytes of
JSON (it was 1,500,000). A larger model is not saved, and a reload starts from
the seed. The smallest per-origin `localStorage` limit measured in WebKit,
Firefox and Chromium is 5,241,856 characters, so the cap leaves at least 42% of
it for the origin's other keys. If the browser still refuses a write (another
key fills the quota, a browser with a smaller quota, private mode), the client
keeps the copy it saved before, writes one `console.warn` for the page, counts
the failure as `sky_spa_persist_write_failures_total` (`reason` = `quota` or
`other`), and does not try a model of that size or larger again until a
smaller one is saved. The update itself always runs. Keep large or
fast-changing data on the server, or name it in `App.withPersistExclude`.

**A stored model restores only for the identity it was stored under.** The
identity is the value of the session field(s), which the backend signs into the
`sky_spa` cookie and the SSR seed carries. On a full load the client compares
the identity of the stored model with the identity of the seed:

| Stored model → seed | Result |
|---|---|
| same identity, or signed out → signed out | the stored model restores over the seed |
| one identity → another identity | nothing restores, the stored copy is removed |
| signed out → signed in | nothing restores, the stored copy is removed (a basket filled before sign-in is not carried over) |
| signed in → signed out | nothing restores, the stored copy is removed |

So two tabs with two identities (a practitioner in one, a patient link in the
other) never show each other's data. Each tab's full load after the other tab
wrote boots from its own seed: the tab loses its unsaved scratch state, never its
server data. When an `update` signs out (clears the session field), the client
removes the stored copy and does not write the signed-out model for the rest of
that page's life, because that model still holds the signed-in user's other
fields. A page served without an SSR seed (a static deploy, a native shell) has
no server identity to compare, and restores the stored model as it is. An app
with no session field has one identity, and restores as before.

**Shared computers.** The stored model stays in the browser until the next
change of identity, sign-out in the page, or a full load under another
identity. A user who closes the tab without signing out leaves their last model
in `localStorage`, where the next user of that browser profile can read it with
the developer tools (the app never shows it to them). Keep sensitive data in
server state, not in client scratch fields, if the app runs on shared machines.

**Which field is the session (v0.33.0).** Name it in code:

```elm
app
    |> App.withSession "user"
```

The named field (here `user : Maybe User`) may have any type. The backend signs
it into the `sky_spa` cookie when a server branch writes it, and every RPC
reads it from the verified cookie, never from the request. A name the model
does not have fails the build. Without `App.withSession`, the session is every
model field whose declared type is `Session` or `Maybe Session`, where
`Session` is the type the compiler resolves that name to (your own or a
dependency's), and the build prints a note that names the field. The split
reads the declared type from the annotation of `update` (or `init`), so it is
never confused by another record alias with the same fields. If the split cannot
find the model's declared type and a field looks like a session, the build fails
and asks you to annotate `update` or to add `App.withSession`. A named field
that no server branch writes signs nothing, and the build warns.

Before v0.25.18 the model was stored under `sky:spa:model` with no identity
check. The client deletes that key on the first load and restores it only for an
app with no session field. The current key is `sky:spa:model:v2`.

**Sky.Live has no such store.** A Sky.Live model lives on the server, keyed by
the `sky_sid` session; the browser holds only the cookie. Two Sky.Live tabs with
the same cookie share one session by design, and nothing of the model is
written to the browser.

## Security — the untrusted client is a first-class rule

In Sky.Live `update` runs on the server → **trusted**. In Sky.Spa `update` runs
on the user's machine → **untrusted**. Therefore, unavoidably:

- The backend **re-validates and re-authorizes every request** and **re-reads
  authoritative data** (price, role, ownership, ids) from its own store. It may
  **never** trust a client-sent field for anything security-relevant.
- `getJson` / `postJson` are **transport, not trust** — they carry no ambient
  authority. Auth is an explicit header/cookie the author adds and the backend
  verifies with `Std.Auth` on every call; there is no session a client can spoof,
  because the backend is stateless.
- A hand-written Sky.Spa client that calls a stateless JSON API with a
  Bearer token and no cookie session needs no CSRF token: use `Server.api`
  routes (CSRF-exempt for the method they name). Security rests on
  re-validation.
- An endpoint that authenticates with a session COOKIE (the auto-split's
  signed `sky_spa`) is a `Server.rpc` route. The browser attaches the cookie
  by itself, so the route refuses any request that is not a same-origin
  `application/json` POST before the handler runs (403). The auto-split
  registers every `/_rpc/<Msg>` and `/_rpc/__spaSignOut` this way. See
  [the auto-split security notes](auto-split.md#21-rpc-and-push-security).
- Sign-out ends the signed session on the server, not only in the browser.
  The `sky_spa` token carries a session id; sign-out (and any change of the
  signed identity) records that id as ended in the session store, so a copy of
  the cookie taken before sign-out is refused afterwards. Give the replicas a
  shared store (`[live] store` / `SKY_LIVE_STORE` = `postgres` or `redis`). See
  [Sign-out ends the signed session](auto-split.md#25-sign-out-ends-the-signed-session-v0270).
- Server-only data lives in session state (`App.withSessionState`,
  [session-state.md](session-state.md)), never in the model: the build refuses
  the state type in the model, a `Msg` or a topic (`[E2020]`) and refuses a
  `Secret` or a crypto key in a server-rendered model.
- A model field only server code fills is a signed value: the server tags
  each value it sends and refuses a forged one (400) or a replaced one (409).
  An RPC that changes such a value runs its effect at most once for its
  request id, on every replica that shares the session store, and every
  input the check reads is bounded. See
  [signed values](auto-split.md#30-signed-values-the-server-checks-what-it-sent-you-v0330).
- `GET /_sky/sub?topic=…` streams a topic only when the app's own
  `subscriptions`, run on the visitor's verified session model, names it.
  Every other topic gets 403.
- Sky's typed secrets (`Auth.signToken` takes `String`, never `any`) and the
  production gate carry over unchanged.

### Errors the server sends to the client (v0.33.0)

An `Error` that a server branch sends to the client (a `Result Error a` in a
Msg, an `Error` field the branch writes, an `Error` inside a record the
branch answers with), an `Error` anywhere in the first-paint model the page
HTML carries (a `lastError : Maybe Error` field that `init` sets), and the
text of a guard refusal go through `Error.redactForClient`. In production (`ENV` set, and not `dev`,
`development` or `local`):

| Kind | What the client gets |
|---|---|
| `Io`, `Network`, `Ffi`, `Decode`, `Timeout`, `Unavailable`, `Unexpected` | the message `internal error (ref 3f9a01c27b4e)`; the details keep only a domain failure and an HTTP status |
| `NotFound`, `PermissionDenied`, `InvalidInput`, `Conflict` | the message the app wrote; the details lose the text of `FfiPanic`, `TypeMismatch` and `JsonDecode` |

The kind, the domain failure (domain, code, retryable flag, retry delay, the
attributes) and an HTTP status are always kept, so a `case` on the kind,
`Error.isRetryable` and `Error.retryAfter` give the same answer on the client.
For each redacted error the server writes one ERROR log line with the same
reference and the full text, so an operator can find it.

Development keeps the full text. To send the full text from a production
server, for example while you debug, add `App.withRpcErrorDetail`. It is code
only: no environment variable turns it on. Write a message for the user with
one of the four user-facing kinds (`Error.Error Error.PermissionDenied
{ message = "Only an admin can do this", details = Nothing }`).

The page the server renders shows what the view shows: an error the view
writes into the page is not redacted. A request body that does not decode is
answered 400 with the decoder's message, which describes the request the
client sent.

### Content-Security-Policy

A Sky.Spa page runs under `script-src 'self' 'wasm-unsafe-eval'` with no
hashes and no `'unsafe-inline'`. The build writes the wasm loader as a file,
`dist/spa-boot.<hash>.js`, next to `wasm_exec.js` and `main.<hash>.wasm`, and
precompresses it (`.gz`, and `.br` when `brotli` is installed) with them. Both
`dist/index.html` and the SSR first-paint page load it the same way:

```html
<script src="/wasm_exec.js"></script>
<script src="/spa-boot.<hash>.js" data-wasm="/main.<hash>.wasm"></script>
```

The loader reads the wasm URL from its own `data-wasm` attribute, so the file
is the same for every build and its name changes only when the loader
changes. The `#sky-model` seed stays a `<script type="application/json">`
block, which a browser never executes. The backend serves
`/spa-boot.<hash>.js` itself, from memory, so the SSR page boots whether or not
the backend can reach `dist/`. It sends brotli to a client that accepts `br`
(about 16 kB for the 59 kB script, built into the runtime) and gzip to one that
accepts only gzip, with `Vary: Accept-Encoding`. A static host (nginx, Caddy, a CDN) that serves
the `dist/index.html` shell can serve the dist copy: the bytes are the same.
`'wasm-unsafe-eval'` is required because it allows
`WebAssembly.instantiateStreaming`. It does not allow JS `eval`. Set
`SKY_CSP=strict` to make the backend send the policy itself. See
[the Sky.Live architecture notes](../skylive/architecture.md#content-security-policy).

### Deploying behind a proxy

A common layout runs the backend binary from its own directory and puts a
proxy (Caddy, nginx) in front of it. The proxy serves the wasm from the
frontend `dist/` and forwards every other path to the backend. This is the
contract for each asset the SSR page and `dist/index.html` name:

| Path | Who serves it |
|---|---|
| `/`, every app route, `/_rpc/*`, `/_sky/sub` | The backend. These must reach it. |
| `/spa-boot.<hash>.js` (the wasm loader) | The backend, from memory (brotli or gzip). A static host may also serve the dist copy. |
| `/_sky/console/…`, `/_sky/console-shell.<hash>.js` | The backend, from memory (the Sky Console). |
| `/main.<hash>.wasm`, `/wasm_exec.js` | A `dist/` file. The backend serves it from `../frontend/dist` when that directory is reachable from its working directory. Otherwise the static host must serve both. The SSR page names the wasm from a value `sky build` writes into the backend, so the backend does not need the dist to name it. |
| `/index.html` (the static shell) | A `dist/` file, as above. The SSR page at `/` does not need it. |
| `/<static prefix>/…` (the app's declared static dir, e.g. `/static/logo.png`) | The backend. It serves its own copy of the dir (runtime uploads land there) and falls back to `dist/<static prefix>/` for a committed file it does not have. |

A Sky.Spa app must be served at the root of its origin. The SSR page and
`dist/index.html` use root-absolute URLs, so a sub-path mount is not supported.
(A Sky.Live app can run under a sub-path with `SKY_LIVE_BASE_PATH` behind a
proxy that strips the prefix.)

The SSR page inlines its base CSS. The backend emits no other script, style
sheet or font. The wasm pair stays a dist file because an app can host the
wasm on a CDN, and `wasm_exec.js` must match the Go toolchain that built that
wasm.

A Caddy example for a backend on port 8951 whose dist is at
`/srv/app/frontend/dist`:

```caddy
example.com {
    @wasm path *.wasm /wasm_exec.js
    handle @wasm {
        root * /srv/app/frontend/dist
        file_server {
            precompressed br gzip
        }
    }
    handle {
        reverse_proxy 127.0.0.1:8951
    }
}
```

A request for a Sky-owned asset name that the backend cannot serve (a stale
`/spa-boot.<hash>.js`, a `/_sky/*.js` from an older build, or the wasm pair
when `dist/` is not reachable) is a `404`. It is never the HTML of an app page,
so a stale page fails loudly in the browser console instead of running HTML as
script. A root route parameter (`App.route "/:slug"`) no longer captures the
wasm pair either: those names go to the dist file server first.

v0.25.19 did not serve the loader from the backend. Behind the layout above
the backend answered `/spa-boot.<hash>.js` with HTML, the browser refused to
run it, and the page never became interactive. On v0.25.19, add
`/spa-boot.*.js` to the paths the proxy serves from `dist/`, or upgrade.

## Native device capabilities

`Std.Native` capabilities are client effects: the auto-split keeps them in the
wasm client, and on a native shell they reach the device through the shell's
bridge. The secure store (`Native.secureSet` / `secureGet` / `secureRemove`)
and the biometric prompt (`Native.authenticate`) have no web API, so in a plain
browser they are `Err Unavailable`, never a `localStorage` fallback. The camera
code scanner (`Native.scanCode`) is the same: the native shells have one, a
browser does not (scan there with a widget island).
`Secret.fromString` and `Secret.reveal` are pure and run in the client, so a
client branch can use a secret it read from the device; `Secret.fromEnv` reads
the server's environment and stays on the server. A `Secret` has no codec and
never crosses the wire. Purpose strings, entitlements and `sky package
--release`: [`docs/skyapp/native.md`](../skyapp/native.md).

### Inserting text at the caret

An editor's "Insert" menu (a heading marker, a link, a `{{first_name}}`
placeholder) needs the text at the caret, not at the end. The app writes no
JavaScript: `Native.insertAtCursor elementId text` does it in the client.

```elm
-- doc-example: skip  (fragment — the rest of the app is elided)
update msg model =
    case msg of
        InsertName ->
            ( model, Cmd.perform (Native.insertAtCursor "body" "{{first_name}}") Inserted )

        Inserted (Ok body) ->
            ( { model | body = body }, Cmd.none )

        Inserted (Err _) ->
            ( model, Cmd.none )

        BodyChanged body ->
            ( { model | body = body }, Cmd.none )

view model =
    Input.multiline [ Ui.htmlAttribute "id" "body" ]
        { onChange = BodyChanged, text = model.body, placeholder = Nothing
        , label = Input.labelHidden "Body", spellcheck = True }
```

The Task inserts at the control's selection (a selected range is replaced),
puts the caret after the text, focuses the control and yields its new whole
value. The person pressed a menu button, so the control is not focused when the
Task runs: the client records the last selection the person made in each text
control, by its `id`, and uses it. A caret move the person did not make (a
re-render that writes the control's value while it is blurred) is not
recorded, and a re-render whose value is the same as the control's is not
written at all, so storing the yielded value does not move the caret. `Err
NotFound` for an unknown id, `Err InvalidInput` for an element that is not a
textarea or a text-like input (text, search, url, tel, password). On Sky.Live
the `update` runs on the server, so there it is `Err Unavailable`, like every
`Std.Native` capability.

To act on the selected text (a "Link" or "Bold" button) or to move the caret,
`Native.selection elementId` yields `{ start, end, text }` and
`Native.setSelection elementId start end` selects a range and focuses the
control. Positions are characters, the unit of `String.slice`. Both follow the
same rules: the remembered selection of a blurred control, `Err NotFound` /
`Err InvalidInput`, and `Err Unavailable` off a Sky.Spa client.

## Honest limits

These are real, current scope boundaries — not roadmap optimism:

- **Bundle weight → desktop/mobile-embed only.** A real Sky.Spa app compiles to a
  standard Go→wasm bundle of **~9.5 MB raw / ~2.5 MB gzip**
  (`examples/60-spa-todos`, measured). That is fine for a one-time
  desktop/mobile-embed download; it is **too heavy for production web** (Elm's
  equivalent ≈30 KB). The size is inherent to real Sky dispatch being
  reflection-native (`sky_call` / `reflect.MakeFunc`), which keeps most of the
  runtime reachable.
- **Wasm memory.** The client's linear memory never shrinks, so its size
  after start is what a browser sees. Measured after hydration (v0.35.5,
  `scripts/spa-memory-e2e.sh`, Chromium and WebKit): a counter 7.5 MB, a
  generated client with a 2,500-arm `update` 25.5 MB, a generated client with
  a 401-field model 12 MB, and 20 MB after it signs in with that model; a
  large production web:app 46 MB on its sign-in page and 53 MB signed in
  (its whole browser heap snapshot 123 and 133 MB). Before v0.35.5 a closure
  over a record kept the whole record alive, so each record codec kept every
  intermediate builder: that app grew to 114 MB at sign-in. Most of it is the module's static data (code tables), not the heap:
  a few MB are live after start. Before v0.35.4 a long `update` was one Go
  function whose stack-map table grew with the square of its size (350 MB for
  that large app); the compiler now bounds each function's size
  ([doc 07](../rust-rewrite/07-lowering-and-ir.md)).
- **Web / TinyGo / Sky→JS = v2.** The named lever to shrink the bundle (TinyGo)
  cannot compile `reflect.MakeFunc`, so production web needs *either* a
  reflection-free core rewrite *or* a Sky→JS backend. Both are **v2 bets**, not
  done. See [design.md §0/§9](design.md).
- **Browser coverage.** The TEA loop, the client renderer and the round trip
  run headlessly (Node and a DOM shim, `examples/60`'s `run_roundtrip.sh`) and
  in Chromium and WebKit in the release gate's browser e2e scripts
  (`scripts/spa-*-e2e.sh`). Other browsers are not tested.
- **The auto-split is built.** `sky build` on a `Spa.app` entry or a `web:app`
  target derives the client/server partition ([auto-split.md](auto-split.md)).
  What it cannot carry is a build error, and `sky check` reports the same
  error.
- **Client effect surface is bounded.** Client effects run through a
  single-threaded wasm interpreter: `Cmd.perform` (sync kernels like
  `Time.now` / `Random` inline; async `Http` via `fetch`), `Sub.every` timers,
  `Sub.subscribeTopic` (an `EventSource` on the backend's push endpoint),
  `Sub.onFragment` (the client reads `location.hash` at load and on every
  `hashchange`), `Sub.onQuery` (the client reads `location.search` at load
  and after every navigation and Back / Forward), `Sub.onBreakpoint` (the
  client reads `innerWidth` at load and on `resize`, and dispatches only when
  the breakpoint changes; no request to the server), `Sub.viewport` (the
  client reads `innerWidth` at load and 150 ms after the last `resize`, and
  dispatches only a changed width; no request to the server), `Std.Nav` (`pushUrl` / `replaceUrl` / `clearFragment`: the
  History API, then the route like a link click; a server branch's navigation
  is returned with its answer and runs after it renders; `scrollToTop` /
  `scrollIntoView` / `scrollIntoViewIfNeeded` run after the corresponding DOM
  commit, with a server branch's scroll returned alongside its answer) and
  `Sky.Core.WebSocket` (the browser WebSocket API, above).
  `Cmd.publish` is a documented client no-op (no peer/session bus in a single
  tab); `Http.Stream` subscriptions are not wired on the client.

## See also

- [design.md](design.md) — thesis, the two grill findings (bundle wall + thesis
  computability), the staged plan, and the measured evidence.
- [auto-split.md](auto-split.md) — the v2 compiler-derived split (`Task`-body
  tracing + the effects-via-`Cmd` dialect).
- [session-state.md](session-state.md) — server-only data for each session
  (`Std.Session`).
- [`examples/60-spa-todos`](../../examples/60-spa-todos) — the worked full-stack
  example.
- `sky doc Std.App` — the live front-door API (the low-level transport is
  `sky doc Std.Spa`).
