# Sky.Live overview

> **Status**: the Rust compiler (`rust/`, `cargo build --release -p sky`)
> is the Sky compiler (the earlier compilers were removed in v0.29.0).
> Verified by the example sweep + compiler test
> suite (`cargo test` + xtask gates). See
> [`../history/compiler/journey.md`](../history/compiler/journey.md) for the changelog.


**Server-driven UI with the TEA architecture** (`init` / `update` / `view` / `subscriptions`). You write the app once with **`Std.App`** and build it for the `web` target (the default) — **Sky.Live is the runtime that target delivers**: all state, logic, and rendering live on the server, and the browser runs no client-side framework, just minimal JavaScript for DOM patching and SSE reconnection. You never import `Std.Live` yourself; `Std.App` composes it.

```elm
module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.String as String
import Sky.Core.Error exposing (Error)
import Sky.Core.Task exposing (Task)
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Html as Html exposing (Html)
import Std.Html.Events as Event


type Msg
    = Increment
    | Decrement


type alias Model =
    { count : Int }


type Page
    = HomePage


init : () -> ( Model, Cmd Msg )
init _ =
    ( { count = 0 }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Increment ->
            ( { model | count = model.count + 1 }, Cmd.none )

        Decrement ->
            ( { model | count = model.count - 1 }, Cmd.none )


view : Model -> Html Msg
view model =
    Html.div []
        [ Html.button [ Event.onClick Increment ] [ Html.text "+" ]
        , Html.span [] [ Html.text (String.fromInt model.count) ]
        , Html.button [ Event.onClick Decrement ] [ Html.text "-" ]
        ]


subscriptions : Model -> Sub Msg
subscriptions _ =
    Sub.none


appDef =
    App.web
        { init = init, update = update, view = view, subscriptions = subscriptions }
        |> App.withRoutes [ App.route "/" HomePage ]
        |> App.withNotFound HomePage


main : Task Error ()
main =
    App.run appDef
```

Build it with `sky run` / `sky build` (bare = the `web` target). `App.web` takes a
raw `Std.Html` view; for the cross-platform `Std.Ui` `Element` view — the pinned
default, which also renders on `terminal` and `desktop` targets — use `App.app`
instead (same builders). `App.withNotFound` is compile-mandatory for `web`. To
pin a non-web target for a bare `sky build`, set `[app] target = "…"` in
`sky.toml`, or pass `--target family[:variant]` on the command line.

## How it works

1. **Initial page load:** Server renders `view model` as complete HTML. The browser receives a full static page, not a JS bundle.
2. **Event subscription:** Browser opens a Server-Sent Events (SSE) stream to receive updates.
3. **User interaction:** Click / input / submit triggers a minimal fetch to `/_sky/event` with a message payload.
4. **Server update:** `update msg model` runs on the server. The result is `(newModel, cmd)`.
5. **Diff:** Server diffs `view oldModel` against `view newModel` producing a VNode patch.
6. **Patch:** Patch is sent over SSE. Client-side Sky.js applies it to the DOM (< 2 KB gzipped).
7. **Command dispatch:** If `cmd` included `Cmd.perform task msgWrapper`, the task runs in a goroutine and its result is dispatched as a new `Msg` through the same loop.

See [architecture.md](architecture.md) for the detailed flow and session management.

## Advantages vs traditional SPAs

- **No client-side state.** No Redux, no React hooks, no "where does this state live" debate.
- **No JSON API layer.** You write Sky types once, not duplicated client + server contracts.
- **No bundler.** No Vite, no webpack, no npm audit alerts.
- **No fetch boilerplate.** Events are just messages.
- **Single binary deploy.** `sky build` produces one executable.

## When not to use Sky.Live

- **Offline-first apps.** Sky.Live requires a live server connection.
- **Heavy client-side computation.** The server is authoritative for all state; round-trips add latency for purely-local work (canvas animation, drag interactions).
- **Public-facing static content.** A plain `Sky.Http.Server` serving pre-rendered HTML is lighter if no interactivity is needed.

## Patterns

- Auth-gated pages: check `session` in `update` or in the route handler.
- Async work: `Cmd.perform (Http.get url) GotResponse` dispatches a task, the result comes back as `GotResponse (Result Error Response)`.
- Scheduled updates: `Sub.every 1000 Tick` emits `Tick` every second.
- The URL fragment: `Sub.onFragment FragmentChanged` sends the text after `#` when the page loads with one and on every change of it (a `#section` link, Back). The browser never sends the fragment to the server, so the client reports it; `init` cannot see it.
- The URL query: `Sub.onQuery QueryChanged` sends the query string as a `Dict String String`. The server reads it from every page request (the first load, a `sky-nav` link, `Nav.pushUrl` / `Nav.replaceUrl`, Back and Forward) and runs `update` before it renders, so the page already shows it. It is sent at load when the query is not empty and on every change after that. The query is user input: check each value.
- The viewport width as a breakpoint: `Sub.onBreakpoint [ 600, 900 ] LayoutChanged` sends the largest listed width the viewport is at least (0 below all of them), so a view can switch between a table and cards. The page hands the client the widths; the client reports its width at load and only when a resize crosses one of them (one request to the server per crossing, never one per pixel). The server computes the breakpoint again from the reported width and dispatches only a changed one. Keep a default in the model for the first paint.
- The viewport width in CSS pixels: `Sub.viewport WidthChanged` sends the width at load and again after a resize settles (150 ms with no resize event), never the same width twice. Each settled resize is one request to the server, so use `Sub.onBreakpoint` when the view only switches at a few fixed widths. The same listener and report serve both; when one report changes both, the breakpoint Msg runs first. The server clamps the reported width to 0 .. 100000.
- Multi-page: `routes` maps URL paths to route messages; `update` responds to navigation.
- Navigating from `update`: `Nav.pushUrl "/orders/7"` / `Nav.replaceUrl "/"` (`Std.Nav`) move the address bar without a page reload. The server sends the tab whose action caused the update a `nav` frame; the client fetches the page like a `sky-nav` link, so the route and `onNavigate` run once and the session's other tabs mirror the page. A fragment-only change (`Nav.pushUrl "#top"`, `Nav.clearFragment`) moves no page and reaches `Sub.onFragment`. A URL off the site is refused (`NavRejectedUrl` in the log). See [`docs/stdlib.md`](../stdlib.md#stdnav--move-the-address-bar-from-update-v0270).
- **Real-time multi-session updates**: `Cmd.publish topic payload` broadcasts to every session subscribed via `Sub.subscribeTopic topic toMsg`. Chatrooms, collaborative editors, live dashboards — push delivery without polling. See [`pubsub.md`](pubsub.md) for the tutorial and [`examples/27-multi-session-chat`](../../examples/27-multi-session-chat/) for the worked example.

See [`examples/09-live-counter`](../../examples/09-live-counter/), [`examples/12-skyvote`](../../examples/12-skyvote/), [`examples/16-skychess`](../../examples/16-skychess/) for worked examples.

## Session stores

Sky.Live supports multiple backends for session state:

| Store | Configured via | Use case |
|-------|----------------|----------|
| `memory` | default | Single-instance dev / testing |
| `sqlite` | `[live] store = "sqlite", storePath = "./data.db"` | Single-instance prod |
| `redis` | `[live] store = "redis", storePath = "redis://..."` | Multi-instance deployments |
| `postgres` | `[live] store = "postgres", storePath = "postgres://..."` | Shared SQL backend |

Configure in `sky.toml`:

```toml
[live]
port = 8000
store = "sqlite"
storePath = "./data.db"
ttl = 1800
```

## Production resilience (v0.19.4+)

Sky.Live is built to **fail loud or self-heal, never silently degrade**. These
behaviors are automatic — no app-code changes.

- **Explicit stores fail loud.** With `store = "postgres"` (or `sqlite`/`redis`)
  in production (`ENV` set), if the store can't be reached at boot the app
  retries briefly (to ride out a database-not-ready race), then **refuses to
  start** — instead of silently falling back to an in-memory store that loses
  every session on restart. In dev it falls back to memory with a loud warning.
  Set `SKY_LIVE_STORE=memory` to opt in to in-memory sessions deliberately.
- **`/_sky/readyz` reflects the store + DB.** Returns `503` when the session store
  or the app database is unreachable (not `200` while broken), so an orchestrator
  stops routing to a broken replica.
- **Self-healing DB handle.** A transient database blip at boot no longer freezes
  `db = Task.run (Db.connect ())` to an error for the process lifetime — the pool
  reconnects on the next query.
- **Self-healing view desync.** After a deploy changes your `view` (or an SSE
  frame is dropped under backpressure), the client automatically re-syncs to the
  current server view instead of stranding with a "reconnecting" banner. A
  crashing handler surfaces a structured error + user notification, not a silent
  dead button.
- **Sliding session cookie.** Re-issued on each page load so an actively-used
  session isn't logged out at the original fixed cookie window. It is
  `__Host-sky_sid` when the cookie is Secure (HTTPS, a TLS proxy, or `ENV` set
  to a non-dev value) and `sky_sid` over plain HTTP; both names are read.
- **Durable `any`-field sessions.** A concrete value stored in an `any`-typed
  Model field round-trips across a restart (whole-binary gob registration), so
  the session isn't silently dropped to memory + lost.
- **`SKY_LIVE_VIEW_DETERMINISM_CHECK=1`** (dev only, off by default) — renders
  `view(model)` twice and warns if the trees differ, catching a non-deterministic
  view (`Time.now` / `Random` inside `view`, or iterating a raw Go map instead of
  `Dict.toList`) that would drift handler IDs. Opt-in because the second render
  doubles the side effects of an impure view.

See `docs/skylive/production-resilience.md` for the full engineering detail.

## Session lifecycle — when `init` runs

Sky.Live's mental model is **"the browser tab re-attaches to a long-running
server-side session"** — not the SPA model where reload = fresh boot. This is
the question most often asked by users coming from Elm or React.

| Event | Does `init` run? | What the user sees |
|-------|------------------|--------------------|
| First request from a browser with no session cookie | ✅ yes | Fresh Model, first render |
| Browser reload while session is alive (session cookie present, TTL not expired, store entry intact) | ❌ no | Existing Model restored from session store, view re-renders |
| Reload after TTL expiry (`Live.withTtl`, default `30m`; `SKY_LIVE_TTL` may only shorten it) | ✅ yes | Fresh Model |
| Reload after the session store evicted the row (e.g. server restart with `memory` store, manual DB wipe) | ✅ yes | Fresh Model |
| User opens the same URL in a second browser / incognito window | ✅ yes (for the new session) | Each browser gets its own Model |
| Sky-nav link click (`<a sky-nav>`) | ❌ no | Same Model, new page routed via `update` |

### "But I want a fresh state on reload"

The usual cause is *"my other tab made a change and this tab missed the
broadcast"* — the right fix is `Cmd.publish` / `Sub.subscribeTopic` so every
session is told about cross-tenant state changes immediately, no reload
required. See [pubsub.md](pubsub.md).

If you genuinely want fresh state on reload (e.g. demo reset, e2e test
bootstrap):

```elm
-- End the session. Its tabs reload into a fresh session.
update msg model =
    case msg of
        StartOver ->
            ( model, Cmd.perform (Live.endSession ()) (\_ -> Ignore) )
```

`Live.endSession` deletes the session's server state, its durable snapshot and
its user binding, and its open tabs reload. The old session cookie is never used
again: the reload mints a fresh session, and `init` runs. Use the same call for
sign-out.

## Session ids change at sign-in

The session id changes every time the signed-in user of a session changes: the
first `Live.bindSessionUser` (or a sliding-auth auto-bind) and every account
switch move the session to a new, random id. The Model, the open tabs and the
durable snapshot move with it. This stops **session fixation**: an attacker who
planted a session id in a victim's browser (an id from their own visit, set
through a sibling subdomain, plain HTTP or XSS) is left holding a dead id when
the victim signs in.

What the browser sees:

- The tab that signed in gets the new session cookie at once: on its SSE
  connection (a one-time ticket that the client exchanges at `/_sky/rotate`), or
  on its next event POST, SSE reconnect or `sky-nav` fetch.
- The other tabs of the same browser keep working. Their SSE connection closes
  and reconnects; for a moment (until the signing-in tab has stored the new
  cookie) their requests are answered `session-rotating` and retried, never
  reloaded.
- The old id never acts on the session again. For 60 seconds it is answered
  `session-rotating` (retry); after that it is a lost session, and a page load
  with it gets a fresh session.
- A presented session id that is not 32 lowercase hex characters (an id this
  runtime never minted) is replaced with a fresh one.

**Do not key your own data by the session cookie.** Its value changes at every
sign-in. Use the stable per-session key instead: `sessionKey` in `init`'s request
seed, or `Cmd.perform (Live.sessionKey ()) GotKey` anywhere in the session. It is
the same for the whole life of the server-side session, across every rotation.
It is stored with the session, so a shared store (sqlite / postgres / redis) keeps
it across restarts; a memory-store restart that restores the Model from a durable
snapshot starts a new session with a new key.

With several replicas, the record of a retired id lives in the shared session
store (sqlite / postgres / redis), so every replica refuses the old id.

The same app built for `--target web:app` (the Sky.Spa auto-split) has no
server-side session; its `sky_sid` is a signed token. It gets the same guarantee
from the same store: the token carries a session id, a change of signed identity
mints a new id and ends the old one, and sign-out ends the current one, so a copy
of the cookie from before sign-out is refused. See
[Sign-out ends the signed session](../skyspa/auto-split.md#25-sign-out-ends-the-signed-session-v0270).

### Why Sky.Live keeps Model across reload

Server-driven UIs hold real state — open sockets, accumulators, decoded
documents, in-flight requests. Throwing it away on every reload would be a
worse UX than the page just keeping working through a flaky connection.
That's why the SSE banner + retry queue exist: the durable Model is the
whole point.

## The document language — `<html lang>` and `dir`

`App.withDocument` (`Live.withDocument` for an app that uses `Std.Live`
directly) sets the attributes of the root `<html>` element from the model
(`Std.Html.Document`: `lang`, `dir`, `class`, `data`, `translate`). The first
page writes them in its `<html>` start tag. After each update the runtime
computes the set once and compares it with the set of the render before. When
it changed, the frame of that update carries a `doc` operation with the whole
new set, and the client sets it on `document.documentElement` with no page
reload. When it did not change, the frame carries nothing for it. A frame that
carries the whole view (a full body, a resync, a navigation to another tab)
also carries the whole set, so a tab that missed a frame converges. The client
only changes the attributes it set, so runtime markers stay. An app with no
`withDocument` gets the page exactly as before (a bare `<html>`).

## The base CSS reset and your own stylesheets

Every Sky.Live, Sky.Spa and desktop page starts with a small CSS reset. It
zeroes the browser's default margins on headings, paragraphs and lists, makes
headings inherit their size, removes button chrome and link underlines, sets
`box-sizing: border-box`, and sets a system font stack and `line-height: 1.4`
on `<html>`.

The visual reset is in a cascade layer named `sky-reset`, and it is the first
stylesheet in `<head>`. The first layer the browser sees has the lowest
priority, so your own CSS always wins over it. This holds for an unlayered
sheet and for your own layers, from `App.withHead`, a `<link>` or a style node
in the view, at any specificity. A design system that styles plain `h2`,
`p` or `button` needs no extra selectors.

The default font is on `<html>`, not `<body>`. A design that sets its
typography on `html` reaches the whole page by inheritance.

To place the reset in your own layer order, name it in your first layer
statement:

```css
@layer sky-reset, theme, base, components, utilities;
```

A few rules stay outside the layer because the runtime needs them: the flex
column on `<body>`, the `#sky-root` / `#app` mount that makes
`Ui.height Ui.fill` work, and the Sky.Spa loading overlay. `Std.Ui` elements
carry inline styles, so the reset never changes how they look.

## Connection status banner

Sky.Live's runtime injects a bottom-pinned banner the user's `view` doesn't have to manage. Three states:

| State | Trigger | Default chrome |
|-------|---------|----------------|
| `connected` | normal operation | `display:none` |
| `reconnecting` | SSE drops, POST `/_sky/event` fails, or proxy wedge detected | amber `Reconnecting…` (after 500 ms grace) |
| `offline` | `SKY_LIVE_RETRY_MAX_ATTEMPTS` consecutive retry failures | red `Connection lost — refresh to retry` |

After reaching `offline` the runtime keeps retrying SSE in the background at the max delay so a healed network recovers without a forced refresh. POST failures during the outage land in a FIFO queue (capped at `SKY_LIVE_QUEUE_MAX`) and replay automatically on reconnect.

### Reverse-proxy wedge protection

Some edges (Cloudflare without the right page rule, fly.io, custom Nginx) can rewrite an upstream 502 into a 200 OK with a non-SSE body, leaving `EventSource` to fire `open` and silently never deliver a frame. The user-visible symptom was the page pinned at `Reconnecting…` even after the server itself had recovered. The runtime defends against this on three layers:

1. **Server-side hygiene.** Every `/_sky/sse` response sets `X-Accel-Buffering: no`, sends a 2 KB padding line so proxy buffers flush, then immediately sends `event: hello\ndata: {"v":1,"sid":...}\n\n`. A heartbeat fires every 15 s. Every `/_sky/event` POST response carries `X-Sky-Live: 1`.
2. **Client SSE.** `connected` only flips on the `hello` event, never on raw `EventSource.open`. A 5 s watchdog tears down + reopens the stream if no hello arrives within `SKY_LIVE_HELLO_TIMEOUT_MS` (8 s default) or no heartbeat within `SKY_LIVE_HEARTBEAT_TTL_MS` (35 s default ≈ 2× heartbeat).
3. **Client POST.** A 200 OK without `X-Sky-Live: 1` is treated as a wedged proxy response — never applied as a patch, always rerouted through the retry path.

### SSE frame buffer + drop visibility

Each session has a buffered `chan string` between its SSE producers (`dispatchBatched`, `runPerformBody`, the `Time.every` tick goroutine) and the SSE consumer (the `handleSSE` for-select loop). Default capacity is **16 frames**. Under heavy load (rapid keystrokes + tight `Time.every` + parallel `Cmd.perform` completions), the buffer can fill; the producer's `select { default: }` arm drops the frame to keep the dispatcher unblocked.

Two knobs:

- **`SKY_LIVE_SSE_BUFFER`** (default `16`, clamped to `[1, 1024]`) — raise the capacity for apps that burst-render (e.g. screen-share, collaborative cursors, high-frequency dashboards). Lower it to `1` in tests that want to deterministically trigger drops.
- **`sky_live_sse_drops_total{session=<sid>}`** — Prometheus counter exported at `/_sky/metrics`. Increments once per dropped frame, labelled by session id so operators can pinpoint hot loops. Per-session cardinality is bounded by the telemetry store's 10k label-combination cap; deployments expecting many more unique sessions should rely on the unlabelled total (sum across the label).

The drop is a correctness loss in transit (the client misses that specific frame), but the next view-changing dispatch supersedes it, so the user's eventual state is consistent. Watching `rate(sky_live_sse_drops_total[5m])` is the production signal that the buffer needs raising.

### Localising the banner

Banner-string localisation is a **low-level mechanism of the underlying
`Std.Live` runtime** that `Std.App` composes for the `web`/`desktop` targets —
there is no `Std.App`-level builder for it yet, so you drop to the `Std.Live`
front door via its `withStatus` builder when you need it:

```elm
-- Low-level Std.Live mechanism (Std.App composes this runtime).
main =
    Live.app
        (Live.config
            { init = init, update = update, view = view, subscriptions = subscriptions
            , routes = [ Live.route "/" HomePage ], notFound = HomePage
            }
            |> Live.withStatus
                { reconnecting = "Reconnexion…"
                , offline = "Connexion perdue — actualisez la page"
                }
        )
```

Either field is optional — partial overrides fall back to the English defaults. Strings are JSON-encoded into the JS template (newlines, quotes, non-ASCII, emoji round-trip safely) and rendered via DOM `textContent`, never `innerHTML`, so user-supplied content can't break out of the banner context.

## Input preservation across re-renders

Sky.Live's input-authority protocol (full spec: `input-authority-protocol.md`) keeps the user's typing safe from server-driven re-renders. Three failure modes that previously slipped through the contract have been closed:

1. **Empty patches stay on the JSON ack path.** When the server-side diff aligns away every patch (the model advanced but the client already has the typed value — the steady-state outcome of typing in a controlled field), the response is an empty JSON envelope with seq + ackInputs metadata, never a full HTML body. Before this fix, empty patches triggered the HTML fallback, which `innerHTML`-replaced the entire `sky-root` and recreated every input — blanking uncontrolled fields like password.

2. **Full-body swaps preserve every uncontrolled input.** When a full HTML replacement is genuinely needed (legitimately structural diff, navigation, first interaction), the runtime now walks every `<input>` / `<textarea>` / `<select>` in the live container and splices any whose server-rendered placeholder is uncontrolled (no `value` / `checked` / `selected` attr) across the swap. The previously-special focused-input preservation is unified into the same loop. Result: an unfocused password field survives across SSE-pushed full-body re-renders. Controlled fields still let the server win — the existing authority discipline is preserved.

3. **Open `<select>` defence.** Native dropdowns close on any DOM mutation in their subtree or in an ancestor that re-mounts them. While `document.activeElement` is a `<select>` whose picker may be open, both the per-element patch handler (`__skyApplyPatches`) and the SSE full-body handler HOLD what would touch the SELECT, an element that contains it, or one it contains. Held patches are never dropped: the server has already diffed past them, so a skipped patch would leave that region stale until a reload. Later patches for the same region queue behind them, and they all apply, in order, when the select closes: on its pick (`input` / `change`) or when focus leaves it. A select is not defended against its own pick, because `input` and `change` fire after the picker closes, so the render a pick causes applies at once even when the browser keeps focus on the select (phones do). A press, a key or a new focus on the select arms the defence again. Each hold logs one `[sky.live] patches deferred while a <select> is open` warning. The Sky.Webview shim and the Sky.Spa client (`spa_select_defer.go`, which keeps the held region's old subtree in the tree it diffs against) follow the same rule. Active user paths (sky-nav clicks, popstate, POST text fallback) are deliberately NOT defended: holding them would freeze navigation.

These rules play together. **For password / secret fields specifically**: don't round-trip the value through `Model`. The form-submit pattern — `onSubmit DoSignIn` with a typed-record `args : LoginForm` — is canonical. The server never sees the secret in `Model` (so it never enters the session store) AND, with the preservation rules above, never accidentally blanks it on a server-driven re-render.

### Env-var namespace prefix

Sky.Live reads its config from env vars under the `SKY_` prefix by default — `SKY_LIVE_PORT`, `SKY_LIVE_STORE`, `SKY_LIVE_TTL` (which may only shorten the session), etc. Two Sky binaries running on the same host share that namespace, which is fine for most setups but causes collision when each binary needs a different port/store/TTL.

Switch the binary's namespace via `sky.toml`:

```toml
[env]
prefix = "FENCE"
```

The runtime then reads `FENCE_LIVE_PORT`, `FENCE_LIVE_STORE`, `FENCE_AUTH_TOKEN_TTL`, etc. The `.env` file and shell env you supply use the prefixed names too. The prefix is trimmed of any trailing `_` so `prefix = "FENCE"` and `prefix = "FENCE_"` are equivalent.

What's affected:
- All Sky-internal namespaces: `LIVE_*`, `AUTH_*`, `LOG_*`, `DB_*`, `ENV`, `STATIC_DIR`.
- The corresponding sky.toml-derived defaults (`SetSkyDefault` calls in the generated `init()`).

What's NOT affected:
- User-supplied env-var names passed to `System.getenv` / `System.getenvOr` etc. — those read raw.
- Standard non-Sky fallbacks: `DATABASE_URL`, `REDIS_URL`, `PORT` (consulted by Sky.Live's session-store config when the prefixed override is unset).
- `SKY_SOLVER_BUDGET`, a compile-time knob of the retired Haskell compiler. The current compiler does not read it.

Backwards-compatible: omit `[env] prefix` and behaviour matches every prior Sky version exactly.

## Dev console — auto-mounted at `/_sky/console`

Every Sky.Live (and Sky.Http.Server) app **auto-mounts a Std.Ui-written dev console at `/_sky/console`** in dev mode. A small "🔍" tab (titled "Sky Console") on the right edge of every rendered page, vertically centred so it stays clear of an app's header and bottom-bar controls, links straight to it. Zero user code needed.

**On a bare `sky run` it is mounted AND unauthenticated.** With `SKY_CONSOLE_AUTH` and `ENV` both unset the mode resolves to dev-open and the gate returns true outright, so anything that can reach the port can read the console. That is deliberate — it is what makes a first Sky.Live app show its own telemetry with nothing configured — and it is why the default is now *announced* rather than only gated. The app says so at startup, under its `listening` line, together with what to set before deploying:

```
Sky.Live listening on :8000
  dev console  http://localhost:8000/_sky/console  (open — no login in dev)
  GC           GOMEMLIMIT 996MB, GOGC 400 — from 1.9GB detected, less the OS and embedded PostgreSQL
  to deploy    ENV=production  SKY_CONSOLE_AUTH=token
               SKY_CONSOLE_TOKEN=$(openssl rand -base64 32)  · SKY_ADMIN_TOKEN for /_sky/metrics
```

Under a production `ENV` the console lines simply disappear — they are not replaced by a warning. The `GC` line stays, because what the collector was sized for is not a dev-only fact ([`sky.toml` § Garbage collection](../sky-toml.md#garbage-collection)). **Nothing here changes behaviour**; it reports state that was already the default. The first line is emitted unchanged, because `apps/fieldbook/verify.sh` and both port-parsing supervisors key on it.

The anchor and the console are separate surfaces: `SKY_DEV_BANNER=off` removes the floating link, and the console stays mounted and reachable.

The console is a fully-isolated Sky.Live mini-app (`sky-bundled/console/`) spawned as a child process and reverse-proxied behind your app — same port, same origin, no shared state, no Sky.Live wire collision. The child dies when the parent exits.

**Production gate**: console + banner are gated on the same `productionFromEnv()` rule that governs `/_sky/metrics` auth. `ENV` (then `SKY_ENV`) unset OR set to `dev` / `development` / `local` → console on. Anything else (`production`, `prod`, `staging`, `qa`, `preview`, …) → console off, banner gone, `/_sky/metrics` gated. Intentionally bias-to-gate: if you bother setting `ENV` at all, you mean it.

```bash
# Dev — console at http://localhost:PORT/_sky/console
sky run

# Staging / prod — console + banner suppressed
ENV=production ./sky-out/app

# Ad-hoc standalone (no host app needed)
sky console            # browser at :8025
sky console --tui      # ... or terminal via Sky.Tui
```

### Env knobs

- `SKY_CONSOLE_EMBED=off` — opt out of the auto-mount.
- `SKY_DEV_BANNER=off` — suppress the floating link without unmounting.
- `SKY_CONSOLE_URL=<url>` — override the banner's `href` (e.g. point at a remote dashboard). Default: `/_sky/console` relative to same origin.
- `SKY_SUBAPP_VERBOSE=1` — surface spawned children's stdout / stderr for debugging.
- `SKY_BIN=<path>` — override the `sky` binary used by the auto-spawn (defaults to `exec.LookPath("sky")`).

## Sub-app mount — host any Sky app under a URL prefix

The console is the first user of the runtime's general-purpose `rt.MountSubApp` API. The same primitive lets you mount any other Sky app (or arbitrary HTTP server) under a path prefix on your parent's mux. Each sub-app runs as its own child process — independent session store, independent observability, zero shared state — but the user sees a single port and the OS sees a single process tree.

```go
import "sky-app/rt"

// Mount external Sky binaries:
rt.MountSubApp(mux, "/billing", rt.SpawnBinary("./billing-app"))
rt.MountSubApp(mux, "/admin",   rt.SpawnBinary("./admin-app"))

// Or any non-Sky HTTP server (any binary that listens on a localhost port):
rt.MountSubApp(mux, "/docs", rt.SpawnBinary("./hugo-server"))
```

A Sky-side ergonomic API (`Live.app { subApps = [Live.subApp "/admin" "./admin-app", ...] }`) is on the roadmap; the Go-side API above is the stable contract.

### Sub-app-aware `SKY_LIVE_BASE_PATH`

When a Sky.Live runtime starts with `SKY_LIVE_BASE_PATH` set, three behaviours flip:

1. `<meta name="sky-base" content="<prefix>">` injected into every page wrap. The client (loaded from `<prefix>/_sky/live.<hash>.js`) reads the base from its `sky-live-cfg` block into `__skyBase` and prefixes every hardcoded `/_sky/event` / `/_sky/sse` / `/_sky/config` URL — without this, sub-app fetches would hit the parent's wire endpoint and silently drop.
2. Dev banner suppressed (no recursive "click for console" inside the console).
3. `maybeAutoMountConsole` early-returns (sub-apps don't get to spawn sub-apps — fork-bomb prevention).

Set `SKY_LIVE_BASE_PATH` manually for advanced reverse-proxy setups where Sky.Live runs behind a fronting Nginx / Cloudflare / Envoy that does the prefix-strip.

The app still owns its process, so `/_sky/healthz`, `/_sky/readyz`, `/_sky/metrics` and `/_sky/buildinfo` stay mounted, and the session store stays wired into `/_sky/readyz`. Behind a proxy that strips `/app`, a readiness probe reaches them at `/app/_sky/readyz`. (Up to v0.27.16 they were skipped under a base path, a leftover from the retired fork-and-exec sub-app, and `/_sky/readyz` answered 404.)

### Process supervision + shutdown

`MountSubApp` registers each child in a process-tree-wide registry. Sky.Live's existing SIGINT/SIGTERM/SIGHUP handler calls `rt.ShutdownSubApps()` before `srv.Close`; Sky.Http.Server gained a minimal handler specifically for this. Children get 2 s of SIGTERM grace then SIGKILL.

Children spawn in their own process group (`Setpgid: true`) so a Ctrl-C on the parent's terminal doesn't double-kill — the parent's handler tears them down cleanly via context cancel. If the parent crashes hard (SIGKILL, OOM), children orphan — best-effort cleanup, not a hard guarantee.

### Universal observability federation (shipped)

Every sub-app automatically pushes its logs / metrics / trace spans to the parent's `/_sky/observability/ingest` endpoint, labelled by `subapp=<namespace>`. The parent's `/_sky/metrics` exposes the union for a single Prometheus scrape — e.g. `sky_live_requests_total{subapp="billing",route="/charge",status="200"}`. PromQL `sum by (subapp) (rate(...))` works without per-sub-app scrape jobs.

Auth via shared `SKY_INGEST_TOKEN` (auto-generated per parent boot, passed to children by `MountSubApp`; constant-time compare; CSRF-exempt because it's not browser-driven). Wire format is JSON-over-HTTP (OTel-shaped); push interval default 2 s, per-category buffer cap 1024, both configurable via `SKY_OBSERVABILITY_PUSH_INTERVAL_MS` / `SKY_OBSERVABILITY_BUFFER`. Children's pushes drop with a 1-warning-per-minute log when the buffer overflows; never block the caller.

The console (which IS a sub-app) is the first user — every tab in the live console is reading data the parent's store aggregated across the parent + every other sub-app you've mounted. Out of scope: long-term storage (delegate to an external OTel collector → Loki / Mimir / Tempo), alerting (Prometheus Alertmanager), cross-host federation (proper OTel collector).
