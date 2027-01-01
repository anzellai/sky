# Sky security

This page states what Sky defends against, the security defaults of a Sky app,
the cryptography Sky offers, and how to verify a Sky release. Report a
vulnerability as [`SECURITY.md`](../../SECURITY.md) says.

## Threat model

**What Sky protects.** A Sky app's users, their sessions and their data, and
the host the app runs on. Sky aims for "if it compiles, it works": well-typed
code has no silent wrong answer and no unclassified runtime panic, and the
default configuration of a web app is the safe one.

**Who Sky assumes is hostile.**

- **Every client.** A browser, a script or a bot can send any request to any
  route, with any body, any header and any cookie it holds. A Sky.Spa client
  runs in the user's browser, so its model, its Msgs and its `/_rpc/<Msg>`
  calls are client input. The backend refuses what the page could not have
  sent (a forged server value, an id in no element of a list it sent, a
  literal the view never sends, a Msg nothing builds), with no builder
  (`docs/skyspa/auto-split.md` §30).
- **Other sites in the same browser.** A page on another origin can make the
  visitor's browser send requests with the visitor's cookies, frame the app,
  or load its scripts. Sky refuses cross-site cookie requests to API routes,
  checks the CSRF token on form posts, sends a strict Content-Security-Policy
  and `frame-ancestors 'self'`, and uses `__Host-` cookies over HTTPS.
- **The network between proxies and the app.** Only a proxy you name may say
  who the client is (`X-Forwarded-For`). A peer you did not name is the
  client.
- **Data the app reads.** Every decoder of untrusted input (JSON, XML, ZIP,
  Office files, images, fonts, CSV, forms, cookies, tokens, the Sky.Live and
  Sky.Spa wire) is fuzzed in CI. XML, ZIP, Office files, images and
  decompressed data are bounded in size and count, and request bodies are
  bounded per route.
- **Places the app connects to.** A URL a user gives you can point at the
  cloud metadata service or a private address. Outbound clients refuse
  metadata and link-local addresses, `Http.publicOnly` (one request) or
  `App.withPublicEgress` (every request) refuses private ones,
  and a redirect to another origin drops credentials. A request to your own
  upstream is built with `Http.atOrigin` from an `Origin` that comes from a
  variable (`Origin.fromEnv`) or a literal, never from data: the path
  segments are encoded, and the runtime refuses the request when it leaves
  that origin (a changed URL, a redirect, a routing header).
  `App.withOriginsOnly` (strict mode, v0.35.8) refuses every request a
  program builds any other way, a socket included
  (`WebSocket.connectAtOrigin`); the stdlib's own calls and the targets the
  operator sets pass, and so does a URL given to a stdlib module as
  configuration (`Provider.compatible url`, `Store.withEndpoint url`): keep
  those out of user data. `SKY_HTTP_EGRESS=origins` may only turn it on.
- **Dependencies.** A Go module or crate with a known vulnerability. The
  release gate scans every lockfile, and `sky audit` scans your app.

**What Sky trusts.**

- **The operator.** Whoever sets the environment and starts the process. An
  environment variable can still only make a setting safer (see the rule
  below), so a leaked or copied deployment file cannot quietly weaken an app.
- **The app's own code.** A builder in code is an explicit, reviewed choice.
  Every weaker setting is code only, so it shows in a code review.
- **The host.** A compromised host, a compromised Go toolchain or a
  compromised build machine is out of scope. So is Go code you call through
  `sky add`: it runs with the app's rights, and Sky reports its failures as an
  `Err` but cannot contain what it does.

**Where well-typed code can still fail.** The
[soundness statement](soundness.md) lists every place a well-typed Sky program
can fail at run time (each panic class, Go FFI, wire decoding, rows and
sessions written by an older version), how an app guards it, and the gate that
covers it.

**What Sky does not do for you.** Authorisation rules of your domain (who may
read which record), validation of business input, and the safety of raw SQL
text you build at run time (`sky check` warns about it). Every model field of
a Sky.Spa app still reaches the browser: keep a secret out of the model and
put server-only data in session state (`App.withSessionState`,
[skyspa/session-state.md](../skyspa/session-state.md)). A `Secret` or a key
in a server-rendered model is a build error.

## The configuration rule

In the maintainer's words: "remember we use withX pattern by default with
fallback + env var at last or not at all. so code discovery is explicit rather
than implicit".

The plain rules:

1. **Builder first.** Every security setting is a `withX` builder in code
   (`App.withCsp`, `Server.withMaxBody`, `Auth.withAttemptLimit`). A reader
   finds the setting in the source.
2. **An environment variable only lowers a limit or turns security on.** It is
   a fallback for the operator. It can narrow a set, lower a limit, or switch
   a check on. A value that would widen, raise or switch off is logged and
   ignored.
3. **Weakening is code only.** `Csp.off`, `Hsts.off`, `Sky.Config.withCsrf
   False`, `App.withFrameAncestors`, `App.withRpcErrorDetail`,
   `Http.allowPrivate`, `Server.crossSitePost` and the
   higher limits have no environment form.
4. **No `sky.toml` keys** for security settings. A key that used to weaken a
   setting (`[security] csrf = false`) is ignored, and `sky check` warns.
5. **The documented exception:** the telemetry exporter variables
   (`OTEL_*`) and the `Std.Ai` endpoint variables
   (`<PREFIX>_AI_<SLOT>_<KEY>`) name where data goes, not how safe the app
   is, and are read from the environment as their standards and docs say.

A value a builder gets is checked at start. A negative limit, an address that
is not an IP or CIDR range, a CSP source that is not a source expression or an
origin with a path stops the app with an `InvalidInput` error naming the
builder.

## Defaults

The "Env fallback" column says what the variable may do: **lower-only** (it
may only lower a limit or narrow a set), **strengthen-only** (it may only turn
a check on or add to it), or **none** (no variable reads it, or the variable
is ignored and logged).

### HTTP edge

| Setting | Builder | Env fallback | Default |
|---|---|---|---|
| Content-Security-Policy | `App.withCsp (Csp.policy \|> Csp.allow… [ … ])` (`Live.withCsp`, `Server.withCsp`). `Csp.off` code only | strengthen-only: `SKY_CSP=strict` (the default). `SKY_CSP=off` is ignored | the strict policy (`default-src 'self'; script-src 'self' 'wasm-unsafe-eval'`, no inline script, `frame-ancestors 'self'`) on every response, in every mode. It never overwrites the app's own header |
| Who may frame the app | `App.withFrameAncestors [ … ]` (code only, `[]` is `'none'`) | none (`SKY_LIVE_FRAME_ANCESTORS` ignored) | `frame-ancestors 'self'` and `X-Frame-Options: SAMEORIGIN` |
| `X-Content-Type-Options`, `Referrer-Policy` | the app's own header wins | none | `nosniff`, `strict-origin-when-cross-origin` on every response |
| HSTS | `App.withHsts` (`Std.Hsts`: `on`, `subdomains`). `Hsts.off` code only | strengthen-only: `SKY_HSTS=subdomains` adds `includeSubDomains`. `off` ignored | `max-age=31536000` on production responses over HTTPS |
| Trusted proxies (who may name the client in `X-Forwarded-For`) | `App.withTrustedProxies [ cidr ]`, `App.withTrustedProxyHops n` (`Live.` / `Server.` too) | narrow-only: `SKY_TRUSTED_PROXIES`, `SKY_TRUSTED_PROXY_HOPS` (refused when the code opens no trust, that is no non-empty list and no hop count above 0; otherwise may only narrow, and env hops must be 1 to the code's hop count, above 0; `0` refused; ranges wider than /8 (IPv4) or /16 (IPv6) refused) | none: the client is the peer. `X-Forwarded-Proto` is read from any peer |
| Cross-site cookie request to `Server.api` / `App.api` | `Server.crossSitePost`, `App.crossSitePost` (per route, code only). `Middleware.withCors [ origin ]` lets a listed origin through on the route it wraps, and only there | none | a mutating request with a cookie and no `Authorization` must come from the app's origin, else 403 before the body is read |
| Global CSRF middleware | `Sky.Config.withCsrf False` (code only) | strengthen-only: `SKY_CSRF=on`. `off` and `[security] csrf` ignored | on |
| Public origin | none | `SKY_PUBLIC_URL` (one exact https origin, else refused) | the request's own origin |
| Loopback Host guard (outside production) | none | strengthen-only: `SKY_ALLOWED_HOSTS` adds names (`*` refused) | on for a loopback bind |
| WebSocket origins | `Ws.withOriginPatterns [ … ]` | none | production: refused without a list. Elsewhere: same host, loopback and `SKY_ALLOWED_HOSTS` |
| Static mounts (`Server.static`, the Live static dir) | none | none | the real path stays inside the directory (symlinks followed), no dotfile except `/.well-known/`, no listing |
| `Server.redirectLocal` | the target | none | a path on this site only, anything else goes to `/` |
| Outbound metadata and link-local addresses | none (no opt-out) | none | always refused for every outbound client, at dial time on the resolved address |
| Outbound requests not built with `Http.atOrigin` (v0.35.8) | `App.withOriginsOnly` refuses them for the whole process (`Live.` / `Server.` too); the stdlib's own calls pass | strengthen-only: `SKY_HTTP_EGRESS=origins` | allowed |
| Outbound private addresses (loopback, RFC 1918, CGNAT, ULA, reserved) | `App.withPublicEgress` refuses them for the whole process (`Live.` / `Server.` too), `Http.publicOnly` for one request. `Http.allowPrivate` keeps them open for one request (code only) | strengthen-only: `SKY_HTTP_EGRESS=public` (never turns off what the builder set) | allowed |
| TLS to PostgreSQL (`Db.connect`, session store, `Std.Jobs`, analytics, telemetry) | none: the connection URL decides (`sslmode=`, `sslrootcert=`) | none | never refused. Production, a host that is not loopback: a URL with no `sslmode` whose connection is not verified TLS gives a WARN and a start-up warning. A declared weaker `sslmode` gives an INFO note |
| TLS to Redis (session store, broker) | none: the URL decides (`rediss://`, `sslrootcert=`, `skip_verify=true`) | none | never refused. `rediss://` checks the certificate and the host name. Production, a host that is not loopback: `redis://` or `skip_verify=true` gives an INFO note |
| Credentials on a cross-origin redirect | none | none | `Authorization`, `Cookie`, `Proxy-Authorization` and `withBearer` / `withApiKey` headers dropped |

### Request limits

| Setting | Builder | Env fallback | Default |
|---|---|---|---|
| Request body, `App.api` / `Server` routes | `App.withMaxBody`, `Server.withMaxBody` (route), `Server.withDefaultMaxBody` | lower-only: `SKY_MAX_BODY_BYTES` | 1 MiB. 413 names the route and the builder, before the body is read when the length is declared |
| Request body, Sky.Spa `/_rpc/<Msg>` | `App.withMaxBody` (may only raise) | lower-only: `SKY_MAX_BODY_BYTES` | 3,000,000 bytes (the saved-model ceiling) |
| Upload (Sky.Spa upload Msg, multipart to a `Server.withMaxUpload` route) | `App.withMaxUpload`, `Server.withMaxUpload`, `Server.withDefaultMaxUpload` | lower-only: `SKY_MAX_UPLOAD_BYTES` | 25 MiB for a Sky.Spa upload Msg. Multipart on any other route is a plain body of 1 MiB, no files |
| Sky.Live `/_sky/event` body | `Live.withMaxBodyBytes` | lower-only: `SKY_LIVE_MAX_BODY_BYTES` | 5 MiB |
| Upload files on disk | none | none | streamed to `part-<n>` (0600, directory 0700), never the client's name, deleted when the handler's Task ends. 2 GiB across uploads in flight (503 past it) |
| Multipart fields | none | none | 1 MiB of fields, 1,000 parts. The CSRF token read takes at most 64 KiB and never consumes the body |
| Request bodies held in memory | none | none | a quarter of the Go memory limit (at least 64 MiB). 503 with `Retry-After` past it |
| Body throughput | none | none | 8 KiB/s on average after a 10 s grace, else 408 |
| Admission limits (`Rpc`, `Api`) | `App.withAdmission` / `Admission.install` | lower-only: `SKY_ADMISSION_RPC_LIMIT`, `SKY_ADMISSION_API_LIMIT` (may also add one. `0` and `off` ignored) | none |
| Sky.Live event rate per session | `App.withEventRate { perSecond, burst }` | none | 300 per second, bursts of 600. 429 with `Retry-After` |
| Open streams per kind (Live SSE, WebSocket, `text/event-stream` incl. `/_sky/sub`) | none | none | 10,000 per kind |
| Open streams per client address | none | none | 64 (global cap only behind an untrusted proxy) |
| Live sessions in the memory store | `App.withMaxSessions` / `Live.withMaxSessions` | none | 100,000. Sessions idle for 60 s with no stream go first, then 503 |
| Rate-limit keys | none | none | the client address, at most 100 000 keys per limiter. Global only behind an untrusted private proxy |
| Server timeouts (`Server.listen` and a `web:app` backend: all four; the Sky.Live listener: header and idle) | `App.withServerTimeouts { readHeader, read, write, idle }` in ms, each 1000 or more (`Live.` / `Server.` too) | lower-only: `SKY_HTTP_READ_HEADER_TIMEOUT`, `_READ_`, `_WRITE_`, `_IDLE_` (a value longer than the code-or-default one refused, 0 refused, 1 s floor) | 10 s, 30 s, 30 s, 120 s |
| Outbound HTTP timeout | `Http.withTimeout ms` per request | lower-only: `SKY_HTTP_CLIENT_TIMEOUT`, `SKY_HTTP_STREAM_HEADER_TIMEOUT` (the stream's first-header wait is its request's `Http.withTimeout`; a longer value, `0` and a negative value refused) | 30 s |
| Decompressed output (`gunzip`, `zstdDecompress`) | `Compression.gunzipWith { maxBytes }` | none | 64 MiB (`TooLarge`, domain `"compression"`) |

### Sessions, cookies and the console

| Setting | Builder | Env fallback | Default |
|---|---|---|---|
| Sky.Live session TTL (and the CSRF window) | `Live.withTtl`, the `ttl` field of `App.withConfig (WebConfig …)` | lower-only: `SKY_LIVE_TTL` (a longer value, `0` and an unparsable value refused) | 30 min |
| Sky.Live idle window (memory cache of a durable store) | `Live.withIdleEvict` (`"off"` is code only) | lower-only: `SKY_LIVE_IDLE_EVICT` (`0` / `off` and a longer window refused) | 5 min |
| Session transport | `App.withSessionTransport`, `Live.withSessionTransport` (code only) | none (`SKY_LIVE_SESSION_TRANSPORT` ignored) | cookie |
| Sky.Spa session cookie | `App.withSessionLifetime` | lower-only: `SKY_SPA_SESSION_LIFETIME` (it may only shorten the builder or the default) | `__Host-sky_spa` over HTTPS (the plain `sky_spa` is refused there), `sky_spa` over HTTP. 30 days |
| Sky.Spa session key | none | `SKY_SPA_SESSION_SECRET` (32 bytes or more) | production refuses to start without it. The development key is refused with no `ENV` on a bind off loopback |
| Duplicate session cookies (`sky_sid`, `sky_spa`) | none | none | over HTTPS the `__Host-` cookie decides. Over HTTP the first is used, logged once, and set again |
| Cookie name and value (`Server.withCookie`, `addCookie`) | none | none | name an RFC 9110 token, value RFC 6265 cookie-octets, else a 500 logged as `http.invalid-cookie` |
| Revocation read cache | none | lower-only: `SKY_LIVE_REVOCATION_CACHE_TTL` | 0 s: every check reads the shared store |
| Console and `/_sky/metrics` | `App.withConsoleAuth`, `App.withConsoleOidc`, `App.withConsoleOperators`, `App.withConsoleEmbedOrigin` (code only) | `SKY_CONSOLE_AUTH` (`token`, `app`, `oidc`, `off`), `SKY_CONSOLE_TOKEN`, `SKY_CONSOLE_TOTP_SECRET`, `SKY_ADMIN_TOKEN` (`SKY_CONSOLE_EMBED_ORIGIN` ignored) | open only on a loopback bind outside production. Locked on a bind off loopback whatever `ENV` says. The token sign-in asks for a TOTP code when `SKY_CONSOLE_TOTP_SECRET` is set (optional; `sky audit --posture` recommends it or OIDC in production) |
| Console roles and actions | `App.withConsoleOperators` (OIDC), `role = "operator"` in an `App.withConsoleAuth` identity | `SKY_CONSOLE_OPERATORS` (when the code names none) | read-only, except the token sign-in, the admin token and dev mode. Every operator action checks the role, and every console action writes a `Std.Audit` event |
| Console idle timeout | none | lower-only: `SKY_CONSOLE_IDLE_TIMEOUT` (minutes) | 15 minutes with no page view, Msg or API read |
| Shared secrets (`SKY_CONSOLE_TOKEN`, `SKY_ADMIN_TOKEN` and aliases, `SKY_CONSOLE_HUB_TOKEN`, `SKY_INGEST_TOKEN`, `SKY_CONSOLE_INTERNAL_TOKEN`, `SKY_AI_SERVE_TOKEN`) | `Serve.withToken` (the GPU tier) | the variables themselves | 32 bytes or more in production, else the process (or the hub, or the tier) refuses to start, naming the variable. Short values work outside production |
| Email provider endpoint overrides (`SKY_EMAIL_ENDPOINT_*`) | none | test only | a production process refuses to start with one set, and ignores them |
| Desktop web inspector | none | `SKY_WEBVIEW_DEBUG=1` opens it, outside production only | off |
| Test seams in production | none | none (`SKY_TEST_*`, `SKY_EMAIL_DRY_RUN`, `SKY_LEAK_PROBE_TOKEN`, `SKY_SPA_FORGE_EFFECTS` stop the start) | refused |
| Remote `traceparent` decides sampling | `Sky.Config.withTelemetryTrustRemoteSampling` (code only) | none (`SKY_TRACE_HONOR_REMOTE_PARENT` is not read) | off: the sample rate decides, whatever the client sends |
| Telemetry paths, query values, client IP | `Sky.Config.withTelemetryUrl`, `withTelemetryQueryKeys`, `withTelemetryClientIp` | lower-only: `SKY_TELEMETRY_URL`, `_CLIENT_IP`, `_QUERY_KEYS` | route template path, no query, anonymised IP |
| Text log lines | none | none | control characters escaped, one entry is one line |

### Sky.Spa trust

| Setting | Builder | Env fallback | Default |
|---|---|---|---|
| Who may call a server arm | `App.withGuard guard` | none | the backend runs only a Msg the page can send, with checked values; an arm that reaches a server effect with no guard warns `[W1100]` |
| Which model field is the signed session | `App.withSession "field"` | none | the field of type `Session` / `Maybe Session`. A session that no server arm writes is refused |
| Server-written fields a client sends back | none | none | refused unless the server sent them (signed values, membership witnesses; `[W1101]` / `[W1108]` for what the build cannot check) |
| Error text sent to the client | `App.withRpcErrorDetail` (code only) | none | production sends `internal error (ref <id>)` for `Io`, `Network`, `Ffi`, `Decode`, `Timeout`, `Unavailable` and `Unexpected` |
| Server-only data for a session | `App.withSessionState (Session.state codec fresh)`, `Session.withMaxBytes` | lower-only: `SKY_SESSION_STATE_MAX_BYTES` | none declared. With it: one record per session in the session store, never on the wire (`[E2020]`), 16 KiB, deleted at sign-out, fails closed when the store is down |

### Authentication

| Setting | Builder | Env fallback | Default |
|---|---|---|---|
| Password hash (Argon2id) | `Auth.hashPasswordWith (Auth.argon2id \|> Auth.withMemoryKiB n \|> Auth.withIterations t \|> Auth.withParallelism p)` (may only raise) | none | m=19456 KiB, t=2, p=1, 16-byte salt, 32-byte key. bcrypt hashes verify and are re-hashed at sign-in |
| Argon2id memory in use at once | none | none | 128 MiB and one default hash per CPU across the process (more hashes wait), returned to the OS after a burst |
| bcrypt cost (`Auth.hashPasswordCost`) | the cost argument | none | 10 or more (lower only in test mode) |
| Sign-in limits | `Auth.loginWith (Auth.loginOptions \|> Auth.fromClient ip \|> Auth.withAttemptLimit n windowSeconds)` | lower-only: `SKY_AUTH_LOGIN_MAX_ATTEMPTS` | `n` = 5 per (email, address), 20n per address, 10n per email, per 15 minutes. Plain `Auth.login`: 10n per email |
| Token verification (`Auth.verifyToken`, Sky.Spa cookie, console) | `Auth.verifyTokenWith { audience, issuer }` adds checks | none | HS256 only, `exp` required, 30 s skew |
| HS256 secret minimum | none | none | 32 bytes (`Auth.signToken`, `Jwt.hs256`) |
| RSA key minimum (`Jwt.rs256`, `Crypto.rsaSha256*`) | none | none | 2048 bits to sign and verify (new keys: 3072 or Ed25519; a signing key under 3072 bits logs a warning once), odd exponent of 3 or more |
| `Jwt.decode` | `Jwt.decodeWith { requireExpiry, audience, issuer, leeway }` | none | header `alg` must match, integer `exp` required, no leeway (`decodeWith` allows 0 to 300 s) |
| `Middleware.withBasicAuth` compare | none | none | constant time over SHA-256 digests |
| TOTP (`Std.Auth.Totp`) | `Totp.totp db key issuer \|> Totp.withWindow n` | none | RFC 6238, HMAC-SHA-1, 6 digits, 30 s, window 1 step (0 to 3). A code works once. The secret is sealed with XChaCha20-Poly1305 under a key derived from `key` (32 bytes or more). Ten single-use recovery codes, stored as SHA-256 hashes |
| Passkeys (`Std.Auth.Passkey`, experimental) | `Passkey.relyingParty id name origins` | none | go-webauthn. User verification required, resident key preferred, a ceremony works once and expires in 5 minutes, a sign count that goes back is refused |
| Second-factor tries | none | none | 5 failures per user per 15 minutes across TOTP, recovery codes and passkeys, then `"auth"` / `"TooManyAttempts"` |

### Audit trail

| Setting | Builder | Env fallback | Default |
|---|---|---|---|
| Where audit events go | `Audit.config sink \|> Audit.withSink …`, then `Audit.install log` | `SKY_AUDIT_PATH` (a rotated file instead of stdout), `SKY_AUDIT_MAX_MB`, `SKY_AUDIT_KEEP`, `SKY_AUDIT_RETENTION_DAYS` | stdout, one JSON line per event (v0.34.2; no file, no table). An installed `Audit.store` keeps 400 days, a `jsonLines` file rotates at 64 MB keeping 5 files |
| Chain hash | `Audit.withKey secret` (32 bytes or more) | none | SHA-256 |
| A full audit queue | `Audit.withPressure action (FailAfter ms \| Wait)`, `Audit.withDefaultPressure`, `Audit.withQueue n` | none | 1024 events. `FailAfter 2000`: the action fails with `"audit"` / `"Backpressure"`, the event is never dropped |
| Sampling | none | none | never: every event is written, or the action gets an `Err` |

See [audit-log.md](audit-log.md).

### Language and runtime

| Setting | Builder | Env fallback | Default |
|---|---|---|---|
| Int overflow | `Math.wrapAdd`, `wrapSub`, `wrapMul`, `wrapNegate` for explicit wrap-around | none | `NumericOverflow`, a classified failure |
| Recursion stack | `App.withRecursionLimit n`, `Live.withRecursionLimit n` | lower-only: `SKY_RECURSION_LIMIT` (depth) | min(448 MiB, GOMEMLIMIT / 4), 112 MiB on wasm of stack, then the classified `RecursionLimit` |
| Checker step budget | `sky check \| build \| run --check-budget <steps>` | none | 250 000 steps per definition and 64 for each of its expressions, then `[E2017]` |
| Equality on a function or a secret | none | none | `[E2018]`: use `Crypto.constantTimeEqual` or `Crypto.hmacSha256Verify` |
| Runtime narrowing | none | none | strict: a value that does not fit its slot is a classified `CoerceFailure` naming the field |
| Request-time schema changes (Auth revocation, telemetry) | none | none | once per database handle. Without DDL rights the existing schema is read |

## The source security check

`sky check --security` reads the type-checked program and reports flows of
untrusted data to SQL text, commands, file paths, outbound URLs, raw HTML,
redirects and dangerous Go packages, revealed secrets in logs, and secrets in
the source. It writes SARIF 2.1.0 for GitHub code scanning. See
[`check-security.md`](check-security.md).

## Safe paths for risky data

- **XML signatures.** Parse with `Xml.parseWithSource` and check an XML-DSig
  or SAML signature over `Xml.sourceOf` the element you then read, never over
  text found by searching the document (signature wrapping).
- **CSV for spreadsheets.** `Csv.encodeSafe` puts a `'` before a cell that
  starts with `=`, `+`, `-`, `@`, a tab or a carriage return.
- **Request data into a table.** `Db.insertRowOnly [ "name", "email" ] db
  table fields` and `Db.updateByIdOnly [ "name", "email" ] db table id
  fields` drop every column you did not list. `Db.insertRow` and
  `Db.updateById` write every key: never give them request data.
- **A URL a user gives you.** Fetch it with `Http.publicOnly`, or add
  `App.withPublicEgress` so every outbound request refuses private addresses
  (`Http.allowPrivate` opens one request to your own network).

## Cryptography

Sky uses Go's standard library and `golang.org/x/crypto` for every primitive.
Sky composes them as the published specifications say and never implements a
primitive itself. Each construction is tested against the published vectors.

| Need | Use | Notes |
|---|---|---|
| Transport (HTTPS, outbound HTTP) | Go TLS | TLS 1.2 or higher. The key exchange prefers the post-quantum hybrid `X25519MLKEM768` (a gate keeps it) |
| Encrypt data under a key | `Crypto.xchachaSeal` / `xchachaOpen` | XChaCha20-Poly1305, random 24-byte nonce |
| A key from a password | `Crypto.keyFromPasswordStrong` | PBKDF2, at least 600 000 iterations and a 16-byte salt. `aesKeyFromPassword` / `chachaKeyFromPassword` are deprecated for new data |
| A key from key material | `Kdf.derive` (`Std.Crypto.Kdf`) | HKDF-SHA256 |
| Store a password | `Auth.hashPassword` | Argon2id (RFC 9106). bcrypt hashes still verify |
| Compare a MAC or a token | `Crypto.hmacSha256Verify`, `Crypto.constantTimeEqual` | constant time. `==` on a `Secret` is `[E2018]` |
| Agree a key, short-lived | `Std.Crypto.Kx` | X25519, refuses a low-order peer key |
| Agree a key that must stay secret for years | `Std.Crypto.Kx.Hybrid` | The X-Wing KEM: ML-KEM-768 + X25519, combined with SHA3-256. Secure while either part holds, so a recording made today stays safe against a future quantum computer ("harvest now, decrypt later"). Public key 1216 bytes, ciphertext 1120 bytes. ML-KEM is never offered alone |
| Signatures | `Std.Crypto.Sign`, `Jwt.eddsa` | Ed25519, a non-canonical `S` is refused |
| ECDSA signatures | `Crypto.ecdsaP256Sign` / `ecdsaP256Verify`, `Jwt.es256` / `es256Verify` | P-256 with SHA-256 (Go's `crypto/ecdsa`), the 64-byte JOSE `r \|\| s` only; a DER signature, another curve, a point not on the curve and a JWK coordinate that is not 32 bytes are refused; a high-S signature is valid (RFC 7518) |
| Tokens | `Auth.signToken` / `verifyToken`, `Jwt.hs256`, `Jwt.eddsa`, `Jwt.rs256`, `Jwt.es256` | HS256 with a 32-byte secret, Ed25519, RSA of 2048 bits or more, or ECDSA P-256 |
| An encrypted session with a pinned key | `Std.Crypto.Noise` | Noise IK over X25519. `Noise.initiatorHybrid` / `responderHybrid` add the X-Wing KEM (ML-KEM-768 + X25519) with the Noise `hfs` modifier (`Noise_IKhfs_25519+XWing_ChaChaPoly_SHA256`), so a recorded session stays secret while either part holds |
| Random values | `Sky.Core.Random`, `Crypto.randomToken` | `crypto/rand` |
| Hashes for old protocols | `Crypto.legacySha1`, `Crypto.legacyMd5` | not for security. `Crypto.sha1` / `md5` are deprecated aliases, and `sky check` warns |

Secret keys are opaque types that redact themselves in every print, log and
JSON path, and a session store refuses them. Their bytes leave only as a
`Secret`.

## Supply chain verification

Every Sky release from v0.33.0 is checked and signed as follows. A failed
check stops the release before anything is published.

**What the release gate scans** (`release.yml`, jobs `gate-supply-chain`,
`gate-codeql`, `gate-image`, all in `release: needs:`):

| Check | Tool (pinned by version and SHA-256) | Fails on |
|---|---|---|
| Go vulnerabilities in code Sky calls | govulncheck v1.10.0 | a called vulnerability in `runtime-go`, `tools/*`, or the Go module a `sky build` of a Sky.Live, a Sky.Spa and the `13-skyshop` app writes |
| Rust advisories, licences, sources | cargo-deny 0.22.1 (`rust/deny.toml`) | a RustSec vulnerability, a yanked, unmaintained or unsound crate, a licence that is not permissive, a source other than crates.io, a wildcard dependency |
| Rust advisories, second reader | cargo-audit 0.23.0 | a RustSec vulnerability, or an unmaintained, unsound or yanked crate (`--deny warnings`), in `rust/Cargo.lock`. It reads the ignore list of `rust/deny.toml`, so the Rust lockfile has one list of exceptions |
| Go source of the runtime | gosec 2.30.0 (`scripts/ci/gosec.json`) | a new finding in `runtime-go` (weak crypto, SQL built from strings, shell commands, file paths, unsafe, integer conversions and the other gosec rules). Each existing finding is fixed or carries `// #nosec G<id> -- <reason>` at its line, and an annotation with no rule id or reason fails. G104 (an unchecked error) is a code-quality rule and is not run. The `rt` package is too large for one go/packages load, so gosec's type-checked SSA analyzers skip it; the AST rules run |
| Every lockfile and the bundles | OSV-Scanner 2.7.1 (`osv-scanner.toml`) | a known vulnerability in any tracked `Cargo.lock`, `go.mod` (examples included) or `package-lock.json`, found with `git ls-files`, the trainer's Python lock, or the published PostgreSQL, sky-llama and sky-trainer bundle SBOMs (components with an OSV ecosystem. C and C++ components are listed, not matched) |
| Secrets in the repository | gitleaks 8.30.1 (`.gitleaks.toml`) | a secret anywhere in the history (each commit's new changes are scanned per commit) |
| Code | CodeQL (Go, Rust, JavaScript, Actions. `scripts/ci/codeql-gate.py`) | a HIGH or CRITICAL result not named in `.github/codeql/false-positives.toml` (one entry per result: rule, file, flagged line, reason), or an entry there that matches no result |
| The Docker image | Trivy 0.76.2 | a HIGH or CRITICAL vulnerability that has a fix |
| Test-only Go modules | `scripts/ci/go-test-module-ban.sh` | miniredis or gopher-lua (or webview_go outside its build-tagged file) reached by a non-test package |
| Repository settings | `scripts/ci/repo-settings-check.sh`, run by the tag preflight with the maintainer's gh login | secret scanning, push protection or Dependabot security updates switched off |
| Exceptions | `scripts/ci/advisory-expiry-check.sh` | an ignore entry with no reason, no date, or a date that has passed |

Each check has a falsifier (`scripts/ci/supply-chain-falsify.sh`) that plants
a defect from `tests/security-fixtures/` and requires the check to fail. The
release runs them every time. The release also runs the fuzz targets, the
route attack matrix, the production-defaults boot test, the ill-typed program
generator, the Sky.Spa forged-RPC fuzz and the reference oracle
(`docs/tooling/oracle.md`).

**Audit your own app.** `sky audit` runs the same pinned govulncheck and
OSV-Scanner over the Go modules your app's build generates (the runtime's
dependencies and every `sky add` module), and refuses a Go toolchain with a
known standard-library advisory. It never passes without checking: with no
network it reports "NOT CHECKED" and exits 1. `sky verify` runs it as a step.
`--ignore <ID>=<YYYY-MM-DD>:<reason>` sets one finding aside until a date. See
[`../tooling/audit.md`](../tooling/audit.md).

```bash
sky audit                 # build, then scan; exit 1 on a finding or when not checked
sky verify                # fmt, check (with the build), stores, audit, tests
```

**Every release asset is signed** (from the first release after v0.33.3). The release job signs each asset (the
four archives, the SBOMs and `checksums.txt`) with Sigstore keyless signing
(cosign 3.1.6, pinned by version and SHA-256 in `scripts/ci/supply-chain.sh`).
The job's GitHub OIDC token gets a short-lived Fulcio certificate for the
identity `https://github.com/anzellai/sky/.github/workflows/release.yml@refs/tags/<tag>`,
and the signature is recorded in the Rekor transparency log. No signing key is
stored anywhere. Each asset has its Sigstore bundle next to it as a release
asset, `<asset>.sigstore.json`. Before the release is published, the job
checks every bundle with `cosign verify-blob` against that identity and the
issuer `https://token.actions.githubusercontent.com`, checks `checksums.txt`
with the checkers `sky upgrade` and `install.sh` use, and requires a tampered
archive, a tampered `checksums.txt` and the identity of another tag to be
refused (`scripts/ci/release-signatures.sh`). The SLSA build level this gives,
with its evidence and its gaps, is in [`slsa.md`](slsa.md).

**Verify a release archive.** Each archive has a Sigstore signature, a build
provenance attestation and two CycloneDX SBOM attestations (the compiler's
Rust crates and the Go runtime). Both SBOMs are also release assets
(`sbom-sky-compiler.cdx.json`, `sbom-sky-runtime.cdx.json`).

```bash
tag=vX.Y.Z   # the tag of the release you downloaded
cosign verify-blob sky-linux-x64.tar.gz \
  --bundle sky-linux-x64.tar.gz.sigstore.json \
  --certificate-identity "https://github.com/anzellai/sky/.github/workflows/release.yml@refs/tags/$tag" \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
gh attestation verify sky-linux-x64.tar.gz -R anzellai/sky
gh attestation verify sky-linux-x64.tar.gz -R anzellai/sky \
  --predicate-type https://cyclonedx.org/bom
sha256sum -c checksums.txt --ignore-missing
```

### Upgrades and installs check the signature

`sky upgrade`, `install.sh` and the Docker image's build install a release
only when both checks pass:

1. `checksums.txt` carries the release workflow's signature for the tag being
   installed (its bundle `checksums.txt.sigstore.json`), and
2. the archive's SHA-256 is the one `checksums.txt` lists.

Before this, both checked step 2 only. `checksums.txt` comes from the same
release as the archive, so whoever could change the archive could change
`checksums.txt` to match it. Step 1 closes that: to sign a changed
`checksums.txt`, they would need a Fulcio certificate for the release
workflow's identity at that tag, and Fulcio issues one only for an OIDC token
GitHub signs for a run of `release.yml` in `anzellai/sky` on that tag. A
genuine signature of another tag is refused too, so an older release cannot be
served as a newer one.

**`sky upgrade` needs no extra tool.** It checks the bundle in the binary
(`rust/crates/sky/src/release_sig.rs`), offline, against a Sigstore trust root
pinned in the binary (the public-good Fulcio root and intermediate, and the
Rekor log key, from `sigstore/root-signing`):

- the certificate chains to the pinned Fulcio root, and was valid at the time
  Rekor recorded the signature;
- it is a code-signing certificate, not a CA;
- its identity is exactly the release workflow at the tag, its OIDC issuer is
  GitHub Actions, and its source repository and ref extensions name
  `anzellai/sky` and the tag;
- the signature is over the bytes of `checksums.txt`;
- the Rekor entry records this file, this signature and this certificate, its
  signed entry timestamp verifies with the pinned Rekor key, and its inclusion
  proof leads to a checkpoint signed by that key.

It does not check the certificate transparency SCT or the RFC 3161 timestamps
(the Rekor time is the time it uses). The release job runs `cosign
verify-blob`, which checks both, on every asset.

Why not the `sigstore` crate: it brings an async HTTP client, a TLS stack and a
TUF client into the compiler for one offline check of one file format. The
check uses RustCrypto's `p256`, `p384`, `sha2` and `x509-cert` (Apache-2.0 OR
MIT, no C code). Why not the GitHub attestations API: it is rate-limited
without a token, and the bundle as a release asset needs no second service.

**`install.sh` uses what the machine has.** The script cannot trust a `sky`
binary it has just downloaded to check itself, so it checks `checksums.txt`
before it reads it, with the first of:

| Checker | How |
|---|---|
| `cosign` | `cosign verify-blob` on `checksums.txt.sigstore.json`, with the identity and issuer above |
| `gh` (signed in) | `gh attestation verify checksums.txt --cert-identity <identity>` (the build provenance attestation) |
| `openssl` | the same checks as `sky upgrade`, in the script, against the same pinned trust root (the PEM files in `rust/crates/sky/src/sigstore/` are the source, and `install_sh_pins_the_same_trust_root` keeps the script's copies equal): the Rekor entry is from the pinned log and its signed entry timestamp (SET) verifies with the pinned Rekor key, so the logged time is Rekor's and not the bundle's; the chain at that time (`openssl verify -attime -trusted`, so the system trust store is not used, and a certificate that had expired when the signature was logged is refused); the identity and issuer; the signature over the file; the Rekor entry records this file, signature and certificate. It does not check the inclusion proof. macOS (LibreSSL) and Linux (OpenSSL) ship `openssl`, so no extra tool is needed. A test runs the check with LibreSSL and with OpenSSL 3 on real public-good bundles and requires a changed SET, another entry's SET, a moved log time and an expired certificate to be refused (`rust/crates/sky/tests/install_script_flow.rs`) |

`SKY_INSTALL_VERIFIER=cosign|gh|openssl` picks one. Every choice checks the
signature. The trust argument of the `openssl` path: the script is fetched
over TLS from the repository, the trust root is in its text, and the check
uses only the host's `openssl`, so neither the release assets nor the
downloaded binary take part in deciding whether they are genuine.

**A refusal says why and stops.** Nothing is installed when the bundle is
missing, the signature does not verify, the signer is not the release workflow
at that tag, or the archive's checksum differs.

**Releases from before signing.** A release published before this change has
no bundle. `sky upgrade` and `install.sh` refuse it by default, with a message
that names the override. `sky upgrade --insecure-skip-signature` and `install.sh
--insecure-skip-signature` install it with the checksum check only, and print
a warning every time. `install.sh` takes the override as a flag only: an
environment variable cannot turn the check off. `gh attestation verify` can
still check an older archive that carries a build provenance attestation.

**When the trust root changes.** The pinned Fulcio root expires on 2031-10-05.
A rotation of the Fulcio CA or the Rekor key needs a Sky release that carries
the new key, published before the old one stops signing. The release job
checks the bundle it has just made with the new `sky` binary, so a release that
the published checkers would refuse is not published.

**The Docker image checks the signature when it is built.** The
`Dockerfile` downloads the release archive in a build stage, which also
downloads cosign 3.1.6 and checks its SHA-256 (the pin of
`scripts/ci/supply-chain.sh`, which a test keeps equal). cosign then checks
`checksums.txt.sigstore.json` against the identity of the release workflow at
the tag and the GitHub Actions issuer, and only then is the archive checked
against `checksums.txt` and unpacked. A refusal fails the build. cosign stays in
the build stage, so the image does not carry it. The release gate
(`gate-image`) builds the image before the release job has signed the assets,
so it passes `SKY_INSECURE_SKIP_SIGNATURE=1`. The `Dockerfile` accepts that
only with a loopback `SKY_BASE_URL` (the gate's local server) and refuses it
for any other build. The published image (the `docker` job, after the release)
and `docker-publish.yml` check the signature. A version released before
signing has no bundle and cannot be built from this `Dockerfile`.

**Verify the Docker image.** The image `anzel/sky` has a provenance and a
CycloneDX SBOM attestation for its pushed digest. Its base image is pinned by
digest.

```bash
gh attestation verify oci://index.docker.io/anzel/sky:<version> -R anzellai/sky
```

**Dependency updates.** Dependabot proposes weekly updates for the Go runtime
and tools, the Rust lockfile, the npm lockfile, both Dockerfile base images
and the GitHub Actions (each pinned to a commit SHA). Security updates are
switched on. A weekly workflow proposes a `nix flake update`.
