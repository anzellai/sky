# Observability — tracing & spans (user guide)

> Live doc for the v0.16.x observability surface (telemetry primitives,
> Sky Console, hub federation).  For hub-specific deep-dives see
> [`history/v0.16.x-console/`](history/v0.16.x-console/).  Pre-v0.16 design notes are
> archived at [`history/archive/observability-design.md`](history/archive/observability-design.md).

Sky traces your app automatically. You get a useful trace tree with
**zero configuration and zero code** — and an opt-in API when you
want application-level spans.

## What you get for free

Every Sky.Live / Sky.Http.Server app, with no env vars and no
spans written, produces a trace per HTTP request:

```
GET /checkout                                  240ms   server span (root)
├─ session.load   store=redis                   12ms
├─ msg SubmitOrder                              180ms   the TEA update
│  ├─ db.query   "SELECT … FROM cart WHERE …"    40ms
│  ├─ db.exec    "INSERT INTO orders …"          85ms
│  └─ http POST  api.stripe.com/v1/charges       50ms   outbound, traceparent injected
└─ render        vnode-diff                       15ms
```

Auto-instrumented (Tier 1 — always on):

- HTTP request (server span, the root)
- `Db.query` / `Db.exec` / `Db.insertRow` / `Db.withTransaction`
- `Auth.login` / `Auth.register`
- `Http.get` / `Http.post` (outbound — also injects W3C
  `traceparent` so the downstream service joins the trace)
- `File.readFile` / `File.writeFile` / `File.append`
- Sky.Live Msg dispatch + `Cmd.perform` tasks

## Where the traces go

- **No config** → traces land in an in-process ring buffer.
  Open `/_sky/console` → **Traces** tab. No Jaeger, no collector.
- **`OTEL_EXPORTER_OTLP_ENDPOINT` set** → *also* exported OTLP to
  that collector (Tempo / Jaeger / Honeycomb / Datadog / Cloud
  Trace — anything that speaks OTLP).

The endpoint is a base URL. Sky keeps its path and appends `v1/traces`, as
the OpenTelemetry specification says: `https://otlp.example/otlp` sends
spans to `https://otlp.example/otlp/v1/traces`. (Before this, Sky kept only
the host and port of a value set through `Sky.Config.withTelemetry`, so a
collector behind a path saw no spans.) `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`
is a full traces URL and is used as given.

**OTLP metrics are pushed for the GPU tier signals only.** A
`Std.Ai.Serve` tier pushes its autoscale signals (`sky_ai_tier_*`,
`sky_ai_engine_*`) as OTLP/HTTP protobuf to `<base>/v1/metrics`, or to
`OTEL_EXPORTER_OTLP_METRICS_ENDPOINT`, on each 15-second scrape. The app's
own counters, gauges and histograms are not pushed: they stay on
`/_sky/metrics` and in the console. See
[ai/serve.md](ai/serve.md#the-signals-in-opentelemetry) for the metric names.

### The Console behind a strict Content-Security-Policy

The Sky Console at `/_sky/console` is a Sky.Live sub-app. It works behind a
reverse proxy that sends `script-src 'self' 'wasm-unsafe-eval'`, with no
hashes and no `'unsafe-inline'`. The page loads its client from
`/_sky/console/_sky/live.<hash>.js` and reads its session id and CSRF token
from a `<script type="application/json" id="sky-live-cfg">` block, which a
browser never executes. The fallback HTML shell (used only when the console
app is not linked in) loads `/_sky/console-shell.<hash>.js`. So an example
Caddy policy needs no Sky-specific entry:

```
header Content-Security-Policy "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'"
```

Without a proxy, set `SKY_CSP=strict` to make the app send an equivalent
policy itself. It never replaces a policy that the app already set. See
`docs/skylive/architecture.md`, "Content-Security-Policy".

### Who can open the Console in production

Under a production `ENV` the Console needs a login, chosen by
`SKY_CONSOLE_AUTH`:

- `token`: a login form that takes `SKY_CONSOLE_TOKEN`. In production it must
  be 32 bytes or more (`openssl rand -hex 32`), as must `SKY_ADMIN_TOKEN`,
  `SKY_CONSOLE_HUB_TOKEN` and `SKY_INGEST_TOKEN`, or the process refuses to
  start, naming the variable. A second factor is optional (v0.34.0): when
  the base32 secret `SKY_CONSOLE_TOTP_SECRET` is set, the token is followed
  by a 6-digit code from an authenticator app for that secret. Without the
  secret the token alone signs in. In production, a token console with no
  second factor is named under the `listening` line and is a low finding of
  `sky audit --posture`. We recommend `oidc` (below) or the TOTP secret:

  ```sh
  head -c 20 /dev/urandom | base32   # set this as SKY_CONSOLE_TOTP_SECRET
  ```

  Add the same secret to an authenticator app (most apps take it as a
  "setup key"), then restart.
- `oidc` (v0.34.0): sign in through an OpenID Connect provider. See
  [Sky Console access, roles and audit](#sky-console-access-roles-and-audit).
  `App.withConsoleOidc` in the code chooses it when `SKY_CONSOLE_AUTH` is
  unset.
- `app`: the app decides. `App.withConsoleAuth check` (or
  `Server.setConsoleAuth check` in a hand-written `Sky.Http.Server` app) reads
  the app's own session from the request and returns `Just` an identity for a
  user who may see the Console. Everything else, including `Err`, a panic and
  an empty `subject`, gets 403. See `docs/skyapp/overview.md`, "The Sky
  Console for your own admins".
- `off`: the Console is not mounted.

Before v0.26.1, `app` let every request in: the gate misread the check's
typed `Nothing` and `Err` as "allow", and a real check never ran because the
request it was given could not be converted to `Request`. An app that set
`SKY_CONSOLE_AUTH=app` on an earlier version had an open Console. Upgrade, or
switch to `token` until you do.

### Sky Console access, roles and audit

**OpenID Connect sign-in (v0.34.0).** The console signs people in through any
OpenID Connect provider with discovery (Google, Microsoft Entra ID, Okta,
Auth0, Keycloak):

```elm
app
    |> App.withConsoleOidc { issuer = "https://login.example.com", clientId = "sky-console" }
    |> App.withConsoleOperators [ "ops@example.com" ]
```

Register the redirect URI `https://<your host>/_sky/console/_oidc/callback`
at the provider (`SKY_PUBLIC_URL` names the host behind a proxy). A
confidential client's secret is `SKY_CONSOLE_OIDC_CLIENT_SECRET`; a public
client needs none. The hub, which has no code, reads
`SKY_CONSOLE_OIDC_ISSUER`, `SKY_CONSOLE_OIDC_CLIENT_ID` and
`SKY_CONSOLE_OPERATORS` (comma list). The flow is the authorization code
flow with PKCE (S256), with a random state and nonce in a signed cookie that
lives 10 minutes and works once. The console issues its cookie only after it
checks the ID token: the signature with a key from the issuer's JWKS
(RS256, RS384, RS512, PS256 to PS512, ES256, ES384; never `none` or an
HMAC), the issuer exactly, the audience (and `azp` when there are several),
the expiry and the issue time (60 s of skew), and the nonce. In production
the issuer must be `https`. Require MFA at the provider: the console trusts
the provider's sign-in.

**Roles.** A console identity is `operator` or `read-only`. A read-only
identity reads every tab, filter and search. An operator action needs the
operator role, checked on the request itself:

| Sign-in | Role |
|---|---|
| `token` (with its second factor when `SKY_CONSOLE_TOTP_SECRET` is set) | operator |
| `SKY_ADMIN_TOKEN` as a bearer, dev mode on loopback | operator |
| `app` (`App.withConsoleAuth`) | operator when the identity's `claims` has `role` = `operator`, else read-only |
| `oidc` | operator when the subject or the email is in `App.withConsoleOperators` (`SKY_CONSOLE_OPERATORS` when the code names none), else read-only |

**Operator actions.** The header's **Actions** link opens
`/_sky/console/_actions`: the identity, its role and the actions, each a
form. An action is a `POST /_sky/console/_action/<name>` with a form token
bound to the console cookie, from the same origin. A read-only identity gets
403 and a `Denied` audit event, and the action does not run. The actions:

| Action | What it does |
|---|---|
| `sessions.revokeAll` | ends every console cookie issued before now on this replica (yours too) |
| `ai.train.cancel` | cancels a `Std.Ai.Train` run (field `run`) |

**An audit event for every action.** Every console action writes a
`Std.Audit` event (`docs/security/audit-log.md`): `console.signIn` (with
the method, and `Denied` with the reason for a refused one),
`console.signOut`, `console.sessionEnded`, `console.view` for every page
view (with the query), `console.<Msg>` for every Msg a person sends the
console (`console.SelectTab`, `console.GlobalQuery`, with the arguments),
`console.api.read` for every API read by a browser or an operator tool, and
`console.action.<name>` for every operator action, allowed or denied. The
console's own loopback reads write no event: they read on behalf of the
person whose Msgs are recorded. The events go to the log `Audit.install`
names, else to stdout as JSON lines (v0.34.2; `SKY_AUDIT_PATH` names a
rotated file instead). Page views, API reads and the console's polling are
merged per session per five minutes, and refused sign-ins that carry a client
address per account and address per minute, each with a `count` detail
([security/audit-log.md](security/audit-log.md)). A sign-in, a page view or
an operator action whose event cannot be written does not go ahead (503).

**Idle timeout.** A console session with no page view, Msg or API read for
15 minutes ends, and the next request signs in again (PCI DSS 8.2.8).
`SKY_CONSOLE_IDLE_TIMEOUT` (whole minutes) may only shorten it. The
activity is kept per replica: a replica that has not seen the session counts
from the sign-in, so it fails closed.

### Where the Console's numbers come from

The embedded console reads the host app's telemetry from
`/_sky/console/api/*` over loopback (`SKY_PARENT_URL`, seeded from the listen
port). Those endpoints admit the in-process console only by a per-boot
internal token the host mints (`SKY_CONSOLE_INTERNAL_TOKEN`), sent as a
Bearer; an operator tool uses `SKY_ADMIN_TOKEN`; a browser uses the console
login cookie. A read that fails is shown under the header as "Telemetry read
failed: …", and the header says "waiting for telemetry" until the first read
arrives. Before v0.25.20 the console never sent the internal token: with
console auth on (`SKY_CONSOLE_AUTH=token` or `app`, and always under
`ENV=production`) every read was refused, the failure was not shown, and the
header stayed on "Sky — · dev · uptime 0s".

The header's version, commit and build time (the build identity) are automatic.
You set nothing, and your CI sets nothing. `sky build` writes them into
generated Go source (the `sky-out/skybuildinfo/` package), not into linker
flags, so any `go build` of `sky-out/` carries them: the one `sky build` runs, a manual
cross-compile (`CGO_ENABLED=0 GOOS=linux go build .`), a Dockerfile or a custom
CI step. The same values are served at `/_sky/buildinfo`:

```json
{"commit":"4832428108f7","builtAt":"2026-09-21T14:13:20Z","skyVersion":"v0.34.0","goVersion":"go1.26.1","source":"ci:GITHUB_SHA"}
```

The identity is resolved once, at the project root (the directory with your
`sky.toml`), and every server leg of the build (the backend of a `web:app`
split, a Std.App target) embeds the same values. A Sky.Spa wasm client links a
constant stamp instead: nothing in the browser reads it, and a per-commit value
would change the client's bytes and its hashed file name on every commit.

- **Commit**, first match wins: `SKY_BUILD_COMMIT` (optional override, source
  `override`); `git rev-parse HEAD` in the project directory or any parent
  (source `git`); the commit variable your CI sets by default (`GITHUB_SHA`,
  `CI_COMMIT_SHA`, `BITBUCKET_COMMIT`, `CIRCLE_SHA1`, `BUILDKITE_COMMIT`,
  `GIT_COMMIT`, `SOURCE_VERSION`, `COMMIT_SHA`, `VERCEL_GIT_COMMIT_SHA`,
  `RENDER_GIT_COMMIT`, `CF_PAGES_COMMIT_SHA`, `DRONE_COMMIT_SHA`,
  `TRAVIS_COMMIT`, `SEMAPHORE_GIT_SHA`, `BUILD_SOURCEVERSION`; a value that is
  not a hex commit id is skipped; source `ci:<VAR>`); else a content identity
  `src-<12 hex>` over the project's source tree, `sky.toml` and `sky.lock`
  (source `content`). A commit id is shortened to 12 characters.
- **Built at** (RFC 3339 UTC): `SKY_BUILD_EPOCH` (optional override, Unix
  seconds); the commit time of `HEAD` when git resolves; else the newest
  modification time of the source inputs. `git archive HEAD | tar -x` gives
  every file the commit time, so an archive build reports its commit time.
  It is never the wall clock, so a rebuild of unchanged sources writes the same
  file and Go links nothing again.
- **Sky version**: the compiler's release version (`v0.34.0`): the
  `[workspace.package] version` in `rust/Cargo.toml` it was built from, also
  for a compiler built from source.
- **Source**: where the commit came from, as above. `ldflags` means a user's own
  `-ldflags "-X sky-app/rt.buildCommit=..."` set it. Such an `-X` value
  (`buildCommit`, `buildAt`, `skyVersion`) still wins over the generated stamp,
  field by field.

The console login cookie is signed with a key derived from
`SKY_CONSOLE_TOKEN` alone, so every process that shares the token accepts it:
two upstream slots, the old and new process of a redeploy, replicas.

The console sign-out (`/_sky/console/_logout`) revokes the cookie on the
server, and an open console tab that uses it stops at once. The revocation
list is in process memory, so with several replicas it covers only the
replica that served the sign-out. A copy of the cookie stays valid on another
replica until it expires (at most 4 hours). To end every console cookie on
every replica at once, rotate `SKY_CONSOLE_TOKEN`: the cookie key is derived
from it, so every cookie signed with the old key is refused.

### Sky Console controls

Every control of the console, what it does and what it reads. The embedded
console (`/_sky/console`) and the hub console (`sky console-serve`, at
`/console/`) share one source (`sky-bundled/console`). In the embedded console
every read is a `GET /_sky/console/api/*` to the host app; in the hub it is a
direct SQLite read. Either way **the server applies the range, the searches,
the level toggles and the session pivot over its whole store, before its row
limit** (v0.27.8). The console used to filter the newest 200 log lines (100
spans) in the view, so the wider ranges showed the same rows and a search
missed everything older.

| Control | Where | What it does | Msg | Read / parameters |
|---|---|---|---|---|
| Tab buttons (Overview, Metrics, Logs, Traces, Errors, Analytics, AI) | every page | shows the tab, reads its data at once, puts `tab=` in the URL | `SelectTab` | the tab's endpoint |
| Range chips (15m, 1h, 24h, 7d, All) | Logs, Traces, Errors, Analytics | narrows the tab to the range, reads it again at once, puts `range=` in the URL (24h is the default and is left out) | `SelectRange` | `range=15m\|1h\|24h\|7d\|all` |
| Search box (global) | Logs, Traces, Errors | case-insensitive search: logs by message, route, request id, session, subapp, error; traces by span name or trace id (whole traces kept); errors by message | `GlobalQuery` | `q=` |
| Level toggles (DEBUG, INFO, WARN, ERROR) | Logs | shows only the levels left on; debug is off by default; all off shows nothing | `LogFilterToggleLevel` | `level=info,warn,error` (absent when all four are on, `none` when all are off) |
| Logs search box | Logs | a second search term, ANDed with the global one | `LogFilterQuery` | a second `q=` |
| Session badge (first 8 characters of a session id) | Logs row | shows only that session's lines | `LogFilterPickSession` | `session=` |
| Trace badge (`trace <id>`) | Logs row | opens Traces searched for that trace id, found however old it is | `PivotToTrace` | `q=<trace id>` on `/traces` |
| clear | Logs | resets the levels, the Logs search and the session pivot | `LogFilterClear` | as above |
| Traces search box, clear | Traces | searches span names and trace ids; clear empties it | `TraceFilterQuery` | a second `q=` on `/traces` |
| Service chips, service cards, "All services" | hub: every tab | scopes every read to one service, puts `service=` in the URL | `SelectService` | the reader's service filter |
| Auto-refresh | every tab | reads the active tab again every 3 s (Logs 1.5 s, Errors 5 s) | `Tick` | the tab's endpoint |
| Outcome chips (All, Failed) | AI, recent model calls | shows every call, or only the failed ones, and puts `calls=failed` in the URL | `AiShowFailed` | `calls=failed` on `/ai` |
| Slot chip (`slot <name>`), All slots | AI, slots | shows only that slot's calls (the slots stay listed), puts `slot=` in the URL; All slots clears it | `AiPickSlot` | `slot=` on `/ai` |
| Eval run row (`eval <suite>`) | AI, eval runs | opens the run's cases (each verdict and reason) and its gate failures, puts `eval=<digest>` in the URL; a second click closes them | `AiOpenEval` | none (the run is already read) |
| Sign out | header, token and OIDC modes | ends the console session (`/_sky/console/_logout`) and shows the sign-in form (OIDC: a signed-out page) | link | |
| Actions | header, embedded console | opens the operator actions page (`/_sky/console/_actions`), which shows the identity and its role | link | |

A failed read shows a red "Telemetry read failed: …" bar under the header; the
next good answer from the same read clears it. Every list has an empty state
("No log entries match the current filter.", "No traces match the filter.",
"No errors recorded — nice work.", "No events captured yet.").

Overview, Metrics and AI are process snapshots, so they show no range chips; the
Analytics and AI tabs have no text search. The URL carries `tab`, `range`, `q`,
`service`, and on the AI tab `calls`, `slot` and `eval`: a console link opens on the state it names, through the sign-in form
when there is one (the form returns to the link). "Sign out" shows only under
`SKY_CONSOLE_AUTH=token`: in dev mode there is no sign-in, and under `app` the
app's own sign-in admits the user again, so they sign out of the app.

The console does not record itself. Its own Msg dispatches, `Cmd.perform`
tasks and the spans they open (its loopback reads included) are not written to
the telemetry it shows. Before v0.27.8 an open console tab added about one
`msg_dispatch GotLogs` line a second to the host app's 10k-line log ring, and
its own spans and `sky_live_msg_*` series to the Traces and Metrics tabs.

The **AI** tab (v0.28.0) reads `/_sky/console/api/ai`: the `Std.Ai` slots the
process resolved (each setting with its source, `env`, `code` or `default`;
a key shows as `(secret)` and a URL as scheme, host and port), its local
engines, its last 200 model calls (slot, kind, outcome, latency, token counts)
and the last 50 `Std.Ai.Eval` runs (this process's, and the newest ones in the
app's database, read when the tab asks, so a `sky ai eval` run in CI or a
terminal appears too; each run says `process` or `database`), and the model
registry: each
`Std.Ai.Registry` model the process read or changed, with its aliases, and on
a click (`model=<name>` in the URL) its versions, alias log and eval history.
A Training section lists the `Std.Ai.Train` runs the process touched and the
runs under `.sky/ai/runs`: each with its status, its step of the total, its
latest loss and eval loss, its relaunches (and the step it resumed from), its
last checkpoint, the version it registered, the error of a failed or cancelled
run, and a small loss curve (at most 200 points). A run on Vertex AI also
shows its job's state and its spend against its budget. A row holds no
dataset text. A "GPU tiers" section shows each `Std.Ai.Serve` tier the
process runs: whether it is ready, the adapters it holds, the requests in
flight, the loads and unloads, and vLLM's running and waiting requests and KV
cache use. The tier also answers `/metrics` in Prometheus text
(`sky_ai_tier_*`, `sky_ai_engine_*`, see [`ai/serve.md`](ai/serve.md)).
The rings hold no prompt, no answer and no secret. The hub has no AI data, so its AI tab is empty. Guide:
[`ai/local.md`](ai/local.md#in-the-sky-console).

`scripts/console-controls-e2e.sh` operates every control above in Chromium and
WebKit, against the embedded console in production shape (token sign-in,
strict CSP, the app and the browser in a non-UTC time zone), in dev mode, and
against the hub, and asserts the rows, the URL, the read's parameters and the
server's answer. It runs in the release gate (`gate-web`) and the nightly.

### Watching the hub itself

The console hub is a collector, so the usual question — "is anything being
lost?" — has to be answerable *about the hub*, not only about the apps pushing
into it. Its HTTP surface:

| Endpoint | Auth | What it is for |
|---|---|---|
| `POST /v1/traces`, `/v1/metrics`, `/v1/logs` | bearer (`token`/`app` modes) | OTLP ingest |
| `GET /_hub/healthz` | open | liveness — reveals nothing beyond "up", so probes reach it without a token |
| `GET /_hub/readyz` | open | 503 while the store is not ready |
| `GET /_hub/metrics` | bearer | the hub's own counters, Prometheus text exposition |

`/_hub/metrics` reports `sky_hub_items_inserted_total` and
`sky_hub_items_dropped_total`. The second is the one to alert on: the hub drops
at its queue boundary when the batcher falls behind the receiver, and a drop is
the one event it cannot recover from. A saturated burst also writes one warn
line per minute naming the cap and the count, but a log line is not a rate — the
counter is what a dashboard can graph and an alert can fire on.

It is auth-gated where the two probes are not, because ingest volume and loss
are operational facts about the deployment while liveness is not. Under
`auth = "off"` the gate is a pass-through, so a single-operator hub scrapes it
with no configuration.

## Opt-in: application-level spans

When you want a named, logical span that groups the auto-spans
underneath it, use `Std.Trace`:

```elm
import Std.Trace as Trace

checkout : Cart -> Task Error Receipt
checkout cart =
    Trace.span "checkout"
        (reserveStock cart
            |> Task.andThen chargeCard
            |> Task.andThen issueReceipt)
```

The `db.*` / `http.*` spans opened inside `reserveStock` /
`chargeCard` / `issueReceipt` nest under `checkout` in the trace.

| Function | Type | Use |
|---|---|---|
| `Trace.span` | `String -> Task e a -> Task e a` | Wrap a Task in a named span. Value flows through untouched. |
| `Trace.event` | `String -> Task Error ()` | Mark a point in time on the current span ("cache miss", "retry"). |
| `Trace.attr` | `String -> String -> Task Error ()` | Annotate the current span (`sky.trace.<key> = <value>`). |

## What is captured — and what is not

Captured (OTEL semantic conventions):

- `http.route` / `http.method` / `http.status_code`
- `db.system` / `db.operation` / `db.statement` — the
  **parameterised** SQL (`WHERE id = $1`)
- `sky.session.store` / `sky.session.op`
- `sky.msg` — the Msg constructor name
- error status + `exception.*` on failure

**Never** captured (hard default — not a config knob):

- Passwords, tokens, secrets
- SQL bind *values* (PII risk)
- Request / response bodies
- Session contents
- Userinfo and fragments of outbound URLs

By default, and with the overrides below:

- Query strings of request and outbound URLs
- Raw path segments that can hold data (IDs, tokens, emails, postcodes)
- The full client IP address

### Request paths, query strings and client addresses

A path or a query can carry a token or personal data (`/reset/<token>`,
`/postcodes/<postcode>`, `?key=<API key>`). The runtime records them by these
rules in server spans (`http.target`, `url.path`, the span name), metric and
trace route labels, the access log, panic reports, `Middleware.withLogging`
and Std.Analytics page views:

- **The route template when one is known.** A Sky.Live route records
  `/reset/:token`, a `Server.get "/blog/:slug"` route records `/blog/{slug}`.
  An in-process sub-app records its own templates, with its base path.
- **Otherwise each path segment is checked.** A segment is kept when it is a
  letter followed by up to 31 letters, `_`, `.` or `-`, or an API version
  (`v1`, `v2beta`). Any other segment becomes `:redacted`, so
  `/reset/3f9a77c2` is recorded as `/reset/:redacted`.
- **A route label with no template is one segment.** The span name,
  `http.route` and the metric `route` label take the first path segment by
  the same rule, so a 404 on `/Abc123Token` is recorded as `/:redacted`.
  Every unrouted path that looks like data lands on that one label, so the
  metric series stay bounded.
- **No query string.** Only the keys you allow are kept, with their values.
- **Outbound URLs** (`Http.get`, `Http.post`, `Http.request`) record
  `url.full` (and `http.url`) as scheme, host, port and the redacted path,
  without the query string or userinfo, plus `server.address` and `url.path`.
  The text of a transport error (`Get "https://…": connection refused`)
  carries the same redacted URL, so a key in a query never reaches an `Error`
  or a log.
- **The client IP is anonymised** by the rule Std.Analytics uses: the last
  IPv4 octet and the last 80 bits of an IPv6 address are zeroed
  (`net.peer.ip`, `client.address`).

Recording more is code only (v0.33.0). The builder sets the value. The env
may only narrow it: the narrower of the two wins, and an env value that asks
for more is logged once and ignored:

| Setting | Builder | Env | Default |
|---|---|---|---|
| Query keys kept with their values | `Sky.Config.withTelemetryQueryKeys [ "page", "sort" ]` | `SKY_TELEMETRY_QUERY_KEYS` keeps only the keys both name; ignored with no code list | none |
| Raw path (`UrlPath`) or path and query (`UrlFull`) | `Sky.Config.withTelemetryUrl Sky.Config.UrlPath` | `SKY_TELEMETRY_URL=redacted` or `path` narrows it; a wider value is ignored | `UrlRedacted` |
| Full client IP | `Sky.Config.withTelemetryClientIp Sky.Config.IpFull` | `SKY_TELEMETRY_CLIENT_IP=anonymised` narrows it; `full` is ignored | `IpAnonymised` |

```elm
config : Config.Config
config =
    Config.default
        |> Config.withTelemetryUrl Config.UrlPath
        |> Config.withTelemetryQueryKeys [ "page", "sort" ]
```

The client IP is the address `Server.clientIp` returns: a forwarded address
counts only from a proxy named with `App.withTrustedProxies`
([trusted proxies](sky-toml.md#trusted-proxies-and-the-client-address--appwithtrustedproxies-v0330)).

**Stated exception: the exporter and Std.Ai endpoints stay env-first.** The
OTLP variables (`OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_*`) and the Std.Ai slot
variables (`<PREFIX>_AI_<SLOT>_*`, `docs/ai/local.md`) name WHERE data goes,
not what it holds, and the operator sets them per deployment, so the
operator env wins over the code there. They never widen what is recorded.

**The Sky Console auth audit log is an intended exception.** Its
`console.auth` lines (`console.auth.allowed`, `denied`, `revoked` and
`timeout`) record the full peer address in `remote` (`203.0.113.77:41000`)
and the client address in `client` (`Server.clientIp`'s rule), unanonymised. A security audit log must name who
tried to open the console. The `path` on these lines is only ever a `/_sky/`
console path. A request on any other path records `/_sky/:not-console`, never
its raw path.

## Sampling

| Mode | Default |
|---|---|
| dev (`ENV` unset / dev / local) | 100% |
| serverless | 100% |
| production | 5% (interim — a rate-limited head sampler lands in a later release) |

Override with `OTEL_TRACES_SAMPLER_ARG=<0.0–1.0>`.

**Inbound `traceparent` cannot override the sampling rate.** The header is
unauthenticated wire input, and with a plain parent-based sampler any client
sending `sampled=01` forced 100% sampling (export volume and span-ring churn
dictated by the client, at zero cost to it), while `sampled=00` let a client
suppress tracing of its own requests. Sky therefore applies the configured
ratio to *remote* parents in both directions: trace **continuity** is
preserved — the inbound trace-id is adopted and propagated onward, so a
collector that saw the upstream spans can still join them — but the local
sampling **decision** is Sky's own. In-process (local) parent spans keep
inheriting, so trace trees never fragment inside one process.

Deployments behind a trusted head-sampling gateway — where the parent decision
is made by infrastructure the operator controls, not by the public client —
opt back in in code, in the app's `config`:

```elm
config =
    Config.default |> Config.withTelemetryTrustRemoteSampling
```

There is no environment variable for it (v0.33.0): `SKY_TRACE_HONOR_REMOTE_PARENT`
is no longer read, because it turned this protection off from the
environment alone.

## Environment variables

| Env | Default | Meaning |
|---|---|---|
| `OTEL_EXPORTER_OTLP_ENDPOINT` | (unset) | Export OTLP here in addition to the in-process ring. A base URL: its path is kept and `v1/traces` (or `v1/metrics`) is appended. |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` / `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT` | (unset) | The full URL for one signal, used as given. Wins over the base. Metrics are the GPU tier signals only. |
| `OTEL_EXPORTER_OTLP_PROTOCOL` | (unset) | `grpc` disables OTLP export with a warning: Sky sends HTTP/protobuf only. An endpoint on port 4317 does the same. |
| `OTEL_TRACES_SAMPLER_ARG` | (mode default) | Fixed sample fraction `0.0–1.0`. |
| `SKY_SERVICE_NAME` / `OTEL_SERVICE_NAME` / `K_SERVICE` | `sky-app` | `service.name` the backend groups by, first set wins. Traces, the GPU tier metrics and the console hub envelope carry the same one. |
| `OTEL_EXPORTER_OTLP_HEADERS` | (unset) | Comma-separated `k=v` headers (auth tokens for managed collectors). `OTEL_EXPORTER_OTLP_TRACES_HEADERS` / `_METRICS_HEADERS` add per-signal headers that win on a clash. |
| `SKY_CONSOLE_DB_PATH` | (unset) | When set, dual-writes every log / metric / span to the SQLite file at this path so the bundled console mini-app can render history beyond the 10 k-line / 1 k-span in-RAM caps. WAL mode, 24 h log/span retention, 7 d metric retention. Unset keeps the pure in-RAM path. |
| `SKY_TELEMETRY_AGGREGATION_WINDOW` | `0` (off) | A Go duration (e.g. `10s`). When `> 0`, **counter** metric rows are coalesced within the window: only the last cumulative value per `(name, labels)` is persisted, so a busy app writes one row per counter per window instead of one per interaction. Lossless for rate/delta reads — only sub-window time-resolution is lost. **Gauges are never coalesced** (intra-window peaks would be lost); histograms have their own knob below. Off by default because it changes the persisted-row resolution the remote a private deploy platform console sees; `10s` is the recommended production value on a busy Sky.Live app. |
| `SKY_TELEMETRY_DB_CAPACITY` | (unset) | Operator-declared database capacity in human units (`100GB`, `1.5TB`, `512MB`, `100GiB`, or a bare byte count). The size report warns when the whole database exceeds 90% of it — the only "near full" signal available for a **remote** database, whose host disk the app cannot see. Unset → size + growth reported, no capacity danger flag. A malformed value logs one warning and disables the check (never silently). See "Database size report". |
| `SKY_TELEMETRY_HISTOGRAM_AGGREGATION_WINDOW` | `0` (off) | A Go duration, **separate** from the counter window. When `> 0`, a histogram series is persisted once per window as cumulative OpenMetrics rows — `<name>_bucket{le=…}`, `<name>_bucket{le="+Inf"}`, `<name>_sum`, `<name>_count` — instead of one raw row per observation, cutting a busy histogram from thousands of rows/window to ~`buckets+3`. **This is a lossy, bucket-resolution change, and a breaking one for readers of the raw rows** — today a persisted histogram row carries the *raw full-precision observation*, so a reader can compute exact quantiles / max; bucket rows give only bucket-interpolated quantiles (`_sum`/`_count`, hence the mean, stay exact). It is a **separate opt-in** precisely because the out-of-repo deploy platform console reconstructs from per-observation rows: enable it only with a reader that understands cumulative `_bucket`/`_sum`/`_count` rows (and Prometheus-style counter-reset handling across restarts). The in-repo console is unaffected (it reads the in-RAM snapshot). Note the crossover: it only *reduces* rows above ~`buckets+3` observations/window — a sparse histogram (one observation per window) writes more rows, not fewer. |

Each of the four `SKY_TELEMETRY_*` storage settings above also has a
`Sky.Config` builder — `withTelemetryAggregationWindow` (Int seconds),
`withTelemetryHistogramWindow` (Int seconds), `withTelemetryDbCapacity`
(`Bytes`/`Megabytes`/`Gigabytes n`), and `withTelemetrySynchronousCommit`
(`Bool`) — so an app can set them in its `config` binding. The env var always
**overrides** the builder (operator env > withX > default); if you set neither,
the safe default applies. Set the builder for a value your app should ship with,
the env var to let a deployment override it.

## Database size report

**On startup and then hourly**, the runtime measures its database and emits one
structured `telemetry.storage_size` log event (a *log*, never a metric row — the
measurement never feeds the table it measures). The startup reading gives an
immediate baseline: an already-large or already-near-full database is visible the
moment the app boots, not a minute later. It reports:

- **Per-table telemetry bytes** — `telemetry_log`/`telemetry_metric`/`telemetry_span`
  (Postgres, and SQLite when the `dbstat` vtable is present; else omitted).
- **`db_total_bytes`** — the *whole* database (app + sessions + telemetry), so you
  see total consumption, not just the telemetry tables.
- **`growth_bytes_per_day`** — projected from the previous reading.
- **Free space + a danger flag**, tiered by where the database lives:

| Database | Free space | Danger flag |
|---|---|---|
| **SQLite** / **embedded Postgres** / same-server (the app can reach the files) | `fs_free_bytes` + `fs_total_bytes` | **disk nearly full** — free below 10% of the volume |
| **External / remote Postgres** | unknown (can't see another machine's disk) | **only if you declare a capacity** — see below |

For a remote database the runtime cannot see the server's disk, so the danger
flag comes from an operator-declared quota: set **`SKY_TELEMETRY_DB_CAPACITY`**
(human units — `100GB`, `1.5TB`, `512MB`, `100GiB`, or a bare byte count) and the
report warns when the whole database exceeds 90% of it. Unset → the remote report
gives size + growth with no danger flag (honest — no invented warning). A capacity
is honored on the local tiers too, as an extra quota alarm alongside the disk-free
one. A malformed value logs a one-shot warning and disables the check — it never
silently drops the protection you thought you set.

This is the only real measurement of database size; every figure in the perf docs
before it was arithmetic.

## How analytics and telemetry reach the database

Both sinks write the same way, and it is deliberately not the way the app's
own data is written.

**Batched behind a single writer.** An event does not become an `INSERT`. It is
marshalled on the goroutine that emitted it, put on a bounded queue, and
written by one flusher goroutine as a multi-row `INSERT` when the batch fills
(256 rows for analytics, 128 for telemetry) or when the flush interval expires
(250 ms / 200 ms) — whichever comes first.

The reason is that each sink used to pay a transaction, and therefore an fsync,
per event, on the request goroutine. That is a ceiling set by the disk rather
than by the code, and it put the disk on the request path: a page view is
tracked while the page renders, so a stalled analytics store showed up as a
slow page. Measured against a live PostgreSQL, 2000 analytics events cost 2000
statements and ~17 k events/s row-at-a-time, and 16 statements and ~172 k
events/s batched.

**Events can be dropped, and drops are counted.** The queue is bounded (4096
for analytics, 1024 for telemetry). When it is full the incoming event is
dropped rather than blocking the caller, because blocking would apply a stalled
disk's back-pressure to every request handler — analytics must never be able to
take the app down. Dropping is correct for this data; dropping *silently* is
not, so drops increment `sky_analytics_events_dropped_total`, are warned about
once per process with a running total, and are visible at `/_sky/console`.

Three things count as a drop, and the counter covers all three: an event
rejected by a full queue, a **batch that failed to persist** (it is not
retried, so those events are lost), and an event emitted after the shutdown
drain has finished. A store that is *down* therefore raises the counter just as
a store that cannot keep up does — the two used to be distinguishable only by
the second leaving the counter at zero, which is the wrong way round for the
series an operator alerts on.

To tell the two apart, read `sky_analytics_write_failures_total` alongside it.
Rising drops with **zero** failures is back-pressure: the store is up and
cannot keep up — check its disk or its server. Rising drops **with** failures is
an outage: the writes are being rejected, and the most recent error is in the
`analytics.write_failed` log line. Both counters are republished on every flush
attempt, including the failing ones.

The policy is **drop-newest**. Drop-oldest would cost a lock on the hot path to
buy a property this data does not want: under sustained overload it discards the
beginning of an incident, which is the part that explains it, and leaves the
retained window with a hole in it rather than a contiguous prefix.

**The queue is flushed on shutdown.** Both writers register a shutdown hook, so
a deploy does not lose the events still queued — without that, a buffered writer
loses the last fraction of a second of data on *every* deploy, which is a
silent, recurring, correlated loss rather than a random one. Under `sky db
provision --embed` the hooks run in the supervisor's drain phase, strictly
before PostgreSQL is stopped.

An unclean kill — SIGKILL, an OOM, a crash — does not run hooks, so it loses up
to one flush interval of events. That is the bound the interval is chosen for.

**Reads see queued writes.** The console's Analytics tab, `Analytics.openStore`
and `Analytics.erase` all drain the queue before they read. For `erase` that is
a compliance property rather than a freshness one: a right-to-erasure request
that deleted the rows on disk while the same subject's events sat in the queue
would re-materialise them a moment later.

### The Analytics tab shows a window, and says so

**Every figure on the console's Analytics tab covers the selected range (at
most the last 30 days; "All" is the 30 days) and at most the newest 20,000
events in it** — total events, identified users, events
by name, the recent stream, and the per-currency revenue rollup. The tab labels
each panel with its window (`· last 30 days`, `· last 15 minutes`), carries a scope note above the
stat cards, and renders revenue as `≥` when the row cap was reached, because a
windowed number under an all-time label is a wrong number rather than a fast
one. The bounds are `consoleAnalyticsWindow` and `consoleAnalyticsRowCap` in
`runtime-go/rt/console_analytics.go`.

They are bounds and not conveniences. The tab runs on a connection from the
pool it **shares** with the Sky.Live session store, and the analytics read
paths sit deliberately outside the write semaphore, so an unbounded query here
competes with session reads on the request path — the observability surface
degrading the thing it observes. The revenue rollup was the worst of them:
`SELECT props FROM analytics_events WHERE props IS NOT NULL`, no window, no
limit, no usable index, plus a `json.Unmarshal` per row in Go, on every load of
the tab.

For an all-time figure or a different window, query the store directly —
`Analytics.openStore` hands back a `Std.Db` handle over the same table, and a
deliberate report is the right place for a scan that costs a scan.

`analytics_events` is indexed on `ts`, `event`, `anonymous_id` and `user_id`.
The last two also carry `Analytics.erase`: the right-to-erasure `DELETE`
matches on both subject columns, and without them it was a full table scan
holding the write lock — on a busy store, slow enough to time out, and a
timed-out erasure is an erasure that did not happen. `analyticsSchemaStmts` is
the only migration analytics has, and it runs `CREATE INDEX IF NOT EXISTS` on
every open, so an existing store gains the two indexes on its next boot. The
gates are `console-analytics-queries-are-bounded` and
`erasure-path-uses-an-index`.

### `synchronous_commit` is off for these two sinks

On PostgreSQL both writers run their flush inside a transaction that has asked
for `synchronous_commit = off`. PostgreSQL then acknowledges the commit once
the WAL record is in memory, without waiting for it to reach durable storage.

This does **not** risk corruption and does not relax atomicity or isolation. A
crash cannot leave a torn row or half a batch. What it risks is exactly one
thing: a crash of the *server* can lose the last few hundred milliseconds of
committed telemetry. For data the app already drops under queue overflow by
design, paying an fsync per batch to protect it is spending write throughput on
the wrong thing.

It is applied with `SET LOCAL`, inside the transaction, so it reverts when the
transaction ends and cannot reach the next user of a pooled connection. It is
never set cluster-wide: `sky db provision` refuses to put it in
`postgresql.conf`, because there it would silently weaken durability for the
app's own data too.

Set `SKY_ANALYTICS_SYNCHRONOUS_COMMIT=on` / `SKY_TELEMETRY_SYNCHRONOUS_COMMIT=on`
if you want these sinks fully durable.

### Connections: one pool per database, not one per subsystem

A Sky process opens a pool for the app's own `Db.connect`, and one each for
analytics, the Sky.Live session store and telemetry. When those resolve to the
same connection string — the normal case under one `DATABASE_URL`, and always
under `--embed` — the three runtime pools share a single `*sql.DB`, so the
server sees one set of connections rather than three.

The app's own pool stays separate, by design: on PostgreSQL it uses pgx's simple
query protocol so that apps written against SQLite (which bind stringified
integers) keep working, and a pool can only have one query exec mode.

Sharing does not remove the isolation separate pools gave. Analytics and
telemetry each carry a concurrency cap, and the shared pool is sized as the
session store's own pool *plus* those caps — so however hard the background
writers work, the request path can still obtain everything it could before.

If you point a sink at a different database, it gets its own pool, and the
cluster sizing assumes that worst case: the `max_connections` Sky generates
covers the app's pool plus **what each runtime consumer actually asks for** —
the shared size for analytics and the session store, telemetry's own fixed
four — doubled for the restart-overlap window, plus the superuser and operator
slots. It is not one "aux pool size" multiplied by the number of consumers;
that under-counted by ten backends on a single-core host, and by four at eight
cores, which made the restart-overlap claim printed into the generated
`postgresql.conf` false at every core count.

That arithmetic lives in `runtime-go/rt/db_pool.go` and is mirrored — under a
gate, not a comment — by `rust/crates/sky/src/db_pool_sizing.rs`, which sizes
clusters before any Go has run.

### Retention

Old rows are deleted on a schedule: analytics on the window given by
`SKY_ANALYTICS_RETENTION` (unset keeps everything), telemetry at 24 h for logs
and spans and 7 d for metrics.

**A failed prune cycle costs the cycle, never the pruner.** Both pruners
(`analyticsPruneOnce` in `runtime-go/rt/analytics_store.go`,
`persistence.pruneCycle` in `runtime-go/rt/telemetry/persist.go`) recover
per cycle and log what they caught — a `warn` on `analytics.retention_prune_
panicked` / `analytics.retention_prune_failed`, and `telemetry persistence
prune panicked` / `… prune failed` on the telemetry side. Each was previously
missing one half of that: the analytics pruner recovered around its whole
ticker loop, so the first panic ended retention for the process lifetime and
discarded every `Exec` error on the way; the telemetry pruner checked its
error but had no recover at all. Both failure modes are silent, and both end
with an event table that grows without bound. If you see one of these warns
repeating hourly, the store is refusing writes — check permissions and the
lock timeout; the table is still growing while it repeats. The gates are
`analytics-retention-survives-a-panic` and
`analytics-prune-errors-are-reported`.

On PostgreSQL these are `DELETE`s, which leave dead tuples for autovacuum to
reclaim. Declarative range partitioning with retention by `DROP` of whole
partitions — instant, and no vacuum debt — is the right shape for append-only
event tables and is **not** implemented yet. It is not a drop-in change:
`analytics_events` and `telemetry_log` carry a `BIGSERIAL PRIMARY KEY`, and
PostgreSQL requires the partition key to be part of every unique constraint, so
the primary key would have to become `(id, ts)`; an existing table has to be
renamed, recreated partitioned, copied and dropped, which is a data migration
running at app startup under a lock; partitions have to be created ahead of
time by a maintenance task, because a write that creates its own partition
takes a lock on the parent; and SQLite has no declarative partitioning at all,
so the two dialects would stop sharing a schema. Until that migration is
written and gated, the schema stays unpartitioned on both backends rather than
diverging silently.
