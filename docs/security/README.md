# Sky security

This page states what Sky defends against, the security defaults of a Sky app,
and how to verify a Sky release.

## Threat model

<!-- P17 -->

## Defaults

Every setting is a `withX` builder in code first. An environment variable is
only a fallback, and it can only make a setting safer.

| Setting | Builder | Environment fallback | Default |
|---|---|---|---|
<!-- one row per setting; each phase adds its own rows -->
| Password hash (Argon2id) | `Auth.hashPasswordWith (Auth.argon2id \|> Auth.withMemoryKiB n \|> Auth.withIterations t \|> Auth.withParallelism p)` (may only raise) | none | m=19456 KiB, t=2, p=1, 16-byte salt, 32-byte key. bcrypt hashes verify and are re-hashed at sign-in |
| Argon2id memory in use at once | none | none | 128 MiB across the process (more hashes wait) |
| bcrypt cost (`Auth.hashPasswordCost`) | the cost argument | none | 10 or more (lower only in test mode) |
| Sign-in limits | `Auth.loginWith (Auth.loginOptions \|> Auth.fromClient ip \|> Auth.withAttemptLimit n windowSeconds)` | `SKY_AUTH_LOGIN_MAX_ATTEMPTS` (may only lower `n`) | `n` = 5 per (email, address), 20n per address, 10n per email, per 15 minutes. Plain `Auth.login`: 10n per email |
| Token verification (`Auth.verifyToken`, Sky.Spa cookie, console) | `Auth.verifyTokenWith { audience, issuer }` adds checks | none | HS256 only, `exp` required, 30 s skew |
| HS256 secret minimum | none | none | 32 bytes (`Auth.signToken`, `Jwt.hs256`) |
| RSA key minimum (`Jwt.rs256`, `Crypto.rsaSha256*`) | none | none | 2048 bits to sign and verify (new keys: 3072 or Ed25519), odd exponent of 3 or more |
| `Jwt.decode` | `Jwt.decodeWith { requireExpiry, audience, issuer, leeway }` | none | header `alg` must match, integer `exp` required, no leeway (`decodeWith` allows 0 to 300 s) |
| Outbound metadata and link-local addresses (169.254.0.0/16, fe80::/10, fd00:ec2::254, 100.100.100.200) | `Http.allowMetadata` (per request, code only) | none | refused for every outbound client, at dial time on the resolved address |
| Outbound private addresses (loopback, RFC 1918, CGNAT, ULA, reserved) | `Http.publicOnly` refuses, `Http.allowPrivate` keeps them open (code only) | `SKY_HTTP_EGRESS=public` (may only turn the refusal on) | allowed |
| Credentials on a cross-origin redirect | none | none | `Authorization`, `Cookie`, `Proxy-Authorization` and `withBearer` / `withApiKey` headers dropped |
| Test seams in production | none | none (`SKY_TEST_*`, `SKY_EMAIL_DRY_RUN`, `SKY_LEAK_PROBE_TOKEN` are refused at start-up) | refused |
| Trusted proxies (who may name the client in `X-Forwarded-For`) | `App.withTrustedProxies [ cidr ]`, `App.withTrustedProxyHops n` (`Live.` / `Server.` too) | `SKY_TRUSTED_PROXIES`, `SKY_TRUSTED_PROXY_HOPS` (narrow form: `0.0.0.0/0` and `::/0` refused; with a builder, may only narrow) | none: the client is the peer |
| Rate-limit keys | none | none | the client address, at most 100 000 keys per limiter; global only behind an untrusted private proxy |
| Console and `/_sky/metrics` | `App.withConsoleAuth`, `App.withConsoleEmbedOrigin` (code only) | `SKY_CONSOLE_AUTH`, `SKY_CONSOLE_TOKEN`, `SKY_ADMIN_TOKEN` | open only on a loopback bind outside production; locked off loopback whatever `ENV` says |
| Sky.Spa development session key | none | `SKY_SPA_SESSION_SECRET` | refused with no `ENV` on a bind off loopback |
| HSTS | `App.withHsts` (`Hsts.off` code only) | `SKY_HSTS=subdomains` (may only add `includeSubDomains`) | `max-age=31536000` on production HTTPS responses |
| Loopback Host guard | none | `SKY_ALLOWED_HOSTS` (names only; `*` refused) | on outside production on a loopback bind |
| Public origin | none | `SKY_PUBLIC_URL` (one exact https origin) | the request's own origin |
| Telemetry paths, query values, client IP | `Sky.Config.withTelemetryUrl`, `withTelemetryQueryKeys`, `withTelemetryClientIp` | narrows only | redacted path, no query, anonymised IP |
| Desktop web inspector | none | `SKY_WEBVIEW_DEBUG=1` (not in production) | off |
| Text log lines | none | none | control characters escaped |
| Request body, `App.api` / `Server` routes | `App.withMaxBody`, `Server.withMaxBody` (route), `Server.withDefaultMaxBody` | `SKY_MAX_BODY_BYTES` (may only lower) | 1 MiB; 413 names the route and the builder, refused before the body is read when the length is declared |
| Request body, Sky.Spa `/_rpc/<Msg>` | `App.withMaxBody` (may only raise) | `SKY_MAX_BODY_BYTES` (may only lower) | 3,000,000 bytes (the saved-model ceiling) |
| Upload (Sky.Spa upload Msg, multipart to a `Server.withMaxUpload` route) | `App.withMaxUpload`, `Server.withMaxUpload`, `Server.withDefaultMaxUpload` (a cap) | `SKY_MAX_UPLOAD_BYTES` (may only lower) | 25 MiB for a Sky.Spa upload Msg; multipart on any other route is a plain body of 1 MiB, no files |
| Sky.Live `/_sky/event` body | `Live.withMaxBodyBytes` (legacy `[live] maxBodyBytes`) | `SKY_LIVE_MAX_BODY_BYTES` (may only lower) | 5 MiB |
| Upload files on disk | none | none | streamed to `part-<n>` (0600, dir 0700), never the client's name; deleted when the handler's Task ends; 2 GiB across uploads in flight (503 past it) |
| Multipart fields | none | none | 1 MiB of fields, 1,000 parts; the CSRF token read takes at most 64 KiB and never consumes the body |
| Request bodies held in memory | none | none | a quarter of the Go memory limit (at least 64 MiB); 503 with `Retry-After` past it |
| Body throughput | none | none | 8 KiB/s on average after a 10 s grace, else 408 |
| Sky.Live event rate per session | `App.withEventRate { perSecond, burst }` | none | 300 per second, bursts of 600; 429 with `Retry-After` |
| Admission limits (`Rpc`, `Api`) | `App.withAdmission` / `Admission.install` | `SKY_ADMISSION_RPC_LIMIT`, `SKY_ADMISSION_API_LIMIT` (may only lower or add one; `0` / `off` ignored) | none |
| `Server.listen` timeouts | none | `SKY_HTTP_READ_HEADER_TIMEOUT`, `_READ_`, `_WRITE_`, `_IDLE_` (0 refused, 1 s floor) | 10 s, 30 s, 30 s, 120 s |
| Session transport | `App.withSessionTransport`, `Live.withSessionTransport` (code only) | none (`SKY_LIVE_SESSION_TRANSPORT` ignored) | cookie |
| Open streams per kind (Live SSE, WebSocket, `text/event-stream` incl. `/_sky/sub`) | none | none | 10,000 per kind |
| Open streams per client address | none | none | 64 (global cap only behind an untrusted proxy) |
| Live sessions in the memory store | `App.withMaxSessions` / `Live.withMaxSessions` | none | 100,000; sessions idle for 60 s with no stream evicted first, then 503 |
| Decompressed output (`gunzip`, `zstdDecompress`) | `Compression.gunzipWith { maxBytes }` | none | 64 MiB (`TooLarge`, domain `"compression"`) |
| Request-time schema changes (Auth revocation, telemetry) | none | none | once per database handle; without DDL rights the existing schema is read |
| Content-Security-Policy | `App.withCsp (Csp.policy \|> Csp.allow… [ … ])` (`Server.withCsp`, `Live.withCsp`); `Csp.off` code only | `SKY_CSP=strict` (the default; `off` logged and ignored) | strict policy (`script-src 'self' 'wasm-unsafe-eval'`, no inline script) on every response, every mode; never overwrites the app's header |
| Who may frame the app | `App.withFrameAncestors [ … ]` (code only; `[]` is `'none'`) | none (`SKY_LIVE_FRAME_ANCESTORS` logged and ignored) | `frame-ancestors 'self'` and `X-Frame-Options: SAMEORIGIN` |
| `X-Content-Type-Options`, `Referrer-Policy` | the app's own header wins | none | `nosniff`, `strict-origin-when-cross-origin` on every response |
| Cross-site cookie request to `Server.api` / `App.api` | `Server.crossSitePost`, `App.crossSitePost` (per route, code only); `Middleware.withCors [ origin ]` lets a listed origin through | none | a mutating request with a cookie and no `Authorization` must come from the app's origin (`SKY_PUBLIC_URL`, else the request's own); else 403 before the body is read |
| Global CSRF middleware | `Sky.Config.withCsrf False` (code only; `[security] csrf` ignored, `sky check` warns) | `SKY_CSRF` (may only turn it on; `off` logged and ignored) | on |
| Sky.Spa session cookie | none | none | `__Host-sky_spa` over HTTPS (the plain `sky_spa` is refused there), `sky_spa` over HTTP |
| Duplicate session cookies (`sky_sid`, `sky_spa`) | none | none | over HTTPS the `__Host-` cookie decides; over HTTP the first is used, logged once, and set again |
| Cookie name and value (`Server.withCookie`, `addCookie`) | none | none | name an RFC 9110 token, value RFC 6265 cookie-octets; else the response is a 500, logged as `http.invalid-cookie` |
| Static mounts (`Server.static`, Live static dir) | none | none | real path must stay inside the directory (symlinks followed); no dotfiles except `/.well-known/`; no directory listing |
| `Server.redirectLocal` | the target | none | a path on this site only; anything else redirects to `/` |
| Revocation read cache | none | `SKY_LIVE_REVOCATION_CACHE_TTL` (may only lower) | 0 s: every check reads the shared store |
| `Middleware.withBasicAuth` compare | none | none | constant time over SHA-256 digests (the length does not leak) |

## Cryptography

Sky uses Go's standard library and `golang.org/x/crypto` for every
primitive. Sky composes them as the published specifications say and never
implements a primitive itself. Each construction is tested against the
published vectors.

| Need | Use | Notes |
|---|---|---|
| Transport (HTTPS, outbound HTTP) | Go TLS | TLS 1.2 or higher. The key exchange prefers the post-quantum hybrid `X25519MLKEM768` (a gate keeps it) |
| Encrypt data under a key | `Crypto.xchachaSeal` / `xchachaOpen` | XChaCha20-Poly1305, random 24-byte nonce |
| A key from a password | `Crypto.keyFromPasswordStrong` | PBKDF2, at least 600 000 iterations |
| A key from key material | `Kdf.derive` (`Std.Crypto.Kdf`) | HKDF-SHA256 |
| Agree a key, short-lived | `Std.Crypto.Kx` | X25519, refuses a low-order peer key |
| Agree a key that must stay secret for years | `Std.Crypto.Kx.Hybrid` | The X-Wing KEM: ML-KEM-768 + X25519, combined with SHA3-256. Secure while either part holds, so a recording made today stays safe against a future quantum computer ("harvest now, decrypt later"). Public key 1216 bytes, ciphertext 1120 bytes. ML-KEM is never offered alone |
| Signatures | `Std.Crypto.Sign`, `Jwt.eddsa` | Ed25519 |
| An encrypted session with a pinned key | `Std.Crypto.Noise` | Noise IK over X25519. Not post-quantum yet: no published hybrid Noise pattern has interoperable test vectors |

Secret keys are opaque types that redact themselves in every print, log and
JSON path, and a session store refuses them. Their bytes leave only as a
`Secret`.

## Supply chain verification

Every Sky release from v0.32.6 is checked and signed as follows. A failed
check stops the release before anything is published.

**What the release gate scans** (`release.yml`, jobs `gate-supply-chain`,
`gate-codeql`, `gate-image`, all in `release: needs:`):

| Check | Tool (pinned by version and SHA-256) | Fails on |
|---|---|---|
| Go vulnerabilities in code Sky calls | govulncheck v1.10.0 | a called vulnerability in `runtime-go`, `tools/*`, or the Go module a `sky build` of a Sky.Live, a Sky.Spa and the `13-skyshop` app writes |
| Rust advisories, licences, sources | cargo-deny 0.22.1 (`rust/deny.toml`) | a RustSec vulnerability, a yanked, unmaintained or unsound crate, a licence that is not permissive, a source other than crates.io |
| Every lockfile and the bundles | OSV-Scanner 2.7.1 (`osv-scanner.toml`) | a known vulnerability in any tracked `Cargo.lock`, `go.mod` (examples included) or `package-lock.json`, found with `git ls-files`, the trainer's Python lock, or the published PostgreSQL, sky-llama and sky-trainer bundle SBOMs (components with an OSV ecosystem; C and C++ components are listed, not matched) |
| Secrets in the repository | gitleaks 8.30.1 (`.gitleaks.toml`) | a secret anywhere in the history (each commit's new changes are scanned per commit) |
| Code | CodeQL (Go, Rust, JavaScript, Actions; `scripts/ci/codeql-gate.py`) | a HIGH or CRITICAL result not named in `.github/codeql/false-positives.toml` (one entry per result: rule, file, flagged line, reason), or an entry there that matches no result |
| The Docker image | Trivy 0.76.2 | a HIGH or CRITICAL vulnerability that has a fix |
| Test-only Go modules | `scripts/ci/go-test-module-ban.sh` | miniredis or gopher-lua (or webview_go outside its build-tagged file) reached by a non-test package |
| Repository settings | `scripts/ci/repo-settings-check.sh`, run by the tag preflight with the maintainer's gh login | secret scanning, push protection or Dependabot security updates switched off |
| Exceptions | `scripts/ci/advisory-expiry-check.sh` | an ignore entry with no reason, no date, or a date that has passed |

Each check has a falsifier (`scripts/ci/supply-chain-falsify.sh`) that plants
a defect from `tests/security-fixtures/` and requires the check to fail. The
release runs them every time.

**Audit your own app.** `sky audit` runs the same pinned govulncheck and
OSV-Scanner over the Go modules your app's build generates (the runtime's
dependencies and every `sky add` module), and refuses a Go toolchain with a
known standard-library advisory. `sky verify` runs it as a step. See
[`../tooling/audit.md`](../tooling/audit.md).

**Verify a release archive.** Each archive has a build provenance attestation
and two CycloneDX SBOM attestations (the compiler's Rust crates and the Go
runtime). Both SBOMs are also release assets.

```bash
gh attestation verify sky-linux-x64.tar.gz -R anzellai/sky
gh attestation verify sky-linux-x64.tar.gz -R anzellai/sky \
  --predicate-type https://cyclonedx.org/bom
sha256sum -c checksums.txt --ignore-missing
```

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
