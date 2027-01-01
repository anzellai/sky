# AGENTS.md — Sky Language Project

This is a [Sky](https://github.com/anzellai/sky) project: a pure functional,
Elm-family language that compiles to typed Go and ships as a single `sky` binary
(you also need Go 1.27.5 or later, or 1.26.12 or later on the 1.26 line, on `PATH`; Sky refuses an older Go). **If it compiles, it works** —
every side effect returns `Task Error a`, every fallible value returns `Result
Error a`, and `sky check` runs `go build` on the emitted Go, so shape mismatches
surface at check time. No runtime panics from well-typed code, no nil leakage,
no silent numeric coercion.

Type annotations are load-bearing: `f : String -> Int -> Result Error Profile`
rejects a body that would infer wider. A type variable in an annotation means
"any type the caller picks": `show : a -> String` whose body uses its argument
as a `String` is refused, so write the concrete type the body needs. Inline records aren't allowed in
signatures — give any record in a signature a `type alias`.

## The full API lives in `sky doc` — not here

This file is orientation only. For **complete, always-current signatures + docs**:

```sh
sky doc --list            # every module (stdlib + your project), incl. Std.Live etc.
sky doc Std.Ui            # one module's exported bindings, with types + summaries
sky doc --serve           # browsable HTML API at http://localhost:8080
sky doc --api openapi     # OpenAPI 3.1 spec of the app's HTTP API
sky doc --evidence sbom   # CycloneDX SBOM of the last build (--format spdx for SPDX 2.3)
```

Reach for `sky doc <Module>` whenever you need an exact signature. Do not
memorise or inline signatures here — they drift; `sky doc` doesn't.

`sky doc <Module>` also prints the module's stability tier. A **stable** module
follows the semver policy (a patch never needs a code change). An
**experimental** one (`sky doc --list` names them) can change in any
release. See
https://github.com/anzellai/sky/blob/main/docs/policy/stability.md.

## `Std.App` is the app builder — the per-shape modules are deprecated

Write ONE `App.app { init, update, view, subscriptions } |> App.withNotFound …`
(the view is a single `Std.Ui.Element`), run by `main = App.run app`, and pick
the shape at BUILD time with `sky build/run --target` (optional, defaults to
`web`). You never import `Std.Live`/`Spa`/`Tui`/`Cli`/`Webview` — `Std.App`
composes them for you, and they are **deprecated for direct use**.

| `--target` | Backend it composes |
|---|---|
| `web` (default) · `tablet` | Sky.Live (server-driven HTML + SSE) |
| `desktop` | Sky.Live in a native window |
| `terminal:tui` · `terminal:cli` | Sky.Tui / Sky.Cli |
| `web:app` · `desktop:mac` · `tablet:ipad\|…` · `mobile:ios\|android` | Sky.Spa (the build synthesises the Spa app from `App.app` — no separate entry). An app that uses `Std.Ai.Device` is refused on `desktop:windows` / `desktop:linux` (not supported yet): use `web:app` in a browser |

`web` requires `App.withNotFound` (compile-enforced). A `Std.Html` view (raw
markup) → use `App.web` instead of `App.app`. The only non-`Std.App` entry you
still reach for directly is **`Sky.Http.Server`** (`Server.listen 8000 […]`) for
a headless HTTP/JSON API with no TEA UI, and `main = Task.run cmd` for a one-shot
job. One process can serve several ports (`Task.spawn (Server.listen 9001
adminRoutes |> Task.onError report)`), each with its own routes; a failure to
start (port in use) is the Task's `Err`, and `Task.spawn` drops it unless you
handle it. See `sky doc Std.App`.

A handler's `req.host` is the name the client used (port included, also in
`req.headers` under `"Host"`), so one app can serve several domains. Read a
header with `Server.header "x-api-key" req` (and a client response's with
`Http.header name resp`): both ignore case. `req.headers` holds canonical names
(`X-Api-Key`), so `Dict.get "x-api-key" req.headers` never matches.
`Server.bytes "image/png" png` answers binary data byte for byte, and
`File.writeBytes path bytes` saves it (`png` from `Bytes.fromBase64`, for
example).

### Migrating a deprecated front door → `Std.App`

Turn `main = Live.app (Live.config { … })` into a named `appDef` refined by
`with…` builders, run by `App.run`, and drop the `Std.Live`/`Tui`/`Webview`/`Spa`
import. The mapping (build with the matching `--target`):

| Deprecated | `Std.App` |
|---|---|
| `Live.app (Live.config { init, update, view, subscriptions })` | `App.app { init, update, view, subscriptions }` (a `Std.Html` view → `App.web`) |
| `Live.route path page` (in `config.routes`) | `App.route path page` inside `\|> App.withRoutes [ … ]` |
| `Live.api path handler` | `App.api path handler` inside `\|> App.withRoutes [ … ]` |
| `Live.withHead …` | `\|> App.withHead …` |
| `Live.withDocument …` / `Spa.withDocument …` | `\|> App.withDocument …` |
| `Live.withOnNavigate …` / `Live.withGuard …` | `\|> App.withOnNavigate …` / `\|> App.withGuard …` |
| `Live.withPort n` / `Live.withStore …` | `\|> App.withConfig (App.WebConfig { App.webDefaults \| port = n, … })` |
| `Live.withHead`-only page not-found | `\|> App.withNotFound <page>` (required for `web`) |
| `Tui.app (Tui.config { … })` · `Tui.withOnKey f` (a `Std.Ui` view) | `App.app { … } \|> App.withOnKey f` + `--target terminal:tui` |
| `Tui.program (Tui.config { … })` (a `String` view) | `App.tui { … } \|> App.withOnKey f` + `[app] target = "terminal:tui"` |
| `Cli.program (Cli.config { … }) \|> Cli.withOnLine f` (a `String` view) | `App.cli { … } \|> App.withInput f` + `[app] target = "terminal:cli"` |
| `Webview.app { …, window }` | `App.web { … } \|> App.withWindow title w h \|> App.withNotFound …` + `--target desktop` |
| `Spa.app (Spa.config { … })` | `App.app { … } \|> App.withNotFound …` + `--target web:app` |
| `main = Live.app cfg` | `appDef = App.app { … } \|> …` then `main = App.run appDef` |

`App.cli` / `App.tui` take a `view : model -> String` (terminal-only — the web
targets refuse it at boot). Pin the backend in `sky.toml` (`[app] target = …`)
so a bare `sky build`/`run` picks it; an explicit `--target` still overrides.
On `terminal:tui` Ctrl-Z is a key: return `App.suspend` from `update` to
suspend to the shell (`Sub.onResume msg` when it runs again), and use
`App.withPaste` / `App.withMouse` for typed paste and mouse Msgs.

Cross-cutting config (log / database / telemetry) that was a top-level
`Sky.Config` `config` binding becomes `\|> App.withBase { App.baseDefaults \|
database = Just (Config.Sqlite "app.db"), … }` (`import Sky.Config` for the
constructors). `main = App.run appDef` uses a NAMED `appDef` — the inline and
multiline forms work too.

Before scaffolding more than a proof of concept, confirm with the user:
**persistence** (SQLite default / Postgres for multi-instance / none), **auth**
(`Std.Auth` / OAuth / external), **session store** for Sky.Live (memory dev /
sqlite single-instance / redis|postgres for multi-replica), and **deploy target**.

## Std.Ui is the default for application interfaces

Build UI with **`Std.Ui`** — a typed, no-CSS layout DSL (`row`/`column`/`el` +
typed attributes from `Background`/`Border`/`Font`/`Input`/`Region`). It
HTML-escapes everything and renders identically across Sky.Live, Sky.Tui, and
Sky.Webview. Reach for `Std.Html` only to wrap raw markup. Never write CSS
strings; never emit raw HTML/JS (`data-sky-eval` is gone).

```elm
import Std.Ui as Ui
import Std.Ui.Font as Font

view model =
    Ui.layout []
        (Ui.column [ Ui.spacing 12, Ui.padding 16 ]
            [ Ui.el [ Font.size 24, Font.bold ] (Ui.text model.title)
            , Ui.button [] { onPress = Just Save, label = Ui.text "Save" }
            ])
```

The `<main>` landmark element is `Std.Html.mainNode` (not `main`, which would
collide with your program's `main` entry point). Prefer `Std.Ui.Region` for
landmarks anyway.

`Ui.text` outside a `Ui.paragraph` is its own box that wraps within its width
(two texts in a column are two lines); `Ui.textNoWrap` keeps one line; texts in
a paragraph flow inline. For a picture whose parts react to the pointer (a
board, a diagram, a gauge) use `Std.Ui.Canvas` (typed shapes, paths,
transforms, pointer events in scene units; a `label` is required). For a shell
in the page use `Std.Ui.Terminal` with a `Process.withPty` child (Sky.Live and
desktop only; a `web:app` build refuses it) and put it behind sign-in.

## Pinned defaults (apply unless the user overrules)

| Concern | Default |
|---|---|
| UI | `Std.Ui` (typed, no CSS). `Std.Html` only for raw markup. |
| Sky.Live navigation | Every internal link is `sky-nav` (`Attr.attribute "sky-nav" ""` on `<a>`). ONE persistent SSE per session; a plain `<a href>` full-reload opens a fresh SSE each page and can freeze the tab. The URL fragment (`#…`) never reaches the server: read it with `Sub.onFragment toMsg` (at load and on every change). The query string is `Sub.onQuery toMsg` (a `Dict String String`, at load and on every change; check each value, it comes from the user). To switch a view between a table and cards, use `Sub.onBreakpoint [ 600, 900 ] toMsg`: the largest listed width the viewport is at least (0 below all), at load and only when a resize crosses one. `Sub.viewport toMsg` gives the width itself in CSS pixels, at load and after a resize settles (on Sky.Live one server request per settled resize, so prefer `onBreakpoint` for a few fixed widths). To move the address bar from `update`, return `Nav.pushUrl "/path"` / `Nav.replaceUrl "/path"` / `Nav.clearFragment` (`import Std.Nav as Nav`; same-origin only): it routes like a `sky-nav` link, with no reload. For an update-driven scroll, return `Nav.scrollIntoView "target-id"` (or `scrollIntoViewIfNeeded` / `scrollToTop`). It runs after the corresponding DOM commit, including a server answer. Use `Ui.htmlAttribute "id" "target-id"` on the target. No app JavaScript is needed. |
| Document language | `App.withDocument (\model -> [ Document.lang model.locale, Document.dir Document.Ltr ])` (`import Std.Html.Document as Document`; also `class`, `data`, `translate`) sets the root `<html>` attributes from the model. Do not put `lang` on the root view element: screen readers, translation, hyphenation and `:lang()` CSS read it from `<html>`. A language switch changes it with no reload on every web target. A malformed `lang` or a `data "sky-…"` name is not written and is logged once; the last value of a repeated attribute wins. |
| Auth | `Std.Auth` — Argon2id passwords + HS256 JWT cookies. `Auth.login` / `Auth.register` return `Task Error Int` (the user id). Prefer `Auth.loginWith (Auth.loginOptions \|> Auth.fromClient ip)` for per-address sign-in limits. Old bcrypt hashes still verify and are upgraded at sign-in. `verifyToken` needs HS256 with `exp`; HS256 secrets are at least 32 bytes. Every password and token argument is a `Secret` (v0.33.0): `Auth.login db form.email (Secret.fromString form.password)` in the server arm (a `Ui.form` field stays a `String`). A second factor: `Std.Auth.Totp` (authenticator app codes, recovery codes) or `Std.Auth.Passkey` (WebAuthn, experimental). Never `fmt`-print a secret. |
| Audit trail | `Std.Audit`: typed audit events (actor, action, target, outcome, source, request id; the runtime sets the time), never sampled or dropped. Open one log at the top level (`Audit.config (Audit.store db) \|> Audit.open`), call `Audit.install log` so Std.Auth and the Sky Console write there (without it they go to stdout as JSON lines, or in a terminal:tui / terminal:cli app to a redirected stderr or a file under `~/.sky/audit/terminal/`; ship stdout to storage for retention), and `Audit.record log event` before the action counts as done (an `Err` means: do not go ahead). Each sink is a hash chain; `Audit.verify sink` checks it, and `Audit.withKey` makes it tamper-evident. `Audit.store` keeps 400 days (`Audit.withRetention`), `Audit.jsonLines` rotates at 64 MB (`Audit.withRotation`). Not logs, not telemetry. |
| Password forms | `Ui.form [Ui.onSubmit DoSignIn]` with a typed record arg. Never per-keystroke `onInput` on a password field. |
| **Secrets and sensitive values** | Any value that grants access is a `Secret` (`import Sky.Core.Secret as Secret exposing (Secret)`), never a `String`, from the moment it enters the program: a password, an API key or token, a signing or encryption key, a session or webhook secret, a database password. Read it with `Secret.fromEnv "VAR"`, `Cli.readPassword` or `Native.secureGet`, or wrap a request value at the server boundary with `Secret.fromString`. Keep it a `Secret` in records, arguments and `Ref`s, and pass it to the stdlib functions that take one (`Http.withBearer`, `Http.withApiKey`, `Auth.signToken`, the `Crypto` keys). Call `Secret.reveal` only at the one call that needs the text, never to log, compare or store it. A `Secret` redacts itself in logs and JSON, and the build refuses it in a `Codec`, a `web:app` model, a Msg or a topic. Compare two secrets with `Crypto.constantTimeEqual`. To store one: hash a password with `Std.Auth` (Argon2id), and seal any other secret with `Crypto.xchachaSeal` before it reaches the database. Other personal data (email, phone, address) is not a `Secret`, but keep it out of logs, and in a `web:app` keep it in `Session` state unless the page shows it. `sky check` warns (`[E2021]`) on a record field or a function parameter of type `String` whose name is a credential (`apiKey`, `password`, `token`). Where the build refuses a `Secret` it names the pattern that works instead: a codec row stores the digest (`tokenDigest`) or a sealed value, a client app's model keeps the credential out (in `Std.Session` state), and a Msg payload, a form record or a parameter only passed into a Msg constructor does not warn (the server arm wraps it with `Secret.fromString`). A `Secret` as a SQL parameter (`Db.exec db sql [ token ]`) is `[E2022]`: pass `Secret.reveal token` at that call, or look the row up by a digest. |
| **Outbound HTTP** | The host of a request comes from configuration or the source, never from data. Make an `Origin` (`import Sky.Core.Http.Origin as Origin exposing (Origin)`) with `Origin.fromEnv "PAYMENTS_URL"` (one variable per environment; a literal name is checked when the program starts, and a missing or invalid value stops it: set it in `.env` for `sky run`), `Origin.fromEnvOr "PAYMENTS_URL" (Origin.fromString "http://127.0.0.1:8095")` for a local default, or `Origin.fromString "https://api.example.com"` (a literal only, `[E2023]`). Build the request with `Http.atOrigin origin [ "v1", "payments", id ]` (each segment encoded) and `Http.withQuery [ ( "q", text ) ]`: the runtime refuses it when its URL leaves the origin, when a segment is `.`, `..` or empty, when it carries a routing header (`l5d-dst-override`, `X-Forwarded-Host`) and when a redirect goes to another origin. Do not `withUrl` such a request. A URL that a user or a partner supplies (a webhook, a link preview) is `Http.defaultRequest url \|> Http.publicOnly`, or `App.withPublicEgress` for every request. Cloud metadata addresses are always refused. Never let request data choose the variable name of `Origin.fromEnv`. Strict mode (v0.35.8): `App.withOriginsOnly` (also `Live.` / `Server.`; `SKY_HTTP_EGRESS=origins` may only turn it on) refuses every request not built with `Http.atOrigin` (a socket: `WebSocket.connectAtOrigin origin [ "ws" ]`); the stdlib's own calls pass. See [`docs/security/check-security.md`](https://github.com/anzellai/sky/blob/main/docs/security/check-security.md#sky-ssrf). |
| **SQL** | Records go through `Std.Db.Store` + `Std.Codec`. Raw SQL keeps the SQL text constant and puts each value in the parameter list: `Db.query db "SELECT * FROM users WHERE name = ?" [ name ]`. Choose a table or column name from a fixed list with `case`. Insert and update request data with `Db.insertRowOnly [ columns ]` / `Db.updateByIdOnly [ columns ]` (`sky/sql-injection`). |
| **Commands** | `Process.run` with a fixed program and each value as its own argument. Never a shell or a script interpreter (`sh -c`, `python3 -c`) with request data (`sky/command-injection`). |
| **File paths** | A name from a request goes through `File.resolveWithin root name` or `Path.safeJoin root name`; `Path.base` is not enough (`sky/path-traversal`). |
| **HTML** | `Std.Ui` / `Std.Html` elements, which escape every text. No `Html.raw` or `Server.html` with request data; escape built HTML text with `String.htmlEscape` (`sky/xss`). |
| **Redirects** | `Server.redirectLocal` for a target from a request (`sky/open-redirect`). |
| **Go FFI** | Use the stdlib for files, commands, SQL, templates and HTTP. Request data into a Go package that does those jobs (`os`, `os/exec`, `database/sql`, `net/http`, the template packages) is `sky/ffi-untrusted-input`. |
| Server-only data (`web:app`) | Every model field reaches the browser. Data only the server may hold goes in one record per session: `App.withSessionState (Session.state codec fresh)`, then `Session.get` / `Session.update f` in server arms, mapped to what the page shows. Never a `Secret` or a key in the model. `[E2020]` refuses the state in the model, a Msg or a topic. See docs/skyspa/session-state.md. |
| Third-party JS widgets | A widget island: `Ui.island { name, id, props } attrs` (or `Html.island`) is an element the widget owns (the server never patches inside it). Register the widget from a same-origin file loaded with `<script defer>` (`window.Sky.island "name" { mount(el, props, send), update(props), command(name, payload), destroy() }`, no inline script). Decode its events with `Ui.onIslandEvent type decoder toMsg`; send it commands with `Cmd.toIsland id name payload`. Keep what matters in the model and pass it back in `props`: a remount starts from `props`. |
| DB | Records → `Std.Db.Store` + `Std.Codec` (one codec drives JSON **and** dialect-safe DB). SQLite for prototypes, PostgreSQL for multi-instance. Schema via committed file migrations (`sky db migrate --gen`). `sky check` warns about a Store column name the codec does not have; a column named with an SQL keyword (`order`) is refused (map it with `Codec.field "sort_order" .order Codec.int`). See **Database** below for the layer choice + the `sky doc` API source of truth. |
| Serialization | `Std.Codec` — **the portable default** for turning a record into JSON and back. ONE codec (`Codec.auto blank`) gives you `Codec.toJson` / `Codec.fromJson` AND, if you persist it, the dialect-safe DB mapping — from a single definition, with no drift between your JSON and DB shapes. Same codec works on every backend (Sky.Live / Http.Server / Cli). Reach for raw `Sky.Core.Json.Encode` / `Sky.Core.Json.Decode` only for a JSON shape a codec can't express — a custom/legacy wire format, or decoding third-party JSON you don't own (there, a hand-written `Decoder` + `Decode.decodeString` is right). |
| Dates, times and zones | `Std.Time` has the full IANA time zone database, embedded in every Sky binary, on the server and in the Sky.Spa client. Use it, and never write your own table of zones or offsets. `zones` lists the zone names, `isZone` checks one, `toParts zone ms` gives every part of a local time. `fromParts` refuses 31 April and the local times that the clocks skip or repeat. `fromPartsWith Compatible` (or `Earlier`, `Later`, `Reject`) chooses an instant. `nextTransition` / `previousTransition` give the next and last offset change, for a scheduler. |
| Translated text / locales | `Std.I18n` + `Std.I18n.Format`. List the locales in `sky.toml` (`[i18n] locales = ["en-GB", "zh-Hans"]`, `default = "en-GB"`) and keep messages in `i18n/<locale>/*.json` (key to message; nested objects make dotted keys; an object of plural categories selects by `count`). `sky check` validates every catalogue (E5001 to E5008). Render with `I18n.t loc "key" [ ( "name", I18n.string n ) ]`; store a `Text` (`I18n.text key args`), never a sentence, in a model. Format numbers, money, dates and lists with `Std.I18n.Format` (CLDR); never write plural `if`s by hand. `I18n.tag` / `I18n.direction` give `lang` / `dir`. See `sky doc Std.I18n`. |
| Money / decimals | `Std.Money` on `Std.Decimal`. Never raw `Float` for currency. Store one currency with `Codec.moneyIn GBP` (an exact decimal column a Store sums and orders), an amount with `Codec.decimal`, any currency with `Codec.moneyObject`. `Money.add` / `sub` / `sum` / `compare` / `lt`… return `Result Error _` (an `Err` for two currencies); rates are an explicit `Money.rates` value for `Money.convert`. |
| XML / ZIP | `Std.Xml` (`parse`, safe by default: no DOCTYPE, bounded) + `Std.Xml.Decode` (`Json.Decode` style, by local name) + `Std.Xml.Encode` (`element` / `text`, `encode` total, `encodeStrict` refuses); `Codec.toXml` / `Codec.fromXml` reuse a codec. `Std.Zip` (`read` / `readEntry` / `list` / `write`) refuses unsafe names, encrypted entries and zip bombs. Server side; failures are `InvalidInput` in the domain `"xml"` / `"zip"`. See `sky doc Std.Xml` / `sky doc Std.Zip`. |
| Excel / Word files | `Std.Office.Xlsx` (`read` → sheets of `Cell`, `write` of `SheetSpec`s with styled cells, formulas written with no cached value and computed on open by LibreOffice, the tested reader) and `Std.Office.Docx` (`read` / `write` of `Block`s: headings, paragraphs, list items, tables, links; `toText`). Bounded by `Limits`, no macros or embedded objects, unsafe links refused. Server side; failures are `InvalidInput` in the domain `"office"`. See `sky doc Std.Office.Xlsx` / `sky doc Std.Office.Docx`. |
| Images | `Std.Image` (`resizeToFit` / `thumbnail` / `crop` / `trim` / `toAlpha` as `Jpeg q`, `Png`, `Gif`, `WebpLossless` or `Preserve`; an animated GIF keeps every frame; `frames`, `reduceFrames`) and `Std.Image.Canvas` (shapes, masks, pasted images, blur, resize and text drawn on the server, then `encode`; `pasteExact` copies pixels byte for byte). Decoding refuses images over 100 megapixels and GIFs over 1,000 frames before it decodes (`InvalidInput`, domain `"image"`). Server side. See `sky doc Std.Image` / `sky doc Std.Image.Canvas`. |
| Encryption / signatures | `Crypto.xchachaSeal` / `xchachaOpen` (seal is a `Task`: it draws a random nonce). Only when a protocol fixes the nonce: `Crypto.chacha20Poly1305Seal` / `xchacha20Poly1305Seal` (caller nonce, pure; never reuse a nonce under one key). Keys are 32-byte `Secret`s (`Crypto.keyFromPasswordStrong { iterations, salt }` from a password, at least 600 000 iterations and a 16-byte salt, or `Kdf.derive` from `Std.Crypto.Kdf`). Ed25519 `Std.Crypto.Sign`, X25519 `Std.Crypto.Kx`, post-quantum hybrid key encapsulation `Std.Crypto.Kx.Hybrid` (X-Wing: ML-KEM-768 + X25519, for a secret that must stay safe for years; `encapsulate` gives `{ ciphertext, shared }`, run `shared` through `Kdf.derive`), Noise IK sessions `Std.Crypto.Noise` (`Noise.initiatorHybrid` / `responderHybrid` for a post-quantum hybrid session, X-Wing with the Noise `hfs` modifier), pairing codes `Std.Crypto.Cpace` (experimental: awaiting external review, not for production data yet), QR codes `Std.Qr`. JWTs: `Jwt.eddsa` / `eddsaVerify` (Ed25519) for a token another service verifies; `Jwt.es256Verify` (PEM or JWK) for an ECDSA P-256 token an identity provider signs; `Jwt.decode` needs `exp`. A MAC check is `Crypto.hmacSha256Verify` (constant time). `Crypto.legacySha1` / `legacyMd5` only where a protocol needs them. Secret keys are opaque and never `String`. |
| Child processes / file watching | `Process.run` for a one-shot command (`Process.runCommand` with `withStdin` for text on stdin and a separate exit code, stdout and stderr; a non-zero exit is a result); `Process.spawn` (builder: `withArgs`, `withEnv`, `withCwd`, `withPty`) for a long-running child, read with `readFrom` (Task) or the `Process.events` Sub, not both. `close` ends the child's whole tree. A handle belongs to the Sky.Live session that opened it: open it in the session that uses it. `Std.Watch` for file changes (`next` Task or `changes` Sub; `Overflow` means rescan). |
| Concurrency | `Cmd.batch` / `Task.parallel`; **`Task.parallelN limit tasks`** for bounded fan-out under load (`parallel` is unbounded); in-process pub/sub via typed topics (`PubSub.topic` / `topicFamily`, `Cmd.publishTo` + `Sub.subscribeTo`). Shared state between concurrent Tasks: `Std.Sync` (`Ref` with atomic `update` / `compareAndSwap`, `Mutex` + `withLock`, a bounded `Queue` with `push` / `pop` / `popWithin`); pure code needs none of it. Bound a wait with `Task.timeout ms task` (a `Timeout` error, domain `"task"`, code `"DeadlineExceeded"`): the deadline reaches `parallel` branches, every outbound network call (`Http`, `Http.Stream` opens and reads, `WebSocket.connect` and its reads, `Email.send`, `Std.Ai` calls; `Http.withMinRemaining ms` refuses a call with too little time left) and `Sync.pop`; `Task.remaining` reads it; a timed-out task is abandoned, not stopped. Wrap calls to another service in a `Std.Breaker` (`Breaker.call breaker task`): it opens after repeated retryable failures and refuses at once (`Unavailable`, domain `"breaker"`, code `"Open"`, `Error.retryAfter`) until a trial call succeeds; its state is per process, never in a Sky.Live model. Keep a client-supplied path inside a directory with `File.resolveWithin root path`. |
| Errors | `Result Error a` / `Task Error a`. Never `String` as the error type. A domain's typed failure travels inside `Error` as `Domain DomainFailure` (v0.28): react generically with `Error.domain` / `Error.isRetryable` / `Error.retryAfter`, or read a domain's typed view (`Std.Ai.Failure.fromError`) with a `_ ->` branch. Never match `ErrorDetails` without a `_ ->`. Your own domain: `Error.failure "myapp.billing" "CardDeclined" \|> Error.fromDomain Error.InvalidInput "…"`. |
| LLM / models | `Std.Ai`: `Std.Ai.Endpoint` names a model slot (`Endpoint.endpoint "chat"`) whose `withX` builders hold the local default and fall back to `SKY_AI_<SLOT>_*` env vars; `withLocal` runs a pinned local engine (`Local.withDraft` adds a draft model, `Local.withAdapters` several named LoRA adapters a call picks with `Provider.Options`' `adapter`), a URL makes it remote. An `SKY_AI_*` value that does not parse is `InvalidSetting` naming the variable, never skipped. Failures are typed (`Std.Ai.Failure`: `Overloaded`, `TimedOut`, `ModelTooLarge`, …). Evaluate a model with `Std.Ai.Eval` (suites of cases, exact / contains / regex / JSON-shape / tool / refusal scorers, a judge slot that is a local pinned model by default, a seeded repeatable run, a typed report, `check` / `gate` thresholds that fail CI; judge calls are journalled, a judge can be calibrated on labelled cases, `pairwise` compares two models in both orders). Register fine-tuned adapters with `Std.Ai.Registry` (records in your own database, files in a local / GCS / S3 store, promotion needs an `Eval.Passed`, `rollback`, `lineage`), and serve an alias with `Endpoint.fromRegistry` + `withAdapter "registry:<name>@<alias>"`. Training data is `Std.Ai.Dataset` (typed `Chat` / `Instruction` / `Preference` rows from JSONL / CSV / a Store, chunked steps, `dedupeBy`, a seeded hash `split`, `validate`, and `freeze` to a SHA-256-named version with a manifest; `sky ai data freeze <file.jsonl>`), `Std.Ai.Dataset.Scrub` (secrets, email, IBAN, card, SSN, NINO, phone; counts only) and `Std.Ai.Dataset.Synthetic` (a teacher slot, topics and personas, a pure seeded `plan`, dedupe, filters, the eval judge, a call limit and a cost budget). Record what model calls do and cost with `Std.Ai.Trace` (`Trace.tracedChat db (Trace.ledger run |> Trace.priced book) …`: tokens, exact cost, slot, tier, latency, time to first token, tokens per second, outcome; eval and training runs record their own rows; `totalCost` refuses to add two currencies).  The project's lifecycle is one value, `pipeline` in `src/Ai.sky` (`Std.Ai.Pipeline`: `withSlot`, `withDataset`, `withSuite`, `withTask`), which the CLI runs: `sky ai eval <suite> --candidate <model>@v<n> --against prod --promote-to prod` (compare with production, gate, JUnit, exit 1 on failure, promote only on a pass), `sky ai data freeze <dataset>` (frozen and registered as `<name>@<n>`), `sky ai run <task>`; `--test-mode` answers model calls from `tests/mocks/`. Under `sky test` every model call is answered by a `tests/mocks/` fixture, and `Pipeline.evalSuite` makes a suite a test. `sky doc Std.Ai.Eval`, `sky doc Std.Ai.Registry`, `sky doc Std.Ai.Dataset`, `sky doc Std.Ai.Pipeline`. Fine-tune a LoRA / QLoRA adapter on a frozen version with `Std.Ai.Train` (`Train.lora Train.devBase version`, `Train.drive db job` or `start` + `poll`): the backend comes from the host (MLX on Apple silicon, Unsloth on Linux with an NVIDIA GPU) or `SKY_AI_TRAIN_BACKEND`, the trainer is native and needs no Python (`sky ai provision --train mlx` installs the pinned `sky-trainer` bundle; Unsloth's Python is managed and invisible), the trainer survives a restart and resumes from its newest checkpoint, `withGgufExport` + `withRegistry` register the adapter with its lineage, and `Local.withAdapter` serves it (`sky ai train`, `sky ai export`). `Train.withBackend Train.Vertex` trains the same job on Google Cloud Vertex AI (one L4, a `withBudget` in `Std.Money`, a dated price book), and `Std.Ai.Serve` serves one base and many adapters on one GPU with vLLM, hot-loading each promotion; `Serve.deploy` puts it on Cloud Run (scales to zero, never public) and `Endpoint.withGoogleAuth` calls it. Test it offline with `SKY_AI_GCP_ENDPOINT=http://sky-gcp.invalid` in `.env.test` (`sky doc Std.Ai.Serve`, `docs/ai/deploy-gcp.md`). Under `sky test` every model call is answered by a `tests/mocks/` fixture. `sky doc Std.Ai.Eval`, `sky doc Std.Ai.Registry`, `sky doc Std.Ai.Dataset`, `sky doc Std.Ai.Train`. Run a slot on the user's own device with `Std.Ai.Device`: give the server's slot `Endpoint.withDevice (Device.spec Device.Auto)` and ask `Device.provider "<slot>"` in the client; it answers on the device after `Device.prepare` (the app's consent, `Device.status` shows the size) and from the server otherwise (experts can set `Device.withThreads` / `Device.withGpuLayers`; GPU layers above 0 skip a backend with no GPU), never downloads on its own, and sends nothing to the server for a call it answers. `sky ai provision --device web|ios|android` installs the engines. `sky doc Std.Ai.Device`. Show an answer as it is written with `Provider.openStream` + `Provider.readStream` (one piece per update: `Piece text next` / `Finished response`; `Provider.closeStream` stops early), or `Provider.chatStream` with a callback in a Task program; slots, the built-in backends and device slots stream. Give a tool typed arguments with `Tool.typed name description codec exec` (the model gets the codec's JSON Schema, bad arguments go back to the model and never run) and ask for a typed answer with `Provider.chatStructured (Provider.responseShape "name" codec) …` (an OpenAI-compatible `response_format`; a mismatch is a `Decode` error) or `Agent.structuredToolLoop`. |
| Logs | `Std.Log` structured logs; `/_sky/console` auto-mounts in dev. |
| Product analytics | `Std.Analytics` — typed events (`Money`/`Pii` props), consent **`Granted` by default** (privacy apps downgrade via a banner + `setConsent`), opt-in Sky.Live auto page-views (`Live.withAnalytics { pageViews = True }` + `Live.withAnalyticsIdentify (\model -> Maybe String)` to attribute the signed-in user — `Just id` identifies, `Nothing`/`Just ""` un-identifies so a signed-out session reverts to anonymous), SQLite/Postgres store + Sky Console **Analytics** tab. Query/aggregate stored events with the typed `Std.Db.Store` API — `Analytics.eventsStore : Store AnalyticsEvent` + `Analytics.openStore : () -> Task Error Db` (`recentEvents` returns `List AnalyticsEvent` typed rows, not `List String`). |

## Database

**For any function's exact signature + docs, run `sky doc <Module>`** (e.g.
`sky doc Std.Db.Store`, `sky doc Std.Codec`, `sky doc Std.Db.Schema`,
`sky doc Std.Db`). That is always current with your compiler — prefer it over
memorised signatures. This section covers *which layer to reach for*, not the API.

**Pick the highest layer that fits** (they compose — mix freely):

| Your need | Layer | Why |
|---|---|---|
| Records with straightforward CRUD (**default**) | `Std.Db.Store` + `Std.Codec` | ONE codec per type drives JSON encode/decode **and** dialect-safe DB read/write/schema — no hand-written row mappers. |
| Records, JSON not needed | `Std.Db.Table` | Reflection record↔row mapper (camelCase↔snake_case), no codec to write. |
| Explicit schema / DDL only | `Std.Db.Schema` | Typed, dialect-safe `CREATE TABLE` — one definition, correct on SQLite AND Postgres (no `INTEGER`-millis-overflow / `AUTOINCREMENT`-vs-`BIGSERIAL` drift). Reach the migration tooling with `db = Schema.toProject allTables` (`Store.Project` for `sky db push` / `migrate --gen`; tables/PK/UNIQUE/DEFAULTs and `withIndex` indexes carry). |
| Transactions, custom SQL (grouped aggregates, projections, per-key newest rows, joins of two stores and subquery conditions are Store builders) | `Std.Db` — `query` / `exec` / `withTransaction` + `SqlValue` | The escape hatch the mappers don't model. |

### Default — `Store` + `Codec`

```elm
import Std.Codec as Codec exposing (Codec)
import Std.Db.Store as Store exposing (Store)

type alias Product =
    { id : String, name : String, priceMinor : Int, tags : List String }

products : Store Product
products =
    Store.fromCodec "products"
        (Codec.auto { id = "", name = "", priceMinor = 0, tags = [] })
        |> Store.primaryKey "id"

-- write:  Store.insert conn products p  ·  Store.insertMany conn products [p1, p2]
--         Store.update conn products p (by PK)  ·  Store.upsert conn products p
--         Store.delete conn products "id" "p1"  ·  Store.deleteWhere conn products cond
--         Store.updateWhere conn products cond p  (compound / ownership WHERE)
-- patch:  Store.setFields conn products pk [("stock", SqlInt 5)]  (by PK — only named cols)
--         Store.updateFields conn products cond [("status", SqlString "sold")]  (by Cond)
--         Store.adjust conn products cond [("stock", -qty)]  (atomic SET col = col + delta)
--         Store.insertOrIgnore conn sent row  (1 or 0: the atomic "claim once")
--         Store.upsertWith conn counts row { conflictOn = [ "day", "event" ], onConflict = [ Store.addExcluded "count" ] }
--         Store.updateSet conn lines cond [ Store.setCol "wanted_at" "status_at" ]  (column / CASE SET)
--         Store.copyInto conn target query [ ( "id", Store.from "id" ) ]  (INSERT … SELECT)
--         Store.updateFieldsReturning conn jobs cond sets  (the updated rows, RETURNING)
-- read:   Store.all conn products  ·  Store.findBy conn products "id" "p1"
--         Store.query invoices |> Store.groupBy [ "customer_id" ] |> Store.aggregate tallyCodec [ ... ] |> Store.toRows conn
--         Store.join invoices customers (Store.on "customer_id" "id") |> Store.toPairs conn
--         Store.selectRaw conn projCodec "<any SQL>" params
```

`Codec.auto` columns (and JSON keys) are **snake_case** by default — `priceMinor`
→ `price_minor`, the DB convention — so a plain `Codec.auto blank` works against a
standard schema (`Codec.autoCamel` keeps camelCase); use an explicit
`Codec.field "col" .field` codec only for a custom name.

**Schema/DDL builders** pipe onto the store (each accepts the record field OR the
snake column): `serial "id"` (auto-increment PK) · `unique "email"` ·
`defaultNow "created_at"` · `defaultText/defaultInt/defaultBool "col" v` ·
`touchOnUpdate "updated_at"` (DB-stamped on insert AND auto-bumped to `now()` on
every update) · `defaultWith "id" (\_ -> SqlValue)` (app-computed default, e.g. a
UUID PK) · `generated [ "id", "created_at" ]` (columns `insert`/`update` omit so
the DB fills them). `defaultWith`, `defaultNow`, `touchOnUpdate`, `default*` and
`generated` may also name a column the table has and the codec does not carry
(an external column, such as a `created_at` the record leaves out): the name is
used as written, the Store writes it as the builder says, and it never creates,
adds or drops it, so a migration or a `Std.Db.Schema` table must own it. A
builder problem (an unknown column in `unique` / `index` / `primaryKey`) fails
every verb on the store; it is logged at ERROR level and `sky verify` reports it. `Store.create conn store` emits the dialect-correct DDL;
`Store.upsert` is INSERT … ON CONFLICT DO UPDATE (idempotent config rows).
A default must fit its column (`defaultBool` for a `Bool` field, an enum's
default one of its names), and every `SqlValue` must be of its column's kind:
a text column takes `SqlString`, an int `SqlInt`, a real `SqlFloat` or
`SqlInt`, a bool `SqlBool`, a JSON column `SqlString` holding JSON its codec
reads, `SqlNull` only a `Maybe` field (compare NULL with `isNull`). A
`SqlString` compared with an int column is read as an Int. Anything else is an
`Err` before the statement, the same on SQLite and PostgreSQL.
A time column read as text (a `String` field, `Db.getField`, no `::text` in
the SQL) is PostgreSQL's own text on a UTC server, on every host
(v0.29.1): `timestamptz` as `2026-11-01 02:13:48.987333+00`, `timestamp`
without the offset, `date` as `2026-11-01`. SQLite gives the same shapes. The
text writes back unchanged as a parameter.

**Aggregates and projections** are builders: `groupBy` + `aggregate` with
`key` / `countAs` / `countIfAs` / `sumAs` / `minAs` / `maxAs` (+ `having`),
`select` / `selectColumn` / `distinct`, `latestPer` (newest row per key), the
escaped text conditions `contains` / `startsWith` / `endsWith` / `eqCi` /
`containsCi` (prefer them to `like` for user text), `eqCol` / `gtCol` (column
against column) and `jsonText "props" "key"` (a key of a JSON column). Every
name is checked before the query runs; `Store.toSql conn q` shows the SQL.
**Joins and subqueries** are builders too: `Store.join a b (Store.on "customer_id" "id")`
(`onAll` for several pairs) runs with `toPairs` → `List ( a, b )`, `leftJoin` with
`toPairsMaybe` → `List ( a, Maybe b )`; `whereLeft` / `whereRight` / `orderLeftDesc`
read one side, and a name both stores have is written `"a.col"` / `"b.col"`.
`Store.inQuery "batch_id" (Store.query batches |> Store.where_ … |> Store.column "id")`
and `Store.notExists invoices (Store.correlate "customer_id" "id") cond` put a
subquery in any `Cond`, writes included (one statement). A join of three tables →
`Store.selectRaw codec "<SQL>" params`: you write the SQL, a codec decodes each
row into a typed projection record. Exact signatures:
`sky doc Std.Db.Store` / `sky doc Std.Codec`.

**Compose reads with the query builder** — filters bind as `SqlValue` params
(injection-safe), so you never touch a SQL string:

Conditions are composable `Cond` values — leaves (`eq`/`neq`/`gt`/`gte`/`lt`/`lte`/
`like`/`isNull`/`notNull`/`inList`) combine with `and_`/`or_`/`not_`, applied with
`where_` (multiple `where_` AND together). Values bind as `SqlValue` params
(injection-safe) — `import Std.Db exposing (SqlValue(..))` for unqualified
`SqlInt`/`SqlString`/`SqlBool`. Column names accept EITHER the record field
(`"priceMinor"`) OR the snake column (`"price_minor"`) — the builder resolves
it — and a typo fails fast with the actual column list before touching the DB:

```elm
Store.query products
    |> Store.where_ (Store.eq "active" (SqlBool True))
    |> Store.where_                                 -- grouped OR, AND'd with the rest
        (Store.or_ [ Store.gt "priceMinor" (SqlInt 5000)
                   , Store.eq "category" (SqlString "sale") ])
    |> Store.orderAsc "sortOrder" |> Store.orderDesc "createdAt"
    |> Store.limit 20 |> Store.offset 0
    |> Store.toList conn                            -- terminal: toList / toMaybe / count

-- filter by a TYPED value (enum / Money / Time / Codec.map) via its codec — no
-- manual SqlString/SqlInt, no drift from how the column is stored:
Store.query orders
    |> Store.where_ (Store.eq "status" (Store.sqlOf statusCodec Shipped))
    |> Store.toList conn

-- transactions stay in the Store namespace (alias over Db.withTransaction);
-- Store ops compose by taking the `tx` handle:
Store.transaction conn (\tx ->
    Store.insert tx orders o
        |> Task.andThen (\_ -> Store.insert tx orderItems i))
```

Only drop to raw **`Std.Db`** (`query` / `exec` / `withTransaction` + `SqlValue`)
for CTEs / window functions / joins of three tables the builders don't model. **Import both qualified**
(`import Std.Db.Store as Store` + `import Std.Db as Db`) — never `exposing (..)` on
both, since `query`/`migrate` overlap; qualified is the intended usage.

`Codec.auto blank` derives the codec from a **zero-value witness** record:
scalars → columns, `Maybe` → nullable, `List`/nested-record → JSON blob, nullary
enums → readable names, a custom type with plain payloads → a tagged object.
A variant carrying a `Decimal`, `Money`, `Json.Value` or a type variable is a
builder problem (`Codec.problems`): such a field needs an explicit codec — build one
with `Codec.object`/`Codec.field`/`Codec.buildObject` (records; `Codec.inline
.part partFields` writes an embedded record's fields flat, beside the outer
record's own, with no nested object) or `Codec.taggedUnion`/`Codec.var0..3`
(ADTs). Run `sky doc Std.Codec` for those.

### Schema migrations — committed files, no live DB needed

```bash
sky db init                    # scaffold db/migrations/ + db/schema.json
sky db migrate --gen add_stock # diff types vs snapshot → a committed migration file
sky db status                  # ✓ applied / ○ pending vs the live ledger
sky db check                   # live DB vs the code: tables, columns, types, NULL, defaults, indexes + the ledger (read-only; exit 1 on drift)
sky db check --sql [--write]   # the SQL to match the code (unsafe steps commented); --write saves the safe ones as a migration
sky db check --code            # columns the code lacks or reads as another type; record + Codec + Store stubs for unknown tables
sky db migrate                 # apply committed migrations (dialect-correct, once each)
sky db seed                    # run the entry module's  seed : Db -> Task Error ()
sky db reset [table]           # empty data (all declared tables, or one); keeps schema + ledger — prompts / --yes
sky db drop [table]            # drop tables (all + ledger, or one); fresh "never migrated" state — prompts / --yes
```

`sky db check --write` orders table creation, column additions and indexes for
both adoption and fresh replay. It refuses incompatible snapshot repairs and
constraint-index drops. A snapshot-only unique index can reuse an equivalent
ordinary UNIQUE constraint at application time. Explicit named indexes keep
their normal behaviour.

`Store.migrate`, `sky db push` and `--gen` follow one rule: a `Maybe` field is a
nullable column, any other field `NOT NULL DEFAULT <declared default, else
zero>` (`defaultInt` / `defaultText` / `defaultBool` / `defaultFloat` /
`defaultNow`), and an existing column is never altered. Declare indexes on the
store: `Store.index [ "customer_id", "created_at" ]`, `Store.uniqueOn [ "code" ]`
(required columns), `Store.uniqueWhere [ "slug" ] (Store.neq "slug" (SqlString ""))`.

### Running PostgreSQL in development

`Std.Db` is dialect-safe across SQLite and Postgres, but the gap is real — an
exact decimal (`Codec.decimal`, `Codec.moneyIn`) is `NUMERIC` on Postgres and
`TEXT` with a Sky collation on SQLite. If production is Postgres, develop on
Postgres.

```bash
sky db start | stop | ps       # a per-project cluster on a unix socket
sky build --embed src/Main.sky # bundle PostgreSQL INTO the binary → ./sky-out/app --embed
```

Opt in with `[database] embedded = true` in `sky.toml`. **The app never knows
which tier it is in** — it consumes a DSN (`<PREFIX>_DB_PATH`, or
`DATABASE_URL`); only the provisioner changes. `sky run` supervises the cluster
for you; in production an operator sets a DSN and the same binary just works.
Passing `--embed` *and* an explicit DSN is an error, not a precedence rule.

`sky db start` needs PostgreSQL binaries — `SKY_POSTGRES_BIN`, a provisioned
bundle, or a system install.

**Where embedded PostgreSQL can run.** `sky db provision --embed` fetches a
self-contained, **glibc**-linked bundle (`postgres-bundle-v18.6`) — it needs a
glibc userland with `libstdc++`, a **durable writable data dir**, and the run
user present in `/etc/passwd` (the runtime's created-user path handles the last):

| Target | Embedded PG |
|---|---|
| macOS / glibc-Linux laptop · EC2 / GCE / any glibc Linux VM | ✅ (a VM's persistent disk is ideal) |
| Container: `debian-slim` / `distroless-base` **+ a mounted volume** | ✅ |
| Container: **Alpine** (musl) or **`FROM scratch`** | ❌ needs a musl/static build |
| **Cloud Run** | ⚠️ warm single instance **+ a mounted volume** only |
| **AWS Lambda / GCP Cloud Functions** | ❌ stateless/ephemeral → use managed PG |
| **Windows** (native) | ❌ use WSL2, or a system PostgreSQL via `DATABASE_URL` |

Rule of thumb: storage that must survive a restart and be single-owner → embedded
PG on a **VM or a container-with-a-volume**; stateless functions → **managed PG**
(Cloud SQL / RDS). Not glibc / not durable → the runtime refuses loudly (a "the
PostgreSQL binaries do not run" check), it does not corrupt or vanish data.

Expose a `db : Store.Project` binding for `--gen`:
`db = Store.project [ Store.toTable products, Store.toTable orders ]`, from
`module Main exposing (main, db, seed)`. On deploy `sky build` embeds the
migrations, so `SKY_DB_OP=migrate ./app` self-migrates with no source tree.

**Connection** comes from config — `SKY_DB_PATH` (SQLite) or `DATABASE_URL`
(Postgres), or `[database]` in `sky.toml`; `Db.connect ()` reads them. The handle
is a **memoised top-level value** (`db = Task.run (Db.connect ())`) — never in Model.

### A local PostgreSQL, so dev runs what production runs

```bash
sky db start        # initdb on first use + start; already running is a no-op
sky db ps [--all]   # this project's cluster, or every one on the machine
sky db stop [--all] # pg_ctl stop -m fast
```

One cluster per project in `.skydata/pg/` (gitignored), on a **unix socket** —
no port to race over and nothing on the network. `sky db start` prints the DSN
to put in `DATABASE_URL`. Tuned small (`shared_buffers = 32MB`), so an idle
project cluster costs tens of megabytes. Needs PostgreSQL on `PATH`, or point
`SKY_POSTGRES_BIN` at a `bin` directory holding `initdb`/`pg_ctl`/`postgres`.

Worth reaching for the moment the app is headed for Postgres in production:
developing on SQLite and deploying on Postgres is how dialect differences reach
users. The app code does not change — only the DSN does.

## Effect boundary — Task everywhere

Every observable side effect returns `Task Error a` (`File.*`, `Http.*`, `Db.*`,
`Time.now`, `Random.*`, `Log.*`, `System.*` except `getenvOr`). Pure stays bare
(`String.*`, `List.*`, `Crypto.sha256`); fallible-pure returns `Result e a` /
`Maybe a` (`String.toInt`, JSON decoders). A root `let _ = TaskExpr` runs the
Task once when its type is known statically, including from an annotation. A wildcard inside a tuple pattern
discards Task data without running it. Ordinary function values and
unconstrained polymorphic discards stay latent. Bridge with `Task.fromResult` /
`Task.andThenResult` /
`Task.onError`. Top-level `apiKey = System.getenv "K" |> Task.run |> Result.withDefault ""`
still needs the explicit `Task.run`. Every `File.*` failure has its kind
(v0.29.1): a missing path is `NotFound`, a refused one `PermissionDenied`, a
path that already exists `Conflict`, anything else `Io`. Match the kind, never
`Ffi`.

**Go FFI (`sky add`) is the one exception, on purpose: it returns `Result
Error a`, not a Task.** The Go call runs where the expression is evaluated, and
the Result reports Go errors, conversion failures, nil-receiver access and
recovered panics as `Err`. Pointers to plain data use `Maybe`; opaque Go nil
handles may be returned and forwarded to another Go binding. Accessing a nil
handle through a method or field yields `Err`.
Handling it at each call site marks where the code leaves Sky's guarantees, so
prefer the stdlib and keep FFI for what it does not cover. To run a call later,
off `update` (for example with `Cmd.perform`), wrap it yourself:
`Task.lazy (\_ -> Pkg.call args) |> Task.andThen Task.fromResult`.
The checker enforces the `Result` (since v0.27.0): code that uses a call's
result as the bare value is an `[E2001]` type error. `Sky.Ffi` (`kernel` /
`call` / `callPure` / `callTask`) is stdlib-only (`[E1011]`, under any
qualifier: `Webview.kernel` is refused too): call the typed stdlib function or
a `sky add` binding. A fetched `.skydeps` package is type-checked like your own
code on every build and gets no `Sky.Ffi`. Run `sky install` after a Sky upgrade:
the Go surface (format 3) types every value by its Go type. A Go value with no Sky
form is its own type (`Pkg.Router`), a Go pointer is a `Maybe` (nil is
`Nothing`), a map keeps its `int` / `float` / `bool` key type, a callback is typed
from the Go signature, an out-of-range integer is an `Err`, and a Sky value where
Go wants an interface is `[E2013]`.

**Top-level bindings are memoised — evaluated once, then cached.** A
zero-parameter top-level binding is a single VALUE: `apiKey` reads the env
once, `db = Task.run (Db.connect ())` opens ONE shared connection pool. If
you need a FRESH value per use — a UUID, the current time, a random number
— make it a function, not a binding: `newId : () -> String; newId _ =
Task.run Uuid.v4 |> Result.withDefault ""`, called `newId ()`. `newId =
Task.run Uuid.v4` at top level freezes to one UUID forever (the compiler
warns). A bare `x = Uuid.v4` (an un-forced `Task` value) is fine.

Two-level error pattern: log a structured line with a short `errId` server-side,
return a user-facing `Task.fail (Error.unexpected ("... ref " ++ errId))`.

## Effect and control-flow style — bind lines, flat and named, not nested

A `let` block chains effects with **bind lines** (v0.32.0). `p <- e` runs `e`
and binds its result to `p` for the rest of the block. The later lines and the
`in` body are the continuation, so

```elm
let
    stats <- Sync.get ref
    next = stats + 1
    _ <- Sync.set next ref
in
    Task.succeed next
```

is `Sync.get ref |> Task.andThen (\stats -> …)` with no nesting. The `andThen`
comes from the type of `e`: `Task.andThen` for a `Task`, `Result.andThen` for
a `Result`, `Maybe.andThen` for a `Maybe`, the decoder module's `andThen` for
a `Json.Decode` / `Std.Db.Decode` / `Std.Config` / `Std.Xml.Decode` decoder,
and for your own type the `andThen : (a -> T b) -> T a -> T b` its module
exposes. A plain `x = someTask` line names the TASK value, not its result.

The rules a bind line follows:

- `=` lines and `<-` lines mix in any order. A bind line splits the block: a
  line cannot see a name defined below a bind line (`[E1001]`, and the hint
  says to move the definition up).
- All bind lines of one block chain ONE type, and the `in` body has it too. A
  `Maybe` bind line in a `Task` block is `[E2001]`: bridge the value first
  (`Task.fromResult`, `Result.fromMaybe`).
- The pattern must match every value: a name, `_`, a tuple, a record. `(Just x)
  <- e` is `[E3001]`: bind the `Maybe` and `case` on it.
- The type of `e` must be known (`[E2015]`: annotate the function `e` calls)
  and must have an `andThen` (`[E2016]`).
- No `x : T` line directly above a bind line. `<-` anywhere but a `let` line
  is `[E0001]`.
- Recursion through a Task bind line is stack-safe, as through `Task.andThen`.

The levers, in order of reach:

1. **Bind lines for a sequence whose later steps need earlier results.** One
   step per line, top to bottom, with `=` lines for the pure values between
   them.
2. **A flat pipeline when each step only feeds the next.**
   `t |> Task.andThen step1 |> Task.andThen step2 |> Task.map finish` is as
   clear as bind lines there.
3. **Name the step.** Lift a long inline expression into a top-level function
   (`handleX x = …`). A named step reads as a sentence and unit-tests on its
   own.
4. **`map` for the terminal pure transform** — `|> Task.map (\x -> f x)`, never
   `|> Task.andThen (\x -> Task.succeed (f x))`.
5. **`map2` / `map3` / `andMap` for INDEPENDENT tasks** whose order does not
   matter and whose results you combine — `Task.map2 mkPair loadA loadB` beats
   two bind lines when `loadB` does not need `loadA`.
6. **`sequence` / `parallel` for a LIST of tasks.** A fixed run of effects that
   only needs "all done" is `Task.sequence [ t1, t2, t3 ] |> Task.map (\_ -> ())`.
7. **The three `Sky.Core.Task` helpers** for the shapes that recur:
   - `Task.bestEffort t` runs `t` and ignores its result and its error (a
     best-effort log line, a cache warm-up).
   - `Task.unless cond t` runs `t` only when `cond` is `False`, so a guarded
     effect is one bind line instead of an inline `if cond then Task.succeed ()
     else …`.
   - `Task.toResult t` gives the outcome of `t` as a `Result` and never fails.
     It handles the error of ONE step: a `case` on the result covers that step,
     where a `Task.onError` around the whole block would also swallow the
     errors of the other steps.
   `Task.toResult` meets `Maybe.toResult`: under two `exposing (..)` imports
   write the qualified name.

8. **`Task.loop` for a loop that can run many times.** Recursion through
   `andThen` is stack-safe (v0.27.0: a Task is run by one interpreter that
   pops an `andThen` before it runs the task its continuation returns, so
   two million iterations finish). `Task.loop` is still the clearer form for
   a poller, a paginated fetch or a read-until-end loop, because its state is
   explicit: `Task.loop step initial` — `step` returns
   `Task.succeed (Loop next)` to go again or `Task.succeed (Done result)` to
   stop, and an `Err` stops the loop with that error. `Task.forever task`
   re-runs a task until it fails. Import the constructors with
   `import Sky.Core.Task as Task exposing (Step(..))`. A recursive call that
   is not behind a continuation (`step (n - 1) |> Task.map f`) runs while the
   task is built, and grows the stack like any strict recursion.

   ```elm
   type alias Pager =
       { cursor : Maybe String, items : List Item }

   fetchAll : Client -> Task Error (List Item)
   fetchAll client =
       Task.loop (fetchPage client) { cursor = Nothing, items = [] }

   fetchPage : Client -> Pager -> Task Error (Step Pager (List Item))
   fetchPage client pager =
       Api.page client pager.cursor
           |> Task.map (nextStep pager)

   nextStep : Pager -> Page -> Step Pager (List Item)
   nextStep pager page =
       case page.next of
           Just cursor ->
               Loop { cursor = Just cursor, items = pager.items ++ page.items }

           Nothing ->
               Done (pager.items ++ page.items)
   ```

Before and after — a visit counter on a `Std.Sync` ref:

```elm
-- Right-drifting: each step is buried in the lambda of the step before it.
recordVisit : Ref Stats -> Task Error Stats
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

-- Bind lines: one step per line, the pure value named between them.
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

A queue flush that skips the send when nothing is pending, retries the send,
and logs on a best-effort basis:

```elm
flush : Ref (List String) -> Task Error ()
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
```

An error handler scoped to one step with `Task.toResult`. A failed
`fetchUser` still fails the whole Task; only a failed `fetchAvatar` falls back
to the default:

```elm
loadProfile : String -> Task Error Profile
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

A boot sequence of migrations, one of them best effort. The stores have
different record types, so the steps cannot go in one `Task.sequence` list:

```elm
boot : Db -> Task Error ()
boot db =
    let
        _ <- Store.migrate db users
        _ <- Store.migrate db orders
        _ <- Task.bestEffort (Store.migrate db auditLog)
    in
        Task.succeed ()
```

`if … else` in value position is clear inline. A branch that returns a `Task`
reads better as `Task.unless`, or as a named `chooseStep : Bool -> Task Error
()`, than as an inline `if … then Task.succeed () else <long task>`.


**Persistence follows the same "highest layer that fits" rule (see Database).**
Model a record table with `Std.Db.Store` + `Std.Codec` by DEFAULT — one codec
drives the schema, the writes, and the TYPED reads (no untyped row access, so a
column change is a compile error). Drop to raw `Std.Db` (`query`/`exec`) ONLY for
what a `Store` cannot express: a join of three tables, a CTE, a window
function, or a query a typed `Cond` cannot state. Keep the two in clearly separated sections of a persistence module.

## Language syntax

```elm
module Main exposing (main)
import Sky.Core.Prelude exposing (..)
import Std.Log exposing (println)

type Msg = Increment | Decrement

update : Msg -> Int -> Int
update msg count =
    case msg of
        Increment -> count + 1
        Decrement -> count - 1

main = println (String.fromInt (update Increment 0))
```

`|>` `<|` pipelines · `::` cons · `\x -> x + 1` lambdas · `(::)` / `(+)` operator
sections (`List.map2 (::) heads tails`) · `let…in` ·
`p <- e` bind lines in a `let` block (see above) ·
`case…of` (exhaustive at every depth: `[E3001]` shows a missing value such
as `Ok Nothing`; add that branch or a `_ ->`) · `{ rec | field = value }` update ·
`import M as Alias exposing (name)`. Triple-quoted multiline strings support
`{{expr}}` interpolation (escape as `\{{`). A let-bound helper function is
polymorphic (`twice x = ( x, x )` works at two types in one body), and
`Module.value.field` reads a field of another module's value. Tail calls
between the functions of one `let` are one loop (a deep walk between them does
not hit `RecursionLimit`); top-level mutual tail calls still use one Go frame
each. There are no higher-kinded types: a type variable with arguments
(`m Int -> m String`) is the error `[E1019]` (v0.35.0). Ordering is Elm's:
`type Order = LT | EQ | GT` and `compare : comparable -> comparable -> Order`
need no import, and `List.sortWith` takes an `Order` comparator
(`List.sortWith (\a b -> compare a.age b.age) people`; swap `a` and `b` to sort
descending). `Decimal.compare` gives an `Order`, `Money.compare` a `Result
Error Order`. Your own `LT` / `EQ` / `GT` constructors win in their module; an
imported one used bare is `[E1017]`, so qualify it.

Numeric polymorphism selects Int or Float before arithmetic runs. Partial
application evaluates supplied arguments once. Captured values stay fixed
across a caller's tail-recursive iterations. See `docs/language/types.md` in
the compiler repository for the type and application rules.
A `()` parameter preserves inferred numeric bounds. Discarded arguments are
evaluated too, including in a tail call.
Unannotated recursive peers share monomorphic types before generalisation.
Forward references preserve inferred bounds through the full helper chain.

**Collection costs.** Every `List` / `Dict` / `Set` / `Array` / `String`
function states its cost in `sky doc` (a `Cost:` line). `x :: xs` is amortised
O(1): cons onto an accumulator and `List.reverse` once. To build a string, cons
the pieces and `String.concat (List.reverse pieces)` once; `++` in a loop is
O(n²). Walk a string with `String.uncons` / `String.foldl`; every String index
counts code points. Use `Sky.Core.Array` for indexed access, and for insert,
remove, join and cut in the middle (O(log n) each). A `Dict` write
copies the map: for many entries build a list and call `Dict.fromList` once.

Every non-aliased `import M exposing (..)` also binds `M.<name>` as an
auto-qualifier. An `exposing` name that the module doesn't export is a hard
error (`[E1011] NOT EXPOSED`).

## Sky.Live essentials

A `web`-target app runs on the **Sky.Live** runtime — the server-driven backend
`App.run appDef` composes when `--target` is `web` (the default). You author it
through `Std.App`: `App.app { init, update, view, subscriptions }` refined by
`with…` builders in a pipe, run by `main = App.run appDef`:

```elm
import Std.App as App

appDef =
    App.app
        { init = init, update = update, view = view, subscriptions = subscriptions }
        |> App.withRoutes [ App.route "/" Home ]
        |> App.withHead headFor      -- optional; also withGuard/withOnNavigate/withConfig/…
        |> App.withNotFound Home      -- required for web (compile-enforced)

main =
    App.run appDef
```

`App.withRoutes` takes `App.route "/path" page` / `App.routeParam "/p/:id" mk` /
`App.api "/x" handler`; `App.withConfig (App.WebConfig { App.webDefaults | port =
8000, inputMode = Just "debounce" })` sets the port and input mode; cross-cutting
log/database/telemetry go through `App.withBase { App.baseDefaults | … }`. See
the migration table earlier in this file and `sky doc Std.App` for the full
builder set. The remaining Sky.Live facts below describe what the `web` backend
does at run time. `init` runs
per-session (a reload restores Model from the store; it does NOT re-run `init`).
`init` receives a `req` with `path` / `query` / `params` / `method` / `headers` /
`cookies`. `update msg model` returns `(Model, Cmd Msg)`; `Cmd.perform task ToMsg`
runs a task in a goroutine and dispatches the result back over SSE.

Wire-event args: text/select → `[value : String]`; number/range → `[Float]`;
checkbox → `[Bool]`; submit → `[formData]` (a `Dict String String` or a typed
record alias); keydown → `[key : String]`. Radios: one `onClick (Choose v)` per
label, not `onInput`.

Password forms use `onSubmit` with a typed record (`DoSignIn AuthCreds`), never
`value=`/`onInput` on the password input — so the secret never enters the Model
or the session store, and password managers don't re-prompt.

`onSubmit` takes a plain `Msg`, a `record -> Msg`, or a `Dict String String -> Msg`.
Every field of that record must be `String`, `Int`, `Float`, `Bool`, or a `Maybe`
of one of those — anything else is a compile error (`[E2010]`). A submitted field
is decoded strictly: `"42"` becomes `42`, a ticked checkbox becomes `True`. A
`String` field with no control is `""` (as HTML submits an empty input), a `Bool`
`False`, a `Maybe` `Nothing`; a number that is missing or does not parse drops
the submit with a logged `FormDecode` error (never a silent `0`). Name each form control
(`Ui.name "age"`) after its record field.

Prefer typed pub/sub topics: `orders = PubSub.topic "orders" orderCodec`, then
`Cmd.publishTo orders x` (or `PubSub.publishTo`) and `Sub.subscribeTo orders
GotOrder` (`GotOrder : Result Error Order -> Msg`); a per-room or per-user topic
is `PubSub.topicOf key (PubSub.topicFamily "room" codec)`. The string API takes a
literal or a top-level `String` constant only (a computed topic is `[E2019]`),
and every `Cmd.publish "orders" x` and `Sub.subscribeTopic "orders" toMsg` must
agree on the payload type, or the build fails naming both sites (`[E2011]`).
`==` on a function or a `Secret` is `[E2018]`: compare secrets with
`Crypto.constantTimeEqual`.

## Commands

```sh
sky init [name] [--production]  # new project — SQLite default; --production = Postgres one-DB + docker-compose
sky build src/Main.sky       # compile → sky-out/app
sky run src/Main.sky [-- args] # build + run; args after -- reach System.args (--profile for runtime CPU/mem/hang profiling)
sky check src/Main.sky       # type-check + go build (keeps no binary — but DOES compile)
sky check --format json src/Main.sky   # NDJSON diagnostics on stdout, for CI and tools (also build / test / fmt --check)
sky check --security         # source security check: request data to SQL / commands / files / URLs / raw HTML, secrets; exit 1 on a finding
                             #   --format sarif --out sky.sarif for GitHub code scanning (docs/security/check-security.md)
sky verify                   # one-shot project gate: fmt + check + build + stores + audit + tests
sky audit                    # known vulnerabilities in the app's generated Go (govulncheck + OSV); names the fix
                             #   --ignore <ID>=<YYYY-MM-DD>:<reason> sets one finding aside until that day
                             #   --vex FILE also writes the findings as OpenVEX (--format cyclonedx for CycloneDX)
sky audit --licences         # the licence of every linked Go module against a policy (--policy FILE); exit 1 on a refusal
sky audit --posture --env-file prod.env   # production security posture: builders in code + env NAMES (never values); exit 1 on a finding
sky test tests/MyTest.sky    # Sky.Test runner (SKY_TEST_JSON=<path> also writes a per-case JSON report)
sky test tests/A.sky tests/B.sky --coverage   # + which functions and case arms ran → .sky-coverage/
sky coverage report [--by-module] [--format json] [--all]   # the coverage per Sky module, function, case arm
sky fuzz src/Main.sky [--target web:app]   # coverage-guided no-panic model fuzz of update; a Sky.Spa target adds the differential split oracle; --forge sends forged RPCs to the built backend
sky fmt src/Main.sky         # format (always run after editing .sky)
sky doc <Module> | --list    # API docs (the source of truth for signatures)
sky doc --diagram <kind>     # architecture diagram from the typed IR: components (C4) | wire (DFD) | journey | telemetry; --format puml|md|svg
sky doc --evidence sbom      # SBOM of the last build: CycloneDX 1.6, or --format spdx for SPDX 2.3; --out FILE
sky doc --evidence posture   # the posture report as Markdown (--format json); --env-file FILE reads names only
sky watch src/Main.sky       # rebuild + restart on save
sky add <go/pkg> | remove | install | update   # Go FFI deps
sky add ./local/dir          # a local Go module (go.mod) or Sky package (type-checked with your code), by path
sky package --release --target mobile:ios   # signed store artefact → sky-out/release/ (also mobile:android, desktop:mac)
sky package --release --target mobile:ios --upload testflight   # + validate and upload to TestFlight (SKY_ASC_KEY_ID/ISSUER_ID/KEY_PATH)
```

**Build speed and CI caches.** Every `go build` Sky runs passes `-trimpath`, so
a project's compiled packages are reused from any directory; a panic stack
trace then names files by module path (`sky-app/main.go`). `--no-trimpath` (or
`SKY_GO_TRIMPATH=0`) builds without it, and `sky run --profile` always does. In CI, cache
`~/.sky/go-build` (Sky's Go build cache), `~/go/pkg/mod` (Go modules) and
`~/.cache/sky/precompress` (the `.gz` / `.br` bundle results), keyed on the OS
and a hash of `sky.toml` + `sky.lock`. `actions/setup-go`'s own cache saves
`~/.cache/go-build`, which Sky does not use (`cache: false`). Never restore a
cache an untrusted job (a fork's pull request) can write into a release or
deploy job: a build cache is trusted as compiled code. Pin Go FFI modules to
exact versions (`"v1.6.0"`, not `"latest"`) and a rebuild skips `go get`. On a
small runner, `--go-jobs <n>` caps parallel compiles. Details: `docs/tooling/cli.md`
("Caching builds in CI").

**Sky.Spa entries auto-split.** Building the same `App.app` source to a client
target (`--target web:app` · `desktop:mac` · `tablet:ipad` · `mobile:ios`)
synthesises a Spa app and runs the Sky.Spa auto-split: `sky build src/Main.sky`
derives + builds a wasm frontend + native backend under `.split/` (no manual
`sky spa-split`), and `sky run src/Main.sky` runs the backend — it serves the
frontend + `/_rpc` same-origin. `--target desktop|ios|android` (frontend shell)
and `--embed` (bundle PostgreSQL into the backend) COMPOSE with the split. A
native shell (`mobile:ios|android`, `desktop:<os>`) loads the backend at
`App.withAppUrl "https://app.example.test/"` (read at build time; a literal or
a top-level `String` constant), or `SKY_APP_URL` at build time, which wins; with
neither it loads the dev default on `PORT` (8951). An app with no server part
(no server `update` arm, no `App.api`, no server push, no signed session) can
carry its client inside the app instead: `App.withBundledClient` (no backend,
opens offline, no remote origin reaches `Native.*`; the build names each arm
that needs a server, and refuses it with `withAppUrl` / `SKY_APP_URL`). If the device must hold its
own end-to-end keys (Noise, CPace, Kx, Sign, Kdf), add `App.withClientCrypto`:
those run in the client, a key field must be a `Maybe`, and the build refuses
any flow that sends a key to the server (docs/skyspa/client-crypto.md). The
other way round, data the SERVER must keep from the browser (every model
field reaches it) goes in session state: `App.withSessionState
(Session.state codec fresh)`, read and changed with `Session.get` /
`Session.update` in server arms (docs/skyspa/session-state.md; the state in
the model, a Msg or a topic is `[E2020]`). A client re-sends a transiently
failing request by itself (backoff, `Retry-After`, in failure order) and
shows "Reconnecting…" after 3 s, so `App.withRpcError` receives FINAL errors
only (write no network banner); `Sub.connection` reports
`Online | Reconnecting | Offline { pending }` for your own indicator, and
`Sub.everyWithTime` gives a tick that carries its time (a tick is a wake-up,
not a clock). Declare each native
permission with the text its prompt shows (`Bundle.withUsage Bundle.Camera
"…"`; `Native.authenticate` needs `Bundle.FaceId` and `Native.scanCode`
needs `Bundle.Camera`, and the iOS / Android build fails without it), Apple
entitlements with `Bundle.withEntitlement`, the App Store export compliance
answer with `Bundle.withEncryption Bundle.ExemptEncryptionOnly`, keep secrets in `Native.secureSet`
(Keychain / Android Keystore; `Err Unavailable` in a browser, never
`localStorage`), scan a QR code or barcode with `Native.scanCode`, insert text
at a textarea's caret (an editor's "Insert" menu) with `Native.insertAtCursor
"body" "{{first_name}}"` (it yields the new value and uses the selection the
person left when focus moved to the menu; `Err Unavailable` on Sky.Live), read or set a
control's selection with `Native.selection` / `Native.setSelection` (positions in
characters), and make the
store build with `sky package
--release` (it refuses a local or `http` backend address). Guide:
`docs/skyapp/native.md`. `sky
check` runs the same split and checks both legs, so it agrees with `sky build`;
`sky spa-split <entry>
--out <dir>` is the explicit form when you want the split trees kept at a path.
Each `/_rpc/<Msg>` is a `Server.rpc` route: it takes only same-origin
`application/json` POSTs (403 otherwise; behind a proxy that rewrites `Host`,
set `SKY_PUBLIC_URL`), and `GET /_sky/sub` streams a topic only when the app's
own `subscriptions`, run on the verified session model, names it. A topic keyed
on a non-session model field is refused: key per-user topics on the session.
The split's session cookie is `sky_spa`, `__Host-sky_spa` over HTTPS (the
plain one is refused there; over HTTP an old `sky_sid` one moves over on the
next request), a signed token with a session id: sign-out (the client
clearing its `Session` field, or a server branch that changes it) ends that id
in the session store, so a copy of the cookie from before sign-out is refused.
Several replicas need a shared store (`[live] store` / `SKY_LIVE_STORE` =
`postgres` or `redis`) as well as a shared `SKY_SPA_SESSION_SECRET`. Production
refuses to start with no store and an unwritable data dir. A link to a path with
no client route (or a `Spa.serverRoute` path) is a full page load. A handled
client `Err` is never logged as an RPC failure; call `Spa.reportRpcFailure` for a
real unhandled one. A `Dict k v` field crosses the wire through `Codec.dict`.
A form submitted while the client hydrates (Enter, a phone's "Go" key, a
password manager) is held, and the client submits it once it is live (clicks
before then are not replayed). Text typed into a field before the client is
live reaches `update` once it is live, however it arrived (v0.29.7). A server-rendered
page's POST forms carry the `__sky_csrf` field, and a native form POST to a
page (no JavaScript, or a lost cookie) answers 303 to the same URL, on Sky.Spa
and Sky.Live, never a 403 JSON page.

**Serving a Sky.Spa build — precompress the wasm.** A Go→wasm client is multi-MB
raw (~2.5 MB brotli), so it MUST be served compressed or the first paint drags on
a small host. `sky build` does the compressing for you: it writes the hashed
`main.<hash>.wasm` into `frontend/dist` and precompresses it (and `wasm_exec.js`)
to `.gz` (gzip -9) and `.br` (brotli quality 11, written by `sky` itself; no
`brotli` tool needed). For a quicker edit-rebuild loop, `sky build
--precompress=fast` (brotli 9: seconds instead of tens of seconds, ~18% larger)
or `--precompress=off` (none, and it removes an earlier build's; also
`SKY_PRECOMPRESS=fast|off`); deploy a `max` (default) build. On a machine short
of memory `max` warns and writes the `fast` files instead. The Sky backend serves them itself: a request
that accepts `br` (else `gzip`) gets the `.br` (else `.gz`) file next to the
asset when the build's `dist/sky-precompress.json` lists it and the files still
match it (a Range request ranges over that file); anything else, including a
`.gz` you committed in your own static dir, gets the raw file, gzipped on the
fly. A separate static host in front must be told to use them:

- **Caddy** (what the reference deploys use): `file_server { precompressed br gzip }`
  on the `*.wasm` + `wasm_exec.js` routes — Caddy's own `encode` has no brotli, so
  precompressed `.br` is how you get it.
- **nginx**: `gzip_static on;` for `.gz`, plus the `ngx_brotli` module (`brotli_static on;`) for `.br`.

The wasm is content-hashed and served `immutable`, so it is safe to cache
aggressively — and a CDN in front should be ALLOWED to cache `.wasm` (Cloudflare
does NOT cache it by default; add a cache rule for `*.wasm`), or the origin
re-sends it every visit.

Run `sky verify` before you consider a change done — it runs fmt-clean +
type-check + production build + a Store check (when the entry exposes `db`, no
Store builder names an unknown column) + `sky audit` (no known vulnerability
in the generated Go, its `sky add` modules or the Go toolchain; it needs the
network) + every `tests/*.sky` suite, and exits non-zero on any failure.

**Test mode and mocks (offline scenario tests).** A project with a `.env.test`
file runs `sky test` in test mode: outbound HTTP is mocked, a `[database]`
project gets an ephemeral offline database, and `SKY_TEST_SEED` /
`SKY_TEST_CLOCK_MS` make effects deterministic. `sky test` never takes a
database from `.env`, and test mode never loads `.env` (v0.29.1): put a test
DSN or setting in `.env.test`. A project whose `.env` names a database runs in
test mode even without a `.env.test`, on the throwaway database. A mock is one JSON file under
`tests/mocks/`; an unmatched outbound request fails closed (so the app's error
path runs for free). The shape:

```json
{ "match": { "method": "POST", "urlContains": "/v1/charge" },
  "status": 200,
  "body": "{\"id\":\"ch_test_1\",\"status\":\"succeeded\"}" }
```

`method` and `urlContains` are optional (absent matches anything); first match
wins in filename order; `body` is the response verbatim — paste a captured
payload. For success/pending/failure on one URL, keep separate dirs and pick one
with `SKY_TEST_MOCKS_DIR`. `sky test --scaffold-mocks` writes these skeletons for
you (method + `urlContains` pre-filled from the app's outbound calls; fill the
`body`). `sky fuzz src/Main.sky` folds random `Msg`s through `update` and asserts
no unclassified panic. Full reference: `docs/tooling/testing.md`.

**`sky check` is not a cheap tier.** It is `sky build` minus keeping the
artifact: both invoke `go build` on the emitted Go. Do not design a "fast
check-only" CI step around it — there is no saving to collect, and assuming
there was is how a whole test-architecture proposal got built on a false
premise.

**Put every suite where your runner will find it.** A test file nothing runs is
worse than no test: it reads as coverage and asserts nothing, and it rots
silently until the day someone tries to run it. If you script your own suite
runner, discover suites **recursively** — a flat `tests/*Test.sky` glob hid 22
suites and ~280 assertions in this project's own history, every one of which had
stopped compiling by the time anyone noticed.

## sky.toml

```toml
name    = "myapp"
version = "0.1.0"
entry   = "src/Main.sky"
bin     = "app"          # output binary name

[source]
root = "src"

[live]                   # Sky.Live apps
port  = 8000
store = "sqlite"         # memory | sqlite | redis | postgres
ttl   = 1800

[database]               # persistence
driver = "sqlite"
path   = "app.db"

# There is no [auth] section — Std.Auth is a library. signToken takes the
# secret + TTL as arguments; SKY_AUTH_TOKEN_SECRET (≥32 bytes) comes from the
# environment, never sky.toml. A residual [auth] key warns and does nothing.

[log]                    # structured logging
format = "plain"         # plain (dev) | json (production)
level  = "info"          # debug | info | warn | error

# A tool's own settings (a code generator, a linter) go under [tool.<name>]:
# Sky never reads a [tool.*] section and never warns about it. Any other
# section Sky does not read gets one build warning.
```

### How to pick — and what to change as you grow

Only `name` / `version` / `entry` are required; add a section **only when you use
that feature**. Config precedence is **process env > `.env` > `withX` builder
calls in code > `sky.toml`**, so every value here can be overridden at deploy
time without editing the file (and secrets / connection strings should be —
never commit them). An explicit builder call (`Live.withPort`, `Live.withStore`,
`Live.withStorePath`, `Live.withTtl`, `Live.withIdleEvict`) beats the `sky.toml`
seed but still loses to the operator's environment.

**Security settings are the exception (v0.33.0).** For them the rule is code
first: a `withX` builder sets the value, and an environment variable is a
fallback that may only lower a limit or turn a check on. A weaker setting
(`Csp.off`, `Hsts.off`, `Sky.Config.withCsrf False`, `App.withFrameAncestors`,
`App.withRpcErrorDetail`, `Http.allowPrivate`, `crossSitePost`, a higher body
or recursion limit) is code only, and no `sky.toml` key sets it. The telemetry
exporter variables (`OTEL_*`) and the `Std.Ai` endpoint variables are the
documented exception.

Cross-cutting config (log, database, sessions, jobs, csrf, telemetry) also has a
typed front door — a top-level `config` binding built with **`Sky.Config`**
`withX` builders (`config = Config.default |> Config.withDatabase (…) |> …`),
resolving through the SAME precedence (operator env still wins). It includes
telemetry **storage** tuning — `withTelemetryAggregationWindow` /
`withTelemetryHistogramWindow` (coalesce metric rows to cut DB growth) and
`withTelemetryDbCapacity` (the size-report "near full" flag), and
`withTelemetryQueryKeys [ "page" ]` (query keys telemetry may keep: spans and
logs record route templates, no query string and an anonymised client IP by
default; `withTelemetryUrl UrlPath` / `withTelemetryClientIp IpFull` widen it,
in code only: the `SKY_TELEMETRY_*` env may only narrow these). Run
`sky doc Sky.Config` for the full set; each builder names its `SKY_TELEMETRY_*`
env override.

**Persistence tier by traffic (the quick call — pick one, set `[live] store` +
`[database]` to match):**

| Scale | Sessions + data | Why |
|---|---|---|
| Single instance, **low–medium** traffic | **`sqlite`** | One local file — sessions + app data on one host, survives restart, zero external services. The right default for a prototype or a single VM. |
| Production, **medium–heavy** traffic | **`postgres`** | Shared across replicas → run several instances behind a load balancer; one managed database for durable data + sessions. |
| Production, **global / heavy** traffic | **`postgres` + `redis`** | Postgres for durable data + sessions; Redis adds the cross-instance pub/sub broker (broadcast to users across replicas — chat/collab/presence) and a fast session cache. Set `store = "redis"`, or keep Postgres sessions and point pub/sub at Redis in code with `Sky.Config.withLiveBroker "redis://host:6379"` (or the `SKY_LIVE_BROKER_URL` env, which still wins). |

The app code is identical across all three — you change only the config. `memory`
is dev-only (per-process, lost on restart).

- **`[live] store`** — where Sky.Live keeps session state. Start `memory` (dev;
  lost on restart). One instance → `sqlite` (a local file; survives restart).
  More than one replica → `postgres` or `redis` (shared across instances; `redis`
  also gives the cross-instance pub/sub broker you need for chat / collab /
  same-user-two-devices). **Your app code never changes — only this value** (or
  `SKY_LIVE_STORE`). `memory` and `sqlite` are both single-instance.
- **`[live] ttl`** — session lifetime in seconds (idle sessions slide on activity).
- **`[live] port`** — dev port; a deploy typically sets `SKY_LIVE_PORT` instead.
- **`[database]`** — your APPLICATION data (separate from sessions). `sqlite` for a
  prototype / single host; `postgres` for production / multiple instances. Leave
  the real connection string to `DATABASE_URL` (env), not the committed file.
- **No `[auth]` section** — `Std.Auth` is a library, not a config layer, so
  there is nothing to seed. The inert block was deleted; a residual `[auth]`
  key now warns. Configure it from code: `Auth.signToken` takes its secret + TTL
  as arguments, so pass the secret from your own environment variable
  (`SKY_AUTH_TOKEN_SECRET`, ≥32 bytes) rather than expecting the file or the
  runtime to supply it.
- **`[log]`** — `plain`/`info` while developing; `json`/`warn` in production (JSON
  logs are what a log aggregator ingests).

**Going to production — set these via env (not the file):** `ENV=production`
(locks the dev console + banner off, gates `/_sky/metrics` behind auth),
`SKY_CONSOLE_AUTH=token` with `SKY_CONSOLE_TOKEN` (or `SKY_CONSOLE_AUTH=app` with
`App.withConsoleAuth`, so the app's own admins open the console); every token
(`SKY_CONSOLE_TOKEN`, `SKY_ADMIN_TOKEN`, `SKY_CONSOLE_HUB_TOKEN`, …) is 32 bytes
or more (`openssl rand -hex 32`), or a production app refuses to start; a SHARED `SKY_LIVE_STORE`
(`redis`/`postgres`) **and** load-balancer sticky sessions (a proxy-issued affinity
cookie: the session cookie is `__Host-sky_sid` over HTTPS and changes value at
sign-in) if you run more than one replica. Key per-session data by
`Live.sessionKey ()`, never by the session cookie. The connection URL
decides TLS to PostgreSQL and Redis: write `sslmode=verify-full` and
`rediss://` (with `sslrootcert=/path/ca.pem` for a private CA) to require
verified TLS, or declare plaintext (`sslmode=disable`, `redis://`) behind a
service mesh. In production a remote PostgreSQL URL with no `sslmode` whose
connection is not verified TLS gets a start-up warning.

## Security in the development loop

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
   [`docs/security/check-security.md`](https://github.com/anzellai/sky/blob/main/docs/security/check-security.md#github-code-scanning) ("GitHub code scanning") to
   `.github/workflows/sky-security.yml`. Run `sky verify` in the same CI.
   Before a production deploy, run
   `sky audit --posture --env-file <deploy env>`.

The rules and their fixes:
https://github.com/anzellai/sky/blob/main/docs/security/check-security.md.
The defaults and the threat model:
https://github.com/anzellai/sky/blob/main/docs/security/README.md.

## Non-negotiables

- **Types over strings for errors** — `Result Error a` / `Task Error a`, never `Result String a`.
- **DB defaults to `Std.Db.Store` + `Std.Codec`** — one codec per record table drives the schema, the writes, and the TYPED reads. Drop to raw `Std.Db` (`query`/`exec`) ONLY for what a `Store` cannot express (a join of three tables, CTEs, window functions, a query no typed `Cond` states); keep those in a clearly separated section. Never hand-write a row mapper for a plain record table.
- **Effect chains stay flat + named** — bind lines (`user <- fetchUser id` in a `let` block, v0.32.0) for a sequence whose later steps need earlier results, flat `andThen`/`map` pipelines where each step only feeds the next, named step functions over long inline lambdas, `sequence`/`map2` for independent tasks, and `Task.bestEffort` / `Task.unless` / `Task.toResult` over a repeated `onError` / `if`. A loop that can run many times reads best as `Task.loop`; recursion through `andThen` or a bind line is stack-safe. A plain `x = task` line names the `Task`, not its result. See **Effect and control-flow style**.
- **No raw HTML/JS** — `Std.Ui` escapes everything. `data-sky-eval` is gone (no runtime path evaluates a string); use `data-sky-path` for URL sync. An attribute or tag name that is not a valid name, an inline `on…` handler and `srcdoc` are never written (v0.33.0): bind events with `Std.Html.Events` / `Ui.on…`.
- **Secrets are typed** — secret-bearing args are the opaque `Sky.Core.Secret.Secret` (redacts itself in every log/JSON path): `Auth.signToken`/`verifyToken`, `Jwt.hs256`/`rs256`, the `Crypto` AEAD keys, `Http.withBearer`/`withApiKey`, and since v0.33.0 every password and token (`Std.Auth`, `Jwt.decode`, `Middleware.withBasicAuth`, `Std.Email`); `Cli.readPassword` returns one. The `Std.Crypto` key types (`Sign.SecretKey`, `Kx.SecretKey`) are opaque the same way and export only to a `Secret`. Wrap with `Secret.fromEnv "VAR"`, unwrap only via `Secret.reveal`. Never `fmt.Sprintf("%v", secret)`.
- **AEAD encrypt is a `Task`** (it draws a random nonce): `Crypto.xchachaSeal key pt |> Task.andThen …`, or `Task.run` where a `Result` is needed. Prefer `xchachaSeal` over `aesGcmEncrypt`.
- **Types the checker enforces (v0.27.0)**: a top-level value with no parameters is not polymorphic inside a `Ref`, `Cache`, `Codec` or `Table` (`[E2012]`: give it a concrete type); `any` in your own signature is a hole the body fills, not a cast; ordering (`<`, `compare`, `List.sort`, `Set`) needs a `comparable` type; `Codec.auto`, `App.withDurable` and `Auth.signToken` need an encodable type (no function, `Secret`, key or handle); `Auth.verifyToken` returns `Result Error Json.Value`; a `Cookie` goes through `Server.addCookie`. Upgrading from v0.26: https://github.com/anzellai/sky/blob/main/docs/migration/v0.27.md lists every change, old code and new code. Upgrading from v0.32: https://github.com/anzellai/sky/blob/main/docs/migration/v0.33.md (passwords and tokens are a `Secret`, an app that builds for Sky.Live builds for `web:app` with no extra builder). Upgrading from v0.33: https://github.com/anzellai/sky/blob/main/docs/migration/v0.34.md (a remote PostgreSQL URL with no `sslmode` gets a start-up warning when it is not verified TLS, console sessions sign in again, Go 1.27.5 or 1.26.12). Upgrading from v0.34: https://github.com/anzellai/sky/blob/main/docs/migration/v0.35.md (`compare` returns an `Order` and `List.sortWith` takes an `Order` comparator, a type variable with arguments is `[E1019]`).
- **Money is `Std.Money`**, never `Float`.
- **Time zones are `Std.Time`**. It has the full IANA zone database, embedded, on the server and in the client. Never keep your own zone or offset table.
- **Models are slots, configured in code with env overrides** (v0.28.0): `chat = Endpoint.provider (Endpoint.endpoint "chat" |> Endpoint.withLocal (Local.model Local.devModel))` runs a managed local `llama-server` with the pinned Qwen2.5 0.5B model in development and no setup; production sets `SKY_AI_<SLOT>_URL` (+ `_KEY`, a `Secret`) and the same binary calls the remote server. No `sky.toml` keys for AI. A down remote never falls back to local; a full slot is `Unavailable` (Overloaded), a slow one `Timeout`. `sky ai ps` / `sky ai stop <slot>` show and stop engines. See `docs/ai/local.md`. A fine-tuned adapter is a registry version: `Registry.promote` needs the `Eval.Passed` of a suite run with `Eval.runAs (Registry.label v)`, and a slot with `Endpoint.fromRegistry` + `Endpoint.withAdapter "registry:<name>@prod"` serves whatever `prod` points at (`sky ai promote | rollback | lineage`). The lifecycle is driven from `src/Ai.sky` (`module Ai exposing (pipeline)`, `Std.Ai.Pipeline`): `sky ai eval <suite> --against prod` is the merge gate for a model change (exit 1 on a regression); never `--promote-to` or `--force` past a red gate. See `docs/ai/pipeline.md`. Train the adapter with `Std.Ai.Train`, a durable workflow. Set `SKY_AI_TRAIN_BACKEND=fake` in `.env.test` so `sky test` simulates the trainer offline. See `docs/ai/train.md`. To train on Google Cloud, use `Train.withBackend Train.Vertex` with a budget, and serve with `Std.Ai.Serve` on Cloud Run; test both with `SKY_AI_GCP_ENDPOINT=http://sky-gcp.invalid` in `.env.test`. See `docs/ai/deploy-gcp.md`.
- **JSON decoding is strict on a present value (v0.27.12)**: `Pipeline.optional name dec default` gives `default` only when the field is absent or `null` (or the input is not an object); a present value `dec` rejects is an `Err` naming the field. Say a lenient fallback out loud: `Pipeline.optional "n" (Decode.oneOf [ Decode.int, Decode.succeed 0 ]) 0`. `Decode.nullable` (null is `Nothing`, a wrong type is `Err`), `Decode.maybe` (any failure is `Nothing`) and `Decode.null` are as in Elm. `Codec.maybe` follows the same rule (v0.29.0): only `null` is `Nothing`, and any other value must decode as the inner value at any depth (a bad element of a `List (Maybe a)` is an `Err`, also on a `Std.Db.Store` read). An object whose keys you do not know in advance reads with `Decode.dict` / `Decode.keyValuePairs` (byte-wise key order; an error names the key, `at .scores["bob"]: …`) and writes with `Encode.dict`; a recursive type uses `Decode.lazy` / `Codec.lazy` (v0.31.0). JSON text that repeats a key in one object (`{"a":1,"a":2}`) is an `Err` naming the key, in every decoder, `Codec` and `Std.Db.Store` included (v0.31.0). `Codec.dict` with a scalar key codec (`Codec.string`, `Codec.int`, `Codec.float`, `Codec.bool`, `Codec.char`, `Codec.enum`) writes a JSON object, byte for byte what `Codec.auto` writes for the same `Dict` field, and still reads the `[key, value]` pairs array older versions wrote.
- **Numbers**: `toFloat : Int -> Float` is in the Prelude (as in Elm); Float to Int is `Math.round` / `floor` / `ceil` / `trunc`.
- **Reserved words**: `module exposing import as type alias if then else case of let in` cannot be names (one parse error names the word). `foreign`, `where` and `port` are ordinary names.
- **`sky fmt` after editing**, **`sky verify` before shipping.**
- **Production gate**: set `ENV=production`, and `SKY_CONSOLE_AUTH=token` with `SKY_CONSOLE_TOKEN` (32 bytes or more, like every shared secret: `openssl rand -hex 32`, or the app refuses to start) and, recommended, `SKY_CONSOLE_TOTP_SECRET` (a base32 authenticator secret; the token sign-in then asks for its code; without it the token alone signs in and `sky audit --posture` names it), or `SKY_CONSOLE_AUTH=app` with `App.withConsoleAuth check` (the app's own admins open the console; everyone else gets 403; `role = "operator"` in the identity's claims for operator actions), or `App.withConsoleOidc { issuer, clientId }` with `App.withConsoleOperators [ ... ]` (OpenID Connect sign-in); every console action writes a `Std.Audit` event; use a shared session store (redis/postgres) + sticky sessions when you run more than one replica. To bound a burst of `/_rpc/<Msg>` or `App.api` requests, add `App.withAdmission (Admission.policy |> Admission.withLimit Admission.Rpc 64)` (`import Std.Admission as Admission`); `SKY_ADMISSION_RPC_LIMIT` / `SKY_ADMISSION_API_LIMIT` may only lower it. A request over the limit gets 503 with `Retry-After` at once, and the client re-sends it. Request bodies are 1 MiB by default for `App.api` (`App.withMaxBody` raises it, a 413 names the builder); a multipart upload is parsed only on a `Server.withMaxUpload` route, its files are deleted when the handler's Task ends. Content-Security-Policy: every Sky page works under `script-src 'self' 'wasm-unsafe-eval'` with no hashes and no `'unsafe-inline'` (the scripts are same-origin files); the runtime sends it by default in every mode (v0.33.0; it never overwrites a policy the app set), so an inline `<script>` or a third-party host is blocked: put script in a same-origin file and add hosts in code with `App.withCsp (Csp.policy |> Csp.allowImages [ "https://img.example.com" ])` (`Std.Csp`; `Csp.off` for a proxy that sends its own) and `App.withFrameAncestors [ "'self'" ]` (both code only; `SKY_CSP=off` and `SKY_LIVE_FRAME_ANCESTORS` are ignored). A cookie-carrying POST to `App.api` from another site gets 403 (list the origin in `Middleware.withCors`, or mark the route `Server.crossSitePost`); CSRF is turned off only with `Sky.Config.withCsrf False`. Security builders (v0.33.0, `Std.App`; a twin in `Std.Live`, the server-wide ones in `Server.listenWith settings`): behind a proxy `App.withTrustedProxies [ "10.0.0.0/8" ]` (or `withTrustedProxyHops 1`; `SKY_TRUSTED_PROXIES` / `SKY_TRUSTED_PROXY_HOPS` may only narrow it and alone are refused), session length `App.withConfig (WebConfig { webDefaults | ttl = Just "8h" })` (`SKY_LIVE_TTL` and `SKY_LIVE_IDLE_EVICT` may only shorten it), a slow upstream `Http.withTimeout ms` (`SKY_HTTP_CLIENT_TIMEOUT` may only shorten it), over HTTPS `App.withHsts (Hsts.on 31536000)` (`Std.Hsts`), limits `withMaxBody` / `withMaxUpload` / `withEventRate { perSecond, burst }` / `withMaxSessions` / `withRecursionLimit`, `withPublicEgress` (every outbound request refuses private addresses; `Http.allowPrivate` opens one), `withOriginsOnly` (every outbound request must be built with `Http.atOrigin`; `SKY_HTTP_EGRESS=origins` may only turn it on), `withServerTimeouts { readHeader, read, write, idle }` (milliseconds, for a handler that needs a longer timeout; `SKY_HTTP_*_TIMEOUT` may only shorten them), a `web:app` server `withSession "session"` (`withRpcErrorDetail` only while you debug), and `withConsoleEmbedOrigin`. A bad value stops the app at start, naming the builder. Behind a proxy you did not name, every client has the proxy's address (`withTrustedProxyHops 1` on Cloud Run). HSTS (`max-age=31536000`) is on for production responses over HTTPS. A bind off loopback locks the console and `/_sky/metrics` whatever `ENV` says, and a production app refuses to start with a test-only variable set (`SKY_TEST_*`, `SKY_EMAIL_DRY_RUN`, `SKY_LEAK_PROBE_TOKEN`, `SKY_SPA_FORGE_EFFECTS`). `SKY_AUTH_TOKEN_SECRET` is **not** a runtime setting — nothing in the runtime reads it (`sky_sid` is unsigned random hex, and `Auth.signToken` takes its secret as a Sky-level *argument*). It is a convention in your own code that only `sky doctor` knows about: if you use `Std.Auth`, whatever variable you feed into `Auth.signToken` must be ≥ 32 bytes; if you don't, setting it changes nothing.
- **WebSocket from a Task, Live inside a Task program**: outside a TEA loop read a socket with `WebSocket.receive` / `receiveWithin ms` / `forEachMessage` (one reader per socket: a Sub or a Task, not both). A server that needs the frame type uses `Ws.withOnFrame` (`Text` / `Binary`). A `web:app` client holds its own socket over the browser WebSocket API (`WebSocket.connect "/ws"` is same-origin; serve it with `App.api "GET /ws"` and `Ws.upgrade`), and runs every Msg once, in arrival order, with several server RPCs in flight together. A server arm whose model write reads no server data runs async (the client makes the write at once, also through `case` / `if` / `let` and top-level helpers called with all their arguments), and its `Cmd.none` branch sends no request and dispatches nothing, as on Sky.Live; an arm whose write needs server data holds later Msgs until it answers, and the build's `holds later Msgs` note names it and the change that makes it async. While keystroke Msgs wait behind such a hold the client leaves that box's value alone (it keeps its letters and caret), and an input Msg the split proves commutes with the hold (`Spa.withHoldFree`) runs at once. `App.withLatestRpc [ "Search" ]` makes a Msg's server call latest-wins: a newer call from the same page cancels the older one (its answer is dropped, its outbound HTTP and database statement stop); list only a Msg whose arm may stop part way. To run a Sky.Live UI next to other work, `App.withEmbedded` the app and `Task.spawn (App.run app)`: no signal handler, no process exit, a failure to start is its Task's `Err`. To stop it again, `App.serve app` returns an `App.Running` once listening (`App.address` gives `host:port`, port `0` picks a free one) and `App.stop` stops it gracefully. Each served app has its own session cookie (`sky_sid_<name>`): name it with `App.withName "<name>"` (port 0 with a durable store needs the name).
- **JavaScript that sends a Msg** (a sign-in callback, a map widget): `window.__sky_send("AuthChanged", [ token ])` has no handler id, so Sky.Live accepts it only for the constructors named in `App.withDirectSend [ "AuthChanged" ]`. Any other constructor gets 403 (default: none accepted). Never list a `Msg` the server makes (a `Task` result) or one whose payload comes from your view, and check in `update` that the session may do what the `Msg` asks. Events the view binds need no declaration.
- **No cookies** (a native shell or web view that drops `Set-Cookie`): `App.withSessionTransport HeaderToken` carries the Sky.Live session in the `X-Sky-Session` header (the header is the CSRF defence; the server stores only a hash of the token). Sky.Live only; a full page reload starts a new session.
- **What a reload keeps (v0.29.0)**: `App.withPersistExclude [ "siteConfig" ]` names model fields the server owns; they never come back from an earlier page (a client target leaves them out of `localStorage` and takes them from the server-rendered seed; Sky.Live refreshes them from `init` on a full page load). `App.withSessionLifetime seconds` sets how long a client (`web:app`) sign-in lasts, the `sky_spa` cookie's `Max-Age` (default 30 days; `SKY_SPA_SESSION_LIFETIME` may only shorten it). A client target saves a model of up to 3,000,000 bytes of JSON (v0.29.9); a larger one, or a write the browser refuses, keeps the copy saved before. Name large server-owned fields in `withPersistExclude`.
- **Who may call a `web:app` server arm (v0.33.0)**: every server arm is a `POST /_rpc/<Msg>` route. An app that builds for Sky.Live builds for `web:app` with no extra builder: the backend refuses what the page could not have sent (a forged server value, an id in no element of a list it sent, a literal the view never sends, a Msg nothing builds), and a client arm that computes a value a server arm reads runs on the server. Check who may run an arm (the session, a role) in the arm or with `App.withGuard guard`, as on Sky.Live. The session (`App.withSession "session"`) must be written by a server arm (a sign-in checked on the server). What the build cannot check is a warning (`[W1100]`–`[W1108]`), never an error. `App.withPublicRpc` / `App.withClientInput` are deprecated no-ops (`[W1105]`): do not write them. The build writes `sky-out/spa-trust.txt` (each check the backend makes).
- **Outbound hosts (v0.35.6)**: a request to your own upstream is `Http.atOrigin origin [ "v1", id ]` from an `Origin` that comes from a variable (`Origin.fromEnv "VAR"`) or a literal (`Origin.fromString "https://…"`, `[E2023]`), never from request data. See the "Outbound HTTP" row and **Security in the development loop**.
- **Untrusted data (v0.33.0)**: fetch a URL a user gives you with `Http.publicOnly`, or add `App.withPublicEgress` for every request (cloud metadata and link-local addresses are always refused, with no opt-out). Check an XML signature over `Xml.sourceOf` the element you read (parse with `Xml.parseWithSource`). Export user text to a spreadsheet with `Csv.encodeSafe`. Insert request data with `Db.insertRowOnly [ "name", "email" ] db table fields` and update with `Db.updateByIdOnly [ "name", "email" ] db table id fields`. Compare secrets with `Crypto.constantTimeEqual` or `Crypto.hmacSha256Verify` (`==` on a `Secret` is `[E2018]`). Never put a secret in a `web:app` model: every field reaches the browser. `sky audit` (also a `sky verify` step) checks the app's Go for known vulnerabilities and names the fix.
- **Regex (v0.29.0)**: compile once with `Regex.fromString` (`Result Error Regex`; `import Sky.Core.Regex as Regex exposing (Regex)`), then `Regex.contains re s` / `find` / `replace` / `split`. Write the pattern triple-quoted so a backslash stays (`"""\d+"""`); a literal pattern is checked at compile time (`[E2014]`).
- **Dev Host guard + WebSocket origins**: outside production a loopback server refuses a `Host` that is not `localhost` / `*.localhost` / a loopback IP (anti DNS rebinding); a dev proxy name, a Codespaces URL or a LAN name needs `SKY_ALLOWED_HOSTS` (comma list, `*.app.github.dev` wildcards; `*` is refused) or `SKY_PUBLIC_URL` (one exact https origin). In production a loopback bind is not access control: put the proxy in front of it. A desktop window mounts no console unless `SKY_CONSOLE_AUTH` names a mode. A `Sky.Http.Server.WebSocket` upgrade needs `Ws.withOriginPatterns [...]` in production (403 without it); outside production only same-host, loopback and `SKY_ALLOWED_HOSTS` origins pass.
- **Sky.Live resilience (automatic)**: an explicitly-configured `store` (postgres/sqlite/redis) that can't connect at boot **fails loud in production** (the app refuses to start) instead of silently using memory — so make sure `DATABASE_URL` is reachable, or set `SKY_LIVE_STORE=memory` to opt in to in-memory sessions. `/_sky/readyz` returns 503 when the store/DB is down. Point health checks at `/_sky/healthz` or `/_sky/readyz`, never at a path your app does not declare: the `App.withNotFound` page is sent with HTTP 404, so a probe on `/healthz` fails unless the app declares it. Keep `view` a **pure** function of the model (no `Time.now`/`Random` in `view`); enable `SKY_LIVE_VIEW_DETERMINISM_CHECK=1` in dev to catch violations.

When a signature or module is unclear, run `sky doc <Module>` — it is complete
and current. This file is not.

Int arithmetic is checked: `+`, `-`, `*`, `^` or negation past the 64-bit
range fails as `NumericOverflow`, never a wrapped number. Use `Math.wrapAdd` /
`wrapSub` / `wrapMul` / `wrapNegate` for a hash or a seed.
Decimal places and computed exponents range from -100000 to 100000. Values
outside this range fail as `NumericOverflow`. `Money.allocate` takes 1 to
10000000 parts. Fewer parts fail as `DivisionByZero`, more as `NumericOverflow`.
A recursion that uses more stack than its budget (min(448 MiB, GOMEMLIMIT /
4)) fails as `RecursionLimit` (a 500 in a server, exit 1 in a CLI). This holds
for a non-tail call, a recursion through a callback (`List.map render
children`) and a walk of a deep value (`==`, `Json.encode`, a view render). Use
an accumulator, a fold or `Task.loop` for deep data. A function whose every
self-call is a tail call is a loop with no stack per step, also when it is
defined in a `let`.
