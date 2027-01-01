# CLAUDE.md — Sky Language Project

> **Entry point for Claude Code.** The coding guide for this project lives in
> **[AGENTS.md](AGENTS.md)** — it's agent-agnostic (Claude, Copilot, Cursor,
> Codex, …) and is imported below. Read it before writing any Sky.
>
> Keep AGENTS.md as the single source of truth; this file only exists so Claude
> Code picks the guide up automatically. `sky doc <Module>` is the live stdlib
> API (never drifts — generated from source); prefer it over any hand-copied
> table.
>
> Upgrading a project to a new Sky minor? Each migration guide lists every
> change, old code and new code, as loud, loud at run time or silent:
> https://github.com/anzellai/sky/tree/main/docs/migration (`v0.27.md`,
> `v0.28.md`, `v0.29.md`, `v0.30.md`, `v0.31.md`, `v0.32.md`, `v0.33.md`,
> `v0.34.md`, `v0.35.md`). In v0.35.0 `compare` returns Elm's `Order`
> (`LT | EQ | GT`, no import) and `List.sortWith` takes an `Order` comparator:
> `List.sortWith (\a b -> compare a.age b.age) people`.
> What a version number promises, and which modules are experimental:
> https://github.com/anzellai/sky/blob/main/docs/policy/stability.md.
> Numeric instantiation and function application follow the rules in
> https://github.com/anzellai/sky/blob/main/docs/language/types.md.
> Task execution and tuple discard rules are in
> https://github.com/anzellai/sky/blob/main/docs/language/syntax.md.

## Response style (INVIOLABLE)

Every response to the user, and every agent report, follows these rules.

1. Write in ASD-STE100 Simplified Technical English. Keep each sentence short.
   Put one idea in each sentence. Use the active voice. Use the present tense
   where you can. Use common, approved words.
2. Use British English spelling. For example, write behaviour, colour, organise,
   licence, and whilst.
3. Use plain punctuation. Do not use em-dashes, en-dashes, semicolons, or emoji.
   Use full stops and commas.
4. Do not use filler or marketing words. For example, do not write robust,
   seamless, leverage, delve, comprehensive, powerful, or effortless. State the
   fact plainly.

This rule governs prose in chat and in reports. It does not change code, code
comments, identifiers, or quoted output.

@AGENTS.md

For scrolling from an update, follow the `Std.Nav` guidance in AGENTS.md.
Use its typed post-render commands for forms and RPC answers.

## Claude Code — operational notes

Everything about *writing* Sky is in AGENTS.md. This section covers only what
Claude Code has to do differently because it runs commands in a session.

### `sky db start` leaves a process running after the command exits

With `[database] embedded = true`, the cluster's lifetime follows the verb:

- **`sky run` / `sky watch` are ephemeral** — they start this project's cluster
  and stop it when they exit (ref-counted, so two concurrent runs don't stop
  each other's database). Nothing to clean up.
- **`sky db start` is persistent** — it starts the cluster in `.skydata/pg/` on
  a unix socket and *returns*, leaving it up until `sky db stop`. That is the
  point (it's the mode for running `./sky-out/app` repeatedly), but it means the
  usual "the command finished, so nothing of mine is running" assumption is
  wrong here.

So: check with `sky db ps` (this project) or `sky db ps --all` (every cluster on
the machine) rather than assuming; and stop what you started with `sky db stop`
before declaring a task done, unless the user is going to keep working against
it. Never `pkill postgres` — a machine can carry one cluster per project and the
user may have a system PostgreSQL of their own, and `sky db stop` already
targets exactly this project's.

### Don't run `sky db provision` speculatively

`sky db provision --embed` fetches a PostgreSQL bundle over the network and pins
it; `--shared` provisions against a host cluster. Both are deliberate,
side-effecting acts an operator makes once — not something to try in order to
see what happens. Ask the user first.

`provision --embed` fetches a **published** bundle (`postgres-bundle-v18.6`) for
the host platform — **linux and macOS only** (amd64/arm64). It needs a **glibc**
userland: it runs on any normal Linux VM/laptop and on debian-slim/distroless
containers, but **not** on Alpine (musl), bare `FROM scratch`, or Windows — and a
database wants durable storage, so it fits a VM or a container-with-a-volume, not
a stateless function. On an unsupported host use `sky db start` with a system
PostgreSQL, or a `DATABASE_URL`. Full matrix: `docs/skydb/embedded-postgres.md`.

### `sky db check` is read-only; `--write` is the one flag that writes

`sky db check` reads the live database and compares it with the code (tables,
columns, types, `NOT NULL`, defaults, indexes, and the migration ledger). It
never runs SQL and never edits code, so run it freely, before a deploy or when
a read fails. It exits 1 on drift. `--sql` prints the SQL that would make the
database match, with the unsafe steps commented out: show it to the user, do
not run it yourself. `--write` saves the safe steps as a new file in
`db/migrations`: it changes the project, so use it only when the user asks.

`sky db check --write` orders table creation, column additions and indexes for
both adoption and fresh replay. It refuses incompatible snapshot repairs and
constraint-index drops. A snapshot-only unique index can reuse an equivalent
ordinary UNIQUE constraint at application time. Explicit named indexes keep
their normal behaviour.

### Embedded PostgreSQL and an explicit DSN together are an error

The app never knows which tier it is in — it consumes a DSN, and only the
provisioner changes. So `embedded = true` (or `--embed`) alongside `path` /
`url` / `SKY_DB_PATH` / `DATABASE_URL` is refused *before the build*, not
resolved by precedence: preferring the cluster would have the app writing to a
throwaway local directory while the user believes it is talking to the server
they named. If you are handed a DSN, do not add `--embed` "to be safe" — pick
the tier the user asked for.

### The page language goes on `<html>`, not on the view

When the user asks for a page language or a right-to-left layout, set it with
`App.withDocument` (`Std.Html.Document`: `lang`, `dir`, `class`, `data`,
`translate`), computed from the model. Do not add a `lang` attribute to the
root view element: assistive technology and browser translation do not read
it as the document language. See AGENTS.md "Document language".

### Security settings are builders in code

When the user asks for a body limit, a trusted proxy, HSTS, a CSP or who may
frame the app, add the `Std.App` builder: `withMaxBody`, `withMaxUpload`,
`withTrustedProxies` / `withTrustedProxyHops`, `withHsts` (`Std.Hsts`),
`withCsp` (`Std.Csp`), `withFrameAncestors`, `withEventRate`,
`withMaxSessions`, `withRecursionLimit`, `withPublicEgress` (refuse private
addresses for every outbound request), `withOriginsOnly` (refuse every
outbound request not built with `Http.atOrigin`), `withServerTimeouts { readHeader,
read, write, idle }` (milliseconds, for a handler that needs a longer
timeout), and for a `web:app` server `withSession`. An env var may only make
a setting stricter: `SKY_HTTP_*_TIMEOUT` may only shorten a timeout, and
`SKY_TRUSTED_PROXIES` / `SKY_TRUSTED_PROXY_HOPS` only narrow the proxies the
code names (alone they are refused), and `SKY_LIVE_TTL`, `SKY_LIVE_IDLE_EVICT`
and `SKY_HTTP_CLIENT_TIMEOUT` may only shorten. A longer session is the
`ttl` field of `App.withConfig (WebConfig …)`; a longer outbound timeout is `Http.withTimeout`. Do not look for a
`sky.toml` key: there is none. Do not add `withRpcErrorDetail` to a production
build. Do not write an `on…` attribute or `srcdoc`: Sky does not write them.
Bind events with `Std.Html.Events` / `Ui.on…`. See AGENTS.md "Production gate".
In production every shared secret (`SKY_CONSOLE_TOKEN`, `SKY_ADMIN_TOKEN`,
`SKY_CONSOLE_HUB_TOKEN`, …) must be 32 bytes or more (`openssl rand -hex 32`),
or the app refuses to start. The connection URL decides TLS to PostgreSQL and
Redis (`sslmode=verify-full`, `rediss://` to require verified TLS). In
production a remote URL with no `sslmode` that is not verified TLS gets a
start-up warning.

The rule is code first: a `withX` builder sets a security value, and an
environment variable is a fallback that may only lower a limit or turn a check
on. A weaker setting (`Csp.off`, `Hsts.off`, `Sky.Config.withCsrf False`,
`Http.allowPrivate`, `crossSitePost`, a higher limit) is code only. Do not
tell the user to set an env var to switch a check off: it is ignored.

A `web:app` build needs no trust builder. The backend refuses what the page
could not have sent (a forged server value, an id in no element of a list it
sent, a literal the view never sends, a Msg nothing builds), and a client arm
that computes a value a server arm reads runs on the server. What the build
cannot check is a warning (`[W1100]`–`[W1108]`): read each one. Check who may
run an arm (the session, a role) in the arm or with `App.withGuard`, as on
Sky.Live. Do not write `App.withPublicRpc` or `App.withClientInput`: they are
deprecated and do nothing (`[W1105]`). Write the
session in a server arm (a sign-in checked on the server): a session set only
in the browser is refused. Read `sky-out/spa-trust.txt` to see what each Msg
trusts.

Every model field of a `web:app` app reaches the browser. When the user has
data that must stay on the server (a server-side price, a token of another
service, a score), do not put it in the model: declare one record with
`App.withSessionState (Session.state codec fresh)` and use `Session.get` /
`Session.update` in server arms, mapping the result to what the page shows
(`Task.map summary`). The state type in the model, a `Msg` or a topic is
`[E2020]`, and a `Secret` or a key in a server-rendered model stops the build.
See `docs/skyspa/session-state.md`.

A password, API key, token, signing key or other credential is a `Secret`, never
a `String`, from where it enters (`Secret.fromEnv`, `Cli.readPassword`,
`Native.secureGet`, or `Secret.fromString` at the server boundary) to the
stdlib call that uses it. `Secret.reveal` only at the one call that needs the
text. Since v0.33.0 the stdlib takes every password and token as a `Secret`
(`Std.Auth`, `Jwt.decode`, `Middleware.withBasicAuth`, `Std.Email`): a
`Ui.form` field stays a `String`, so write
`Auth.login db form.email (Secret.fromString form.password)` in the server arm.
A `Secret` as a SQL parameter (`Db.exec db sql [ token ]`) is `[E2022]`: pass
`Secret.reveal token` at that call. Hash passwords with `Std.Auth`, store a session token as its SHA-256, and seal
other stored secrets with `Crypto.xchachaSeal`. Keep personal data out of logs.
Record who did what with `Std.Audit` (`Audit.record log event` before the
action counts as done), not with logs: an audit event is never sampled or
dropped, and each sink is a hash chain that `Audit.verify` checks. Call
`Audit.install log` once so Std.Auth sign-ins and the Sky Console write to it.
Without it those events go to stdout as JSON lines (a terminal:tui or
terminal:cli app sends them to a redirected stderr, else to a file under
`~/.sky/audit/terminal/` that it names on exit): in production, ship
stdout to durable storage, or install a log with `Audit.store db` (it keeps
400 days; `Audit.withRetention days` changes that).
For a second factor after the password, use `Std.Auth.Totp` (an
authenticator app) or `Std.Auth.Passkey` (WebAuthn): never write your own
one-time codes.

For a request to your own upstream, build it with `Http.atOrigin origin
[ "v1", id ]` from an `Origin` (`Origin.fromEnv "PAYMENTS_URL"`, or a literal
`Origin.fromString "https://api.example.com"`), never from request data. Each
environment sets the variable; a missing one stops the program at start-up,
so put it in `.env` for `sky run`. `App.withOriginsOnly` (strict mode) then
refuses any request not built that way; a socket uses
`WebSocket.connectAtOrigin origin [ "ws" ]`.
For data from outside, use the safe path: `Http.publicOnly` (or
`App.withPublicEgress` for every request) for a URL a user gives, `Xml.sourceOf` (after `Xml.parseWithSource`) for the bytes an XML
signature covers, `Csv.encodeSafe` for a spreadsheet export,
`Db.insertRowOnly` / `Db.updateByIdOnly` for request data, and `Crypto.constantTimeEqual` for two
secrets (`==` on a `Secret` is `[E2018]`). Run `sky audit` before a release, and
`sky audit --posture --env-file <deploy env>` before a production deploy.
Run `sky check --security` after a change to a handler or an `update`: it
reports request and page data that reaches SQL text, a command, a file path,
an outbound URL, raw HTML or a redirect, and secrets in the source. Fix what
it names. Hide a finding only with `-- sky-security: ignore[<rule-id>] <reason>`.
A `case` must cover nested shapes: `[E3001]` shows the missing value.

### Security checks are part of every change

Run `sky check` and `sky check --security` while you develop and before
every commit or pull request, then `sky verify`. Fix every finding, or hide
one reviewed false positive on its line with
`-- sky-security: ignore[<rule-id>] <reason>`. Do not merge with an open
finding. If the project has no CI job for it, add
`.github/workflows/sky-security.yml` from the "GitHub code scanning" part of
https://github.com/anzellai/sky/blob/main/docs/security/check-security.md
(it uploads the SARIF report to code scanning). See AGENTS.md "Security in
the development loop".

### A slow build in CI is usually a cold cache

When a CI build of this project is slow, check the cache first, not the code:
the job must restore `~/.sky/go-build`, `~/go/pkg/mod` and
`~/.cache/sky/precompress` (not `~/.cache/go-build`, which is what
`actions/setup-go` caches). See AGENTS.md "Build speed and CI caches". Do not
add a cache restore to a release or deploy job that a fork's pull request
could have written.

### A Sky.Spa client handles network blips itself

Do not write retry loops, "network error, try again" banners or reconnect
logic for a `web:app` (or desktop / mobile) client. The runtime re-sends a
transiently failing request, shows "Reconnecting…" after 3 s and the Retry
bar only once its budget is spent; `App.withRpcError` sees FINAL errors only.
For an app-owned indicator use `Sub.connection` (see AGENTS.md).

### A native app with no server carries its client

For a `mobile:ios` / `mobile:android` / `desktop` app whose client needs no
server, add `App.withBundledClient` instead of `App.withAppUrl`: the client
goes inside the app, no remote origin can call `Native.*`, and the app opens
offline. Do not add a backend arm to such an app: the build refuses
`withBundledClient` when any `update` arm, `App.api` route or push needs the
server, naming each one.

### A local model slot starts a process

An `Std.Ai.Endpoint` slot with `Endpoint.withLocal` starts a `llama-server`
child process on its first call (and downloads the pinned engine and model
once, about 450 MB, into the per-user AI home). It stops with the program.
`sky ai start <slot>` is persistent: it holds the engine until `sky ai stop
<slot>`. Check with `sky ai ps` before declaring a task done, and stop what you
started. Never `pkill llama-server`: other programs on the machine may share an
engine. Do not run `sky ai provision` or `sky ai pull` speculatively; they
download hundreds of megabytes.
`Local.withDraft` loads a second (draft) model into the same engine, so
budget its memory too. With `Local.withAdapters`, a call that names an adapter
the engine did not load fails with `NotRegistered`: fix the name, do not drop
it to get a base-model answer. An `SKY_AI_*` value that does not parse is
`InvalidSetting`; fix the value rather than unsetting it.

`Std.Ai.Eval` scores `Rubric` cases with a judge slot (`"judge"`) whose
default is the same local pinned model, so a real eval run (outside `sky
test`) can start an engine too. Under `sky test` in test mode (the project has
a `.env.test`) no engine starts: give the
judge a `tests/mocks/` fixture, or pass `Eval.withJudge` a `Provider.custom`.
An eval is a test: let its `Eval.check` thresholds fail it, and do not loosen
a threshold to make a run pass.

`Std.Ai.Trace` rows can hold prompts' answers (`output`): never print a
run's rows to a log, and read costs with `Trace.runSummary` or `Trace.costs`.
Call `Trace.setup db` once at start-up before you record.

`Std.Ai.Registry` promotion needs evidence: never use `Registry.forcePromote`
(or `sky ai promote --force`) to get past a failing gate unless the user asks,
and never `block` or `rollback` a production alias on your own. Read with
`sky ai lineage <name>@<alias>` first.

`Std.Ai.Dataset.Synthetic.run` calls a teacher slot (`"teacher"`) and,
with `withJudge`, the judge slot, once per planned call: both are the local
pinned model by default, so a real generation starts an engine and can make
many calls. Bound it with `withTarget`, `withMaxCalls` and `withCostBudget`,
and test it under `sky test` with `tests/mocks/` fixtures (`match.bodyContains`
picks the answer for a topic). Never print scrubbed or raw dataset rows to a
log: `Scrub` reports counts only, and so should your code.

A project's AI lifecycle lives in `src/Ai.sky` (`Std.Ai.Pipeline`), and
`sky ai eval <suite> --against prod` is the merge gate for any change to a
model, a prompt or an adapter: run it (with `--test-mode` when there is no
engine), read its comparison, and treat exit 1 as a red build. Never use
`--promote-to` or `sky ai promote --force` past a red gate, and never loosen
a suite's thresholds to turn it green, unless the user asks. `sky ai data
freeze <dataset>` and `sky ai run <task>` can call a teacher model and write
to the registry: run them when the task needs them, not speculatively.

`Std.Ai.Train` starts a trainer that outlives your program: `Train.drive`,
`Train.start` and `sky ai train` launch a detached process that keeps training
after a Ctrl-C. Before you declare a task done, list the runs with `sky ai
train runs` and cancel a run you started and no longer need with `sky ai train
cancel <run>`. Never kill a trainer by a process pattern. Do not run `sky ai
provision --train` or a real training run speculatively: the native trainer,
the base weights and the dev model are about 700 MB, and a run uses the GPU and
gigabytes of memory. Test training under `sky test` with
`SKY_AI_TRAIN_BACKEND=fake` in `.env.test`: test mode simulates the trainer
and downloads nothing.

Cloud training (`Train.Vertex`) and the GPU tier (`Std.Ai.Serve` on Cloud
Run) spend money. Never launch a cloud job, deploy a tier or build an image
unless the user asks, and always with a budget (`Train.withBudget`). Before
you declare a task done, list what Sky made with `sky ai cloud ls` and delete
what you started with `sky ai teardown --run <key>` or `--service <name>`.
Never print a credential file or an access token. Test the cloud workflow
under `sky test` with `SKY_AI_GCP_ENDPOINT=http://sky-gcp.invalid` in
`.env.test`: an emulator in the runtime answers every Google Cloud call and
nothing is spent. See `docs/ai/deploy-gcp.md`.
`Std.Ai.Device` runs a slot on the user's device: never call `Device.prepare`
before the user agreed to the download (the page shows the size from
`Device.status`), and never make a `DeviceOnly` slot answer from the server
another way: its prompts must not reach the server. A registry adapter runs on
devices only after `Registry.allowOnDevice`; do not clear one the user has not
reviewed. `sky ai provision --device ios|android|web` and `--ai-embed` download
hundreds of megabytes: run them when the task needs them.

### After an upgrade to v0.27.12, run the tests that decode JSON

`Pipeline.optional` now returns an `Err` for a present, non-null value its
decoder rejects (it used to return the default). Run `sky test` and exercise
each JSON input once after the upgrade. Where a lenient fallback is intended,
write it out (`Decode.oneOf [ dec, Decode.succeed default ]`); do not loosen a
decoder only to make a test pass. See AGENTS.md "JSON decoding is strict".

### After an upgrade to v0.33.0, wrap passwords and tokens in a Secret

v0.33.0 is a security release with breaking changes. Every password and token
argument of `Std.Auth`, `Jwt.decode`, `Middleware.withBasicAuth` and
`Std.Email` is a `Secret`: a `String` there is `[E2001]`. A `Ui.form` field
stays a `String`, so wrap it in the server arm:
`Auth.login db form.email (Secret.fromString form.password)`. A Sky.Spa app
needs no trust builder: `App.withPublicRpc` / `App.withClientInput` are
deprecated no-ops. `docs/migration/v0.33.md` lists every change.

### After an upgrade to v0.32.0, write effect chains with bind lines

Sky v0.32.0 adds bind lines: `p <- e` as a line of a `let` block runs `e` and
names its result for the rest of the block (AGENTS.md, "Effect and
control-flow style"). When you edit a right-drifting `Task.andThen (\x -> …)`
chain, rewrite it as bind lines. Do not rewrite a flat pipeline that is
already clear.

```elm
-- Before
recordVisit ref =
    Sync.get ref
        |> Task.andThen
               (\stats ->
                   Time.now ()
                       |> Task.andThen
                              (\now ->
                                  let
                                      next =
                                          { stats | visits = stats.visits + 1, lastSeen = now }
                                  in
                                      Sync.set next ref
                                          |> Task.andThen (\_ -> Task.succeed next)))

-- After
recordVisit ref =
    let
        stats <- Sync.get ref
        now <- Time.now ()
        next = { stats | visits = stats.visits + 1, lastSeen = now }
        _ <- Sync.set next ref
    in
        Task.succeed next
```

Replace a local `bestEffort` or `unless` helper with `Task.bestEffort` and
`Task.unless`. To handle the error of one step only, use `Task.toResult` and a
`case`, not a `Task.onError` around the whole block:

```elm
flush queue =
    let
        pending <- Sync.get queue
        _ <-
            Task.unless
                (List.isEmpty pending)
                (send pending |> Task.retryWith (Task.exponentialBackoff 3 200))
        _ <- Sync.set [] queue
    in
        Task.bestEffort (println "flushed")


loadProfile id =
    let
        user <- fetchUser id
        avatar <- Task.toResult (fetchAvatar user)
    in
        case avatar of
            Ok url ->
                Task.succeed { name = user.name, avatar = url }

            Err _ ->
                Task.succeed { name = user.name, avatar = "/default.png" }
```

A module that imports `Sky.Core.Task` and `Sky.Core.Maybe` with `exposing (..)`
and writes a bare `toResult` gets `[E1012]`: write `Task.toResult` or
`Maybe.toResult`. A row, TOML or XML decoder written as the bare `Decoder` is
`[E2001]` (write `DbDecode.Decoder`, `Config.Decoder`, `XmlDecode.Decoder`),
and a refutable pattern in a parameter is `[E3001]`. `docs/migration/v0.32.md`
lists every change.

### After an upgrade to v0.31.0, check JSON with repeated keys and Dict wire shapes

Every decoder now refuses JSON text that repeats a key in one object (the
error names the key and its path). If a test or a partner payload fails with
`duplicate key`, fix the producer; do not strip the key before decoding.
`Codec.dict` with a scalar key (String, Int, Float, Bool, Char, enum) now writes a JSON object, not
a `[key, value]` pairs array, and still reads the pairs. A client outside Sky
that reads that JSON must read the object. Read an object with unknown keys
with `Decode.dict` or `Decode.keyValuePairs`, not with a hand-written walk.

### After an upgrade to v0.28.0, read the migration guide first

Sky's `docs/migration/v0.28.md` (in the Sky repository) lists every change.
A `case` over `ErrorDetails`
without `_ ->` is now `[E3001]`: add `_ ->` rather than listing the new
`Domain` variant by hand. An `[E1012]` on `Options`, `defaultOptions` or
`embed` is a new `Std.Ai.Provider` name: qualify the name. An app with an
`SKY_AI_*` value that does not parse no longer starts: fix the value, do not
unset it to get the default. `Trace.totalCost` refuses two currencies: read
`Trace.runSummary`. Give a new tool typed arguments with `Tool.typed` and a
`Codec`, and ask for a typed answer with `Provider.chatStructured`, rather
than parsing a string by hand.

### After an upgrade to v0.29.0, prefer the O(1) and O(n) shapes

`x :: xs` is now amortised O(1) and `String.uncons` / `foldl` exist, so a
character loop or an accumulator loop is O(n). Rewrite a loop that used
`String.slice i (i + 1)` or `++` per step to `uncons` and a reversed list of
pieces. Use `Sky.Core.Array` where a list needed an index, or an insert or
remove in the middle (`Array.insertAt` / `removeAt`, O(log n)). Read the `Cost:`
line in `sky doc` before choosing a collection function.

`Codec.maybe` now reads only `null` as `Nothing`: a value the inner codec does
not read is an `Err`, at any depth, where it used to be a silent `Nothing`.
Run `sky test` and exercise each JSON input once. Where a lenient read is
intended, read that payload with `Decode.maybe`; do not loosen a codec only to
make a test pass.

### After an upgrade to v0.29.1, check these shapes

- `File.*` failures carry their kind: a missing path is `NotFound`, a refused
  one `PermissionDenied`, a path that already exists `Conflict`, anything else
  `Io`. A `case` that matched `Ffi` to mean "the file is not there" must match
  `NotFound`.
- A database time column read as text (no `::text` in the SQL) is
  PostgreSQL's own text on a UTC server, on every host: `timestamptz` as
  `2026-11-01 02:13:48.987333+00`, `timestamp` without the offset, `date` as
  `2026-11-01`. SQLite gives the same shapes. Code that parsed Go's time text
  (`+0000 GMT`) must parse this one.
- Header names match in any case. `req.headers` and `resp.headers` hold
  canonical names (`X-Api-Key`), so read a header with
  `Server.header "x-api-key" req` or `Http.header name resp`, never
  `Dict.get "x-api-key" req.headers`.
- A native form POST to a page (a form sent before the client is live, or
  with no JavaScript) answers 303 to the same URL, on Sky.Spa and Sky.Live,
  never a 403 JSON page. A `Server.post` or `App.api "POST …"` route keeps
  its POST.
- Telemetry records route templates, no query string and an anonymised client
  IP by default. Name the query keys it may keep with
  `Config.withTelemetryQueryKeys [ "page" ]`; widen paths or client IPs with
  `Config.withTelemetryUrl Config.UrlPath` / `Config.withTelemetryClientIp
  Config.IpFull`. Code only: `SKY_TELEMETRY_*` may only narrow them.
- `Store.defaultWith`, `defaultNow`, `touchOnUpdate`, `default*` and
  `generated` may name an external column (one the table has and the codec
  does not carry, such as `created_at`). The Store writes it and never
  creates, adds or drops it, so a migration must own it. A builder problem
  fails every verb on the store, is logged at ERROR level and fails
  `sky verify`.
- `sky test` never takes a database from `.env`, and test mode never loads
  `.env` (`System.loadEnv ()` loads nothing there). Put a test DSN or setting
  in `.env.test`. A project whose `.env` names a database runs `sky test` in
  test mode, so outbound HTTP is mocked and fails closed without a fixture.

### Translated text: Std.I18n catalogues, checked by the build

Put every user-facing string in `i18n/<locale>/*.json` and render it with
`I18n.t` or a stored `I18n.Text`. When `sky check` reports E5001 to E5008, fix
the catalogue the message names (`docs/errors/i18n-catalogues.md` in the Sky
repository): add the missing plural form, rename the placeholder to the one
the default locale uses, add the key to the default locale first. Do not
delete a message or a plural form to make the check pass. A new locale goes
into `[i18n] locales` in `sky.toml`; a `LocaleNotCompiled` error at run time
means it is missing there. Do not call a translation service on your own:
ask the user who writes each language.

### XML and ZIP input is hostile: use Std.Xml and Std.Zip

Read XML with `Std.Xml.parse` / `Std.Xml.Decode` (or `Codec.fromXml`) and
archives with `Std.Zip`. They refuse a DOCTYPE, entity tricks, zip-slip names,
encrypted entries and zip bombs, and bound size and depth. Do not parse XML
with `String` functions or a Go FFI binding, and do not raise the limits to
get one file through: pass a `Limits` record that fits the input you expect.

### Images: Std.Image and Std.Image.Canvas, on the server

Resize, crop and re-encode uploads with `Std.Image` in the backend (it also
strips metadata, since it decodes and encodes again). Keep an animated GIF
animated with `Image.Gif` or `Image.Preserve`, and make it smaller with
`Image.reduceFrames`. Check `Image.dimensions` / `Image.frames` before work if
you want to refuse early: images over 100 megapixels and GIFs over 1,000 frames
are refused with `InvalidInput` in the domain `"image"`. Draw cards, badges and
thumbnails with `Std.Image.Canvas` (`blank` or `fromImage`, shapes, `paste`
with a mask, `text` with `Canvas.defaultFont` or `loadFont`, then `encode`).
Do not shell out to ImageMagick or Pillow.

### Dates and time zones: use Std.Time

`Std.Time` has the full IANA time zone database. It is embedded in every Sky
binary, on the server and in the Sky.Spa client. Use it, and never keep your
own table of zones or offsets. `zones` lists the zone names and
`isZone` checks one. `toParts zone ms` gives every part of a local
time. `fromParts` refuses 31 April, and it refuses a local time that
the clocks skip or repeat. Choose an instant for those with
`fromPartsWith Compatible` (or `Earlier`, `Later`, `Reject`). A
scheduler finds the next offset change with `nextTransition`.

### Excel and Word files: use Std.Office.Xlsx and Std.Office.Docx

Read and write `.xlsx` with `Std.Office.Xlsx` and `.docx` with
`Std.Office.Docx`, on the server. Read the bytes with `File.readFile` (or take
an upload), not `File.readFileBytes` (that gives a `List Int`). Write a date
with `Xlsx.date`, not a number, so it reads back as a `Date`. Write a total as
`Xlsx.formula "SUM(B2:B9)"`: it has no cached value, and the file asks to be
computed when it opens (LibreOffice does, and is the tested reader).
An inline drop-down list holds 255 characters at most; put longer lists in
cells and use `ListFromRange`. A `Docx` link must be http, https, mailto or an
internal `#anchor`. Bound a read of an upload with `readWith` and `Limits`
that fit the files you expect.

Int arithmetic is checked: `+`, `-`, `*`, `^` or negation past the 64-bit
range fails as `NumericOverflow`. Use `Math.wrapAdd` / `wrapSub` / `wrapMul` /
`wrapNegate` for a hash or a seed.
Decimal places and computed exponents range from -100000 to 100000. Values
outside this range fail as `NumericOverflow`. `Money.allocate` takes 1 to
10000000 parts. Fewer parts fail as `DivisionByZero`, more as `NumericOverflow`.
A recursion that uses more stack than its budget (min(448 MiB, GOMEMLIMIT /
4)) fails as `RecursionLimit` (a 500 in a server, exit 1 in a CLI). This holds
for a non-tail call, a recursion through a callback (`List.map render
children`) and a walk of a deep value (`==`, `Json.encode`, a view render). Use
an accumulator, a fold or `Task.loop` for deep data. A self tail call is a loop, at the
top level and in a `let`, and so are tail calls between the functions of one
`let` (v0.34.5).
