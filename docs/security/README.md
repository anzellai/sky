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
| Telemetry paths, query values, client IP | `Sky.Config.withTelemetryQueryKeys` | none (env values ignored) | redacted path, no query, anonymised IP |
| Desktop web inspector | none | `SKY_WEBVIEW_DEBUG=1` (not in production) | off |
| Text log lines | none | none | control characters escaped |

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
