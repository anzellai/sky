# Std.App — one builder, one `--target`

`Std.App` describes an app **once** with a single `Std.Ui.Element` view and builds
it for many targets. You write the shared TEA core (`init` / `update` / `view` /
`subscriptions`), and a build-time `--target family[:variant]` picks the backend —
you never import or choose `Std.Live` / `Std.Spa` / `Std.Tui` / `Std.Cli` /
`Std.Webview` yourself. `Std.App` *composes* them.

> **`Std.Ui` vs `Std.Html`.** `Std.App` is for the **cross-platform, `Std.Ui`**
> world — one `Element` view that renders to web, native (wasm), and terminal. If
> you build views with **raw `Std.Html`** for a server-rendered web (or a desktop
> app that is just that web app in a window), use **`Std.Live`** directly — that's
> the `web` / `desktop` bare targets below.

## The target axis

One extendible axis, `family[:variant]`: the bare family is the simplest delivery;
naming a platform opts into a true native build. Invalid combinations are rejected
at parse time (`web:ios` → *"did you mean `mobile:ios`?"*):

Bare family = a Sky.Live delivery; a named platform = a native (wasm) build:

| `--target` | delivery | backend |
|---|---|---|
| `web` · `tablet` | server-driven HTML + SSE (responsive) | **Sky.Live** |
| `desktop` | Sky.Live in a native window (server + webview) | **Sky.Live** + webview |
| `terminal:tui` (or bare `terminal`) · `terminal:cli` | full-screen ANSI · line text | **Sky.Tui / Sky.Cli** |
| `web:app` · `desktop:mac\|windows\|linux` · `tablet:ipad\|android` · `mobile:ios\|android` | client wasm (auto-split) + native shell | **Sky.Spa** — see [client targets](#client-targets--same-source-no-stdspa-entry). An app that uses `Std.Ai.Device` is refused on `desktop:windows` / `desktop:linux`: the desktop device engine runs behind the macOS window only, so build `web:app` there |

## The entry — `main = App.run app`

Describe `app` once, run it with `App.run`; `--target` (optional, defaults to
`web`) picks the backend:

```elm
-- doc-example: skip  (illustrative fragment; Page/Model/Msg/init/update/view/subscriptions elided)
module Main exposing (main)

import Std.App as App
import Std.Ui as Ui


app =
    App.app { init = init, update = update, view = view, subscriptions = subscriptions }
        |> App.withRoutes [ App.route "/" Home ]
        |> App.withNotFound NotFound


main : Task Error ()
main =
    App.run app
```

(No `App`-type annotation needed — inference handles it, including the capability
flag below.)

```bash
sky run                          # defaults to web (Sky.Live)
sky build --target terminal:tui  # a TUI
sky build --target desktop       # Sky.Live in a native window
sky check                        # checks the target a bare build builds (check ≡ build)
```

The build resolves `--target`, rewrites `App.run` → the target's `run<Backend>`
under
`.skyapp/<target>/` and builds it; dead-code elimination prunes the four unused
backends, so a `terminal:cli` binary never links the web or desktop runtimes.

**Runner-direct** — pick the backend in source (no `--target` needed):

```elm
-- doc-example: skip  (illustrative fragment; Model/Msg/init/update/view/subscriptions elided)
module Main exposing (main)

import Std.App as App


main : Task Error ()
main =
    App.runLive (App.app { init = init, update = update, view = view, subscriptions = subscriptions } |> App.withNotFound NotFound)
```

`sky build src/Main.sky` builds it like any other app. The runners are `runLive`,
`runTui`, `runCli`, `runWebview`, and `runSpa`.

## Capability builders

Each `with…` builder adds a capability a target may require; targets that don't
use it ignore it. The builders are uniform (`… -> App … -> App …`), so you
mix-and-match — pre-inject whatever your targets need:

- `App.withRoutes [ App.route path page ]` + `App.withNotFound page` — routing
  (`App.route` / `App.routeParam` / `App.api` build the `Route` values; you never
  pass a raw `( path, page )` tuple).
- `App.withWindow title width height` — desktop window. The `desktop` target
  opens the window on the port Sky.Live actually binds (a `SKY_LIVE_PORT`
  override included), once the server answers; when the server never answers,
  the run fails with an `Unavailable` error and no blank window opens. When the
  server fails to start (a listen error, a bad config), the process logs the
  cause and exits 1 at once, before any window opens.
- `App.withInput onLine` — a terminal line/text input handler: stdin lines on
  `terminal:cli`, a one-line prompt under the view on `terminal:tui`. Without it
  a `terminal:cli` app reads no input and exits 0 once its Cmds and timers are
  done. See the terminal loop contract in `docs/skytui/overview.md`.
- `App.withDocument (\model -> [ Document.lang model.locale, Document.dir Document.Ltr ])`
  — the attributes of the root `<html>` element (`Std.Html.Document`: `lang`,
  `dir`, `class`, `data`, `translate`). Every web target writes them on the
  first page and follows a change with no reload: `web` / `tablet` /
  `desktop` through Sky.Live, the client targets through the SSR page and the
  wasm client, `App.runWebview` in its window shell. The terminal targets
  ignore them. See `docs/stdlib.md` (`Std.Html.Document`).

**`notFound` is mandatory for `web`, enforced by the type.** `App.withNotFound`
flips a phantom capability flag on the `App` (`NoFallback` → `HasFallback`), and
`App.runLive` (the web backend) requires `HasFallback` — so building a `web` app
without a fallback page is a **compile error**, reprinted as *"target 'web'
requires a fallback page — add `|> App.withNotFound <page>`"*. A terminal-only app
(`NoFallback`) is never forced to add one; it just can't target `web` until it
does. Everything else (`routes`, `window`, `input`) stays optional.

**The fallback page is sent with HTTP 404** on the web targets (`web`,
`tablet`, `desktop` through Sky.Live, and the server-rendered first paint of
`web:app`). It is the full page, so the client boots and the user can navigate
away. A path that matches a declared route is 200, even when the page
constructor then shows "not found" for an id it rejects. An app with no
`App.withRoutes` shows its view for every path: `/` is 200 and any other path
is the same page with 404, on Sky.Live and on `web:app`. Point health checks at
`/_sky/healthz` or `/_sky/readyz`, not at a path the app does not declare.

## Configuration — `withBase` (shared) + `withConfig` (per-target)

Two layers, both plain data you record-update from an exposed default:

- **`App.withBase (BaseConfig)`** — cross-target settings applied at boot: the
  structured log (`logFormat`/`logLevel`), an optional `database`, and optional
  `telemetry`. The fields are the typed `Sky.Config` values, so `import Sky.Config`
  for the constructors:

  ```elm
  import Sky.Config as Config

  App.app { init = init, update = update, view = view, subscriptions = subscriptions }
      |> App.withBase
          { App.baseDefaults
              | database = Just (Config.Sqlite "app.db")
              , logLevel = Config.Debug
          }
      |> App.withNotFound NotFound
  ```

  It applies through the same `Sky.Config`/`ApplyConfig` path a top-level
  `config` binding uses, so an operator's `SKY_*` env var still wins. One caveat:
  a `database` set here is read lazily on first connect, so it works for a normal
  DSN but NOT for `--embed` (the embedded cluster is decided at process start,
  before the app runs) — with `--embed` the cluster provides the database, so
  leave `database` unset.

- **`App.withConfig (Config)`** — per-target settings whose variant name matches
  the `--target` family (`WebConfig`, `DesktopConfig`, `TerminalConfig`, …), each
  wrapping an `*Opts` record you record-update from `webDefaults` / `desktopDefaults`
  / … (port, window size, canvas, static dir, …). Targets ignore a config that
  isn't theirs.

## Reading the request — `App.withRequest`

A web app often needs the incoming HTTP request at session start: an auth cookie
to render the logged-in view on **first paint**, the path/query to seed initial
state, a header to pick a locale. `App.withRequest` delivers it **portably**:

```elm
App.app { init = init, update = update, view = view, subscriptions = subs }
    |> App.withRequest
        (\req model ->
            case Dict.get "auth" req.cookies of
                Just token -> ( { model | authToken = Just token }, Cmd.none )
                Nothing    -> ( model, Cmd.none )
        )
    |> App.withNotFound NotFound
```

`withRequest : (Request -> model -> ( model, Cmd msg )) -> App … -> App …` runs
**after `init` but before the first render**, so an auth-dependent view is
correct on first paint — no logged-out flash, no `Cmd.perform` round-trip. It
returns the same `( model, Cmd msg )` shape, so it can also fire a startup
command.

Read a header with `Server.header "accept-language" req`, which ignores the
case of the name (HTTP/2 sends every name in lower case). `req.headers` holds
canonical names (`Accept-Language`), so a `Dict.get` must use that form.

Do not key data by the Sky.Live session cookie here. Its value changes every
time the signed-in user changes (session-id rotation, see
[Sky.Live sessions](../skylive/overview.md#session-ids-change-at-sign-in)), and
over HTTPS its name is `__Host-sky_sid`. For a per-session key that stays the
same for the session's whole life, use `Cmd.perform (Live.sessionKey ()) GotKey`.

The point is portability. `init` takes `()` on every target (`App.app`, `web`,
`cli` and `tui` all type it `init : () -> ( model, Cmd msg )`), so the same
source builds for Tui / Cli / Webview (which have no HTTP request and skip this
hook). The request arrives *only* through this web-only channel. An `init` that
takes anything else (`init : Page -> …`) is one type error at the `init` field
of `App.app`, on every target. Only the Live/web runner consumes the request.

The URL fragment (the text after `#`) never reaches the server, so no request
hook can read it. Subscribe to it instead: `subscriptions = \_ -> Sub.onFragment
FragmentChanged` delivers it when the page loads with one and on every change,
on `web`, `web:app`, desktop and mobile. `Sub.onQuery QueryChanged` delivers
the query string (a `Dict String String`, at load and on every change; it is
user input), and `Sub.onBreakpoint [ 600, 900 ] LayoutChanged` the viewport
width as one of your breakpoints (at load and when a resize crosses one), so
one `view` can show a table on a wide screen and cards on a phone.
`Sub.viewport WidthChanged` gives the width itself in CSS pixels (at load and
after a resize settles); on `web` each settled resize is one server request,
so prefer `onBreakpoint` for a few fixed widths. Terminal
targets have no URL or viewport: these subscriptions never fire there.

To move the address bar from `update` (go to a page after a save, drop a
one-time fragment), return a `Std.Nav` command: `Nav.pushUrl "/orders/7"`, `Nav.replaceUrl "/"` or
`Nav.clearFragment`. It routes like an in-app link on every web target, and a
terminal target ignores it.

To scroll after an update, return `Nav.scrollIntoView "part-top"` and give the
target `Ui.htmlAttribute "id" "part-top"`. The command runs after that update's
DOM commits, including when a server branch returns its answer. It aligns the
target in its nearest vertical scroll container, otherwise the window, and
respects scroll margin and padding without changing the address bar.
`Nav.scrollIntoViewIfNeeded` leaves an already visible target top alone;
`Nav.scrollToTop` scrolls the document to its top. Scrolling is instant, missing
or hidden targets do nothing, and terminal/server runners perform no DOM work.
A deferred render superseded by a newer render loses its scroll commands;
an RPC's returned scroll also loses its authority when navigation overtakes it.
No application JavaScript or completion message is needed.

A browser that refuses a valid native scroll reports the fixed `ScrollFailure`
class; Sky does not move an outer container as a fallback. In the tested WebKit
build, changing root overflow from visible to clip can leave native body scrolling
inactive, even though the same layout scrolls correctly when established at page
load. Keep root scroll ownership stable on affected browsers; Sky does not change
containment or reparent content to work around that browser limitation.

At session init the `Sky.Http.Server.Request` carries `method` / `host` /
`path` / `headers` / `params` / `query` / `cookies` (`host` is the name the
browser used, port included, and is also `headers` `"Host"`). `body` and `remoteAddr` are empty —
init is a GET-time hook; read a POST body in a route handler or an `update`
command instead.

## Handling a failed RPC — `App.withRpcError`

On the `web:app` (Sky.Spa) target each server branch runs as a `POST
/_rpc/<Msg>` round-trip. When one fails — a 5xx the backend answered, a response
the shared codec cannot decode, or a network drop — the client keeps the model
(the write-set never applied) and reports the failure loudly to the console
(`[sky.spa] RPC failed; kept last good model …`), and a network drop arms a
retry overlay. That is safe, but silent to your UI.

`App.withRpcError (\err -> RpcFailed err)` routes the error **into your own
`update`** instead, so your view can show it — parity with Sky.Live's
`Cmd.perform task ToMsg` error arm:

```elm
type Msg
    = LoadPosts
    | RpcFailed Error
    | ...

App.app { init = init, update = update, view = view, subscriptions = subscriptions }
    |> App.withNotFound NotFound
    |> App.withRpcError (\err -> RpcFailed err)
```

`withRpcError : (Error -> msg) -> App … -> App …`. It is opt-in: without it the
loud-log floor stands. With it, the failure is your app's, and the console line
is not written. Web (Sky.Live) and terminal targets have no RPC boundary and
ignore the hook — there a failed task surfaces through its own `ToMsg`.

A client-local `Cmd.perform` is not an RPC. Its `Err` (a `Task.fail`, a
`Std.Native` call in a browser with no native shell, a client `Http` call) goes
to the Msg you gave it, like an `Ok`, and the client logs nothing for it.

## The Sky Console for your own admins — `App.withConsoleAuth`

In production the Sky Console (`/_sky/console`) needs a login. With
`SKY_CONSOLE_AUTH=token` that login is a shared console token. With
`SKY_CONSOLE_AUTH=app`, your app decides instead: a user already signed in to
the app, whom your code recognises as an admin, opens the console with no
second password.

```elm
import Std.Live.Console as Console

-- The sign-in lives in the model (the usual TEA app):
adminsOnly : Request -> Model -> Task Error (Maybe Console.Identity)
adminsOnly _ model =
    case model.session of
        Just s ->
            if s.role == "admin" then
                Task.succeed (Just (Console.defaultIdentity s.userId |> Console.withEmail s.email))

            else
                Task.succeed Nothing

        Nothing ->
            Task.succeed Nothing

App.app { init = init, update = update, view = view, subscriptions = subscriptions }
    |> App.withNotFound NotFound
    |> App.withConsoleAuth adminsOnly
```

`withConsoleAuth : (Request -> model -> Task Error (Maybe Console.Identity)) ->
App … -> App …`. The check gets two things:

- `model`, the visitor's signed-in model. On Sky.Live it is the model of the
  live session their session cookie names. On a `web:app` backend it is
  `init`'s model (seeded by `withRequest`, when present) with each session
  field taken from the verified `sky_sid` cookie, exactly as an RPC handler
  sees it. A visitor with no session gets `init`'s model: signed out.
- `req`, the console request as a `Sky.Http.Server` handler receives it. An
  app with its own session cookie reads it there and ignores `model`:
  `adminsOnly req _ = case Dict.get "session" req.cookies of …`.

**Roles (v0.34.0).** An identity is read-only unless its claims say
`role` = `operator`: `Console.defaultIdentity s.userId |> Console.withClaim
"role" "operator"`. A read-only identity reads every tab; the operator
actions (the header's Actions page) need the operator role, and every
console action writes a `Std.Audit` event. See
[observability.md](../observability.md#sky-console-access-roles-and-audit).

The gate fails closed:

- `Just identity` with a non-empty `subject` lets the request in and sets a
  signed console session cookie (`__Host-sky_console`, `Secure`, `HttpOnly`,
  `SameSite=Strict`) that lives at most 4 hours. The login is logged as
  `console.auth.allowed` with the subject.
- The cookie does not replace the check for its whole life. The console runs
  the check again at most every 60 seconds per cookie, with the request in
  hand. When it now answers `Nothing` (the admin signed out of the app, or
  lost the admin role), the console refuses with 403, revokes the cookie on
  the server, clears it in the browser and logs `console.auth.revoked`.
- This holds for a console tab that is already open, too. Its live stream
  runs the same check every second (the app's check itself still runs at most
  every 60 seconds), and a revoked cookie ends it at once. When the check
  fails, the stream ends, the tab stops receiving data and reloads into the
  403. So console access, open tabs included, ends at most about one second
  after the 60-second re-check comes due: within 61 seconds of an app
  sign-out or a demotion.
- The console's own sign-out (`/_sky/console/_logout`) revokes the cookie on
  the server as well as in the browser: a copy of it is refused at once, and
  an open console stream that uses it ends at once. The revocation list is in
  process memory and bounded; each entry expires with its cookie. With
  several replicas a sign-out revokes the cookie on the replica that served
  it (the sticky one). Another replica has not checked that cookie yet, so it
  runs the app's check on the first request it sees.
- Under `SKY_CONSOLE_AUTH=token` there is no app check to fall back on. With
  several replicas, a console sign-out revokes the cookie on the replica that
  served it only. A copy of that cookie stays valid on another replica until
  it expires (at most 4 hours). Rotating `SKY_CONSOLE_TOKEN` ends every
  console cookie on every replica at once, because the cookie key is derived
  from the token.
- `Nothing`, `Err`, a panic, or an empty `subject` refuses with 403 and logs
  `console.auth.denied`. No console session is set.
- The check has 5 seconds to answer. A check that takes longer (a stuck
  database query) refuses with 403, logs a `console.auth.timeout` warning and
  `console.auth.denied`, and its late answer is discarded. On an open console
  stream a re-check that times out ends the stream. Go cannot stop the check
  itself, so it keeps running until it returns; while 32 such checks are
  still running, further console requests are refused at once rather than
  start another. Keep the check fast: read the session, not a slow report.

It runs on the server on every web target: Sky.Live (`web`, `desktop`) and the
backend of a `web:app` split, which registers it with `Server.setConsoleAuth`
before it listens. The wasm client never sees it. A hand-written
`Sky.Http.Server` app calls `Server.setConsoleAuth check` itself, before
`Server.listen`; there the check takes the request only (`Request -> Task Error
(Maybe identity)`), as such an app has no model.

`SKY_CONSOLE_TOKEN` is optional in this mode. Without it the console session
cookie is signed with a per-host key, so after a restart on a new host, or on
another replica, the check simply runs again for the next console request.
Set it to keep console sessions valid across replicas.

With `SKY_CONSOLE_AUTH=app` and no `withConsoleAuth`, every console request
gets 403. Use `SKY_CONSOLE_AUTH=token` in that case.

## Bounding a burst of requests — `App.withAdmission`

By default the server runs every `App.api` request and every Sky.Spa
`/_rpc/<Msg>` call at once, so a burst queues inside the process.
`App.withAdmission` installs a `Std.Admission` policy at boot: a limit per
route class (`Rpc`, `Api`) on the requests that run at the same time, and an
optional hook that decides each request with the request and the load.

```elm
appDef
    |> App.withAdmission
           (Admission.policy
               |> Admission.withLimit Admission.Rpc 64
               |> Admission.withLimit Admission.Api 16)
```

A request over the limit gets `503` with `Retry-After` at once, before its
body is read; the hook can answer `Throttle ms` (`429`) or `Shed ms` (`503`).
The Sky.Spa client re-sends both after the `Retry-After`. It runs on Sky.Live
(`web`, `desktop`) and on the backend of a `web:app` split, where the build
carries the policy into the backend's boot, so the argument must be a value
the backend can compute (a literal or a top-level value). Terminal targets
ignore it. The operator variables `SKY_ADMISSION_RPC_LIMIT` /
`SKY_ADMISSION_API_LIMIT` may only lower the code's limit (v0.33.0). The default is no limit, and an
adaptive limit is not provided. See `sky doc Std.Admission`.

## Security builders

Each security setting is a builder in code (v0.33.0). No setting has a
`sky.toml` key. `Std.Live` has a twin of each for `Live.config`, and
`Sky.Http.Server` takes the server-wide ones in `Server.listenWith`
(`Server.settings |> Server.withDefaultMaxBody n |> …`).

| Builder | What it sets |
|---|---|
| `App.withMaxBody bytes` | The largest request body: 1 MiB by default for an `App.api` route or a form post, 3,000,000 bytes for a Sky.Spa RPC (which it can raise, never lower). A larger one gets `413`. `SKY_MAX_BODY_BYTES` may only lower it. |
| `App.withMaxUpload bytes` | The largest upload (a file in a Msg or a multipart form). Default 25 MiB for a Sky.Spa upload Msg. `SKY_MAX_UPLOAD_BYTES` may only lower it. |
| `App.withTrustedProxies [ "10.0.0.0/8" ]` | The proxies (IP or CIDR) whose `X-Forwarded-For` / `X-Real-Ip` name the client (`Server.clientIp`). Other peers' headers are ignored. A range wider than /8 (IPv4) or /16 (IPv6) is refused (`0.0.0.0/0`, `::ffff:0.0.0.0/96`, `0.0.0.0/1`). `SKY_TRUSTED_PROXIES` may only narrow it, and without this builder or `withTrustedProxyHops` it is refused. |
| `App.withTrustedProxyHops n` | The number of proxies in front, for a platform with no fixed proxy range (Cloud Run: 1). `SKY_TRUSTED_PROXY_HOPS` may only lower it to 1 or more, and is refused unless this builder sets a count above 0. With no proxy list, `withTrustedProxyHops 0` (like `withTrustedProxies []`) trusts no peer, and then every proxy variable is refused. Beside a list, 0 (or no hop count) skips every listed proxy. |
| `App.withHsts (Hsts.on 31536000)` | `Strict-Transport-Security` on production responses over HTTPS. Default without it: `max-age=31536000`. `Hsts.off` (code only) sends none. `SKY_HSTS=subdomains` adds `includeSubDomains`. |
| `App.withCsp Csp.policy` | `Content-Security-Policy` (`Std.Csp`: `policy` is strict and is sent by default, in every mode; `allowImages`, `allowFrames`, `allowScripts`, `allowStyles`, `allowFonts`, `allowConnect`, `allowFormAction` add sources; `off` sends none, code only). |
| `App.withFrameAncestors [ "'self'" ]` | Who may show the app in a frame (default `'self'`). `[]` allows no frame. Another origin also makes the session cookies `SameSite=None`. Code only. |
| `App.withConsoleEmbedOrigin origin` | The one origin that may show the Sky Console in a frame. Code only: `SKY_CONSOLE_EMBED_ORIGIN` is not read. |
| `App.withSession "session"` | The model field that holds the signed-in session (`web:app`). |
| `App.withPublicRpc`, `App.withClientInput` | Deprecated since v0.33.0, no effect (`[W1105]`): a `web:app` backend checks each request itself (`docs/skyspa/auto-split.md` §30). |
| `App.withRpcErrorDetail` | Send the full server error text to the client. Use it only while you debug. |
| `App.withEventRate { perSecond = 20, burst = 60 }` | The events one session may send (default 300 per second, bursts of 600). More get `429`. |
| `App.withMaxSessions n` | The most live sessions in the memory store (default 100000). At the limit a new visitor takes the place of the session idle the longest, and gets `503` only when no session is idle. |
| `App.withRecursionLimit n` | Raises the stack budget (default min(448 MiB, GOMEMLIMIT / 4), 112 MiB on wasm) past which a recursion is `RecursionLimit`, to n levels of 792 bytes, up to 448 MiB. A lower value changes nothing. `SKY_RECURSION_LIMIT` may only lower the depth limit. |
| `App.withPublicEgress` | Every outbound HTTP request of the process refuses private, loopback and reserved addresses, as `Http.publicOnly` does for one request. `Http.allowPrivate` opens one request. Metadata addresses stay refused. `SKY_HTTP_EGRESS=public` may only turn it on. |
| `App.withOriginsOnly` | Strict mode (v0.35.8): every outbound request the program builds must be built with `Http.atOrigin` from an `Origin` (a socket: `WebSocket.connectAtOrigin`), or it is refused before it is sent. The stdlib's own calls pass. `SKY_HTTP_EGRESS=origins` may only turn it on. |
| `App.withLatestRpc [ "Search" ]` | Latest-wins server calls (v0.35.8, `web:app`): a newer call of a listed Msg from the same page cancels the older one. The client drops the older answer; on the server its outbound HTTP and database statement stop. List only a Msg whose arm may stop part way. Sky.Live ignores it. |
| `App.withServerTimeouts { readHeader = 10000, read = 30000, write = 600000, idle = 120000 }` | The listener's timeouts in milliseconds (defaults 10000, 30000, 30000, 120000; each 1000 or more). A `web:app` backend uses all four; the Sky.Live listener uses `readHeader` and `idle`. `SKY_HTTP_*_TIMEOUT` may only shorten them. |

```elm
appDef
    |> App.withTrustedProxies [ "10.0.0.0/8" ]
    |> App.withHsts (Hsts.on 31536000)
    |> App.withCsp (Csp.policy |> Csp.allowImages [ "https://img.example.com" ])
    |> App.withMaxBody (2 * 1024 * 1024)
```

The build carries each setting into the backend of a `web:app` split, so the
argument must be a value the backend can compute (a literal or a top-level
value). Terminal targets ignore them. A value that is not valid (a negative
limit, an address that is not an IP or CIDR range, a CSP source that is not a
source expression) stops the app at start with an `InvalidInput` error that
names the builder. A later call of the same builder wins. The environment
may only make a setting safer: `SKY_CSP=off`, `SKY_LIVE_FRAME_ANCESTORS` and
`SKY_CSRF=off` are logged and ignored, `SKY_TRUSTED_PROXIES` /
`SKY_TRUSTED_PROXY_HOPS` with no proxy builder are refused, and a
`SKY_HTTP_*_TIMEOUT` longer than the app's timeout is refused. A `POST` to an `App.api` route that
carries cookies and no `Authorization` header must come from the app's own
origin (403 otherwise); `App.api "POST /auth/callback" handler |>
App.crossSitePost` marks a route that takes a cross-site callback (on the
Sky.Live targets and the Sky.Spa backend; `Server.crossSitePost` for a
`Server.api` route). See
`sky doc Std.App`, `sky doc Std.Csp` and `sky doc Std.Hsts`.

## Surviving a restart — `App.withDurable`

Add durability to any `App.app` app with **one line** and NO change to `model` /
`msg` / `update`:

```elm
mkApp db =
    App.app { init = init, update = update, view = view, subscriptions = subscriptions }
        |> App.withNotFound NotFound
        |> App.withDurable db modelCodec
```

`withDurable : Db -> Codec model -> App … -> App …`. The backend loop restores the
Model on start and snapshots it to the database after each update. So the state up
to the last completed `update` survives a process restart:

- **Web (Sky.Live):** the snapshot is keyed by the session id. With the default
  in-process memory session store, a restart normally loses the session; the
  durable snapshot restores it on the next mount as long as the session cookie
  survives. When the session id changes at sign-in the snapshot moves with it,
  and a revoked or ended session (`Live.endSession`) deletes its snapshot, so a
  retired id restores nothing. (A shared session store — postgres / redis — already carries the Model
  across replicas; `withDurable` is the layer that also covers a memory store.)
- **Terminal (`App.cli` / `App.tui`):** the snapshot is keyed by a fixed run id
  (`"default"`), so a re-launched program picks up where it stopped. Use
  `App.withDurableId "<id>" db modelCodec` to key several runs separately, or to
  share one durable state between two runs that use the same id + database.

The Model must be `Codec`-serialisable data (no function fields — the same rule as
an Elm port). Build the codec with `Codec.auto <blank model>`.

**A snapshot that no longer decodes is never overwritten.** When the Model shape
changes without a migration, the stored snapshot fails to decode
(`Durable.loadSnapshot` returns a `Decode` error, not `Nothing`). The backend logs
a classified `DurableRestoreFailed` error, boots that run (terminal) or session
(web) from `init`, and writes NO snapshot for it, so the old state stays in the
database until you migrate or remove it.

Durability of the Model is separate from exactly-once EFFECTS. The snapshot
guarantees the state up to the last completed `update`; an effect in flight at the
moment of a crash is at-most-once. For an effect that must run exactly once across
a resume (a payment, an outbound message), drive it through a `Std.Durable`
step-journalled workflow (`Durable.step`) rather than a bare `Cmd.perform`. See
`docs/design/durable-execution.md`. A runnable demonstration is
`examples/67-durable-counter` (a Cli counter that keeps its count across restarts
through the one `App.withDurable` line).

## Running an app inside a Task program — `App.withEmbedded`

`main = App.run app` gives the app the whole process: on the `web` target
Sky.Live installs its own signal handler, and a port already in use or a failed
boot check exits the process. To run the app as ONE part of a larger Task
program, mark it embedded and spawn it next to the other work:

```elm
statusApp =
    App.app { init = init, update = update, view = view, subscriptions = subscriptions }
        |> App.withNotFound NotFound
        |> App.withEmbedded

main =
    Task.spawn
        (App.run statusApp
            |> Task.onError (\e -> Log.println ("status UI: " ++ Error.toString e))
        )
        |> Task.andThen (\_ -> Task.loop workerStep 0)
```

`withEmbedded : App … -> App …`. In embedded mode the Live app installs no
signal handler and never exits the process: a taken port, the console boot check
and a production session store that is unreachable become the `Err` of its Task.
The host program owns shutdown, and the process ends when `main` returns, so keep
`main` running for as long as the app should serve.

Caveats: it applies to the `web` / `tablet` targets (Sky.Live); a `web:app`
backend is a generated server program that owns its process, and the terminal
and desktop runners ignore it. A plain Task host has no signal handler, so
SIGINT / SIGTERM end the process at once; a host that runs `Server.listen` or
`--embed` keeps its own termination sequence, and the embedded app's listener is
closed in its drain phase, before the session store is released. The full
account is `docs/skylive/embedded.md`.

### Starting and stopping — `App.serve`

`App.serve app : Task Error App.Running` starts a `web` app embedded and
succeeds once it is listening; `App.address running` is its `host:port`
(port `0` picks a free one); `App.stop running` stops it gracefully (live
streams close, in-flight requests get 5 seconds, sessions end, the store
closes, the port is free again). Stopping twice is safe.

```elm
main =
    App.serve statusApp
        |> Task.andThen (\running -> Log.println ("status UI on " ++ App.address running))
        |> Task.andThen (\_ -> Task.loop workerStep 0)
```

Two apps served in one process keep their own sessions, routes, broker and
store; the Sky Console is one per process (the first app owns it). A build for
a target that does not run Sky.Live refuses an entry that calls `App.serve`.
See `docs/skylive/embedded.md`.

## Session lifetime and fields that are never kept — `App.withSessionLifetime`, `App.withPersistExclude`

Two builders for what a reload keeps (v0.29.0):

```elm
app =
    App.app { init = init, update = update, view = view, subscriptions = subscriptions }
        |> App.withNotFound NotFound
        |> App.withSessionLifetime (14 * 24 * 60 * 60)
        |> App.withPersistExclude [ "siteConfig", "serverNow" ]
```

- `withSessionLifetime seconds` is how long a sign-in lasts on a client target
  (`web:app` and the other Sky.Spa targets): the signed token's lifetime and the
  `Max-Age` of its `sky_spa` cookie. The default is 30 days, and
  `SKY_SPA_SESSION_LIFETIME` may only shorten it. Sky.Live keeps its session on the
  server and ignores it (its length is `Live.withTtl`; `SKY_LIVE_TTL` may only
  shorten it).
- `withPersistExclude fields` names model fields that never come back from an
  earlier page: values the server owns, such as site settings or a feature
  flag. On a client target they are left out of the model kept in
  `localStorage` and taken from the server-rendered seed on a reload, or from
  `init` when the page has no seed (a `web:app` client, a native shell); on
  Sky.Live a full page load of an existing session refreshes them from `init`.
  A session field is never left out.

## Sessions without cookies — `App.withSessionTransport`

For a host that cannot keep cookies (a native shell whose custom-scheme handler
drops `Set-Cookie`, some embedded web views):

```elm
app =
    App.app { init = init, update = update, view = view, subscriptions = subscriptions }
        |> App.withNotFound NotFound
        |> App.withSessionTransport HeaderToken
```

`SessionTransport` is `CookieSession` (the default) or `HeaderToken`. With
`HeaderToken` the session id travels in the `X-Sky-Session` header: the page
carries a token, the client sends it on every request and reads the live stream
with `fetch`, no session cookie is set, and the server stores only a hash of the
token. The header is the CSRF defence (plus the Origin / `Sec-Fetch-Site`
check). A full page reload starts a new session. It is set in code only
(`SKY_LIVE_SESSION_TRANSPORT` is ignored since v0.33.0). It is Sky.Live only: a
`web:app` build refuses it, because Sky.Spa authenticates its RPC and
subscription endpoints with the session cookie. The security model is in
`docs/skylive/architecture.md` ("Sessions without cookies").

## Messages from your own JavaScript — `App.withDirectSend`

A script on the page (a sign-in callback, a map widget) sends a `Msg` with
`window.__sky_send("Name", [ arg ])`. On Sky.Live the server builds that `Msg`
from the name and the JSON arguments. Name the constructors a script may send:

```elm
app =
    App.app { init = init, update = update, view = view, subscriptions = subscriptions }
        |> App.withNotFound NotFound
        |> App.withDirectSend [ "AuthChanged", "MapClicked" ]
```

No other constructor is accepted: a refused event gets HTTP 403, and the log
names the constructor once. With no `withDirectSend`, no constructor is
accepted. Events your view binds carry a handler id and need no declaration.
Still check in `update` that the session may do what the `Msg` asks. A
`web:app` build reports the builder as not carried, because Sky.Spa has no
direct-send path. The details are in `docs/skylive/architecture.md`
("Direct-send from JavaScript").

## View adapter

You write one `view : model -> Element msg`. `Std.App` adapts it per backend:
`Ui.layout []` for the HTML family (Live/Spa/Webview), the `Element` directly for
Tui, and a best-effort `Element`→text flatten for `terminal:cli` (2-D layout has
no lossless text form).

## String views — `App.cli` / `App.tui`

When you want to hand-author the terminal output yourself (`view : model ->
String`), reach for `App.cli` (line-oriented, printed verbatim) or `App.tui`
(drawn full-screen) instead of `App.app`. They are siblings of `App.app` /
`App.web`, refined by the same `with…` builders and run by the same `App.run`:

```elm
main : Task Error ()
main =
    App.run
        (App.cli { init = init, update = update, view = view, subscriptions = subscriptions }
            |> App.withInput onLine)   -- stdin lines → Msg


view : Model -> String
view model =
    "count=" ++ String.fromInt model.count ++ " > "
```

A `String` view is **terminal-only** — it cannot render on the web, so the
`web` / `desktop` / `mobile` targets refuse it at compile time: `sky check` and
`sky build` on a non-terminal target fail with an error that names the fix
(v0.34.4; before, it failed only at boot). Use `App.app` for a `Std.Ui` view
that renders full-screen ANSI *and* the web. These builders are
the first-class successors to the old `Std.Cli.program` / `Std.Tui.program`;
nothing in user code imports `Std.Cli` / `Std.Tui` directly any more.

Because a String-view app can't fall back to the `web` default, pin its backend
in `sky.toml` so a bare `sky build` / `sky run` picks the terminal:

```toml
[app]
target = "terminal:cli"   # or "terminal:tui"
```

An explicit `--target` on the command line always overrides the persisted one.

A full-screen `App.tui` view learns the terminal size from `Sub.terminalSize
Resized` (`{ cols, rows }`, at start and after each resize), and a modal app
sets the lone-Esc wait with `App.withEscapeTimeout 10` (milliseconds, 0 to
1000, default 50). After the first frame the runtime writes only the rows that
changed. `App.withCtrlCAsKey` hands Ctrl-C to the key handler instead of quitting,
and when stdin is not a terminal `App.run` fails with the classified error
`"tui"` / `"NotATerminal"`, which `Task.onError` can turn into a fallback. `Sub.onQuitSignal` lets
`update` save unsaved work on SIGHUP or SIGTERM before the program ends. Return
`App.suspend` from `update` (for example on Ctrl-Z) to suspend to the shell;
`Sub.onResume` tells `update` the program runs again. `App.withPaste` and
`App.withMouse` turn bracketed paste and mouse tracking on and deliver typed
Msgs. See `docs/skytui/overview.md`.

## Client targets — same source, no `Std.Spa` entry

`web:app` / `mobile:*` / `tablet:*` deliver a **client wasm** build that
auto-splits your effects to a backend. From the **same `Std.App` source** — the
build synthesises a `Spa.app` from your `App.app` value (referencing your
`update`/`view`/… directly so the *existing, unchanged* auto-split can partition
it), then splits + builds it:

```bash
sky build --target web:app     src/Main.sky   # wasm client + backend (PWA / offline)
sky run   --target web:app     src/Main.sky   # serves the wasm shell + /_rpc
sky build --target mobile:ios  src/Main.sky   # native app (needs a Mac to sign)
```

So `Std.App` covers **every** target from one source — you never write or import
`Std.Spa`.

The derivation reads the app value **structurally**: the value actually passed
to `App.run` (a second `App.app` elsewhere in the file is ignored), through local
bindings, local helper functions and lambdas (`|> secured` where `secured a = a
|> App.withGuard guard`), `|>`, `<|`, direct application (`App.withGuard g app`),
the inline form `main = App.run (App.app { … } |> …)`, and any import spelling
(`import Std.App as A` + `A.run`, or `exposing (run)` + bare `run`). Every
builder step is either carried into the client build (`withRoutes`,
`withNotFound`, `withHead`, `withDocument`, `withOnNavigate`, `withRequest`, `withGuard`,
`withRpcError`, and `withClientCrypto`, which keeps end-to-end keys on the
device: `docs/skyspa/client-crypto.md`), applied by the backend at boot
(`withConfig` and `withBase`: the session store, TTL, CSRF switch, log, database
and telemetry the code names, operator env > code > default, see
`docs/skyspa/auto-split.md` §25), read by the build for the native shell
(`withAppUrl`, see below), or listed in a build warning as not applying to a client
(`withInput`, `withWindow`, `withOnKey`, `withEscapeTimeout`, `withDurable`,
`withDurableId`, `withDirectSend`). Anything else fails the build with an error
that names it: an unknown builder, a function from another module applied to the
app, or a builder argument that uses a local of the code building the app (the
client build places that argument at top level). A guard is never dropped
silently.

The client build generates the backend's own `main`, so it carries the work
your `main` does before the app into that backend, where it runs before the
server listens: a `let _ = <task>` prefix, and a setup chained in front of
`App.run` (`main = setup |> Task.andThen (\_ -> App.run app)`, or
`Task.andThen (\_ -> App.run app) setup`). The chained setup is the first
task of the backend's boot sequence, so a setup that fails (a schema step, a
seed) stops the backend with its error and a non-zero exit, as the `web`
build does; the backend never listens. A `let _ = <task>` prefix ignores its
task's `Err` on every target. Any other expression around
`App.run` (a `Task.map` over it, a `case`, `Task.spawn`) fails the build and
names these forms, because the build cannot tell what must run on the server.

A client build behaves like the `web` build for the same Msg sequence
(`docs/skyspa/auto-split.md` §20). The server branches of `update` run one at a
time, in the order the Msgs were dispatched, and each request is built from the
model current when it is sent; a field the user edits while a request is on the
wire keeps the edit. `App.withGuard` runs in the client for every Msg and again
on the server for every server branch. A server branch's returned `Cmd` runs:
its server tasks run on the server and their result Msgs come back to the
client, and a `Std.Native` effect runs in the client. Retry after a lost
connection never runs a server effect twice. On a reload the client restores its
own state, and a field that only server branches write comes from the server.

### The backend address a native shell loads — `App.withAppUrl`

The `mobile:ios`, `mobile:android` and `desktop:<os>` targets wrap the client
in a native web view that loads it from the backend. `App.withAppUrl` sets that
address:

```elm
-- doc-example: skip  (fragment — init/update/view/subscriptions elided)
app =
    App.app { init = init, update = update, view = view, subscriptions = subscriptions }
        |> App.withNotFound NotFound
        |> App.withAppUrl "https://app.example.test/"
```

`withAppUrl : String -> App … -> App …`. A phone cannot read the build
machine's environment, so the build reads the value **statically** from the
source and bakes it into the shell. The argument must be a string literal or a
top-level `String` constant in the entry module (followed through local
helpers, as `withGuard` is). Anything computed at run time is a build error
that names `App.withAppUrl` and says why. On the `web`, `tablet` and terminal
targets the builder does nothing.

`SKY_APP_URL` set at build time overrides the builder, and the desktop shell
also reads it at run time. With neither set, the shell loads the development
default: `http://localhost:<PORT>/` (iOS simulator), `http://10.0.2.2:<PORT>/`
(Android emulator), `http://127.0.0.1:<PORT>/` (desktop), with `PORT` read at
build time (default 8951). The value must be an absolute `http://` or
`https://` URL. The build summary prints the address and its source, for
example `loads https://app.example.test/ (App.withAppUrl)`. A plain `http://`
address to a host that is not local gets an iOS App Transport Security
exception and an Android cleartext permission for exactly that host, plus a
warning that a production device build should use `https://`. If the shell
cannot load the address, it shows a native message with the URL and the error
instead of a blank page. Full rules: `docs/sky-toml.md` (`SKY_APP_URL`).

### A client inside the app — `App.withBundledClient`

An app that needs no server can carry its client inside the native app
instead of loading it from a backend: add `|> App.withBundledClient`. The iOS
shell serves it from `sky-app://app/`, the Android shell from
`https://appassets.androidplatform.net/`, the desktop window from its own
loopback listener. No remote origin is part of the app's code, so no other
page can drive the app's `Native.*` capabilities, and the app opens offline.
The build fails, naming each cause, when the split finds anything that runs
on the server (a server `update` arm, `App.api`, server push, a signed
session), and `withBundledClient` with `withAppUrl` or `SKY_APP_URL` is an
error. Full rules: [`native.md`](native.md#a-client-inside-the-app--appwithbundledclient).

### Permissions, entitlements, secure storage and release — `docs/skyapp/native.md`

A native shell needs more than the web build. [`native.md`](native.md) covers:

- `Bundle.withUsage Bundle.Camera "…"`: the purpose string each permission
  prompt shows, with the matching iOS / macOS `Info.plist` key and Android
  permission. A `Native.authenticate` / `capturePhoto` / `geolocation` /
  `scanCode` call without its permission fails the iOS and Android builds,
  naming the call, the fix and the `bundle` binding.
- `Bundle.withEntitlement`: typed Apple entitlements (keychain access groups,
  app groups, associated domains, push, iCloud), merged structurally with any
  `native/ios/app.entitlements` fragment.
- `Native.secureSet` / `secureGet` / `secureRemove` (Keychain, Android Keystore)
  and `Native.authenticate` (Face ID, Touch ID, BiometricPrompt).
- `Native.scanCode`: a QR code or barcode from the device camera (VisionKit on
  iOS and iPadOS, the camera and ZXing on Android).
- `sky package --release --target mobile:ios|mobile:android|desktop:mac`: the
  signed `.ipa`, the release `.apk` / `.aab`, the `.app` / `.dmg`. A release
  refuses the development backend address.
- A recipe that scans a QR code (`Native.scanCode` in the native shells, a
  widget island on the web) and draws one with `Std.Qr`.

See also: `sky doc Std.App`, `docs/skylive/overview.md`, `docs/skyspa/overview.md`,
and the design rationale in `docs/design/unified-app-builder.md`.
