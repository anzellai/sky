# Changelog

Notable user-visible changes. Keep this file additive — never rewrite history.

> **Release-notes source.** When a version is tagged, its section here is copied
> into the GitHub Release body, and `sky upgrade` prints those notes for every
> version between the user's current binary and the one they upgrade to
> (`sky upgrade --notes` previews without upgrading). To make a release surface a
> **⚠ breaking-change / migration banner** on upgrade, give the relevant
> subsection a heading containing the word **"Breaking"** or **"Migration"**
> (e.g. `### ⚠ Breaking changes`, `### Migration`). Keep migration steps concrete
> and copy-pasteable — this is the text a user sees the moment they upgrade.
>
> **A patch carries no breaking change.** The release workflow refuses a patch
> tag (`vX.Y.Z`, `Z > 0`) whose section has a heading with the word "Breaking"
> (`xtask patch-semver`, `docs/policy/stability.md`). A soundness or security
> fix that must change behaviour in a patch goes under `### Migration`.

## v0.34.0 (unreleased)

### Security

- **`sky verify` refuses a Go below the secure floor too.** v0.33.4 set the
  floor (Go 1.27.5 / 1.26.12) for `sky build`, `check`, `run`, `test`,
  `watch` and `sky doctor`; `sky verify` ran its steps on the older Go. It now
  refuses first, with the same message.
- **`sky upgrade`, `install.sh` and the `Dockerfile` check the release
  signature (#408).** Each one checks the Sigstore signature bundle
  (`checksums.txt.sigstore.json`) of `checksums.txt` before it installs
  anything, and refuses a release that has none or whose signature does not
  verify. The signature must come from the release workflow for the tag that
  is installed. `install.sh` uses `cosign`, `gh` or `openssl`
  (`SKY_INSTALL_VERIFIER` picks one). `--insecure-skip-signature` (a flag
  only, never an environment variable) installs with the checksum check only
  and warns. A release from before v0.34.0 has no signature, so `install.sh
  --version 0.33.3` and `SKY_VERSION=0.33.3` now fail. See
  `docs/migration/v0.34.md` and `docs/security/README.md`.
- **Release archives are signed with cosign keyless signing (#409).** The
  release job signs every asset and publishes `<asset>.sigstore.json` next to
  it, then checks every signature before it publishes. A new release gate,
  `gate-reproducible-build`, rebuilds `sky-linux-x64` from another path and
  requires the bytes of the shipped archive. `docs/security/slsa.md` states
  that Sky meets SLSA Build Level 2 and does not meet Level 3. Apple
  notarisation of the macOS binaries and Authenticode signing of the Windows
  binary are not in this release.

### ⚠ Breaking changes

- **Sky Console sessions and roles (#412).** A console session now ends
  after 15 minutes with no activity, and every console cookie from before the upgrade signs in once
  again (the cookie now carries the role). An `App.withConsoleAuth` identity
  is read-only unless its claims say `role` = `operator`; only the new
  operator actions need that role. See `docs/migration/v0.34.md`.
- **New names that two `exposing (..)` imports can share (#412).**
  `withConsoleOidc` and `withConsoleOperators` are in `Std.App`, `Std.Live`
  and `Sky.Http.Server`. A program that exposes two of them with `(..)` and
  uses the bare name gets `[E1012]`: write `App.withConsoleOidc`.

- **Verified TLS to a remote PostgreSQL or Redis in production (#415).** A
  new policy, `Sky.Config.withDatabaseTls` / `Sky.Config.withRedisTls`
  (`TlsInProduction` by default, `TlsAlways`, `TlsNotRequired`), covers every
  network path to PostgreSQL (`Db.connect`, the session store, `Std.Jobs`,
  analytics, telemetry) and to Redis (the session store, the broker). In
  production a host that is not loopback needs verified TLS: a PostgreSQL
  string with no `sslmode` gets `sslmode=verify-full`, a weaker `sslmode` is
  refused, Redis needs `rediss://` with certificate checks on, and a server
  that does not offer TLS is refused. The app refuses to start, and the
  message names the builder and the fix. `sslrootcert=/path/ca.pem` names a
  private CA for both. `SKY_DB_TLS=verify-full` / `SKY_REDIS_TLS=verify-full`
  may only make the policy stricter. Tests run a real TLS PostgreSQL and a TLS
  Redis with a throwaway CA. See `docs/migration/v0.34.md`.

### Added

- **`Std.Audit`: typed, tamper-evident audit events (#410).** An event has
  an actor, an action, a target, an outcome (`Success`, `Failure`,
  `Denied`), a source, a request id and detail, and the runtime sets its
  time. `Audit.record log event` writes it to every sink of the log:
  `Audit.store db` (the hash-chained table `sky_audit_events`, SQLite or
  PostgreSQL, one chain across replicas) and `Audit.jsonLines path` (synced
  before it counts). Each sink is a hash chain (HMAC-SHA256 with
  `Audit.withKey`), and `Audit.verify sink` returns `Intact count head` or
  `Broken seq reason`. Events are never sampled and never dropped: a full
  queue fails the record, and so the action, after `FailAfter ms` (default
  2000) or waits (`Wait`), per action (`Audit.withPressure "payment.*"`).
  Std.Auth (sign-in, the new `Auth.signOut`, register, role and account
  changes) and the Sky Console (sign-in, sign-out) write events too, to the
  log `Audit.install` names. Tests: a changed, removed or reordered event is
  found on SQLite, PostgreSQL and in a file; a load test with 32 writers
  against a slow sink and a queue of 4 loses no event. See
  `docs/security/audit-log.md`.

- **`Std.Auth.Totp` and `Std.Auth.Passkey`: second factors (#411).**
  `Std.Auth.Totp` is an authenticator-app factor (RFC 6238, HMAC-SHA-1, 6
  digits, 30 s): `enrol` gives the secret and the `otpauth://` URI, `confirm`
  turns it on and returns ten single-use recovery codes (stored as SHA-256
  hashes), `verify` checks a code with a window of one step either side and
  refuses a code used before. The secret is sealed with XChaCha20-Poly1305.
  `Std.Auth.Passkey` (experimental) is WebAuthn on go-webauthn
  (BSD-3-Clause): registration and sign-in, with or without a user name; the
  browser half is the widget island `"sky-passkey"` from `/_sky/passkey.js`,
  on Sky.Live and Sky.Spa under the strict CSP. Five failed tries per user
  in 15 minutes refuse with `"auth"` / `"TooManyAttempts"`, and every factor
  change and use writes a `Std.Audit` event. Tests: the RFC 6238 and RFC 4226
  vectors, a software authenticator in Go, and `scripts/mfa-e2e.sh`, which
  signs in with each factor in Chromium (a virtual authenticator) on both
  targets. Only a program that calls a `Passkey` function links
  `github.com/go-webauthn/webauthn` and its dependencies (the build sets the
  Go tag `sky_passkey` for it); every other binary carries none of it.

- **Sky Console: OpenID Connect sign-in, roles, an audit line per action,
  idle timeout (#412).** `App.withConsoleOidc { issuer, clientId }` (or
  `SKY_CONSOLE_AUTH=oidc` with `SKY_CONSOLE_OIDC_ISSUER` /
  `SKY_CONSOLE_OIDC_CLIENT_ID`) signs people in through any OpenID Connect
  provider: the code flow with PKCE (S256), state and nonce in a one-use
  signed cookie, and the ID token's signature (JWKS, asymmetric algorithms
  only), issuer, audience, `azp`, expiry and nonce checked. Roles:
  `operator` or `read-only` (`App.withConsoleOperators` for OIDC,
  `role = "operator"` in an `App.withConsoleAuth` identity), checked on
  every operator action (the new Actions page: end every console session,
  cancel a training run). Every console action writes a `Std.Audit` event:
  sign-in, sign-out, every page view, every Msg a person sends, every API
  read and every operator action, allowed or denied. A session idle for 15
  minutes ends (`SKY_CONSOLE_IDLE_TIMEOUT` may only shorten it).
  The token sign-in can have a second factor: with the base32 secret
  `SKY_CONSOLE_TOTP_SECRET` set
  (`head -c 20 /dev/urandom | base32`, added to an authenticator app), a
  right token shows a code form, and the console signs in only with the
  6-digit code. The factor is optional: without the secret the token alone
  signs in, as before, so a deploy that worked on v0.33 keeps working. In
  production, a token console with no second factor is named under the
  `listening` line, and `sky audit --posture` reports it as a low
  `console_auth` finding that recommends OIDC or the TOTP secret. Tests: an
  in-process OIDC provider (the happy path and eleven refusals), a read-only
  identity cannot run an operator action, every action writes an event, a
  production token sign-in with no TOTP secret signs in with the token
  alone, and with the secret it needs the code.

- **Stability tiers for stdlib modules (#292).** Each stdlib module states
  its tier in a `-- @stability` line above its module header: `stable` or
  `experimental`. `Std.Crypto.Cpace` and `Std.Auth.Passkey` are
  experimental. `sky
  doc` prints the tier, `sky doc --list` groups the experimental modules, and
  the LSP hover on an import name shows the tier. A build that imports an
  experimental module prints a one-line note at the import. Tests fail when a
  stdlib module has no tier or the policy table disagrees with the sources.
  See `docs/policy/stability.md`.

- **`sky doc --evidence sbom`: an SBOM of the build (#399).** It writes a
  CycloneDX 1.6 (default) or SPDX 2.3 (`--format spdx`) Software Bill of
  Materials. The modules come from the build information of each built Go
  binary, and `sky` cross-checks them with `go version -m` before it writes
  the file. It names the Sky toolchain and runtime, the Go toolchain and
  standard library, and each output file with its SHA-256. Each release
  attaches the SBOM of the reference app (`examples/01-hello-world`, in both
  formats), made by the released `sky`. See `docs/tooling/cli.md`.

- **`sky audit --vex` and `--licences` (#400).** `--vex <file>` writes the
  findings of the audit as VEX statements (OpenVEX 0.2.0, or CycloneDX 1.6
  VEX with `--format cyclonedx`), so a reviewer sees which advisories affect
  the app. `--licences` checks the licence of every Go module the build links
  against a policy (the default policy, or `--policy policy.toml`). A module
  with a licence on neither list, or with no known licence, fails the check.
  See `docs/tooling/audit.md`.

- **`sky audit --posture` and `sky doc --evidence posture` (#401).**
  `sky audit --posture` reads the production security settings from the
  type-checked program, `sky.toml` and, with `--env-file`, the names (never the
  values) of a deploy environment. It reports the state and source of each
  control (CSP, HSTS, framing, cookies, CSRF, console authentication, the
  metrics token, admission limits, request limits, the session store,
  PostgreSQL and Redis TLS, egress, telemetry, error detail, trusted proxies
  and health probes) and exits 1 on a finding. A `--policy` file can require a
  stricter state. `sky doc --evidence posture` writes the same report as
  Markdown or JSON and exits 0. See `docs/tooling/audit.md`.

### Fixed

- **A stdlib record alias crosses the Sky.Spa wire in a Msg.** A Msg that
  carried a record declared in the stdlib (`Std.Auth.Passkey.Challenge`, a
  server task's result; `Std.Auth.Passkey.Answer`, an island event) failed
  the `web:app` build with "no codec for an anonymous record": the split's
  shape table held only project and dependency records. It now holds the
  records and unions of every stdlib module the project imports (a project
  type of the same name or shape still wins), names them by their module in
  `Shared` and derives their codecs.
- **A Sky.Spa client builds again (#415).** `runtime-go/rt/data_tls.go` had no
  build constraint and called a server-only function, so every `web:app`
  wasm client failed with `undefined: detectDriver`. It is now built for the
  server only.
- **`sky lsp` picks up a library's changed exports without a restart
  (#206).** The LSP read the project's modules, `.skydeps/` packages and local
  path dependencies once. It now compares them with the disk once a second
  and on `didSave`, `didClose` and `workspace/didChangeWatchedFiles`, reads a
  changed file, loads a new one, and publishes the diagnostics of every open
  document again. An edit to an open module republishes the documents that
  import it. A module added to a library resolves at once: the salsa module
  registry is now tracked.

### Internal

- **A build short of memory gives the Go compile a memory limit (#373).**
  `sky build` estimates the Go compile of the generated `main` package from
  the size of `main.go` (500 bytes per byte for a wasm client, 300 for a
  native build, from `docs/perf/runs/build-memory-20261211`). When the
  available memory does not hold that plus the 1 GB reserve, the `go build`
  runs with `GOMEMLIMIT` at the available memory less the reserve (at least
  1000 MiB), and `sky` prints one line. On the build-memory gate's app this
  takes the wasm `main` compile from 2578 MB to 1829 MB, at 1.2 to 1.8 times
  the compile time. A machine with enough memory is unchanged, and a
  `GOMEMLIMIT` or `GOGC` you set always wins. The build-memory gate
  (`spa_build_tree_peak`) now also bounds the Go `compile` of `main` in either
  leg, measured with a `-toolexec` wrapper, at 3356 MB (the release runner's
  2918 MB plus 15%).
- **The kernel return has its own narrowing reason (#230).** A runtime
  kernel's `any` result narrowed at the call site says `/* kernel return */`
  in the emitted Go (doc 14 origin R5), not `/* FFI return */`, and
  `xtask coerce-floor --write-reasons` writes the census by reason and, for
  R5, by kernel to `docs/coverage/coerce-floor-reasons.tsv`. The emitted
  narrowing itself is unchanged.
- **`Task.map`, `Task.sequence` and 20 more kernels call typed runtime
  entry points (#230).** A `Task.map` with a typed callback no longer wraps
  the callback in an eta wrapper that narrows its argument, and the call
  site of `String.fromInt`, `Char.toCode`, `Math.round`, `String.join` and
  the other kernels with one result type narrows nothing. The coerce-floor
  census falls from 14454 to 13839 narrowings over 86 projects. Behaviour is
  unchanged; the runtime tests compare each typed entry point with its
  erased kernel.
- **A `[]any` list takes the typed list twins (#230).** `List.reverse`,
  `take`, `drop`, `length`, `isEmpty`, and `List.map` / `filter` /
  `filterMap` / `indexedMap` with a callback over the same element type, run
  the typed runtime helpers on a list whose Go type is `[]any`. The census
  falls from 13839 to 13748.
- **An annotated polymorphic def is a Go generic (#229).** A def such as
  `count : List a -> Int` is emitted once as `func Main_count[T1 any](…)`,
  and a direct call names its type arguments from the arguments' own Go
  types (`Main_count[Main_Item_R](items)`), so the caller no longer rebuilds
  a typed list as `[]any` and narrows the result back (doc 14 origin R12,
  lever §5.5). One emit per definition, never one per instantiation. A
  constrained (`number`, `comparable`, …), row-polymorphic or unannotated
  def, and a def whose generic body would convert a type-parameter value
  (`List.member`, `List.head`, `==`, a callback into an erased slot), stays
  erased; a partial application or a value reference names `F[any, …]`. The
  coerce-floor census falls from 13748 to 13602. Behaviour is unchanged.
  Measured (darwin/arm64, the same tree with and without the
  change): the app binary of `00-standard-libs` +768 bytes,
  `35-composite-generics` -49,744 bytes (-0.13%), `37-composite-live-shop`
  +2,432, `19-skyforum` +576, the Sky.Spa bench at 24 fields +2,816 (backend)
  and +1,241 (wasm); the `go build` of the main package stays within 3% (3.05
  to 3.15 s, 4.32 to 4.35 s, 4.94 to 5.01 s). The budget, 1% of binary size
  and 5% of `go build` time, holds.
- **The patch-semver release gate (#418).** `xtask patch-semver` runs in the
  release workflow before anything builds. It refuses a patch tag (`vX.Y.Z`,
  `Z > 0`) whose `CHANGELOG.md` section has a heading with the word
  "Breaking". A soundness or security fix that must change behaviour in a
  patch goes under `### Migration`. The CHANGELOG preamble states the rule.
- **The stability and semver policy is adopted (#284).**
  `docs/policy/stability.md` says what a version number promises, which parts
  of Sky are public, and how a public item changes (a deprecation, one minor
  release with both forms, and a migration note).
- **A soundness statement (#419).** `docs/security/soundness.md` lists every
  place where a well-typed program can still fail at run time, with the panic
  class, how an app guards it and the gate for it. A test checks the origin
  table against `docs/rust-rewrite/14-runtime-narrowing-taxonomy.md` §3 and
  `rust/crates/xtask/coerce_floor.golden`.
- **The panic class list is checked against the runtime (#422).** The docs
  said eleven and twelve panic classes. `loudPanicClass` and `classifyPanic`
  name thirteen, `Unexpected` included. A test reads the classes from the two
  Go functions and fails when a live doc states another count or a class table
  misses a row.


## v0.33.4 — Go 1.27.5 and x/net v0.64.0 security update (2026-12-12)

### Security

- **Sky refuses a Go toolchain with the December net/http advisories.** Go
  before 1.26.12, and 1.27 before 1.27.5, has six standard-library
  advisories that a Sky server calls: GO-2026-7037 (media type parsing),
  GO-2026-7038 (JSON decode errors), GO-2026-7039 (multipart
  `Content-Disposition`), GO-2026-7049 (an HTTPS proxy HTTP/2 connection
  pooled under the target host), GO-2026-7051 (IDNA processing) and
  GO-2026-7052 (`httputil.ReverseProxy` with many trailers). Most of them let
  a client make a server use too much CPU or memory. `sky build`, `check`,
  `run`, `test`, `watch` and `sky doctor` now refuse a 1.26 below 1.26.12
  and a 1.27 below 1.27.5, and the message names the advisories, the
  installed Go and the minimum. The `audit` step of `sky verify` refused
  these Go releases already. Install a newer Go (https://go.dev/dl). CI
  builds with Go 1.27.5, the Docker image `anzel/sky` is built from
  `golang:1.27.5-trixie`, and the Nix package takes Go 1.26.12 from
  nixpkgs-unstable.
- **The Go runtime requires `golang.org/x/net` v0.64.0.** v0.63.0 has
  GO-2026-7051 and GO-2026-7052 too, and a Sky app calls the IDNA code
  through `Profile.ToASCII`. Because of it, the `audit` step of `sky verify`
  (and `sky audit`) failed in every Sky project, also with a secure Go. The
  runtime's `go.mod` is copied into every app, so the next build of an app
  requires v0.64.0, and the audit passes again. `golang.org/x/crypto` moves
  to v0.60.0, which x/net v0.64.0 requires. `examples/11-fyne-stopwatch`
  moves to x/net v0.64.0 too. Run `sky upgrade`, install Go 1.27.5 or
  1.26.12, then build. No change to your code is necessary.

## v0.33.3 — Session store keeps translated text (2026-12-10)

### Fixed

- **A DB session store saves a model that holds a `Std.I18n.Text`.** A
  Sky.Live model with a `Std.I18n.Text`, `Std.I18n.Overrides` or
  `Std.Money.Rates` field could not be saved by the sqlite, postgres or redis
  session store. The log showed `session <id> not persistable (gob: type not
  registered for interface: []rt.T3[string,string,string])`, and the session
  stayed in memory only, so a restart or another replica lost it. A stdlib
  type keeps its data behind an interface, and the store registered only
  named record types there, not a list or a `Dict`. Now the store registers
  every type it finds behind an interface, and every program registers the
  data types of its stdlib values at start, so a restarted process reads the
  saved session back. A generated enum behind an interface is registered the
  same way. No change to your code is necessary.
- **A `web:app` build of an entry in a subfolder keeps one copy of the
  entry.** For an entry such as `src/Apps/Portal.sky` (`module Apps.Portal`),
  the build wrote the generated entry as `src/Portal.sky` beside the copied
  original, so two files declared the module. An app with
  `App.withSessionState` then failed with a false `[E2020]` ("declares its
  session state more than once"), and other apps could build the wrong copy.
  `sky build`, `sky check`, `sky spa-split`, `sky fuzz` and the diagrams now
  stage the entry at its own path. No change to your code is necessary.
- **Two files of a project that declare one module are refused.** The
  program got one of them by load order. `Main` is exempt, because
  alternate entry files (`Main.sky`, `MainTui.sky`) each declare it. The error names both files. Give
  each file its own module name, matching its path under the source root.
- The Redis pub/sub payload encoder uses the same registration as the
  session store. Its own copy marked a failed registration as done, so a
  type that failed once was never registered again.

## v0.33.2 — Go toolchain floor (2026-12-08)

### Security

- **Sky refuses a Go toolchain with a known `net/http` crash.**
  GO-2026-6859 (CVE-2026-97054): any client can crash an HTTP/1 server
  built with Go before 1.26.11 (or 1.27 before 1.27.4) through a header race
  in `MaxBytesReader`. Every Sky server caps request bodies with
  `MaxBytesReader` since v0.33.0, so every Sky server built with such a Go
  could be crashed remotely. `sky build`, `check`, `run`, `test` and `watch`
  now refuse a Go older than 1.26, a 1.26 below 1.26.11 and a 1.27 below
  1.27.4, and `sky doctor` reports the same error. The message names the
  advisory, the installed Go, the minimum and the fix (upgrade Go:
  https://go.dev/dl). A newer minor (1.28 and later) passes. No variable or
  flag weakens the check.
- The secure floor has one source, `rust/crates/project/src/go_floor.rs`: a
  table of the supported Go minors and the first patched release of each.
  Its newest entry is the `toolchain go1.27.4` line of `runtime-go/go.mod`,
  and a test keeps the two equal.

### Changed

- **CI builds with the pinned Go.** Every `actions/setup-go` step reads
  `runtime-go/go.mod` (`go-version-file`), so CI builds with exactly Go
  1.27.4. A floating `go-version: '1.26'` could use an older 1.26 release
  cached on the runner. One leg, release.yml `gate-stress`, runs on Go 1.26.11
  with `GOTOOLCHAIN=local` to prove the older supported minor still works.
  `tests/workflows_parse.rs` holds both rules.
- A generated app's `go.mod` drops the runtime's `toolchain` line, so a Go
  on the 1.26 line builds the app itself and never downloads a newer
  toolchain. The `go` line stays `go 1.26.0`.
- The release image is `golang:1.27.4-trixie`, pinned by its multi-arch index
  digest.
- The Nix package puts Go 1.26.11 on `PATH` (the `nixpkgs-unstable` pin moved
  from Go 1.26.10), so a Nix install with no other Go passes the floor.
- **Go 1.27.4 needs more memory to build a large wasm client.** On the
  1400-field Sky.Spa gate app its wasm `main` compile peaks about 16% higher
  than on Go 1.26.11 (2763 MB against 2386 MB). Sky's own build steps are
  unchanged. The build-memory gate budget for the legs in order moves to 3434 MB
  from these measurements (`docs/perf/runs/build-memory-20261208`). The
  default plan keeps 4490 MB. A machine short of memory can
  build with Go 1.26.11, which passes the floor. The same compile is slower
  too: a Sky.Spa rebuild after an edit takes about 16% longer on the CI
  runner (1.84 against 1.58 times the reference build), so the build-speed
  budget is re-seeded from three Go 1.27.4 runs.

### Fixed

- **A Sky.Live session cap no longer refuses a visitor while a slot is free.**
  A new session counted twice for a short time, as a stored session and as
  its reserved slot, so a burst of new visitors under `App.withMaxSessions`
  could get 503 with the store one session under the cap. The store write
  that holds the new session now gives its slot back under the same lock.
- **A pinned download waits out a short rate limit.** `sky` fetches the
  PostgreSQL bundle, the osv-scanner binary for `sky audit` and the ZXing jar
  for the Android scanner with curl, with two quick retries. Maven Central
  answered HTTP 429 three times within seconds and the Android build failed.
  All three now retry up to six times within three minutes, with a growing
  wait, and honour `Retry-After`. Each file is still checked against its
  pinned SHA-256.
- **A slow host no longer fails the local AI engine install.** The check
  that runs `llama-server --version` once before the engine counts as
  installed had a 60 s limit, and the engine sets up its GPU backends before
  it answers. A slow or busy Mac ran past it and got `EngineFailed`, worded
  as a build that "failed on this host". The limit is now 5 minutes, and a
  check that runs out of time says so.
- A runtime test hashed two equal values with a 1 ms budget and could see
  two different digests on a slow runner. The test hash now fails loudly
  when its walk is cut short. The app's own model hash was not affected.

### Docs

- README, `docs/getting-started.md`, `docs/tooling/cli.md`, AGENTS.md and
  `templates/AGENTS.md` state the new minimum.
  `docs/migration/v0.33.md` has a v0.33.2 entry.

## v0.33.1 — web:app trust fixes found in the v0.33.0 rollout (2026-12-08)

### Fixed

- **`[W1102]` no longer warns about a field the `App.withRequest` hook
  writes.** On a `web:app` build the backend runs the hook on the request
  before every server arm, so a field it sets (for example a signed-in admin
  read from a signed cookie) holds the server's value, never the one the
  client sent. v0.33.0 counted only server arms as writers, so a server arm
  that read such a field got a `[W1102]` warning that said the user chose its
  value. The hook's own model write now counts as a server write, and the
  `sky-out/spa-trust.txt` report names it as a writer. A hook whose write set
  the build cannot read still leaves the warning.
- **Navigation works again in a routed `web:app` whose server arms write
  `page`.** v0.33.0 signed every model field that only server code writes,
  and it did not count the client's router, which sets `page` from the URL on
  every navigation. When a server arm also wrote `page`, the field was
  signed, so the first server call after a link click was refused as
  `spa_forge` ("a signed value does not match its tag") and the page did not
  change. The routed `page` field is now client input (Free in
  `sky-out/spa-trust.txt`), like the URL it comes from.
- **`SKY_TEST_MODE=0` no longer stops a production process.** v0.33.0
  refused to start a production process when a test-only variable was set,
  and counted any value, so a CI script that kept a process out of test mode
  with `SKY_TEST_MODE=0` (or `false`) was refused. A switch that is off
  changes nothing, so it is no longer named: `SKY_TEST_MODE` counts when test
  mode is on, and `SKY_EMAIL_DRY_RUN` when it is `1`. Every other test-only
  variable still counts when it is set.

### Docs

- `docs/migration/v0.33.md`: a symlinked upload folder inside a static
  directory answers 404 since v0.33.0; mount the folder or bind-mount it.
- `docs/migration/v0.33.md`: `ENV=test` is a production value, so a
  `.env.test` or a CI script that sets it beside `SKY_TEST_MODE` stops the
  test run. Set `ENV=development` there.

## v0.33.0 — security release (2026-12-07)

A minor release, not a patch, because it has breaking security changes. It
was prepared as v0.32.6.

A security release. It makes the safe setting the default for every web app,
checks more at compile time, and gates the release on supply-chain scans. Each
security setting is a `withX` builder in code. An environment variable is a
fallback that can only lower a limit or turn a check on: a weaker setting is
code only. Read the breaking changes below before you upgrade, and see
`docs/migration/v0.33.md` for the before and after of each one. `docs/security/README.md` lists every default.

### ⚠ Breaking changes and migration

#### Fails to compile

- **Every credential argument is a `Secret` (`[E2001]`).** A password or a
  token passed as a `String` is a type error whose hint says to wrap it where
  it enters: `Auth.register`, `Auth.login`, `Auth.loginWith`,
  `Auth.hashPassword`, `Auth.hashPasswordCost`, `Auth.hashPasswordWith`,
  `Auth.verifyPassword` (the hash stays a `String`), `Auth.passwordStrength`,
  the token of `Auth.verifyToken`, `Auth.verifyTokenWith`,
  `Auth.verifyTokenWithAlgorithm` and `Auth.setSlidingCookie`, the token of
  `Jwt.decode` and `Jwt.decodeWith`, the password of
  `Middleware.withBasicAuth`, and in `Std.Email` the key of `Resend` and
  `SendGrid`, `SesConfig.secret`, `SmtpConfig.pass`, `withSesSecret` and
  `withSmtpPass`. A `Ui.form` submit field stays a `String`: write
  `Auth.login db form.email (Secret.fromString form.password)` in the server
  arm. `Secret.fromEnv "NAME"` reads one from the environment. The kernels
  unwrap the `Secret` themselves.
- **A `case` must cover nested shapes (`[E3001]`).** `Ok (Just v)` with
  `Err e`, a tuple that misses a pair, `x :: xs` alone, and a
  `case ( msg, model.page )` that misses one pair are refused. The error shows
  a missing value (`missing: Ok Nothing`). Add a branch for it, or a last
  `_ ->`. The check also runs on `.skydeps` packages.
- **A pattern head that names no constructor is `[E1001]`** (`LT -> …`, a
  misspelt `Wrapp x`), with the nearest constructor in scope. Sky has no
  `Order` type: `compare` returns an `Int`.
- **`==` / `/=` on a function or a secret is `[E2018]`.** Compare secrets with
  `Crypto.constantTimeEqual` or `Crypto.hmacSha256Verify`. The check is
  structural: a `Secret` inside a custom type (`Creds a == Creds b` with
  `type Creds = Creds Secret`), `List.member` on a `Secret` and a helper that compares its parameter (`same a b = a == b`)
  are refused too, also when the helper is passed as a value
  (`List.map2 same xs ys`) or partly applied.
- **A computed pub/sub topic is `[E2019]`.** `Cmd.publish`,
  `Cmd.publishNoEcho`, `PubSub.publish`, `PubSub.publishNoEcho` and
  `Sub.subscribeTopic` take a literal or a top-level `String` constant. Use a
  typed `PubSub.topicFamily` and `PubSub.topicOf key family` for a computed
  one.
- **A definition too complex to check is `[E2017]`** (past 250 000 checker
  steps and 64 for each expression of the definition). Add an annotation, or raise the budget with `--check-budget`.
- **`HttpRequest` has an `egress` field.** A full record literal adds
  `egress = Http.defaultEgress` (`[E2001]` otherwise). `Http.defaultRequest`
  and the `with…` builders compile as before.
- **New names can clash under `exposing (..)` (`[E1012]`).** `Std.App`,
  `Std.Live` and `Sky.Http.Server` share the `with…` security builder names
  and `crossSitePost`. Also new: the `Std.Auth`, `Sky.Core.Jwt`,
  `Sky.Core.Crypto`, `Sky.Core.Math` (`wrapAdd` …), `Std.Compression`
  (`gunzipWith`), `Std.PubSub` / `Std.Cmd` (`publishTo` …), `Sky.Core.Http`
  (`publicOnly` …), `Std.Xml` (`sourceOf`), `Std.Csv` (`encodeSafe`),
  `Std.Db` (`insertRowOnly`, `updateByIdOnly`), `Std.Crypto.Kx.Hybrid` and `Std.Crypto.Noise`
  (`initiatorHybrid` …) names, and the modules
  `Std.Csp` and `Std.Hsts`. Qualify the name (`App.withCsp`,
  `Auth.withIterations`, `Cmd.publishTo`). The new module `Std.Session`
  exports `State`, `state`, `withMaxBytes`, `get` and `update` (`update` is
  also a `Std.Sync` name, `withMaxBytes` a `Std.Cache` name), and `Std.App`
  and `Std.Live` both export `withSessionState`: import it as
  `Std.Session as Session` and write `App.withSessionState`.
- **A `Secret` or a crypto key in a client app's model is an error.** A
  server-rendered `web:app` model field that holds a `Secret` or a crypto key
  (other than a device key of `App.withClientCrypto`) was a warning: the first
  paint wrote it into the page. It is now a build error whose fix is
  `App.withSessionState` (`docs/skyspa/session-state.md`).
- **`[E2020]` is new: the session state never goes to the browser.** With
  `Std.Session`, the state type (aliases expanded) or `Session.State` in the
  model, in a `Msg` payload or in a pub/sub topic is refused on every target,
  as are a second `withSessionState` and a `Session` call on another handle
  or with none declared. Map the task to what the page needs
  (`Session.get st |> Task.map summary`).
  `docs/errors/E2020-session-state.md`.
- **`App.withSession "<field>"` must name a model field**, and without it the
  session is the field whose declared type is `Session` / `Maybe Session`.
- **Sky does not build for a 32-bit Go target.** `sky build`, `sky check`,
  `sky run` and `sky test` refuse `GOARCH=386`, `arm`, `mips`, `mipsle` and
  every other GOARCH whose Go `int` is 32 bits ("Sky does not build for
  GOARCH=arm: Sky's Int is 64 bits and Go's int is 32 bits on this target.
  Build for arm64 or amd64."). Sky's `Int` is Go's `int`, so such a build
  overflowed, or gave another answer, where a 64-bit build did not, and the
  runtime's tests did not compile there. The decision reads `GOARCH`, else
  the host. `GOOS=js GOARCH=wasm` (a Sky.Spa client) and `wasip1` are not
  affected: Go's `int` is 64 bits on wasm. The release job's 386 and arm legs
  of `gate-recursion-qemu` are gone (their stack-guard assembly is still
  vetted). `docs/KNOWN_LIMITATIONS.md` item 12.

#### Fails or behaves differently at run time

- **An app that builds for Sky.Live builds for `web:app` with no extra
  builder, and the backend checks each request at run time.** No trust
  check fails a `web:app` build. The backend checks what each
  `/_rpc/<Msg>` request carries, as Sky.Live checks each event against the
  view it rendered (`docs/skyspa/auto-split.md` §30). It is not yet the
  same safety as Sky.Live in every case: the cases the build cannot check,
  listed below, are accepted as sent and named by a warning. Closes #374.
  - a Msg argument the view copies out of an element of a server list
    (`Delete note.id` for each note) comes with a membership witness, and an
    id in no element the server sent is refused (`400`): no IDOR;
  - a Msg argument the view builds from some of its type's literals only
    (`Pick Home`, `Pick Help`) refuses any other value (`400`);
  - a server Msg nothing in the app builds is refused (`400`) and its arm
    never runs;
  - a client arm that computes a value a server arm reads (`count + 1`, a
    literal picked from a server answer) runs on the server, on checked
    values, and holds later Msgs while it runs, as Sky.Live runs it. A value
    only the view reads (`busy = False` in a result arm) promotes nothing;
  What the build cannot check is accepted as sent and named by a warning:
  `[W1100]` a server effect with no guard, `[W1101]` a value whose origin the
  build cannot trace, `[W1102]` an identity value only the client writes,
  `[W1104]` a declared session no server arm writes, `[W1106]` a server Msg
  nothing builds, `[W1108]` a signed field the backend cannot check yet.
- **`App.withPublicRpc` and `App.withClientInput` are deprecated and do
  nothing** (`[W1105]`). They still compile. Remove the calls.
- **A Sky.Spa server refuses a signed value it did not send.** A model
  field that only server code writes (or that a client arm fills with a
  server value as is) is a signed value: the server tags each value it sends
  and checks the tag before a server arm reads the value. A forged value
  gets `400`, a value the server has since replaced gets `409`. A request
  carries only the tags of the values its route checks (the page's
  `sky-tag-routes` table). A refused unsent Msg or literal is logged as
  `spa.unsent` / `spa.literal` with the route. A page with no server render
  (a hand-written `Spa.app`) takes its page token from the shell the backend
  serves at `/`. Every open page loads again once after the
  upgrade (it has no page token). Several replicas need one shared
  `SKY_SPA_SESSION_SECRET`, also for an app with no sign-in, when the trust
  report lists a signed value. See `docs/migration/v0.33.md#spa-signed-values`.
- **Request bodies:** `App.api` and `Server` routes read at most 1 MiB (was
  32 MiB), `413` past it. Raise it with `App.withMaxBody` /
  `Server.withMaxBody`. Multipart is parsed only on a `Server.withMaxUpload`
  route.
- **A strict Content-Security-Policy on every response, in every mode.** An
  inline `<script>`, and a script, image, font, frame or `fetch` from another
  host, stop working. Move scripts into same-origin files and add hosts with
  `App.withCsp (Csp.policy |> Csp.allow… [ … ])`. `SKY_CSP=off` is ignored.
- **A cross-site `POST` / `PUT` / `PATCH` / `DELETE` with a cookie and no
  `Authorization` to `Server.api` / `App.api` gets `403`.** Mark an identity
  provider's callback with `Server.crossSitePost` / `App.crossSitePost`, or
  list the origin in `Middleware.withCors`.
- **Behind a proxy, name it.** `X-Forwarded-For` / `X-Real-Ip` count only from
  a proxy you name with `App.withTrustedProxies` / `App.withTrustedProxyHops`.
  `SKY_TRUSTED_PROXIES` / `SKY_TRUSTED_PROXY_HOPS` alone are refused (they
  may only narrow what the code names). `withTrustedProxies []` and
  `withTrustedProxyHops 0` open no trust, so they do not let the env in.
- **The Sky.Live session TTL and idle window are code, and the env may only
  shorten them.** `SKY_LIVE_TTL` and `SKY_LIVE_IDLE_EVICT` won over
  `Live.withTtl` / `withIdleEvict` and the defaults, so `SKY_LIVE_TTL=8760h`
  gave a one-year session and CSRF window. A longer value is now refused and
  logged; lengthen it in code (the `ttl` field of `App.withConfig (WebConfig …)`, `Live.withTtl`,
  `Live.withIdleEvict`, `[live] ttl`). `SKY_LIVE_IDLE_EVICT=0` / `off` no
  longer turns the idle eviction off. The session store, the CSRF cookie, the sign-in
  cookie and the Sky.Spa stores read ONE resolved TTL, and the Sky Console's
  sessions are never longer than it.
- **Outbound timeouts cannot be turned off by the env.**
  `SKY_HTTP_CLIENT_TIMEOUT` and `SKY_HTTP_STREAM_HEADER_TIMEOUT` refuse `0`,
  a negative value and a value that does not parse, and may only shorten the
  timeout (`Http.withTimeout`, else 30 s). Set a longer one per request with
  `Http.withTimeout`. `Http.Stream.open` now waits for the response headers
  as long as its request's `Http.withTimeout` (30 s from `defaultRequest`,
  `0` no bound), per request, so a cold local model can be given longer in
  code; the body is never timed by it.
- **The dev console and `/_sky/metrics` lock on a bind off loopback**,
  whatever `ENV` says. A Sky.Spa backend with no `ENV` off loopback refuses
  its development session key.
- **Env vars that weakened a default are code only or refused:**
  `SKY_CSP=off`, `SKY_CSRF=off` and `[security] csrf = false`,
  `SKY_LIVE_FRAME_ANCESTORS`, `SKY_LIVE_SESSION_TRANSPORT`,
  `SKY_CONSOLE_EMBED_ORIGIN`, `SKY_ALLOWED_HOSTS=*`, `SKY_HSTS=off`, a
  widening `SKY_TELEMETRY_URL` / `_CLIENT_IP` / `_QUERY_KEYS`. Limit variables
  (`SKY_MAX_BODY_BYTES`, `SKY_MAX_UPLOAD_BYTES`, `SKY_LIVE_MAX_BODY_BYTES`,
  `SKY_ADMISSION_*`, `SKY_RECURSION_LIMIT`, `SKY_AUTH_LOGIN_MAX_ATTEMPTS`,
  `SKY_LIVE_REVOCATION_CACHE_TTL`, `SKY_SPA_SESSION_LIFETIME`) may only lower. `SKY_PUBLIC_URL` must be one
  exact https origin. `SKY_HTTP_*_TIMEOUT` may only shorten a server timeout
  (a longer one is `App.withServerTimeouts`), and `0` no longer turns one off.
- **HSTS is on** for production responses over HTTPS (`max-age=31536000`).
- **Int arithmetic is checked.** A result outside the 64-bit range is the
  classified `NumericOverflow`, not a wrapped number. Use `Math.wrapAdd` and
  its siblings for a hash or a seed. `round` / `floor` / `ceil` / `trunc` of
  NaN, an infinity or an out-of-range Float fail the same way. `modBy` with a
  negative divisor has the divisor's sign.
- **A recursion that uses more stack than its budget is the classified
  `RecursionLimit`**, not a fatal stack overflow that ends the process. The
  budget is min(448 MiB, GOMEMLIMIT / 4), so on a host with a small memory
  limit a deep recursion ends earlier than before. This also holds for a
  recursion through a callback (`List.map render children`) and for `==`,
  `Json.encode` or a view render of a value built deep by a fold.
- **Strict runtime narrowing.** A record rebuilt at run time with a missing
  field, a null for a non-`Maybe` field or a value of the wrong type fails with
  a `CoerceFailure` naming the field (it was the zero value). A missing or null
  `Maybe` field is now `Nothing` (it was `Just` of the zero value).
- **Tokens and keys.** `Auth.verifyToken` accepts HS256 with `exp` only.
  `Jwt.decode` requires `exp` and a matching header `alg`. `Jwt.hs256` needs a
  32-byte secret, RSA keys 2048 bits. A signing key under 3072 bits logs a
  warning once. The runtime uses `golang-jwt/jwt/v5` v5.4.0.
- **Sign-in.** `Auth.login` gives one refusal for an unknown email, a wrong
  password and a disabled account, and limits failed sign-ins.
  `Auth.hashPasswordCost` below 10 is refused outside test mode.
- **A production app refuses test-only variables** (`SKY_TEST_*`,
  `SKY_EMAIL_DRY_RUN`, `SKY_LEAK_PROBE_TOKEN`, `SKY_SPA_FORGE_EFFECTS`) and
  exits 1 naming them.
- **Test mode serves on loopback only.** With `SKY_TEST_MODE` on, a server
  that would bind another address (`SKY_HOST=0.0.0.0`) refuses to start and
  names the fix. `sky test` and `sky fuzz` are not affected.
- **A number that does not fit its typed slot fails as `NumericOverflow`.**
  A runtime conversion at a typed boundary no longer truncates a Float with a
  fraction (`1.5` gave `1`) or wraps NaN, an Infinity or an out-of-range
  value. This covers a function call through the runtime (an argument
  passed to a function value, a record field copied between two record
  types). A `Codec.auto` or `Std.Db.Store` column that does not fit its
  field (300 into an 8-bit field, -1 into an unsigned one) is a decode
  `Err`, not a wrapped number. Exact conversions work as before.
- **`Middleware.withCors` origins count on their own route only.** An origin
  listed on one `Server.api` / `App.api` route no longer passes the cookie
  origin check on every other api route.
- **Per-IP rate limits count an IPv6 client by its /64**, the same as
  `Auth.login`, so a client cannot rotate addresses inside its /64 for a new
  bucket.
- **HTML sinks.** `on…` attributes and `srcdoc` are not written (preview
  app-made HTML in an iframe whose `src` is a same-origin route answering
  with `Content-Security-Policy: sandbox`; see below), an invalid
  attribute or tag name is dropped, and `</script` / `</style` inside such a
  body is escaped. The SVG animation attributes `values`, `to`, `from` and
  `by` are URL attributes, so `<animate attributeName="href"
  values="javascript:…">` is written as `about:blank`.
- **Sky.Spa.** In production an internal error reaches the client as
  `internal error (ref <id>)`. Over HTTPS the session cookie is
  `__Host-sky_spa`, so a visitor signs in again once.
- **Outbound HTTP refuses cloud metadata and link-local addresses, always.**
  There is no opt-out. A redirect to another origin drops credentials.
- **Caps.** Decompression stops at 64 MiB, a Sky.Live session sends at most
  300 events per second, the memory store keeps 100,000 sessions, and a client
  address holds 64 open streams.
- **Static mounts** serve no dotfile (except under `/.well-known/`), no file
  outside the directory and no directory listing. **Cookie names and values**
  that break the rules give a 500.
- **`sky verify` runs `sky audit`**, which needs the network, and fails on a
  known vulnerability or when it cannot check.
- **`Sky.Core.Random`** draws from `crypto/rand`, so values never repeat
  outside test mode.
- **A bundle with a symlink that leaves its directory** fails to unpack.
- **The desktop web inspector** is on only with `SKY_WEBVIEW_DEBUG=1` outside
  production.

### Security defaults

- **The security builder surface.** New `Std.App` builders, one setting
  each: `withMaxBody`, `withMaxUpload`, `withTrustedProxies`,
  `withTrustedProxyHops`, `withHsts`, `withCsp`, `withFrameAncestors`,
  `withConsoleEmbedOrigin`, `withSession`, `withRpcErrorDetail`,
  `withPublicEgress`, `withServerTimeouts`, `withEventRate`,
  `withMaxSessions` and `withRecursionLimit`. `Std.Live` has a twin of each
  for `Live.config`. Two new modules build the header values: `Std.Hsts`
  (`on`, `subdomains`, `off`) and `Std.Csp` (`policy`, the strict policy, then
  `allowImages`, `allowFrames`, `allowScripts`, `allowStyles`, `allowFonts`,
  `allowConnect`, `allowFormAction`, and `off`). `Sky.Http.Server` adds
  per-route `withMaxBody`, `withMaxUpload` and `crossSitePost`, the request
  helpers `uploads` (with the `Upload` record), `clientIp` and `headerValues`,
  `redirectLocal` (a 302 that stays on the site) and `clearLiveSession`, and
  `listenWith` with server-wide `Settings` (`settings`, `withDefaultMaxBody`,
  `withDefaultMaxUpload`, `withTrustedProxies`, `withTrustedProxyHops`,
  `withHsts`, `withCsp`, `withFrameAncestors`, `withConsoleEmbedOrigin`,
  `withPublicEgress`, `withServerTimeouts`).
  Configuration is code: each setting is a builder, and no setting has a
  `sky.toml` key.
- **Every value is checked at start.** A negative limit, an address that is
  not an IP or CIDR range, a CSP source that is not a source expression or an
  origin with a path stops the app with an `InvalidInput` error naming the
  builder (`runtime-go/rt/app_security_config.go`), so a typing mistake cannot
  weaken a setting in silence.
- **The client address comes from one rule.** With no setting the client is
  the peer, and `X-Forwarded-For` / `X-Real-Ip` are ignored. Name the proxies
  with `App.withTrustedProxies` / `App.withTrustedProxyHops` (`Live.` and
  `Server.` too). `SKY_TRUSTED_PROXIES` / `SKY_TRUSTED_PROXY_HOPS` may only
  narrow what the code opens. The code opens trust only with a non-empty list
  or a hop count above 0; when it opens none, both variables are refused and
  no peer is trusted (the env alone opens nothing). Otherwise an entry
  outside the code's list is refused, and `SKY_TRUSTED_PROXY_HOPS` must be a
  whole number from 1 to the code's hop count (it is refused when the code
  sets no hop count above 0, and `0` is refused because a hop count of 0
  means "skip every listed proxy, no limit"). An env list whose every entry
  is refused trusts nothing. Each
  refusal is logged and printed under `proxies` in the start-up report.
  A range wider than /8 (IPv4) or /16 (IPv6) is refused in code and env
  (`0.0.0.0/0`, `::/0`, `::ffff:0.0.0.0/96`, a split into halves such as
  `0.0.0.0/1` + `128.0.0.0/1`), and an IPv4-mapped range is read as its IPv4
  range. The client is the rightmost untrusted hop over every
  `X-Forwarded-For` line joined. `Server.clientIp` and `Server.headerValues`
  read it; repeated list headers reach `req.headers` joined with `, `. The rate
  limiters, telemetry, Std.Analytics, the console audit log and the Std.Ai
  device fallback (keyed on a verified Sky.Spa session, else the address) use
  it. `X-Forwarded-Proto` stays trusted from any peer, so cookies are
  unchanged behind a TLS proxy.
- **Rate limiters are bounded.** `Middleware.rateLimit`,
  `Middleware.withRateLimit`, `RateLimit.allow` and the device fallback keep
  at most 100 000 keys each (least recently used dropped, idle keys swept).
  Before, `withRateLimit` keyed on the leftmost `X-Forwarded-For` entry and the
  maps only grew. Behind a private proxy the app does not trust, the limits
  count all clients together and one warning names the setting.
- **The open console and metrics are for loopback only.** A listener bound
  off this machine locks the dev console and `/_sky/metrics` whatever `ENV`
  says (`SKY_ADMIN_TOKEN` bearer, or the console sign-in with the token in
  `.sky/console-token`). A Sky.Spa backend with no `ENV` on such a bind refuses
  its development session key.
- **HSTS in production.** `Strict-Transport-Security: max-age=31536000` on
  every production response over HTTPS. `App.withHsts` sets it, `Hsts.off`
  (code only) removes it, and `SKY_HSTS=subdomains` adds `includeSubDomains`.
- **A strict Content-Security-Policy by default, in every mode.** The runtime
  sends `default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; …;
  frame-ancestors 'self'` on every response that has none (before, only with
  `SKY_CSP=strict`). `App.withCsp` (`Std.Csp`) adds sources, and `Csp.off`
  (code only) sends none. `SKY_CSP=off` is logged and ignored.
  `examples/08-notes-app` runs under it: its Markdown script is the
  same-origin `static/notes.js`, and `Server.listenWith` allows the
  `cdn.jsdelivr.net` script host with `Csp.allowScripts`.
- **Who may frame the app is code only.** `App.withFrameAncestors` sets
  `frame-ancestors` and, for another origin, the `SameSite=None` cookies.
  `SKY_LIVE_FRAME_ANCESTORS` is logged and ignored.
- **Security headers on every route kind** (`security_headers.go`):
  `X-Content-Type-Options: nosniff`, `Referrer-Policy:
  strict-origin-when-cross-origin` and `X-Frame-Options: SAMEORIGIN`, filled in
  when the response writes its headers, so a header the app set is never
  overwritten (static files, runtime assets, `Server.api`, `Server.rpc` and the
  runtime's own refusals included). The loopback page of a `--target desktop`
  app sends them too, with the strict CSP.
- **Cross-site cookie requests to an API route are refused.** `Server.api` and
  `App.api` routes are exempt from the CSRF token, but a browser still attaches
  the visitor's cookies, so a page on another site could drive a route that
  reads a session cookie. A POST, PUT, PATCH or DELETE that carries a `Cookie`
  header and no `Authorization` header must now come from the app's origin
  (`Sec-Fetch-Site: same-origin`, or an `Origin` equal to `SKY_PUBLIC_URL` or
  the request's own origin), or from an origin a `Middleware.withCors` list
  names. Otherwise it gets 403 (`api_origin`) before the body is read. A
  request with neither `Origin` nor `Sec-Fetch-Site` (not a browser) passes.
  `Server.crossSitePost` and `App.crossSitePost` (on the Sky.Live targets and
  the Sky.Spa backend) mark a route that must take a cross-site POST, in code
  only. Before, an `App.api` route had no opt-out.
- **The public origin is one exact https origin.** `SKY_PUBLIC_URL` with a
  list, an `http://` origin, a path or a wildcard is refused (logged), and the
  start-up report prints it with the trusted proxies. `Server.rpc` reads it
  through `publicOrigin()`.
- **CSRF off is code only.** `SKY_CSRF=off` (and `[security] csrf = false`) is
  logged and ignored: use `Sky.Config.withCsrf False`. The code value now
  counts even when the env also says off (an operator `SKY_CSRF=off` hid it, so
  CSRF stayed on), and an operator `SKY_CSRF=on` still turns CSRF back on.
  `sky check` and `sky build` warn that `[security] csrf` is ignored, name
  `Sky.Config.withCsrf False`, and no longer seed it.
- **Session cookies.** The Sky.Spa session cookie is `__Host-sky_spa` over
  HTTPS. The plain `sky_spa` (and a pre-v0.27 Spa token in `sky_sid`) is
  refused there, so a visitor signs in again once. Over HTTPS the `__Host-`
  cookie alone decides a Sky.Live or Sky.Spa session. Over HTTP two cookies of
  one session name use the first, log `http.duplicate-cookie` once, and the
  cookie is set again (no lockout).
- **Cookie names and values are checked.** `Server.withCookie` / `addCookie`
  with a name that is not a token, or a value with a space, `"`, `,`, `;`, `\`
  or a control character, gives a 500 and logs `http.invalid-cookie`
  (InvalidInput). Before, `;` in a value added attributes of the caller's
  choosing.
- **Sign-out from an API route.** `Live.sessionCookieNames ()` and
  `Server.clearLiveSession` list and expire `sky_sid` and `__Host-sky_sid`, and
  `sky_sid_<name>` and `__Host-sky_sid_<name>` of each app named with
  `App.withName`. `Live.sessionCookieNames` is a function of `()`, read when
  called.
- **Static mounts** resolve the directory and each file (symlinks followed)
  and serve only a file inside it. They serve no dotfile except under
  `/.well-known/`, and list no directory (a directory serves only its
  `index.html`). The Sky.Live root-file shortcut (`/favicon.ico`) follows the
  same rules. `Middleware.withCors` answers carry `Vary: Origin`.
- **`Server.redirectLocal`** redirects to a path on this site only (anything
  else goes to `/`).
- **Session rotation closes the handler window to the old id.** A click made
  on a render sent before a sign-in rotated the Sky.Live session resolves
  only for a request that holds the new session cookie (another tab of the
  same browser). A request with the old cookie gets a desync, and the tab
  resyncs.
- **Request bodies have a limit per route kind.** `App.api` and `Server`
  routes take 1 MiB by default (`App.withMaxBody`, `Server.withMaxBody`,
  `Server.withDefaultMaxBody`), a Sky.Spa `/_rpc/<Msg>` 3,000,000 bytes (an
  upload Msg 25 MiB, `App.withMaxUpload`), and `/_sky/event` keeps 5 MiB
  (`Live.withMaxBodyBytes`). Before, every Server route and `App.api` read up
  to 32 MiB. A larger body gets `413` naming the route and the builder, before
  the body is read when the length is declared. `SKY_MAX_BODY_BYTES`,
  `SKY_MAX_UPLOAD_BYTES` and `SKY_LIVE_MAX_BODY_BYTES` may only lower a limit
  (the last could raise it before).
- **Uploads.** A multipart body is parsed only on a `Server.withMaxUpload`
  route. Anywhere else it is a plain body of at most 1 MiB. Files stream to
  `part-<n>` in a 0700 temporary directory (never the client's file name),
  under a 2 GiB quota for uploads in flight (503 past it), and are deleted when
  the handler's Task ends. `Server.uploads` lists them. Fields are bounded
  (1 MiB, 1,000 parts) and reach `Server.formValue`, and `req.body` is `""`.
- **Admission before the body.** The bytes of request bodies held in memory
  are bounded by a quarter of the Go memory limit (503 with `Retry-After`). A
  body must arrive at 8 KiB/s on average after a 10 s grace, else `408`.
  `SKY_ADMISSION_RPC_LIMIT` / `SKY_ADMISSION_API_LIMIT` may only lower the
  code's limit or add one: `0`, `off` and a higher value are logged and
  ignored. The runtime's own endpoints (`/_sky/rotate`, `/_sky/sse-ticket`,
  the console login, the observability ingest and the `Std.Ai.Device` fallback
  call) read through `readRuntimeBody` (`rt/body_limits.go`): 413 past the
  limit (`/_sky/rotate` answered 400), 408 below the minimum throughput, and
  64 KiB for the console login. Before, a body sent one byte at a time held a
  connection with no bound, and the console login took a 10 MB form.
- **Sky.Live event rate.** Each session may send 300 events per second with
  bursts of 600 (`App.withEventRate`), above what the client sends at most (a
  Canvas `pointermove` per animation frame, `onInput` every 150 ms). Over it:
  `429` with `Retry-After`, and the client drops the event.
- **Streams and sessions.** Sky.Live SSE, WebSockets and `text/event-stream`
  responses (Sky.Spa `/_sky/sub`) are capped at 10,000 open streams per kind
  and 64 per client address (global only behind an untrusted proxy): `503`
  with `Retry-After` before any session work. `App.withMaxSessions` is
  enforced, default 100,000 sessions in the memory store: sessions idle for
  60 s with no stream go first, then a new visitor gets `503`.
- **Server timeouts are code, and the env may only shorten them.**
  `App.withServerTimeouts { readHeader, read, write, idle }` (milliseconds,
  each 1000 or more; also `Live.` and `Server.withServerTimeouts`) sets the
  listener's timeouts. The defaults stay 10 s, 30 s, 30 s and 120 s. A longer
  timeout, for a handler that streams or waits on a slow upstream, is set
  there. `SKY_HTTP_READ_HEADER_TIMEOUT`, `_READ_`, `_WRITE_` and
  `_IDLE_TIMEOUT` may only shorten the code-or-default value: a longer value
  is refused and logged once (before, `SKY_HTTP_READ_HEADER_TIMEOUT=24h`
  turned the slow-header guard off in all but name). They also refuse `0`, a
  negative value and a value that does not parse, and raise a value under
  1 s to 1 s. `Server.listen` (and a `web:app` backend) uses all four. The
  Sky.Live listener (`web`, `tablet`, `desktop`, with its `App.api` routes)
  now uses the same `readHeader` and `idle` values, and the env shortens them
  there too. It has no read or write timeout, because its event stream stays
  open as long as the page.
- **The session transport is code only.** `SKY_LIVE_SESSION_TRANSPORT` is
  ignored and logged: use `App.withSessionTransport HeaderToken`.
- **Other env vars that weakened a default are code only or refused:**
  `SKY_CONSOLE_EMBED_ORIGIN` (use `App.withConsoleEmbedOrigin`),
  `SKY_ALLOWED_HOSTS=*`, `SKY_HSTS=off`, `SKY_TRUSTED_PROXIES` and
  `SKY_TRUSTED_PROXY_HOPS` when the code opens no trust (use
  `App.withTrustedProxies` / `withTrustedProxyHops`), a
  `SKY_HTTP_*_TIMEOUT` longer than the app's (use `App.withServerTimeouts`),
  a `SKY_LIVE_TTL` or `SKY_LIVE_IDLE_EVICT` longer than the app's (use
  `Live.withTtl` / `withIdleEvict`), and a `SKY_HTTP_CLIENT_TIMEOUT` or
  `SKY_HTTP_STREAM_HEADER_TIMEOUT` that is `0` or longer than the app's (use
  `Http.withTimeout`). `SKY_LIVE_REVOCATION_CACHE_TTL` may
  only lower the window (default 0, so a positive value is ignored).
  `SKY_WEBVIEW_DEBUG` opens the desktop web inspector only when `1` and not in
  production. `SKY_CONSOLE_HUB_TLS_INSECURE` is deleted (it never disabled TLS
  checks).
- **Shared secrets are at least 32 bytes in production.** A production
  process refuses to start, naming the variable (never its value), when one of
  `SKY_CONSOLE_TOKEN`, `SKY_ADMIN_TOKEN` (and its aliases `SKY_METRICS_TOKEN` / `SKY_CONSOLE_TOKEN_SECRET`), `SKY_CONSOLE_HUB_TOKEN`, `SKY_INGEST_TOKEN`, `SKY_CONSOLE_INTERNAL_TOKEN` and `SKY_AI_SERVE_TOKEN` is set to fewer than 32 bytes. The hub daemon
  (`sky console-serve`) refuses a short `SKY_CONSOLE_HUB_TOKEN` too, and the GPU
  tier refuses a short `Serve.withToken` value. Before, only the app-side hub
  exporter checked the length, so `ENV=production SKY_CONSOLE_TOKEN=a` started
  and `a` opened the console. The check runs at package start and again when
  each server starts serving (Sky.Live, `Server.listen`, the hub, the GPU
  tier), so a custom `[env]` prefix (`FENCE_ENV=production`) is covered, and
  every place that compares one of these secrets also refuses a short one in
  production (the request is denied and the variable named in the log), which
  covers a value set later by `Process.loadEnv`. Test seams (`SKY_TEST_MODE`,
  the fuzz forge counter, the email endpoint overrides) are checked at server
  start too and ignored in production where they are read. Outside production
  a short token still works. The development console token in
  `.sky/console-token` is 32 bytes or more.
- **Email endpoint overrides are refused in production.**
  `SKY_EMAIL_ENDPOINT_RESEND` / `_SENDGRID` / `_SES` (a test override that
  sends the provider call, API key included, to another host) stop a
  production start and are ignored in production.
- **The hub's payload cap is a flag.** `sky console-serve --max-payload BYTES`
  sets it (default 4 MiB). `SKY_CONSOLE_HUB_MAX_PAYLOAD` may only lower it; a
  larger value is refused and logged.
- **The desktop window's loopback server has timeouts.** It takes the
  Sky.Live listener's header and idle timeouts (10 s and 120 s, or
  `App.withServerTimeouts`); before, it had none.
- **Trusting a client's trace sampling is code only.**
  `Sky.Config.withTelemetryTrustRemoteSampling` lets an inbound
  `traceparent` decide sampling, for a deployment behind a trusted
  head-sampling gateway. `SKY_TRACE_HONOR_REMOTE_PARENT` is no longer read:
  it turned that protection off from the environment alone.
- **Telemetry widening has a builder, and the env narrows it.**
  `Sky.Config.withTelemetryUrl` (`UrlRedacted` / `UrlPath` / `UrlFull`) and
  `Sky.Config.withTelemetryClientIp` (`IpAnonymised` / `IpFull`) set what
  telemetry records of a URL and a client address. The code value is recorded
  even when the operator set the variable: `SKY_TELEMETRY_URL` / `_CLIENT_IP`
  may only narrow it, and `SKY_TELEMETRY_QUERY_KEYS` narrows the
  `withTelemetryQueryKeys` list to the keys both name (with no code list it is
  ignored). Before, an operator `SKY_TELEMETRY_QUERY_KEYS` made telemetry keep
  no keys at all.
- **Text logs escape control characters** (`\n`, `\r`, `\t`, `\xNN`, `\\`), so
  a value cannot write a forged log line. Token compares (`safeStringEqual`)
  and `Middleware.withBasicAuth` compare SHA-256 digests in constant time, so
  the length of a guess no longer leaks.
- **Production refuses test seams.** With `ENV` set to a production value, an
  app refuses to start when `SKY_TEST_MODE`, `SKY_TEST_CLOCK_MS`,
  `SKY_TEST_SEED`, `SKY_TEST_MOCKS_DIR`, `SKY_TEST_LOG_CAPTURE`,
  `SKY_EMAIL_DRY_RUN`, `SKY_LEAK_PROBE_TOKEN` or `SKY_SPA_FORGE_EFFECTS` is set,
  and names them.

### Language and checker

- **A credential held as a `String` warns (`[E2021]`).** `sky check` names a
  record field or a function parameter of type `String` or `Maybe String`
  whose name is a credential (`apiKey`, `password`, `token`), and says to make
  it a `Secret` (`docs/errors/E2021-credential-as-string.md`). A Sky.Spa
  entry (a direct `Spa.app`, or `--target web:app`) prints it too, once, at
  the app's own source: the split builds only generated legs, which the lint
  skips, so before this a client app never saw the warning. Sky's own
  examples and apps hold every password and token as a `Secret` and give no
  `[E2021]`.
- **The type error for a `String` where a `Secret` is needed names the
  credential case.** Its `Try:` line says that a password or a token is a
  `Secret` since v0.33.0 and shows `Secret.fromString form.password` in the
  server arm.
- **Exhaustiveness by usefulness.** A `case` must cover nested shapes
  (`[E3001]`). Exhaustiveness is now Maranget usefulness over the whole pattern
  matrix (`ty::usefulness`), not a check of the arm heads. The error shows a
  missing value (`missing: Ok Nothing`) and names its file, a `.skydeps`
  package's file included. A column's constructors come from the
  constructor's resolved union (`CtorRef::type_`), so two same-named unions in
  two modules stay two. Literals need a default branch. Binder patterns use
  the same algorithm. A match past the step budget fails closed with
  `[E3001]` and asks for a `_ ->` branch. No example, app, template or stdlib
  module needed a change. `docs/language/pattern-matching.md` and `syntax.md`
  state the rule.
- **The exhaustiveness check walks stored schemes in place.** It read each
  union member's arity with `get_scheme`, which rebuilds the whole stored
  type, once per `case` on the union. On a large Sky.Spa app (a 1,400-member
  `Msg` matched by many `case`s) the #350 memory gate
  (`spa_split_front_end_memory`) failed: frontend ratio 2.38 against a bound of
  2.3. Now the frontend count at N = 320 falls from 125,728 to 69,231 nodes
  (ratio 1.86). `ty/tests/usefulness_scheme_rebuild.rs` pins it.
- **A pattern head that names no constructor is `[E1001]`.** `LT -> …` or a
  misspelt `Wrapp x` resolved to nothing in silence, and only the
  exhaustiveness check refused it, as `[E3001]`. The resolver now says the name
  is undefined, at the name, in a `case` arm, a `let` destructure, a lambda or
  function parameter and a bind line, with the nearest constructor in scope
  (`did you mean Wrap`) or, for `LT` / `EQ` / `GT`, how Sky orders. Two new
  reject-corpus files pin it.
- **A checker step budget (`[E2017]`).** Each definition's check counts its
  steps (type variables, unify calls, instantiation and read-back nodes). Past
  the budget it is `[E2017]` "too complex to type-check", naming the binding,
  in about a second. A chain whose type doubles at each step
  (`p1 x = p0 (p0 x)`) ran without limit before and could use all the host's
  memory. The default, 250 000 steps and 64 more for each expression of the
  definition (so a 12 000-field record codec checks), is ten times the largest definition
  measured over the examples, `apps/*`, `sky-bundled/*` and the `sky init`
  templates (`examples/13-skyshop`, 24 178). `sky check | build | run
  --check-budget <steps>` changes it (no environment variable), and a Sky.Spa
  build passes it to its two child builds. `SKY_TIMINGS=1` prints the run's
  peak as `infer_peak_steps`. Closes `docs/KNOWN_LIMITATIONS.md` #5 and
  #228.
- **`==` / `/=` on a function or a secret is `[E2018]`.** A function has no
  equality, and an ordinary comparison of a `Secret`, `Sign.SecretKey` or
  `Kx.SecretKey` leaks through its timing how much of a guess is right. The
  message points at `Crypto.constantTimeEqual` and `Crypto.hmacSha256Verify`.
  The check runs after solving and looks inside tuples, records, type
  arguments and, for a secret, the constructors of a custom type. It follows
  equality through functions: a parameter that reaches `==` / `/=` in a
  function's body (directly or through another such call) is checked at every
  call, from any module, so `List.member secret keys` and a helper `same a b = a == b` called with a `Secret` are refused.
  Ordering a `Secret` (`compare`, `List.sort`, a `Dict` or `Set` key) was
  already refused, since an opaque type is not `comparable`.
- **Typed pub/sub topics.** `PubSub.topic name codec : Topic a`,
  `PubSub.topicFamily prefix codec`, `PubSub.topicOf key family`
  (`prefix:key`), `PubSub.topicName`, `Cmd.publishTo` / `Cmd.publishToNoEcho`,
  `PubSub.publishTo` / `PubSub.publishToNoEcho`, `PubSub.encodePayload` /
  `decodePayload` and `Sub.subscribeTo topic (Result Error a -> msg)`. The codec
  writes and reads the payload in Sky (JSON text), so the payload type is part
  of the topic's type. The runtime is unchanged. The Sky.Spa split classifies
  `Cmd.publishTo` / `publishToNoEcho` as publish commands, like `Cmd.publish`.
- **The string pub/sub API with a computed topic is `[E2019]`.** A topic must
  be a literal or a top-level `String` constant, as `[E2011]` needs to link
  publishers and subscribers. The message shows the typed form.
  `examples/27-multi-session-chat` (a topic family), `examples/63-app-chat` (a
  typed topic, Sky.Spa), `apps/relay` (a family) and the `spa-sub-auth`
  fixture are migrated.
- **`sky check` warns about SQL text built at run time** given to `Db.query`,
  `Db.exec` or `Db.unsafeFindWhere` (a literal, a top-level constant, a `let`
  name bound to one, or `++` of those is accepted), and about `Crypto.sha1` /
  `Crypto.md5` (deprecated: use `Crypto.sha256`, or `Crypto.legacySha1` /
  `legacyMd5` for a protocol that needs them). Both are warnings in function
  bodies, in zero-argument bindings and in `main` (which is lowered on its own
  path and missed them at first).
- **Int arithmetic is checked.** An `Int` is 64 bits. When the exact result of
  `+`, `-`, `*`, `^` or unary minus is outside -9223372036854775808 to
  9223372036854775807, the program fails with the classified
  `NumericOverflow` (a 500 for the request in a server, exit 1 in a CLI). It
  used to wrap silently: `9223372036854775807 + 1` was -9223372036854775808.
  The same holds for `minInt // -1`, `abs minInt`, `negate minInt`, a
  `List.range` whose length is past the Int range, and a Float with no Int
  (NaN, an infinity, or out of range) given to `round`, `floor`, `ceil` or
  `trunc` (these returned an arbitrary number). `String.toInt` of a number out
  of range stays `Nothing`, and `n // 0` stays 0. The compiler emits
  `rt.AddInt` / `SubInt` / `MulInt` / `NegInt` (typed, inlinable,
  `math/bits`) where it emitted Go's operator for two Ints, and the erased
  `rt.Add` / `Sub` / `Mul` / `Pow` / `Negate` / `IntDiv` check the Int branch
  the same way.
- **`Math.wrapAdd`, `wrapSub`, `wrapMul` and `wrapNegate`.** The same
  operations with two's-complement wrap-around, for code that wants it (a
  hash, a checksum, a seed). The stdlib's own seed arithmetic in
  `Std.Ai.Eval` and `Std.Ai.Dataset.Synthetic` uses them, so its results do
  not change.
- **`List.range lo maxInt` ends.** It counted with `i <= hi`, which is always
  true when `hi` is the largest Int, so it ran until the memory was gone.
- **`modBy` with a negative divisor has the divisor's sign**, as in Elm:
  `modBy -3 1` is -2 (it was 1) and `modBy -3 -1` is -1 (it was -4). A
  positive divisor is unchanged.
- **A too-deep recursion is the classified `RecursionLimit`, and the process
  lives.** Go has no tail calls, and past a goroutine's stack cap it stops the
  whole process with `fatal error: stack overflow`, which no handler sees: a
  server lost every request and every session. The guard now measures the
  stack in BYTES. `runtime-go/rt/stackhi` reads the goroutine's stack bound
  (assembly on amd64, arm64 and wasm, no cgo), and `rt.StackGuard` raises the
  classified `RecursionLimit` when the stack in use passes the budget: a 500
  for the request in a server, exit 1 with a structured log in a CLI. The
  budget is min(448 MiB, GOMEMLIMIT / 4): 7/8 of the 512 MiB stack cap the
  runtime now sets, or a quarter of the memory limit, so the stack cannot get
  a small host's process killed for memory. `App.withRecursionLimit n` (also
  `Live.withRecursionLimit`) raises it in code to n levels of 792 bytes, up to
  448 MiB. No variable raises it; `SKY_RECURSION_LIMIT` may only lower the
  depth limit.

  Where the guard runs: the compiler gives each recursive group a twin with a
  hidden depth argument whose `rt.RecGuard` measures the stack every 64
  levels, and puts `rt.StackGuard` at the entry of every function and closure
  that calls a function value or hands a function to the runtime or a Go
  package (`rust/crates/lower/src/lower/rec_depth.rs`). Every runtime
  function in a recursive group of its call graph or making an indirect call
  opens with one too, every value handed to a recursive Go standard-library
  walk (fmt, JSON, gob, xml, `reflect.DeepEqual`, templates) is first checked
  to nest at most 10,000 levels (2,000 on wasm), and no emitted or runtime frame passes 64 KiB
  (new gate `runtime-stack-guards`, `tools/stackguard-lint`; two runtime
  frames were over it and moved to the heap: the GIF palette histogram, 1.3
  MB, and the inotify read buffer). Every cycle of calls passes a guard, so
  a recursion through `List.map`, `Maybe.map`, a function parameter or a
  record of functions, a heavy frame, and `==`, `Json.encode` or a view render
  of a value a fold built deep are all bounded. A handler that recovers the
  panic may use 1/16 of the cap more while the panic unwinds (32 MiB of 512
  MiB, 8 MiB of 128 MiB), so the panic net can log and answer and still stays
  under the cap. To know whether a panic unwinds, the guard looks for it in the
  newest 4,096 frames, in one pass: a look over the whole stack in chunks was
  quadratic in the depth, and the refusal of a recursion of small frames took
  minutes (`TestARefusalOfManySmallFramesIsQuickAndHandlersKeepHeadroom`). A self-test at start checks the measurement; if it fails, the
  process says so on stderr and keeps the depth counters (512 MiB / (528 ×
  3/2) = 677,867 levels). Every GOARCH Go supports has the measurement:
  amd64 and 386 read the goroutine from thread-local storage, arm, arm64,
  riscv64, ppc64, s390x, loong64, mips and mips64 from the g register
  (`runtime-go/rt/stackhi/stackhi_*.s`). A 32-bit target has a 128 MiB cap
  (budget 112 MiB) like wasm. On wasm every Go call is also a call of the JS engine,
  whose own stack is far smaller (about 1 MiB in a browser) and ends a deep
  recursion with an unclassified `RangeError`: the guard unwinds the
  engine's stack (a goroutine yield) each time the Go stack grows by 2 KiB,
  so the byte budget bounds a Sky.Spa client's recursion too, and a value
  handed to a Go standard-library walk on wasm may nest at most 2,000 levels
  (the walks have no guard; the worst, `reflect.DeepEqual`, measured 6,237
  levels in a 984 KiB engine stack; `runtime-go/rt/stackhi/host_wasm.go`,
  `shallow_limit_wasm.go`). Because that yield may run another goroutine
  inside a Sky.Spa step, a `Std.Nav` command now waits in an explicit queue
  until the client's TEA loop is idle (`runtime-go/rt/spa_after_idle.go`),
  so `Nav.pushUrl "#sec"` still reaches `Sub.onFragment`
  (`scripts/nav-e2e.sh`). Every other way into the client loop (DOM events,
  timers, subscriptions, `Cmd.perform` and RPC answers, retries, page
  lifecycle events) now goes through the same queue, so no event runs inside
  a step at a yield, and a test fails when a new one bypasses it
  (`spa_serializer_gate_test.go`). On wasm the stack cap is 128 MiB (budget
  112 MiB), so a runaway recursion in a browser tab is refused before it
  grows memory far enough to end the tab. The release job `gate-recursion-cross-target`
  proves it on linux amd64 and arm64, darwin arm64, windows amd64 and
  js/wasm under Node, at an 8 MiB and at a browser's 984 KiB engine stack,
  and `gate-recursion-qemu` runs it under qemu-user on linux riscv64,
  ppc64le, s390x and loong64 (with the runtime's classified-RecursionLimit
  tests), and vets the stack-guard assembly of 386, arm, mips, mipsle,
  mips64, mips64le and ppc64. Sky does not build for a 32-bit target (see
  the breaking changes). Residual: FFI Go code
  that recurses on its own data (`docs/KNOWN_LIMITATIONS.md` #11). Cost (go test -bench, darwin/arm64,
  go1.27, five runs each, before / after): `rt.RecGuard` 0.57 / 0.75 ns, one
  `rt.StackGuard` 2.0 ns; a `List.map` / `List.filter` / `List.foldl`
  pipeline over 100,000 Ints 305 / 305 µs (the list kernels stay inlinable:
  the guard is in their caller); a 20,000-insert binary tree 9.35 / 9.25 ms; a
  user function that calls its function argument once per element of 100,000
  (`step f x = f (f x)` with `\y -> y + 1`) 165.6 µs unguarded, 629 µs with
  the guard (the guard call pushed `step` past Go's inlining budget, so the
  closure was no longer inlined either), and 165.9 µs with the leaf twin: a
  call whose function arguments are all leaves (they call no Sky function and
  no function value) goes to an unguarded copy `<F>__skyleaf`, because no
  recursion can pass through a leaf; any other call keeps the guard, so a
  recursion through a callback is still refused
  (`docs/perf/runs/c4-guard-cost-20261205`).
- **A top-level value whose computation panics is computed again on its next
  use.** The memo cell used `sync.Once`, which marks the value done even when
  its computation panics, so every later use returned the zero value (an empty
  string, a nil handle) for the life of the process. The cell is now a mutex
  and a done flag: a panic leaves it unset, reaches the caller, and the next
  use retries. The computation also runs outside the request that first uses
  the value: without its Sky.Live session, its `Task.timeout` deadline and its
  trace, so a request with no time left no longer fixes a failed value for the
  whole process.
- **An undefined name in a stdlib module stops the build at its `[E1001]`.**
  It printed an "internal compiler error … unresolved name reached lowering"
  line after the error as well.

### Runtime

- **Exact numeric narrowing.** The runtime narrowers convert one number type
  to another only when the value fits exactly. A Float with a fraction, NaN,
  an Infinity or a value out of range is the classified `NumericOverflow`
  (marker `rt.Numeric`), and an `Err` at an Ffi field or argument.
- **Regression tests for two earlier fixes.** The deprecation warning of
  `Crypto.aesKeyFromPassword` / `chachaKeyFromPassword` and the
  `System.isProduction` kernel each have a test that fails if the fix is
  removed.
- **Strict runtime narrowing.** Where a value does not fit its slot, the
  runtime narrowers (`rt.Coerce`, `ResultCoerce`, `MaybeCoerce` and the record,
  list, map and tuple rebuilds) fail with a classified `CoerceFailure` that
  names the field. They used to answer a wrong value: the Go zero for a missing
  field or a null, the payload of an `Ok` / `Just` for a slot that is not a
  container, an element left at zero or dropped from a map, the `%v` print
  form for a `String` slot, `Nothing` for a value that is not a `Maybe`. There
  is no switch to turn this off. The `As*` helpers (`AsString`, `AsInt`,
  `AsFloat`, `AsBool`, `AsRune`, `AsList`, `AsListT`, `AsMapAny`, the tuple and
  Dict readers) refuse an `Ok` / `Just` too (they took its payload since
  v0.29.2, for the `Ok` that `Ffi.callPure` added), and `isNumeric` no longer
  reads an `Ok` / `Just` as a number.
- **A missing or null key for a `Maybe` field is `Nothing`.** A record rebuilt
  from a map (a JSON object, a runtime map, a `Db.query` row) or from another
  struct left an absent `Maybe` field at the Go zero, which is `Just` of the
  zero value, so an absent optional field read as present. A present value is
  `Just` of it (it read as `Just 0`).
- **Field lookup is exact first.** A field read on a map (`rt.Field`) and a
  record rebuilt from a map try the exact Go name, then the exact Sky name,
  then a case-insensitive match only when exactly one key matches. Two or more
  case-insensitive matches and no exact one is refused.
- **`Ffi.callPure` returns its kernel's value as it is** (it wrapped every
  value in `Ok`), so a stdlib function like `Decimal.zero` no longer needs the
  `Ok` unwrap that hid wrong shapes.
- **Narrowing is counted.** `runtime-go/rt/coerce_metrics.go` counts every
  lenient or refused branch. A count-only report for surveys is read only in
  test mode (`SKY_TEST_MODE` with `SKY_COERCE_REPORT=<file>`). The branches
  that stay lenient, and why, are in
  `docs/rust-rewrite/14-runtime-narrowing-taxonomy.md` §9.9 (doc 14 §4.1, §4.2
  and §4.6 floor).
- **A variadic kernel passed as a value runs.** `Task.andThen Http.request`
  (and any first-class use of a Go kernel whose Go form ends in `...any`)
  ended the program with `rt.Coerce: expected a Task, got a function ... that
  is not a zero-argument thunk`: the runtime curried the kernel for one more
  argument than its Sky arity. The runtime now applies such a kernel at its
  fixed parameters (`skyFixedArity`, `rt.go`). Found by an application test
  that calls an AI service through `authorised req |> Task.map … |>
  Task.andThen Http.request`. Tests: `skycall_variadic_test.go` and a
  `TaskHelpersConformanceTest` case.
- **An attribute or tag name can no longer put script into a page.** Values
  were escaped, but names were written as they came, so
  `Html.attribute "x onmouseover" "…"`, a `BoolAttr` name or
  `Html.node "img src=x onerror=…"` wrote markup past the escaping, and the
  Sky.Spa client threw on the same name. One check (`validAttrName`,
  `validTagName` in `runtime-go/rt/html_names.go`) now runs where an attribute
  or a tag enters the view tree, where a tag is written, in
  `Html.attrToString` and in `App.withDocument`, so the server render, the
  update patches, the Sky.Spa wasm client and Sky.Webview all apply it. A bad
  attribute name is not written (warning `HtmlAttributeRejected`, once per
  name). An element with a bad tag is not rendered, with its children (error
  `InvalidHtmlTag`, once per tag). An event name that is not a valid name is
  dropped the same way.
- **`on…` attributes and `srcdoc` are refused.** An inline event handler
  (`onclick`, `OnError`, any case) and an inline iframe document are not
  written. Bind events with `Std.Html.Events` / `Ui.on…`. For an iframe that
  showed app-made HTML (an email preview), serve it from a same-origin route
  (`App.api "GET /preview" …`) that answers `Server.html doc |>
  Server.withHeader "Content-Security-Policy" "sandbox" |> Server.withHeader
  "X-Content-Type-Options" "nosniff"`, and use `Html.iframe [ Attr.src
  "/preview?id=42", Attr.attribute "sandbox" "" ] []`
  (`docs/migration/v0.33.md` has the full example).
  `examples/13-skyshop`'s sign-in buttons use a `data-skyshop-signin` marker
  instead of `onclick`.
- **URL checks ignore case, and an SVG document is refused where it runs.**
  `HREF="javascript:…"` passed the URL check, which compared the name as
  written. The name is now lower-cased first. `data:image/svg+xml` is written
  as `about:blank` in an `<object>`'s `data` and an `<embed>` / `<iframe>`
  `src` (an `<img>` may still show one).
- **A `<script>` or `<style>` body cannot end its element.** `</script` or
  `</style` in the body (from data, in a JSON-LD string, in `Html.styleNode`
  CSS) ended the element and the rest became markup. It is now written as
  `<\/script` / `<\/style`: the same value in JavaScript and JSON strings, an
  escaped `/` in CSS. A test pins that `__skyReviveScripts` admits no
  inline-only script and that the strict policy has no `'unsafe-inline'`,
  nonce or hash, so an inline script in a patch never runs under it.
- **One egress dialer for every outbound client.** Every `http.Client` and
  WebSocket dial in the runtime gets its connections from `skyDialer` and its
  redirect rule from `skyCheckRedirect` (`runtime-go/rt/http_egress.go`):
  `Sky.Core.Http`, `Http.Stream`, `WebSocket.connect`, the `Std.Email` HTTP
  providers, `Std.Ai` remote slots, artefact fetches and stores, and the
  telemetry exporters. The check runs on the resolved address at dial time
  (and again in the socket's Control hook), so DNS rebinding is caught. One
  connection pool per policy. Proxies (`HTTP(S)_PROXY`) are honoured as
  before: the dial check applies to the proxy, and the target is checked
  before it is handed to the proxy.
- **Cloud metadata and link-local addresses are refused** (169.254.0.0/16,
  fe80::/10, fd00:ec2::254, 100.100.100.200, also IPv4-mapped and NAT64),
  always, with no opt-out: no `Http` builder, no `HttpEgress` field and no
  environment variable opens them. `Std.Ai.Cloud.Google` and `Std.Ai.Store`
  reach the metadata server for their own credential lookups through a
  stdlib-only kernel (`Egress_requestMetadata`), which a program cannot bind:
  it has no `Http` name, and `Sky.Ffi` is stdlib-only (`[E1011]`). The
  pre-release `Http.allowMetadata` is gone: a use is `[E1001]` naming the
  migration entry (`rust/crates/project/tests/metadata_egress_not_reachable.rs`).
  The error is `PermissionDenied` with the domain failure `http` /
  `EgressRefused`.
- **`Http.publicOnly`** refuses loopback, RFC 1918, CGNAT, ULA and reserved
  addresses for one request. `App.withPublicEgress` (also `Live.` and
  `Server.withPublicEgress`) turns it on for every request of the app, and
  `SKY_HTTP_EGRESS=public` does the same from the environment (it can only
  turn the check on, never off what the builder set). `Http.allowPrivate`
  (code only) keeps private addresses open for one request under either. The managed local AI engine client is
  pinned to loopback. Operator targets (telemetry hub, OTLP collector, model
  store, serving engine) keep private addresses open. `HttpRequest` gains
  `egress : HttpEgress`, with `Http.defaultEgress`.
- **A cross-origin redirect drops credentials:** `Authorization`, `Cookie`,
  `Proxy-Authorization` and every header set by `Http.withBearer` or
  `Http.withApiKey`.
- **`Xml.parseWithSource` and `Xml.sourceOf`.** `parseWithSource` parses like
  `parse` and keeps the input. `sourceOf node` gives the exact bytes of that
  element, from the tokeniser's own offsets for the tokens the tree was built
  from, never from a search of the document. Check a signature (XML-DSig,
  SAML) over `sourceOf` the element you read: a comment or another element
  that holds a different copy cannot be checked in its place (signature
  wrapping). A document in another encoding than UTF-8 is refused with the
  code `charset`.
- **`Csv.encodeSafe`** writes a cell that starts with `=`, `+`, `-`, `@`, a
  tab or a carriage return with a `'` in front, so a spreadsheet shows it as
  text and never runs it (OWASP, CSV injection). The header is guarded too.
- **`Db.insertRowOnly allowedColumns db table fields`** inserts only the
  listed columns and drops every other key (case-sensitive), so request data
  cannot set `role`. **`Db.updateByIdOnly allowedColumns db table id fields`**
  is the same for an update, and fails with `InvalidInput` when no key is
  allowed.
- **Decompression is bounded.** `Compression.gunzip` and `zstdDecompress` stop
  at 64 MiB of output (zstd memory and window bounded too) with
  `InvalidInput`, domain `"compression"`, code `"TooLarge"`. New
  `Compression.gunzipWith { maxBytes }`.
- **Fixed: `Server.formValue` was always "" in a typed handler.** The typed
  `Request` record has no form field, so the parsed form was lost. It is now
  read from the url-encoded body or the upload set.
- **Fixed: the CSRF check consumed form bodies.** A form post with the
  `__sky_csrf` field (no JavaScript) reached its handler with an empty body and
  no fields, and a multipart one was always refused with 403. The CSRF read
  now puts a url-encoded body back, and starts the one multipart parse the
  handler goes on with (at most 64 KiB before the route is known).
- **Schema changes run once per database handle.** The Std.Auth revocation
  gate ran `CREATE TABLE` and `ALTER TABLE` on every session check (an
  exclusive table lock per request on PostgreSQL). A role without DDL rights
  reads the existing schema, logged once, and telemetry then stays in its
  in-memory ring. The auth tables are created once per `Db` handle too.
- **Every goroutine the runtime starts recovers a panic.** A panic at the top
  of a goroutine ends the whole process, whatever started it. 73 `go`
  statements in `rt`, `rt/hub`, `rt/jobs` and `rt/telemetry` (store cleanup
  and pruning loops, the analytics writer, pub/sub, stream and WebSocket
  subscribers, the process reaper and pumps, the file watcher, the AI engine
  supervisor, the Sky.Spa client's RPC, retry and navigation goroutines, the
  `Task.parallelN` dispatcher and more) started one with no recover. Each now
  opens with `defer recoverGoroutine("…")` (`rt/go_recovered.go`), which logs
  the panic classified under `sky.goroutine`. A signal handler's goroutine
  logs it and still exits (`recoverGoroutineExit`). Where a caller waits for an
  answer, the recover gives one: the AI engine spawn returns an error, the
  `Task.parallelN` dispatcher hands the panic to the caller like a branch
  panic, and the hub's serve loop reports it.
- **Fixed: `Live.lifecycle : msg -> msg` returned a runtime wrapper.** A typed
  slot in app code (a `Sub.every` toMsg, a Msg field) got a value of another
  type, and a lifecycle-marked function was no longer callable. It now returns
  its argument. The marker is the constructor name.
- **Fixed: `Auth.verifyPassword` returned a bare `Bool`** where its annotation
  says `Result Error Bool`. The call site's `ResultCoerceOk` wrapped it in
  `Ok`, so Sky code saw the right answer. The runtime now returns `Ok` itself.
- **A desktop app exits on SIGTERM.** SIGTERM, SIGINT or SIGHUP drained the
  Live server and left the window open on a dead page, so the process did not
  exit until a second signal or SIGKILL. The window now closes when its server
  stops. The page renders and runs under the strict CSP (Sky's own scripts are
  same-origin files, and the page has no inline script).
- **Server examples under the strict readers.** Examples 09, 12, 15, 17, 19,
  26, 52 and 62 built with this compiler answer `/` and `/_sky/healthz`, with
  no `CoerceFailure` in their logs.
- **An i18n digit option from a variable has a bound.**
  `{$n :number minimumIntegerDigits=$d}` with a large `$d` padded the number
  with that many zeros on every render, and a value past 32 bits wrapped
  (`maximumFractionDigits=4294967297` meant 1). A variable now gets the 0 to 20
  bound a literal already had, and a value outside it is ignored, like a
  malformed one.
- **A Char `Dict` key that is a number but not a code point** (for example
  `"4294967393"` from an FFI map) decoded as a wrapped Char (`'a'`). It is now
  malformed and decodes to the zero value, like other malformed keys.
- **Checked integer conversions.** Decoders, Store values, FFI `Dict` keys and
  route parameters convert a 64-bit integer with a range check (they refuse,
  never wrap, on a 32-bit Go target). Host memory figures saturate.
- **The live client and the desktop shell escape selectors.** They escaped `"`
  but not `\` when they built `[sky-id="…"]` and `[name="…"]` selectors, so a
  value ending in a backslash selected the wrong element or dropped the patch.
  Both now use `CSS.escape`, else escape both.
- **`Sky.Core.Random` uses `crypto/rand`** (unbiased ranges, and a failing
  source is an `Err`). `math/rand` is gone from `rt.go`. A gate allows it only
  in files that need predictable values (jitter, seeded fuzz, fixtures), each
  with its reason. Under `sky test`, `SKY_TEST_SEED` makes `int` / `float`
  repeatable.

### Sky.Spa

- **Signed values (docs/skyspa/auto-split.md §30).** The split gives each
  enforced signed field a source id and generates the tag code; the runtime
  (`runtime-go/rt/spa_trust.go`) mints a page token in the server-rendered
  page (or in the init RPC's answer), reissues it on every answer, keeps a
  version record per page in the app's session store (memory, sqlite,
  postgres, redis; read with the sign-out check in one round trip), and
  refuses a forged value (400), a stale one (409), a bad token (409, the
  page loads again). The wasm client keeps the token and tags in memory
  only. On a full load the client offers the signed values it stored, once
  (`POST /_rpc/__spaCarry`, with the token of the page that stored them), and
  the server carries a value to the new page only when it is the current
  value in the old page's version record (same session, token under 24
  hours): a basket a server arm filled survives a reload, as on Sky.Live,
  and an edited, replaced or other session's value takes the seed. An answer that
  signs the visitor in or out asks the page to load again
  (`X-Sky-Status: reseed`). The trust report ends with the enforced fields
  and why any other signed field is not enforced yet. `sky fuzz --forge`
  checks every tag mutation. About 18 µs of CPU per RPC with 5 signed values
  (33 µs with a 1,000-row witness and the at-most-once claim, memory store).
- **At most once across replicas.** An RPC whose answer changes a signed
  value claims its request id in the page's version record before the arm
  runs. A retry of that id, on any replica that shares the session store,
  gets the saved answer (`X-Sky-Rpc-Replayed: 1`) or, when the answer was not
  kept (over 4 KiB, or it sets a cookie), a reload of the page. The effect
  never runs twice. A retry while the first run is going gets 503 with
  `Retry-After`. An RPC that changes no signed value keeps the process replay
  cache only.
- **A pushed value is a signed value.** A topic push frame carries, in its
  `id:` line, the tags of what the client's arms store from the pushed Msg, so
  a field a push fills is enforced (it was `[W1108]`). A push tag is bound to
  the session, not to a page, and has no version check. A storer arm of an
  `update` in another module is tagged too when the entry module imports the
  Msg constructors its pattern names.
- **A tick Msg uses the server clock and is spaced.** A server Msg only a
  `Sub.every` / `Sub.everyWithTime` tick builds is refused (429,
  `Retry-After`) when one page sends it sooner than half the interval, and a
  tick time argument is the server's clock on the server, not the value the
  client sent. The trust report lists each tick Msg.
- **Bounds on every signed-value input.** More than 512 tags, a tags header
  over 24 KiB, a page token over 256 bytes, or a witness over 64 KiB (element
  over 32 KiB, path deeper than 40) is refused (400 or 413, `spa_cap`) with no
  values, and logged once a minute at most. A signed session keeps at most
  64 version records (the oldest are dropped). A process keeps at most
  100,000 records and 8,192 sign-out notes in memory.
- **Server-only data for each session: `Std.Session` (#374).** Every model
  field of a client app reaches the browser. Data that must stay on the server
  now goes into one typed record per session: `App.withSessionState
  (Session.state codec fresh)`, read with `Session.get` and changed with
  `Session.update` in server arms. The record lives in the session store
  (sqlite, postgres, redis or memory; one table `sky_session_state`, or a
  redis hash), keyed by the signed `sky_spa` cookie (an anonymous id is minted
  at the first write or page, sent `Cache-Control: private, no-store`), and on
  Sky.Live in the server-side session. No record exists before a server write.
  `update` is atomic: one backend's updates of a session take turns, and
  replicas decide with a versioned compare and swap (8 attempts, full-jitter
  wait). A record is at most 16 KiB of JSON unless `Session.withMaxBytes` says
  otherwise; `SKY_SESSION_STATE_MAX_BYTES` may only lower it. Errors are
  `StoreUnavailable` (fails closed), `TooLarge` (nothing written), `Contended`
  and `NoSession`, with fixed texts. Sign-out deletes the record and a copy of
  the old cookie cannot recreate it; a change of signed identity, a Sky.Live
  rotation and `Live.endSession` start fresh. An arm with no `Session` call
  does no extra I/O, and a backend without the builder is byte for byte
  unchanged. Production refuses an explicit `memory` store when the signing
  secret is shared. The trust report names the state and what each arm does
  with it, and warns about a model field only server arms write. Gates: a
  canary searched for on every wire path of a real backend (RPC and error
  answers, the page and seed, `/_sky/sub`, the cookie), replicas on sqlite,
  postgres and redis, 200 concurrent updates, the same trace on Sky.Live, and
  a Chromium and WebKit check of browser storage
  (`scripts/session-state-browser-e2e.sh`). See
  `docs/skyspa/session-state.md`.
- **A retried RPC with no session cookie is not answered from the cache.**
  The retry cache (`spa_rpc_dedupe.go`) keyed a request with no session
  cookie by its path and `rid` alone. For 10 minutes anyone who sent that
  `rid` got the first client's answer, with its `Set-Cookie`: a session the
  server had just minted for another client. Now a request is keyed by its
  session cookie, or, with no session cookie, by the page's RPC key (the
  `X-Sky-Rpc-Key` header, 128 random bits drawn once per page load and never
  in the URL). Both are values only the original client holds, so a guest's
  retried call still runs once and nobody else gets its answer. A cookieless
  request without a well-formed key is not cached.
  `TestSpaRpcDedupe_CookielessRequestNeverReplaysSetCookie` and
  `TestSpaRpcDedupe_CookielessRetryFromTheSamePageRunsOnce` are the
  regression tests.
- **The `web:app` backend gets the same security settings.** The build carries
  every security builder into the generated backend's boot
  (`App.applySecurity`), as it carries `withAdmission`. Each generated
  `/_rpc/<Msg>` route carries its body limit: the app's upload limit for a Msg
  a `Ui.onFile` / `Ui.onImage` fills (25 MiB when the app sets none),
  3,000,000 bytes for the others. `rust/crates/sky/tests/app_builders_reach_web_app.rs`
  builds an app with every builder for `web` and `web:app` and reads the
  settings each server installed.
- **A Sky.Spa server no longer sends an internal error's text to the client in
  production.** Every `Error` a split backend encodes into an RPC answer (a
  `Result Error a` in a Msg, an `Error` field), the text of a guard refusal,
  the first-paint model in the page HTML and every auto-derived record codec
  pass through the new `Error.redactForClient` (the model and the records
  through `Error.redactAllForClient`, which redacts an `Error` at any depth:
  a `lastError : Maybe Error` field that `init` set on the server, or an
  `Error` inside a record an RPC answers with, used to reach the page with
  its full text). In production an `Io`,
  `Network`, `Ffi`, `Decode`, `Timeout`, `Unavailable` or `Unexpected` error
  reaches the client as `internal error (ref <id>)`, and the server log gets
  one ERROR line with the same id and the full text. `NotFound`,
  `PermissionDenied`, `InvalidInput` and `Conflict` keep their message.
  `FfiPanic`, `TypeMismatch` and `JsonDecode` details lose their text. The
  kind, the domain failure (domain, code, retryable flag, retry delay) and an
  HTTP status are always kept. Development keeps the full text, and
  `App.withRpcErrorDetail` (code only) sends it from production. Before, a
  database or file error's message, a path or an address included, reached
  every client.
- **The session is found by declaration, never by field set.**
  `App.withSession "<field>"` names the model field that holds the session, of
  any type (`user : Maybe User`). A name the model does not have fails the
  build. Without it, a field whose declared type is `Session` /
  `Maybe Session` (the type the resolver binds) is the session, and the build
  prints a note. The split matched a record row back to an alias by its field
  names: with two aliases of the same fields (`Session` and
  `Profile = { name : String }`), a `profile` field could be signed as a second
  session, or the real `session` field missed, by the aliases' alphabetical
  order. When the model's declared type cannot be found and a field looks like
  a session, the build fails and asks for an annotation or `App.withSession`.
- **A server arm with no guard is a warning, not a build error.** Every
  server arm is a `POST /_rpc/<Msg>` route. The backend runs it only for a
  Msg the page can send, with values the server sent (§30 above), as Sky.Live
  runs an event. An arm that reaches a server effect in an app with no
  `App.withGuard` gets `[W1100]`, naming the Msg, what it reaches and how to
  check the session in the arm. The guarded set is every family the split
  runs on the server (`spa_partition`), less a short reviewed list that is
  safe for anyone: `Std.Log`, `Std.Trace`, the clock, random numbers, UUIDs,
  the request's deadline, the caller's own `Std.Session` state, and
  `Std.Xml` / `Std.Zip` / `Std.Office` work on the request's own data. The
  `sky fuzz --forge` effect counter counts the same set.
- **A model field a server arm reads is checked at run time.** A field a
  server arm writes, or a client arm fills with a server value, is a signed
  value: a forged one gets `400`, a stale one `409`. A field whose identity
  type is the session's and that only the client writes is `[W1102]`. A
  field whose origin the build cannot trace is `[W1101]`: the backend accepts
  it as sent, so check it in the arm as you would a form value.
- **The trust report shows input classes.** `sky-out/spa-trust.txt` ends
  with the class of every model field a server arm reads and of every Msg
  argument: Free (raw input, the URL, every literal of the type), Signed,
  Carried, Promoted or Unchecked, each with why, the arms a client
  computation turns into hold arms, and a size estimate.
  `sky-out/spa-trust.json` holds the same facts.
- **A declared session that no server arm writes is a warning.** The split
  signs the `App.withSession` field into the cookie only when a server arm
  writes it. A session written only in the browser is never trusted as the
  session, and the build warns (`[W1104]`) with the fix (write it in a server
  arm, after a sign-in checked on the server). Found by `sky fuzz --forge`.
- **`sky-out/spa-trust.txt`.** Every split writes the trust report: the guard
  and its reads, the session, each callable Msg with what it reaches, the
  client fields it reads, its Msg arguments and its answer, and every model
  field marked session, server-written or client only. Every model field
  reaches the browser. Data that must stay on the server goes in
  `Std.Session` (above).
- **`sky fuzz --target web:app --forge`.** Builds the app, runs its backend
  with a throwaway database and counts every database statement, `Std.Auth`
  operation, outbound HTTP call and file operation each request makes, and
  every run of an arm whose effects reach any family the trust gate guards
  (the split passes such an arm's Msg through a marker before `update`, so an
  arm that reaches `Secret`, `System`, `Crypto` or `Image`, which the backend's
  plumbing also calls on every request, is an effect the forge sees) (the
  runtime's forge counter, `SKY_SPA_FORGE_EFFECTS`, set by `sky fuzz` only and
  refused in production). It signs a victim in, plants a canary, then calls
  every `/_rpc/<Msg>` from a signed-out and a second signed-in session,
  honestly and with a forged read-set (the session and the server-written
  fields set to the victim's). It fails on an effect the honest call did not
  make, on any effect of a non-public route for a signed-out caller, and on
  the canary in another reply. Bounded by `--iters` rounds per route and
  `--forge-budget`.
- **Split classification.** The new `AuthK_` kernels (Argon2id, sign-in
  limits) are server only, like `Auth`. `Cmd.publishTo` / `publishToNoEcho`
  are publish commands and are no longer resolved through their bodies.
  `--check-budget` reaches both child builds of the split.
- **`examples/77-demo-expenses` builds for `web:app` again.** Three split
  defects stopped it, all fixed in the compiler. An enum (every constructor
  nullary) read by a server arm crosses the wire with a generated
  `Codec.enum` (it was refused with a hint to write one by hand). A wire field
  of a project record now finds the project's own `Codec` for it when the
  solver left the field nominal and expanded the codec's record alias (the
  split fell back to `Codec.auto`, which has no blank for a `Money` field). An
  app that publishes or subscribes (push mode) runs its client-result and
  server-chaining arms like any other app: the backend answered `{}` for a
  `{ result }` response (it did not build), and a chaining arm answered before
  its chain ran, so the continuation's write was lost with no error. The
  example builds with no trust builder.
- **Fixed: a follow-up Msg whose payload record holds an alias of `Int`, a
  `Dict` or a `Set` crosses to the client.** The split writes a default value
  for each field of a wire record's `Codec.auto` blank, and it had none for an
  alias (`type alias Count = Int`), a `Dict` or a `Set` ("no synthesisable
  default"). The
  record then had no wire codec: the follow-up ran on the server inside the
  RPC, or the backend dropped it when the split could not read the command.
  An alias now takes the default of the type it stands for (through every
  alias and module), and a `Dict`, a `Set` (`Set.empty`), a `Char`, a tuple,
  an anonymous record field, an alias of a record alias and a union with no
  nullary constructor have one too (docs/skyspa/auto-split.md §29.1). A field
  with no default (a function, an opaque type, an `Array`) is still refused
  with an error that names the field, its type and the `Codec` binding to
  write. A `Set` model field round-trips the first-paint embed, so a
  `web:app` build no longer warns about one.

### Auth and crypto

- **The credential kernels unwrap a `Secret`.** `Middleware.withBasicAuth`
  and `Std.Email` read a credential with `%v` before, which for a `Secret` is
  its redacted text: they now read the revealed bytes, and a test proves the
  redacted form is never accepted or sent
  (`runtime-go/rt/credential_secret_test.go`).
- **`==` on a secret is constant time at run time.** Every runtime equality
  (`==`, `/=`, `List.member`, `Sync.compareAndSwap`, and a `Secret`,
  `Sign.SecretKey` or `Kx.SecretKey` inside a record, tuple, list, `Maybe` or
  custom type) compares the bytes with `crypto/subtle.ConstantTimeCompare`,
  so a shape `[E2018]` cannot see (a generic wrapper passed to `List.map2`)
  still leaks only the length (`runtime-go/rt/eq_values.go`).
- **One strict token parser.** `Auth.verifyToken`, `Auth.verifyTokenWith`, the
  Sky.Spa session cookie, sliding auth and the Sky Console handshake accept
  HS256 only (HS384, HS512 and `none` are refused), require `exp`, check that
  `iat` is not in the future and allow 30 s of clock skew
  (`runtime-go/rt/jwt_strict.go`). Every refusal is one `PermissionDenied`
  text, and the reason goes to the server log. A gate keeps JWT parsing in
  that one file. New `Auth.verifyTokenWith { audience, issuer }`.
- **`Sky.Core.Jwt` is strict.** `Jwt.decode` checks that the header `alg` is
  the algorithm you pass, requires `exp`, and refuses an `exp` or `nbf` that is
  not an integer. New `Jwt.decodeWith { requireExpiry, audience, issuer,
  leeway }`. New `Jwt.eddsa` / `Jwt.eddsaVerify`: Ed25519 (`EdDSA`) tokens
  signed with a `Std.Crypto.Sign` key.
- **Key floors.** `Jwt.hs256` refuses a secret under 32 bytes, as
  `Auth.signToken` already did. RS256 signing and verifying refuse an RSA key
  under 2048 bits (GitHub App and service account keys are 2048 and still
  work; make new keys 3072 bits, or use `Jwt.eddsa`). The public exponent must
  be odd and at least 3.
- **Argon2id passwords.** `Auth.hashPassword`, `Auth.register` and every
  re-hash use Argon2id (RFC 9106: 19 MiB, 2 passes, 1 lane, PHC string).
  Verification still accepts bcrypt, and `Auth.login` replaces a bcrypt hash
  (or an Argon2id hash below the defaults) on the next successful sign-in.
  `Auth.hashPasswordWith (Auth.argon2id |> Auth.withMemoryKiB n …)` raises the
  parameters and refuses lower ones. At most 128 MiB of hashing memory is in
  use at once, and a burst of sign-ins waits. `Auth.hashPasswordCost` below 10
  is refused outside test mode.
- **Sign-in.** `Auth.login` gives one refusal ("invalid email or password")
  for an unknown email, a wrong password and a disabled account, runs a dummy
  password check for an unknown email and checks the disabled flag after the
  password check. Failed sign-ins are counted in the app's database
  (`sky_auth_attempts`, hashed keys). New `Auth.loginWith (Auth.loginOptions
  |> Auth.fromClient ip |> Auth.withAttemptLimit n window)` limits each
  (email, address) pair (default 5 per 15 minutes), each address (20 times
  that) and each email (10 times that), so the owner on another address still
  signs in. Plain `Auth.login` applies only the per-email ceiling. Over a
  limit the answer is `PermissionDenied` with the domain failure `auth` /
  `TooManyAttempts`. `SKY_AUTH_LOGIN_MAX_ATTEMPTS` may only lower the default,
  and follows `[env] prefix` like the other `SKY_*` settings
  (`MYAPP_AUTH_LOGIN_MAX_ATTEMPTS` with the prefix `MYAPP`).
- **Crypto names.** New `Crypto.legacySha1` / `Crypto.legacyMd5` (not for
  security). `Crypto.sha1` / `Crypto.md5` stay as deprecated aliases. New
  `Crypto.hmacSha256Verify` (constant time). `Crypto.aesKeyFromPassword` /
  `chachaKeyFromPassword` are deprecated for new data and warn once.
- **New module `Std.Crypto.Kx.Hybrid`: the X-Wing KEM**
  (draft-connolly-cfrg-xwing-kem-11): ML-KEM-768 and X25519, combined with
  SHA3-256. The shared secret stays secret while either part is unbroken, so a
  key agreed today stays safe against a future quantum computer ("harvest now,
  decrypt later"). `keypair ()`, `encapsulate publicKey` (a `Task`:
  `{ ciphertext, shared }`), `decapsulate secretKey ciphertext` (`Result Error
  Secret`), and key import and export. Public key 1216 bytes, ciphertext 1120
  bytes, secret key and shared secret 32 bytes. The shared secret is a
  `Secret` for `Kdf.derive` and `Crypto.xchachaSeal`. `Std.Crypto.Kx` (X25519)
  stays for small, short-lived exchanges.
- **X-Wing uses only standard primitives.** Go's `crypto/mlkem`, `crypto/ecdh`
  and `crypto/sha3`, composed as the draft says
  (`runtime-go/rt/crypto_xwing.go`). The draft's three vectors pass byte for
  byte (vendored in `runtime-go/rt/testdata/xwing` with their source and
  licence), and the public key of a seed equals Go's own `crypto/hpke`
  MLKEM768-X25519. A wrong length, an ML-KEM key that FIPS 203 refuses and a
  low-order X25519 part are `InvalidInput` errors in the domain `"crypto"`
  (codes `WrongLength`, `InvalidPublicKey`, `LowOrderPoint`). The draft does
  not check the low-order case. Sky refuses it, as `Std.Crypto.Kx` and Go's
  `crypto/hpke` do. A changed ciphertext is not an error: ML-KEM rejects it
  implicitly and `decapsulate` returns a different secret.
- **`Hybrid.SecretKey` redacts itself** in every print, log and JSON path, a
  session store refuses it, `==` on it is refused, and `Codec.auto` refuses
  both key types, as for `Kx`. It runs in the Sky.Spa client under
  `App.withClientCrypto` (the kernels are in the `Kx` family of the split and
  build for `js/wasm`). Without the opt-in, only public-key import and export
  run in the client.
- **Hybrid post-quantum Noise (#375).** `Noise.initiatorHybrid suite key
  serverPub prologue` and `Noise.responderHybrid suite key prologue` speak
  `Noise_IKhfs_25519+XWing_ChaChaPoly_SHA256` (or `_BLAKE2s`): the IK pattern
  with the `hfs` modifier of the Noise extension "KEM-based Hybrid Forward
  Secrecy for Noise" (Trevor Perrin, revision 1), and X-Wing as the KEM
  (`-> e, es, e1, s, ss` / `<- e, ee, ekem1, se`). The initiator's X-Wing
  public key and the responder's ciphertext travel encrypted, and the X-Wing
  secret is mixed into the session keys, so a recorded session stays secret
  while X25519 or ML-KEM-768 holds. A hybrid side and a classical side never
  complete a handshake. `Noise.hybridProtocolName` names it. It runs in the
  Sky.Spa client under `App.withClientCrypto` (a wasm initiator completes a
  hybrid handshake with a native responder in `noise_wasm_interop_test.go`).
  The classical mode is unchanged byte for byte (the cacophony vectors). No
  published hybrid vector set uses X-Wing, so Sky's own vectors pin the
  transcript (`runtime-go/rt/testdata/noise/`), and the tests cover tampering
  in every field, mismatched modes and suites, and the X-Wing refusals.
- **Gates.** TLS configurations keep `X25519MLKEM768` and TLS 1.2 or higher.
  Ed25519 refuses a non-canonical `S`. `Bytes` keeps invalid UTF-8 byte for
  byte.

### Tooling and CI

- **`sky audit` checks an app's Go for known vulnerabilities.** It builds the
  app and runs two scanners over each Go module the build generated
  (`sky-out/`, and a Sky.Spa app's backend and `js/wasm` frontend): pinned
  govulncheck v1.10.0 at symbol level, and pinned OSV-Scanner 2.7.1 over the
  module list. A vulnerability the app calls fails, a known vulnerability in
  any required module fails (the runtime's own dependencies and every
  `sky add` module), and an advisory against the standard library of the Go
  toolchain on PATH fails and names the Go release to install. Each finding
  names the fix (`sky add <module>@<version>` for your own dependency,
  `sky upgrade` for one the runtime brings in). The scanners are the release
  gate's pins (`scripts/ci/supply-chain.sh`; a unit test fails when the two
  differ): govulncheck is installed with `go install` after its module hash is
  checked, and osv-scanner is downloaded and refused unless its SHA-256 is the
  pinned one, once, into `~/.cache/sky/audit/`. Pins cover linux and macOS on
  x64 and arm64, and Windows.
- **The audit never passes without checking.** No network for the first fetch
  or for a vulnerability database, a module that does not load, or a host with
  no pinned scanner is "NOT CHECKED" and exit 1, naming what is missing.
  `--offline` checks nothing, reports every module as not checked and exits 1.
  `--no-build` audits the last build.
- **`--ignore <ID>=<YYYY-MM-DD>:<reason>` sets one finding aside until a
  date** (`sky audit`, and `sky verify` for its audit step; repeatable). The
  id, the date and the reason are all required, else exit 2. Any id of an OSV
  group matches the group. A Go toolchain line is set aside only when each of
  its advisories is. The ignore applies up to and including its UTC day, and
  the finding prints as `ignored until <date>: <reason>: <finding>` (and is
  listed under `ignored` in `sky-out/sky-audit.json`). Past the date the
  ignore no longer applies: the finding fails again, and the expired ignore is
  a failure that names it even when its finding is gone. It never sets aside
  "NOT CHECKED". No environment variable, no `sky.toml` key.
- **`sky verify` runs the audit as step 4**, after the build: a vulnerable app
  fails verify. `sky verify --offline` fails the step as not checked, and
  `sky verify --skip-audit` leaves it out and prints "audit NOT CHECKED
  (--skip-audit)". **`sky doctor` reports the last audit** from
  `sky-out/sky-audit.json` (written by every audit, with the hash of each
  `go.mod` it checked), read offline: an error for a failed audit with its
  lines, a warning when the current build has no audit. `sky init
  --production` names the audit in its next steps. Docs:
  `docs/tooling/audit.md`, `docs/tooling/cli.md`. Tests:
  `rust/crates/sky/tests/audit_flow.rs` and `audit::tests`. The falsifier
  fixture `tests/security-fixtures/vulnerable-app` pins
  github.com/golang-jwt/jwt/v4 v4.5.1 with `sky add` and calls its parser, and
  the audit fails naming GO-2025-3553 from both scanners and the `sky add` fix.
  The fixture is jwt/v4 because the runtime requires jwt/v5 v5.2.2, and Go's
  minimum version selection lifts a v5.2.1 pin to it.
- **Supply-chain gates in CI.** A new per-commit job `supply-chain` (part of
  `ci-green`) runs gitleaks over the new commits, govulncheck and gosec over
  the Go runtime, a ban on test-only Go modules in shipped code and an expiry
  check on every scanner exception. A dependency change adds cargo-deny,
  cargo-audit and OSV-Scanner. The release now waits on three more gates:
  `gate-supply-chain` (every scan over the whole tree and history, the bundle
  SBOMs, and a falsifier for each check), `gate-codeql` (Go, Rust, JavaScript
  including the runtime's embedded browser client, Actions; fails on HIGH or
  CRITICAL) and `gate-image` (the Docker image built from the release archive
  and scanned with Trivy). Every scanner is pinned by version and SHA-256. The
  tag preflight refuses a tag while secret scanning, push protection or
  Dependabot security updates is off. It reads them with the maintainer's own
  gh login, so no admin token is stored as a repository secret.
- **The CodeQL gate has one reasoned exception list.** `gate-codeql` judges
  its results with `scripts/ci/codeql-gate.py` against
  `.github/codeql/false-positives.toml` (rule, file, the flagged line and a
  reason per entry). An entry that matches nothing fails the gate. The console
  login page uses the standard library's HTML escaper, a Sky.Ai.Device
  fallback call forwards the server's own path constant, and the AI tier's
  JSON errors send `X-Content-Type-Options: nosniff`.
- **cargo-audit and gosec join the supply-chain gate.** cargo-audit 0.23.0
  reads `rust/Cargo.lock` with `--deny warnings` and takes its exceptions from
  `rust/deny.toml` (the list cargo-deny reads, with its expiry dates), so the
  Rust lockfile has one exception list. gosec 2.30.0 scans `runtime-go` with
  the checked-in `scripts/ci/gosec.json` and fails on any new finding. Every
  existing finding was triaged at its line: 179 lines carry `// #nosec
  G<id> -- <reason>` (file paths the runtime owns, the `Process.run` command,
  dialect placeholders in SQL, reviewed `unsafe`, the legacy hashes, seeded
  fixtures), and an annotation with no rule id or reason fails the gate. Two
  were real and are fixed: an OTLP timestamp past 2^63 ns wrapped to a
  negative time in the console hub (now clamped), and a damaged `cloud.json`
  of a `Std.Ai.Train` run read as a partial Vertex record (now no record).
  Both tools are pinned by version and SHA-256 and each has a falsifier in
  `scripts/ci/supply-chain-falsify.sh`. G104 (an unchecked error) is not run:
  it is a code-quality rule, not a security rule.
- **The OSV scan reads every tracked lockfile**, found with `git ls-files`, so
  a Go module under `examples/` is scanned from its first commit.
  `examples/11-fyne-stopwatch` moves to `golang.org/x/net` v0.63.0, `x/image`
  v0.48.0 and `x/text` v0.44.0.
- **SBOMs and attestations.** Each release publishes CycloneDX SBOMs of the
  compiler (`sbom-sky-compiler.cdx.json`) and the Go runtime
  (`sbom-sky-runtime.cdx.json`) and attests them against every archive. The
  Docker image gets a provenance and an SBOM attestation for its pushed
  digest, and its base image is pinned by digest (`golang:1.26.11-trixie`,
  with the Debian security updates applied). Verify with
  `gh attestation verify` (`docs/security/README.md`).
- **Dependency bumps.** Go runtime: `golang.org/x/net` v0.63.0, `x/image`
  v0.48.0, `x/crypto` v0.59.0, `klauspost/compress` v1.20.5 (and `x/sys`,
  `x/term`, `x/text`, `x/sync`), closing the HTTP/2, WebP and zstd advisories
  govulncheck found in code Sky calls. The runtime's `go.mod` is copied into
  every app, so the next build of an app with Go FFI dependencies may resolve
  these newer versions. Rust: `tokio` 1.54.1, `url` 2.5.9, `rustix` 1.1.6,
  `pin-project-lite` 0.2.19 (yanked). `tools/sky-ffi-inspect`: `x/tools`
  v0.52.0, `x/mod` v0.43.0. Every `tools/*` module now states Go 1.26.
- **salsa 0.28.5** (RUSTSEC-2026-0308, unsound: a use-after-free in interned
  values). The query engine's `DefKey` is now
  `#[salsa::interned(unsafe(no_lifetime), revisions = usize::MAX)]`, so salsa
  never reclaims a definition's slot. The reasons it is sound are in a SAFETY
  comment on the type. `salsa-macros` and `salsa-macro-rules` are pinned to
  0.28.5 too, because `salsa-macro-rules` 0.28.7 does not accept the macros
  0.28.5 emits. The scanner exception for the advisory is removed.
- **serde_yaml is gone** (deprecated: it runs on unsafe-libyaml, an
  unmaintained machine translation of libyaml's C, RUSTSEC-2024-0449).
  `sky doc --api openapi` writes YAML with serde-saphyr 2.2, a maintained
  pure-Rust reader and writer that forbids `unsafe` (as does its parser,
  granit-parser). The forks serde_yaml_ng and serde_norway were not taken:
  both keep the C port. The YAML can quote and fold long text differently, but
  it reads back as the same document, by serde-saphyr and by serde_yaml (a new
  round-trip test pins this). xtask's workflow tests read YAML with it too, as
  YAML 1.2 (`on` is a key, `yes` is text, a repeated key is an error). The
  scanner exception for the advisory is removed, and cargo-deny's licence list
  loses `BSL-1.0`, which no dependency uses now.
- **cargo-deny refuses wildcard dependencies.** Every workspace crate is now
  `publish = false` (one `[workspace.package]` setting), so cargo-deny's
  `allow-wildcard-paths` accepts the version-less path dependencies between
  them, and `wildcards = "deny"` refuses any other `*` requirement. A
  falsifier (`cargo-deny-wildcard` in `scripts/ci/supply-chain-falsify.sh`)
  proves the ban goes red on a crate that depends on `url = "*"`.
- **Dependabot** proposes updates for Go, Cargo, npm and both Docker base
  images, and a weekly workflow proposes a `nix flake update`.
- **Least-privilege CI tokens.** `rust-ci.yml` and the nightly sweep default to
  `contents: read`. A job that needs more states it.
- **Bundle unpacking stays in its directory.** The tar reader for the
  PostgreSQL, llama, trainer and Python toolchain bundles checked a symlink's
  target as text only. With `d/up -> ..`, the link `d/esc -> up/../..` read as
  inside but pointed two levels up, and a later member under `d/esc/` was
  written there. A link may now hold `..` only before its first name, its
  target is checked from the parent's real path, and every member's parent
  must resolve inside the directory before anything is created. The extractor
  replaces a symlink with a later file member instead of writing through it
  (the Linux CPython archives failed to unpack on macOS). The bundles are
  SHA-256 pinned, so this needed a tampered bundle with a matching digest. It
  is closed all the same.
- **The Unsloth training lock** moves to unsloth 2026.11.13 (torch 2.14.1,
  transformers 5.17.0, pillow 13.0.0, aiohttp 3.14.5, setuptools 84.2.1).
  `datasets` 4.8.5 and `fsspec` 2026.2.0 stay, because unsloth requires
  `datasets < 5.0.0`. Each has a dated, reasoned exception in
  `osv-scanner.toml`. A host installs the new toolchain beside the old one on
  its next `sky ai train --backend unsloth`. `scripts/ai/lock-toolchains.sh`
  now passes `--upgrade`, so a moved cut-off changes the lock.
- **Fuzz targets for every decoder of untrusted input**
  (`runtime-go/rt/fuzz_*_test.go`): JSON decode and the repeated-key check,
  base64 / hex / URL escapes, Uuid, ISO 8601 time, Decimal and Money amounts,
  CSV, the strict HS256 token parser, PEM keys, the HTML attribute sinks, XML
  (`parse`, `parseWith` in HTML mode, `parseWithSource`), ZIP, xlsx, docx,
  gunzip and zstd, images and GIF frames, fonts, the Sky.Live `/_sky/event`
  payload, the Sky.Spa wire (the stored model a client sends back, the scroll
  wire, the wire-hash header), cookies and the signed session cookie,
  url-encoded and multipart form bodies with the typed record decode,
  WebSocket frames after a real upgrade, and Noise and CPace messages. Each
  target fails on any panic, on a run past 10 s (a hang), and on a panic an
  `imageGuard` turned into an `Err`. Several also check a round trip or a
  refusal. `Std.Markdown` is Sky source, so `sky fuzz` drives it through
  `tests/fuzz/markdown`. Every commit runs each target's seeds
  (`go test ./rt/...`). The release runs each target for 60 s in three jobs
  (`gate-fuzz-1..3`, in `release: needs:`) through
  `scripts/ci/fuzz-targets.sh`, and the nightly for 10 min (`decoder-fuzz`).
  `gate-fuzz-3` also runs the Markdown `sky fuzz`. A found crash is uploaded
  and its input committed under `rt/testdata/fuzz/<Target>/` with the fix. The
  harness gate `fuzz-decoder-seeds` runs every target's seeds and is proven
  red by building in `rt/fuzz_canary_test.go` (build tag `skyfuzzcanary`, a
  decoder with a planted crash). No decoder of untrusted input crashed or hung
  in 30 s per target. Two target properties were wrong and were corrected
  (Go's base64 skips a newline, and the repeated-key scanner reads only text
  the parser accepted). The archive targets spent their whole budget
  minimising one input, so minimisation is bounded to 200 runs.
- **New gate `xtask kernel-shape`: every stdlib kernel returns what its Sky
  annotation says.** A kernel (`length : String -> Int` over
  `Ffi.kernel "String_length"`) is typed only by its annotation, which the
  checker cannot compare with the Go function, and the lowering narrows the
  kernel's result to the annotated type. The gate (a T1 harness gate) reads all
  994 annotated stdlib kernels. It compares the Go result of each typed twin
  the lowering may call (64 compared) with the annotation's Go type, and calls
  each pure first-order kernel (149, 298 cases) with generated arguments in a
  test added to `runtime-go/rt` by `go test -overlay`, forcing a Task only for
  the read-only effects, and checks the result with `rt.conformsTo`
  (`runtime-go/rt/shape_conform.go`). It calls `Live.lifecycle` too
  (364 assertions) and lists no exception. The 845 kernels it does not call
  are counted by reason in every report and in
  `docs/rust-rewrite/06-type-system.md`. Falsifier: `String.length` annotated
  `String -> String`, proven red.
- **Goroutine gate.** `rt/gate_goroutine_test.go` parses every non-test file
  under `runtime-go` (the js/wasm files included) and fails on a `go`
  statement whose goroutine does not open with a recovering defer (a recover
  counts only where Go honours it: called by the deferred function itself).
  Falsifier: a planted `go func() { … }()`, proven red.
- **Route attack matrix** (`rt/route_attack_matrix_test.go`). Every mux
  registration in `rt` is mapped to a route kind, and a registration the
  matrix does not list fails the test. Each kind's valid request and eleven
  attacks (cross-origin POST, `text/plain`, `Origin: null`, no cookie, a
  forged session, a tossed cookie over HTTPS, an oversize and a slow body, a
  spoofed `X-Forwarded-For`, an unconfigured TLS proxy on the same origin, the
  security headers) go to a `Server.listen` listener bound as 0.0.0.0 with
  `ENV` unset, a Sky.Live app and the desktop window's loopback server (its
  two rows run where the desktop window is built: cgo on macOS): 26 kinds,
  177 cells, each with the v0.33.0 default. Falsifiers: the origin check
  removed from `Server.api` / `App.api`, a planted unlisted route, and
  `consoleMustGate` forced to false, each proven red. The matrix found the
  slow-body and desktop-header defects listed above.
- **Production defaults boot e2e** (`scripts/prod-defaults-e2e.sh`, release
  job `gate-example-e2e`). A Sky.Live app and an HTTP API server bound to
  0.0.0.0 with `ENV` unset and nothing configured: `/_sky/healthz` answers
  200, the console and `/_sky/metrics` answer 401, and a cross-site POST with
  a cookie to a `Server.api` route answers 403. A Sky.Spa backend with no
  `SKY_SPA_SESSION_SECRET` refuses to start and names the variable.
  Falsifiers: `consoleMustGate` forced to false and `spaDevKeyRefusal`
  returning nil, each proven red. The runtime-safety gates of the release
  job `gate-t1-1` moved to a new job `gate-t1-4`: with `runtime-stack-guards`
  their summed budget had taken `gate-t1-1` past its job timeout. `gate-t1-1`
  now budgets 145 minutes (timeout 160) and `gate-t1-4` 130 (timeout 145).
  No gate was dropped, and `e2e_scripts_are_gated` is green again.
- **`xtask illtyped`.** For each program of the welltyped generator, one
  by-construction ill-typed mutation (a wrong literal in a monomorphic slot,
  wrong arity, a missing record field, a rigid variable that escapes, a wrong
  constructor argument, `==` on functions, `==` on `Secret`s). The program
  must be accepted and the mutant rejected with its code (E2001, E2007 or
  E2018), in process, through the reject corpus's criterion.
- **Gates `illtyped` (T1, 140 programs), `illtyped-deep` (T3, nightly and
  release, 1,400 programs) and `spa-forge`** (T1: the `spa-forge` fixture
  with a signed session and a guard, 61-app-kanban and 62-app-notes).
  Falsifiers: the checker unifying `Int` with `String` (both illtyped gates),
  and the fixture's guard letting a signed-out session through (`spa-forge`).
  By hand also: a backend that takes the session from the request leaks the
  canary.
- **`xtask oracle`, a partial reference oracle for the pure core.** A
  small-step evaluator (a CEK machine) over the resolved HIR states the value
  of `checkValue : String`, or the classified failure, of each program in its
  subset. The gate builds the same module with the compiler, runs the Go and
  compares: the same string, or the same failure (NumericOverflow,
  DivisionByZero). Stdlib functions written in Sky run from their own HIR. The
  kernels it models are written from the Go runtime's definitions (checked
  Int, total `//` and `%`, `modBy` with the divisor's sign, code-point
  strings, `String.toInt`), and bind lines over `Maybe` and `Result` follow
  the value. Programs come from the welltyped generator (`main` rendered by
  `checkValue`), the corpus's single-module behavioural cases (taken
  round-robin over the strata; the oracle must also agree with the corpus
  generator's constructed value) and 23 fixtures that pin the classified
  failures and the total operations. What is outside the subset (Float
  rendering, `Dict`, effects, FFI, the recursion limit, other kernels) is
  listed in `docs/tooling/oracle.md` and never compared. Gates: `oracle` (T1,
  release `gate-t1-2`: 293 programs, budget 900 s, 22 s on a developer workstation) and
  `oracle-deep` (T3, nightly `harness-t3` and release `gate-app`: 3,473
  programs, budget 2,400 s, 135 s on a developer workstation), one assertion per program.
  Falsifier: `oracle.flip-add` / `oracle-deep.flip-add` turn the first
  `rt.AddInt(` of fixture `add`'s emitted Go into `rt.SubInt(` and rebuild
  it, and the compiled program prints 38 where the oracle says 42. No
  divergence between the oracle and the compiled Go in 3,473 programs. The
  corpus generator's expected values agree with the oracle in every in-subset
  case. Building it found one oracle model error (a `let` destructure's
  binders are its pattern's variables), fixed before the first comparison.
- **More harness gates.** `xwing-vectors` runs the X-Wing vectors (its
  mutation swaps the combiner's inputs and turns it red).
  `strict-runtime-narrowing` runs the strict tests
  (`coerce_strict_gate_test.go`) and is falsified by restoring the old
  `continue` on a missing `Maybe` field.
- **Source gates.** `gate_client_ip_test.go` fails on a `RemoteAddr` read or a
  forwarded-header literal outside `client_ip.go` / `cookie_secure.go`, and a
  `PUBLIC_URL` read outside `host_guard.go`. `gate_egress_test.go` fails the
  build on `http.Client`, `http.Transport` or `net.Dialer` literals,
  `http.DefaultClient` or `http.DefaultTransport` outside `http_egress.go`,
  and on a `websocket.DialOptions` with no `HTTPClient` (planted fixtures prove
  it fails). `sky_env_reads_honour_the_prefix.rs` gains a `weakens` column for
  every env read, and a weakening read with no refusal fails the build.
  `SKY_SPA_FORGE_EFFECTS` is listed there as a test seam that production
  refuses.
- **`xtask emit-diff` rules.** `checked-int-ops` accepts exactly the
  helper-for-operator rewrite (and four line entries where `Std.Ai` seed
  arithmetic now calls the typed `rt.Math_wrapAddT`).
  `recursion-depth-guard` accepts exactly the wrapper and twin the
  recursion pass writes. `spa-rpc-route-limit` reads each generated
  `/_rpc/<Msg>` route back without `|> SpaServer_.withMaxBody` /
  `withMaxUpload` (Sky) or `rt.Server_withMaxBody(any(n), …)` (Go), instead of
  one entry per line; any other change on the line still fails.
  `spa-error-redact` reads the redaction back (`Codec.map …
  Error.redactForClient Codec.error` as `Codec.error`, the guard's
  `(redactForClient ge)` as `ge`), compares the Sky.Spa wire hash as one
  placeholder, and is the one rule that may add lines: the Go functions of
  `redactForClient`, its helpers and `Codec.map`, and the `SpaError_` import,
  each only where the base has none. On one changed line the rules compose.
  `bench-spa-24` and `bench-spa-160` pass with them.
- **Runtime narrowing.** Checked Int, the recursion guard, `sky audit`, the
  trust gates, the forge counter and the oracle add no runtime narrowing. The
  `coerce-floor` golden moved twice, each bisected by source and blessed with
  a header note, with no adapter or dispatch site: eleven rows moved with the
  rewritten `Sky.Core.Jwt` (which calls more kernels) and the `Crypto.sha1` /
  `md5` aliases. The examples that called `App.withPublicRpc` /
  `App.withClientInput` for a time reached `Std.App.withSecurity_` (+8
  `narrow` each, R6, doc 14 §4.5), and the golden came back down by the same
  8 in each when the calls were removed. An app that sends an `Error` over the Sky.Spa wire or has
  a guard now emits `redactForClient`, whose reads of the `Error` payload are
  the stdlib-ADT narrowing of doc 14 §4 (R6), as every `Sky.Core.Error` helper
  written in Sky (`toString`, `withMessage`), plus the two erased `Codec.map`
  arguments. The two kernels (`Error_clientDetail`, `Error_logForRef`) return
  `Bool` and `String`. The forge counter is one atomic load per span and a
  database driver wrapper used only when `SKY_SPA_FORGE_EFFECTS` is set.
- **Test fixes.** `TestSqliteTimeColumnsReadAsStableText` runs each time zone
  in a child process instead of writing `time.Local`, which raced with any
  goroutine that calls `time.Now`. `TestConsoleAnalyticsQueriesAreBounded`
  proves the bound from the query plan (a `ts` range SEARCH that stops at the
  LIMIT in the same select), not from wall time, which failed under load.
  `TestProcessNoGoroutineLeak` no longer counts the process-lifetime signal
  handler its own first spawn starts (it failed when run alone). The
  `00-standard-libs` Jwt cases use a 32-byte HS256 secret, and the CPace and
  crypto conformance suites check a `Result` holding a key by its tag instead
  of `==` on a `Maybe Secret` (`[E2018]`). `xtask bench-gen` writes the two
  new builder lines, and `bench_gen::tests::the_default_output_is_unchanged`
  holds the new digests, with a note. Two unused bindings (a compiler warning
  under the zero-warning policy) are removed.
- **Tests added in this release** (one per change): `int_overflow_test.go`,
  `lazycaf_session_test.go`, `tests/Core/IntOverflowTest.sky` (12 cases),
  `numeric_overflow_flow.rs`, `recursion_depth_guard_flow.rs`,
  `rec_depth_test.go`, `body_limits_test.go`, `conn_caps_test.go`,
  `live_session_cap_test.go`, `compression_limits_test.go`,
  `server_timeouts_test.go`, the DDL-once and one-connection transaction
  tests, `html_sink_test.go` (one attack table on the server render, the diff
  patch, `Html.attrToString` and `App.withDocument`, and through
  `rt/htmlsinkwasm`, js/wasm under Node.js, on the Sky.Spa client's DOM
  renderer), `security_p9_test.go` (its falsifier, the origin check removed
  from `route.Api`, turns `TestApiOriginGuard_*` red),
  `live_api_security_test.go`, `config_code_first_test.go`,
  `spa_error_redact_test.go`, `spa_session_defid_flow.rs`,
  `spa_error_redaction_flow.rs`, `spa_trust_flow.rs`, `spa_trust::tests`,
  `forge::tests`, `illtyped::tests`, `spa_forge_test.go`,
  `emit_diff::tests::the_route_limit_rule_*`, and the `lower` unit tests of the
  call-graph pass.
- **Docs.** `docs/security/README.md` (threat model, every default, the
  cryptography and supply-chain verification), `docs/tooling/audit.md`,
  `docs/tooling/oracle.md`, `docs/language/pattern-matching.md`, the
  `Task.parallelN` advice for a list a client controls,
  `docs/migration/v0.33.md`, and the security pages of `AGENTS.md`, the
  templates and `README.md`. `SECURITY.md` names the GitHub Security Advisory
  form and `hello+security@sky-lang.org`.


## v0.32.5 — build memory grows linearly with the program (2026-12-02)

### Fixed

- **`Codec.auto` reads a `Set` field back.** It wrote a `Set` as a JSON array
  but could not read it ("Codec.auto: cannot decode kind interface"), so a
  record with a `Set` field never read back, in `Codec.fromJson`, a
  `Std.Db.Store` row and the Sky.Spa wire. A Set is `any` in the generated
  Go, so the field's `sky:` tag now names the element (`rt.SkySet[int]` for a
  `Set Int`), also on a custom type's payload, and each element
  is written and read by it: an `Int`, `Float`, `String`, `Char`, a tuple or a
  `List` of them. A `Store.fromCodec` of such a record no longer reports a
  builder problem for the field.
- **A custom type's payload of an alias type reads back.** A constructor
  argument whose type is an alias (`type alias Count = Int`, `type Shape =
  Rect Count Item`) lowered to Go `any`, where `Rect Int Item` lowered to
  `int`. The payload types were not expanded through aliases, as a record's
  field types are. `Codec.auto` could not read the variant back ("cannot
  decode kind interface (in the variant Rect)"), and each read of the payload
  in a `case` paid a runtime narrowing. The payload now has the Go type of
  the alias body, through an alias of an alias, a parameterised alias and an
  alias of another module. A closed record alias stays its named struct.
- **Two equal Sets are equal.** `==` compared the trie a Set is held in, so
  `Set.fromList [ 3, 1, 2 ] == Set.insert 2 (Set.fromList [ 1, 3 ])` was
  `False`. It now compares the elements.
- **Build memory grows linearly with the size of the app (#350).** The type
  checker and the lowerer kept one copy of a large type (such as the `Model`
  record) for each signature, each use and each def that named it, so the
  memory of a build grew about as the square of the app. They now share one
  copy: declared signatures live in one hash-consed store, a ground type is one
  union-find slot per use, every def of a lowering shares one type table, the
  lowerer keeps Go types (not Sky types) per def, and the Sky.Spa split shares
  the `Model` field types between its wire records. The emitted Go is the
  same byte for byte as that of a base made from v0.32.4's compiler with this
  release's runtime and stdlib (`xtask emit-diff`), apart from the grouped
  hold-free list below. The runtime's reader of that list changed with it.
  Peak heap of the synthetic large Sky.Spa app of the
  memory gate at N = 320 fields and arms, v0.32.4 then v0.32.5 (growth ratio
  over N = 24 / 160 / 320 in brackets, 2.18 is linear):

  | Phase | v0.32.4 | v0.32.5 |
  |---|---|---|
  | parent check | 109.5 MB (3.03) | 55 MB (2.03) |
  | split | 38.9 MB (3.31) | 7 MB (2.23) |
  | backend leg front end | 223.3 MB (2.88) | 103 MB (2.11) |
  | frontend leg front end | 223.4 MB (3.17) | 89 MB (2.12) |

  The figures and their causes are in
  `docs/perf/runs/build-memory-20261129/README.md`.
- **The memory gate asserts linear growth in all four phases.**
  `spa_split_front_end_memory` now fails when the peak heap of the parent
  check, the split, the backend leg or the frontend leg grows faster than
  linear, on four shapes of the generated app (`xtask bench-gen` with
  `--distinct-types`, `--point-free` and `--tuple-results`). It also asserts
  linear growth of the type layer's work counters. CI and the release workflow
  run it.
- **A type alias too large to expand is an `[E2001]` error, not an
  out-of-memory build.** A chain of aliases where each uses the one before it
  more than once (`type alias T2 = ( T1, T1, T1 )`) grows at each step, and
  the checker built the whole expanded type before any check ran. A type that
  expands to more than 2^20 (1 048 576) nodes is now `[E2001]` "too large to
  check" at each place that names it. Make one step a custom type, or shorten
  the chain (`docs/errors/E2001-type-too-large.md`).
- **An alias more than 40 levels deep expands.** The expander stopped at a
  depth of 40 and left the rest unexpanded, which gave a false `record vs T`
  type mismatch. The depth limit is gone. Only the size is limited.
- **A very large type is freed without deep recursion.** The new shared type
  descriptors are freed with an explicit stack, so the record constructor of a
  12 000-field codec (about 12 000 curried arguments) does not overflow a
  2 MiB thread, as the language server's `deep_expression` tests check.
- **The Sky.Spa hold-free list is grouped.** The split wrote one
  `Spa.withHoldFree` string per `(hold, input)` pair (11 626 strings at
  N = 320 in the gate's app). It now writes one `"<Hold> … | <Input> …"` entry
  per group of holds that allow the same inputs (9 entries there), and the
  client allows every listed input during every listed hold: the same table.
  The runtime's reader of the list (`runtime-go/rt/spa_rpcqueue.go`) reads
  both forms. This changes generated code only. No change to your code is
  necessary.
- **A very deep or very wide type is checked without a quadratic walk.** A
  ground type is one union-find slot per use (above), and finding one of its
  nodes walked down from the root one level at a time, and found its frozen
  range by a search over every range of the run. A 12 000-field record codec
  (a constructor type 12 000 arrows deep) took minutes to check. A deep node
  now jumps along its heaviest path, a range is found from a per-block index,
  and a record's occurs bound is read from the record, not from each of its
  fields, when a variable or a field accessor is bound to it. That codec
  checks in 0.9 s in a debug build (1.05 s in v0.32.4, 10.1 s before this
  fix), and the four `deep_expression` cases take 1.82 s (1.88 s in
  v0.32.4).
- **The process-tree memory gate builds the legs in order.** The grouped
  hold-free list made the frontend leg's generated source of the gate's
  1400-field app three times smaller, so on a machine with 16 GB the build
  now runs the two legs beside each other (183 s, not 547 s, on the release
  runner), and the tree then holds both legs' Go `main` compiles at once
  (3.9 GB there). A machine with less memory still builds them in order.
  `spa_build_tree_peak` now builds with `SKY_BUILD_SERIAL=1`, checks that the
  legs ran in order, and bounds the peak at 2940 MB (2556 MB measured, the
  wasm `main` compile, plus 15%). v0.32.4's serial peak was 2876 MB, with
  each leg `sky` at 2.2 to 2.7 GB. They are now under 0.6 GB. The gate then
  builds the app again with the default leg plan and checks that the tree
  peak stays within the plan's own estimate of both legs and within 4490 MB
  (the runner's 3904 MB parallel peak plus 15%), so a parallel build cannot
  use more memory than the plan counted on.

### Security

- **Runtime Go dependencies are on patched versions.** Every Sky app links
  the runtime's Go modules, and the versions in v0.32.4 had published
  advisories: `golang.org/x/crypto` 0.49.0 (seven critical), `golang.org/x/net`
  0.52.0, `golang.org/x/image` 0.23.0, `google.golang.org/grpc` 1.80.0,
  `github.com/golang-jwt/jwt/v5` 5.2.1, `github.com/klauspost/compress`
  1.17.11, `github.com/jackc/pgx/v5` 5.9.1 and the OpenTelemetry OTLP trace
  exporters and SDK 1.43.0 (the SDK let an attribute value pass its length
  limit). The runtime now uses x/crypto 0.57.0, x/net 0.59.0, x/image
  0.41.0, grpc 1.83.2, jwt 5.2.2, compress 1.18.7, pgx 5.9.2 and
  OpenTelemetry 1.47.0. OpenTelemetry 1.47 needs Go 1.26, so Sky now needs
  Go 1.26 or later (see Migration). Rebuild an app with this release to take
  the fixes.

### Migration

- **Sky now needs Go 1.26 or later.** The runtime's `go.mod`, and so every
  generated app's `go.mod`, says `go 1.26.0` (it said `go 1.25.0`), and `sky
  doctor` reports a Go older than 1.26 as an error. Go 1.25 no longer gets
  security fixes. Install Go 1.26 or later from https://go.dev/dl/, and
  move a Dockerfile or CI image that builds a Sky app to it (for example
  `golang:1.26`, or `go-version: '1.26'` in `actions/setup-go`). With
  `GOTOOLCHAIN=local` an older Go refuses to build the app; with the default
  `GOTOOLCHAIN=auto` it downloads Go 1.26 first. No Sky source changes.

## v0.32.4 — less build time and memory for a large Sky.Spa app (2026-11-29)

### Fixed

- **A memory gate for a large Sky.Spa build (#350).** Two new tests measure the
  build of a synthetic large Sky.Spa app (`xtask bench-gen --spa`: a Model of
  N fields, N `update` arms, nested aliased records, a returned scroll and
  whole-model server arms that fold the model with `List.foldl`).
  `spa_split_front_end_memory` runs the parent check, the split and both legs'
  front ends in one process and records the peak heap of each phase at three
  sizes against a checked-in baseline. It also records how the type layer's
  work grows (a new `uf_slots` counter counts the union-find slots), so each
  later fix can assert the growth it makes linear.
  `spa_build_tree_peak` builds the app with 1400 fields for `--target web:app`
  and bounds the resident memory of the whole process tree (`sky`, both legs
  and every Go tool) at 3.3 GB, the measured peak plus 15%, so a rise of 20%
  fails. The synthetic app is heavier per field than before (a field four
  aliased records deep, audit arms that read the whole model, 16 modules), so
  its leg `sky` processes now take 2.2 to 2.7 GB, nearer the 3.5 GB of the
  production app. The release workflow runs it alone in the new
  `gate-build-memory` job.
- **A Sky.Spa build no longer lowers the whole app before it splits it
  (#350).** `sky build` of a `Spa.app` entry, and `sky build --target web:app`
  (or another client target) of a `Std.App` entry, checked the app with the
  whole front half, Go emit included, and then threw that Go away: each leg
  lowers the project it builds. The build now stops at the checked program
  before the split. On the large production app of #350 that lowering raised
  the parent's peak memory from 1.5 GB to 3.2 GB. An error that only the lowering
  finds (for example a call into a Go package with no generated FFI surface)
  is still reported once, at your own source line, with the same text, by
  `sky check` and `sky build` alike: when a leg or the split fails, the build
  checks the whole app again and reports its error first.
- **`sky check` of a Sky.Spa app checks what `sky build` builds (#356).**
  `sky check` of a `Spa.app` entry, or of a `Std.App` entry with a client
  target (`web:app`, `mobile:ios`, …), lowered and `go build`-ed the app
  unsplit, which the build no longer does. An error found only there failed
  the check and passed the build, and an error in a leg failed the build and
  passed the check. Now `sky check` runs the steps the build runs: the checked
  front half, the split (in a private directory, or `.skyapp/check-<target>/`
  for a `Std.App` entry), then `sky check` in each leg, with no packaging. It
  gives the same verdict and the same error lines as `sky build`. It prints
  the split's warnings and one `No errors found.`, not the split report.
- **A trial unification no longer copies the whole type store (#350).** The
  type checker takes a snapshot of its store before a step it may undo. The
  snapshot now shares the store in chunks and copies only a chunk that is
  written after it. On the synthetic large Sky.Spa app the slots copied fall
  by two thirds (241k to 81k in the backend leg). Two new counters,
  `uf_clones` and `uf_copied`, show it in `SKY_TIMINGS=1`.
- **A ground type is held once, not node by node (#350).** When the checker
  uses a type with no type variable in it (a record of 300 fields, a
  `List ( Int, String )`), it keeps the whole type as one shared descriptor
  and gives a node its own storage only when it reads or changes that node.
  Before, only a record constructor's type was held this way. Types, errors
  and the generated Go are the same as before: a test runs every corpus both
  ways and compares them, and a random test compares the two forms under
  unification, snapshots and rollback. The counter `uf_frozen` shows how many
  nodes are held this way (about 90% in the synthetic app's backend leg).
- **A Sky.Live page that is leaving keeps the navigation you started.** When
  a `sky-nav` link or a `Nav.pushUrl` / `Nav.replaceUrl` page fetch failed,
  the client loaded that URL as a full page. Safari cancels a fetch in flight
  when a page starts to unload, so a person who followed a plain link, typed
  an address or sent a form while a server navigation was in flight was taken
  to the server's URL instead. Now the client does not load the page while
  the page is leaving. If the page stays (a download, a 204 answer), it loads
  it when the leaving window ends, as before. A page load the client starts
  itself (the fallback of a failed `sky-nav` fetch, which may be a download)
  does not count as leaving, so the next failed navigation still falls back
  at once.
- **A Sky.Live session with a `Sub.every` now expires.** Each tick saved the
  session through the store, and the save slid the session's TTL, so a
  session with a ticker never expired. Every closed tab kept its Model, its
  ticker and its SSE relay goroutine for the life of the process, and the
  tickers of the closed tabs kept the CPU busy (the new leak gate measured
  two goroutines per closed session and 10% of a core while idle, after 60
  sessions). Now only a request from the client, and the heartbeat of an
  open SSE stream, slide the TTL. A model change the server makes on its own
  (a tick, a topic or source message, a `Cmd.perform` result) is saved
  without it, on every session store. On Redis such a save keeps what is
  left of the key's TTL.
- **An open Sky.Live tab keeps its session under a short TTL.** The SSE
  heartbeat, which slides the TTL of an open tab, ran every 15 s whatever the
  TTL. Under a TTL shorter than that (`SKY_LIVE_TTL=10s`), the reap expired a
  tab that was open and connected between two heartbeats, once a `Sub.every`
  tick no longer slid the TTL. The heartbeat now runs every third of the TTL
  when that is shorter than 15 s (never more often than every 100 ms).
- **An expired Sky.Live session is reaped within about one TTL.** The
  session reap ran every 60 seconds whatever the TTL, so a session with a
  short TTL stayed in memory for up to a minute after it expired. The reap
  now runs every half TTL when the TTL is under two minutes, and never more
  often than once a second.

### Added

- **A memory and CPU leak gate in CI** (`xtask leak-gate`,
  `docs/tooling/leak-gate.md`). Six small built Sky apps under `tests/leak/`
  (Sky.Live with a ticker, a Sky.Spa backend, an HTTP API, WebSocket plus
  SSE, a Task worker, and Std.Cache with pub/sub fan-out) go through many
  session cycles with traffic and reconnects. After load stops and a forced
  GC, goroutines and open files must return to the baseline, the live heap
  must stop growing, and idle CPU must stay under 2% of one core (CPU time
  and open files are read from the OS). A short form runs on every commit (a
  need of `ci-green`), a longer form in the release suite (`gate-leak`) and
  a long soak in the nightly. The gate reads the goroutines and the heap
  from a test-only probe, `/_sky/leak-probe`: it is mounted only when
  `SKY_LEAK_PROBE_TOKEN` holds a token of at least 32 bytes, never in
  production, and it needs that token as a bearer token.

## v0.32.3 — less build memory for a large Sky.Spa app, and Sky.Live direct-send accepts only declared constructors (2026-11-29)

### ⚠ Breaking changes

- **Security: Sky.Live direct-send accepts only the constructors the app
  declares.** A POST to `/_sky/event` with a `Msg` name and no handler id
  (the page's own JavaScript calling `window.__sky_send("Name", args)`) is a
  direct-send: the server builds the `Msg` from the name and the JSON
  arguments the browser sends. It accepted any constructor of the app's `Msg`
  type. So a browser could send a `Msg` that the app only makes on the server
  (the result of a `Task`, such as `Saved (Ok record)`), or an action whose
  payload the app trusts because its own view rendered it. A downstream
  production app found that a signed-out session could send an action `Msg`
  with a forged record. Now direct-send accepts only the constructors named
  with the new `App.withDirectSend [ "AuthChanged", "MapClicked" ]`
  (`Live.withDirectSendAllowed` on `Std.Live`). With no declaration it accepts
  none. Any other constructor gets HTTP 403 before the guard and `update` run,
  and the server log names the constructor once (never the arguments). An
  unknown name keeps its `400`. The unload beacon's batch takes the same list.
  Events the view binds (they carry a handler id), the runtime's `__sky*`
  events and the `Sub.onFragment` / `Sub.onBreakpoint` / `Sub.viewport`
  subscriptions are not affected. The app warns at start about a declared
  name that is not a constructor. A `web:app` (Sky.Spa) build has no
  direct-send path: it lists `withDirectSend` as not carried and builds.

### Migration

- An app whose script calls `__sky_send` with no handler id adds the
  constructors it sends:

  ```elm
  appDef
      |> App.withDirectSend [ "FirebaseAuth" ]
  ```

  The browser console and the server log name the constructor and this fix.
  `examples/13-skyshop` now declares its Firebase sign-in `Msg` this way.
  Still check in `update` that the session may do what the `Msg` asks. See
  `docs/migration/direct-send.md` and `docs/skylive/architecture.md`
  ("Direct-send from JavaScript").

### Fixed

- **The type check no longer copies the whole declaration world.** The check
  world is built on the declaration world and shares its declarations. A
  later pass wrote the routed page carriers into the shared part, and that
  write copied all of it (about 1 GB on a large app, kept until the build's
  peak). The carriers now live beside the check world's own data, and only
  the declaration passes can write the shared part (#350, cause 2).
- **No `sky` process that ran the front end stays alive while `go build`
  runs.** Each leg of a split build ran its front end and then waited
  through its `go build`. The parent `sky build` waited through both legs.
  Their freed memory stayed with each process (2.2 GB for each leg and 1.5
  to 1.8 GB for the parent on a large app). Now `sky build`, `sky check` and
  `sky spa-split --build` replace their process (`execve`) with a fresh
  `sky` once the front end is done: a leg's new image runs the `go build`,
  and the parent's new image (`sky __spa-legs`) builds the legs. The pid,
  the output, the wasm-name handoff on stdin and the exit status do not
  change. On Windows, under `--format json`, and in `sky run`, `sky watch`
  and `sky package` the build stays in one process, as before (#350, cause
  4).
- **The Rust workspace builds with no compiler warnings.** About 30
  dead-code warnings are fixed at their cause: a test-only item is now
  `#[cfg(test)]`, a dead item is deleted, and an item a gate should read is
  now read.

- **A direct-send in a `Std.App` app finds its constructor.** The runtime
  scopes a direct-send to the app's `Msg` type, which it read from
  `update`'s Go signature. `Std.App` and `Live.config` hand the runtime an
  `any`-typed adapter of `update`, so that name was empty, and a direct-send
  of a constructor that no view event had dispatched before got `400 unknown
  Msg constructor`. So a script that sent its `Msg` on page load (the
  `13-skyshop` Firebase sign-in) never reached `update`. Now the compiler
  gives the runtime the `Msg` type when the app is configured. At a call of
  `App.app`, `App.web` or `Live.config` whose `msg` type is a concrete type
  of your own, it emits the Go type of that `msg` (`rt.LiveMsgTypeOf`), and
  `Std.App` hands it to its `Live.config`. So the type is known at start, also
  for a page whose only control is a script (no Sky event in the view and no
  `init` command). The type is the key the constructor registry uses, so a
  client string still resolves only within the app's own `Msg` type. An app
  built in a helper that is generic in `msg` keeps the earlier fallback: the
  runtime reads the type from a `Msg` value of the app's own, one that reached
  `update` or one in the session's rendered handlers, matched by its exact Go
  type (`runtime-go/rt/std_app_live_msg.go`,
  `runtime-go/rt/live_direct_send.go`).
- **The start warning about a declared direct-send name works under
  `Std.App`.** The warning about a name in `App.withDirectSend` that is not a
  constructor needs the `Msg` type. Under `Std.App` the type was not known at
  start, so the warning came only after the first event, or not at all. It now
  comes at start in every app shape.
- **A client can no longer fill the server log with `Msg` names.** An event
  with an unknown `Msg` name wrote one log line with the full name on every
  request. Now the log line cuts the name to 64 bytes, names each name once,
  and after 64 different names writes one line that says it logs no more. The
  reply stays `400 unknown Msg constructor`, and it cuts the name to 64 bytes
  too.
- **`window.__sky_send(name, args, options)` with options is a direct-send.**
  The client sent the options object as the handler id, so the server saw a
  handler it could not find and answered with a re-render, not the direct-send
  answer. It now sends the options as options and no handler id, so a declared
  constructor reaches `update` and an undeclared one gets the `403` and the
  console hint. A string third argument is still a handler id, as before:
  `window.__sky_send(name, args, handlerId)` (options, if any, are then the
  fourth argument) sends that handler id and is not a direct-send.
- **A refused Sky.Live event keeps the page.** A `4xx` reply to an event (an
  unknown `Msg` constructor, a refused direct-send) carries an error text, and
  the browser client patched that text in as the view, so the page went
  blank. The client now keeps the page, writes a console warning and does not
  retry the event. A body over the size cap (`413`) and a body that is not
  JSON (`400`) now carry the `X-Sky-Live` marker too, so the client drops
  them instead of retrying them as a proxy failure.

Causes 1, 3, 5 and 6 of #350 (ground types in the union-find, expanded
schemes, the lowerer's type tables, the parent's unsplit lowering) follow in
a later patch.

## v0.32.2 — a Sky.Spa split copies every type its copied codecs name (2026-11-28)

### ⚠ Breaking changes

- **A type argument on a type that takes none is an error.**
  `Server.Request Int`, a bare `Request Int` and `App.Response String`
  type-checked, although `Request` and `Response` take no type parameters:
  the extra argument was dropped. The same held for a type of your own
  module (`Point Int` for `type alias Point = { x : Int }`), and a missing
  argument (`Box` for `type Box a`) was not reported. Each is now `[E2007]`:
  ``The type `Request` takes 0 type arguments, but `Server.Request Int` gives
  it 1.`` Remove the extra argument, or add the missing one
  (`docs/migration/v0.32.md`, #353).

- **A type that an imported stdlib module does not export is `[E1001]`.**
  v0.32.1 warned about `Ui.Html` under `import Std.Ui as Ui`. It is now the
  same error as an unknown type of your own module, and the message still
  names the module that exports it: ``The module `Std.Ui` does not export a
  type `Html`: use `Html.Html` from `Std.Html`.`` (`docs/migration/v0.32.md`,
  #349).

### Fixed

- **`Sky.Core.Bytes` exposes its type `Bytes`.** Its functions take and
  return `Bytes`, but the module did not export the alias, so `Bytes.Bytes` in
  an annotation would be `[E1001]` under the v0.32.2 export check. It is now
  exported. Import it as
  `import Sky.Core.Bytes as Bytes exposing (Bytes)`.

- **A large Sky.Spa app's release build needs much less memory (#350).** A
  server branch that writes the whole Model, in an app that returns a scroll
  (`Nav.scrollIntoView` and the others), answered a flat record: each
  generated handler copied the Model one field at a time, and each client
  `Applied` arm folded it back one field at a time. A large production app
  with 330 Model fields and about 430 such branches generated 5 MB of these
  copies on each leg, its wasm client's `update` was one 6.5 MB Go function,
  and one `go tool compile` per leg peaked near 5 GB, which starved 7 GB CI
  runners. Such an answer now carries the Model as one embedded record, and
  the JSON on the wire is the same bytes. The generated program's own Go
  package also compiles with two SSA backends and without DWARF (a build
  without `-trimpath`, such as `sky run --profile`, keeps DWARF). On that
  app the backend `main` compile went from 4.86 GB to 2.99 GB and the wasm
  client's from 4.66 GB to 3.24 GB (`docs/perf/runs/build-peak-20261128/`).
  A Sky.Spa page from an earlier deploy reloads once, as after any change to
  the wire. No change in your code is needed.

- **`App.Request` is the request record again.** In v0.32.1 a kernel type
  name written under a stdlib module that does not export it (`App.Request`
  under `import Std.App as App`) became an opaque kernel type, so a hook such
  as `admit : App.Request -> Model -> ( Model, Cmd Msg )` passed to
  `App.withRequest` failed with `type mismatch: record vs Request`, and
  `req.query` failed too. When the qualifier's module itself names the type
  in its own signatures (`Std.App` names `Request`), such a name is now the
  one stdlib type alias of that name (`Sky.Http.Server.Request`; the same
  for `Response` and `Handler`), the type `withRequest` takes. Under a module
  that never names it (`Http.Request` under `import Sky.Core.Http as Http`)
  nothing changes.

- **A Sky.Spa app whose codecs live in a sibling module builds again.** When
  `Shared` copied a sibling's codec (`sessionCodec : Codec Session`, in a
  module with a server effect) whose type comes from a third module that
  `Shared` also copies from (the module that holds `Msg`), it wrote the type
  name bare but did not copy the type. Up to v0.32.0 the bare name resolved
  through the program-wide alias table. In v0.32.1 a bare kernel type name
  (`Session`, `Request`, `Store`, `Route` and the others) is the kernel type
  in every module, so `sky build --target web:app` failed in the generated
  backend with `type mismatch: Session vs record`, while `sky check` passed.
  `Shared` now copies each type that a copied codec names, so no generated
  name depends on that fallback. No change in your code is needed.

- **A copied codec that names a constructor copies its union.** A codec that
  `Shared` copies and that names a constructor (`Admin`, of
  `type Role = Admin | Guest`) of a module `Shared` copies from got the
  constructor but not the union, and the generated code failed with
  `Undefined name: Admin`.

- **A copied codec that names a qualified value keeps its spacing.**
  `Codec.auto Helpers.blankSession` became `Codec.autoSpaTy_Helpers_.blankSession`
  in the generated `Shared`, because the rewrite replaced the space before the
  name too. It now writes `Codec.auto SpaTy_Helpers_.blankSession`.

- **A union that moves into `Shared` is found there by every module.** A
  module that imported such a union from its own module by name
  (`import Types exposing (Session, Role(..))`) or wrote it qualified
  (`Types.Admin`) kept those references in its generated copy, and the
  backend failed with `[E1011] module Types does not expose the type Role` or
  `[E1001] Undefined name: Types.Admin`. Each generated module now takes the
  union from `Shared`. Text in a string literal or a comment is never
  changed.

- **A client module that names a copied codec through its module finds it.**
  `Codec.toJson Data.sessionCodec …` (or a bare `sessionCodec` through
  `import Data exposing (..)`) in a pure module, where `Data` runs a server
  effect, failed in the generated client with `[E1001] Undefined name`,
  because the client copy of `Data` dropped the codec. The client copy now
  keeps `sessionCodec = Shared.sessionCodec`, so every use resolves as in your
  source, local names that hide it included.

- **Two server modules may each declare a copied codec with the same name.**
  When `Data.sessionCodec` and `Other.sessionCodec` (each in a module with a
  server effect, both on the wire) were copied into `Shared`, the split
  refused the app with ``cannot auto-split: `Shared` must declare
  `sessionCodec` from both `Data` and `Other` ``, although `sky check` passed.
  `Shared` now declares each one under a name of its module
  (`sessionCodec_Data`, `sessionCodec_Other`), and the wire codecs and the
  client copy of each module use that name. A name that only one module
  declares keeps its plain name. No change in your code is needed (#352).

- **An empty answer from an on-device model is an error.** A `Std.Ai.Device`
  call whose engine returned an empty body, no choice, or a first choice with
  no text and no tool call reached the app as a success with empty text. It is
  now `EngineFailed`, naming the engine, the finish reason and the token count,
  for a chat call and for the last event of a stream (#348).

- **A chain through a parameter's function is typed at the annotation's
  types.** In `steps.insert 1 2 |> Task.andThen next` (or the same chain as
  bind lines), with `steps : Steps`, the error type of `insert` is named only
  by the annotation. The lowering read the def from its body alone, so the
  call, the continuation and the chain were emitted with an `any` error type.
  A `Result.andThen` chain then took the erased `andThen` instead of the
  typed `rt.Result_andThenT`, and a Task chain narrowed its result twice. A
  parameter whose annotated type has no type variable now gives its types to
  the expressions that use it: a record field, a nested field, a function
  parameter and a partial application of a field. A field whose annotated
  type keeps a variable, and an unannotated def, are unchanged. The program
  behaved correctly before; the emitted Go has fewer run-time narrowings
  (#344).

## v0.32.1 — the standard library uses bind lines (2026-11-28)

### Changed

- **The standard library and two examples use bind lines.** Effect and
  `Result` / `Maybe` chains in `Std.Ai`, `Std.Durable`, `Std.Codec`,
  `Std.Db.Store`, the `Sky.Core` / `Http` stream doc examples and the SSE tick
  chains of `examples/30-sse-server-demo` and `examples/32-sse-relay` are now
  bind lines. There is no change of behaviour: the generated Go of each
  changed function was compared before and after.

- **`sky check` warns about a type that an imported stdlib module does not
  export.** `Ui.Html` under `import Std.Ui as Ui` names no type of `Std.Ui`,
  and the type checker matched it with any type named `Html`. It still
  compiles in v0.32.x. The warning names the module that exports a type of
  that name (`` use `Html.Html` from `Std.Html` ``). The next minor version
  reports it as `[E1001]` (`docs/migration/v0.32.md`). `examples/64-app-native`
  now writes `Html.Html`.

### Fixed

- **A type of your module named like a standard library type no longer
  breaks a value of the stdlib type at run time.** With `type alias Set =
  { zz : Int }` in a module, `Set.fromList [ 1, 2 ] |> Set.size` passed `sky
  check` and then failed with `CoerceFailure: expected main.Main_Set_R, got
  rt.SkySet`: the build read the bare kernel type `Set` as the module's own
  alias. A bare kernel type (a type a stdlib signature names and no stdlib
  module declares, such as `Set`) is now the kernel type in the checker and
  in the build, for a record alias and for a custom type of that name. A test
  reads the 319 type names of the stdlib signatures, declares each of the 309
  that a module may declare (the other 10 are prelude names, `[E1004]`),
  and builds and runs a program that uses a stdlib value of each.

- **`HttpStream.forEachChunk` reads the whole stream.** It could return `Ok`
  after reading only part of a finished stream when the reader started after
  the stream had ended: it now hands out every chunk that arrived before the
  end. WebSocket readers already did. The release now runs the runtime's
  timing-dependent tests many times on Linux and macOS (`gate-stress`).

- **A Task-owned WebSocket stays open while the Task drains its backlog.**
  When the Task received a frame after its socket's reader had waited on a
  full queue for more than 10 minutes, the reaper of sessionless sockets
  could close the socket before the next frame arrived, and the Task lost
  the frames still queued. Leaving the wait now counts as activity. A socket
  also keeps the ping and consumer-stall timeouts it opened with.

- **A nested bind line stays typed.** In a `Result` or `Maybe` bind block, the
  second and later lines lowered to the untyped `Sky.Core.Result.andThen` /
  `Maybe.andThen` (with a runtime narrowing of the result) when the
  continuation took a list (`more <- walk rest`) or a value whose Go type is
  `any` (`Json.Encode.Value`). They now lower to the typed `rt.Result_andThenT`
  / `rt.Maybe_andThenT`, the same as the first line, and so does a
  hand-written nested `andThen` of the same shape.
  The seven `Std.Db.Store` `Result` ladders that stayed as `case` in the
  migration are bind lines too, and the runtime-narrowing count of every
  project is equal or lower (two fall by one).

- **`Task.bestEffort`, `Task.unless` and `Task.toResult` work with no
  import.** A module that used the `Task` qualifier with no `import
  Sky.Core.Task` got `[E1001] Undefined name` for these v0.32.0 helpers,
  because a bare kernel qualifier reached only the kernel members. A bare
  qualifier now also reaches every export of its own home module (`Task` is
  `Sky.Core.Task`, `Time` is `Sky.Core.Time`), so the other pure-Sky members
  (`Task.linearBackoff`, `Task.Loop`, `Maybe.isJust`, `String.containsIn`,
  `Http.defaultRequest`, `Process.command`, `Sub.everyWithTime` and more)
  need no import either. This holds for value names and for type names: with
  no import, `Process.Command` is the `Sky.Core.Process` type, and a
  kernel-backed type the home module itself uses (`Dict.Dict`, `Set.Set`,
  `Cmd.Cmd`, `Task.Task`) stays valid. An import that binds the qualifier
  still wins. A value or type name the home module does not have is
  `[E1001]`. Before, a type name with a bare qualifier was not checked:
  `Time.NoSuchType` was accepted, and `Time.Parts` named the `Std.Time`
  record. The type checker then adds no second error for the name. When only
  another standard library module with the same last segment exports the
  name, the message names the import: `Time.zones` says `` `zones` is in
  `Std.Time`: add `import Std.Time as Time` ``, and `Time.Parts` says the
  same for `Parts`.

- **A type behind the alias of your own module must be one it exports.**
  Under `import Lib.Db as L`, the built-in type names (`Error`, `Cmd`, `Sub`,
  `Db`, `Session`, `Request`, `Response`, `Decoder`, `Value` and the others of
  `hir::KERNEL_IMPLICIT_TYPES`) were accepted as `L.Error` and so on, also when
  `Lib.Db` exported no such type, and the type checker then picked a type of
  that name by its bare name. Each is now `[E1001]`, which says to write the
  built-in name with no qualifier. Another unexported name gets a did-you-mean
  among the module's types, or names the one stdlib module that exports it. A
  type the module lists in its `exposing` clause stays valid. Under an import
  of a standard library module the built-in names stay valid, as before
  (`Db.Db` under `import Std.Db as Db`, `App.Route`).

- **A qualified type is the type the resolver named, never a type found by its
  bare name.** The type checker read a qualified type that the resolver left
  without a declaration by its bare name, so `JsonEnc.Value` was the module's
  own `type alias Value = { n : Int }` and `v.n` on a JSON value checked
  clean. A qualified kernel type is now always the kernel type. A type that an
  imported stdlib module does not export (the v0.32.1 warning) is the one
  stdlib type of that name when exactly one module exports it, and is not
  checked against any type otherwise. A bare type name in a signature is read
  where the signature is written: `JsonEnc.int : Int -> Value` gives the JSON
  `Value`, never a `type alias Value` of the module that calls it, or of a
  module that module imports. A stdlib signature sees only the stdlib, and a
  signature of your own module sees the modules it imports.

### Migration

- After upgrading to v0.32.x, run `sky fmt` once on a project whose CI runs
  `sky fmt --check`: v0.32.0's formatter formats every declaration it can and
  keeps only a declaration whose comment it cannot place, where v0.31 left the
  whole file unformatted, so `--check` reports files that used to pass. See
  `docs/migration/v0.32.md`.
- Four type references that compiled on v0.32.0 now stop the build, each with
  the fix in the message: a type with a bare qualifier that only another
  stdlib module has (`Time.Parts` with no import: add `import Std.Time as
  Time`), an unknown type behind a bare qualifier (`Dict.Dictionary`), a type
  behind the alias of your own module that the module does not export
  (`L.Error`: write `Error`), all `[E1001]`, and a qualified kernel type read
  as your own type of the same name (`[E2001]`). See the entries marked
  "(v0.32.1)" in `docs/migration/v0.32.md`.

## v0.32.0 — bind lines in let blocks (2026-11-27)

### Added

- **Bind lines in `let` blocks (#342).** A line `p <- e` in a `let` block runs
  `e` and binds its result to `p` for the rest of the block. The later lines
  and the `in` body are the continuation, so an effect chain reads top to
  bottom with no nested lambdas:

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

  The `andThen` is chosen from the type of `e` when the program compiles:
  `Task`, `Result`, `Maybe`, the decoders of `Json.Decode`, `Std.Db.Decode`,
  `Std.Config` and `Std.Xml.Decode`, and any type whose module exposes
  `andThen : (a -> T b) -> T a -> T b`. `=` lines and `<-` lines mix in any
  order, the pattern can be a name, `_`, a tuple or a record, and recursion
  through a Task bind line is stack-safe. There are no new operators. See
  `docs/language/syntax.md` ("Bind lines").
- **The errors name the fix.** `<-` outside a `let` block is `[E0001]` with
  the hint to write it as a `let` line. A name used above the bind line that
  defines it is `[E1001]` with the hint to move the definition. A type that
  is still unknown is `[E2015] BIND NEEDS A TYPE`, a type with no `andThen`
  is `[E2016] NO ANDTHEN`, a pattern that can fail is `[E3001]`, and two
  types in one block are `[E2001]`. An annotation line on a bind line is a
  parse error that says to annotate the expression instead.
- **`sky fmt` and the language server know bind lines.** `sky fmt` keeps each
  bind line flat and moves a long expression to the lines below `<-`. Hover
  on `<-` shows the chosen `andThen`, its type and the bound type,
  go-to-definition on `<-` opens that `andThen`, `<-` is a keyword token, and
  each bound name gets an inlay hint.
- **`Maybe.andThen` and `Result.andThen` chains are typed.** A chain,
  written by hand or with bind lines, whose value and continuation have known
  types now compiles to typed Go (`rt.Maybe_andThenT` / `rt.Result_andThenT`):
  the continuation takes its real type and arithmetic is plain Go, with no
  runtime conversion. Both functions carry their type annotation, so hover
  and inlay hints show `Int` where they showed a type variable. A type error
  in the expression after `<-` is reported once, with no extra `[E2015]`.
- **`Task.bestEffort`, `Task.unless` and `Task.toResult`.** `bestEffort t`
  runs `t` and ignores its error. `unless cond t` runs `t` only when `cond` is
  `False`. `toResult t` gives the outcome of `t` as a `Result` and never
  fails, so a `case` handles the error of one step without an `onError`
  around the whole block. All three are pure Sky in `Sky.Core.Task`.
- The README, AGENTS.md, the project templates, the language and learn pages
  and `docs/stdlib.md` show bind lines, and the corpus has a `let_bind`
  stratum (96 programs built and run) and six bind-line reject rows.

### ⚠ Breaking changes

- **`Std.Db.Decode` has its own `Decoder` type.** A row decoder was the same
  type as a JSON decoder, so `Decode.decodeString (DbDecode.int "age") text`
  passed `sky check` and panicked at run time. Now `Std.Db.Decode.Decoder` is
  its own opaque type, and the bare `Decoder` (written with no import) is the
  JSON decoder of `Sky.Core.Json.Decode`. Mixing the two is `[E2001]`. Code
  that wrote a row decoder's type as `Decoder User` writes `DbDecode.Decoder
  User` (`import Std.Db.Decode as DbDecode`). See `docs/migration/v0.32.md`.
- **The bare `Decoder` is never a `Std.Config` or `Std.Xml.Decode` decoder.**
  The audit of the kernel-implicit type names found the same hole there: the
  bare name unified with every module's own `Decoder`, so a TOML or XML
  decoder passed to `Json.Decode.decodeString` was accepted. Write
  `Config.Decoder` / `XmlDecode.Decoder`, or import the type by name.
- **`Decoder` under two `exposing (..)` imports is `[E1012]`.**
  `Sky.Core.Json.Decode`, `Std.Db.Decode` and `Std.Config` each export a
  `Decoder`. A module that exposes two of them with `(..)` and writes the bare
  name gets `[E1012]`. Qualify it.
- **A pattern in a binder position must match every value.** A lambda
  parameter, a function parameter (top level or in a `let`) and a `let`
  destructure have no second branch. Before, `\(Just x) -> x` applied to
  `Nothing` silently returned `0`, and `let (Just x) = m in x` panicked. A
  pattern there that can fail (a literal, a list or cons pattern, a `Bool`, a
  constructor of a type with two or more variants) is now `[E3001]` with the
  hint to use `case`. Variables, `_`, `()`, records, tuples, aliases and the
  constructor of a one-variant type stay accepted, also nested.
- **`toResult` under two `exposing (..)` imports is `[E1012]`.** The new
  `Task.toResult` has the name of `Maybe.toResult`. A module that exposes
  `Sky.Core.Task` and `Sky.Core.Maybe` with `(..)` and writes the bare
  `toResult` gets `[E1012]`, which names both modules. Write `Task.toResult`
  or `Maybe.toResult`.
- **`<-` outside a `let` block is `[E0001]`, not `[E1014]`.** It was never
  valid. Only the code and the message change: the message says that `<-` is
  a bind line and belongs in a `let` block.

### Fixed

- A row decoder (`Std.Db.Decode`) passed to `Json.Decode.decodeString`, and a
  TOML or XML decoder where a JSON decoder was expected, passed `sky check`
  and failed at run time. The decoder types are now separate (see Breaking).
- `\(Just x) -> x` applied to `Nothing` returned `0` with no error, and
  `let (Just x) = m in x` on `Nothing` panicked. A pattern that can fail in a
  binder position is now refused at compile time (see Breaking).
- `docs/tooling/lsp.md` said the server has no inlay hints. It has them, and
  the page now lists them.
- One type error anywhere in a build hid every `[E1001] Undefined name` of
  that build, in text and in `--format json`: the type gate reported the
  `E2…` codes alone. It now reports the name errors with them. A misspelt name
  after `<-` (`b <- fetchh a`) is `[E1001]`, with no `[E2015]` "annotate it"
  for the same line.
- `a <- Task.succeed` (an argument missing) is `[E2016]` that names the
  function, its type and how many arguments it still needs.
- `sky fuzz --target web:app` failed the split oracle for an app whose `page`
  type has one constructor ("model field `page` took one value"). A field of a
  type with one value is no longer in the variety check.

## v0.31.2 — the app icon reaches Std.App mobile releases (2026-11-24)

### Fixed

- **`Bundle.withIcon` works in a `Std.App` mobile or desktop build.** A client
  target packages a generated project (`<app>/.skyapp/<target>/.split/frontend`),
  and the icon path was read relative to it. The file was not found, the build
  printed a note and used the platform icon, and App Store Connect refused the
  upload for a missing icon. The path is now relative to the app's own
  directory for every generated project (`.split/frontend`, `.skyapp/<target>`).
- **A declared icon that does not exist stops the build.** `Bundle.withIcon`
  naming a missing file is now an error that names the path, on iOS, Android
  and macOS, never a build with the platform icon.

## v0.31.1 — native shells link their own handlers, saved models keep excluded fields, App Store-ready iOS releases (2026-11-24)

### Fixed

- **Parallel list builders no longer slow each other down.** Since v0.29.0
  `x :: xs` reuses free room in front of a list block, and each cons checked
  that the block was still alive with `weak.Pointer.Value`. While a garbage
  collection sweep is open, `Value` updates one global runtime word on every
  call. Several Tasks that each built a list with an accumulator loop then
  contended on that word, and the loop ran 5 to 15 times slower when the
  Tasks outnumbered the CPUs (eight Tasks on four cores took up to 330 ms
  for 400,000 elements each, against about 35 ms). The cons now reads the
  block's weak handle directly, which the runtime clears before the memory
  can be reused, so the check stays two atomic loads with no shared write
  (`runtime-go/rt/list_block.go`). The perf gate runs its `concurrent-cons`
  program on four Ps, so a machine with many cores sees this class too.
- A `Std.App` app built for a native shell (`--target mobile:ios`,
  `mobile:android`, `desktop:mac` and the other client targets) now links the
  handlers in its own `native/<platform>/` directory (#334). The build stages
  the app under `.skyapp/<target>/` and splits that copy, and the copy had no
  `native/`. The shell linked a dependency's handler, but it never called the
  app's own `register<Name>`, so each `Native.bridge` call to it failed at run
  time.
- `App.withPersistExclude` no longer loses the whole saved model on a page
  with no server-rendered seed (a `web:app` static mount, a native shell)
  (#335). The save leaves the excluded fields out, and the restore gave that
  copy to the model decoder as it was, which refused it, so the client started
  from `init`. The excluded fields now come from `init` and every other field
  restores. A field that the saved copy does not have (a field that a newer
  build added) now comes from the seed, or from `init` when there is no seed,
  so that copy also restores.
- `sky add`, `sky install` and `sky update` rebuild the Go FFI inspector after
  a Go upgrade. The cached inspector was keyed on its source only, so after
  an upgrade to Go 1.27 the old binary, built by Go 1.26, refused every module
  whose `go` line is 1.27 ("package requires newer Go version") until the
  cache was cleared by hand. The cache key now includes the Go version.
- `sky package --release --target mobile:ios --upload testflight` works with
  the altool of older Xcode releases, such as Xcode 16 on GitHub's `macos-15`
  runner (#336). Sky passed the `.ipa` as the argument of `--validate-app` and
  `--upload-package`, with `--api-key` and `--api-issuer`, a form only the
  altool of Xcode 27 accepts. The older altool stopped with "Option
  '--validate-app' does not take an argument". Sky now runs `--validate-app`
  and `--upload-app` with `-f <file> -t ios --apiKey … --apiIssuer …`, which
  both versions accept.
- The iOS shell's `Info.plist` now has `UIRequiredDeviceCapabilities` =
  `["arm64"]` on every build (#337). App Store validation refuses a 64-bit
  binary without it. A `native/ios/Info.plist.append` that also sets it
  merges into one array with no duplicate.
- `sky package --release --target mobile:ios` now makes an app that passes
  App Store validation with no extra step (#337). The release adds the keys
  that Xcode writes: the toolchain keys (`DTPlatformName`,
  `DTPlatformVersion`, `DTPlatformBuild`, `DTSDKName`, `DTSDKBuild`,
  `DTXcode`, `DTXcodeBuild`, `DTCompiler`, `BuildMachineOSBuild`), read from
  the Xcode and SDK that build it, and all four
  `UISupportedInterfaceOrientations~ipad`. It compiles the `Bundle.withIcon`
  image into `Assets.car` with `xcrun actool` and sets `CFBundleIconName`.
  Before, App Store Connect refused the upload as "Unsupported SDK or Xcode
  version".
- New: `Bundle.withEncryption Bundle.ExemptEncryptionOnly` (or
  `NonExemptEncryption`) writes `ITSAppUsesNonExemptEncryption` into the iOS
  Info.plist, so TestFlight does not hold each build for the export
  compliance question. The new names `Encryption`, `ExemptEncryptionOnly`,
  `NonExemptEncryption` and `withEncryption` can give `[E1012]` under
  `exposing (..)` when another exposed module has the same name.

## v0.31.0 — translated text, time zones, JSON objects with any keys and the page language (2026-11-22)

### ⚠ Breaking changes

- `Codec.dict` with a scalar key codec (`Codec.string`, `Codec.int`,
  `Codec.float`, `Codec.bool`, `Codec.char`, `Codec.enum`) now writes a JSON
  object, not an array of `[key, value]` pairs. The object is byte for byte
  the JSON that `Codec.auto` writes for a record field of the same `Dict`
  type. The decoder still reads the pairs array, so rows, files and saved
  data from earlier versions still read. A reader outside Sky that reads this
  JSON must read the object (`docs/migration/v0.31.md`).
- JSON text that repeats a key in one object is now an error in every
  decoder: `Json.Decode`, `Codec.fromJson`, `Codec.auto`, Sky.Spa messages
  and `Std.Db.Store` JSON columns. The error names the key and its path.
  Before, the last value was kept with no error. This follows RFC 7493
  (I-JSON). Fix the producer so that it writes each key once.
- `-0` and `0` are now one key in every `Dict Float`. A `Dict` that held
  entries under both now holds one entry, the one inserted last.
- `Time.fromParts` now returns `Err` for a date that is not in the calendar
  (31 April, 29 February in a common year). Before, `fromParts "UTC" 2026 2
  31 …` gave 3 March. It also returns `Err` for a local time that the clocks
  skip or repeat. The error names the zone and the local time and points to
  `Time.fromPartsWith`. To keep the old answer for a skipped or repeated
  time, write `fromPartsWith Compatible`.
- A zone name in the wrong case is now refused (`"europe/london"`), and so
  is `"Local"`. Write the exact IANA name.
- New stdlib names can give `[E1012]` when a program exposes two modules
  that have the name with `(..)` and uses the bare name: `dict`, `lazy`,
  `char` (`Json.Decode`, `Json.Encode`, `Std.Codec`), `Compatible`,
  `Earlier`, `Later`, `Reject`, `Parts`, `zones` (`Std.Time`), and
  `withDocument` (`Std.App`, `Std.Live`, `Std.Spa`). Write the qualified
  name. The new modules `Std.I18n`, `Std.I18n.Format` and
  `Std.Html.Document` also share names with older modules (`decimal`,
  `money`, `key`, `language`, `script`, `document`, `Medium`, `Other`,
  `lang`, `dir`, `class`, `translate`). Import them qualified.

### Added

- `Std.I18n` and `Std.I18n.Format`: translated text for Sky apps.
  - `Std.I18n` gives typed locales (`locale`, `negotiate`, `fallbacks`),
    CLDR plural rules and messages from JSON catalogues.
  - `Std.I18n.Format` formats numbers, percentages, money, dates, times,
    lists and relative time for a locale.
  - List the locales in `sky.toml` under `[i18n]` (`locales`, `default`,
    `catalogues`) and put the messages in `i18n/<locale>/*.json`.
  - `sky check` and `sky build` check every catalogue. A problem stops the
    build with a code from E5001 to E5008, with the file and the line
    (`docs/errors/i18n-catalogues.md`).
  - Messages use a subset of Unicode MessageFormat 2.0. `{name}` is the same
    as `{$name}`. A JSON object of plural categories selects by `count`.
  - Keep a `Text` in the model, not a sentence. `Codec.auto`, the session
    store and Sky.Spa carry it with no codec of your own.
  - The data comes from CLDR 49.0.0. The binary carries the data of the
    listed locales only. A program that does not use the modules does not
    grow.
  - The server and a Sky.Spa client give the same text for the same value.
    Sky does not use the browser `Intl` API.
  - `I18n.document locale` gives the `lang` and `dir` attributes of the page
    for `App.withDocument`.
  - See `docs/i18n.md` and `examples/78-i18n-booking`.
- `App.withDocument` sets the attributes of the root `<html>` element from
  the model: `lang`, `dir`, `class`, `data-*` and `translate`
  (`Std.Html.Document`). Screen readers, browser translation, hyphenation
  and `:lang()` CSS read the page language from `<html>`. Every web target
  writes the attributes on the first page. A language switch changes them
  with no page reload. Sky.Live sends a changed set with the update that
  changed it, and sends nothing when the set is the same. A `lang` that is
  not a well-formed BCP 47 tag is not written and is logged once. A `data`
  name that starts with `sky-` is not written. A Sky.Spa page with no `lang`
  keeps `lang="en"`. An app with no `withDocument` renders as before.
  `Live.withDocument`, `Spa.withDocument` and `Webview.appWithDocument` give
  the same feature to apps that use those layers directly.
- `Json.Decode.keyValuePairs`, `Json.Decode.dict` and `Json.Decode.lazy`
  read a JSON object whose keys you do not know in advance, and a recursive
  structure. The pairs come in byte-wise key order. An error names the key:
  `at .scores["bob"]: expected Int, got String`. Deep input is an error,
  never a stack overflow.
- `Json.Encode.dict` writes a `Dict` as a JSON object, with the members
  sorted byte-wise by the key text.
- `Codec.lazy` is a codec for a recursive type. `Codec.char` writes a `Char`
  as its code point, as `Codec.auto` does.
- `Std.Time` has the full IANA time zone database (tzdata 2025c), embedded
  in every Sky binary, on the server and in the Sky.Spa client.
  - `zones` lists the canonical zone names. `isZone` checks a name.
  - `toParts zone ms` gives all parts of a local time in one record: date,
    time, milliseconds, ISO weekday, offset in minutes and abbreviation.
    `toPartsUtc` cannot fail.
  - `fromPartsWith` takes a `Disambiguation`: `Compatible`, `Earlier`,
    `Later` or `Reject`, with the meaning of JavaScript Temporal.
  - `nextTransition` and `previousTransition` give the instant at which a
    zone's offset changes. They give `Nothing` when there is no change
    within 50 years.
  - Every `Std.Time` error has the domain `"time"` and a code
    (`UnknownZone`, `InvalidDate`, `NonexistentLocalTime`,
    `AmbiguousLocalTime`).

### Fixed

- The Sky.Live client loads the document client with its core, so a page
  that changes its `<html>` attributes needs no second script.
- The falsifier harness rebuilds `xtask` after a mutation whose build ran
  over its budget. Before, a later plain gate run could use a binary built
  from the mutated source.

### Migration

Read `docs/migration/v0.31.md`. In short:

1. Qualify a bare `dict`, `lazy`, `char`, `zones`, `withDocument` or a
   `Std.Time` constructor that `[E1012]` names.
2. Change `Time.fromParts` to `Time.fromPartsWith Compatible` where a local
   time can fall in a clock change and the old answer is wanted.
3. Write zone names in their exact case. Replace `"Local"` with a real zone.
4. Update a non-Sky reader of `Codec.dict` JSON to read an object.
5. Fix a producer that writes a JSON key twice.
6. Move `lang` and `dir` from the root view element to `App.withDocument`.

## v0.30.0 — timeouts, a circuit breaker, admission control and test coverage (2026-11-19)

### ⚠ Breaking changes

- `Sky.Core.Task` exports `timeout`, and `Sky.Core.Error` already exports the
  value `timeout`. A program that imports both with `exposing (..)` and writes
  a bare `timeout` gets `[E1012]`: write `Error.timeout` or `Task.timeout`
  (`docs/migration/v0.30.md`).
- `HttpRequest` has the new field `minRemaining`. A request written as a full
  record literal is `[E2001]` until it adds `minRemaining = 0`. A request
  built from `Http.defaultRequest` is unchanged.
- A routed app (`App.withRoutes`) whose model has a `page` field must use
  the routes' page type for that field. A program whose routes give another
  type (a `String` page, another custom type) built before and then failed on
  every request; it is now `[E2001]` at `App.withRoutes`, or where the app is
  served (`App.run`, `App.serve` or a target runner). The check at the
  served app is decided for each top-level function that serves an app,
  not for each app: a runner use is checked when its function reaches
  `App.withRoutes` or `App.withOnNavigate`, or when such a function uses
  it. Where the served app can have routes, a function that serves an app
  whose model type it does not know (`serve parts = App.app parts |> … |>
  App.run`) is refused: give it a type annotation with the model type
  (`docs/migration/v0.30.md`). A served app with no routes and no
  navigation function is not checked when the function that serves it
  neither reaches those builders nor is used by a function that does.
  Another entry, another module or an unused helper of the project that
  sets them does not change this.
- An app with `App.withOnNavigate`, `Live.withOnNavigate` or
  `Spa.withOnNavigate` whose model has a `page` field must give the
  navigation function an argument of that field's type, with or without
  routes. The runtime gives the model's `page` field to the function after
  each navigation, so a program whose function took another type built and
  then failed or used a wrong value. It is now `[E2001]` at
  `withOnNavigate`. In such an app the `App.withNotFound` page must have the
  field's type too, also with no routes. An app that has routes or a
  navigation function must be served where its model type is known (see
  the line above).
- A route-less app (no `App.withRoutes`, no `App.withOnNavigate`) is now
  checked when it is served in a function that reaches `App.withRoutes` or
  `App.withOnNavigate`, or in a function that such a function uses: its
  model's `page` field must have the type of its `App.withNotFound` page.
  `main = App.serve admin |> Task.andThen (\_ -> App.run site)`, with a
  routed `site` and a route-less `admin` whose `page : String` field meets
  `App.withNotFound 404`, was accepted by v0.29.12 and is now `[E2001]` at
  `App.serve admin`. A `serveAdmin` function that `main` uses is checked
  too, because `main` reaches `App.withRoutes`. Give the `page` field the
  NotFound page's type (`page : Int`), or give the field another name
  (`docs/migration/v0.30.md`).
- `Std.Admission` and `Std.Breaker` are new stdlib modules, and a stdlib
  module name is reserved. A project module with one of these names
  (`module Std.Breaker`), which v0.29.13 accepted, is now refused. Rename the
  module.
- A qualified type name now always names the type of the qualifier's
  module (see "Fixed"). A program that wrote a qualified name for its own
  type, such as `List App.Route` for a list of the module's own `Route`
  values, was accepted and is now `[E2001]` (`Std.App.Route` vs
  `Main.Route`). Write the bare name, `List Route`.
- `Std.Live.Route` and `Std.Spa.Route` take the page type: `Route page`. An
  annotation `List Live.Route` becomes `List (Live.Route Page)`. A `:param`
  route uses the new `Live.routeParam` / `Spa.routeParam` (a constructor
  passed to `Live.route` is now a page of a function type). `Live.config`,
  `Spa.withRoutes` and `Spa.withNotFound` tie the page type to the model's
  `page` field (`[E2001]`), and a raw routing helper whose model type is not
  known is refused: annotate it with the model type.
- `Std.Live` and `Std.Spa` export `routeParam`, and `Std.App` already
  exports it. A program that imports two of them with `exposing (..)` and
  writes a bare `routeParam` gets `[E1012]`: write `App.routeParam`,
  `Live.routeParam` or `Spa.routeParam`.
- More new exports can clash with a name of your own under `exposing (..)`,
  as `timeout` and `routeParam` do: `Std.Sub` exports `viewport`,
  `onBreakpoint` and `onQuery`, `Sky.Core.Task` exports `remaining`,
  `Sky.Core.Http` exports `withMinRemaining` and `Std.App` exports
  `withAdmission`. A program that imports such a module and a project
  module that exports the same name, both with `exposing (..)`, and writes
  the bare name gets `[E1012]` (v0.29.12 accepted it). Qualify the name
  (`Screen.viewport`, `Sub.viewport`), or give one of the two imports an
  explicit exposing list (`docs/migration/v0.30.md`).
- An unqualified type name that no module declares is now `[E1001]
  Undefined name` at the name. Before, it was accepted as an opaque type.
  A common case is a test file with `main : Program`: no module declares
  `Program`, so write `main : Task Error ()`. Thirty conformance suites in
  this repository had to change in this way. See the line in "Fixed" and
  `docs/migration/v0.30.md`.
- A Sky.Spa app that the build splits (for example `--target web:app`) with
  a project module named `Shared` is refused (`cannot auto-split`), because
  the split generates its wire contract as `Shared.sky`.
  Rename the module (`examples/60-spa-todos` renamed it to `Contract`). See
  the line in "Fixed" and `docs/migration/v0.30.md`.

### Added

- **Test coverage: `sky test --coverage[=dir]` and `sky coverage report`.**
  `sky test` takes one or more suites, and `--coverage` records which
  top-level functions and which `case` arms of your Sky modules the suites
  ran. The run ends with a summary line (`functions 1/3, case arms 1/2`).
  `sky coverage report [dir] [--by-module] [--format json|text] [--all]`
  shows it per module, function and arm, with the Sky file and line. The JSON
  shape is stable (`version` 1, see `docs/tooling/testing.md`). Only the
  project's own modules are shown unless `--all`. Data goes to
  `.sky-coverage/` by default (`sky init` adds it to `.gitignore`). The
  emitted `main.go` is byte-identical to an ordinary build: the build records
  where each function body and arm starts in `main.go`, builds with
  `go build -cover -coverpkg=sky-app` (the Go runtime is not instrumented),
  and joins the Go profile to that map. There are no `//line` directives.
  The cover tool cannot carry Sky line numbers through them (a relative file
  name keeps the Go line numbers, an absolute path reports `main.go`), and
  they would remap `go build` errors and panic traces, which the build maps
  back by `main.go` line.
- **`sky fuzz` is coverage-guided.** The model net's harness counts each
  `case` arm in process (the coverage markers, compiled as `rt.CovHit`).
  After each Msg sequence the loop keeps the prefixes that reached a new arm
  and builds most later sequences by changing them (append, replace, join),
  favouring the ones that reached rare arms. A panic that needs a particular
  order of Msgs is now found where random sequences miss it. One seed drives
  every choice, so a run is reproducible, and `--iters` is still the Msg
  budget. A panicking sequence is shrunk and printed
  (`panicking sequence (3 Msg(s) from init): Open, Turn, Fire`), and the run
  prints `case arms reached R/T`. `--unguided` folds fresh random sequences
  only. `sky fuzz --coverage[=dir]` records a run that `sky coverage report`
  reads.

- **`Std.Admission` and `App.withAdmission`: a bound on the requests a
  server runs at the same time.** Before, a burst of Sky.Spa `/_rpc/<Msg>`
  calls or `App.api` requests queued inside the process. A policy gives each
  route class (`Rpc`, `Api`) a limit: a request over it gets `503` with
  `Retry-After` at once, before its body is read and before any app code
  runs. An optional hook (`Admission.withHook`) reads the request and the
  load (`{ routeClass, route, inFlight, limit, session }`, where `session`
  is the request's verified session id: the id the Sky.Live store holds, or
  the id inside a verified session token on a `web:app` backend (`sky_spa`,
  or a Spa token still in the legacy `sky_sid`, converted as an RPC converts
  it), `Nothing` for a cookie that does not verify) and answers `Admit`,
  `Throttle ms` (`429`) or `Shed ms` (`503`); a hook that fails sheds. The
  origin check of an RPC runs first, so a foreign origin is still `403`. The
  slot is given back when the handler returns, also after a panic. Sky.Live
  installs the policy at boot, the `web:app` build carries it into the
  backend's boot, and a `Sky.Http.Server` program calls `Admission.install`
  before `Server.listen` (it gates `Server.rpc` and `Server.api` routes). The
  operator variables `SKY_ADMISSION_RPC_LIMIT` / `SKY_ADMISSION_API_LIMIT`
  win over the code. Refusals are counted in `sky_admission_refused_total`.
  The default is no limit, so nothing changes without a policy. An adaptive
  limit is not provided.
- **`Sub.viewport`, `Sub.onBreakpoint` and `Sub.onQuery`.** `Sub.viewport
  toMsg` gives the viewport width in CSS pixels, at load and again after a
  resize settles (150 ms with no resize event), never the same width twice,
  so a view can switch between a table and cards at any width. On Sky.Live
  each settled resize is one request to the server. `Sub.onBreakpoint
  [ 600, 900 ] toMsg` gives the largest listed width the viewport is at least
  (0 below all of them), at load and only when a resize crosses one of the
  widths, with no Msg per pixel. On Sky.Live the page hands the client the
  widths (and says whether the app wants the width), the client reports its
  width on a crossing and after a settled resize through one listener and
  one report, and the server computes the breakpoint again from the clamped
  width. A report that changes both runs the breakpoint Msg first.
  `Sub.onQuery toMsg` gives the URL query string as a
  `Dict String String` (parsed as `Http.parseQuery`), at load when it is not
  empty and on every change: a `sky-nav` link, `Nav.pushUrl` /
  `Nav.replaceUrl`, Back and Forward. On Sky.Live the server reads it from
  each page request and runs `update` before it renders. Sky.Spa and the
  `Std.App` client targets read `innerWidth` and `location.search` in the
  client. Terminal targets ignore both.
- `Task.timeout ms task` runs a task with a deadline. A task that has not
  finished in time fails with a `Timeout` error whose domain failure is
  `"task"` / `"DeadlineExceeded"` (retryable). The deadline travels: tasks
  started inside it (`Task.parallel`, `parallelN`, `spawn`, a nested
  `Task.timeout`) see the earliest deadline, and every outbound network call
  stops at it and refuses to start once it has passed: `Http.get` / `post` /
  `request`, the open of an `Http.Stream`, `WebSocket.connect` /
  `connectWith` (and `send` refuses), `Email.send`, the `Std.Ai` slot,
  provider and local engine calls and stream opens, and the `Std.Ai.Store`
  transfers. A stream or a socket outlives the task that opened it: each read
  (`Http.Stream.forEachChunk`, `WebSocket.receive` / `receiveWithin` /
  `forEachMessage`, a `Std.Ai` stream read) stops at its own reader's
  deadline. `Sync.pop` / `popWithin` stop waiting at it. The start of a
  shared local AI engine and its downloads are not cut by one caller's
  deadline. A timed-out task is abandoned, not stopped:
  an effect that is already running finishes in the background. In a Sky.Spa
  client each timeout has its own timer and a nested task does not see an
  outer deadline.
- `Task.remaining : Task e (Maybe Int)` gives the milliseconds left before
  the current deadline, or `Nothing` outside a `Task.timeout`.
- `Http.withMinRemaining ms` refuses a request (or the open of an
  `Http.Stream`) before it is sent when less
  than `ms` milliseconds are left before the deadline (`Timeout`, domain
  `"http"`, code `"DeadlineTooShort"`, not retryable). `HttpRequest` has the
  new field `minRemaining : Int` (`0` in `defaultRequest`), so a request
  written as a full record literal adds `minRemaining = 0`
  (`docs/migration/v0.30.md`).
- `Std.Breaker`, a circuit breaker for calls to another service, written in
  Sky on `Std.Sync.Ref`. `Breaker.call breaker task` counts the failures
  `Error.isRetryable` accepts (a missed `Task.timeout` deadline included,
  and `callCounting` takes your own rule). `failures` of them within
  `windowMs` open it for `openForMs`. An open breaker refuses at once,
  without running the call, with an `Unavailable` error whose domain failure
  is `"breaker"` / `"Open"` and whose `Error.retryAfter` is the time until a
  trial call. Then `halfOpenProbes` trial calls run: one success closes it,
  one failure opens it again. `state`, `reset` and `isOpenRefusal` complete
  it. Its state lives in this process only and cannot be stored in a
  Sky.Live model.

### Fixed

- **`[E1012]` names v0.29.13 for a name new in v0.30.0.** A clash on a new
  name such as `Task.timeout` or `Live.routeParam` said "new since Sky
  v0.29.1", though every v0.29 release lacked it. The message now names
  v0.29.13, the release users upgrade from, and links
  `docs/migration/v0.30.md#new-stdlib-names`.
- Sky.Spa: a route-less `Std.App` app (`App.app` or `App.web` with no
  `App.withRoutes`) built for `web:app` answered an unknown path such as
  `/zz` with the file server's plain `404 page not found`, so the client
  never started. On Sky.Live the same path shows the app's view with 404. The
  backend's `/` catch-all now falls back to the page `/` serves (the server
  render, else the dist shell) with status 404. A missing asset, such as a
  stale `main.<hash>.wasm`, is still a plain 404, never HTML.
- Sky.Live: an app with no routes and a NotFound page (`App.withNotFound`
  and no `App.withRoutes`) had the NotFound page written into its model's
  `page` field on every request, whatever the field's type. A `page :
  String` field then held `()` and the view showed `{}`. With no routes the
  runtime owns no page type, so it now writes the `page` field only for an
  app with routes. An unknown path on a route-less app still answers 404
  with the app's view. The Sky.Spa client and its server render already
  wrote the field only for an app with routes.
- `Http.request` sent its request without the calling Task's context, so it
  carried neither the trace context nor any cancellation, and a call under a
  deadline ran on until the client timeout. It now carries the trace context
  and stops at a `Task.timeout` deadline. The end of the HTTP request that
  started the work still does not cancel it.
- `Http.Stream.open` sent its request with the calling Task's own context,
  so a stream opened inside a `Task.timeout` was cut the moment the open
  returned. The stream now keeps the trace context without that
  cancellation, and only `Http.Stream.close` (or the end of the stream)
  ends it.
- Sky.Live: an `html` patch on a `table`, `thead`, `tbody`, `tfoot` or `tr`
  kept no rows or cells. The client parsed the new markup inside a `div`,
  where the HTML parser drops table tags, so a table whose rows changed when
  a tab switched lost its rows, cells and roles. The patch now parses in a
  `template` element, as the `kids` patch does.
- Sky.Spa: a request without `X-Sky-Wire` lost the follow-up writes. The
  backend ran the follow-up Msgs of the server arm on the server and answered
  `spaFollow_ = "[]"`, but the answer held only the first arm's write-set. The
  answer now carries the merged write-set of the arm and all its follow-ups,
  and the request carries what the follow-ups read.
- A qualified type name was captured by a same-named local type. In a module
  that declares `type Route`, `List (App.Route Page)` was checked as the
  module's own `Route` (`Std.App` does not expose `Route`, so the checker fell
  back to the bare name). A qualified name now always names the type of the
  qualifier's module.
- A routed app whose route pages did not have the type of the model's `page`
  field passed `sky check` and built. The runtime writes the routed page into
  `model.page`, so every request on Sky.Live and on the `web:app` backend was
  a 500 (`reflect.Set: value of type string is not assignable to type
  main.Main_Route`). With a second custom type of the same shape the wrong
  write went unseen until the view's `case` panicked. The checker now ties
  the routes' page type to the model's `page` field at `App.withRoutes`, and
  a mismatch is `[E2001]`: "The app's pages have type `String` (from its
  routes, its NotFound page or its `withOnNavigate` function), but the
  model's `page` field has type `Route`". A model with no `page` field is
  unchanged. This closes the routed half of the route-less fix above. The
  check follows a routing helper that is generic in the model (each caller
  is checked), also when the helper is bound in a `let` (a function, a
  lambda, an alias or a record field, at any depth: each use of the let
  binding is checked with its own model), and covers the raw `Live.config`,
  `Spa.withRoutes` and `Spa.withNotFound`. The guarantee is a check on the
  served app: at each use of `App.run`, `App.serve` and the target runners
  (`runLive`, `runLiveWindow`, `runSpa`, `runTui`, `runCli`, `runWebview`),
  the app's page type is tied to its model's `page` field, and the model type
  must be known there. This tie is decided for each top-level function that
  serves an app, not for each app: a runner use is tied when its function
  reaches `App.withRoutes` or `App.withOnNavigate`, or when such a function
  uses it, so a route-less app served in such a function is tied too (see
  "⚠ Breaking changes"). A route-less app served from a function outside
  that set is not tied, also beside another entry, a module or an unused
  helper that sets routes. The type of the served app carries the routes' page
  type through every helper, so a helper of any shape is covered: one hidden
  in a user custom type, in a record field of one, or in another module (a
  helper in a custom type passed `sky check` and stopped at run time before).
  As defence in depth, the runtime
  no longer panics on every request when a page of the wrong type reaches
  it: Sky.Live, the Sky.Spa server render and the Sky.Spa client report the
  mismatch once, in Sky words (`[E2001] The routes give a page of type …`),
  stop the process, and never write the page. A page of one enum type is no longer converted
  silently into a field of another enum type.
- An app with a navigation function (`App.withOnNavigate`,
  `Live.withOnNavigate`, `Spa.withOnNavigate`) passed `sky check` when the
  function took a page of another type than the model's `page` field. The
  runtime gives that field to the function after each navigation, on
  Sky.Live, the Sky.Spa server render and the Sky.Spa client. With a record
  page every request was a 500 (`rt.Coerce: expected struct { Count int },
  got main.Main_Route_Detail_V`). With an `Int` or a `String` page the app
  used a wrong value. A route-less `Std.App` app was not checked at all,
  and the raw APIs tied only their routes and NotFound page. The checker now
  ties the function's argument to the model's `page` field at each
  `withOnNavigate`, and a served app that has a navigation function is
  checked as a routed one is.
- A project module under the `Sky.` or `Std.` root (`module Sky.Pages`) was
  checked as if it were the standard library, because the checker decided
  "stdlib" by the module name. A routing helper in such a module escaped the
  routed page check above: an app with `String` pages and a `Route` model
  passed `sky check`, built, and stopped at run time with `[E2001]`. A
  `coerce : Int -> any` in such a module also stayed an unchecked cast. The
  checker now decides it by origin: a module is the stdlib only when it is a
  file of `sky-stdlib/`. A project module is app code whatever its name, and
  it is checked like any other. This fix refuses no module name (the new
  `Std.Admission` and `Std.Breaker` names are in "Breaking changes").
- Sky.Spa: a routed `web:app` app with no server arm did not serve its deep
  routes. Its backend was static-only, so `GET /about` was the Go file
  server's plain 404 and `GET /` had no first paint. The backend now
  server-renders every route of a routed app (200, and the NotFound page with
  404 for an unknown path), whether or not an arm runs on the server.
- Sky.Spa: the client copy of a module kept a function named `update` that
  the app does not configure, but dropped the server helpers it calls. The
  split skipped every def named `update`, `init`, `view`, `subscriptions` or
  `main` in every module, so a module imported only for a type failed in the
  frontend with `Undefined name`. Only the app's configured entry points (and
  the entry's `main`) are skipped now. Any other def is tainted by the normal
  rule.
- Sky.Spa: when the backend leg of a `web:app` build failed, the build printed
  `could not hand the frontend's wasm name to the backend leg: Broken pipe`
  above the backend's real error. A backend that has already exited is now
  not reported as a separate handoff failure. The build shows only the
  backend's own error.
- An unqualified type name that no module declares was accepted. In
  `type alias R = { card : CardView }` with no `CardView` anywhere, the name
  became an opaque type: an unused alias compiled, and a used one failed with
  `type mismatch: CardView vs record` at a use site. `sky check` now reports
  `[E1001] Undefined name: CardView` at the name. A type that some module
  declares, or a kernel type such as `Dict`, is accepted as before. A test
  file's `main : Program` (no module declares `Program`) is now refused the
  same way: write `main : Task Error ()`.
- Sky.Spa: a second entry built the wrong backend, silently. `sky build
  src/Other.sky --target web:app` in a project that also has `src/Main.sky`
  wrote the generated entry as `module Main` at `src/Main.sky`, and then the
  copy of the project's own `Main` replaced it. The generated entry now keeps
  the entry's module name and path (`module Other`, `src/Other.sky`), the
  split never writes one file twice, and a project module named `Shared` (the
  name of the generated wire contract) is refused with a message.
- Sky.Spa split (`--target web:app`): three multi-module shapes that `sky
  check` accepted failed to build. A record alias of another module's record
  alias (`View.CardView = Store.CardView`) through a module with a server
  function failed with `[E2001] type mismatch: record vs CardView` (or
  `[E1016]` when both modules were copied): `Shared` copied the record and the
  module's client copy dropped its own declaration. Two modules that export
  one constructor (`P1.Matched`, `P2.Matched`) failed with `[E1012]` in
  `Shared`, which imported both `exposing (..)` and wrote the blank's
  constructor bare, and two wire records with one name (`P1.Refusal`,
  `P2.Refusal`) were refused. A pure module that names a type of a server
  module (`Wire.Card = { tag : Tags.Tag }`) made the import cycle `Wire ->
  Tags -> Shared -> Wire` (`[E1010]`), also through a chain of modules.
  `Shared` now copies only the types of the entry and of a module that
  imports one that imports `Shared`; it imports every other module under a
  generated alias (`import Store as SpaTy_Store_`) and every generated
  reference to a type, constructor or codec of another module is qualified.
  A cycle the copy set cannot avoid is refused with the import path.
- `Json.Encode.encode` of a value JSON cannot hold (a NaN or infinite
  `Float`) failed with Go's own text, which named a Go runtime type and
  changed with the Go release (`json: error calling MarshalJSON for type
  rt.jsonOrderedObject: json: unsupported value: NaN` on Go 1.26,
  `*rt.jsonOrderedObject` on Go 1.27). The `JsonEncodeFailure` now says
  `the Float NaN has no JSON form` (or `+Inf`, `-Inf`, or `the value refers
  to itself (a cycle)`) on every Go release. The class is unchanged.
- `Process.close` on macOS 27 left a descendant running when it had left
  the child's session, double-forked and run an Apple program (`sleep`,
  `sh`, `perl`, …). macOS 27 no longer shows the environment of an Apple
  program to another process, so the tree cookie could not be read. Close
  now also finds a descendant by the child's stdout or stderr pipe, or its
  PTY, that the descendant still holds.

## v0.29.13 — your own CSS wins over the base reset (2026-11-17)

### Fixed

- The base CSS reset that every Sky.Live, Sky.Spa and desktop page carries
  overrode an app's own stylesheet (#328). It was unlayered and came after the
  app's `<head>` content, so it beat any CSS in a cascade layer and any
  unlayered rule of equal specificity in the head. A shared design system
  that styles plain `h2`, `p` or `button` lost its sizes and spacing. The
  visual reset is now in the cascade layer `sky-reset` and is the first
  stylesheet in `<head>`, so any app CSS wins over it, layered or not. Name it
  in your layer order with `@layer sky-reset, …;` to place it explicitly.
- The reset set `font-family` and `line-height` on `<body>`, which stopped a
  design that sets its typography on `<html>` from reaching the page. Those
  defaults are now on `<html>`. A page that sets no font looks the same.
- The runtime layout rules (the flex column on `<body>`, the `#sky-root` /
  `#app` mount, the Sky.Spa loading overlay) stay outside the layer. `Std.Ui`
  views are unchanged, as they use inline styles. An app that patched the
  reset with JavaScript can remove that code.

## v0.29.12 — a pseudo-class rule on a textarea no longer shows as its text (2026-11-16)

### Fixed

- `Ui.onPseudo` (and `Background.hoverColor`, `Font.focusColor` and the other
  pseudo-class helpers) on an `Input.multiline` put the generated CSS inside
  the text box. The runtime wrote the rule as a `<style>` child of the
  element, and a `<textarea>` shows its children as its text, so the user saw
  `[sky-id="…"]:focus-visible { outline: … }` as the value (#326). The
  `<style>` now goes directly after any element whose children are its
  content or are dropped: `<textarea>`, `<title>`, `<select>`, `<option>`,
  `<optgroup>`, `<datalist>`, `<script>`, `<style>`, `<iframe>`,
  `<noscript>`, `<template>`, and the void elements as before. An `<option>`
  rule goes after its `<select>`. The fix covers all four style passes
  (pseudo-class, media query, transition, animation), on Sky.Live and the
  Sky.Spa client. No app change is needed. An app that kept pseudo-class
  rules off a textarea to avoid the bug can put them back.

## v0.29.11 — `Ui.html` takes an `Html msg`, and the example sweep runs one shard on stock macOS bash (2026-11-15)

### Migration: `Ui.html`

`Std.Ui.html` is `Html msg -> Element msg`. It was `any -> Element msg`, so
the compiler checked nothing inside the escape hatch: a raw node with an
argument missing, such as `Html.textarea [ Attr.name "lines" ]` with no
children list, is a function and not a node. It passed `sky check`, built,
and the view panicked when it rendered (`rt.Coerce: expected rt.SkyADT, got
func([]rt.SkyADT) rt.SkyADT`, "This dispatch's view panicked").

- A call that passes a complete `Html msg` compiles as before. Every use in
  the stdlib, the examples and the bundled apps does.
- A call with an argument missing is now `[E2001]` at the call. Add the
  argument: `Ui.html (Html.textarea [ … ] [])`. `Html.input` takes one list,
  so `Ui.html (Html.input [ … ])` is complete.
- A call that passed another value must build an `Html msg` first, for
  example with `Html.node tag attrs children`.
- The message type is now checked too. A helper typed `Html Msg` (your own
  `Msg`) that a view typed `Element msg` wraps with `Ui.html` is `[E2001]` on
  that view ("the type annotation says `msg` can be any type, but this code
  uses it as `Msg`"). If the helper sends no message, type it `Html msg`. If
  it does, type the view `Element Msg`.

`docs/migration/v0.29.md` ("`Ui.html` takes an `Html msg` (v0.29.11)") has
the before and after.

### Added

- `tests/Std/UiHtmlTest.sky` pins that a complete raw node renders as itself,
  alone and inside a column; the reject corpus gains
  `ui_html_takes_html.sky`, the partial application that used to panic.

### Fixed

- `scripts/example-sweep.sh --shard` with an empty shard (more shards than
  examples) stopped with `_SHARDED[@]: unbound variable` on stock macOS bash
  3.2. Every expansion of the example list now allows an empty list, and
  `example_sweep_shards_are_total` passes on macOS.

## v0.29.10 — Std.Ui layout fixes, a 10-minute demo, a safer `sky init` .gitignore and an even Dict hash for long keys (2026-11-15)

### Migration: Std.Ui layout

An audit of the Std.Ui renderer fixed ten places where the CSS did not do
what the attribute says. Nothing stops compiling. A page can look different
where it used one of these. `docs/migration/v0.29.md` ("Std.Ui layout fixes
(v0.29.10)") lists each change with the one-line edit that keeps the old
look, and every edit works on v0.29.9 too.

- **`Ui.width (Ui.px n)` keeps its size in a row**, and `Ui.height (Ui.px n)`
  in a column or `el` (`flex-shrink: 0`, as in elm-ui). A crowded row no
  longer squashes an avatar or an icon. A row that fitted a phone only
  because its px boxes squashed now overflows: write `Ui.width (Ui.fill |>
  Ui.maximum n)` for a box that may give way.
- **`centerY`, `alignTop` and `alignBottom` on a child of an `el`, a button or
  a `textColumn` move it vertically.** Before, they moved it sideways
  (`centerY` centred it horizontally). Add `Ui.centerX` where the horizontal
  centring was wanted. A button's label is now centred both ways.

### Fixed

- **Nearby elements** (`inFront`, `behindContent`, `above`, `below`,
  `onLeft`, `onRight`): `alignRight` and `centerX` on the nearby element move
  it. An `inFront` element without `height fill` is as tall as its content.
- **`Ui.grid`** aligns its children and its own content on the grid axes
  (`justify-self` / `align-self`, `justify-items` / `align-items`). A
  `height fill` child no longer makes the grid grow in its parent.
- **A `height fill` child of a row with `centerY`, `alignTop` or
  `alignBottom`** fills the row.
- **A labelled single-line `Input.*`** with a layout attribute is one line
  tall. Before, it got an implicit height fill and could stretch its form.
- **`Ui.shrink`** is `fit-content`, so shrink text wraps in a narrow space
  (it was `max-content`, which ran off a phone).
- **`Ui.spacing` on a `Ui.paragraph`** sets the space between lines, as in
  elm-ui (it did nothing).
- **`Border.shadow` with `Border.innerShadow` or `Border.glow`** shows every
  shadow (only the last showed).
- **A `Dict` with long keys keeps an even trie under every hash seed.** For
  about one seed in 150, keys longer than 16 bytes clustered on the trie's
  prefixes. Each long-key hash is now mixed once more after `maphash`. A
  test checks 256 seeds on every run.
- **`sky init` writes a `.gitignore` that also lists `.skyapp/`, `.split/`,
  `.env.local` and `.env.*.local`.** `sky doctor` has a new check,
  `gitignore-secrets`, that asks git whether `.sky/console-token` or `.env`
  would be committed. The dev console warns once when it writes a new
  `.sky/console-token` in a git work tree that does not ignore `.sky/`.

### Added

- **`examples/77-demo-expenses`**: a team expenses app (Sky.Live, Std.Ui,
  SQLite, Std.Money, live sync, a JSON API) with a 15-minute talk
  (`TALK.md`), ten slides (`slides.md`) and a live demo script (`DEMO.md`)
  for showing Sky to a team.

## v0.29.9 — generated typed codecs, a 3 MB saved-model cap, plain Dict Int keys, and the web:app first-paint fix (2026-11-11)

### Changed

- **A Sky.Spa client saves a model of up to 3,000,000 bytes (was
  1,500,000).** The smallest per-origin `localStorage` limit measured in
  WebKit, Firefox and Chromium is 5,241,856 characters, so the cap still
  leaves at least 42% of it for the origin's other keys. A larger model is not
  saved, as before.
- **`Codec.auto` and `Codec.autoCamel` use compiler-generated typed codecs.**
  For a record whose fields are `Bool`, `Int`, `Float`, `String`, an enum, a
  record, `Maybe`, `List`, `Dict String` or `Dict Int` (any depth), the
  compiler now emits an encoder and a decoder with no reflection, and
  `Codec.toJson` writes the JSON in one pass. The JSON text, the decoded
  value and every decode error are the same as before (a differential test
  and a fuzz target compare them with the reflective path). Other records
  keep the reflective path. See the perf numbers in
  `docs/perf/runs/auto-codec-20261110/README.md`.

### Fixed

- **A refused browser write no longer goes unnoticed.** When `localStorage`
  refuses the saved model (a full quota, a disabled storage), the client
  keeps the copy saved before, writes one `console.warn` for the page, counts
  it as `sky_spa_persist_write_failures_total` (`reason` = `quota` or
  `other`), and does not try a model of that size or larger again until a
  smaller one is saved. Before, the error was swallowed. The update always
  runs.
- **`Codec.auto` writes a `Dict Int` key as its decimal.** A `Dict Int v`
  field is written `{"10":"ten"}`, not the runtime's internal key
  `{"\u0001i10":"ten"}`, on the generated and the reflective path (same
  bytes, keys in byte-wise order as before). A `Float`, `Char` or `Bool` key
  is written as its plain text too. Round trips worked before, but any other
  JSON reader saw a wrong key. Old data still decodes: the decoder reads the
  plain form and the internal form that v0.29.8 and earlier wrote, so a saved
  Sky.Spa model, an `App.withDurable` snapshot or a stored row from before
  the upgrade reads as it did. Either way the decoded Dict holds keys of its
  own type at every depth (a field, a `List`, a `Maybe`, a tuple, a custom
  type's payload): the compiler now writes each Dict's key type into the
  declared type the codec reads (`rt.SkyDict[@i:V]`), so a helper written over
  `Dict k v` gets an `Int` key back, never a `String`.
- **A `--target web:app` build no longer fails with `Undefined name` in the
  first-paint model codec.** The split copied the text of `init`'s returned
  model into the client entry, where a `let` binding around it, `init`'s
  argument and a private binding of a sibling module that declares `init`
  named nothing (`examples/19-skyforum`: `seedComments`). The codec now reads
  the model `init ()` returns.
- **Closing a child process ends a descendant that is starting a program.**
  `Process.close` (and a session or exit that ends a child) finds the child's
  descendants partly by a value in their environment. A descendant read while
  it was in `execve` could show an empty or cut-off environment, and the
  sweep then stopped with it still running. Such a read now counts as
  unknown, and the sweep reads that process again in its next round.
- **A `Codec.auto` decode of a `Dict` with several bad entries reports the
  same error every time.** The entries are now read in key order. Before,
  which bad entry was named depended on Go's map order.

## v0.29.8 — sky install prepares the whole Go module graph, so a build after it needs no network (2026-11-10)

### Fixed

- **After `sky install`, `sky build` needs no network.** `sky install`
  resolved a project's Go dependencies without the runtime's packages present,
  so it did not download a module the runtime imports when a dependency raised
  its version (a newer `google.golang.org/api` raises
  `go.opentelemetry.io/proto/otlp`), and a `"latest"` spec re-resolved on every
  build. An offline build after an install (a `file://` or `off` `GOPROXY`, an
  air-gapped host) then failed with `reading …/otlp/@v/v1.11.0.zip: no such
  file or directory`. `sky install` and `sky update` now compose the build's
  module graph (runtime requirements plus every Go dependency), download every
  module a build compiles for the host and for `js/wasm`, and keep it in
  `sky-out/.sky-gograph/`. Every build leg (Sky.Live, Std.App targets, the
  Sky.Spa backend and wasm client) starts from that graph, and a `"latest"` or
  branch spec takes the version the install resolved until the next `sky
  install` / `sky update` (`docs/tooling/cli.md`, `sky install`).

## v0.29.7 — input made before the page is live reaches update; split code owns its import names (2026-11-10)

### Fixed

- **Input made before the client is live always reaches `update`, on Sky.Spa
  and Sky.Live.** A person (or autofill, a password manager) can type into a
  server-rendered page before its client runs.
  - Sky.Spa recorded that text from `input` and `change` events only while
    `<html data-sky-hydrating>` was set. Text typed after the 12 s safety net
    removed the marker (a slow start), or set with no event (autofill), was
    lost: the first paint set the field back to the model's value and no
    `update` ran. A checkbox or a radio changed by keyboard stayed ticked, but
    its Msg never ran, because Std.Ui binds it to `click`.
  - Sky.Live sent nothing that was typed before its script ran.
  - Now both clients read, when they start, every form control whose state
    differs from what the server rendered (`defaultValue`, `defaultChecked`,
    `defaultSelected`), keep that state, and give it to the app: a text field
    or a select gets its `input` and `change` events, a checkbox or a radio a
    click (`runtime-go/rt/spa_pretyped.go`, `live_client_asset.go`). A control
    the person did not change sends nothing. This reads state, not events, so
    it does not depend on when or how the input arrived.
  - **Sky.Spa: the page reports ready only when it is.** `data-sky-hydrating`
    used to go before the client had given the app the early input, so a
    person or a test that waited for it could read a field the app had not yet
    updated. It now goes after that step. A test that waits for
    `html:not([data-sky-hydrating])` reads an up-to-date page.
  - The boot loader no longer records typed text. It still holds a form
    submitted during hydration and submits it through the app.
- **A `web:app` build no longer fails when the app has its own module named
  like a framework module.** An app with a project module `Server` (or
  `Codec`, `Error`, `System`) passed `sky check`, but `sky build --target
  web:app` failed with "Server has no member record": the Sky.Spa split added
  `import Sky.Http.Server as Server` next to the app's own `import Server`. An
  app that imported a framework module under another alias (`import
  Sky.Http.Server as Http`, `import Sky.Core.Task as T`) failed the same way,
  because the split then added no import for its own code. The code the split
  generates now names every framework module through an alias it reserves
  (`SpaServer_`, `SpaCodec_`, `SpaTask_`, …), and the app's imports stay as
  written. An app that uses one of those reserved names itself is refused
  with a message that names it. A codec the split copies into `Shared` from a
  module with a server effect now keeps that module's own import names (an
  `import Std.Codec as C` codec failed with "Undefined name: C.object"). The
  `Std.App` client synthesis imports `Std.Spa as Spa`, `Sky.Core.List as List`
  and `Sky.Core.Task as Task` even when the entry uses other aliases, and
  refuses an entry whose own module or alias already takes one of those
  names.

## v0.29.6 — faster large-model encoding, a record of functions in Just, a leaving gate during boot (2026-11-09)

### Fixed

- **A record of functions in `Just`, `Ok` or `Err` failed `go build`.** With
  `type alias Wiring model = { restore : String -> Maybe model, persist :
  model -> String }` and a field `wiring : Maybe (Wiring model)`,
  `{ cfg | wiring = Just { restore = r, persist = p } }` passed `sky check`
  and failed with `cannot use struct{Persist any; Restore any}{…} as
  Main_Wiring_R[any] value in argument to rt.Just[Main_Wiring_R[any]]`. The
  record was built as an untyped struct. It is now built as the
  `Wiring` record, so the program builds and runs. The same holds for `Ok`
  and `Err`, for a record built in a function with no annotation, and for two
  modules that declare the same record alias. (`rust/crates/lower/src/lower.rs`,
  `rust/crates/lower/src/goty.rs`; `codegen_generic_fn_record_literal_flow.rs`,
  build and run, 25 shapes; corpus stratum `generic_fn_record_slot`, 48 cases,
  6 of which failed before; pinned repro
  `corpus/repro/generic-fn-record-in-maybe.sky`.)
- A Sky.Spa page that a navigation leaves while its client is still starting
  sends no request and raises no page error. The leaving-page rule of v0.29.5
  started only once the wasm client ran, so a link followed during the load
  still let the first server call (`SpaInit_`) start on the unloading page,
  which WebKit reports as "Fetch API cannot load ... due to access control
  checks". The boot loader now listens for `beforeunload` before the wasm
  starts and the client takes that state when it starts. A wasm download that
  WebKit cancels for the navigation is no longer a page error ("Load failed");
  if the page stays, the loader starts the client again. On Sky.Spa and
  Sky.Live only a back/forward cache restore ends the leaving time early, not
  the first `pageshow` of a load, which can come after the navigation started.
- `examples/11-fyne-stopwatch` is a working stopwatch again (#51). It showed
  only a label: its Go helper was no longer called. The helper is now a local
  Go module, `stopwatch/`, added with `sky add ./stopwatch`, and `Main.sky`
  puts its display and its Start / Pause and Reset buttons in the window. A
  headless test with Fyne's test driver checks the widgets and the clock.

### Performance

- `Json.Encode.encode`, `Codec.toJson` of a `Codec.auto` value, the Sky.Spa
  saved model, the SSR seed and the server-call answers write their JSON in
  one pass. Before, every nested object was encoded on its own and then
  scanned again by each enclosing level. The bytes are the same as before for
  every value, including HTML escaping, U+2028 and U+2029, invalid UTF-8 and
  the float format. A value that cannot be JSON (a NaN or infinite `Float`)
  still fails as the classified `JsonEncodeFailure`, with the same message.
- A Sky.Spa client no longer builds bytes it cannot store. A Model field the
  compiler cannot prove plain (such as a `Json.Value`) is walked, not written,
  when it is excluded from the saved model, when only the previous Model's
  sign-out check needs it, and when the saved model is already over the
  1.5 MB limit. Every encoder effect and failure still happens, in the same
  order.
- A Sky.Spa client whose model encoder the runtime cannot look inside (for
  example a `withClientCrypto` app) parses the encoded model once per message
  instead of up to four times, and reuses the previous message's parse for the
  sign-out check. The saved bytes, the identity rules and the sign-out
  behaviour are unchanged.

## v0.29.5 — a page that is leaving sends no request (2026-11-08)

### Fixed

- A Sky.Spa client no longer starts a request on a page that is leaving.
  WebKit (Safari) cancels every request in flight when a navigation starts
  (a link to a server page, a typed address, `location.assign`). The client
  then re-sent the cancelled RPC after its back-off, from the unloading page,
  and WebKit refused it and reported "Fetch API cannot load … due to access
  control checks" as a page error. From `beforeunload` the page now counts as
  leaving for 10 s and starts no attempt, new or re-sent. If the page goes
  away, nothing was sent. If it stays (a download, a 204 answer), the request
  goes on when the window ends, or at once on `pageshow`.
- The Sky.Live client holds its event re-sends the same way: a re-sent
  `/_sky/event` POST waits while the page is leaving, and `pageshow` ends the
  leaving window.

### Migration from v0.29.4

No application source or database change is required. Rebuild and redeploy
the server and client assets together with Sky 0.29.5.

## v0.29.4 — browser fetch exceptions return classified errors (2026-11-08)

### Fixed

- A Sky.Spa server branch whose navigation uses a value the server computed
  (`Ok f -> ( model, Nav.pushUrl ("/forms/" ++ f.id) )`) no longer breaks the
  build with `Undefined name` in the generated client. The server now evaluates
  the command of the outcome it took, and the answer carries `Nav.pushUrl`,
  `Nav.replaceUrl` and `Nav.clearFragment` back with the returned scrolls (the
  wire is version 2). The client runs them after the answer renders, as Sky.Live
  does. Before, the split copied the navigation source into the client and ran
  it when the request was sent, so it could also navigate before an `Err`
  branch or a refused guard decided not to. A server branch that navigates now
  holds later Msgs until it answers. A navigation in a client branch is
  unchanged, and an app with no server navigation keeps its wire.

- Serverless Msg logs escape metadata and error descriptions as JSON, preserving single-line records and existing field types.

- A browser can throw synchronously when starting a fetch, before returning a
  Promise. Sky now returns a classified `Network` error through the Task
  boundary and releases the attempt's timeout and callbacks. Successful fetches
  and rejected Promises retain their behavior. A malformed fetch return value
  still produces a visible programming fault while releasing these resources.
- Promise rejection descriptions handle strings, numbers and booleans without
  reading object properties from them. A rejection object's throwing getter or
  method, or missing/non-callable `toString`, produces a fixed safe description
  and a classified `Network` error. Getters and methods are not retried while
  describing the failure.

- Sky.Live message logging treats a model hash cut off by its cooperative
  budget or depth limit as unknown, so an incomplete comparison cannot
  suppress a log as unchanged. Pointer/interface cycles also stop as unknown.
  Complete hashes keep their existing observational fingerprint behavior;
  this is not a collision-free comparison of opaque values.

### Migration from v0.29.3

No application source or database schema changes are required. Rebuild and
redeploy the server and client assets together with Sky 0.29.4. Reload existing
open tabs to load the rebuilt client.

## v0.29.3 — faster SPA updates and typed post-render scrolling (2026-11-07)

### Improved

- SPA updates reuse unchanged immutable data, prepared codec metadata, encodings
  and view results where safe. Record duplicate-key validation caches bounded
  facts about canonical Go types. Unsupported cases keep the reference path;
  effect order, persistence and results retain their existing semantics. Work
  that changes or produces a large collection can still scale with its size.

### Added

- `Std.Nav.scrollToTop`, `scrollIntoView` and `scrollIntoViewIfNeeded` scroll
  after the corresponding DOM commit, including server answers and initial
  mount. Live and SPA share nearest-container geometry, scroll margin/padding
  and instant motion. Missing or hidden targets are no-ops; the conditional
  command leaves an already visible target top alone. Non-DOM targets emit no
  application message. Superseded renders and navigation cannot replay an
  older returned scroll command.
- The tested WebKit build can refuse native body scrolling after a dynamic
  root-overflow ownership change. The runtime reports `ScrollFailure` and
  preserves outer scroll positions instead of changing the layout.

### Fixed

- SPA init planning recognises direct stdlib kernel aliases, so server effects
  such as `File.readFile` stay on the server even without an app helper.
- Browser-test caches are qualified by platform metadata, preventing a WebKit
  binary from being restored onto an incompatible Linux distribution.

### Migration from v0.29.2

No application source or database schema migration is required. Rebuild the
server and client assets with the same Sky version and deploy them together.
Reload an older open tab if its RPC protocol is refused after deployment. To
scroll within a multi-step flow, return `Nav.scrollIntoView "part-top"` from
`update` and give the target element the id `part-top`; no application script
is needed. See [Std.App](docs/skyapp/overview.md) for the complete example.

## v0.29.2 — `sky run` hands every app its embedded database (2026-11-01)

- Numeric polymorphism now selects Int or Float representation before literals
  and arithmetic run, including local functions, recursive calls, higher-order
  calls and memoised values. This fixes precision errors that result conversion
  could not repair.
- Partial application evaluates supplied arguments once. Functions that return
  functions preserve each application stage, and closures keep captured values
  when their caller proceeds through a tail-recursive loop.
- Inferred bounds follow forward function references through the full helper
  chain. Mutually recursive unannotated functions share their types before
  generalisation, so invalid infinite recursive types are rejected.
- Typed callback bodies keep their known types across generic function slots,
  preserving direct field access and typed folds without extra runtime narrowing.

A patch release for v0.29.1. `sky run` and `sky watch` now start the embedded
PostgreSQL cluster and pass its address to a `Std.App` app and a Sky.Spa app,
as they already did for a plain app. `sky db check` compares a live database
with the code, `Std.Codec` gets exact decimal columns, and `Std.Money` returns
a `Result` wherever two currencies can differ. Every type variable in an
annotation is now checked: a body that pins one to a type, which turned a
`String` into an `Int` and crashed at run time, is a compile error. See
Breaking and Migration.

### Added

- **`Codec.writeChecks` and `Codec.problems`.** `writeChecks` lists the fields of a
  record codec that are partial (their encoder can write a value their own
  reader refuses), with the check `Std.Db.Store` runs on a write. It is
  derived from the codec tree: `Codec.decimal`, `moneyIn`, `moneyObject`,
  `isoCurrency`, `enum`, `taggedUnion` and a `Codec.auto` Decimal or Money
  field, at any depth (see Fixed). `problems` lists what is wrong with a codec
  as built (an `autoWith` key that names no field or two keys naming one
  column, a `moneyIn` code that is not a currency code, one enum name, union
  tag or object key used twice); `Store.fromCodec` refuses a store whose codec
  has one.
- **Exact decimal columns: `Codec.decimal` and `Codec.moneyIn`.** A new column
  kind, `CDecimal`: plain `NUMERIC` on PostgreSQL, `TEXT` holding the canonical
  decimal on SQLite. `Std.Db.Store` compares, orders, sums (`sumAs`) and takes
  `minAs` / `maxAs` of it exactly on both: on SQLite through the `sky_decimal`
  collation and the `sky_decimal_sum` aggregate the runtime registers. It takes
  `SqlDecimal` and `SqlInt` (a condition also takes decimal text, so
  `findBy "12.30"` matches 12.3) and refuses `SqlFloat`, `SqlMoney`, `adjust`,
  `addExcluded`, `keepMin` / `keepMax` and text matches before any statement.
  `Store.defaultDecimal` gives a default; a required decimal column added to a
  table with rows defaults to `'0'` (`Store.migrate` and `sky db migrate
  --gen` agree). `Codec.moneyIn GBP` stores one currency in such a column (a
  Money in another currency is refused, never relabelled), `Codec.moneyObject`
  is the `{"amount","currency"}` JSON in a JSON column, and `Codec.isoCurrency`
  is the code string. A `Codec.auto` Decimal or Money field keeps its JSON-text
  column, so no existing table changes. To move such a field to
  `Codec.decimal` or `Codec.moneyIn`, convert the column first: `Store.migrate`
  and `Store.pushProject` refuse a decimal field on a column that holds the
  JSON text (any non-`NUMERIC` column on PostgreSQL; on SQLite, a row that
  still holds `"9.5"` or `{"amount":…}`), naming `table.column` and the
  statement that converts it, because a text column orders `"10"` before
  `"9.5"` and new writes would mix two spellings (docs/skydb/overview.md,
  "Decimal columns").
- **`Std.Money` follows one rule.** Every operation that combines two Money
  values by arithmetic or by order returns `Result Error _`: `add`, `sub`,
  `sum`, `compare`, `lt`, `lte`, `gt` and `gte`. Two different currencies are
  an `Err` (kind `InvalidInput`) naming both, never a value and never a crash.
  `eq` / `neq` stay plain `Bool`. Exchange rates are an explicit value:
  `Money.rates [ ( USD, EUR, r ) ]`, read with `Money.rate`, used by
  `Money.convert rates to m` (the `Money.Rates` type).
  `Money.currencyFromCode : String -> Maybe Currency` reads a code under the
  strict decoders' grammar, and `Money.eqCurrency` compares two currencies by
  code. See the Migration
  section.
- **`sky check` warns about an unknown Store column name.** A literal column
  name given to a Store builder (`primaryKey`, `unique`, `index`, `uniqueOn`,
  `uniqueWhere`, …), to `Store.findBy`, or to `orderAsc` / `orderDesc` / a
  `where_` condition on a `Store.query` chain, that the store's codec does not
  have, is a compile-time warning with the column list and a did-you-mean. At
  run time it makes every verb on the store fail. The lint speaks only when
  the source shows the codec's columns, and never for a declared external
  column (docs/skydb/overview.md).
- **`Canvas.pasteExact` moves pixels exactly.** `Std.Image.Canvas.pasteExact x
  y bytes canvas` puts an image's pixels in place of the canvas's, with no
  blending, and keeps each colour byte for byte. `paste` blends in
  premultiplied 8-bit RGBA, which moves a semi-transparent colour by up to 2
  from alpha 128 up (more below), so a test of such output could not compare
  bytes. A step drawn over the pixel later still shows.
- **`Codec.value`, a codec for a raw `Json.Value`.** The JSON as it is, both
  ways, in a JSON text column, so `Codec.object` (or an `autoWith` override)
  carries a `List Json.Value` (`Codec.list Codec.value`) or a
  `Dict String Json.Value` (`Codec.dict Codec.string Codec.value`), whatever
  the blank holds. Under `Codec.auto` such a field reads when the blank's list
  or dict holds one JSON value (`items = [ Json.Encode.null ]`); with no JSON
  value in the blank it is a builder problem (see Fixed).
- **`Store.noCond`**, the condition every row meets (the same as `and_ []`),
  and **`Store.defaultDecimal`** are exposed.
- **`sky db check`: does the live database match the code?** A read-only
  check on any DSN the app uses (a local cluster, `DATABASE_URL`,
  `<PREFIX>_DB_PATH`, a remote database), on PostgreSQL and SQLite. It
  compares every table of `db : Store.Project` (stores and `Std.Db.Schema`
  tables) with the database: tables, columns, types, `NOT NULL`, defaults,
  `UNIQUE` (column and multi-column constraints), the primary key, the serial
  key, and indexes (partial and unique ones included). An index a Store
  cannot declare (an expression, a collation, INCLUDE columns, …) is a
  notice.
  It reports each `db/migrations` file as applied, pending or edited. It
  prints a plain-words report and exits 1 on drift, for CI and pre-deploy
  gates. The live schema is read into the model `sky db migrate --gen`
  diffs, through the same diff, so the two cannot disagree.
  - `--sql` prints the SQL that makes the database match the code, and runs
    nothing. Safe steps are plain, rendered by the migration renderer. A type
    change, `NOT NULL` on existing rows and every drop are commented out with
    the reason. A PostgreSQL `INTEGER` column for an `Int` is accepted, with
    a notice and a commented `ALTER … TYPE BIGINT`.
  - `--sql --write` saves the safe steps as a migration file in
    `db/migrations` (the `--gen` format and ops) and updates
    `db/schema.json`. When the database is ahead of `db/schema.json` (an
    adopted table), the file also carries the `--gen` steps a fresh database
    needs, which change nothing on this one. It refuses while a migration is
    pending or edited.
  - `--code` lists the columns the code has no field for or reads as
    another type, and prints a record type alias, a `Codec.object` (one
    `Codec.field` per column, `Codec.decimal` for `NUMERIC`) and a `Store`
    (with a `Store.default…` builder for each column default) for each table
    the code has no Store for. An adopted stub passes `sky db check`. A column the Store cannot use
    (binary data, an SQL keyword, a quoted upper-case name on PostgreSQL)
    gets no field and a comment that says why; when a row cannot be written
    without it, the whole stub is a comment, so it never compiles into a
    store that fails at its first write.
  - A decimal field over a `TEXT` column (a `Codec.auto` Decimal or Money
    column) proposes the conversion that reads the JSON text, not
    `USING price::NUMERIC`, which fails on `"9.5"`. It never drops a
    currency: for a `Codec.moneyIn GBP` field it gives a check query that
    lists the rows in another currency first, and the conversion fails on
    such a row. A `Codec.decimal` field converts no Money object.
  - It writes nothing: the helper opens a SQLite file read-only (a missing
    file is refused with exit 2, not created), every PostgreSQL transaction
    is read-only, and no telemetry table is written. `sky db status` runs
    the same way.
- **`Std.Db.Migrate.inspectSchema`**, the read-only report behind `sky db check`
  and `sky db status`:
  the live tables, columns and indexes, and each migration's state against
  the ledger, as JSON. It never creates the ledger.

### Fixed

- **Adoption migrations replay safely.** `sky db check --write` creates tables
  before adding columns, and columns before indexes. It refuses snapshot
  repairs that cannot apply to both the live database and a fresh replay, and
  protects folded primary-key and UNIQUE constraint indexes from drops.
  An equivalent ordinary UNIQUE constraint satisfies a snapshot-only adoption
  index without creating a duplicate. Explicit named index operations retain
  their normal behaviour. SQLite primary keys with a collation or descending
  order retain their unsupported-index notices.
- **`Codec.auto` nested enum tuples.** Dict and native-map values retain their
  declared tuple element types when encoded, so enum names read back through
  JSON and Store. Codec safety checks traverse finite types beyond depth 64,
  with cycle detection for recursive types.

#### Data: codecs, `Std.Db.Store`, Decimal and Money

- **Every stdlib leaf read by `Codec.auto` gets its write check.** This includes
  `Currency` inside containers and tuples. An invalid currency code is refused
  before a write, so it cannot make later reads fail. A tuple containing a
  Decimal, Money or Currency now round-trips by its declared element types.
- **Arithmetic writes keep Int columns readable.** `Store.adjust` and
  `Store.addExcluded` refuse an overflowing sum on SQLite, as PostgreSQL does,
  and leave the original rows unchanged.
- **Decimal places never wrap to a smaller value.** Places and computed
  exponents outside -100000 to 100000 fail as `NumericOverflow`. This also
  bounds exponent-driven output allocation. `Money.allocate` below one part
  fails as `DivisionByZero`, and above 10000000 parts as `NumericOverflow`.
  See Migration for these newly loud failures.
- **A `Codec.auto` field of a custom type with data reads back exactly, or is
  refused.** `BoxM (Just 3)` read back as `BoxM (Just 0)`, `Fixed 12.5` as a
  broken Decimal, and a variant with a `List`, `Dict`, `Money` or enum payload
  wrote rows no read took back. The reader now decodes each variant's payload
  by its own type, strictly. A payload whose type the generated code does not
  keep inside a variant (a `Decimal`, `Money`, `Currency`, `Json.Value`, a type
  variable, or a nested anonymous record holding one of them) is a builder
  problem naming the field and the variant (`Codec.problems`; `Store.fromCodec`
  refuses the store), and its read is an `Err` (see Breaking).
- **A `Codec.auto` `Currency` field never read back.** It was written as a
  tagged object no reader rebuilt. It is now its code (`"GBP"`), as
  `Codec.isoCurrency` writes it; the old tagged form reads too.
- **An annotated `Codec.auto` with an empty `[]` or `Dict.empty` witness
  stored rows it could not read.** `cA : Codec RList` with `cA = Codec.auto {
  id = "", v = [] }` passed `[E2009]` but lowered the witness to `[]any`, so
  every read failed with "cannot decode kind interface". The witness now takes
  the annotation's types in the generated code. A `List Json.Value` or `Dict
  String Json.Value` field reads when its blank holds a JSON value (`[
  Json.Encode.null ]`); it was an `Err`. With no JSON value in the blank
  (`[]`, `Dict.empty`, a `Nothing` blank of a `Maybe Json.Value`, at any
  depth: a nested record, a tuple, a List of Lists), the field is a builder
  problem (`Codec.problems`; `Store.fromCodec` refuses the store). Before,
  `Codec.problems` was empty, the write was taken, and one row made every
  read of the table fail with "cannot decode kind interface" (seventh Judge).
- **Two `Codec.auto` fields that become one key** (`aB` and `a_b` are both
  `a_b`) overwrote each other with no error. It is a builder problem and a
  decode `Err`, in the record and in every record it holds: a nested record,
  a `List`, `Maybe` or `Dict` of records, a tuple and a variant's payload
  (the seventh Judge found `n = { aB, a_b }` written as `{"a_b":1,"a_b":2}`
  and read back as `2/2`). Under `Codec.autoCamel` the keys differ.
- **A `Just` written as null was stored as `Nothing`.** `Just Nothing` of a
  `Codec.maybe (Codec.maybe c)` or a `Maybe (Maybe a)` auto field, and `Just
  Json.Encode.null` of a `Codec.maybe Codec.value` or a `Maybe Json.Value`
  auto field, stored NULL and read back as `Nothing`. A `Std.Db.Store` write
  now refuses the row, naming the column, wherever the `Maybe` is: a `List`, a
  nested record, a tuple, a `Dict` value, a variant's payload or a `Maybe` of
  a variant (a `Dict` value and a variant's payload were not checked; the
  seventh Judge stored `Just Nothing` there and read back `Nothing`). `Codec.toJson` still writes `null`,
  and a stored NULL still reads as `Nothing`, so existing data reads as before.
- **`Store.updateFields`, `setFields` and `updateSet` with a `SqlDecimal` over
  1000 characters made the table unreadable.** The write check of a decimal
  column now applies the bound the column's reader applies, on both engines.
- **The SQLite conversion of a legacy Money column rounded a JSON-number
  amount.** `json_extract` returns a REAL, so `0.12345678901234567891` became
  `0.12345678901234568` and `12345678901234567890123` became
  `1.2345678901234568e+22`. The statement `Store.migrate` names now copies the
  number's JSON text, so the amount is exact. `Store.migrate` also refuses a
  SQLite decimal column that holds a value its reader refuses (a REAL, `1e3`),
  naming the values, instead of accepting a column every read then fails on.
- **`Decimal.toInt`, `Decimal.toMinor` and `Money.toMinor` wrapped round past
  the 64-bit Int range** (`Money.toMinor` of 10 ETH gave
  -8446744073709551616), and `Decimal.toFloat` of `1e400` gave an infinite
  Float. Each now fails as the classified `NumericOverflow` (see Breaking).
  The release candidate turned that into an unrecoverable `fatal error: stack
  overflow` (exit 2) that ended a server with every session: the kernel runs
  through `Ffi.callPure`, whose recover made the panic an `Err`, and
  `rt.AsInt` / `rt.AsFloat` then recursed on the `Err` without end. An Ffi
  boundary, and `Db.withTransaction` after its rollback, now re-raise a
  loud-by-design panic (`DivisionByZero`, `NumericOverflow`,
  `JsonEncodeFailure`), and no runtime narrowing (`AsInt`, `AsFloat`,
  `AsBool`, `AsList`, `AsMapT`, …) recurses on an `Err` or a `Nothing`.
  `Std.Ai.Train` keeps a cloud run's spend as a Decimal count of minor units,
  so a run priced in ETH is stopped by its budget past 9.22 ETH instead of
  failing; `cloud.json` writes `spentMinor` as a decimal string and still
  reads the number an older run wrote.
- **An `Err` or a `Nothing` that reached a value conversion was printed or
  dropped.** A stdlib kernel that panics with an unclassified message reaches
  a bare-typed caller through `Ffi.callPure` as an `Err`. `rt.AsString` then
  printed the container (`Decimal.toString` showed `{1 <nil> {0 Error [2
  {Ffi "Decimal_toString" panicked: …}]}}` and the app went on), and the
  list, dict, char and tuple conversions (`AsList`, `AsListT`, `AsMapAny`,
  `AsDict`, `AsRune`, `AsTuple2`, …) gave an empty value. Each now fails as
  the classified `CoerceFailure`, or as the loud class the `Err` carries
  (`NumericOverflow`, …): a 500 in a server, exit 1 in a CLI. `AsTuple2` and
  `AsTuple3` now unwrap an `Ok` or a `Just`; before, they read the
  container's own fields as the tuple.
- **`Money.allocate` lost the part of an amount below the minor unit.**
  `Money.allocate 3 (1.005 USD)` gave `[0.34, 0.33, 0.33]`, which sums to
  1.00. Such amounts come from `Money.mul`, `percentOf` and `convert`. The
  digits below the minor unit now go to the first part: `[0.345, 0.33,
  0.33]`. Every other part is still a whole number of minor units, as even as
  possible. The parts always sum exactly to the amount. The defect was in
  v0.29.1 too.
  `Std.Ai` no longer converts a cost through `toMinor` where it does not need
  an Int, and bounds the seconds a budget buys.
- **An `Err` from `Provider.cost` named `Money.add`.** It names
  `Provider.cost` and both currencies of the price book.
- **No codec writes a value it cannot read back, and a Store write never makes
  a table unreadable.** A codec could write a value its own reader refused,
  and one such row made every later read of the table fail. Earlier fixes
  closed one codec at a time (`Codec.moneyIn`); this closes the class. Each
  codec now states whether it is partial (its encoder can write a value its
  reader refuses), and a container (`maybe`, `list`, `dict`, `result`, `map`,
  a record, a union) is partial exactly when a codec inside it is, so a new
  partial codec is covered at every depth with no other change.
  `Std.Db.Store` runs each partial field's own reader on every write, in a
  scalar column as well as a JSON one, and refuses the row with the column
  and the reason. The partial codecs found by an audit of every codec, and
  what changed for each:
  - `Codec.enum` with a value not in its pairs wrote `""` (or another value's
    name, when `""` was one). It now writes `{"notInEnum": "<Constructor>"}`,
    which every reader refuses with the constructor named, and a Store write
    refuses it: `column "t.status" would hold a value its field's codec does
    not read (Codec.enum: the value Suspended is not one of the enum's values
    (active) …)`. Two values given one name are a builder problem.
  - A Decimal written out over 1000 characters: `Decimal.fromString "1e1500"`
    was `Ok`, and no decimal column, `Codec.decimal` or `Codec.auto` field
    read it back. `Decimal.fromString` now refuses a decimal whose canonical
    text is over 1000 characters (one bound, `decimalStrictMaxLen`, for the
    parse and every reader), and a computed one (`Decimal.mul` of two long
    ones) is refused by the write check of `Codec.decimal`, `Codec.moneyIn`,
    `Codec.moneyObject` and a `Codec.auto` Decimal or Money field, at any
    depth.
  - `Codec.moneyObject` with a currency code a reader refuses
    (`CurrencyRaw "zz"`) and `Codec.isoCurrency` with one (`CurrencyRaw "a
    b"`) were written and not read. Both are refused on a write.
  - `Codec.taggedUnion` is partial, since its encoder is your function (a
    tag no variant reads): each write runs its reader. Two variants given one
    tag are a builder problem, and so is one JSON key used by two fields of a
    `buildObject` record (its decoder already failed on every read).
  - A `Codec.auto` (or `autoWith`) field whose type holds a Decimal or a
    Money, in a field, a `List`, a `Maybe`, a `Dict` or a nested record, is
    checked with the auto reader of that field. A record without one does no
    check, so a plain `Codec.auto` store costs what it did.
  - A NaN or infinite `Float` (`Math.sqrt -1`) in a Float column was written:
    SQLite stores NaN as NULL and keeps an Infinity, PostgreSQL keeps both,
    and every later read of the table failed. The write now refuses it,
    naming the column (a JSON column refused it already).
  - Found by the new generative test: a JSON column read its numbers as
    float64, so an Int past 2^53 inside a `Codec.list Codec.int` read back as
    another Int, and `9223372036854775807` made the table unreadable. The
    column is now read as a decoder reads JSON text, with each number exact.
  The test that keeps the class closed builds every codec constructor and
  every combination up to depth 3, generates edge values for each (empty,
  `Nothing`, Unicode, 5000-character strings, the Int extremes, unlisted
  enum values, long decimals, each currency form, NaN), and checks through
  JSON and a real Store on SQLite and PostgreSQL that each value reads back
  equal or is refused, and that the table always reads.
- **A `Std.Db.Store` write never stores a JSON value its codec does not read
  back.** A `Codec.list (Codec.moneyIn GBP)` field holding a USD Money was
  written, and then every read of the table failed on that row. `insert`,
  `insertMany`, `upsert`, `upsertWith`, `insertReturning`, `update` and
  `updateWhere` now read each JSON column of the row with the codec first,
  and refuse the write with the column and the reason.
- **`Codec.autoWith` with two keys naming one column** (`"price_list"` and
  `"priceList"`, or one key twice) kept one override and dropped the other.
  It is a builder problem naming both keys, and the codec does not decode.
- **`Codec.autoWith` ignored a key that named the record field.**
  `Codec.autoWith [ ( "priceList", … ) ] blank` matched no column (the column
  is `price_list`), so the override was dropped with no error. A key is now
  the column or the record field, and a key that names neither is an error
  naming the keys it takes: the codec's decoder fails, and `Store.fromCodec`
  refuses the store.
- **`Codec.autoWith` with a `Codec.moneyIn` override made a JSON text
  column** (a regression in this release). An override's column type goes
  through its kind (`decimal|money=GBP`, `decimal?|money=GBP`) and back, and
  only a bare `decimal` was read back, so the documented
  `Codec.autoWith [ ( "cost", Codec.moneyIn GBP ) ] blank` gave `CBlob`:
  `orderAsc "cost"` ordered `"10"` before `"9.5"`, a USD Money was written
  into the GBP column, and a `Maybe` override made a `NOT NULL` column. Every
  kind now maps back to the same `ColType`, a `Maybe` of each included. A
  conformance matrix covers each new codec (`decimal`, `moneyIn`,
  `moneyObject`, `isoCurrency`, `value`) as an object field, an `autoWith`
  override, a `Maybe` of each and a `Codec.list` of each, on SQLite and
  PostgreSQL: shape, column type, round trip, order and the refusal of
  another currency.
- **`Codec.moneyIn` lost its currency for `USDT`, `USDC` and any
  `CurrencyRaw` code** (a regression in this release). The runtime read only
  a three-letter `[A-Z]{3}` code from the column, so a `Codec.moneyIn USDT`
  column was taken for a `Codec.decimal` one, and `Store.migrate`'s refusal
  told the user to use the `Codec.moneyIn` they already used. The runtime and
  `sky db check` now read the grammar `Money.currencyFromCode` reads: 3 to 10
  ASCII letters or digits. `Codec.moneyIn` reads its own code the same way, so
  `Codec.moneyIn (CurrencyRaw "gbp")` is `Codec.moneyIn GBP` and takes a GBP
  Money. A code that is not a currency code is a `Store.fromCodec` builder
  problem naming it.
- **The write check made `Store.insertMany` slower** (a regression in this
  release). Each JSON column of each row was encoded to
  text, parsed back, and decoded inside the codec's zero record, twice. A
  codec now knows which of its fields are partial (see the first entry), and
  a write checks only those, once per row, on the encoded value in memory. A
  store without such a field (a `Codec.auto` record of plain fields included)
  does no check at all. Every refusal stays (insert, insertMany,
  upsert, upsertWith, insertReturning, insertOrIgnore, update, updateWhere).
- **`Store.insertMany` failed above the engine's bound-parameter limit.**
  It wrote every row in one `INSERT`, so 10,000 rows of 4 columns failed on
  SQLite with "too many SQL variables" (its limit is 32,766) and 20,000 rows
  of 5 columns on PostgreSQL (65,535). The insert is now split by the limit
  into several statements in one transaction (the caller's own inside
  `Db.withTransaction`), so it stays all-or-nothing.
- **`Store.inList` failed on a long list.** One parameter per value stopped
  at the engine's limit on the parameters of one statement: on SQLite a list
  over 32,766 values failed with "too many SQL variables", and on a
  PostgreSQL connection that uses pgx's extended protocol a list over 65,535
  failed with "extended protocol limited to 65535 parameters" (the app pool's
  simple protocol inlines the values and had no limit). A condition is one
  statement, so it cannot be split. A list over 1,000 values now has ONE
  placeholder, marked with its count (`/*sky-list:N*/`), and the runtime
  binds its N values as one parameter just before the statement runs:
  PostgreSQL `col = ANY(?)` with the text of an array literal, which the
  server reads as an array of the column's type; SQLite
  `col IN (SELECT +value FROM json_each(?))` with a JSON array, where the
  unary `+` removes json_each's NUMERIC affinity so the column's affinity
  and its `sky_decimal` collation apply as they do to `IN (…)`. A Float
  column on SQLite reads each value as `m * pow(2, e)`, exact where SQLite's
  own reading of a decimal number is not (below about 1e-305), and a v0.28
  TEXT column of a nullable Bool or Float gets the text v0.28 wrote, as one
  value does. A list up to 1,000 values keeps `col IN (?, ?, …)`, so its SQL
  and plan do not change. `toSql` shows the mark and the N values, and that
  SQL runs unchanged through `Db.query`. The StoreQuery conformance suite
  checks the long form against `IN (?, …)` on every column kind on both
  engines (NULLs, duplicates, text case, decimals, booleans, a float near
  1e-308, an empty list), 40,000 and 70,000 values, and `toSql`.
- **On PostgreSQL an `Int` condition on a foreign `INTEGER` or `SMALLINT`
  column failed with "out of range"** for a value outside the column's range
  (`eq`, `lt`, `inList` of any length, `findBy`): the value is bound as text,
  which the server reads as the column's type. Each Int placeholder compared
  with a plain column now names it (`?/*sky-int:table|col*/`, and
  `?/*sky-list:N:int:table|col*/` for a long list), and the runtime reads the
  column's type from the catalogue (once per pool and table, cleared after a
  schema change) and casts the value to `BIGINT` on an `INTEGER` or
  `SMALLINT` column only, so an out-of-range value matches nothing, as SQL
  compares an integer with a wider one, and the column's index is still used.
  Every other column keeps the value as v0.29.1 bound it. An earlier
  candidate of this release cast every Int to `BIGINT`, which broke an `Int`
  field on a `TEXT` column ("operator does not exist: text = bigint", where
  v0.29.1 answered); the StoreQuery conformance suite and a PostgreSQL test
  now cover `TEXT`, `NUMERIC`, `INTEGER`, `SMALLINT`, `BIGINT` and a domain,
  short and long, on both protocols, with `EXPLAIN`. `toSql` shows the mark,
  and its SQL runs unchanged through `Db.query`.
- **`Store.setFields` refusals said `updateFields`,** `updateFieldsReturning`
  refusals said `updateFields`, and `copyIntoOrIgnore` refusals said
  `copyInto`. Each names the verb called.
- **Refusals from `upsertWith`, `insertReturning`, `insertOrIgnore` and
  `insertOrIgnoreOn` said `Store.insert:`.** Each now names its own verb.
- **A Store column named with an SQL keyword is refused with the reason.** The
  Store writes names unquoted (quoting would change how PostgreSQL folds an
  existing camelCase column), so a field named `order` failed at its first
  statement with "syntax error at or near order". A keyword of both engines
  (`order`, `select`, `group`, `from`, …) is now a Store builder problem, which
  every verb and `sky verify`'s stores step report; a keyword of one engine
  (`user` and `system_user` on PostgreSQL, `index` and `commit` on SQLite) is
  refused by `Store.migrate` and `Store.create` on that engine. On SQLite a
  name that fails in one position only is refused there only: `if` as a
  table name, `raise` as a column name. The lists are measured: tests run the
  Store's statements with every SQLite keyword and every PostgreSQL reserved
  keyword (`pg_get_keywords()`) in both positions. Map the field to another
  column with `Codec.field "sort_order" .order Codec.int`.
- **A Store JSON field on a binary column is refused, not misread.**
  `Schema.blob` makes `BYTEA` (`BLOB` on SQLite) through
  `Schema.createSchema`, and a `Std.Db.Store` reads and writes a JSON field
  (a list, a record, a custom type, a `Json.Value`) as text. A Store over such
  a table misread every row. `Store.migrate` and `Store.pushProject` now
  refuse it with an `Err` naming `table.column` and the fix. Both types stay:
  a `Schema.blob` column that `sky db push` makes `TEXT` is named once at
  WARN, and `sky verify`'s stores step names every `Schema.blob` column
  (docs/skydb/overview.md).
- **`Schema.int` is one column type on both creation paths.** On PostgreSQL
  `Schema.createSchema` made a 4-byte `INTEGER` and `Store.pushProject
  (Schema.toProject …)` (and `sky db push`) a `BIGINT`, so a fresh database
  differed with the path that made it. Both now make `BIGINT`, the size of a
  Sky `Int`: an `INTEGER` column fails with "integer out of range" above
  2,147,483,647. Neither path alters a column that exists, and `sky db migrate
  --gen` proposes no change: a table an older `createSchema` made keeps
  `INTEGER`. `Store.migrate` and `pushProject` treat it as a match and log a
  one-time WARN naming the column, with the `ALTER TABLE … ALTER COLUMN … TYPE
  BIGINT` that widens it. Widening stays your choice.
- **`Decimal.fromFloat` of a NaN or an infinite Float panicked unclassified**
  (shopspring's "Cannot create a Decimal from NaN"). It is now the classified
  `DivisionByZero`, as a Float division with no answer is.
- **A decoded currency matches its own `case` arm.** `Codec.auto` and
  `Db.Decode.money` built every named currency with the tag of `USD`, so a
  decoded `GBP` matched the `USD` arm of a `case` and printed as USD. Each
  currency now carries its own constructor.
- **`Codec.auto` Decimal and Money decode strictly.** A Decimal (and a Money
  amount) is read under `-?[0-9]+(\.[0-9]+)?`, at most 1000 characters. An
  exponent used to reach the decimal library, and `"1e2000000000"` in a request
  body made the process write out billions of digits (the test of it ran for
  five minutes). A Money with no `currency` was `CurrencyRaw ""` and is now an
  `Err`; `"gbp"` reads as GBP; an exact JSON number amount reads.
- **`Decimal.fromString` bounds its exponent.** It keeps the exponent grammar
  (`"1.5e3"` is 1500), but `"1e2000000000"` parsed at once and then took
  minutes to print or add (a decimal with exponent e has about |e| digits).
  Text over 1000 characters, or an exponent past 10000 either way, is now an
  `Err`. `Money.fromString` and a Decimal that reaches the runtime as text go
  through the same bound.
- **The JSON Schema of a `Codec.auto` Decimal or Money field is exact.** It was
  the open `{}`, so `Codec.toXml` wrote the JSON text `"12.34"` into the
  element. It is now a string with the decimal pattern, and the Money object.
- **`Db.Decode.money` reads both Money text forms strictly.** It reads
  `"USD 12.34"` (`SqlMoney`) and `"12.34 USD"` (`Money.formatWithCode`), the
  code in upper case, the amount under the strict grammar.
- **`Money.convert` through the inverse rate divides by it.** It multiplied
  by `1 / r` rounded to 16 places, so `Money.rates [ ( USD, EUR, 3 ) ]` made
  3 EUR into 0.9999999999999999 USD. It now divides by `r`: exact when the
  quotient ends within 16 decimal places, else rounded to 16, half away from
  zero.
- **The legacy Money refusal says what each engine does.** A Money object
  with no currency was named `{1 <nil>}`; it is `?`. The SQLite conversion
  leaves a Money object in another currency (or with none) as it is, and the
  store refuses the column again; the text said it "makes it fail", which is
  what the PostgreSQL conversion does. The text now says each, and the check
  query is named as listing rows with no currency too.
- **Every `Std.Money` `Err` names the operation called.** `Money.sum` over two
  currencies said "Money.add: …", and `Money.fromString` said
  "Decimal.fromString: …". They now say `Money.sum:` and
  `Money.fromString:`.
- **A removed `Std.Money` name used bare names its replacement.** After
  `import Std.Money exposing (..)`, a bare `setRate` or `sumOf` gave only
  "Undefined name"; it now names the replacement, as `Money.setRate` and
  `exposing (setRate)` do.

#### `sky db check`, `sky db status` and read-only mode

- **`sky db check` did not see a multi-column UNIQUE constraint.**
  `UNIQUE (tenant, name)` in a CREATE TABLE was skipped by the schema reader
  on SQLite and PostgreSQL, so the check said "matches" for code that left
  it out, reported "unique index ux_… is missing" for code that declared
  `Store.uniqueOn [ "tenant", "name" ]`, and `--sql --write` saved a
  second unique index. A UNIQUE constraint is now read as the index it is
  and matched to a declared `uniqueOn` by its columns; one the code leaves
  out is a difference that names the constraint (never a `DROP INDEX`), and
  the `--code` stub declares it with `Store.uniqueOn`.
- **`sky db check` did not compare the primary key.** A composite key read
  as its first column, so `PRIMARY KEY (a, b)` gave the stub
  `Store.primaryKey "a"` and the check passed, and a code key on another
  column than the database's was not reported either. On such a table a
  `Store.update` or `Store.delete` by `a` reaches every row with that `a`.
  The key is now compared (a composite key, a key on another column, no
  key), and the `--code` stub of a composite-key table is a comment that
  says why it is not a Store.
- **`sky db check` read an index its column list does not describe as a
  plain one.** On PostgreSQL an expression column was dropped from the list
  (`(lower(name), tenant)` became `(tenant)`, a stricter constraint) and an
  INCLUDE column added to it (a weaker one); on SQLite an expression column
  had an empty name and `UNIQUE (email COLLATE NOCASE)` became
  `Store.unique "email"`, which is case-sensitive. Each then "matched". The
  reader now says why such an index is not a column list (an expression, a
  collation or operator class of its own, DESC, INCLUDE columns, another
  index method, an exclusion constraint, or PostgreSQL's `NULLS NOT DISTINCT`).
  The latter rejects duplicate null keys that plain uniqueness permits. It
  remains an index with a notice, including a one-column UNIQUE constraint,
  rather than becoming a plain unique field in an adoption stub.
  Deferrable constraints and indexes that are not valid, ready and live
  also retain a notice, including an unsupported primary-key index.
  INCLUDE columns on a primary-key index are not reported as key columns.
  A PostgreSQL index that inherits a non-default column collation also
  retains its notice, including UNIQUE constraints and primary-key indexes.
  A Store cannot declare it, so the
  check gives a notice for it and the stub a comment; under a name the code
  also declares, it is a difference. A foreign key on another table no
  longer makes PostgreSQL's plain unique index read as a constraint.
- **`sky db check --sql --write` on an adopted table wrote a migration
  chain that could not build a fresh database.** The file held only the
  steps the live database needed, while `db/schema.json` recorded the whole
  code, so `sky db migrate` on a fresh database failed ("no such table") and
  `--gen` never wrote the CREATE TABLE. The file now also carries the steps
  `--gen` writes against `db/schema.json` (CREATE TABLE and CREATE INDEX,
  which are `IF NOT EXISTS` and change nothing on the live database), so
  both databases reach the code. A column the live database has and no
  migration adds is refused with the reason, and nothing is written.
- **An adopted `sky db check --code` stub failed `sky db check` on a table
  with a UNIQUE column or an index.** The stub declared neither, so the check
  reported each one ("the code does not declare it"). The stub now writes
  `Store.unique` for a single-column UNIQUE constraint or index, and
  `Store.indexNamed` / `Store.uniqueOnNamed` (new: `index` / `uniqueOn` under
  a name you give) for every other index under its live name, so the adopted
  stub matches. An index the Store cannot declare (a partial index, a unique
  index over a nullable column, one over a column the stub has no field for)
  is a comment in the stub that says so, and the check reports it.
- **A project with no tables made `sky db check` and `sky db migrate --gen`
  exit 2** ("the schema of `db` is not readable: invalid type: null, expected
  a sequence"). `db = Store.project []` dumped `"tables":null`. It now dumps
  `[]`, and every list `check` and `--gen` read takes a `null` as empty. This
  blocked adopting an existing database before the code had a Store.
- **The notice for a narrow PostgreSQL integer column said a SMALLINT holds
  values up to 2147483647.** It now gives each type's range: 16-bit values
  (at most 32767) for a SMALLINT, 32-bit values for an INTEGER, and the error
  PostgreSQL gives (`smallint out of range`), in `sky db check` and in
  `Store.migrate`'s notice.
- **An Int condition on a domain over a domain over INTEGER failed "out of
  range".** The Int cast resolved a domain one level only. It now follows the
  domain chain to its base type at any depth.

- **`sky db check` wrote beside a SQLite database in WAL mode.** `Db.connect`
  sets WAL mode, and a read-only open of a WAL database created `x.db-wal`
  and `x.db-shm`; in a directory it could not write, `sky db check` exited 2
  with "attempt to write a readonly database (1544)" and the advice of `sky
  db status`. With no `-wal` file beside it (no process has the database
  open, and every committed page is in the main file) the database is now
  read with `immutable=1`, which creates nothing; with one (a live process),
  through the `-wal` and `-shm` already there, so the check sees the running
  app's committed rows. A `-wal` file with no `-shm` file (a backup that
  copied the database and its `-wal` only) is refused with exit 2 and the
  fix: SQLite reads a `-wal` only through the `-shm` index, so a read-only
  open created `x.db-shm` (32 KB) beside the database, and in a read-only
  directory failed with "unable to open database file (14)" and no hint. The
  message names `sqlite3 x.db 'PRAGMA wal_checkpoint(TRUNCATE)'` (with no app
  running), or copying the `-shm` with it. The hint after a read-only refusal
  names the command that ran (`SKY_READ_ONLY_DB=check` or `=status`).
- **Read-only mode refused a plain SQLite path with parameters**
  (`w/x.db?_pragma=foreign_keys(1)`) that the app opens: it looked for a file
  named with the parameters. The path now ends at the first `?`, as the
  driver reads it, and the parameters are kept.
- **Read-only mode could write through a SQLite `file:` DSN.** `sky db
  status` and `sky db check` open the database read-only, but a DSN such as
  `SKY_DB_PATH="file:st.db?mode=rwc"` kept its own `mode`: `sky db status`
  created the file and ran writes, and `sky db check` created an empty
  database and exited 1. Read-only mode now replaces any `mode` with `ro` and
  adds `_pragma=query_only(1)`, so a write fails in SQLite twice over. A
  missing file is refused with exit 2 for every spelling (a plain path, a
  `file:` URI with or without parameters, `file://`). On PostgreSQL a DSN
  option such as `options=-c default_transaction_read_only=off` cannot turn
  the guard off (measured), and the connection now reads the setting back and
  refuses a session that is not read-only.
- **A read-only SQLite connection keeps `busy_timeout`.** With
  `SKY_READ_ONLY_DB=1` (`sky db check`, `sky db status`) the write PRAGMAs
  are skipped, and `busy_timeout` went with them, so a check against a
  database another process was writing failed at once with "database is
  locked". It is now set on every read-only connection.
- **`sky db check` runs the data check the app's `Store.migrate` runs.** On
  SQLite it said "up to date" (exit 0) for a `TEXT` column of `Codec.auto`
  Money JSON read by `Codec.moneyIn GBP`, which the app refused: only the
  column type was compared. It now calls the runtime's check
  (`Store.checkProjectData`) and reports each refusal as drift, with the
  runtime's text and its conversion SQL, on both engines.
- **An adopted `sky db check --code` stub passes `sky db check`.** The stub
  and the check read column types two ways. On SQLite a `TIMESTAMP`,
  `DATETIME`, `DATE`, `UUID`, `JSON` or `NUMERIC` column got a `Maybe Float`
  field: the stub failed on its first row stored as text ("is a Float, and
  the database holds \"2026-11-02 10:00:00\""), and the check reported the
  stub's own fields as type drift. On PostgreSQL a `timestamptz`,
  `timestamp`, `uuid`, `jsonb`, `date`, `interval` or array column got a
  `Maybe String` field that the check reported as drift, and a `DEFAULT 'x'`
  was left out and then reported. A date, time, UUID or JSON column is now a
  `String` field on SQLite (a `NUMERIC` one stays a `Float`), the check
  accepts a `String` field on any PostgreSQL column that is not a number, a
  boolean or binary data (the Store reads it as text, and the server casts
  the text it writes), and the stub declares each live default with
  `Store.defaultText` / `defaultInt` / `defaultFloat` / `defaultBool` /
  `defaultDecimal` / `defaultNow`. A default no builder can declare (an
  expression such as `gen_random_uuid()`) is a comment in the stub. A test
  builds every stub kind against its column, and the SQLite and PostgreSQL
  flow tests adopt a stub and check that `sky db check` exits 0.
- **`sky db status` reports an edited applied migration as EDITED.** It
  compared names only, so a file changed after it ran showed as "applied" and
  "up to date." while `sky db check` said EDITED. Both now read the ledger
  through `Migrate.inspectSchema` (the checksum check `sky db migrate` uses),
  and `status` exits 1 on an edited file. In a project without
  `db/migrations` (`SKY_DB_OP=status`), `status` no longer creates the
  `_sky_migrations` ledger.
- **The `sky db status` hint was wrong for an app that has no `Db.migrate`.**
  A write refused in read-only mode said "Move that write after
  `Db.migrate`", but an app that migrates with `Store.migrate` has no
  `Db.migrate`: its `CREATE TABLE`, or any write after it, fails there. The
  hint now gives both cases: move the write after `Db.migrate`, or, with no
  `Db.migrate`, compare the database with `sky db check`, which reads the
  code's `Store.project` and runs no app code.

#### `sky run`, `sky watch`, Sky.Spa and builds

- **A U+FEFF inside a string builds as valid Go.** All generated Go string
  literals share one escaping rule. Controls and the byte order mark are
  escaped, and ordinary Unicode text keeps its value.
- **The Sky.Spa Todos headless acceptance runs the current client driver.**
  Its DOM shim supports URL marker queries, history replacement and scrolling.
  The full round trip still checks the real wasm client against the real
  SQLite backend.
- **The embedded-database conflict message printed the DSN's password.**
  `DATABASE_URL='postgres://x:secret@host/x' sky run` on a project with
  `[database] embedded = true` showed `secret` in clear, and v0.29.2 runs the
  check on every `sky run` path and on `sky watch`, so into more terminal and
  CI logs. The DSN is now shown with every password as `***` (the URL's
  `user:password@`, a `password=` parameter, the keyword form's
  `password=…`, quoted or not); the user, host and database stay, so you
  can still tell which DSN it is.
- **The `--target web:app` refusal of a `main` it cannot carry did not list
  every form that carries.** It left out the prefix form
  `main = Task.andThen (\_ -> App.run app) setup` (and `<| setup`), which
  carries. The list now comes from one table that a test parses form by form,
  so it names exactly the forms that carry.

- **`sky run` passes the embedded database address to a `Std.App` app.** On a
  project with `[database] embedded = true`, `sky run` on a `Std.App` entry
  (`main = App.run app`) did not start the cluster and did not set
  `SKY_DB_PATH` (or `<PREFIX>_DB_PATH`). The app stopped at its first database
  read with "no path given and SKY_DB_PATH / DATABASE_URL are unset". The same
  was true for `--target web:app` and for a Sky.Spa entry (their generated
  backend). Every `sky run` path now starts the app with the same environment:
  - the configuration check before the build (an explicit DSN alongside
    `embedded = true` is refused on every path),
  - the cluster and its DSN after the build,
  - the `--profile` variables and the `--db-push` / `--db-migrate` /
    `--db-seed` steps, which the `Std.App` and Sky.Spa paths ignored. The
    profile directory is an absolute path (`<project>/profile`, or
    `--profile-dir` read against the directory you ran `sky` in): a Sky.Spa
    backend runs in `.split/backend`, and a relative directory put its
    profiles in that build folder, which the next build deleted,
  - `--open` on a `Std.App` entry.

  `sky run --embed` on a `Std.App` or Sky.Spa entry starts no supervised
  cluster, because that binary brings up its own.
- **`sky watch` on a `Std.App` entry runs the right backend.** It compiled the
  entry directly, so `App.run` ran its placeholder body and not the web
  backend. It now builds the entry for the sky.toml `[app] target` (else
  `web`), as `sky run` does, and the spawned app gets the cluster's DSN on
  every restart. The staged copies under `.skyapp/` and `.split/` no longer
  trigger a rebuild.
- **`sky watch` on a Sky.Spa entry (`Spa.app`) runs its backend.** It built
  the entry as a plain program, so no backend started. It now splits the
  entry into `.split/` as `sky run` does and runs the generated backend (with
  the cluster's DSN), which serves the wasm frontend.
- **`--target web:app` runs the boot setup of a fully client-local app.** When
  `update` had no server branch, the generated backend only served static
  assets and dropped the `let _ = <task>` prefix of `main` in silence, so a
  schema creation or a seed there never ran. The backend now keeps that boot
  setup and runs it before it listens.
- **`--target web:app` runs a setup chained before `App.run`.** A `main`
  written as `setup |> Task.andThen (\_ -> App.run app)` (or
  `Task.andThen (\_ -> App.run app) setup`) lost `setup` in the generated
  backend, in silence: only a `let _ = <task>` prefix was carried. The chained
  setup now runs in the backend after the `let` prefix and before it listens.
  So do `main = start` with a zero-parameter `start = setup |> Task.andThen
  (\_ -> App.run app)`, a named continuation `main = setup |> Task.andThen
  runIt` with `runIt _ = App.run app`, and the two together (`main = start`
  with `start = setup |> Task.andThen runIt`): before, they failed with
  "Undefined name: app … this is a defect in Sky". Any other expression around `App.run`
  (for example `Task.map` over it, or a `case`), and an `App.run` reached any
  other way, fails the build and names the forms that carry.
  The carried setup is the first task of the backend's boot sequence, so a
  setup that fails stops the backend with its error and a non-zero exit, as
  on `--target web`; it never listens. An earlier candidate of this release
  forced it with `let _ =`, which drops an `Err`: the backend logged nothing,
  listened and served on a database whose schema step had failed.
- **A cold build uses less memory at its peak.** The compile of the runtime
  package (`sky-app/rt`) is the largest process of every build, and Go gave
  it up to four SSA back-ends at once. Every `go build` Sky runs (the native
  app, the Sky.Spa wasm client, `sky check`, `sky test`, the cache warm-up)
  now passes `-gcflags=sky-app/rt=-c=2`, which lowers the cold build's peak
  memory, and the compiled code is the same.
  It is left out when your `GOFLAGS` has a `-gcflags`, because Go keeps only
  the last matching `-gcflags` pattern and would drop yours.

#### Compiler messages

- **The advice "write `T` instead of `a`" now names a type you can write.**
  An unknown part was shown as `_` (`write List _ instead of a`, which does
  not parse), and a record as `record` (so the next error read "write
  `record` instead of `record`"). An unknown part is now a fresh variable
  (`List x1`), and a record shows its fields (`{ r1 | count : x1 }`).

- **`[E1012]` names the right release for a v0.29 stdlib name.** A name new in
  v0.29.x was called "new since Sky v0.27.8" with a link to
  docs/migration/v0.28.md. The message now names the newest release that
  lacked the name, which is the release users upgrade from: v0.29.1 for a
  name new in v0.29.2 (`Codec.value`, `Money.sum`), v0.28.1 for one new in
  v0.29.0, each with a link to docs/migration/v0.29.md. A v0.28.0 name still
  points at the v0.28 guide.

#### Contributors

- **The Nix dev shell supplies Python 3.** Gate helpers no longer fall through
  to the macOS SDK stub, whose `xcrun` lookup can recurse inside the shell.
  Both Nix shell entry points verify that Python runs and that no environment
  dump is written.
- **`TestDictHashKeepsTheTrieShallow` failed about one run in 50 with
  nothing wrong.** Measured over 10,000 seeds per key family on
  linux/amd64, the Dict hash matches a uniform hash (depth 11 for 100,000
  keys in 0.2 to 0.5% of seeds), so the bound of 10 was inside its normal
  tail. The bound is 12, set from that distribution, and a new test counts
  the key pairs that share the first 7 trie levels (about 19 for a uniform
  hash; a weak mix gives thousands).
- **Contributors: a gate run beside `xtask harness --verify-falsifiers` no
  longer undoes its mutation.** Every `xtask harness` run replays the mutation
  journals at start, to recover from a killed falsifier run. It could not tell
  a live run's journal from a dead one's, so a second run wrote the original
  file back under the live run (which then measured clean source) and stamped
  it with the current time, so a Rust source looked newer than `sky-out/sky`
  and later gates failed `require_fresh_compiler`. A live run now holds a lock
  on its journal, and the replay skips a locked journal with a warning. A
  replayed non-Rust file also gets its old mtime back. The lock is a separate
  `.lock` file per target that is never renamed: a new run on a target whose
  dead run left a journal takes that lock and replays the journal first, so it
  never journals the dead run's mutation as the original, and no replay can
  remove a live run's journal.

### Breaking

- **⚠ Breaking: a row variable in an annotation is rigid.** `{ r | name :
  String }` stands for whatever other fields a caller's record has, but its
  row links were dropped: `f : { r | name : String } -> { s | name : String }`
  with `f rec = rec` checked, and `(f { name = "x" }).age` then crashed at
  run time (`CoerceFailure: expected a record with the field "Age"`). So did
  `rec.age` on `{ r | name : String }`, and a closed `{ name = … }` returned
  where `{ r | name : String }` was promised. Each is now `[E2001]` naming the
  row variable and the fix ("add `age` to the record type", "write the same
  row variable in both record types", "keep the caller's record and change
  it with an update"), in every shape a record can sit in (a `List`, `Maybe`,
  `Dict`, `Result`, tuple, nested record, custom-type payload or function).
- **⚠ Breaking: arithmetic needs a number.** `+`, `-` and `*` were typed `a
  -> a -> a` on the check path, and `negate` and `abs` had no type there, so
  `f : a -> a` with `f x = x + x` checked and `f "s"` crashed in `rt.AsInt`,
  as did `add a b = a + b` with `add "s" "t"`. They now take a `number`, as in
  Elm: the first asks for the `number` bound, and the unannotated helper is
  `number -> number -> number`, so `add 1.5 2.0` checks and `add "s" "t"` is
  refused. `Basics.abs` of a `Float` kept only the integer part (`abs -2.5`
  was `2`); it is now `2.5`.
- **An integer literal stands for a `number` variable.** v0.29.2's rigid
  variables refused `isPositive : number -> Bool` with `isPositive x = x > 0`
  (v0.29.1 accepted it) and advised writing `Int`, which breaks every
  `Float` caller; `double : number -> number` with `double x = x * 2` was
  refused in v0.29.1 too. A literal now stands for a rigid `number`
  variable, and such a body is lowered with the variable kept generic, so
  `double 2.5` is `5.0` (a literal pinned the variable to `Int` in the
  lowering, which made `isPositive 0.5` `False` in v0.29.1). Everywhere else a
  literal is still an `Int`: `1 + 2.5` is refused and a `Float` slot needs
  `1.0`.
  - An integer literal in a `number` slot reaches the program as an `Int`
    value even when the caller chose `Float` (`zero : number -> number`
    with `zero _ = 0`, `f xs = 1 :: xs`, the `[] -> 0` case of a recursive
    sum), and `==` compared the two: `zero 2.5 == 0.0`, `List.member 1.0
    (f [ 2.5 ])` and `pairUp 1.5 == ( 1.5, 0.0 )` were `False`. `==`, `/=`
    and `List.member` now compare an `Int` and a `Float` by value, at the
    top level and inside a `Maybe`, a tuple, a record or a `List`.
  - Unary minus on a `number` lowered as `Int`: `neg2 x = -x` truncated its
    argument (`neg2 2.5` was `-2`, `diff a b = a + -b` gave `diff 1.5 0.25`
    = `1`), and `neg : number -> number` with `neg x = -x` failed `go build`
    ("mismatched types untyped int and any"). Unary minus, and `^`, now
    keep the variable generic, as `+` does, and lower to `rt.Negate` /
    `rt.Pow` when the operand is not a Go `int` or `float64`.
- **An extensible-record alias with a record argument dropped the
  argument's fields.** `type alias Named r = { r | name : String }` with
  `type alias Model = Named { count : Int }` expanded to `{ r | name :
  String }`, so `init : Model` with `init = { name = "a", count = 2 }` was
  refused under v0.29.2's rigid rows ("add `count` to the record type",
  which it already was). v0.29.1 accepted it. The row variable is now
  replaced like any other alias parameter, by a record (its fields join the
  alias's), or by a variable (`both : Named a -> Named b -> String` keeps
  two rows, so `both { name = "a", age = 3 } { name = "b" }` checks). One
  substitution serves alias expansion, constructor payloads and the Sky.Spa
  split, which each had a copy with the same flaw.
- **The LSP inlay hint and hover disagreed on an unannotated function.**
  Hover showed `add x y = x + y` as `number -> number -> number`; the hint
  showed `a -> a -> a`. Both now show the checker's type.

- **⚠ Breaking: every type variable in an annotation is rigid.** The checker
  made only the variables of an annotation's RESULT rigid. A variable that
  appears only in argument position stayed flexible, so the body could pin
  it to a type, or make two variables one type, and the annotation still
  checked: `show : a -> String` with `show v = "<" ++ v ++ ">"` printed
  `<1>` for `show (Just 1)`, and `coerce : a -> b` with `coerce x = x` turned
  a `String` into an `Int` that `n + 1` then crashed on at run time (a panic
  from well-typed code). Each variable now stands for every type a caller may
  choose, as in Elm: the body may keep it polymorphic, but a body that uses
  it as a type, or as another variable, is `[E2001]` with the fix:

  ```
  [show] the type annotation says `a` can be any type, but this code uses it
  as `String`. … Fix: write `String` instead of `a` in the type annotation,
  or change the code so it does not depend on the type
  ```

  A bound the body needs and the name does not spell (`a` ordered with `<`)
  asks for `comparable` / `number` / `appendable`, as before. A `let`
  annotation may name the enclosing annotation's variable (scoped type
  variables), and kernel and FFI signatures are unchanged. Measured over the
  stdlib, every test, `apps/*`, 76 examples and 19 user projects, it rejects
  3 definitions in 2 projects, and each was wrong: `examples/13-skyshop` is
  fixed in this release (see Migration).
- **⚠ Breaking: `==` on a `Decimal` and on a `Json.Value` compares the value.**
  `Decimal "1.10" == Decimal "1.1"` and `Decimal.mul 1.5 2 == Decimal 3` are
  now `True` (they compared the representation), and so is a Money of equal
  amounts in one currency. Two `Json.Value`s are equal when they are the same
  JSON: numbers by value (`5` and `5.0`), objects in any key order. So a
  Decimal, Money or `Json.Value` read back from a codec or a Store is `==` to
  the value written. Code that relied on `==` telling `1.10` from `1.1` should
  compare `Decimal.toString` instead.
- **⚠ Breaking: a currency code is read in upper case by `Std.Money` too.**
  `Money.currencyCode (CurrencyRaw "gbp")` is `"GBP"`, and `eqCurrency`,
  `add`, `compare`, `rates` and `convert` take `CurrencyRaw "gbp"` as GBP, as
  every codec already read it. `Money.add (Money.Money 1 (CurrencyRaw "gbp"))
  (Money.fromMajor GBP 1)` was an `Err`. `==` still tells the two apart (it
  compares how the currency was written): compare Money with `Money.eq`.
- **⚠ Breaking: `Decimal.toInt`, `Decimal.toMinor`, `Money.toMinor` and
  `Decimal.toFloat` fail loudly out of range.** A result outside the 64-bit Int
  range (or the Float range) is the classified `NumericOverflow` panic, never
  a wrapped number: a server answers that request with a 500, a CLI exits 1
  with a structured log. `Money.toMinor` of an ETH amount (18 minor units)
  reaches it from 9.22 ETH. Store such amounts with `Codec.moneyIn` or
  `Codec.moneyObject`, or compare with the bound before converting.
- **⚠ Breaking: `Codec.auto` refuses a field it cannot read back.** A field
  whose custom type has a variant carrying a `Decimal`, `Money`, `Currency`,
  `Json.Value` or a type variable, a field of a stdlib custom type other than
  `Decimal`, `Money` and `Currency`, a nested anonymous record holding a
  `Decimal` or `Money`, two fields that become one key (in the record or in
  a record it holds), and a `Json.Value` slot whose blank holds no JSON value
  (`items = []` for a `List Json.Value`, `more = Nothing` for a `Maybe
  Json.Value`) are builder problems: `Store.fromCodec` refuses the store. Put
  one JSON value in the blank (`[ Json.Encode.null ]`, `Just
  Json.Encode.null`), or give the field `Codec.value` through
  `Codec.autoWith`. Each of them wrote rows that
  read back as another value or not at all.
- **⚠ Breaking: a `Std.Db.Store` write refuses a `Just` written as null**
  (`Just Nothing`, `Just Json.Encode.null`), which used to be stored as NULL
  and read back as `Nothing`.
- **⚠ Breaking: the `Std.Money` API is redesigned** (docs/migration/v0.29.md,
  "Money results"). `Money.add` of two currencies returned the left operand in
  silence, and `compare`, `lt`, `lte`, `gt`, `gte` and `sumOf` ignored the
  currency. Now:
  - `add`, `sub : Money -> Money -> Result Error Money`;
    `sum : Currency -> List Money -> Result Error Money` replaces `sumOf`;
    `compare : … -> Result Error Int`; `lt`, `lte`, `gt`, `gte : … -> Result
    Error Bool`. An `Err` names both currencies.
  - `zeroOf m` is `Money.zero (Money.currency m)`.
  - The global rate table (`setRate`, `getRate`, `hasRate`, `clearRates`) is
    removed: `convert : Rates -> Currency -> Money -> Result Error Money` with
    `Money.rates [ ( from, to, rate ) ]`, and `Money.rate from to rates : Maybe
    Decimal`.
  - `parseCurrency`, `isKnownCode` and `knownCurrency` are replaced by
    `currencyFromCode : String -> Maybe Currency`.
  - Each removed name is a compile error that names its replacement.
    `Money.sum` and `Decimal.sum` both exposed with `(..)` make a bare `sum`
    ambiguous (`[E1012]`); qualify it.
  - `fromMinor`, `formatWithCode`, `amount`, `eq` and the `Money` type are
    unchanged.
  - `Std.Ai`: `Provider.cost` returns `Result Error Money` and
    `Trace.forResponse` returns `Result Error Trace` (pipe it through
    `Task.fromResult` before `Trace.record`). A price book in two currencies,
    or a `Synthetic` budget in another currency than its book, is refused
    before the first call (`InvalidSetting`); an `Eval` cost budget in another
    currency than the suite's costs fails `Eval.check` with that reason. In
    v0.29.1 none of these failed: `Money.add` of two currencies returned the
    left operand and `gt` / `gte` ignored the currency, so the cost, the
    budget check and the gate were silently wrong. An `Err` from
    `Provider.cost` names `Provider.cost`, not the `Money.add` inside it.
- **⚠ Breaking: `Std.Codec` exposes `value`** (`Codec.value`). A program that
  imports `Std.Codec exposing (..)` together with `Json.Decode`,
  `Std.Html.Attributes` or the `JsonDec` kernel `exposing (..)` and uses a bare
  `value` gets `[E1012]`: qualify it (`Decode.value`) or narrow one
  `exposing` list.
- **A stored Money with an empty currency no longer reads.** `Codec.auto`
  and `Db.Decode.money` read `{"amount":"1.00","currency":""}` (and a Money
  with no `currency`) as `CurrencyRaw ""`; it is now a decode `Err`, so a
  `Store.toList` over such a row fails. Find the rows first, for example
  `SELECT id FROM orders WHERE total NOT LIKE '%"currency":"%' OR total LIKE
  '%"currency":""%'` on the JSON text column, and set their real currency
  (`UPDATE … SET total = '{"amount":"1.00","currency":"GBP"}'`) before you
  upgrade.
- **`sky db status` (without `db/migrations`) runs the app read-only.** It
  runs the app's `main` with `SKY_READ_ONLY_DB=status` up to `Db.migrate`, so
  an app that writes before `Db.migrate` (a boot log row, a `CREATE TABLE IF
  NOT EXISTS`), or that has no `Db.migrate` and migrates with `Store.migrate`,
  now fails there with "attempt to write a readonly database" (SQLite) or
  "cannot execute … in a read-only transaction" (PostgreSQL), where before
  v0.29.2 `status` wrote those rows. The error names the read-only mode and
  what to do (see Migration).
- **`Codec.ColType` has two new constructors, `CDecimal` and `CMoneyIn`.** A
  `case` over a `ColType` in your own code must add the arms (the compiler
  names them). `CMoneyIn code` is the column `Codec.moneyIn` makes: a
  decimal column whose currency is `code`.

### Migration

- **A row variable the body pins** (the rigid row check above): write the
  same row variable on both sides (`{ r | name : String } -> { r | name :
  String }`), list every field the body reads (`{ r | name : String, age :
  Int }`), and change the caller's record with an update instead of building
  a new one.
- **Arithmetic on a variable without the `number` bound:** write `number`
  (`twice : number -> number`), or the concrete type the code needs.
- **An annotation whose variable the body pins to a type** (the rigid
  type-variable check above). The pattern the measurement found is a
  framework callback annotated `init : a -> ( Model, Cmd Msg )` whose body
  reads its argument as a request (`Dict.get "cookies" req`). Write the type
  the body uses, as the error says: `init : Dict String String -> …`. A
  `Std.App` `init` takes `()`, so its argument holds no request: write
  `init : () -> …`, and read the request with `App.withRequest`
  (`examples/13-skyshop`'s old `init` read a cookie from `()` and so never
  pre-loaded a user; that dead code is removed). Likewise `viewAddToCart : Model ->
  a -> …` with `Db.getField "id" product` in the body is `Model -> Dict
  String String -> …`. A definition that is truly polymorphic needs no
  change.
- **A `Codec.auto` field the store now refuses** (the `Store.fromCodec` error
  names the field and the variant): give that field its own codec,
  `Codec.autoWith [ ( "price", priceCodec ) ] blank` with `priceCodec` built
  by `Codec.taggedUnion`, or use a named record alias instead of a nested
  anonymous record. For two fields that become one key, rename one or use
  `Codec.autoCamel`.
- **A `Just Nothing` the Store now refuses:** store `Nothing`, or wrap the
  inner value in a record or a custom type, so the two cases have their own
  JSON.
- **Money minor units past the Int range:** keep the amount as a Decimal
  (`Codec.moneyIn`, `Codec.moneyObject`) instead of `Money.toMinor`.
- **A `Codec.autoWith` key that names no column and no record field** was
  ignored before, and is now an error (`Store.fromCodec` refuses the store and
  the codec does not decode). The error names the keys the record takes: use
  one of them, or remove the override.
- **Upgrading from v0.29.1:** most Breaking entries above are compile errors
  (docs/migration/v0.29.md). The rigid type variables and row variables,
  arithmetic on a variable without the `number` bound, a removed `Std.Money`
  name (`setRate`, `sumOf`, `parseCurrency`, ...), `Codec.value` and
  `Codec.ColType` each give an error that names the fix. A function whose
  type changed (`add`, `sub`, `compare`, `lt`, `lte`, `gt`, `gte`,
  `convert`, `Provider.cost`, `Trace.forResponse`) is a plain type mismatch
  `[E2001]` at the call (`Money` vs `Result Error Money`, `Rates` vs
  `Currency`), which does not name the change: handle the `Result` (`case`,
  `Result.map`, `Task.fromResult`) and pass `Money.rates [ ... ]` as
  `convert`'s first argument. The other entries show at run time, not at
  compile time: a stored Money with an empty currency (its read is an
  `Err`), `sky db status` without `db/migrations` (it runs the app
  read-only, so a write before `Db.migrate` fails), a `Codec.auto` field or
  a `Just` written as null that a Store refuses, `==` on a `Decimal` or a
  `Json.Value`, a lower-case currency code, and a Decimal or Money past the
  Int range (`NumericOverflow`). The steps follow.
- **Moving a `Codec.auto` Decimal or Money field to `Codec.decimal` /
  `Codec.moneyIn`:** convert the column first, with the statement the
  `Store.migrate` refusal names (in a migration file), then switch the codec.
  The refusal never drops a currency (docs/skydb/overview.md, "Decimal
  columns"). For `Codec.moneyIn GBP` on PostgreSQL, first check that
  `SELECT c FROM t WHERE c::text LIKE '{%' AND upper(c::json->>'currency') IS
  DISTINCT FROM 'GBP'` returns no rows, then run `ALTER TABLE t ALTER COLUMN c
  TYPE NUMERIC USING (CASE WHEN c::text LIKE '{%' THEN (CASE WHEN
  upper(c::json->>'currency') = 'GBP' THEN c::json->>'amount' ELSE 'a Money
  object that is not in GBP: ' || c::text END) ELSE trim(both '"' from
  c::text) END)::numeric`; a row in another currency makes it fail. A column
  of Money objects has no conversion to `Codec.decimal`, because the
  currency would be dropped: use `Codec.moneyIn` (one currency) or
  `Codec.moneyObject`.
- **A stored Money with an empty currency:** set the real currency on those
  rows before the upgrade (see Breaking).
- **An app whose `main` writes before `Db.migrate`, checked with `sky db
  status`:** move the write after `Db.migrate` (in status mode `Db.migrate`
  prints the report and exits, so nothing after it runs), or move to file
  migrations with `sky db init`; `sky db status` then reads `db/migrations`
  and the ledger and does not run `main`. An app with no `Db.migrate` (it
  uses `Store.migrate`) has no migration status to report: check it with
  `sky db check`, which runs no app code.
- **`Std.Db.Store` columns named with an SQL keyword:** map the field to
  another column name (`Codec.field "sort_order" .order Codec.int`) and rename
  the column in a migration. Such a column never worked through the Store.
- **`Schema.createSchema` makes `BIGINT` for a new `Schema.int` column on
  PostgreSQL.** SQL that needs a 4-byte integer (`DATE '1970-01-01' + day`)
  casts: `day::int`. Existing tables do not change.

## v0.29.1 — Fixes for v0.29.0 (2026-10-31)

A patch release for v0.29.0. It restores `Std.Db.Store` builders on a column
the codec does not carry and makes a Store builder problem loud. It closes the
SQLite and Store findings deferred from v0.29.0. A form submitted before a
Sky.Spa or Sky.Live page is live no longer ends on a 403 page. Telemetry no
longer records a secret from a URL or a full client IP. Every header lookup
finds a header whatever the case of its name.

### Fixed

- **`sky test` keeps a `.env` database out when the project declares no database.** A project with a `DATABASE_URL` in `.env` but no `[database]` section and no `Sky.Config.withDatabase` stayed out of test mode, so the runtime loaded `.env` and its session store, analytics, jobs and telemetry reached that database during the tests. It now runs in test mode like any other project whose `.env` names a database. `sky fuzz` names every `.env` database name it ignores.
- **`Store.defaultWith` on a column the codec does not carry works again
  (a v0.29.0 regression).** v0.29.0 refused it with `Store.defaultWith:
  unknown column`, so every verb on the store failed, and an app that showed
  the `Err` as an empty list showed an empty page. In v0.28 the builder wrote
  the column on every insert. Such a column is now an external column: one
  the table has and the codec does not carry, such as a `created_at` the
  record leaves out.
  - `defaultWith` writes it on `insert`, `insertMany`, `upsert` and
    `insertReturning`. `defaultNow` stamps it on insert, and `touchOnUpdate`
    also bumps it on `update` and `updateWhere`. `defaultText`,
    `defaultInt`, `defaultBool`, `defaultFloat` and `generated` accept it
    and leave it to the database default.
  - The name is used as written (no snake_case mapping) and must be a column
    name. On PostgreSQL write it in lower case.
  - The Store never creates, adds or drops an external column. `Store.migrate`
    and `sky db push` check that the table has it, and a missing table or
    column is an `Err` naming the column and the builder. `Store.create` of a
    table that does not exist is an `Err`. `sky db migrate --gen` writes no
    op for it: the schema dump marks it `"external": true`.
  - `primaryKey`, `serial`, `unique`, `index`, `uniqueOn` and `uniqueWhere`
    still take codec columns only, so a typo in them stays an error.
  - An external `defaultNow` or `touchOnUpdate` column must be a text or a
    timestamp column. The Store writes the current time there as text on
    SQLite and as `now()` on PostgreSQL. On an `INTEGER` column SQLite stored
    the text with no error and PostgreSQL failed at the first update.
    `Store.migrate` and `Store.create` now refuse such a column on both
    dialects, with an `Err` naming the column, its type and the builder.
- **`sky install` drops a Go path dependency removed from `sky.toml` by
  hand.** `sky-out/go.mod` kept its `require` and `replace` lines, so `go get`
  failed reading the old directory's go.mod, and its bindings stayed in
  `sky-ffi/`. Only `sky remove` or a clean `sky-out` worked. `sky install` now
  rebuilds the path-dependency wiring from `sky.toml`: a module it no longer
  lists leaves `sky-out/go.mod`, and its generated surface is removed.
- **`Store.generated` adds to the generated columns (a silent wrong
  answer).** It replaced the list, so `Store.serial "id" |> Store.generated
  [ "created_at" ]` dropped the serial column. The first insert wrote id 0
  and the second failed on the primary key. It now adds its columns to the
  ones `serial`, `defaultNow`, `touchOnUpdate`, `defaultWith` or an earlier
  `generated` marked, on SQLite and PostgreSQL. No other builder replaced a
  list.
- **A database time column reads as the same text on every host (a silent
  wrong answer).** A PostgreSQL `timestamptz`, `timestamp` or `date` column,
  read as text with no `::text` in the SQL, was Go's time text in the time
  zone of the app process. `Db.query db "SELECT now() AS t" []` then
  `Db.getField "t"` gave `2026-11-01 02:13:48.987333 +0000 GMT` on a London
  host and another text for the same instant on a host in another zone. Text
  comparison, ordering by the text and parsing broke, and PostgreSQL refused
  the text as a parameter. A SQLite `DATE`, `DATETIME` or `TIMESTAMP` column
  had the same Go text. The runtime now renders a time value where it reads
  the row, so `Db.query`, `Db.getField`, a Store or Codec `String` field,
  `Std.Db.Decode` and `Std.Db.Table` see one text. It is PostgreSQL's own
  text on a UTC server: `timestamptz` as `2026-11-01 02:13:48.987333+00`
  (always UTC), `timestamp` as `2026-11-01 02:13:48.987333`, `date` as
  `2026-11-01`, and `time` as `02:13:48`. Trailing zeros of the fraction are
  dropped, and a BC year reads with ` BC`. SQLite keeps the clock the app
  wrote, in the same shapes, with an offset the text carried as `+HH:MM`.
  The text writes back unchanged as a parameter on both dialects. An `Int` or
  `Float` field over a time column is still a decode error. Apps that parsed
  the old Go text must adapt (see the v0.29 migration guide).
- **A Store builder problem is loud.** A builder that names an unknown column,
  an invalid table name or a primary key that is not a column fails every
  verb on the store. Each problem is now logged at ERROR level once per table
  and problem, shown in the Sky Console's logs, and counted in the metric
  `sky_store_problems_total{table}` on every refused verb. An unknown column
  in a query condition, an order, a set or a conflict rule is loud the same
  way, and its `Err` is unchanged. At most 1000 distinct problems are logged,
  so a column name built from input cannot flood the log. The counter still
  counts every refusal.
- **`sky verify` has a `stores` step.** When the entry module exposes `db`
  (a `Store.Project`), it runs `Store.dumpSchema db` in a scratch build and
  fails on a Store builder problem, before a deploy. It skips with a note
  only when `db` is not a `Store.Project`. Any other failure of the scratch
  build fails the step with the build error.
- **`Codec.autoWith` reads a `Maybe` override correctly (a silent wrong
  answer).** An override such as `( "published_at", Codec.maybe Codec.int )`
  decodes to an erased `Maybe`, and the record field is a typed `Maybe Int`.
  The decoder only assigned or converted the value, which Go refuses between
  the two, and then kept the field's zero value with no error. So 3000 read as
  `Just 0` and NULL read as `Just 0`, through `Codec.fromJson` and through
  every `Std.Db.Store` read on SQLite and PostgreSQL, with one override or
  more. The decoder now rebuilds the value as the field's type, the `Just`
  value too. An override whose value does not fit the field is an `Err` that
  names the column. An override encoder that returns no JSON value now fails
  loud (a classified `JsonEncodeFailure`), where it wrote `null`.
  `Codec.auto` with a `Nothing` blank was not affected: a `Maybe Int`,
  `Float`, `Bool`, `String`, a record and a nested `Maybe` each round-trip a
  value and NULL, as the new cases show. An unannotated codec whose `Maybe`
  blank is `Nothing` is still refused at check time (`[E2009]`). That message
  now names the `Nothing` blank and suggests a `Just` blank or `Codec.maybe`,
  where it talked about an empty list.
- **`sky db migrate --gen` describes an external column of a new table
  correctly.** Its warning said every insert fails until a migration adds
  the column. That holds for `defaultWith`, `defaultNow` and `touchOnUpdate`,
  which write it. A column with only a `default*` builder is never written,
  so inserts work, and the warning now says so.
- `docs/migration/v0.29.md` said a `defaultWith` on an unknown column "was
  ignored" in v0.28. It was not: it wrote the column. The page now says so,
  and has an "External columns (v0.29.1)" section.
- **A partial index on a v0.28 TEXT Bool or Float column is refused on
  SQLite.** The condition of a partial index is DDL with constants, so the
  v0.29.0 column marks cannot reach it. `Store.uniqueWhere [ "id" ]
  (Store.eq "active" (SqlBool True))` on such a column compared `active` with
  `1` as text: the index left out every `'true'` row, with no error, and a
  unique one let duplicates in. `Store.migrate`, `Store.create` and a
  migration file's `addIndex` now refuse a partial index whose condition
  compares a TEXT column with a number or `TRUE` / `FALSE`, before any
  statement runs (a migration file rolls back). The error names the column and
  points to the conversion in `docs/migration/v0.29.md`.
- **The SQLite runtime sees a converted column without a restart.** v0.29.0
  read a table's declared column types once per connection pool and table.
  A column converted by another process, or by another pool on the same file,
  kept its old type until the app restarted, so a marked write still bound
  v0.28's text into the new BOOLEAN or REAL column. The cache is now keyed on
  `PRAGMA schema_version`, which every schema change raises. Each marked
  statement reads it on its own connection, and a changed version reloads
  the types, inside a transaction too.
- **A hand-written column mark runs no PRAGMA.** A `?/*sky:table|col*/` mark
  in a `Db.query` whose table or column is not an identifier is now skipped,
  and the arguments are bound as passed. Before, the table name was spliced
  into a `PRAGMA table_info` statement.
- Docs: `Codec.auto` cannot derive a data-carrying custom type (reading one
  is an `Err`). `docs/skydb/overview.md` and `docs/stdlib.md` said it became a
  JSON blob. They now say to give that field a `taggedUnion` codec through
  `Codec.autoWith`. A `List Json.Value` or `Dict String Json.Value` field
  under `Codec.auto` cannot be marked by the blank, so reading one is an
  `Err`: use one `Json.Value` field for the whole array or object
  (`Std.Codec.auto`, `docs/stdlib.md`). `docs/migration/v0.29.md` now covers
  `Store.eqCol` and a join `on` between a v0.28 TEXT Bool or Float column and
  a BOOLEAN or REAL column (`'true'` never matches on SQLite, an error on
  PostgreSQL), and notes that ordering on such a column compares text until
  it is converted (`sky db check --sql` writes the conversion from v0.29.2).
- **A form submitted before a page is live no longer ends on a 403 JSON
  page.** On a `web:app` (Sky.Spa) page, Enter, a phone's "Go" key or a
  password manager could submit a form before the wasm client hydrated. The
  browser then POSTed the form to the page's URL, and the server answered
  `{"status":"csrf_missing",…}` in place of the app. Sky.Live did the same
  before its client script ran. Now:
  - The Sky.Spa boot loader holds a submit of a form the app handles
    (`Ui.onSubmit`) while the page hydrates, with the text typed so far. Once
    the client is live it puts the text back and submits the form through the
    app, so `update` runs once. Text typed before hydration is no longer lost.
    Clicks before hydration are still not replayed.
  - The split mounted its server-rendered pages with `Server.api "GET …"`,
    which skips the CSRF middleware, so the page had no CSRF cookie and its
    forms no `__sky_csrf` field. A page is now a CSRF-checked GET
    (`Spa_pageRoute`), and its POST forms carry the field from the first
    visit.
  - A native form POST to a page (Sky.Spa or Sky.Live, also with no
    JavaScript or a lost cookie) answers `303 See Other` to the same URL.
    The body is not read, and the `Location` never leaves the origin. An
    `App.api "POST /path"` route, `/_rpc` and the Sky.Live event endpoint
    are unchanged.
  - Every response that sets the CSRF cookie is sent with `Vary: Cookie`
    and `Cache-Control: private`, a page with no form too, so a shared cache
    does not give one visitor's cookie or token to another. An app's own
    `Cache-Control` keeps its other directives, less `public` and
    `s-maxage`.
  - A native form POST to a page answers the 303 before the CSRF token is
    looked for, so its body is never read. A `Server.staticNotFound`
    catch-all makes a page of every path under its prefix that no other
    route takes for that method, and in a Sky.Live app every path that is
    not an api route or a runtime endpoint is a page.
  - A `Server.post` or `Server.any` route next to a `Server.staticNotFound`
    catch-all keeps its POST. A pre-release build of this fix treated every
    path as a page once a catch-all was mounted, so a hand-written
    `Server.post "/login"` answered every native form POST with the 303,
    with the right token too, and its handler never ran. A path is now a
    page only when the router gives that request (method and path) to a
    page handler. The mount's path without its trailing slash (`/app` for
    a `Server.staticNotFound "/app/"`) is the mount too, as the router's own
    redirect to it says, so a native form POST to it answers the 303. The
    same pre-release build answered it with the 403.
    (`runtime-go/rt/csrf_middleware.go` `spaPageSet.matches`;
    tests `TestStaticNotFound_OtherRoutesKeepTheirPost`,
    `TestStaticNotFound_PagesStayUnderItsPrefix`.)
- **Two routes whose path differs only in a parameter name no longer stop
  the server at start.** A page `/post/:slug` next to
  `App.api "POST /post/:id"` (or two `Server` routes like that) made Go's
  router panic, and the backend did not start. Such routes now share the path,
  and each reads its own parameter.
- **A `web:app` build no longer hangs now and then on macOS.** The split
  builds its frontend and backend legs in parallel. On macOS a child process
  could keep the other leg's output pipe open, so the build waited for good
  (the backend leg waited for the frontend's wasm name, which comes only when
  that pipe ends). The two legs now start one at a time, then build together.
- **Telemetry never records a secret or personal data from a URL.** An
  outbound `Http.get` span recorded the whole URL in `http.url`, so an API key
  in a query string (`?key=…`) left the process with every exported span.
  Server spans, the access log, panic reports, `Middleware.withLogging` and
  Std.Analytics page views recorded the raw request path.
  - Outbound spans record `url.full` (and `http.url`) as scheme, host, port
    and the path, with no query string, userinfo or fragment, plus
    `server.address` and `url.path`. `Http.request` now has a client span.
  - The text of an outbound transport error carries the same redacted URL.
    Go's error text held the full URL, so the key also reached the Sky
    `Error` and the app's logs.
  - Request paths are recorded as the route template (a Sky.Live route such
    as `/reset/:token`, a `Server` pattern such as `/blog/{slug}`), else with
    each segment that can hold data replaced by `:redacted`. Query strings
    are dropped. In-process sub-apps record their own templates.
  - With no template, the span name, `http.route` and the metric `route`
    label take the first path segment by the same rule. A requester-chosen
    segment such as `/Abc123Token` on a 404 was kept there, and is now
    `/:redacted`. The label stays bounded.
  - The Sky Console auth audit log keeps the full client address on
    purpose, and its `path` is now only ever a `/_sky/` console path
    (`docs/observability.md`).
  - The serverless access-log line is built with `json.Marshal`. A `"` in a
    path broke the line.
  - The client IP in spans (`net.peer.ip`, the new `client.address`) is
    anonymised by the Std.Analytics rule: the last IPv4 octet and the last 80
    bits of an IPv6 address are zeroed.
  - `SKY_TELEMETRY_URL` (`redacted`, `path`, `full`),
    `SKY_TELEMETRY_QUERY_KEYS` (and the builder
    `Sky.Config.withTelemetryQueryKeys`) and `SKY_TELEMETRY_CLIENT_IP`
    (`anonymised`, `full`) are the overrides. `docs/observability.md` has the
    rules, and `docs/migration/v0.29.md` lists what dashboards see now.
  - Std.Ai download errors no longer repeat the download URL with its query.
- **A header is found whatever the case of its name.** HTTP header names are
  case-insensitive (RFC 9110). HTTP/2 sends them in lower case and a proxy may
  send any case. One rule now holds on every path:
  - A request's `headers` Dict holds each name in canonical form
    (`X-Sky-Api-Key`, `X-Real-Ip`, `Content-Type`), whatever case the client
    sent. This holds for a `Sky.Http.Server` route, a Sky.Spa `/_rpc` call, a
    Sky.Live `App.api` route, the `App.withRequest` hook and the console's
    `App.withConsoleAuth` request. Go's server already canonicalised a name it
    parsed. The runtime no longer relies on that, so a header map built
    another way (a handler wrapper) follows the rule too. So
    `Dict.get "X-Sky-Api-Key" req.headers` finds `x-sky-api-key`.
  - An HTTP client response's `headers` Dict holds canonical names too. In a
    Sky.Spa client it was always empty. It now carries the response's headers
    (the browser gives them in lower case, the Dict holds the canonical name).
  - New `Http.header name resp : Maybe String` reads a response header in any
    case. It is the response twin of `Server.header`, which already ignored
    case (v0.29.0).
  - The middlewares read their headers in any case: `Middleware.withCors`
    (`Origin`), `withBasicAuth` (`Authorization`), `withRateLimit`
    (`X-Forwarded-For`, `X-Real-Ip`) and `withCsrf` (`X-Csrf-Token`). Before,
    a request a test built by hand with `"authorization"` was refused.
  - A response record that names `content-type` in lower case keeps its own
    value on a Sky.Live `App.api` route. Before, the default content type
    could replace it, depending on map order.
  - `sky check` warns about `Dict.get "x-sky-api-key" req.headers` (and
    `Dict.member`, and the piped form): a literal name that is not canonical
    never matches. The warning names the canonical key and `Server.header` /
    `Http.header`.
  - Header names Sky sends are not changed.
- **Every `Sky.Core.File` function reports a failure with the same error
  kind.** `File.remove`, `readDir`, `mkdirAll`, `readFile`, `readFileLimit`,
  `readFileBytes`, `writeFile`, `writeBytes` and `append` wrapped every os
  error as `Ffi`, so `File.remove "/nonexistent"` gave `Ffi`, while
  `File.stat` gave `NotFound`. They now use the rule `stat`, `copy` and
  `rename` use: a missing path is `NotFound`, a refused one
  `PermissionDenied`, a path that already exists `Conflict`, anything else
  `Io`. The message starts with the function name (`File.remove: …`). Code
  that matched `Ffi` on these functions must match the new kind.
- **The `Std.Image.Canvas` pixel precision is documented.** The canvas keeps
  premultiplied 8-bit RGBA, so a semi-transparent pixel that goes through
  `fromImage`, `paste` or `pasteCanvas` can come out of `encode` with its
  colour moved: by at most 2 from alpha 128 up, 4 at alpha 64, 16 at alpha 16,
  more near alpha 0. The alpha is exact, an opaque pixel is exact and a
  transparent pixel stays transparent. A test pins these bounds.
- **`sky remove` of the last dependency leaves no empty table.** It used to
  leave an empty `["go.dependencies"]` (or `[dependencies]`) header in
  `sky.toml`. A table that keeps a comment stays.
- **`sky remove` and `sky install` refresh the split build's go.mod.** The
  generated `go.mod` of a Sky.Spa split leg or a Std.App staging (under
  `.skyapp/` and `.split/`) kept a removed module's `require` and local
  `replace` until the next `sky build`. Both verbs now bring every generated
  `go.mod` the project owns in line with `sky.toml`.
- **`sky test` never takes a database from `.env`.** A Postgres project in
  test mode (it has a `.env.test`) with `DATABASE_URL` in its `.env` stopped
  with the "embedded cluster and explicit connection string" error, and a
  project without a `.env.test` ran its tests against the database its `.env`
  named. A `.env` often names a shared or a production database, so the tests
  and their seeds wrote to it. Now the runtime does not load `.env` in test
  mode (`SKY_TEST_MODE`), and a project whose `.env` names a database runs
  `sky test` in test mode even without a `.env.test`, on the throwaway
  database. A DSN for the tests comes from `.env.test` or the environment
  (or a sky.toml `[database] path` / `url`), and wins, as it does for
  `sky run`. The run prints one line that names the ignored DSN and points
  at `.env.test`. `sky fuzz` prints the same line. `sky ai <verb>
  --test-mode` still passes the project's `.env` under `.env.test`, since it
  acts on the project's own data.
  - Every DSN name `.env` sets counts. A `.env` with both `SKY_DB_PATH` (or
    the prefixed name) and `DATABASE_URL`, run from a shell that set only
    `SKY_DB_PATH`, left test mode off, so the runtime loaded `.env` and its
    `DATABASE_URL` reached the session store, analytics, jobs and
    telemetry. Test mode now turns on when any DSN name in `.env` is not
    set in the environment.
  - `System.loadEnv ()` loads nothing in test mode. It means `.env`, and it
    loaded it in a `sky test` run. A file a program names explicitly still
    loads.
  - A project whose `.env` names a database now runs `sky test` in test
    mode, so its outbound HTTP is mocked and fails closed. See
    `docs/tooling/testing.md` for the way back to live calls.
  (`runtime-go/rt/dotenv.go` `loadStartupDotEnv` and `Process_loadEnv`,
  `rust/crates/testrunner/src/lib.rs` `dot_env_dsns` and
  `dot_env_reaches_app`, `rust/crates/sky/src/main.rs` `ai_test_mode_env`;
  tests `TestStartupDotEnv_SkippedInTestMode`,
  `TestProcessLoadEnv_EmptyPathSkipsDotEnvInTestMode`,
  `a_dot_env_dsn_is_ignored_and_other_dsns_win`,
  `any_dot_env_dsn_the_environment_does_not_set_turns_test_mode_on`,
  `ai_test_mode_passes_the_projects_dot_env_dsn`, `a_dot_env_dsn_is_never_used`,
  `a_second_dot_env_dsn_the_environment_does_not_set_is_never_used`,
  `a_dot_env_test_or_environment_dsn_wins`.)
- **A static or immutable asset carries no CSRF cookie.** The CSRF
  middleware set its cookie on every GET, also on the hashed Sky.Spa wasm and
  JS, `/_sky/live.<hash>.js`, `spa-boot.<hash>.js`, a static mount and a
  precompressed `.br` / `.gz` file. A response with `Set-Cookie` is not cached
  by a CDN, so every Sky.Spa app behind one served its wasm from the origin. A
  GET or HEAD now gets the cookie only when the response is not an asset: an
  HTML page always does. A script, wasm, style, image, font, audio, video or
  opaque-bytes response, one whose Cache-Control says `immutable`, or one
  whose path has an asset extension never does. A JSON or text route keeps it.
  A POST response still issues it. Only a response that sets the cookie is
  marked `Vary: Cookie` and `Cache-Control: private`, so an asset keeps its
  own `Cache-Control` (`public, max-age=31536000, immutable` stays as sent).

## v0.29.0 — Real-world capabilities (2026-10-29)

### Added

- **`Std.Db.Store` query builders: grouped aggregates, projections, newest
  row per key, escaped text match, column conditions and JSON keys.** Each
  builds data that the terminal checks against the codecs, renders for the
  connection's dialect and binds by parameter, so a wrong name is `Err` before
  any statement runs.
  - `groupBy` + `aggregate codec [ key, keyAs, countAs, countIfAs,
    countDistinctAs, sumAs, minAs, maxAs ]` + `having`, read with `toRows`.
    Kinds and nullability are checked (a `minAs` without `groupBy` needs a
    `Maybe` field, a `Bool` column has no min or max).
  - `select`, `selectAs` (explicit sources, `jsonText` too), `selectColumn
    "col" Codec.string` (a `List String`), `distinct`, and `latestPer [ keys ]
    "newestBy"` (the newest row per key: NULL is never the newest, a tie goes
    to the larger primary key).
  - `contains`, `startsWith`, `endsWith` (case-sensitive on both dialects;
    `%`, `_` and `!` literal), `eqCi` and `containsCi` (ignore case). An empty
    needle matches every non-NULL row.
  - `eqCol`, `neqCol`, `gtCol`, `gteCol`, `ltCol`, `lteCol`: a column against
    a column of the same kind.
  - `jsonText "props" "source"`: one key of a JSON text column, wherever a
    column name goes. A JSON boolean reads `"true"` / `"false"` on both
    dialects.
  - `toSql conn q`: the SQL text and parameters a query renders, or its `Err`.
  - `count` counts the rows a `distinct` / `latestPer` / `aggregate` query
    returns.
  The same conformance suite runs on SQLite (`conformance`) and on PostgreSQL
  (the new harness gate `store-query-postgres`, T3, with the CI DSN).

- **`Std.Db.Store` joins of two stores and subquery conditions.** One SQL
  statement per call, the same on SQLite and PostgreSQL, every name checked
  against its own codec before the query runs.
  - `join : Store a -> Store b -> JoinOn -> Query ( a, b )` and `leftJoin :
    … -> Query ( a, Maybe b )`, with `on "customer_id" "id"` or `onAll [ … ]`,
    read with `toPairs` / `toPairsMaybe`. `whereLeft` / `whereRight` and
    `orderLeftAsc` / `orderLeftDesc` / `orderRightAsc` / `orderRightDesc`
    read one side; a name both stores have is written `"a.col"` / `"b.col"`.
    On a `leftJoin`, `whereRight` goes into ON (it never drops a left row) and
    a right column needs a `Maybe` field. `select`, `groupBy` + `aggregate`
    and `count` take a join. A join of three tables is not expressible, and
    `whereLeft` / `orderLeft*` on a query that is not a join is an `Err`.
  - `inQuery "batch_id" (Store.query batches |> … |> Store.column "id")`,
    `notInQuery`, `exists store (correlate "customer_id" "id") cond`,
    `notExists`, `correlateAll`: a subquery in any `Cond`, so
    `Store.deleteWhere conn rows (Store.inQuery …)` is one atomic statement.
    The subquery leaves out NULLs, so `notInQuery` is right when the inner
    column holds NULL.
  - Every Store read now goes through one kernel, `Db_queryObjectGroups`
    (one JSON object per column group, `a__` / `b__` for a join). The
    memoised-read warning (a top-level `Store.all` CAF) keeps firing on it.

- **`Std.Db.Store`: one migrate rule, indexes and `defaultFloat`.**
  `Store.migrate` (and `sky db push`) and `sky db migrate --gen` now follow
  one rule (user decision D1): "A `Maybe` field gives a nullable column, any
  other field gives NOT NULL. A declared builder default wins (`defaultInt` /
  `defaultText` / `defaultBool` / `defaultNow`, plus a new `defaultFloat`),
  else the zero value of the type. Existing columns are never altered. No
  builder makes a required field's column nullable."
  - Both paths render an added column through one Go function
    (`renderAddColumn`), so the DDL is the same per dialect by construction.
    A parity fixture (`runtime-go/rt/testdata/migrate_parity.json`) is
    checked by a Rust test (the diff gives the fixture's ops) and by Go tests
    on SQLite and PostgreSQL (`Store.migrate` runs exactly the SQL of
    `renderMigOp` of those ops).
  - A required JSON (blob) field is NOT NULL too. Its DEFAULT is the JSON of
    that field's OWN zero (new `Codec.fieldZeros`: its value in the blank
    record of `Codec.auto`, or its codec's zero in a `Codec.object` codec),
    a SQL string literal with its quotes escaped, the same on both paths and
    both dialects. A `Codec.list` field beside a `taggedUnion` field still
    gets `DEFAULT '[]'`: one field with no zero does not take the others'
    away (`Codec.zeroJson`, the zero of a whole value, stays `Nothing` for
    such an object, as a nested field needs). A required enum field (a
    `Codec.enum` field, or a nullary custom type under `Codec.auto`) is a
    TEXT column whose DEFAULT is the enum's first name (the witness's name
    under `Codec.auto`), never `''`, which no enum decodes. A plain String
    column keeps `''`. The schema dump carries the value as the column's
    `zero`, so `--gen` writes it as the addColumn op's default. A field with
    no zero (a `taggedUnion`, `result` or `Codec.error` field of a
    `Codec.object` codec, or an object field holding one) is
    `NOT NULL` with no default: `Store.migrate` is `Err` on a table with 1 or
    more rows, and a migration file fails and rolls back with the same
    advice. A `unique` column is added, then given a unique index; a
    required unique column on a table with 2 or more rows is `Err` (the same
    count at which a `sky db migrate` file fails).
  - A `defaultNow` column added on SQLite holds the time of the ALTER in the
    rows that exist (SQLite refuses `datetime('now')` in ADD COLUMN), and
    `insert` / `insertMany` / `upsert` bind the app clock for a new row. On
    PostgreSQL the column is `DEFAULT now()` and the database stamps it.
    `defaultNow` and `touchOnUpdate` need a text column.
  - `Store.index [ cols ]`, `Store.uniqueOn [ cols ]` (required columns
    only) and `Store.uniqueWhere [ cols ] cond` (a partial unique index, the
    condition written as constants). `create` and `migrate` create them, and
    `migrate` creates a declared index that is missing. The name is
    `ix_<table>_<h>` / `ux_<table>_<h>` (8 hex digits of a hash of the
    definition), looked up by table and name. `Store.Table` has a new field
    `indexes`; `Std.Db.Schema.toProject` carries `withIndex` /
    `withUniqueIndex` into it, so `sky db push` and `--gen` see them.
  - `--gen` emits `addIndex` / `dropIndex`. Every migration file, old or
    new, renders with one rule (no op version, no header).
  - `sky db migrate`: the `_sky_migrations` ledger keeps a checksum of each
    migration file's ops (a canonical form, the same on every dialect), not
    of the SQL they render to, and a `kind` column. A renderer change never
    makes an applied file look edited. A v0.28 ledger is upgraded on the
    first migrate: the column is added and each applied op file is
    re-stamped once, with a log line. Hand-written `Db.migrate` SQL keeps
    the SQL-text checksum. See `docs/migration/v0.29.md`, "sky db migrate:
    one rule for every migration file".

- **`Std.Image.Canvas`: draw an image on the server.** A `Canvas` is a
  persistent display list: `blank` or `fromImage`, then `rect`,
  `roundedRect`, `ellipse`, `arc`, `line` (a `Paint` is `Fill colour` or
  `Stroke width colour`), `paste` and `pasteCanvas` through a `Mask`
  (`roundedMask`, `ellipseMask`, `alphaMask`), `blur` (three box passes,
  O(width x height) whatever the sigma), `resize` (`Nearest`, `Bilinear`,
  `CatmullRom`, `Lanczos`) and `text` with a TrueType or OpenType font
  (`loadFont`, `fontFromBytes`, a `.ttc` by index, or the built-in
  `defaultFont`, Go Regular). `measure` gives a text's width, height, ascent
  and descent. Each step is O(1) and touches no pixel; `encode` draws the list
  once and writes PNG, JPEG, GIF or lossless WebP. Errors that depend on the
  input are the `Err` of `encode`, in the domain `"image"`: `colour_range`,
  `canvas_too_large` (over 16384 on a side), `too_many_pixels`, a pasted image
  that does not decode. `pixelDiff tolerance a b` counts the pixels two images
  differ in, for tests. Server only, like `Std.Image`. Shapes and text use
  `golang.org/x/image` (already a dependency); no cgo.

- **`Std.Image`: animated GIF, `Gif` and `WebpLossless` output, `frames` and
  `reduceFrames`.** `Format` gains `Gif` and `WebpLossless`. Written as `Gif`
  or `Preserve`, an animated GIF keeps every frame: `resizeToFit`,
  `thumbnail`, `crop`, `trim`, `toAlpha` and `whiteToAlpha` run on each frame
  as it is shown (composed onto the logical screen with its disposal applied:
  none, background, restore previous), and each frame keeps its delay and
  disposal and the file its loop count. Frames are decoded, processed, mapped
  to a palette (exact at 256 colours or fewer, else median cut with
  Floyd-Steinberg dithering) and written one at a time. Comment and other
  application extensions are dropped; only the NETSCAPE loop is written.
  `frames : String -> Task Error Int` counts the frames from the block
  structure (no decode). `reduceFrames n` keeps 1 frame in n and adds the
  dropped delays to the kept frame. `WebpLossless` is an in-tree pure-Go VP8L
  encoder (subtract-green, the 14 predictors per tile, colour indexing with
  pixel bundling, colour cache, LZ77 with a hash chain, canonical Huffman);
  its output decodes pixel-exact with `golang.org/x/image/webp` and libwebp's
  `dwebp`. WebP input (lossy or lossless) is now read too.

- **`sky run` passes arguments to the program.** Everything after `--` goes to
  the program, as with `go run` and `cargo run`: `sky run src/Main.sky -- a "b
  c"` gives `System.args ()` the arguments `a` and `b c`. A flag after `--`
  belongs to the program (`sky run src/Main.sky -- --help`). Without `--` the
  program gets no arguments, as before. This works for a plain app, a Sky.Spa
  entry (the backend gets them) and a `Std.App` entry.

- **Small core functions: `Char.isAlphaNum`, `Char.isSpace`, `List.map2`,
  `List.map3`, `List.unique` and `String.indexes`.** All pure, so they run on
  the client and the server. `Char.isAlphaNum` is `isAlpha || isDigit`
  (Unicode, like both). `Char.isSpace` is the Unicode White_Space property,
  the set `String.trim` removes. `List.map2` / `map3` apply a function pairwise
  and stop at the shorter list, as in Elm, in one pass with one allocation and
  no tuples: with a typed callback the lowering calls a typed runtime twin
  (`rt.List_map2T`), which over 1,000,000 Ints is about 35x faster than
  `List.map` over `List.zip`, with 1 allocation instead of 2,000,006.
  `List.unique` keeps the first occurrence of each `comparable` value, in
  order, in O(n) expected time. `String.indexes sub s` gives the start of
  every non-overlapping occurrence of `sub`, counted in characters (the unit
  of `String.slice`), O(n); an empty `sub` gives `[]`, as in Elm.

- **Regex matches with positions and capture groups: `Regex.findMatch`,
  `Regex.findAllMatches` and `Regex.replaceWith`.** Each match is a
  `Regex.Match`, Elm's shape: `{ match : String, index : Int, number : Int,
  submatches : List (Maybe String) }`. `index` counts characters, the unit of
  `String.slice`, never bytes, so it stays right after `£` or `─`. A capture
  group that did not take part is `Nothing`. `replaceWith pattern f s` builds
  each replacement from the whole match. Pure (client and server), linear in
  the input. An invalid pattern gives no match, like the other Regex functions.

- **`Process.runCommand` and `Process.withStdin`: standard input and a
  structured result.** `runCommand` runs a command built with
  `Process.command` and the `with*` helpers to completion and returns
  `{ code, stdout, stderr }` (`Process.Completed`). A non-zero exit is a result,
  not an `Err`; only a child that cannot start is an error. `withStdin text`
  gives the child that text on its standard input, then end of file, so a
  script reaches `psql -f -` or `sh` without squeezing it into an argument;
  with `spawn` the runtime writes it and closes stdin. Server side only. Both
  outputs are held in memory: use `spawn` for a long-running or chatty child.

- **`Native.selection` and `Native.setSelection`: read and set a text
  control's selection.** `selection elementId` yields
  `{ start, end, text }` (`Native.Selection`) for a textarea or a text input;
  `setSelection elementId start end` selects a range (clamped to the value),
  focuses the control and records the range, so a later `insertAtCursor` from
  a menu button replaces it. Positions are characters, the unit of
  `String.slice`; the runtime converts from the browser's UTF-16 units. A
  control that is not focused reports the last selection the person made in
  it, the same rule as `insertAtCursor`, with the same errors. A Sky.Spa
  client capability: `Err Unavailable` on Sky.Live, a server, a CLI or a TUI.

- **Every collection function states its cost.** Each exported function of
  `Sky.Core.List`, `Dict`, `Set`, `Array` and `String` has a `-- Cost:` line
  in its doc comment, so `sky doc` shows it, including what stays O(n)
  (`List.append` copies both lists). A test
  (`rust/crates/project/tests/collection_cost_lines.rs`) fails when a new
  export has none. `Dict.size` and `Dict.isEmpty` on a typed dict are now
  O(1) (`rt.Dict_sizeT` / `Dict_isEmptyT`).

- **`Sky.Core.Array`: Elm's persistent array.** `empty`, `initialize`,
  `repeat`, `fromList`, `isEmpty`, `length`, `get`, `set`, `push`, `toList`,
  `toIndexedList`, `map`, `indexedMap`, `foldl`, `foldr`, `filter`, `append`
  and `slice`, over a 32-way persistent trie with a tail
  (`runtime-go/rt/array_trie.go`): `get` / `set` O(log32 n), `push`
  amortised O(1), `length` O(1). Every value is immutable; `set` copies one
  path and shares the rest. `get` / `set` out of range give `Nothing` / the
  array unchanged, as in Elm. `==` compares elements, `toString` prints
  `Array.fromList [ … ]`, and an Array in a Sky.Live model survives the
  session store (gob). Pure: client and server. A new module, so no existing
  program changes; read it qualified, since its names match List, Dict and
  String.

- **`x :: xs` is amortised O(1).** A typed `::` lowered to
  `rt.AsListT[T](rt.List_cons(any(x), any(xs)))`, which reflect-widened the
  whole tail and narrowed it back on every cons: an accumulator loop of n
  conses was O(n²) (32,000 conses took 13 s). It now lowers to the typed twin
  `rt.List_consT[T]`, which writes into free room in front of the list's
  backing block, claimed with one compare-and-swap, so no other list can see
  the slot (`runtime-go/rt/list_block.go`). 1e6 conses then `List.reverse`
  take about 0.03 s. A list under 32 elements is copied exactly, as before.
  Three shapes still copy (replacing a head, two conses onto one shared tail,
  the first cons onto a list that is not a cons block); `Sky.Core.List`
  states them, and the space cost: an old list keeps its whole block alive.
  The `List.cons` value in a typed slot, the erased `[]any` cons, and typed
  `xs ++ ys` (which claims room in front of `ys` when it can) use the same
  blocks. `List.reverse`, `List.take` and `List.drop` over a typed list lower
  to their typed twins (`take` / `drop` are now O(1) re-slices). Go code
  called through FFI must treat a slice argument as read-only
  (`docs/ffi/boundary-philosophy.md`).

- **`Dict` and `Set` are persistent: `insert` and `remove` are O(log n).**
  A Dict was a Go map that every `insert` / `remove` copied, so a fold that
  built a Dict was O(n²) (1e4 updates took 1.2 s, 4e4 took 20 s). A Dict is
  now `rt.SkyDict[V]` (`runtime-go/rt/dict_persistent.go`): a flat array of up
  to 16 entries, then a 16-way hash array mapped trie with a seeded hash. An
  update copies one path and shares the rest; the old Dict is unchanged.
  `xtask perf-gate` `dict-counts` (1e6 updates over 1e5 keys) runs in about
  0.9 s, with 7.8 allocations per update. Small dicts got faster, not slower:
  at 1 to 64 entries an insert takes 0.03x to 0.38x the old time and a lookup
  at most 1.06x (`docs/perf/runs/dict-hamt-20261028/`). `get` / `member` /
  `insert` / `remove` over a typed dict call typed twins (`rt.Dict_getIntT`,
  `rt.Dict_insertStrT`, `…ProbeT` for other key types), an erased kernel keeps
  the dict's value type, and a callback whose parameter is a Dict now takes
  the typed eta path (no `reflect.Call` per element). Key encoding, the D1
  probe of the bare key a `Std.Db`, JSON or FFI map holds, ascending-key
  enumeration, `==`, `toString`, JSON, `Codec.auto`, `Std.Db` rows, HTTP
  headers and the Sky.Spa wire keep their behaviour. `Set` sits on the same
  store, and a Set in a Sky.Live model now survives the session store (gob).
  One change: the stored form of a Dict in a Sky.Live session is new, so a
  session saved by v0.28 whose model holds a Dict is dropped once on upgrade
  (see Migration).

- **`String.uncons`, `String.foldl` and `String.foldr`, and String kernels that
  walk instead of copying.** `uncons s` gives `Just ( first, rest )` in O(1),
  and the rest shares the bytes of `s`; over a proven string it returns its
  tuple by value (`rt.String_unconsT`), so a character loop allocates nothing
  per character. `foldl` / `foldr` fold over the characters in O(n).
  `slice`, `left`, `dropLeft` (O(k) for index k), `right` and `dropRight`
  (O(k) from the end) walk to the index and return a substring, where they
  converted the whole string to runes before (O(n) time and 4n bytes per
  call). Over a proven `Int` and `String` they lower to typed twins, and so do
  `toList`, `fromList`, `concat` and `slice`. The erased kernels take a Go
  string without the `fmt.Sprintf` copy, and `concat` / `join` size the result
  once. Every index counts Unicode code points; this is now stated in the
  module and in `docs/stdlib.md`. A per-character `slice` loop over a string
  of 4 kB or more uses a one-entry index cache, with the limits stated in
  `runtime-go/rt/string_fast.go`. One change for invalid UTF-8: the walking
  kernels keep an invalid byte inside the result as it was (the rune round
  trip replaced it with U+FFFD); valid text gives the same bytes as before.

- **`xtask perf-gate`: a collection performance gate.** Six Sky programs
  under `tests/perf/` (cons and reverse of 1e6 Ints; a fold of 1e6 Ints into a
  `Dict` of counts with 1e5 keys; `String.toList` and `fromList` over 4M code
  points; a character tokeniser with `String.uncons`, against
  `Regex.findAll`; cons over `List ()`; eight Tasks that each cons their own
  1e5 list) run at n and 4n. The gate requires `t(4n)/t(n) <= 6` (quadratic
  growth gives 16), an allocation budget per element, no erased cons on a
  typed tail and a 3 s ceiling (`--strict`: 1 s). It reads the counters from
  `SKY_RT_MEMSTATS_ON_EXIT=1`, which makes a normal exit print one JSON line
  with `runtime.MemStats` to stderr. It runs in the release gate.

- **The `go build` time limit is configurable.** `sky build`, `sky check` and
  `sky run` stop a `go build` after 10 minutes, so a wedged Go toolchain cannot
  hang a build. A slow runner can now raise it: `--go-build-timeout 15m` (or
  `SKY_GO_BUILD_TIMEOUT=900`). The value is whole seconds or a whole number with
  an `s`, `m` or `h` unit; a value that does not parse is an error, never a
  silent fall back. The message for a stopped build names both.

- **`App.withPersistExclude [ "siteConfig", … ]`: model fields a reload never
  takes from an earlier page.** For values the server owns (site settings, a
  feature flag, the server clock). On a client target (`web:app` and the other
  Sky.Spa targets) the fields are left out of the model kept in
  `localStorage` and come from the server-rendered seed on a full load, so a
  stale stored copy cannot paint the first frame (`Spa.withPersistExcludeFields`
  on a hand-written `Spa.app`). On Sky.Live a full page load of an existing
  session refreshes them from `init` (`Live.withRefreshOnLoad`). A session
  field is never left out.

- **`App.withSessionLifetime seconds` and `SKY_SPA_SESSION_LIFETIME`** set how
  long a Sky.Spa sign-in lasts: the signed token's lifetime and the `sky_spa`
  cookie's `Max-Age` (default 30 days; the variable, a Go duration or whole
  seconds, wins over the builder).

- **`Std.Xml`, `Std.Xml.Decode` and `Std.Xml.Encode`: safe XML on the
  server.** `Xml.parse` reads a document into an opaque `Node` (`name` is the
  local name, `namespace` the URI, `attributes`, `children`, `text`).
  `Std.Xml.Decode` reads it into your types in the style of `Json.Decode`
  (`element`, `list`, `attribute`, `at`, `inNamespace`, `map`..`map5`,
  `oneOf`); a failure names its path, such as `/feed/entry[3]`.
  `Std.Xml.Encode` writes XML (`element`, `text`, `cdata`, `xmlns`,
  `document`); `encode` is total and `encodeStrict` refuses a character or
  name XML cannot carry. The parser refuses any DOCTYPE (so billion-laughs and
  external entities cannot work), reads UTF-8, US-ASCII, ISO-8859-1 and
  Windows-1252, and bounds size, depth, nodes and attributes (`Limits`,
  `parseWith`, `HtmlEntities` mode for `&nbsp;`). Failures are `InvalidInput`
  in the domain `"xml"` with a code (`too_large`, `too_deep`,
  `too_many_nodes`, `too_many_attributes`, `doctype`, `charset`,
  `malformed`). The accessors call typed runtime twins, so a read narrows
  nothing.

- **`Codec.toXml` and `Codec.fromXml`.** A codec reads and writes XML with no
  hand-written decoder: a record is one element per field, a list repeats the
  element, a `Nothing` field is left out, a `taggedUnion` variant, a `result`
  and a `dict` have their own element shapes, and a field can also be read
  from an attribute. Names are local names, so a namespaced document (a SOAP
  body) reads by the codec's names. `Codec.jsonSchema` output is unchanged.

- **`Std.Zip`: safe ZIP archives.** `read`, `readWith`, `readEntry`, `list`,
  `write` and `writeWith` return a `Result`. Reading counts bytes while it
  inflates under `Limits` (entries, bytes per entry, total bytes, compression
  ratio), and refuses zip-slip names, repeated names, symbolic links,
  encrypted entries and unknown methods. `write` gives the same bytes for the
  same entries. Failures are `InvalidInput` in the domain `"zip"` with a code.

- **`Std.Office.Xlsx`: read and write Excel workbooks.** `read` / `readWith`
  give a `Workbook` of sheets whose rows are `Cell`s (`Empty`, `Text`,
  `Number`, `Boolean`, `Date`, `Formula` with its cached value, `Failure`), with
  each sheet's visibility, merged ranges, column widths, frozen panes and list
  validations. Rows keep their index. Dates come from the number format
  (built-in and custom), with Excel's phantom 1900-02-29 and 1904 workbooks
  handled. Shared strings and worksheets are streamed; rich text is joined,
  phonetic runs are skipped, and a shared formula's followers get their own
  references. `sheetNames` reads the workbook part only. `write` takes
  `SheetSpec`s of `CellSpec`s (`text`, `number`, `int`, `bool`, `date`,
  `formula`, `failure`, `empty`, `fromCell`) styled with `bold`, `italic`,
  `fontSize`, `fill`, `numberFormat` and `wrap`; styles are deduplicated, a
  date is a serial with a date format, and a formula is written with no
  cached value and a request to compute it on open (LibreOffice does, which
  `scripts/office-second-reader-e2e.sh` checks). The same sheets give the
  same bytes. `Limits` bound sheets, rows,
  columns and cells (gaps count), on top of the zip limits. Failures are
  `InvalidInput` in the domain `"office"` with a code (`sheet_name`,
  `no_visible_sheet`, `validation_too_long`, `range`, `too_many_cells`, …).

- **`Std.Office.Docx`: read and write Word documents.** A document is a list
  of `Block`s: `Heading` (0 for the Title style, 1 to 9), `Paragraph`,
  `ListItem Bulleted|Numbered level` and `Table`, with runs that keep bold,
  italic and hyperlinks. Reading finds headings by style name (so localized
  style ids work) and outline level, list kinds from the numbering part, skips
  tracked deletions, flattens content controls, and never reads drawings, text
  boxes or embedded objects. `write` makes the styles, a bullet and a numbered
  list (each run of numbered items starts at 1) and refuses a link that is
  not http, https, mailto or `#anchor` (`unsafe_link`). `toText` gives the
  plain text, pure, for a search index. Both modules run on the server and
  read every part through the `Std.Zip` and `Std.Xml` readers, under one
  tokeniser (`xmlStreamSafe`) that `Std.Xml.parse` now also uses.

- **`Std.Db.Store` writes: insert-or-ignore, counter and partial upsert,
  expression SET, insert from a query, RETURNING.** Each is ONE statement,
  checks every column against the codec before it runs, and binds every value.
  - `insertOrIgnore` (`ON CONFLICT DO NOTHING`, 1 or 0: of two concurrent
    calls with one key exactly one gets 1) and `insertOrIgnoreOn [ cols ]`.
  - `upsertWith conn store row { conflictOn, onConflict }` with
    `addExcluded` (`c = t.c + excluded.c`), `keepMin` / `keepMax` (one CASE
    text on both dialects, a NULL side gives the other value) and
    `setExcluded`. `conflictOn` is the primary key, a `unique` column or a
    `uniqueOn` set of required columns. It returns rows affected (`upsert`
    still returns the key of an Int-keyed store).
  - `updateSet conn store cond [ setCol / setValue / setWhen ]`, with `keep`
    and `otherwise v` for the ELSE of `setWhen`; each CASE parameter is cast
    to the column type, so it works on PostgreSQL for `Int` and `Bool`.
  - `copyInto` / `copyIntoOrIgnore conn target query [ ( col, from / const ) ]`
    (`INSERT … SELECT` from any query, an `aggregate` roll-up included).
  - `insertReturning`, `updateFieldsReturning`, `deleteWhereReturning`
    (`… RETURNING`, decoded by the codec; a refused write is `Err`, and a
    GET server-side render suppresses them like `Db.exec`).
  - Two new `Db` kernels: `Db_objectSqlValues` and `Db_writeReturningObjects`.
  - Docs: the like note now names `\` too, and a paragraph says why there is
    no regex condition (SQLite has no built-in `REGEXP`: match a normalised
    column with `contains`). Counters kept by triggers stay raw SQL.

### Migration

The full list, with old and new code, is `docs/migration/v0.29.md`.

- **`Codec.maybe` reads only `null` as `Nothing`.** Its decoder turned any
  value the inner codec could not read into `Nothing`, so `"x"` in a
  `Maybe Int` field, a name that is not one of an enum's, or a bad element of
  a `List (Maybe a)` vanished with no error, in `Codec.fromJson`, Sky.Spa wire
  decoding and `Std.Db.Store` reads alike. Now any value other than `null`
  must decode as the inner value, and one that does not makes the decode an
  `Err` naming where it failed. Values a codec wrote itself read back as
  before. A `Codec.fromJson` of third-party JSON that puts a value of another
  type where the codec expects a `Maybe` (`""` for a missing number) was
  `Nothing` and is now an `Err`: repair the input, or read that payload with
  `Sky.Core.Json.Decode` and `Decode.maybe`. `Codec.error` is unchanged: its
  `details` stay the one lenient `Maybe`, so details from a newer peer read
  as no details.
- **`Std.Db.Store` exports `contains`, `startsWith`, `endsWith` and `select`
  (breaking for two `exposing (..)` imports).** `Sky.Core.String` and
  `Sky.Core.Regex` export `contains`, `Sky.Core.String` `startsWith` and
  `endsWith`, `Std.Html` and `Std.Db.Table` `select`. A bare use under
  `import Std.Db.Store exposing (..)` and one of those is `[E1012]`; write
  `Store.select` (Store is meant to be imported qualified). The join and
  subquery builders add `column` (Std.Ui, Std.Ui.Keyed), `exists`
  (Sky.Core.File), `join` (Sky.Core.String, Sky.Core.Path) and `on`
  (Std.Html.Events) to the same rule: write `Store.join`.

- **`Std.Db.Store` refuses bad names before any statement (behaviour
  change).** `findBy` and `delete` refuse a column that is not in the codec.
  Every verb refuses a table name outside `[A-Za-z_][A-Za-z0-9_]*` (at most
  63 bytes), a `primaryKey` that is not a column, and a builder (`unique`,
  `defaultText`, `generated`, …) that named an unknown column. A negative
  `limit` or `offset` is `Err`. Each is `Err (InvalidInput …)` naming the bad
  name; before, the SQL ran or the builder was silently ignored.

- **`Std.Db.Store` on PostgreSQL sorts NULLs like SQLite (behaviour change).**
  An order term on a nullable column now renders `NULLS FIRST` ascending and
  `NULLS LAST` descending on both dialects. PostgreSQL put NULLs last
  ascending and first descending before. A term on a required column is
  unchanged.

- **`Std.Db.Store.migrate` adds a required column NOT NULL (behaviour
  change).** It added every new column nullable and ignored a declared
  default. It now adds `NOT NULL DEFAULT <declared, else zero>` for a
  non-`Maybe` field. An existing column is never altered: a column an older
  `migrate` added nullable stays nullable. `Store.Table` has a new field
  `indexes` and `problems` (a hand-built `Table` adds `indexes = [], problems = []`), and `Store.index`
  is a new name that meets `Json.Decode.index` and `Std.Db.Table.index`
  under two `exposing (..)` imports (`[E1012]`; write `Store.index`).

- **A query that hit a row error now fails (behaviour change).** `Db.query`
  and the Store readers return `Err` for an error after the first row, where
  they returned the rows before it.

- **`Std.Image.Format` has two more constructors (breaking for a `case` that
  lists every one).** `Gif` and `WebpLossless` join `Jpeg`, `Png` and
  `Preserve`. A `case` on `Format` with no `_` branch fails to compile with a
  missing-pattern error; add the two branches or a `_`.

- **`Image.Preserve` keeps a GIF a GIF (behaviour change).** Before, a GIF
  under `Preserve` became a PNG of its first frame. Now it stays a GIF, with
  every frame of an animation. Code that saved the output of `Preserve` under
  a `.png` name for a GIF input should pass `Image.Png` to keep the old
  output, or save under `.gif`. A WebP under `Preserve` is now a lossless
  WebP (WebP input was refused before). `toAlpha` and `whiteToAlpha` of an
  animated GIF now give an animated GIF; of any other image, PNG as before.

- **Std.Image refuses an image over 100 megapixels (behaviour change).** Each
  function that decodes reads the header first and refuses an image over
  100 megapixels (width x height), a GIF of more than 1,000 frames, or a GIF
  of more than 250 million pixels over its frames, with `InvalidInput` in the
  domain `"image"` (codes `too_many_pixels`, `too_many_frames`,
  `too_many_frame_pixels`). An image that size used to decode (400 MB or more
  as RGBA). Resize such an image before upload, or check `Image.dimensions`
  first and tell the user. `dimensions` and `frames` never refuse.

- **`Sky.Core.Regex` takes a compiled `Regex` (breaking).** A new opaque type
  `Regex`; `Regex.fromString : String -> Result Error Regex` is the only
  constructor, and `contains` (also `match`), `find`, `findAll`, `findMatch`,
  `findAllMatches`, `replace`, `replaceWith` and `split` take the compiled
  value instead of the pattern String. `Regex.never` matches nothing. Before,
  each call compiled the pattern again and an invalid pattern silently matched
  nothing; now it is an `Err` (kind `InvalidInput`) with the RE2 error text. A
  LITERAL pattern (a plain string, or a triple-quoted string with no `{{ }}`)
  is checked when the program compiles: an invalid one is the new `[E2014]`
  INVALID REGEX, with source context and Go's own error text (the check is a
  port of Go's `regexp/syntax` validation, compared with Go on a table and
  4,000 generated patterns). Old code fails to compile with a type error whose
  hint names the change. A `Regex` cannot be encoded (`Codec.auto` refuses
  it). Every in-repo use (the `Std.Ai` modules, the examples, the tests) is
  migrated. See `docs/migration/v0.29.md#regex-takes-a-compiled-regex` and
  `docs/errors/E2014-invalid-regex.md`. The two new names collide with
  existing ones under `exposing (..)`: `contains` with `Sky.Core.String`, and
  `fromString` with `Sky.Core.Bytes`, `Sky.Core.Secret`, `Std.Decimal` and
  `Std.Money`. A bare use under both `exposing (..)` imports is `[E1012]`;
  qualify it (`Regex.contains`).

- **Sky.Live sessions that hold a Dict start fresh once.** A Dict is now a
  persistent value with a new stored form. With a SQLite, PostgreSQL or Redis
  session store, a session saved by v0.28 whose model holds a `Dict` cannot be read by
  v0.29.0: the runtime logs `failed to decode
  session … written by an older Sky and holds a Dict or a Set … the visitor
  starts a new session` and serves `init`, as for an expired session. There
  is no panic and no half-read model. Sessions without a Dict, the memory
  store and `App.withDurable` snapshots (JSON) are not affected. Nothing to
  do; expect a visitor with such a session to see a fresh page once after
  the deploy.

- **Go code reached through FFI must not change a list argument.** A list
  built by cons now shares memory with the older lists it was built on, so a
  Go function that sorts a slice argument in place also changes them. Copy
  first (`slices.Clone`). See `docs/ffi/boundary-philosophy.md`.

- **New stdlib names `foldl` and `foldr` in `Sky.Core.String`.** A module that
  imports `Sky.Core.String exposing (..)` together with `Sky.Core.List` or
  `Sky.Core.Dict` `exposing (..)`, and uses the bare name, now gets `[E1012]`
  at the use. Qualify the name (`List.foldl`), or narrow one `exposing` list.

- **New stdlib names `map2`, `map3` and `unique` in `Sky.Core.List`.** A
  module that imports `Sky.Core.List exposing (..)` together with
  `Sky.Core.Maybe`, `Sky.Core.Result`, `Sky.Core.Task`, `Sky.Core.Json.Decode`
  or `Std.Db.Decode` `exposing (..)` (for `map2` / `map3`), or with
  `Std.Db.Schema`, `Std.Db.Store` or `Std.Db.Table` `exposing (..)` (for
  `unique`), and uses the bare name, now gets `[E1012]` at the use. Qualify the
  name (`Maybe.map2`, `Schema.unique`), or narrow one `exposing` list.

- **A value defined in terms of itself no longer compiles.** A program with a
  cycle of values (`a = b + 1` and `b = a * 2`, `xs = 1 :: xs`) used to pass
  `sky check` and then hang or fail `go build`; it is now `[E1018]` at the
  first value of the cycle. Such a program never worked, so only code that was
  never run is affected. Give one value a base case, or a parameter.

### Fixed

- **`Std.Db.Store` never stores or reads a value of the wrong kind with no
  error.** A `SqlValue` reached the database to be converted: SQLite's
  `CAST('abc' AS BIGINT)` is 0, so `setWhen` / `otherwise` wrote 0 with
  `Ok 1`, a `2.7` in an integer column truncated on SQLite and rounded on
  PostgreSQL, and `SqlString "abc"` into a `Maybe Int` column stored `'abc'`
  and read back `Nothing`. One rule, the same on both dialects, is now checked
  before any statement (`docs/skydb/overview.md`, "Value kinds"): a written
  value (`updateFields`, `setFields`, `setValue`, `setWhen`, `otherwise`,
  `const`, a `defaultWith` result) must be of the column's kind, `SqlNull`
  only into a `Maybe` field, an enum column takes one of its names and a JSON
  column JSON its codec reads. A compared value follows the kind rule, a
  `SqlString` on an int, real or bool column is read as the column's kind
  (text that is not a value of it is an `Err`), and `SqlNull` is refused (it
  never matched). A declared default (`defaultText` / `defaultInt` /
  `defaultBool` / `defaultFloat`, a `Schema.Table` default, an `addColumn` op)
  must fit its column, because `migrate` writes it into the rows that exist.
  `adjust` needs a required `Int` or `Float` column.
- **A projection never reads a source its codec decodes as `Nothing`.** The
  `select` / `selectAs` / `selectColumn` / `Agg` / `copyInto` / `setCol` fit
  checks compared base kinds and nullability only, so a `List Int` column
  into a `Maybe (List String)` field, or a `String` column into a `Maybe` enum
  field, read `Nothing` in every row. They now compare the codecs
  (`Codec.schemaFitError`, new): a `Maybe x` field reads a source `x` or
  `Maybe x`, and a list, record or custom type is compared part by part.
- **A stored value that does not read as its column's kind is an `Err`, not
  `Nothing`.** The read kernel turned it into JSON null, which a
  `Codec.maybe` decoder reads as `Nothing`; now the `Err` names the table, the
  column and the kind. SQL NULL is still `Nothing`, and the shapes earlier
  versions wrote still read (an integer stored as text, an integral float,
  `1` / `0` bools, timestamps as text). A column that holds a value its
  `Maybe` field's codec reads as `Nothing` (JSON of another custom type, a
  projection into another type) is an `Err` naming the column, and so is JSON
  of another custom type written into such a column. A `selectRaw` result
  that leaves out a codec column is an `Err` naming it. On the write side, a codec value whose
  JSON is not of the column's kind is an `Err` naming the column, where the
  kernel wrote 0, false or the value's Go `%v` text.
- **A `Maybe` nested inside a JSON column never reads as `Nothing` by
  mistake.** The read and write checks above looked at top-level columns
  only, so an element of a `List (Maybe Shade)` (a taggedUnion or an enum)
  that was not a `Shade`, or a `Maybe` custom type inside a nested record,
  read as `Nothing` with no error, and `setValue` of such JSON ran when the
  record had a field with no zero. With `Codec.maybe` strict, such a row is an
  `Err` naming the table and the column (`column "palettes.xs" holds a value
  its field's codec does not read (…)`), and the write check reads the JSON
  with the column's own field decoder (`Codec.fieldReadError`, new). A JSON
  `null` element still reads as `Nothing`.
- **PostgreSQL takes a number into a TEXT column.** v0.28 created the column
  of a `Codec.maybe (Codec.maybe Codec.int)` field (also `float`, `bool`) as
  TEXT and wrote its text. v0.29 binds the value as a number, and pgx had no
  plan for an int64, float64 or bool into a TEXT parameter, so every write to
  such a table failed on PostgreSQL (SQLite stored the text). An int, float
  or bool argument now binds into a TEXT parameter as its text, and into any
  other parameter exactly as before. The column stays TEXT and sorts as
  text; `docs/migration/v0.29.md` has the one-time conversion.
- **SQLite writes and compares v0.28's text in a v0.28 TEXT Bool or Float
  column.** v0.29 bound a Go bool / float64 there, which SQLite stored as `1`
  / `7.0` beside v0.28's `true` / `7`, and `Store.eq "flag" (SqlBool True)`
  compared as the text `1`, so it missed every v0.28 row with no error. On
  SQLite, Std.Db.Store now marks each placeholder of a nullable `Float` or
  `Bool` column, and the runtime reads the column's declared type (once per
  connection pool and table): into a TEXT column it binds the text v0.28 wrote
  (`true` / `false`, `7`, `7.5`), into any other column the value as before.
  Every write keeps one spelling, and `eq`, `inList`, `setValue`, `setWhen`,
  `updateFields`, `insert`, `upsert` and `copyInto` match and write old and
  new rows alike. `Store.toSql` shows the SQL without the marks.
- **A JSON value with a key named like its column is written.** The write
  check of an open JSON column (`Json.Value`, a `taggedUnion`, a `dict`)
  searched the encoded record for the text `"<col>":null`, so
  `{"data":null,"errors":[]}` in a column `data` (a GraphQL-style payload)
  was refused as "reads the value as Nothing". The check, and the read check
  that a nullable column did not come back `Nothing`, now read the record's
  own key, not a substring of the text.
- **`Codec.auto` reads a `Json.Value` field.** The field lowers to Go `any`,
  and the decoder refused it ("cannot decode kind interface"), so every read
  of such a record failed. The blank's JSON value marks the field
  (`Codec.auto { data = Json.Encode.null }`), and the field now reads any
  JSON. An `any` slot whose blank holds anything else (a key type) is still
  never built from JSON. A `Maybe Json.Value` field needs a `Just` blank
  (`more = Just Json.Encode.null`) for the same reason.
- **`insertMany` and `upsert` compute a `defaultWith` column.** They left it
  out of the INSERT, so the row took the column's database default or NULL.
- **`Codec.maybe` over a list, a record or a union gives a nullable column.**
  In a `Codec.object` codec such a field was a NOT NULL blob column, so
  `Store.insert` of `Nothing` failed with a NOT NULL violation (a new table,
  and from this release a migrated one). It is now `blob?`, as `Codec.auto`
  already made it. Existing columns are not altered: an app that created such
  a table can make the column nullable by hand (`ALTER TABLE t ALTER COLUMN c
  DROP NOT NULL` on PostgreSQL, a table rebuild on SQLite).
- **A nested `Codec.maybe` no longer stores its value as text.** In a
  `Codec.object` codec, `Codec.maybe (Codec.maybe x)` gave a column kind the
  runtime did not know (`int??`), so the value was written as plain text and
  `Just (Just 5)` read back as `Just Nothing`, with no error. It is now one
  nullable column of the inner kind, as `Codec.auto` already made it. JSON has
  one `null`, so `Just Nothing` reads back as `Nothing`.
- **Builds use less memory: lowering types only the code the program
  reaches.** Lowering inferred the body types of every top-level function of
  every interned module, and the whole stdlib is interned, before it dropped
  the unused ones. A build's memory then grew with the size of the stdlib,
  not with the program, and the larger `Std.Db.Store` pushed the warm build
  of the 50-field benchmark app over its peak-RSS budget. Lowering now types
  only the functions reachable from `main`, `config` and the device slots.
  The emitted Go is unchanged. On a developer workstation the warm build of that
  app peaks at about 104 MiB instead of 136 MiB (`web`) and 164 MiB instead
  of 198 MiB (`web:app`), and its lowering phase takes half the time.
- **Embedded PostgreSQL: a crash no longer leaks a shared-memory segment.**
  After a SIGKILL, `--embed` clears the stale `postmaster.pid` before the next
  boot. That file is the only record of the dead postmaster's System V
  segment, so each crash leaked one. macOS allows 32, and once they were gone
  no PostgreSQL on the machine could start (`initdb`: "could not create shared
  memory segment"). Sky now releases the segment the file names before it
  removes the file, when this user owns it and nothing is attached.
- **`Std.Db.Store`: `pushProject` and `dumpSchema` refuse a builder
  problem.** A problem a builder recorded (an unknown column in `unique`,
  `index` or `uniqueOn`) did not travel with `Store.toTable`, so `sky db
  push` created the table and then failed on the index with a driver error,
  and `sky db migrate --gen` wrote it. `Store.Table` now has `problems`, and
  both refuse the table, naming the column, before any DDL.
- **`sky db migrate`: a required unique column added to a table with rows
  names the cause.** A `--gen` file adds such a column `NOT NULL DEFAULT
  <d>` and then a unique index; on 2 or more rows the index failed with the
  raw database error. The apply still rolls back, and now names the table,
  the column and the fix (a data step that gives each row its own value, or
  a `Maybe` field).

- **`Std.Db`: a row error after the first row is `Err`, not a short list.**
  `dbQueryRows` did not check `rows.Err()` after its loop. SQLite (modernc)
  steps inside `Next`, and pgx preloads one row, so an error after row 1 (a
  malformed JSON value, `SQLITE_BUSY`) ended the loop and `Db.query`,
  `Store.toList` and every typed reader returned `Ok` with the rows before
  it. Pinned by Go tests on both dialects and a conformance case.
- **`Std.Db.Store`: a `defaultText` value cannot change the column's flags.**
  The `touch` flag was found by a substring match, so
  `Store.defaultText "status" "untouched"` made every `Store.update` write the
  clock into `status`. A `|` in a default value started a new flag (`"a|u"`
  made the column UNIQUE, `"a|dnow"` changed the default), and `"a|b%c"`
  stored `'a'`. The value is now percent-encoded in the colspec and the
  flags are compared exactly.
- **`Std.Db.Store` on PostgreSQL: `Codec.autoCamel` stores work.** The DDL is
  unquoted, so PostgreSQL stores `priceMinor` as `priceminor`. The second
  `Store.migrate` failed with "column already exists", and reads gave NULL
  for every camelCase column (a required field failed to decode, a `Maybe`
  field was silently `Nothing`). Column lookups now fold case on PostgreSQL.
- **`Std.Db.Store` on PostgreSQL: `migrate` reads only the current schema.**
  A table of the same name in another schema on the `search_path` made
  `migrate` skip the CREATE and ALTER the other table.
- **`Std.Db.Store`: `findBy` and `delete` check the column name.** They put
  the column argument into the SQL unchecked, so `findBy conn s "id = id OR
  1" "x"` returned the first row and `delete` with it deleted every row on
  SQLite. Both now go through the checked query path.
- **`Std.Db.Store`: `offset` without `limit` works on SQLite, and a negative
  `limit` or `offset` is `Err`.** SQLite refused `OFFSET` without `LIMIT`
  (a syntax error), and a negative limit meant "no limit" on SQLite but an
  error on PostgreSQL.
- **`Std.Db.Store` migrate: a declared default is kept when a column is
  added (B9).** `Store.migrate` ignored `defaultInt` / `defaultText` /
  `defaultBool` / `defaultNow` on ALTER, and `--gen` wrote the zero value.
- **`Std.Db.Store`: a text primary key on SQLite refuses NULL (B8).** A
  non-integer PK had no NOT NULL, and SQLite then accepts a NULL key. A new
  table (and a v2 `createTable` op) makes every PK NOT NULL.
- **`sky db migrate`: an `addIndex` op checks its column names (B10).** They
  were put into the DDL unchecked.
- **`Std.Db.Schema`: `defaultNow` on a `timestamp` / `bigInt` / `int` column
  works.** It rendered `DEFAULT now()` on a BIGINT column, which PostgreSQL
  refuses in CREATE TABLE, and SQLite stored text that an Int field cannot
  read. An integer column now takes epoch milliseconds.
- **`Std.Db.Schema.toProject`: a default value with `|` stays a value.** The
  bridge put a `defaultText` value into the colspec without the encoding
  Store uses, so `"a|u"` made the column UNIQUE in `sky db push` and `--gen`.
- **`Std.Db.Store`: every verb checks the table name, the primary key and the
  builders' column names.** `all`, `create`, `insert`, `insertMany`,
  `upsert` and `update` put the table name into SQL unchecked, and
  `primaryKey "idd"` or `unique "emial"` kept the unknown name silently.

- **Typing while the server is slow no longer rewinds the box (Sky.Spa, Sky.Webview).** A hold
  RPC (a server branch that writes server data into the model, such as a
  debounced search) holds later Msgs, the keystrokes among them, so for that
  time the model is behind what the box shows. The render after the answer,
  and the render of each held keystroke, wrote the model's older text into the
  focused box and clamped the caret; the held keystrokes then ran against the
  rewritten box, and letters landed in the wrong places ("harbourside" typed
  against a slow search lost and swapped letters, and the caret jumped back
  into the word). Each queued
  Msg now records the form control whose input or change event made it, and
  while such a Msg waits the render does not write that control's value or
  checked state. When the waiting Msgs have run, the model equals the box and
  nothing is written; an arm that sets a different value still writes it. The
  order is unchanged: each Msg runs once, in arrival order. In addition, an
  input Msg runs at once during a hold when the split proves it commutes with
  that hold (`Spa.withHoldFree`, generated): its arm is client code with no
  command, it touches no model field the hold's result or follow-ups write or
  read, `subscriptions` does not read both its fields and the hold's, and the
  app has no guard and no `App.withRpcError`. It runs early only when no other
  Msg waits ahead of it. `Spa.withHoldFree` is generated-only: a call in
  hand-written code is refused with `[E1011]`. Tests: `runtime-go/rt/spa_typing_test.go` (red
  before: the box ended at caret 2 of 4), `rust/crates/project/tests/spa_typing_hold.rs`,
  `spa_hold_free_table_reaches_the_client`, and the `spa-typing-hold` stage of
  `scripts/spa-rpc-order-e2e.sh` in Chromium and WebKit (every `/_rpc` answer
  held 900 ms, a word typed with 160 ms between keys; v0.28.1 ended with
  "blueyberr", caret 5).

  The same e2e now runs the same Std.App source on Sky.Live (`--target web`,
  which `tablet` and `desktop` also serve), through a `Std.Ui` input and a
  `Std.Html` input, with every `/_sky/event` answer held 900 ms. Sky.Live was
  already safe (the server skips a value patch equal to the `inputState` of
  the event, and the client drops value writes to a field with unacked
  keystrokes); the stage is red when both are switched off. The Sky.Webview
  shim (`Webview.app`) had the bug: each keystroke went to the update loop
  and the loop answered each one with a patch from the model after it, so a
  loop slower than the typing rewound the box and clamped the caret. Each
  input dispatch is now numbered and the loop acks it with that Msg's
  patches; no value is written to a control with an unacked keystroke
  (`runtime-go/rt/webview_typing_test.go`, red before: caret 1 of 3). The
  mobile and `desktop:<os>` client shells run the Sky.Spa wasm client and
  take its fix. Sky.Tui applies each key's Msg before it reads the next key,
  so its input buffer is never ahead of the model.

- **Security: Std.Image had no pixel limit (decompression bomb).** A tiny
  PNG, JPEG, GIF or WebP that declares a huge size (a 70-byte PNG can claim
  20000 x 20000) was decoded in full: 1.6 GB of RGBA for that file, enough to
  take down a small server through any upload that `resizeToFit` or `crop`
  read. Every Std.Image and Std.Image.Canvas entry that decodes now reads the
  header with `image.DecodeConfig` and refuses the image before it allocates
  (`too_many_pixels`); a GIF's frames are counted from its block structure
  before any frame is decoded and again while decoding. Regression tests in
  `runtime-go/rt/image_gif_test.go` (a tiny PNG and JPEG that claim 20000 x
  20000, a 1x1 GIF of 100,000 frames, a 5000x5000 GIF of 50 frames) and the
  `ImageGif` conformance suite.

- **The stdlib docs named the wrong function for reading a binary file.**
  `Std.Zip`, `Sky.Core.Bytes`, `Std.Email` and `File.writeBytes` said to pass
  `File.readFileBytes` output, which is a `List Int`, where a `Bytes`
  `String` is taken (a type error). `File.readFile` returns a file's bytes as
  they are, binary included; the docs now say so and name it.

- **A type a module declares with the name `Decoder`, `Value`, `Cmd` or `Sub`
  builds.** Its annotation lowered to `any` (the rule for the kernel handles
  of those names) while its pattern used the module's own type, so a program
  with, for example, `type Decoder a = Decoder (Int -> a)` and a function
  `run : Decoder a -> …` passed `sky check` and failed `go build`. A
  data-carrying union a module declares now lowers to that module's type
  everywhere.

- **`String.padLeft` and `String.padRight` are O(n).** They added one pad
  character per loop step and recounted the string each time: O(n²) in the
  target width (a 200,000-character pad took seconds). They now count once and
  add the padding in one step.

- **`Regex.find` finds an empty match.** `Regex.find "x*" "abc"` was `Nothing`
  because an empty matched text was read as "no match"; it is `Just ""`, as
  `findAll` and Elm have it.

- **`sky run --help` prints help and builds nothing.** Before, `sky run --help`
  in a project directory built and ran the project.

- **Local functions of one `let` that call each other build.** Two (or more)
  local functions that call each other (`follow n = … piece … ; piece n = …
  follow …`) passed the type check, then failed `go build` with `undefined:
  piece_6`; the workaround was to lift them to the top level. The lowering now
  declares the whole group before it assigns any closure. A plain binding
  beside the group, before or after it in source order, is emitted around it.
  A `let` in the `else` branch of a tail-recursive function now orders its
  forward references like every other `let` (it was emitted in source order,
  so a forward reference there failed `go build` too).

- **`Server.header` ignores the case of the header name.** HTTP header names
  are case-insensitive, and the doc said so, but the lookup was exact:
  `Server.header "content-type" req` was `Nothing` for a request that sent
  `Content-Type`, because the request holds Go's canonical spelling. The
  lookup now tries the canonical form, then the exact name, then any key that
  differs only in case.

- **A value defined in terms of itself is a compile error, `[E1018]` BAD
  RECURSION.** `a = b + 1` with `b = a * 2`, or `xs = 1 :: xs`, passed `sky
  check`: a top-level cycle deadlocked on its first read, and the same cycle
  inside a `let` failed `go build`. The checker now refuses a cycle that holds
  a value (a definition with no parameters whose body is not a lambda), names
  it (`a -> b -> a`), and says how to break it. Functions that call each other
  are ordinary recursion and stay accepted, as do a reference under a lambda, a
  function named but not called, and a partial application. See
  `docs/errors/E1018-value-cycle.md`.

- **The Sky.Spa session cookie `sky_spa` has a `Max-Age`.** It had none, so
  it was a browser-session cookie: a browser that clears session cookies on
  quit, a private window, or a mobile browser the system reclaimed, dropped a
  sign-in whose token had weeks to run. Every `sky_spa` write that carries a
  token now sets `Max-Age` to the session's lifetime (the token's `exp` span),
  as Sky.Live does for `sky_sid`; the sign-out and legacy-clear writes keep
  `Max-Age=0`.

- **The Sky.Spa split keeps a local type alias that shadows an imported
  name.** A module with `import Types exposing (..)` and its own `type alias
  Plan`, where `Types.Plan` was a wire type, passed `sky check` and failed the
  client build with `record is missing field(s)`: the split chose wire types by
  BARE name, so it also moved the module's own `Plan` into `Shared` (declared
  twice there) and stripped it from the module's client copy, where `Plan` then
  meant `Types.Plan`. The type-copy seed now carries each type's owning module,
  and a copied name is dropped only from the module it was copied from (and
  only from imports of that module).

### Repository and tooling

- **The legacy compilers are gone from the tree.** The retired Haskell,
  TypeScript and Sky-in-Sky compilers, and the scripts, fixtures and examples
  only they used, are removed. Tag `v0.28.1` is the last tag that has them
  (`docs/history/legacy-compilers.md`). None of them was part of the released
  `sky` binary, and `xtask build-run --bless` now writes a golden from two
  agreeing Rust captures alone, with no oracle.
- **The README is rewritten.** It is short, puts the install line first, and
  every code sample in it is a verbatim copy of code that CI builds
  (`docs/showcase.md`, `examples/03-tea-external`), which
  `rust/crates/xtask/tests/readme_samples_are_built.rs` enforces. The docs
  index lists every stdlib module. `AGENTS.md`, `CLAUDE.md` and the `sky init`
  templates are refreshed. The memory and CPU sizing notes moved to
  `docs/perf/sizing.md`, with every measurement kept.
- **Versions are stated once and checked.** `sky doctor` checks Go against
  the `go` directive in `runtime-go/go.mod` (1.25), and the docs say 1.25.
  `rust-toolchain.toml` pins Rust 1.99.1, the version CI builds with. The Nix
  dev shell adds Node 22, which the Playwright gates need, and no longer sets
  `SKY_RUNTIME_DIR`, which no current compiler reads.
- **Superseded design records moved to `docs/history`**, and `ROADMAP.md`
  links the public roadmap.

### Fixed (gates)

- **The `welltyped` gate had stopped testing anything.** It compared the Rust
  compiler with the Haskell oracle and skipped when the oracle was absent,
  which it was in CI. It now asserts that the Rust compiler accepts every
  generated program. Doing so found two bugs in the program generator: a
  zero-argument helper could name itself (a value cycle, `[E1018]`), and an
  `if` at the head of `::` with no brackets took the cons into its `else`
  branch. Both are fixed, and the gate passes 400 programs.
- **The LSP test on the Stripe-scale FFI example ran nowhere.**
  `scripts/lsp-test-skyshop.lua` was not wired to any gate, and its
  hard-coded line and column numbers had drifted. It is now the `realffi`
  group of the `lsp` gate (hover and completion on `examples/13-skyshop`),
  finds its positions in the file, and has a falsifier.
- **The Office e2e reads files LibreOffice wrote.** It already opened Sky's
  `.xlsx` and `.docx` files in LibreOffice. It now also has LibreOffice save
  both files again and checks that `Xlsx.read` and `Docx.read` read them,
  cached formula value included.

## v0.28.1 — Insert text at the caret (Std.Native.insertAtCursor) (2026-10-28)

### Added

- **`Native.insertAtCursor elementId text` inserts text at the caret of a
  textarea or a text input** (`String -> String -> Task Error String`), for an
  editor's "Insert" menu (a heading marker, a link, a `{{first_name}}`
  placeholder). Before, an app could only replace a control's whole value, so
  an insert always went at the end. It inserts at the selection (a selected
  range is replaced), puts the caret after the inserted text, focuses the
  control and yields its new whole value for the model. It works when focus
  has moved to the menu button: the Sky.Spa client records the last selection
  the person made in each text control (by `id`) and uses it, and a caret move
  the person did not make (a value write on a blurred control) is not
  recorded. `Err NotFound` for an unknown id, `Err InvalidInput` for an element
  that is not a textarea or a text-like input. A Sky.Spa client capability
  (`--target web:app` and the other client targets): on Sky.Live, a server, a
  CLI or a terminal build it is `Err Unavailable`, like every `Std.Native`
  capability there.

### Fixed

- **A Sky.Spa re-render no longer writes a text control's value when it is
  already the same.** A write of an identical value can move the caret to the
  end on some engines, and the model often catches up with what the control
  already shows.
- **OTLP export is no longer disabled for a collector on a port that starts
  with 4317.** The gRPC-port guard tested the endpoint's host for the text
  `:4317`, so a collector at port 43170 to 43179 (or 4317x…) lost its traces
  and metrics with only a startup warning. The guard now compares the whole
  port.

## v0.28.0 — Model slots, a managed local model engine, typed AI failures, evals, datasets, the model registry, the project's AI pipeline, adapter training, cloud training and a GPU serving tier (Std.Ai.Endpoint, Std.Ai.Local, Std.Ai.Failure, Std.Ai.Eval, Std.Ai.Dataset, Std.Ai.Registry, Std.Ai.Pipeline, Std.Ai.Train, Std.Ai.Serve, Std.Ai.Cloud.Google) (2026-10-28)

Phase 1, phase 2 (the dataset, registry and pipeline parts), phase 3 (local
training and GGUF export) and phase 4 (training on Google Cloud Vertex AI and
a GPU serving tier on Cloud Run) of the Std.Ai lifecycle design
(`docs/design/std-ai-lifecycle.md`). The user guides are `docs/ai/local.md`,
`docs/ai/eval.md`, `docs/ai/dataset.md`, `docs/ai/registry.md`,
`docs/ai/pipeline.md`, `docs/ai/train.md`, `docs/ai/serve.md` and
`docs/ai/deploy-gcp.md`.

Phase 5 (browser and device bridges) adds `Std.Ai.Device`; its guide is
`docs/ai/device.md`.

### Added

- **`examples/76-ai-shell-command`: a request in, one terminal command out.**
  It trains a QLoRA adapter on Qwen2.5 0.5B with `Std.Ai.Train`, on data from
  a template grammar (task x tool x platform) and tldr-pages (CC BY 4.0). Its
  eval runs each proposed command in a fixture folder and compares the output,
  against the few-shot base model as the baseline. `Std.Ai.Policy` is the
  firewall: read-only commands run, writes need approval, and `sudo`,
  `curl | sh` and `rm -rf /` are refused. The example is excluded from CI by a
  user rule (anzellai/sky#299): every gate that enumerates `examples/` skips
  it by name, and `xtask`'s `ci_excluded_examples` test fails if a workflow or
  a gate would touch it.
- **Typed tools and structured answers.** `Codec.jsonSchema codec` gives the
  JSON Schema of a codec's JSON (scalars, `maybe`, `list`, `enum`, records from
  `object` / `field` or `auto`; `exact` is `False` where a part is open, as in
  `taggedUnion`). `Tool.typed name description codec exec` sends that schema as
  the tool's `parameters` and decodes the model's arguments with the codec:
  arguments that do not decode never reach `exec`, and both agent loops hand
  the `Decode` error back to the model as the tool's result.
  `Provider.chatStructured (Provider.responseShape "name" codec) options
  provider messages` sends the OpenAI-compatible `response_format`
  (`json_schema`, strict when the schema is exact) and decodes the answer into
  the codec's type; a mismatch is a `Decode` error naming the shape.
  `Agent.structuredToolLoop` (and `structuredToolLoopWith`) is the durable
  native tool loop with a typed final answer. `Provider.chatToolRequest`,
  `measureToolRequest` and `customToolRequest` take a `ToolRequest` (tool
  schemas plus an optional `responseFormat`). A `custom` or `customTools`
  provider cannot ask for a shape and fails a shaped call with
  `InvalidSetting` (setting `responseShape`) instead of returning free text.
  `Tool.tool`, `ToolSpec`, `chatTools` and `customTools` are unchanged and
  send the same request as before. `examples/72-ai-support-desk` triages a
  ticket into a typed record (`Assist.triage`) and asks a durable assistant
  with a typed tool (`Assist.ask`).
- **Float `/` on two `Float` operands is typed.** It lowers to
  `rt.DivF(float64, float64) float64` instead of the `any`-based `rt.Div`
  (doc 14 R5, lever 5.3), with the same classified `DivisionByZero` on a zero
  divisor and the same value.
- **`sky ai train --base` takes any base.** `--base hf:<org>/<repo>@<commit>`
  trains on a Hub repository's safetensors weights at a 40-digit commit, and
  `--base file:<directory>` on a local directory, each with
  `--serving <model reference>` (the GGUF model that serves the adapter).
  `sky ai provision --train <backend> --base <base>` provisions either. The
  library form is `Train.baseFromReference ref serving`, with
  `Train.pinWeights` to pin the files: a Hub base by its commit (LFS digests
  as listed, other files checked against their git blob id, the list kept
  under the AI home), a local base by hashing its directory (its id gains the
  digest, so changed weights are another run). A malformed base is a typed
  `InvalidSetting` (setting `base`) before anything trains. Pickled weights
  are never listed or loaded. A Vertex job refuses a local base and an
  unpinned one.
- **`Std.Ai.Trace` covers the lifecycle: what each call did, and eval and
  training rows.** A row now records the slot, the tier (`local` or
  `remote`), the adapter, the queue wait, the start time (engine start,
  adapter resolution), the latency, the time to the first token, the tokens
  per second, a local engine's draft acceptance and the outcome (`ok` or the
  `Failure` code). A failed call is a row too. `Trace.tracedChat` / `tracedChatStream`
  measure and record a call; `Provider.measure`, `measureStream` and
  `measureTools` give the facts without recording. A slot or a local engine
  measures in the runtime and hands the facts over by a per-call token, never
  inside the answer (the device bridge forwards answers to browsers).
  `Agent.oneShotWith`, `toolLoopWith` and `nativeToolLoopWith` take
  `{ trace = Just book }`: the call and its facts are journalled together and
  the row is written by its own keyed step, so a resumed run records nothing
  twice. An `Eval` run records its candidate calls (`Evaluation`) and its judge
  calls (`Judge`, priced by the new `Eval.withJudgePriceBook`) under
  `Report.traceRun`, with the gate's p95 latency unchanged. A `Train` run
  records each step in `Trace.trainingSteps` and one `Training` cost row when it
  ends, finished or failed (a Vertex run's measured spend; a local run
  unpriced). `Trace.runSummary` and `Trace.costs` total a run and the whole
  ledger per currency and kind. `setup` migrates an existing table in place
  through the migration ledger (`_sky_ai_trace_*`). See `docs/ai/trace.md`.
- **A local engine can run a draft model and keep several adapters loaded.**
  `Local.withDraft ref` (and `withDraftTokens { max, min }`) runs speculative
  decoding: the draft is pinned and hash-checked like the base, its
  vocabulary must match the base's (`InvalidSetting` otherwise, checked before
  launch and in the engine's log), and the engine starts with `-md` and
  `--spec-type draft-simple`. `Local.withAdapters [ Local.namedAdapter
  "support" ref, … ]` loads several LoRA adapters at once, and a call chooses
  one by name through `Provider.Options` `adapter` (on a stream too). Every
  loaded adapter gets an explicit scale on every request, so an adapter is
  never applied by accident, and an unknown name is `NotRegistered` listing
  the loaded names, never the base model's answer. Env:
  `<PREFIX>_AI_<SLOT>_DRAFT`, `_DRAFT_MAX`, `_DRAFT_MIN`, `_ADAPTERS`
  (`name[:scale]=<ref>,…`). A `Trace` row records the draft acceptance and
  the engine's own tokens per second. The live test runs in the release gate
  (`ai_local_live`, `draft_and_named_adapters_on_the_real_engine`). See
  `docs/ai/local.md`.
- **The GPU tier's signals go to OpenTelemetry.** With
  `OTEL_EXPORTER_OTLP_ENDPOINT` (or `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT`) set,
  `Serve.run` pushes its signals every 15 s as OTLP/HTTP protobuf metrics:
  `sky_ai_tier_ready`, `_inflight`, `_resident_adapters` and
  `sky_ai_engine_running`, `_waiting`, `_kv_cache`, `_queue_wait_ms` (gauges)
  and `sky_ai_engine_preemptions` (a cumulative sum), with the same names as
  `/metrics`. A push has its own 5 s timeout and no retry, and never delays a
  drain. `OTEL_EXPORTER_OTLP_PROTOCOL=grpc` and port 4317 turn it off, as for
  traces. The tier also reports `queueWaitMs`: the mean time a request waited
  in vLLM's queue over the scrape window (`vllm:request_queue_time_seconds`),
  on `/metrics`, in the console and in OpenTelemetry. See `docs/ai/serve.md`.
- **`Device.withThreads` and `Device.withGpuLayers`: the device engine's
  threads and GPU layers.** Env: `<PREFIX>_AI_<SLOT>_DEVICE_THREADS` and
  `_DEVICE_GPU_LAYERS` (operator over code). They reach llama.cpp on every
  target: the iOS and Android engines, the Mac app's `llama-server` (`-t`,
  `-ngl`) and the WebGPU engine. Threads are an upper bound (the browser
  engines run one). GPU layers above 0 are a requirement: each device reports
  which backends have a GPU (`BackendInfo.gpu`), a backend without one is not
  used for the slot, and a `DeviceOnly` slot with no GPU backend fails with
  `DeviceUnsupported` naming the setting. An out-of-range value is
  `InvalidSetting`. `docs/ai/device.md` has the per-engine table.

- **`Std.Ai.Device`: a model slot on the user's own device.** The server's
  slot gets `Endpoint.withDevice (Device.spec Device.Auto)`; a Sky.Spa client
  (`web:app`, `desktop:mac`, `mobile:ios`, `mobile:android`) asks
  `Device.provider "<slot>"`, an ordinary `Provider` that answers on the
  device when it holds the model and can run it, and from the server's slot
  otherwise. The placement is required (`Auto`, `DeviceOnly`, `ServerOnly`);
  `DeviceOnly` fails typed and never reaches the server. `Device.decide` is
  the policy as a pure function; `Device.status`, `prepare` (after the user's
  consent: nothing downloads on its own), `evict` and `capabilities`;
  `Device.recordPrompts` and `replay` with the new `Eval.prompts` score one eval
  suite on the device and on the server. The operator overrides the code with
  `SKY_AI_<SLOT>_PLACEMENT`, `_DEVICE_MODEL` and `_DEVICE_ADAPTER`; no
  `sky.toml` key.
- **One engine on every device: llama.cpp b11200 with Sky's engine core**
  (`scripts/ai/device/sky_llama.cpp`): the WebGPU and CPU WebAssembly builds
  in a same-origin Web Worker (the strict policy runs them with no violation;
  WebGPU only with JavaScript Promise Integration and `shader-f16`, and a
  WebGPU engine that registers no GPU device fails with `DeviceUnsupported`
  instead of running on the CPU), `SkyLlama.xcframework` (ios-arm64 with
  Metal and ios-arm64-simulator) in the iOS app, `libskyllama.so` (arm64-v8a
  and x86_64, 16 KB aligned, loaded in place) in the Android app, and the
  managed `llama-server` in the Mac app. Every target loads the same GGUF
  model and LoRA adapter, a `Std.Ai.Train` adapter included.
- The server answers `GET /_sky/ai/device/<slot>` (the offer, with an ETag),
  `GET /_sky/ai/blob/<sha256>` (only the digests an offer names, Range
  requests, a chunk list) and `POST /_sky/ai/device/<slot>/call` (the
  fallback: same origin, `application/json`, 64 KiB, 30 calls a minute per
  session; absent for `DeviceOnly`). A device checks every 64 MiB chunk and
  the whole file against its SHA-256 before it uses a file.
- `Registry.allowOnDevice registry version reason`: an adapter runs on
  devices only after this audited step, which needs a GGUF version trained on
  a scrubbed dataset version in the same registry (migration
  `_sky_ai_registry_0003`, an `allow-on-device` event). `Endpoint.Adapter`
  gains `onDevice` and `Registry.Version` gains `onDevice`.
- New failures: `DeviceUnsupported { backend, reason }` (`Unavailable`) and
  `StorageDenied { needBytes, availableBytes }` (`PermissionDenied`).
- `sky ai provision --device web|ios|android|all [--from <dir|archive>]
  [--check]` installs the engines; `sky build --ai-web-engine
  webgpu|cpu|both|none` picks the browser engines (both when installed);
  `sky build --ai-embed <slot>` puts the slot's model and adapter in a native
  app. `Bundle.IncreasedMemoryLimit` declares the iOS entitlement an
  on-device model needs.
- **Streaming answers.** `Provider.openStream` sends a chat and `Provider.readStream`
  gives the answer one piece at a time (`Piece text next`, then `Finished
  response` with the usage), so a TEA app shows it as it is written, one
  update per piece; `Provider.closeStream` stops early, and `Provider.chatStream`
  hands each piece to a callback in a Task program. Server slots
  (`Std.Ai.Endpoint`, `Std.Ai.Local`) and `Provider.openai` / `compatible`
  read the server's event stream (retries only before the first byte, the
  queue place held until the end, an abandoned stream closed by its
  deadline); a device slot streams from the engine core
  (`sky_llama_chat_begin` / `sky_llama_chat_next`) in the browser worker and
  the iOS and Android apps, from the managed engine in the Mac app, and from
  `POST /_sky/ai/device/<slot>/stream` when the decision is the server. A
  `custom` provider and a server that answers with one body give one piece.
  `Provider.wireStreaming` builds a streaming `wire` provider.
- The `ai-device-bundles` workflow builds the engines from the pinned source
  (emsdk 6.0.12, Dawn v20260423.175430, NDK 27.0.12077973, Xcode) and
  publishes the release `sky-llama-b11200`. Until it has run, the engine pins
  are empty, and `sky ai provision --device <target>` (and a build that
  cannot stage the engine) fails with a typed error that names the empty
  `PINS` entry, the workflow and the release, and the `--from` local build.
- `examples/75-ai-everywhere`: private notes whose assistant runs on the
  device, with a consent card, a badge that says where each summary was made,
  a server-only Help page and an eval self-check, for every target.
- Measured on an Apple silicon developer workstation, the dev model and a 24-step
  MLX adapter, one short question: Chromium WebGPU 0.45 s, Chromium CPU 5.5 s,
  WebKit CPU 6.1 s; the WebGPU answer matched the server's word for word.

- **`Std.Ai.Pipeline` and the project-mode `sky ai` verbs.** A project
  declares its AI lifecycle as `pipeline` in `src/Ai.sky`: `withSlot`,
  `withDataset` (`datasetOf codec build`, `datasetJson`, `withFolder`,
  `withRegistered`), `withSuite` (`suiteOn slot suite`, `suiteWith`,
  `forModel`, `withThresholds`), `withTask`, `withDb`, `withRegistry`. The CLI
  builds it (only `Ai` and its imports are checked), caches the program under
  `.sky/ai/cli/<key>/` (the SHA-256 of the Sky version, `sky.toml` and every
  source file) and runs it in the project directory:
  `sky ai eval <suite> [--against <alias>] [--candidate <model>@v<n>]
  [--promote-to <alias>] [--junit f] [--markdown f] [--min-pass-rate x]
  [--max-regression x]` (the candidate and the alias's version on the suite's
  slot with their own adapters, `Eval.compare`, the suite's gate, JUnit at
  `.sky/ai/eval/<suite>/junit.xml`, one JSON object with `--format json`,
  exit 1 on a failed gate, `--promote-to` only on a pass and only while the
  alias still serves the version compared against), `sky ai data freeze
  <dataset>` (frozen and registered), `sky ai run <task> [-- args]`,
  `sky ai members`, `sky ai start <slot>` for a pipeline slot (its code
  defaults), and `sky ai promote`. Every pipeline verb takes `--test-mode`
  (model calls answered from `tests/mocks/`). While
  `SKY_AI_<SLOT>_ADAPTER` pins a slot's adapter, `--candidate` and
  `--against` refuse with `InvalidSetting`, naming the variable and never its
  value. In `sky test`, `Pipeline.evalSuite` and `evalAgainst` make a suite a
  test. When the app's entry exposes a `Sky.Config` `config`, the pipeline
  applies it too.
- **Dataset versions in the registry.** `Registry.registerDataset` stores a
  frozen version's data by digest and records it as `<name>@<n>` with its
  manifest (`_sky_ai_registry_datasets`, migration `_sky_ai_registry_0002`);
  `datasetVersion`, `datasetVersions`, `datasetLabel`, `fetchDataset`,
  `datasetValue`. `trainedOn` and `sky ai lineage --dataset` take
  `<name>@<n>` as well as a digest.
- **Promotion compared against production.** `Registry.evidenceAgainst` and
  `promoteCompared` compare a version's attached reports with the newest
  report of the same suite on the version the alias serves, gate the
  comparison with each suite's thresholds, and move the alias only while it
  still serves that version. `sky ai promote` uses it.
- **`Synthetic.withJournal db`**: teacher answers are journalled in
  `_sky_ai_synthetic_journal` and judge calls in the eval judge journal
  (`Eval.judgeAnswerWith`, new), so a re-run with unchanged inputs makes no
  model call (`report.replayed`) and gives the same rows.
- **Token counts from the engine.** `Endpoint.tokenize` (the engine's
  `/tokenize` route) and `Dataset.withEngineTokenizer slot`, which falls back to
  `withTokenizer` or the estimate when the engine does not answer.
- **`dedupeBy` dedupes in bounded memory**: past `dedupeMemoryKeys` (250000)
  key digests it spills them, sorted, to files under `.sky/ai/work/dedupe/`
  and looks them up there (`dedupeBounded n` sets the bound). `inspect` and
  `validate` find duplicate conversations through the same bounded set, with
  the row each one repeats (`withMemoryKeys n` sets their bound), so a
  dataset larger than memory is inspected in bounded memory too.
- `Endpoint.inspect` (settings and sources without resolving an adapter or
  starting anything), `Endpoint.slotName`, `Eval.suiteName`.
- **The console's AI tab shows eval runs from the app's database**, read when
  the tab asks, so a `sky ai eval` run in CI or a terminal appears in the
  running app's console (each run's console row is stored with it, migration
  `_sky_ai_eval_0002`). Each row is labelled `from database` or
  `this process`.
- `sky doctor` reports the pipeline (`ai-pipeline`, `ai-pipeline-invalid`)
  and checks the slots only the pipeline uses, marked `(pipeline)`.
- `examples/72-ai-support-desk`: a Sky.Live support desk with Std.Ui whose
  assistant drafts replies, and the lifecycle around it in Sky: a synthetic
  dataset (teacher, judge, scrub, dedupe, journal), the replies agents sent as
  a second dataset, an eval suite with a calibrated judge gated against
  production, adapters imported and promoted through the registry, and the
  app serving the promoted adapter (with `GET /api/assistant` and
  `/api/draft`). Its README is a guide; its tests run the lifecycle offline.

- **`Std.Ai.Dataset`: training and eval data as Sky values.** Typed rows
  (`Chat`, `Instruction`, `Preference`, with `chatCodec`, `instructionCodec`,
  `preferenceCodec`) from `fromJsonl` (read 1000 lines at a time, so a large
  file never sits in memory), `fromJsonLines`, `fromCsv`, `fromStore` and
  `fromList`. Steps `map`, `filter`, `filterMap`, `dedupeBy` (one SHA-256 per
  distinct key), `scrub`, `upTo`, `toChat`, `toInstruction`, recorded with the
  sources for lineage. `split` puts each row in `Train`, `Eval` or `Test` by
  the first 28 bits of `sha256 "<seed>:<key>"`, so the same row is in the same
  part in every version (`splitOf` is the pure function). `inspect` and
  `validate` check chat rows (empty turns, role order, token estimate or your
  `withTokenizer`, turn counts, duplicates) against `limits`. `freeze` writes
  canonical JSONL (sorted keys, no spacing, `\n` endings) named by its SHA-256,
  atomically, plus a manifest (sources, steps, rows per split, split weights
  and seed, scrub report, duplicates and filtered counts, codec schema,
  creation time, `withConsentBasis`, `withRetention`); the same rows frozen
  twice give the same digest and the first manifest. `load` re-checks the
  digest (`ChecksumMismatch`); `versions`, `versionPart`, `versionRows`,
  `fromVersion`, `manifestJson`, `manifestFromJson`, `freezeJson`, `loadJson`,
  `toJsonl`, `writeJsonl`. A file, line or row that cannot be read is the new
  typed failure `Std.Ai.Failure.DatasetInvalid { dataset, reasons }`
  (`InvalidInput`), which names the file and line and never the row's text.
  (`sky-stdlib/Std/Ai/Dataset.sky`; kernels `Ai_datasetReadLines`,
  `Ai_datasetCanonical`, `Ai_datasetSha256File` in
  `runtime-go/rt/ai_dataset.go`.)
- **`Std.Ai.Dataset.Scrub`: personal data and secrets out of training text.**
  Rules `secrets` (known key prefixes, JSON web tokens, PEM private keys,
  labelled values), `email`, `iban` (mod 97), `cardNumber` (Luhn), `usSsn`,
  `ukNino`, `phone`, `pattern` (a `Result`: a pattern that does not compile is
  an error, kernel `Ai_datasetCheckPattern`) and `custom`; `defaults` in the
  order that keeps them apart. Scrubbers `forInstruction`, `forChat`,
  `forPreference`, `forString` and your own rows (`scrubber`), `dropIf`,
  `scrubRow`, `scrubRows`. The report is a count per rule and never holds the replaced
  text. (`sky-stdlib/Std/Ai/Dataset/Scrub.sky`.)
- **`Std.Ai.Dataset.Synthetic`: generate a dataset with a teacher model.** The
  teacher is the slot `"teacher"`, the local pinned model by default, moved
  with `SKY_AI_TEACHER_*`. `generator` with `withTopics`, `withPersonas`,
  `withExamples`, `withTemplate`, `withSystemPrompt`, `withPerCall`,
  `withTarget`, `withSeed`, `withTemperature`, `withMaxTokens`; a pure `plan`
  (call `i` has seed `seed + i` and walks every topic and persona); quality
  filters `withDedupe`, `withFilter` and `withJudge` (`Std.Ai.Eval`'s judge,
  through the new `Eval.judgeAnswer`); stops at the target, `withMaxCalls` or
  `withCostBudget` (exact `Std.Money`). The `Report` counts calls, judge calls,
  tokens, cost and every dropped row by reason; `toDataset` records the
  generator, teacher and seed as the dataset's source. In test mode the
  teacher's and judge's calls are answered by `tests/mocks/`.
  (`sky-stdlib/Std/Ai/Dataset/Synthetic.sky`.)
- **`sky ai data freeze <file.jsonl>`** freezes a JSONL file into a
  content-addressed version from the command line (`--name`, `--out`,
  `--key`, `--split`, `--seed`, `--consent`, `--retention`, `--format json`).
- **Examples** `68-ai-dataset`, `69-ai-scrub` and `70-ai-synthetic`. Each runs
  offline and passes its own `sky test` suite in test mode
  (`rust/crates/sky/tests/ai_dataset_flow.rs`).

- **One open variant for every domain's failures: `Sky.Core.Error.Domain
  DomainFailure`.** `ErrorDetails` gains its last variant. A `DomainFailure`
  is opaque and holds a domain (`"ai"`, later `"db"`, `"durable"`, or an
  app's `"myapp.billing"`), a stable code, a retryable flag, an optional retry
  delay and string attributes, and it always comes with an existing
  `ErrorKind`. Builders `Error.failure`, `withRetryable`, `withRetryAfter`,
  `withAttr`, `fromDomain`; readers `failureOf`, `failureDomain`,
  `failureCode`, `failureRetryable`, `failureRetryAfter`, `failureAttr`,
  `failureAttrs`; generic helpers `Error.domain`, `Error.retryAfter`, and
  `Error.isRetryable`, where the domain's flag now wins over the kind. A new
  domain or a new code needs no change to the core type.
  `Codec.error` carries it across the Sky.Spa wire as one object and decodes
  forward-compatibly (any domain and code; missing optional keys default;
  unknown keys are ignored). A structured log line with an `Error` attribute
  logs it as `<Kind>: <message>` and adds `error.domain`, `error.code`,
  `error.retryable`, `error.retryAfterMs` and `error.attr.<name>`. `[E3001]`
  on an `ErrorDetails` match that misses `Domain` names the helpers and the
  `_ ->` fix. (`sky-stdlib/Sky/Core/Error.sky`, `Std/Codec.sky`;
  `runtime-go/rt/error_domain.go`, `rt.go` `logEmit`;
  `rust/crates/ty/src/exhaustive.rs`; `docs/errors/error-system.md#domain-failures`.)
- **`Std.Ai.Failure`: every AI failure, typed.** `fromError`, `toError`,
  `code`, `kind`, `retryable` over `NotConfigured`, `InvalidSetting`,
  `Unreachable`, `Overloaded { retryAfterMs, status }`, `TimedOut`,
  `EngineCrashed { exitCode, logTail }`, `EngineFailed`, `ModelTooLarge
  { needBytes, availableBytes }`, `NoAccelerator`, `NotProvisioned { what,
  command }`, `ChecksumMismatch`, `RemoteRejected { status }`,
  `BudgetExceeded` (in `Std.Money`), `ToolchainFailed` and `GateFailed`. The
  runtime's one classifier now returns the typed `Domain` value (every message
  and kind unchanged), and every failure site records its attributes; a URL
  is reduced to scheme, host and port. The kind and retryable table is
  `aiFailSpecs` (`runtime-go/rt/ai_failure.go`), checked against the Sky
  module by a Go test. (`sky-stdlib/Std/Ai/Failure.sky`.)
- **`Std.Ai.Eval`: evaluate a model with Sky values.** `suite` of `Case`s
  with `Exact`, `Contains`, `Matches` (RE2), `JsonShape` (a codec's shape),
  `CallsTool`, `Refuses`, `Rubric` (scored by a judge), `Custom` and `AllOf`;
  `withSamples`, `withConcurrency`, `withSeed`, `withOptions`, `withJudge`,
  `withLatencyBudget`, `withCostBudget`, `withPriceBook`, `withTools`. The
  judge is the model slot `"judge"`: the local pinned development model by
  default, switched by the slot's variables like any other slot. A run is
  repeatable (temperature 0, seed `seed + sample`), a failed call is a case
  error rather than a failed run, and `run` / `runAs` return a typed `Report`
  (per-case results, scorer means, pass rate, p95 latency, mean cost, a digest
  of the outputs), store it in the database (`history`) and show it in the
  console. `compare` pairs a baseline and a candidate (regressions,
  improvements, the exact McNemar p-value, a seeded paired bootstrap interval
  per scorer). `check` / `gate` apply `thresholds` (`withMinPassRate`,
  `withFloor`, `withMaxRegression`, and the suite's budgets) and return an
  opaque `Passed` or the typed `GateFailed`. `toJunit`, `toMarkdown`. Under
  `sky test` in test mode (`.env.test`) the judge, like every slot, is
  answered by `tests/mocks/`.
  (`sky-stdlib/Std/Ai/Eval.sky`, kernel `Ai_recordEval`.)
- **The Sky Console's AI tab.** The `Std.Ai` slots this process resolved
  (each setting's source, never a key, a URL as scheme, host and port;
  in-flight and waiting calls, failures, `Overloaded` count, p50 and p95),
  its local engines, its recent model calls with an outcome filter (`Failed`)
  and a slot filter, and its eval runs, which open to each case's verdict and
  reason. Every control is in the console URL (`tab=ai`, `calls=failed`,
  `slot=`, `eval=`). It reads `/_sky/console/api/ai`, whose bounded rings
  hold no prompt, no answer and no secret. (`runtime-go/rt/ai_console.go`,
  `sky-bundled/console/src/AiTab.sky`, `runtime-go/rt/console_app/main.go`
  regenerated; `docs/observability.md`.)

- **`Std.Ai.Endpoint`: a named model slot configured in code, overridden per
  environment.** `Endpoint.endpoint "chat"` with `withMode`, `withUrl`,
  `withKey` (a `Secret`), `withModel`, `withAdapter`, `withLocal`,
  `withTimeout`, `withMaxInFlight`, `withQueue`, `withQueueWait` and
  `withRetry`. Each falls back to `SKY_AI_<SLOT>_<KEY>` (prefix-aware) through
  the runtime's one precedence: operator env > `withX` in code > default.
  There is no `sky.toml` key for AI. A URL makes the slot remote, `withLocal`
  makes it a managed local engine, `MODE=local` with a URL is an error naming
  both sources, nothing configured is `NotConfigured` naming the variable to
  set, and a remote endpoint that is down never falls back to a local model.
  Each slot has a bounded queue: a full queue fails at once (`Unavailable`,
  Overloaded), a long wait is `Timeout`, and only 429 / 503 and connections
  that never reached the server are retried. `Endpoint.provider` is pure and
  resolves on the first call; `warm` starts a local engine now; `describe`
  reports each setting's source without secrets or URL paths.
  (`sky-stdlib/Std/Ai/Endpoint.sky`, `runtime-go/rt/ai_config.go`,
  `ai_endpoint.go`, `ai_queue.go`.)
- **`Std.Ai.Local`: the managed `llama-server`.** A pinned llama.cpp build
  (`b11200`, macOS arm64 Metal and Linux x64 CPU, SHA-256 recorded in
  `runtime-go/rt/ai_pins.go`) and pinned GGUF models (`Local.huggingFace`,
  `Local.file`; `Local.devModel` is Qwen2.5 0.5B Instruct Q4_0, Apache-2.0)
  are fetched into one per-user AI home and verified from the bytes on disk; a
  mismatch installs nothing. Before loading, the GGUF header and the host's
  memory give a fit plan (`Local.fit`): an explicit context or a model that
  does not fit fails with `ModelTooLarge`, GPU layers on a CPU build with
  `NoAccelerator`. The engine binds `127.0.0.1` behind a per-run key passed
  in a `0600` file, starts with a cleared environment, is health-checked,
  restarts with backoff in development (three times a minute at most) and
  exits the app outside it, unloads when idle, and stops with the app.
  Engines are recorded in `engines.json`, shared between programs that need
  the same one, and an engine whose program was killed is reaped by the next
  start. `Local.start`, `provider`, `status`, `stop`, `fetch`, `pull`,
  `provision`, `engines`, `stopSlot`. (`runtime-go/rt/ai_engine.go`,
  `ai_fetch.go`, `ai_gguf.go`, `ai_registry.go`, `ai_local.go`.)
- **`Provider.chatWith`, `Provider.embed`, `Provider.wire`.** `chatWith`
  sends per-call `Options` (temperature, seed, max tokens, adapter); `chat` is
  `chatWith defaultOptions`. `embed` returns one vector per text. `wire`
  builds an OpenAI-compatible provider over a caller's transport. Existing
  providers are unchanged.
- **`sky ai provision | pull | ps | start | stop`**, run by a bundled Sky
  program over the API above (`sky-bundled/ai`). Every verb takes
  `--format json`.
- New variables: `SKY_AI_HOME`, `SKY_AI_LLAMA_BIN`, `SKY_AI_FETCH`,
  `SKY_AI_ACCEL`, and per slot `SKY_AI_<SLOT>_MODE`, `_URL`, `_KEY`,
  `_MODEL`, `_ADAPTER`, `_TIMEOUT_MS`, `_MAX_INFLIGHT`, `_QUEUE`,
  `_QUEUE_WAIT_MS`, `_RETRIES`, `_CONTEXT`, `_GPU`, `_PARALLEL`,
  `_IDLE_UNLOAD_S`, `_PORT`.
- Under `sky test` (test mode) no engine starts: a call through any slot is
  answered by a `tests/mocks/` fixture.

- **`Std.Ai.Registry`: versions of fine-tuned adapters, their lineage and
  evidence, and the aliases serving follows.** The records (versions, aliases,
  the alias log, attached eval reports) are rows in the app's own database
  through `Std.Db`, SQLite or PostgreSQL with the same code, created by
  dialect-neutral migrations in the `_sky_migrations` ledger
  (`_sky_ai_registry_*`, applied on `open`, never ending the process under
  `SKY_DB_OP`). `register` checks that a file is a LoRA / QLoRA adapter (GGUF
  with `general.type = adapter`, or safetensors), pins it to its base model's
  digest, stores it by SHA-256, and returns the existing version for the same
  bytes. `attachReport`, `reports`, `evalHistory`; `promote` takes an
  `Eval.Passed` that must name the version (`Eval.runAs (Registry.label v)`)
  and whose report is attached, so promotion without a passing evaluation
  does not compile; `promoteIf` (compare-and-swap from the state the caller
  saw: of two promotions from one state at most one wins), `promoteChecked`
  and `evidence` (re-gate the attached reports), `forcePromote` (a recorded
  reason), `rollback` (the alias's log is a stack), `block`, `resolve`,
  `version`, `versions`, `aliases`, `history`, `lineage`, `trainedOn` (the
  versions to retrain after an erasure), `fetch`, and `resolver` for serving.
  New failures `NotRegistered`, `NotPromotable`, `PromotionConflict`,
  `AdapterMismatch`. (`sky-stdlib/Std/Ai/Registry.sky`,
  `runtime-go/rt/ai_model_registry.go`, kernels `Ai_migrate`,
  `Ai_recordRegistry`, `Ai_adapterInfo`.)
- **`Std.Ai.Store`: the registry's artefacts in a local directory, GCS or S3,
  with one code path.** Blobs under `blobs/sha256/<hex>`, uploads as
  conditional creates, every read checked against its digest, remote blobs
  cached in the AI home. GCS through a service-account JWT or the metadata
  server, S3 through the standard variables or IMDSv2, signed with AWS
  Signature Version 4 written in Sky (`Store.signV4`, tested against the AWS
  examples). `configured` reads `SKY_AI_REGISTRY`; `withEndpoint`,
  `withToken`, `withAwsKeys` for emulators and S3-compatible servers. The
  runtime streams the bytes (`Ai_fileDigest`, `Ai_storeLocalPut`,
  `Ai_storeLocalGet`, `Ai_storeHttpPut`, `Ai_storeHttpGet`, `Ai_storeCached`,
  `Ai_registryLocation`; `runtime-go/rt/ai_store.go`).
- **Serving follows the registry.** `Endpoint.fromRegistry (Registry.resolver
  registry)` lets a slot's adapter be `registry:<name>@<alias>` (in code or
  `SKY_AI_<SLOT>_ADAPTER`). A remote slot sends the version's served name; a
  local slot loads the version's GGUF file with `--lora` after checking its
  digest and that it was trained on the engine's base model
  (`AdapterMismatch`). The slot resolves the alias at start and again after
  `Endpoint.withAdapterRefresh` seconds (`SKY_AI_<SLOT>_ADAPTER_REFRESH_S`,
  default 30); a local slot moving to another version retires its old engine
  when the last call ends, and a failed refresh keeps the current adapter and
  says so in `describe`.
- **`Std.Ai.Eval`: the judge journal, calibration and pairwise judging.**
  Every judge call is journalled in the run's database
  (`_sky_ai_eval_judge_journal`), keyed by the judge's identity, version and
  exact prompt, so an unchanged re-run asks the judge nothing. `judgeOn`
  (a judge on a slot, identified by its resolved model). `withCalibration`
  runs the judge on human-labelled cases before a run and records the
  agreement, Cohen's kappa and the disagreements in the report's
  `calibration`; the gate fails a judge below its agreement, and
  `withCalibratedJudge` refuses an uncalibrated one. `calibrate`. `pairwise`
  asks the judge in both orders and counts a win only when both agree.
  `encodeReport` / `decodeReport`. The eval tables are now created through the
  migration ledger (`_sky_ai_eval_*`).
- **`sky ai promote | rollback | lineage`**, on the app's database (in a
  project, the pipeline's `withDb`; `--db`, else `SKY_DB_PATH`,
  `DATABASE_URL`, wins; nothing is read from `sky.toml`), each
  with `--format json`; `promote` takes `--min-pass-rate`, `--expect`,
  `--force --reason`; `lineage --dataset <sha256>`.
- **Startup report and `sky doctor` for AI slots.** The build lists the slots
  the source names (`project/src/ai_slots.rs`, generated
  `ai_slots_gen.go`; a refused literal name is a build warning), and a server
  prints one line per slot under `listening`: mode, target (scheme, host,
  port) and which settings the environment sets, never a value.
  `sky doctor` applies the slot rule to the environment (mode, URL, registry
  adapter, pinned model, a TCP probe of the remote), checks `SKY_AI_FETCH`,
  `SKY_AI_ACCEL`, `SKY_AI_REGISTRY` and `SKY_AI_LLAMA_BIN`, and with fetching
  off reports an engine or model that is not provisioned.
- **The console's AI tab shows the model registry:** each model's aliases, and
  on a click (`model=` in the URL) its versions, alias log and eval history.
- New variables: `SKY_AI_REGISTRY`, `SKY_AI_<SLOT>_ADAPTER_REFRESH_S`.
- `examples/71-ai-registry`: register, evaluate, promote, refuse, force, roll
  back and read the lineage, with no model and no network; its test serves the
  promoted adapter through a slot in test mode.

#### Std.Ai.Train (phase 3)

- **`Std.Ai.Train`: fine-tune a LoRA or QLoRA adapter from Sky code.**
  `lora base version` (chat rows) and `loraOnInstructions base version`
  (instruction rows) take a frozen `Dataset.Version`, so the lineage is fixed
  by the type. Builders `withName`, `withQuantisedBase`, `withRank` (8),
  `withAlpha` (twice the rank), `withLayers` (16), `withTargets` (the four
  attention projections), `withLearningRate` (1e-4), `withEpochs` (1),
  `withMaxSteps`, `withBatch` (4 rows), `withSequenceLength` (1024),
  `withSeed` (0), `withCheckpointEvery` (100), `withEvalEvery` (50),
  `withBackend`, `withGgufExport`, `withMergedExport`, `withWorkDir`
  (`.sky/ai/runs`), `withRegistry`, `withMaxRelaunches` (3) and
  `withWatchWindow`. `check` refuses a bad setting (`InvalidSetting`) and an
  empty train or eval split (`DatasetInvalid`) without I/O. The run's id is
  the name and the digest of the job's canonical JSON, so the same job is the
  same run.
- **Base models.** `baseModel`, `withWeights` and `withServing` pin a Hugging
  Face snapshot per backend (a repository at one commit, with the SHA-256 of
  every file) and the GGUF model that serves the adapter. `devBase` is
  Qwen2.5 0.5B Instruct: the `mlx-community` 4-bit snapshot for Mlx, the
  `unsloth` bnb 4-bit snapshot for Unsloth, served on `Local.devModel`.
- **Backends `Mlx`, `Unsloth` and `Fake`.** The backend is not in the code:
  `SKY_AI_TRAIN_BACKEND` (`mlx`, `unsloth`, `fake`) wins over `withBackend`,
  which wins over detection (Mlx on Apple silicon, Unsloth on Linux with an
  NVIDIA GPU). A host that cannot run the backend is `NoAccelerator`, never a
  fallback. `sagemaker` is `InvalidSetting`; `vertex` is phase 4 (below).
  Every trainer speaks one protocol, reads one data order and writes one
  safetensors checkpoint format.
- **A native trainer for Mlx, no Python.** `sky-trainer` is Sky's own LoRA
  trainer: C11 on MLX 0.32.4 through mlx-c. Go tokenizes the data (Qwen2
  byte-level BPE, ChatML, the loss mask) and writes a per-step row schedule,
  so a resumed run reads the same batches; the trainer trains with Adam,
  computes the loss in chunks, backpropagates one layer at a time and writes
  the adapter in the PEFT layout. A memory guard, forked before MLX starts,
  watches the trainer's footprint and ends a run over the cap with
  `ModelTooLarge`, and the workflow never relaunches it into the same cap.
  `provision Mlx` (`sky ai provision --train mlx`) installs the pinned bundle
  for the host (checked by SHA-256, `ChecksumMismatch` installs nothing);
  `SKY_AI_TRAINER_BIN` (new) names an operator's own build. The bundles are
  built only in CI by `.github/workflows/ai-trainer-bundles.yml`
  (darwin-arm64 with ahead-of-time Metal kernels, linux-x64 on static
  OpenBLAS with GCC 13's C++ runtime, glibc 2.35), from sources pinned by
  SHA-256, with the licences, an SPDX SBOM and SHA256SUMS; each unpacked
  archive passes `scripts/ai/trainer/test-trainer.sh` and packs again to the
  same bytes before it is published.
- **Fake trains in the runtime.** The program starts itself again as the
  trainer (`--sky-ai-fake-trainer`): a real process with the real protocol,
  verified checkpoints, crash, relaunch and cancel, and a real no-op adapter.
  Nothing is installed for it (`fake@builtin-1`).
- **Unsloth in a managed Python.** `provision Unsloth` (`sky ai provision
  --train unsloth`) installs a pinned uv 0.12.16, a pinned CPython 3.12.14
  (python-build-standalone 20260924) and a virtual environment from a hash
  lock (`uv pip sync --require-hashes --only-binary :all:`) under the AI home,
  with a cleared environment, a self-check, an SBOM and an id that is the
  digest of every pinned input, and runs the Sky driver with Unsloth core
  (`FastLanguageModel`, `get_peft_model`, AdamW). The lock targets Linux
  x86_64 with CUDA 13 (NVIDIA driver 580 or newer).
  `scripts/ai/lock-toolchains.sh` makes it. With fetching off, a missing
  trainer, toolchain or base is `NotProvisioned`, naming the command.
  `provisionBase` and `toolchainStatus`.
- **Memory controls.** `withQuantBits` (4, 8 or 16; `withQuantisedBase` is
  `withQuantBits 4`) and `withMemoryCap`, with `SKY_AI_TRAIN_SEQUENCE_LENGTH`,
  `SKY_AI_TRAIN_BATCH`, `SKY_AI_TRAIN_RANK`, `SKY_AI_TRAIN_QUANT_BITS` and
  `SKY_AI_TRAIN_MEMORY_CAP` (new) over the builders. A variable that changes
  the adapter is a new run, `plan` says where each value came from, and a
  value that does not parse is `InvalidSetting` naming the variable, never
  showing the value.
- **`plan` and `estimateMemory`.** `plan` checks the job, resolves the backend,
  reads the host and the serving model's shape, and refuses a job that will
  not fit (`ModelTooLarge`) before anything is downloaded. The estimate is a
  documented formula on the high side.
- **A durable training workflow.** `workflow`, `workflows`, `start`, `poll` and
  `drive` run the steps resolve, stage, toolchain, base, shape, launch, watch,
  collect, convert, merge and register as `Std.Durable` steps. The trainer is a
  detached process in its own session, so it outlives the program that
  started it (a Ctrl-C in `sky ai train` detaches the watcher only), and its
  launch token keeps a recycled pid from being attached to. A trainer that dies
  is relaunched from its newest checkpoint whose files match its manifest, up
  to `withMaxRelaunches` times, and reads exactly the batches the first run
  would have read. Each watch lasts at most five minutes, so no step outlives
  its lease.
- **Checkpoints, cancel and resume.** A checkpoint is
  `checkpoints/<step>/` with the adapter and the optimiser state as
  safetensors, a state file and a manifest of digests, written to a temporary
  directory and renamed. `cancel` writes a cancel file and sends SIGTERM to the
  trainer's process group (SIGKILL after 60 s), and the run ends with the new
  failure `TrainingCancelled`. `resume` starts a failed or cancelled run again
  from its newest checkpoint. A run that fails is `TrainingFailed` (new).
  `progress`, `result`, `runs` and the `...At` forms read the run directory.
- **The driver protocol.** One JSON line per event (`hello`, `progress`,
  `metric`, `checkpoint`, `artefact`, `cancelled`, `done`, `error`) with
  `"v": 1`, read from a file at an offset. `decodeEvent` skips an unknown type
  and refuses another version (`ToolchainFailed`). `foldProgress`.
- **GGUF export in Go.** `withGgufExport` converts the PEFT adapter with a Go
  converter in the runtime (F32 tensors, the layout llama.cpp writes), so no
  toolchain carries PyTorch for it. The adapter records
  `sky.adapter.base_id` and `sky.adapter.serving_sha256`. `withMergedExport`
  folds it into the serving model with `llama-export-lora` from the pinned
  engine build. `exportAt` and `sky ai export <run> [--merged]`.
- **Registration and serving.** `withRegistry` registers the adapter with its
  lineage (the dataset version and digest, the base, the run). `adapterRef`,
  `registryAdapter`, `lineage`, `adapterCodec`.
- **`Local.withAdapter`** loads a GGUF LoRA adapter pinned by its digest with
  the model, and refuses an adapter converted for another model
  (`AdapterMismatch`). `sky ai start <slot> --adapter
  file:<path>#sha256=<hex>`.
- **`sky ai train`**, `sky ai train status | runs | resume | cancel` and
  `sky ai export`, each with `--format json`, run by their own bundled program
  (`sky-bundled/ai-train`), so the engine and registry program stays small.
- **Test mode simulates the trainer**: no Python, no model, no network, so a
  program's own `sky test` runs the whole workflow, including a relaunch
  (`fakeCrashAt`).
- **The console's AI tab has a Training section**: each run's status, steps,
  losses, relaunches, checkpoint, registered version and a loss curve, with no
  dataset text.
- New variable: `SKY_AI_TRAIN_BACKEND`.
- `examples/73-ai-train`: a web app that freezes a dataset, trains a support
  adapter with a live progress bar and loss curve, registers it, points `dev`
  at it and answers questions with it. Its test trains offline with a killed
  first trainer and checks the relaunch, the GGUF adapter, the registry and the
  served name.
- Measured on an Apple silicon developer workstation: the native trainer on the
  4-bit dev base (rank 8 on the last 8 layers, q and v, Metal) peaked at
  0.83 GB at 1 × 1024 tokens and 1.75 GB at 4 × 1024 (`docs/ai/train.md`,
  "Measured on a Mac"), and a run killed after its step-8 checkpoint resumed
  to the same adapter.

#### Training on Vertex AI and the GPU tier (phase 4)

- **`Std.Ai.Cloud.Google`: Google Cloud from Sky, over HTTP.** Credentials
  from a service-account key file, workload identity federation (the Security
  Token Service, then the service account impersonated) or the metadata
  server; a user's own login is `NotConfigured`. Calls retry 429 and 503 with
  backoff (`Overloaded` after four), and a refusal is typed: a quota is
  `QuotaExceeded`, a region with no free GPU is `CapacityUnavailable`, any
  other is `RemoteRejected` naming the request. Vertex AI custom jobs, Cloud
  Run services and their operations, IAM invokers, Artifact Registry, Cloud
  Build image builds, Cloud Quotas, Cloud Logging and the Cloud Billing
  catalogue.
- **`Train.withBackend Train.Vertex`: the same job on one NVIDIA L4.**
  `withCloud`, `withBudget`, `withMachinePrices` (a dated price book),
  `withImage`, `withServiceAccount`, `withMaxRuntimeMinutes`, `withSpot`,
  `withKeepStaging` and `withLabels`, each with a `SKY_AI_TRAIN_*` variable
  that wins. `plan` checks the trainer image's digest exists, the staging
  bucket is in the job's region, the L4 quota, and the estimate (provisioning,
  steps, export) against the budget, before anything launches
  (`BudgetExceeded`, `QuotaExceeded`). The launch is exactly once across a
  crash: a create-only intent object in the staging bucket, then the job's
  labels. The run uploads the data, watches the job, mirrors the trainer's
  progress and checkpoints from the bucket, resumes a crashed job from its
  newest verified checkpoint, stops at the budget, downloads the adapter,
  converts and registers it, and deletes the job records and the staging
  prefix. The budget is also the job's hard runtime ceiling, so Vertex stops
  it with no Sky process left. `cancel` cancels the cloud job too.
- **The trainer image.** `trainer.dockerfile`: NVIDIA's CUDA 13 base pinned by
  digest, the pinned CPython and uv, the Unsloth hash lock and the Sky driver
  behind a shim (`sky_cloud.py`) that moves data, checkpoints and the adapter
  through the bucket. `sky ai image build --train` builds it with Cloud Build
  into your own Artifact Registry and prints it pinned by digest. Nothing is
  published to a public registry.
- **`Std.Ai.Serve`: one base, many LoRA adapters, one GPU.**
  `Serve.tier Serve.Vllm Serve.devBase` with `withAdapters`,
  `withMaxAdapters`, `withAliasPolling`, `withToken` and the other builders
  (each with a `SKY_AI_SERVE_*` variable). `Serve.run` stages the base's pinned
  files, runs in front of vLLM with runtime LoRA loading, serves the OpenAI
  routes behind a service token compared in constant time, keeps the aliases
  loaded, loads other versions on demand, evicts the least recently used one,
  and hot-loads a promotion: the old version drains before it is unloaded, so
  no request fails. `/health` is 200 only when vLLM is up and every alias is
  loaded; `/metrics` has `sky_ai_tier_*` and vLLM's own signals.
- **`Serve.cloudRun` and `Serve.deploy`.** The tier and vLLM in one Cloud Run
  service with one L4 that scales to zero, the token from Secret Manager, IAM
  on and `roles/run.invoker` for `withInvokers` only. `deploy` creates or
  updates the service under its etag, waits for the revision (a revision that
  never becomes ready is `DeploymentFailed`), and is idempotent. `render`
  gives the service as Admin API JSON and as Knative YAML, and `dockerfile`
  the tier's image. `teardown`.
- **`Endpoint.withGoogleAuth`** (or `SKY_AI_<SLOT>_AUTH=google`) sends a
  Google ID token for a private Cloud Run tier in
  `X-Serverless-Authorization`, kept until five minutes before it expires.
- **The registry for a tier.** `Registry.registerWith` keeps a version's
  companion files (a trained adapter's PEFT files beside its GGUF file), and
  each registration and alias move writes pointer objects to the store
  (`models/<name>/versions/<n>.json`, `aliases/<name>/<alias>.json`, guarded
  by generation), which the tier reads instead of the database.
  `Registry.storeResolver`, `readPointer`, `readManifest`,
  `publishPointers`. `Store` gains generation-guarded `putIf`, `getObject`,
  `list`, `deletePrefix` and `bucketLocation`.
- **`Std.Ai.Failure`**: `QuotaExceeded`, `CapacityUnavailable` and
  `DeploymentFailed`, and `toErrorWith` for a failure with the provider's own
  detail.
- **CLI**: `sky ai train --backend vertex` (with `--project`, `--region`,
  `--machine`, `--staging`, `--budget`, `--image`, `--price`,
  `--price-book`, `--spot`, `--keep-staging`, `--label`), `sky ai serve`
  (`--image` writes the static linux/amd64 tier binary, its Dockerfile and its
  service), `sky ai deploy`, `sky ai teardown`, `sky ai cloud ls`,
  `sky ai cloud prices`, `sky ai image build` and `sky ai registry publish`,
  run by a third bundled program (`sky-bundled/ai-cloud`).
- **A Google Cloud emulator in the runtime.** Under `sky test` with
  `SKY_AI_GCP_ENDPOINT=http://sky-gcp.invalid`, every Google Cloud call is
  answered in process and statefully (Vertex jobs run the Fake trainer into the
  bucket), so a program tests its cloud workflow offline.
  `runtime-go/rt/testdata/fakegcp` serves the same emulator on a loopback
  port for several processes, and test mode lets requests to that one host
  through.
- **The console's AI tab** shows a Vertex run's job state and spend against
  its budget, and a "GPU tiers" section.
- **Live tests under a hard cap.** `scripts/ai/gcp-bootstrap.sh` sets a
  project up once; `scripts/ai/gcp-live.sh` runs
  `rust/crates/sky/tests/ai_gcp_live.rs` (`Need::GcpLive`): it checks the cost
  ledger (`scripts/ai/live/gcp-ledger.jsonl`) before it starts, labels every
  resource, tears everything down on exit and fails the run if anything is
  left. `.github/workflows/ai-cloud-live.yml` runs it on manual dispatch only.
- New variables: `SKY_AI_TRAIN_PROJECT`, `SKY_AI_TRAIN_REGION`,
  `SKY_AI_TRAIN_MACHINE`, `SKY_AI_TRAIN_STAGING`, `SKY_AI_TRAIN_BUDGET`,
  `SKY_AI_TRAIN_IMAGE`, `SKY_AI_TRAIN_SERVICE_ACCOUNT`,
  `SKY_AI_TRAIN_LABELS`, `SKY_AI_SERVE_*`, `SKY_AI_GCP_ENDPOINT`,
  `SKY_AI_<SLOT>_AUTH`.
- `examples/74-ai-cloud`: a web app that trains a support adapter on Vertex
  AI under a budget, registers it, deploys the GPU tier to Cloud Run and asks
  it. Its test runs the whole lifecycle against the emulator.

### Fixed

- **`Train.withLearningRate` reaches the native trainer.** The runtime read
  the learning rate from `driver.json` as a plain float, but it decodes that
  file with exact numbers, so every `Mlx` run trained at the default `1e-4`
  whatever the job set. It now reads the number the job wrote (found by
  `examples/76-ai-shell-command`, whose job asks for `2e-4`).
- **`Trace.totalCost` no longer adds two currencies, or drops a bad row.** It
  added every row's amount whatever its currency, so a run priced in USD and
  in EUR gave one wrong number, and it skipped a stored cost that was not a
  decimal. It now fails with `InvalidInput` in both cases, and adds priced
  rows only (an unpriced row has no cost, and `Trace.runSummary` counts it).
- **The AI runtime no longer has a raw panic for a failed randomness read.**
  `aiRandomHex` panicked when `crypto/rand` failed. It now returns a typed
  `EngineFailed`, and each caller (an engine key, a registry id, a temporary
  file name) passes it on. Since Go 1.24 `crypto/rand.Read` never returns an
  error (it stops the process), so this path is reached only through the test
  hook, which proves every caller handles it.
- **The console's AI panel times a slot's stream and its calls the same way.**
  A call's latency included its queue wait and a stream's did not. Both now
  run from the queue place, and each record carries its queue wait.
- **A bad AI setting fails loudly; it is never skipped.** An AI variable
  (`<PREFIX>_AI_<SLOT>_*`, the machine's `SKY_AI_FETCH`, `SKY_AI_ACCEL`,
  `SKY_AI_TRAIN_BACKEND`, `SKY_AI_GCP_ENDPOINT`, `SKY_AI_REGISTRY`, the GPU
  tier's `SKY_AI_SERVE_*`, the device settings) whose value does not parse
  used to fall back to the code value or the default in silence. Now a
  setting read at start-up refuses the start (a Sky.Live app or a
  `Server.listen` program exits 1, an embedded app returns the failure), and
  one read at call time fails the call, both with a typed `InvalidSetting`
  that names the variable and the form it expects and never shows a value
  that could be secret. A `withX` value in code that does not parse (for
  example `Local.withContext 0`) is the same failure, naming the builder.
  Also refused now: a URL without `http://` or `https://` in every mode, and a
  port above 65535. Sky.Live's own settings (`LIVE_TTL`, `LIVE_PORT`, …) keep
  their current rule in this release. See the testing guide's Configuration
  section.
- **OTLP trace export keeps the endpoint's path, and metrics and traces name
  the same service.** A base `OTEL_EXPORTER_OTLP_ENDPOINT` with a path
  (`https://gateway/otlp`) sent traces to `/v1/traces` at the host, dropping
  `/otlp`, when the endpoint came from `Sky.Config.withTelemetry`. Traces now
  go to `<endpoint>/v1/traces` and `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` is
  used as given, as the OTLP specification says. The trace resource and the
  console hub's OTLP envelope now share one service name (`SKY_SERVICE_NAME`,
  then `OTEL_SERVICE_NAME`, then `K_SERVICE`). The hub envelope's default
  `service.instance.id` is the host name (it was `instance-0`).
- **The Android device test no longer depends on how the emulator's network
  boots.** An Android emulator reports its cellular network as metered until
  its Wi-Fi comes up, so the slot's `prepare` was refused (a metered
  connection) or not by timing, and `gate-ai-device-android` failed now and
  then. The device flows' fixture slot allows metered downloads
  (`Device.withMetered True`); the metered rule itself stays covered by
  `tests/Std/Ai/DeviceTest.sky`.
- **"Not shipped" is now "not supported yet".** The SageMaker training backend
  is refused with `InvalidSetting` naming the variable, and the message, the
  testing guide and the design say "not supported yet".
- **An Android build on a machine with no Android user directory.** The APK
  build made the debug keystore with `keytool` in `~/.android` without
  creating it, so a fresh machine (a CI runner) failed with
  `FileNotFoundException`. The build now uses the directory the SDK tools use
  (`ANDROID_USER_HOME`, else `ANDROID_SDK_HOME/.android`, else
  `~/.android`) and creates it first.

- **A Sky.Live page reconnects within about a second of the server coming
  back.** The stream's reopen backoff doubles to a 16 s cap, and fast
  failures (a proxy's 503 while its upstream restarts) reach the long steps
  within seconds, so a restart of a second or two could leave a page, the
  Sky Console included, offline for up to 16 s more (the release gate's
  console-live e2e saw 21 s once). While a long step waits, the client now
  sends its side-effect-free session ping once a second and reopens as soon
  as anything but a gateway error answers. Regression:
  `TestLiveJS_ReopensAsSoonAsTheServerAnswers`.

- **An app with a `Std.Ai.Device` slot is refused on `--target
  desktop:windows` and `desktop:linux`, with the reason.** The desktop device
  engine runs behind the macOS window only in this version, so on those
  targets no shell answers the device ops and the slot could never run on the
  device. `sky build` and `sky check` now say this is not supported yet and
  name `web:app` in a browser, where a device
  slot runs in the browser engine, else on the server, or fails typed
  (`DeviceUnsupported`) for a `DeviceOnly` slot.
- **`Std.Ai.Registry.adapterFor` reads the device clearance with a `case`.**
  `v.onDevice /= Nothing` went through the erased `!=` kernel and added one
  runtime narrowing to every program that resolves a registry adapter
  (examples 72, 73 and 74); the coerce-floor golden holds.

- **Sky.Http.Server: a second `Server.listen` in one process serves.** A
  program that served two ports (a public API and an admin API, each started
  with `Task.spawn (Server.listen …)`) lost the second server: every
  `Server.listen` shared one Sky Console owner, so the second one mounted the
  console again and panicked before it bound. Nothing listened on its port and
  no error reached the program. Each `Server.listen` now owns its own routes,
  the first one in the process serves the Sky Console (one per process, as
  with Sky.Live), and the console is released when that server stops. A
  failure to start is the Task's `Err`: a port already in use is
  `Err (Unavailable "Server.listen did not start: port N is already in use")`
  (still printed loudly on stderr), and so is `SKY_CONSOLE_AUTH=token|app`
  with no console to mount. Before, both exited the whole process, which also
  ended any other server in it. A `main = Server.listen …` still exits 1 on
  them, through the entry's `Err` path.

- **Sky.Spa: a server branch that reads a model field through a value derived
  from the model now sends that field.** `let m2 = { model | n = 0 } in if
  m2.flag …`, `let m2 = stamp model`, `(stamp model).flag` and a `case` on
  such a value read `flag` of the client model, but the request left it out.
  The backend rebuilt `flag` from `init ()` and could take another branch than
  Sky.Live, so a click ran no task, or the wrong one. The request now carries
  the field (or the whole model, where the read cannot be mapped to a field).
  A field written on a guard helper's allow path and kept on its reject path
  now rides the request too; before, the rejected branch answered `init ()`'s
  value for it.

- **Sky.Spa: a server branch's `Cmd.none` path dispatches nothing.** For an
  arm that runs one `Cmd.perform … Got` on one branch and returns `Cmd.none`
  on another (`if model.flag then ( model, Cmd.perform t Got ) else ( model,
  Cmd.none )`), the backend answered `Err "… carried no server task to run"`
  on the `Cmd.none` branch, and the client ran `Got (Err …)`: a failure the
  app never had. Sky.Live dispatches nothing there. The client now runs such
  an arm's conditions itself and sends no request on a `Cmd.none` branch.
  Where it cannot see the `Cmd.none` (a guard helper's reject path), the
  backend answers that no task ran (`result : List (Result Error T)`, empty),
  and the client dispatches nothing.

- **Sky.Spa: a server arm runs async through `case`, `if`, `let` and
  helpers.** On `--target web:app`, an arm whose `( model, cmd )` tuple sat
  inside a `case`, an `if`, a `let` or a helper held later Msgs for its whole
  request (`Spa.rpcHold`), so the page froze while a slow call ran: in
  `examples/72-ai-support-desk` a click on a ticket showed no selection and
  no "drafting" label until the model answered, and typed text applied late.
  Sky.Live shows them at once. Such an arm now runs async when every part the
  client runs reads no server data: the client runs the arm as written (a
  helper through a client copy), with each command that needs the server
  replaced by the request, and a `Cmd.none` branch sends no request. Helpers
  must be top-level functions called with all their arguments (directly or
  through `|>`), in the module that declares `update` or in a module the
  client already uses. An arm that reads or writes the signed session holds,
  and so does every arm that writes the model when `App.withGuard` reads the
  session (its trusted value is on the server). The build prints a note for
  every arm that holds: `` `Send` holds later Msgs while its request runs:
  <reason>. To run it async, as Sky.Live does: <change>. `` A client copy that
  does not compile makes its arm hold instead of failing the build.

- **Sky.Spa: an `update` laid out with two-space indentation did not split.**
  The generated client `update` writes each arm's pattern at column 8. A
  client arm whose body sat at column 6 kept it there, left of its pattern,
  and a server arm's pattern carried the source's newline and indent, so the
  generated `update` did not parse. Client arms left of column 8 now move
  right as a block, and patterns are written trimmed.

- **`sky fmt` no longer moves an own-line comment to a different place in
  the code.** A comment above an `if` then-branch moved into a lambda in that
  branch (`Task.map (\_ -> ..)`) or below `else`. A comment above a pipeline
  step or a call argument moved into a lambda, and a comment above a let
  binding's body, a record field's value or a let body moved below the `in`
  body or above `in`. Each construct now keeps the comments in its own gaps,
  and a lambda claims only the comments between `->` and its body.

- **`sky fmt` lays out operator chains, list patterns and record types in
  annotations correctly.** A chain that mixed precedence levels was flattened,
  so `t == "p" || t == "nav"` could break between `t` and `== "nav"`; a chain
  now breaks only at its loosest operator. A list pattern lost its inner
  spaces (`[ only ]` became `[only]`). Every record type with two or more
  fields broke, and in an annotation that put its commas and closing brace at
  column 0; it now stays on one line when it fits, and a broken one breaks the
  annotation one argument per line. The stdlib, the bundled apps, `apps/` and
  `examples/` are reformatted, and a new `fmt-clean` gate keeps every tracked
  `.sky` file there `sky fmt`-clean.

- **A stdlib module that did not parse stopped the build with an internal
  compiler error.** The stdlib is trusted and was not checked for parse
  errors, so a recovered error node (an operator section such as `(+)`, which
  Sky has no grammar for) reached lowering as `an error-recovery expression
  reached lowering`, naming no file, and an extra closing parenthesis at the
  end of a declaration was dropped in silence. The build now reports a stdlib
  parse error as `[E0001]` with the stdlib file and line
  (test `a_stdlib_module_that_does_not_parse_names_its_file`). Two such
  parentheses in `Std.Ai.Cloud.Google` and `Std.Ai.Registry` are fixed.
- **Credentials were read when a Task was built, not when it ran.**
  `Std.Ai.Cloud.Google` read `GOOGLE_APPLICATION_CREDENTIALS`, and
  `Std.Ai.Store` read `AWS_ACCESS_KEY_ID` and the instance metadata address,
  while the Task was being built. A Task built once (a top-level value) and run
  after the variable changed used the old value. They are now read when the
  Task runs (`GoogleAuthTest.sky` in `ai_cloud_train_flow.rs`).

- **Two types of one module could share a constructor name.** The module
  type-checked and failed `go build` (`too many arguments in call to …`), or
  showed a confusing type mismatch. It is now `[E1002]` at the second
  constructor (`rust/crates/hir/tests/duplicate_constructor.rs`).
- **A Sky.Spa client that shares a module with an AI slot did not build:**
  the wasm half was given the server-only slot declaration
  (`undefined: rt.AiDeclareSlots`). Only the server half declares slots now.
- **The AI slot scan read a type's `(..)` as exposing every value**
  (`import Std.Ai.Endpoint exposing (Mode(..))` made a bare `endpoint` a
  slot call) and matched names inside strings and comments.
- **A large response was cut at the server's 30-second write deadline** on a
  slow link: an Android emulator's model download ended with "unexpected end
  of stream". A blob's deadline now moves with its size.
- **A Sky.Spa server arm whose task asks a device slot did not split.** A
  task that opens a server effect and then calls `Device.provider` (the
  self-check of `examples/75-ai-everywhere`) was read as a `Std.Native`
  client effect, and the build failed with "returns a Std.Native client
  effect, but its module does not import Std.Native". Such a task now runs on
  the server, where `Std.Ai.Device` answers as the slot. A task that asks the
  device alone stays in the client
  (`rust/crates/project/tests/spa_ai_device_mixed.rs`).
- **A `Server.listen` app said it was listening before it was.** The
  "listening" line, which `sky run`'s supervisor, the build-run gate and the
  flow tests read as the readiness signal, was printed before the port was
  bound, so under load a client that read it was refused (the
  `ai-device-partition` gate failed right after a rebuild). The port is bound
  first now (`TestServerListen_PrintsListeningOnlyOnceBound`).
- **`--ai-embed` could leave an `--embed` app's database running.** The
  server's `--sky-ai-export` step ended with `os.Exit`, which skips the
  embedded PostgreSQL's shutdown; it now ends through `rt.ExitProcess`
  (`pg_embed_exit_audit_test.go` was red).
- **A streamed answer on WebGPU failed** ("trying to suspend without
  WebAssembly.promising"): the streaming engine functions were not JSPI
  exports of the WebGPU build (`ai_device_engine_exports.rs`).
- **The device e2e reused an earlier run's model in WebKit**, whose persistent
  context keeps the origin-private file system across profiles; each probe
  run now starts from an empty device store.
- **The server-rendered page of a Sky.Spa app named no browser engine.** The
  `sky-ai-engine` meta was only in the static `index.html`, so an app with
  routes never offered the device. `sky build` now writes it into the backend
  with the wasm name (`spa_split::bake_built_ai_engine`).
- **A Sky.Spa split app whose `init` command reaches the server failed to
  build.** `update` arms that return `Cmd.perform <server task> ToMsg` were
  rewritten into an RPC, but `init` was copied into the wasm client verbatim,
  so `sky build --target web:app` on `examples/72-ai-support-desk` failed with
  `Undefined name: loadTickets` and reported a split defect. The client `init`
  now sends one RPC (`POST /_rpc/SpaInit_`); the backend runs `init`'s command
  and answers the follow-up Msgs, which the client dispatches through
  `update`. This covers a direct `Cmd.perform`, `Cmd.batch`, helpers, `let`
  bindings, qualified bindings of other modules and an `init` in a sibling
  module (`spa_split::plan_init_rpc`; tests in `spa_split_flow.rs`).
- **A Sky.Spa split backend lost the app's `[database]` settings.** The
  generated `backend/sky.toml` carried only `[live] store` / `storePath`, so a
  database-backed app built with `--target web:app` answered every read with
  "db.connect: no path given". The backend now carries the runtime tables the
  build bakes into the binary (`[database]`, `[log]`, `[analytics]`, `[jobs]`,
  `[env]`, `[security]`) verbatim (`spa_split::emit_backend_runtime_sections`).
  This is compatibility for projects that still keep these tables: settings
  belong in code (`Sky.Config.withDatabase` and the other `withX` builders),
  with the operator's variable winning, and the split carries code as it is.
- **A Sky.Spa split backend ignored the app's code configuration.** The
  `--target web:app` synthesis dropped `App.withConfig` and `App.withBase`, so
  the backend took its session store, TTL and CSRF switch only from
  `sky.toml` `[live]` or the environment, and its log, database and telemetry
  from `sky.toml`. Both builders are now carried into a `spaServerConfig_`
  boot task (`App.applyServerConfig`, new) that the backend runs before it
  listens, in the builder layer: operator env > code > default, as in the
  Sky.Live build. The boot line names `App.withConfig` as the store's source
  (`Spa_applyServerSettings`; test
  `a_spa_backend_honours_the_store_the_app_names_with_with_config`).
- **`sky ai rollback` and `sky ai lineage` read the database from `sky.toml`.**
  The CLI passed the project's `[database]` path or url to the bundled
  program. In a project with a pipeline (`src/Ai.sky`) these verbs now run
  through it, as `promote` does, on the database and registry its code names
  (`Pipeline.withDb`, `Pipeline.withRegistry`); `--db`, `SKY_DB_PATH` and
  `DATABASE_URL` still win. Nothing in `sky ai` reads `sky.toml` settings
  (test `registry_verbs_use_the_database_the_project_code_names`).
- **`sky test` gave a database named in code no throwaway copy.** The
  offline test database was planned from `sky.toml` `[database]` only, so a
  project that names its database with `Config.withDatabase` ran its tests on
  the real file (`examples/72-ai-support-desk` wrote `support-desk.db`). The
  plan now also reads the `Config.withDatabase (Sqlite …)` / `(Postgres …)`
  the code names (`project::code_database_engine`; test
  `a_database_named_in_code_gets_the_throwaway_database`).
- **`examples/72-ai-support-desk` names its database in code.** Its
  `sky.toml` holds only the name, entry and source root; `Tickets.database`
  is `Config.withDatabase (Config.Sqlite "support-desk.db")`, and the app,
  the pipeline (`Pipeline.withDb Tickets.connect`) and the registry connect
  through it. `SKY_DB_PATH` replaces it. `Db.connect`'s documentation and its
  "no path given" error now name `Config.withDatabase` and `SKY_DB_PATH`
  instead of `sky.toml`.
- **The memoised-binding lint warned about every top-level AI slot that serves
  registry adapters.** `chatSlot = Endpoint.endpoint "chat" |>
  Endpoint.fromRegistry (Registry.resolver openRegistry)` only STORES the
  task that opens the registry, but the lint read it as a frozen database
  read. A `Std.Ai` `Endpoint`, `Provider`, `Registry` or `Pipeline` is now a
  descriptor like `Db` and `Store` (`caf_stale_read_lint.rs`).
- **The startup report and `sky doctor` missed the synthetic teacher's slot.**
  A module that imports `Std.Ai.Dataset.Synthetic` uses the stdlib's
  `"teacher"` slot, as one that imports `Std.Ai.Eval` uses `"judge"`.
- **The slots a build reports are the ones its entry reaches**: an app's
  binary no longer lists a teacher or judge that only its AI pipeline uses.
- **`sky ai promote | rollback | lineage --registry <url>` lost to
  `SKY_AI_REGISTRY`.** The flag now wins, as the usage text said.
- **`sky ai promote` re-gated a version's evidence on its own**, so a version
  that regressed against the one the alias served could still be promoted on
  an absolute floor. It now compares (`promoteCompared`).
- **`Eval`'s `JsonShape` failed every answer a model wrapped in a code
  fence.** Found running the flagship's suite on the real 0.5B model, which
  answered ```` ```json {…} ``` ````. An answer that is one Markdown code fence
  is now read inside the fence; prose around the JSON still fails.
- **A new project's `.gitignore` did not ignore `.sky/`**, where the local
  registry store, frozen datasets and the `sky ai` build cache live.
  `sky init` writes `.sky/` into `.gitignore` and `.dockerignore`.
- **A judge that answers `5` instead of `SCORE: 5` no longer fails every
  rubric case.** The pinned 0.5B development model, the default judge, drops
  the label; `Std.Ai.Eval` now also reads a reply that starts with one digit
  from 1 to 5. A reply with no score still fails the case.
- **`sky ai <verb> --format json` printed a non-JSON line on its first run.**
  The one-time "building bundled app" notice of every bundled program
  (`sky ai`, `sky doc --serve`, the console) went to stdout; it now goes to
  stderr, so stdout carries only the verb's output.
- `docs/tooling/testing.md` said a test-mode HTTP fixture cannot tell two
  requests to the same URL apart by body. It can: `match.bodyContains` has
  been read for some time, and the page now documents it.
- **Two `sky ai` processes that met a cold cache could break each other's
  build.** Both built the bundled app in the same directory, and one could
  delete the source the other was reading ("could not materialise bundled
  source"). `rust/crates/sky/src/bundled.rs` now builds in a staging directory
  of its own and renames it into place. The first rename wins, and the other
  process uses that build.
- **Two Std.Ai flow tests could share a scratch directory.** Their names came
  from the clock, which macOS gives in microseconds, so two tests that started
  together got the same directory and one fake engine. `ai_cli_flow` then
  counted another test's engine launches and failed about half the time. The
  Std.Ai flow and live tests now add a per-process counter to the name.
- **The GGUF reader dropped float32 metadata values.** A `float32` key (for
  example a LoRA adapter's `adapter.lora.alpha`) read as no value
  (`runtime-go/rt/ai_gguf.go`). It now reads as its number.
- **`Just`, `Ok` and `Err` around the result of a polymorphic function failed
  `go build`.** `Result.andThen f r |> Just` at a `Maybe (Result Error Rec)`
  slot passed `sky check`, but the erased `rt.SkyResult[any, any]` reached
  `rt.Just[rt.SkyResult[…, Main_Rec_R]]` with no narrowing. The constructor
  argument is now narrowed to the payload type, as a user constructor's is.
  The same holds for a record whose alias has the same fields as the
  payload's alias in another module.
- **A function defined with fewer parameters than its type returned a zero
  value when passed as a function.** `withRank : Int -> Job -> Job` defined as
  `withRank n = update (…)` and passed to an `(Int -> Job -> Job)` parameter
  dropped its second argument at run time, and the next `case` panicked. The
  compiler now adapts the currying in the emitted Go.
- **A record-update lambda at an anonymous record type failed `go build`.**
  `update (\s -> { s | rank = n }) job`, where `update` takes a
  `{ name : String, rank : Int } -> { name : String, rank : Int }`, now builds,
  as it already did with a `type alias`.
- **The runtime function adapter returned a zero value for a curried
  function.** A Go func of shape `func(int) func(Job) Job` reaching a
  `func(int, Job) Job` slot through `rt.Coerce` now gets every argument group.
  A shape that cannot be adapted fails as a classified `CoerceFailure`.
- **Fewer runtime narrowings in emitted Go.** A union over a type its own
  module declares stays sealed when another module, the stdlib included,
  declares the same name. `String.fromInt`, `modBy` and the `Math` functions
  `round`, `floor`, `ceil`, `sqrt`, `pow`, `sin`, `cos`, `tan` and `log` over
  typed arguments call the runtime's typed functions. An empty list at a
  typed slot is built at that type.

### Tests

- `examples/75-ai-everywhere` builds for `web:app`, `desktop:mac` and
  `mobile:ios` in the release job `gate-ai-device-native`, and for
  `mobile:android` in `gate-ai-device-android`
  (`ai_device_native_flow.rs`, `example_75_builds_for_*`).

- The Sky.Spa differential split fuzzer (`xtask harness --only
  spa-diff-fuzz`) now compares the leaf and the command each leg takes, not
  only the model, and checks client-result roots. For a client-result arm the
  client runs itself, it checks that the client sends the request exactly on
  the leaf where the direct update performs. It fails when a Model field takes
  one value over every generated model. New fixture
  `tests/fixtures/spa-readset-noneleaf`; new falsifier
  `spa-diff-fuzz.condition-read-dropped`.

- The differential split fuzzer builds the client leg of every async arm with
  the split's own emitter and checks where it sends (exactly where the direct
  update's command is not `Cmd.none`) and, for an arm that makes its own model
  write in the client, that its model is the direct update's (the split
  applies no server write-set there). New fixture
  `tests/fixtures/spa-async-leaves` (`SPA_DIFF_FUZZ_EXPECTED` 46); new
  falsifiers `spa-diff-fuzz.async-arm-drops-write` and
  `spa-diff-fuzz.async-arm-sends-on-keep`. New tests in `spa_split_flow.rs`
  (`async_leaves_run_their_model_write_in_the_client`,
  `identity_arms_hold_and_a_guard_on_identity_holds_every_write`,
  `std_app_sibling_update_two_space_layout_runs_async_and_builds`,
  `example_72_select_redraft_send_are_async`) and a browser stage in
  `scripts/spa-rpc-order-e2e.sh` (`scripts/spa-async-arms-verify.mjs`): the
  app's model call is held open, and the page is read while the request is
  pending, in Chromium and WebKit, against Sky.Live.

- Device (phase 5): `tests/Std/Ai/DeviceTest.sky` (every rule of the
  decision, the status, the wire values, the spec builders, record, replay
  and one suite scored on both sides), the `allowOnDevice` cases of
  `RegistryTest`, `runtime-go/rt/ai_device_serve_test.go` (the offer, the
  allow-list, the chunk list, the fallback call's rules, the write deadline),
  `ai_device_worker_test.go` (under node: no silent CPU run, the streaming
  SHA-256, chunk and file digests, a refused store),
  `ai_device_desktop_test.go`, `rust/crates/sky/tests/ai_device_flow.rs` (the
  build errors, the split, the served offer) and `ai_device_native_flow.rs`
  (the iOS simulator, the Android emulator and the Mac app, ignored in the
  per-commit run), and `scripts/ai-device-e2e.sh` (Chromium and WebKit under
  the strict policy). `go run ./cmd/sky-tiny-gguf` writes the synthetic Qwen2
  model they run.
- Streaming: `runtime-go/rt/ai_stream_test.go` (pieces from a managed engine,
  one piece from a server that does not stream, retries before the stream
  only, typed failures, close releases the queue place),
  `TestDeviceStream*` (the streaming fallback route and its rules),
  `TestDeviceWorkerStreamsAnAnswer`, the `chatStream` / `readStream` cases of
  `ProviderEndpointTest.sky`, and `scripts/ai/device/test-engine-core.sh`
  (`test_sky_llama.cpp`: the streamed answer equals the one-call answer, in
  whole UTF-8 pieces). The probe streams on every target.
- Pipeline (phase 2 part C): `tests/Std/Ai/PipelineTest.sky` (members, alone
  and against an alias, the typed gate failure, the attached report,
  `--promote-to` on a pass only and only against a compared alias, the
  compared promotion, `--expect`, datasets frozen and registered once, tasks
  with arguments, unknown members, usage errors); additions to
  `RegistryTest.sky` (dataset versions, `ChecksumMismatch`, references,
  `trainedOn` by reference, compared evidence), `SyntheticTest.sky` (a
  journalled re-run with a teacher and a judge that fail every call),
  `EvalTest.sky` (`judgeAnswerWith`), `DatasetTest.sky` (spilled dedupe over
  three chunks, the engine tokenizer's fallback);
  `runtime-go/rt/ai_dedupe_test.go` (the set never holds more than its limit
  in memory, the live heap does not grow with ten times the keys, merges,
  sweeps; `inspect`'s duplicate check stays within its limit and names the
  first row of every repeat), `DatasetTest.sky` (a spilled `inspect` over
  three chunks), `console_app/console_ai_eval_source_test.go` (an eval run's
  source label), `ai_console_test.go` (runs read from the database, merged with the
  ring); `rust/crates/sky/tests/ai_pipeline_flow.rs` (the flagship's suites
  offline, the whole lifecycle through the CLI on the fake engine, the
  adapter guard, the app serving the promoted adapter, refusals without
  `src/Ai.sky`); `ai_cli_flow.rs` shape refusals; unit tests for
  `ai_entry`, scoped `ai_slots`, `ai_project` (the cache key, pruning),
  `ai_doctor`; the reject corpus case `ai_eval_passed_is_opaque` (promotion
  without `Passed` does not compile); corpus surface `aipipeline`.
- Registry (phase 2): `tests/Std/Ai/RegistryTest.sky` (versions, lineage,
  evidence, compare-and-swap race, rollback stack, block, force, resolver),
  `tests/Std/Ai/StoreTest.sky` (SigV4 against the AWS examples, locations,
  local put and fetch), `tests/Std/Ai/EvalTest.sky` (journal, calibration,
  kappa, gate refusal, pairwise, report codec), `runtime-go/rt/ai_store_test.go`
  (digest-checked transfers against an httptest bucket, adapter detection,
  `SKY_AI_REGISTRY` precedence), `ai_endpoint_registry_test.go` (served name,
  refresh, failed refresh, `--lora`, engine switch, `AdapterMismatch`, a
  swapped file), `ai_startup_test.go`, the console registry section;
  `rust/crates/sky/tests/ai_registry_flow.rs` (program + CLI on SQLite with the
  fake engine, GCS and S3 offline in test mode, the example, and the same
  registry on a real PostgreSQL cluster, `--ignored`), `doctor_flow.rs`, the
  `ai_slots` and `ai_doctor` unit tests, corpus surface `aistore`, and the
  console-controls e2e registry check.
- `runtime-go/rt/ai_test.go` against a fake engine
  (`runtime-go/rt/testdata/fakellama`): the resolution rule, precedence and
  prefix, checksum refusal for models and engine archives, fetch off,
  resumable downloads, GGUF parsing and hostile headers, fit planning, the
  queue, remote retries and no fallback, launch hygiene (key file, cleared
  environment, loopback), crash restart, giving up, exit outside
  development, idle unload, sharing, stop and orphan reaping.
- `rust/crates/sky/tests/ai_cli_flow.rs`: the `sky ai` verbs and a compiled
  program's slots on the fake engine. `ai_local_live.rs`: a live test that
  runs a program with no configuration on the real engine and model (chat
  and an embedding); CI runs it in its own job with the engine and model
  cached (`ai-local-live`, release `gate-ai-local`).
- `tests/Std/Ai/ProviderEndpointTest.sky`: options, embeddings, the Local
  values and the Endpoint resolution a program observes.
- Domain failures and `Std.Ai.Failure`: `runtime-go/rt/error_domain_test.go`
  (the runtime's tags follow `Error.sky`, `ErrDomain` / `DomainOf` round
  trip, every AI code's kind, flag and attributes, the Go and Sky tables
  agree, no URL secret in an attribute, `SkyShow`, log fields);
  `tests/Std/Ai/FailureTest.sky` (`fromError (toError f) == Just f` for every
  failure, kinds, retry flags and delays, other domains and unknown codes);
  `tests/conformance/tests/SkyCoreErrorCoverageTest.sky` and
  `CodecConformanceTest.sky` (the helpers, the wire shape, forward-compatible
  decoding); `rust/crates/ty/tests/error_details_domain_hint.rs` (the
  `[E3001]` hint); `ai_cli_flow.rs` (a compiled program reads a remote 429 as
  `Overloaded` with its delay and status, and `NotConfigured` with its
  setting); the corpus surfaces `aifailure`, `aieval` and the error battery's
  domain rows.
- `Std.Ai.Eval`: `tests/Std/Ai/EvalTest.sky` (every scorer, the judge and a
  judge reply without a score, seeded samples, digests, tools, gates and their
  typed failure, cost, McNemar, regressions, JUnit, Markdown, the judge mocked
  history); `rust/crates/sky/tests/ai_eval_test_mode_flow.rs` (in test mode
  the default judge is a `tests/mocks/` fixture, and no engine starts).
- The console's AI tab: `runtime-go/rt/ai_console_test.go` (the API's slots,
  calls, filters and eval runs, no secret, bounded rings) and the embedded
  scenario of `scripts/console-controls-e2e.sh`, which drives the fixture's
  slots against a fake model and operates the tab, the outcome and slot
  filters, an eval run's cases and a reload in Chromium and WebKit.

### Migration

- **A bad AI variable now stops the start (loud).** An app that started with
  an AI variable that did not parse (an `SKY_AI_CHAT_MAX_INFLIGHT=lots`, a
  `SKY_AI_FETCH=maybe`) used to run with the default. It now refuses to start,
  naming the variable and the form it expects. Fix or unset the variable.
- **`Trace.totalCost` fails on a run priced in two currencies (loud).** Read
  `Trace.runSummary` for the total per currency.
- **`sky ai promote` compares against the alias's version (loud).** A version
  whose attached report regresses against the report of the same suite on
  the version the alias serves is refused with `GateFailed` (exit 1), where it
  used to be promoted when its own report cleared the thresholds. Evaluate the
  candidate against the alias (`sky ai eval <suite> --against <alias>`), or
  force it with a reason.
- **A new `ErrorDetails` variant (loud).** A `case` over `ErrorDetails` with
  one arm per variant and no `_ ->` is `[E3001]`. Add `_ ->`, or use
  `Error.domain` / `Error.isRetryable` / `Error.retryAfter` or a domain's
  typed view. `docs/migration/v0.28.md#a-new-errordetails-variant`.
- **`Error.isRetryable` follows a domain failure's flag (silent).** A crashed
  or failed AI engine, a missing accelerator and a failed toolchain are
  `Unavailable` and no longer retryable. Errors without a domain failure keep
  the kind rule.
- **An older peer reads a domain failure as no details (silent).** Its kind
  and message survive.
- **Std.Ai failures carry typed details (silent).** `info.details` is now
  `Just (Domain …)` where it was `Nothing`. Code that matched `Nothing` to
  mean "an AI failure" matches the domain instead (`Error.domain err ==
  Just "ai"`).
- **`Provider.chat` sends the same request (silent).** It is
  `Provider.chatWith Provider.defaultOptions`.
- **Typed tools are opt-in (silent).** `Tool.tool`, `Provider.ToolSpec`,
  `Provider.chatTools`, `Provider.customTools` and `Agent.nativeToolLoop` keep
  their types and send the permissive `"parameters": {"type": "object"}` as
  before. Use `Tool.typed` and `Provider.chatStructured` to opt in.
- **The prompt-based tool loop passes an object `args` on (silent).** When
  the model gave `args` as a JSON object instead of a string,
  `Agent.toolLoop` used to run the tool with an empty string. It now runs it
  with the object's JSON text, which a typed tool decodes.
- **New stdlib names.** `Std.Codec` exports `JsonSchema` and `jsonSchema`.
  `Std.Ai.Provider` exports `ToolSchema`, `ToolRequest`, `ResponseFormat`,
  `ResponseShape`, `Structured`, `responseShape`, `responseFormat`,
  `shapeCodec`, `decodeStructured`, `chatStructured`, `chatToolRequest`,
  `measureToolRequest` and `customToolRequest`; `Std.Ai.Tool` exports
  `typed`, `parameters` and `checkArguments`; `Std.Ai.Agent` exports
  `structuredToolLoop` and `structuredToolLoopWith`.
- **New stdlib names.** `Std.Ai.Provider` now exports `Options`,
  `defaultOptions` and `embed`. A program that exposes it with `(..)` together
  with `Std.Watch` (`Options`, `defaultOptions`) or `Std.Html` (`embed`) and
  uses one of those names bare gets `[E1012]`, which names both modules. Qualify
  the name (`Html.embed`) or import it by name
  (`import Std.Html exposing (embed)`). `docs/migration/v0.28.md`.
- **Training is new.** Nothing in `Std.Ai.Train` breaks a v0.27.20 program.
  A host that ran a pre-release v0.28 build cleans `toolchains/mlx/` and
  `toolchains/fake/` from the AI home, and a run that a Python Mlx driver
  started is started again. `docs/migration/v0.28.md#training-stdaitrain-new-in-v0280`.

### Changed

- The exit audit (`pg_embed_exit_audit_test.go`) skips `testdata/`, which no
  app links (the fake llama-server exits by design).
- `Eval.passedSuite` and `Eval.passedCandidate` have doc summaries, and the
  `sky-suites` exact count records the phase 1 Eval and Failure suites it had
  missed.
- The stdlib-collision baseline (`[E1012]`'s "new since" note and the E-5
  test) is now v0.27.8 (`rust/crates/hir/data/stdlib-exports-v0.27.8.tsv`).
- The `samename-stdlib-type` fixture imports `Std.Ai.Provider` itself: the
  collision it guards used to arrive only through Provider's internal
  `Request` alias, which this release removed.

## v0.27.20 - `Std.Email` sends custom headers, including the one-click unsubscribe pair (2026-10-27)

### ⚠ Breaking changes

- **`EmailMessage` has a new field, `headers : List Header`.** A message built with `Email.defaultMessage` and the `with*` builders needs no change. A message written as a full record literal does not compile until it gains `, headers = []`.
- **`Std.Email` now exports `header` and `withHeader`.** `header` is also exported by `Sky.Http.Server` and `Std.Html`, and `withHeader` by `Sky.Core.Http`, `Sky.Http.Server` and `Std.Csv`. A module that imports `Std.Email` and one of those with `exposing (..)` and uses the name bare now gets `[E1012]`. To migrate, qualify the name (`Email.header`, `Http.withHeader`), or narrow one of the `exposing` lists.

### Added

- **`Std.Email` sends custom headers** (#300). Gmail and Yahoo require bulk senders to send the RFC 2369 `List-Unsubscribe` header and the RFC 8058 `List-Unsubscribe-Post` header, and `EmailMessage` had no field for any header, so no Sky app could send them with any provider. A message now carries a list of `Header` values. `Header` is opaque, so a message can only hold a header that was valid when it was made:
  - `Email.listUnsubscribe { url, mailto, oneClick }` is total. It makes `List-Unsubscribe: <url>` or `<url>, <mailto:addr>` (`mailto:` is added when it is absent) and, when `oneClick` is `True`, also `List-Unsubscribe-Post: List-Unsubscribe=One-Click`, so the pair cannot be wrong. Each URL is trimmed, and a space, a control character (CR and LF included), `<`, `>`, `,`, `"` or a non-ASCII character in it is percent-encoded, so a URL can never add a header line.
  - `Email.header name value : Result Error Header` returns an `InvalidInput` error for a CR, LF or NUL in the value, a name that is not an RFC 5322 field name, a name Std.Email sets itself (From, To, Cc, Bcc, Subject, Reply-To, Sender, Date, Message-ID, Content-Type, Content-Transfer-Encoding, MIME-Version) and the two unsubscribe names, which go through `listUnsubscribe`.
  - `Email.withHeader` adds a header. A header with the same name (case-insensitive) replaces the earlier one, and a `listUnsubscribe` replaces an earlier one as a pair.
  - Resend and SendGrid send a `headers` object. SMTP writes the headers into the MIME header block. SES uses the raw MIME path whenever a message has headers, as it does for attachments, so SES and SMTP send the same bytes. A non-ASCII value is RFC 2047 encoded for every provider. `Email.send` checks every header again before it sends, and a message with no headers sends byte-identical request bodies to v0.27.19. (`sky-stdlib/Std/Email.sky`, `runtime-go/rt/email_kernel.go`, `email_mime.go`, `email_header_test.go`, `tests/conformance/tests/EmailConformanceTest.sky`.)

## v0.27.19 - a navigation no longer loses a concurrent update, a patch held for an open `<select>` is never lost, every stdlib body is type-checked, a bare constructor with two meanings is `[E1017]` (2026-10-26)

v0.27.18 was tagged but never published: its release gate found the pre-existing navigation bug below. Every change v0.27.18 held ships in v0.27.19.

### Migration

- **A bare `Error` after `import Sky.Config exposing (LogLevel(..))` is now a compile error, `[E1017]`.** `LogLevel` has a constructor named `Error`, which is also the name of the Prelude's `Error`. Write `Config.Error` for the log level, for example `Config.withLog Json Config.Error`. For the Prelude's `Error`, write `E.Error` after `import Sky.Core.Error as E`. A module that imports `LogLevel(..)` and uses only `Debug`, `Info` or `Warn` needs no change. The same applies to any constructor that an `exposing (T(..))` import binds over a different constructor from an `exposing (..)` import.

### Fixed

- **A Sky.Live page navigation could overwrite an update that committed while it routed.** A page fetch on an existing session (a sky-nav link, Back / Forward, `Nav.pushUrl`) read the session's model without the session lock, ran the route and `onNavigate` on that copy, and then stored it. An update committed in between, such as a `Cmd.perform` result, a `Time.every` tick or a published message, was lost for good: the model, the page and every later diff kept the old value. An arm returning `Cmd.batch [ Cmd.perform … Saved, Nav.pushUrl "/about" ]` lost its `Saved` about one time in four. The bug is older than this release (v0.27.17 shows it at the same rate). The route and `onNavigate` now run under the session lock, on the model the session holds at that moment. (`runtime-go/rt/live.go` `handleInitial`, `live_nav_lost_update_test.go`.)

- **A Sky.Live session-lost reload no longer aborts a navigation already in flight.** The Sky Console's "Sign out" link ends the console cookie, and the open console stream then ends with `auth-required` at once. The client reloaded while the browser was still following the sign-out's redirect to the login form, so the navigation was cut off and the page loaded twice. A page that has started to leave (`beforeunload`) now waits up to 5 s before such a reload, and reloads only if it is still there. (`runtime-go/rt/live_client_asset.go`, `live_js_lost_session_leaving_test.go`.)

- **Sky.Spa, Sky.Live and the webview lost a patch held for an open `<select>`.** On a phone, a filter `<select>` keeps focus after the native picker closes. When a pick changed a sibling's tag, the diff patched the common parent, which contains the select. The open-select defence skipped that patch, but the client recorded the new tree as applied. The next diff ran against a tree the DOM never got, found no change, and the region stayed wrong until a reload. Sky.Spa now holds back only the patches that touch an open select, applies the rest, and records the tree the DOM really holds. The render after the select closes sends what was held. A select is not defended against its own pick. A held render logs one `[sky.spa] patches deferred` warning. A patch target missing from the DOM is no longer skipped: the nearest present ancestor is rebuilt. Sky.Live and the webview now hold skipped patches and SSE full bodies in order and apply them when the select closes. The webview asks for the current render again when a patch target is missing. (`runtime-go/rt/spa_select_defer.go`, `spa_select_wasm.go`, `select_hold_client.go`, `spa_select_defer_test.go`, `live_js_select_hold_test.go`, `webview_select_hold_test.go`, and a `/fsel` page in the spa-vdom-identity e2e.)

- **A bare constructor with two meanings is `[E1017]` CONSTRUCTOR CLASH.** An import used to win silently. After `import Sky.Config exposing (LogLevel(..))`, a bare `Error kind info`, written for the Prelude's `Error`, built a `LogLevel`, and the user got `type mismatch: LogLevel vs ErrorKind -> _` with no word about the import. In a pattern, the wrong constructor picks the wrong branch. The error is reported at the use, in an expression or a pattern. It names both modules and the qualified forms. An import whose clashing constructor is never written bare stays legal, a qualified reference is unchanged, and a constructor your own module defines still wins. Two imports of the same kind that bind one name stay `[E1012]`. (`rust/crates/hir/src/resolve.rs`, `ctor_shadow` and `flag_prelude_named_ctors`, `hir/tests/ctor_clash.rs`, reject corpus `constructor_clash_expression.sky`, `constructor_clash_pattern.sky`, `docs/errors/E1017-constructor-clash.md`.)

### Changed (repository)

- **Every stdlib module body is type-checked, and a gate keeps it so.** A build trusts the stdlib's signatures and never checks its bodies. A stdlib record literal that lacked a newly added field built clean, passed every gate, and emitted a codec that dropped the field. `ty::stdlib_bodies` runs the checker a user module gets over every `sky-stdlib` module. It runs per commit in `cargo test -p ty --test stdlib_bodies` and in the new T1 harness gate `xtask stdlib-bodies`, whose falsifier drops a required field from a record literal in `Std.Ai.Agent`. Today's stdlib has no type errors in its bodies. Checking at build time instead would add about 65 ms to a warm `sky check` of about 0.5 s for a fact that is fixed per compiler version. (`rust/crates/ty/src/stdlib_bodies.rs`, `rust/crates/xtask/src/stdlib_bodies_gate.rs`.)

- **A falsifier proof judged a gate by a weaker rule than the suite.** `--verify-falsifiers` took a baseline as green when the body passed and reported any assertions. A suite run also requires the EXACT assertion count. So `shared-world`, which the suite reported as `FAIL 157/155`, got a PROVEN record on a red tree. The baseline and the mutated run are now judged by the suite's own verdict (`classify`): a wrong count is red on both sides. Every gate's proof inputs include the falsifier runner, so every proof must be taken again for this release. (`rust/crates/xtask/src/harness/falsify.rs`, `baseline_green` and `mutated_went_red`, with tests. `SHARED_WORLD_EXPECTED` is now 157 for the two new reject-corpus files.)

- **The Playwright apt fallback now really changes the mirror.** The runner's apt sources point at `mirror+file:/etc/apt/apt-mirrors.txt`, and the slow azure mirror is listed only in that file. `scripts/ci/playwright-deps.sh` rewrote the other two source files, which held no archive URL. All three attempts downloaded from azure while the log named another mirror, and gate-web-1 ran out of time (release run 40338067557). The mirrorlist is now rewritten too, and an attempt fails loudly when no source names the new mirror. (`scripts/lib/apt-mirror.sh`, `rust/crates/xtask/tests/apt_mirror_fallback.rs`.)

## v0.27.17 — a Sky.Live app under a base path serves its health endpoints, the strict-CSP e2e waits for the backend (2026-10-26)

### Fixed

- **A Sky.Live app with `SKY_LIVE_BASE_PATH` set had no `/_sky/healthz` or `/_sky/readyz`.** A standalone app behind a proxy that strips the prefix answered `/_sky/readyz` with 404, so a readiness probe never passed. It also registered no session-store probe, so readiness could not report a store that was down. The guard was written for the fork-and-exec sub-app, which was deleted with `subapp.go`. An in-process sub-app (the inline console) is built elsewhere and never reaches this code. The app now mounts `/_sky/healthz`, `/_sky/readyz`, `/_sky/metrics` and `/_sky/buildinfo` and wires its session store into readiness, with or without a base path. Behind a proxy that strips `/app`, a probe reaches them at `/app/_sky/readyz`. (`runtime-go/rt/live_serve.go`, `buildLiveServerFor`; `TestLiveServe_BasePathAppServesHealthAndReadiness`. `TestReadyzReflectsStoreHealth` no longer leaves a failing readiness probe behind for later tests.)

### Changed (repository)

- **The strict-CSP e2e waits for the backend, not for the page.** The v0.27.16 release run failed once with `[todos/caddy-static] zero console errors: ... 502 (Bad Gateway)`. In the caddy-static topology, Caddy serves the page from the dist. The harness waited only for the page path, so it loaded the page before the backend listened. The client's first `/api/todos` call then reached no backend, and Caddy answered 502. Before any page loads, the harness now waits for the backend's `/_sky/readyz` to answer 200 `ready` through the topology under test, in every topology. The RPC checks need a 2xx answer, because a 502 used to pass "loads the list over RPC". A console error now names the URL that failed. Three cases start the backend 3 s after the proxy (`--start-delay`): todos and notes behind caddy-static, and counter behind caddy-all. The old harness fails them every time. (`scripts/csp-e2e-verify.mjs`, `waitReady`; `scripts/csp-e2e.sh`.)

## v0.27.16 — breakpoints hide and re-lay out their wrapper, a generic record alias builds inside `Just`, `TaggedNode` keeps its tag (2026-10-25)

### Fixed

- **`Ui.breakpoint` and `Ui.mediaQuery` could not change a property the wrapper sets inline.** `Ui.breakpoint Ui.mdAndUp [ Ui.style "display" "none" ] child` never hid the child, on Sky.Live and on a `web:app` client, in Chromium and WebKit. The breakpoint wrapper carries the inline `style="display: flex; flex-direction: column;"` that every Std.Ui element has, and an inline declaration beats a selector rule, so the scoped `@media … { [sky-id="…"] { display: none; } }` rule was emitted and never applied. Every declaration in that rule is now `!important`, which is what the `:hover` / `:focus` rules of `Ui.onPseudo` already did. A value that already ends in `!important` (a workaround some apps used) is not doubled. The rule still styles the wrapper, not the child: the docs example that put `flex-direction: column` on the wrapper to stack a row's children was wrong and is replaced (`docs/skyui/overview.md`, "What renders on the wire"). Sky.Live, the Sky.Spa server and the Sky.Spa client share this pass, so all three change together. (`runtime-go/rt/live_core.go`, `mediaQuerySpec` and `markImportant`; `TestInjectMediaQueryStyles_OverridesInlineBase`.)

- **A polymorphic function that builds a parametric record alias failed `go build` inside `Just`, `Ok` or `Err`.** With `type alias Action msg = { label : String, onPress : msg }` and `action : String -> msg -> Action msg`, `Lib.pick (Just (Lib.action "Edit" Noop))` passed `sky check` and failed with `cannot use Lib_action(...) (value of struct type Lib_Action_R[any]) as Lib_Action_R[Main_Msg] value in argument to rt.Just[Lib_Action_R[Main_Msg]]`. A top-level function's type variables are `any` in its Go signature, so the call returns `Lib_Action_R[any]`, while `Just` takes its type from the checked type. Every other slot (a list element, a tuple, a record field, a function argument, a user type's constructor) narrows a value to the slot's type, but `Just`, `Ok` and `Err` lower their argument without a slot and narrowed only a bare `any`. They now also narrow a value whose Go type is the payload's own generic type with `any` in place of a type argument. (`rust/crates/lower/src/lower.rs`, `ctor_emit` and `erased_instance_of`; `codegen_generic_record_alias_payload_flow.rs`, build and run, 16 shapes; corpus stratum `generic_alias_slot`, 32 cases.)

- **`Ui.TaggedNode` with a tag outside a fixed list rendered as a `<div>`, with no error.** `Ui.TaggedNode "details" Ui.NoDescription [] [ Ui.TaggedNode "summary" Ui.NoDescription [] [ Ui.text "More" ], … ]` rendered `<div><div>More</div>…</div>` on the server and after hydration. A plain tag name (a lowercase letter, then lowercase letters, digits or `-`, so a custom element is allowed) now renders as itself. Std.Ui still emits no raw HTML or script: a tag that runs, loads or embeds content (`script`, `style`, `iframe`, `object`, `embed`, `template`, `base`, `link`, `meta`, `noscript`, `frame`, `video`, `audio`, …), the foreign roots `svg` and `math`, a document-level or raw-text tag, a table or select internal and the void tags still render as a `<div>`. The tags the HTML parser closes a paragraph for (`details`, `summary`, `fieldset`, `ul`, `li`, …) render as a `<span>` inside a paragraph, and an `<li>` inside an `<li>` (or a `<dd>`/`<dt>` inside another) renders as a `<div>`, so the server markup and the client tree stay the same. (`sky-stdlib/Std/Ui.sky`, `renderableTag`, `dispatchTag`, `parserSafeTag`; `tests/Std/UiTaggedNodeTest.sky`, `tests/Std/UiParserSafeNestingTest.sky`.)

### Changed (repository)

- **Every tracked Sky file is now `sky fmt` clean, and a gate keeps it so.** `sky fmt --check` would have reformatted 275 tracked `.sky` files: test fixtures under `rust/crates` (the `sky`, `ty`, `xtask` and `sky-lsp` crates), `tools/probe-fixtures`, `test-files`, `corpus/repro` and one example (`examples/13-skyshop/src/Lib/Stripe.sky`). The 212 live ones are formatted; the formatter keeps every comment. The new `xtask sky-fmt-check` gate runs the same check over every file `git ls-files` lists and fails on a file that is not formatted or does not parse. It skips only the entries in `rust/crates/xtask/sky-fmt-exclusions.txt`, each with its reason (the retired `legacy-*` compilers, frozen history and recorded benchmark runs, formatter inputs, parser fuzz seeds, two deliberate parse-error fixtures and a generated FFI surface), and an entry without a reason or without a matching file fails it. It runs in `rust-ci`, in `scripts/gates-for-change.sh` for any `.sky` or `.skyi` change, and in the gate harness with a falsifying mutation. (`rust/crates/xtask/src/sky_fmt_check.rs`.)

## v0.27.15 — Brotli advisory sweep, the nix dev shell moves to nixos-26.05 (2026-10-25)

### Security

- **CVE-2026-111497 (GHSA-9v8h-qqgm-4m35, Brotli decoder out-of-bounds write) does not reach a Sky app.** The flaw is in the Brotli *decoder*, and only a program that decompresses a Brotli stream an attacker controls is exposed. The Sky runtime and the Go a Sky app compiles to link no Brotli library and never decode Brotli. `sky build` uses the `brotli` tool only to *compress* its own `main.<hash>.wasm` and `wasm_exec.js` into `.br` files, and a server such as Caddy with `precompressed br gzip` sends those files as they are. The browser decodes them, and that content is yours. No change to the compiler, the runtime or a built app is needed, and a deployed app does not need a rebuild. What does need the fix is the host: update the system Brotli library (`libbrotli1` on Debian and Ubuntu, `brew upgrade brotli` on macOS) and Node.js (22.23.4, 24.22.1 or 26.12.1 and later), because tools such as `curl` and Node's `fetch` decode Brotli responses.

### Changed

- **The nix dev shell moves off the end-of-life `nixos-25.11` to `nixos-26.05`, and its lock is refreshed.** `nixos-25.11` gets no further fixes, the Brotli one included. The dev shell now has rustc 1.95.0 (the stable line CI builds with) and Go 1.26.10. The published `sky` binaries are built by the release workflow, not by nix, so they are unchanged apart from the version. (`flake.nix`, `flake.lock`.)

## v0.27.14 — `let` annotations are checked, record field errors name the right side (2026-10-24)

### ⚠ Breaking changes

- **A type annotation on a `let` binding is now checked.** Before, the checker read it and threw it away, so `let n : Int` / `n = "not an int"` passed `sky check`. Code with a wrong `let` annotation is now refused with `[E2001]` at the definition. To migrate, correct the annotation to the type the definition has (`n : String`), or delete the annotation line. A polymorphic annotation must be as general as its body: `f : a -> a` with `f x = x + 1` is refused, write `f : Int -> Int`.

### Fixed

- **A `let` annotation was ignored.** It is now checked the way a top-level signature is: the definition must have the annotated type, an annotated `let` function has that type in the `let` body, and the annotation's type variables are rigid in the definition (a body that pins `a` to a concrete type, joins two variables or needs a bound the name does not spell is refused, with the top-level wording). An annotated polymorphic `let` function is usable at more than one type, under the value restriction as before. Aliases, records and imported aliases resolve as in a top-level signature. (`rust/crates/hir/src/resolve.rs` keeps the annotation on the `let` definition, `rust/crates/ty/src/infer.rs` checks it; `let_annotation_check.rs`.)

- **A record passed as a function argument got the missing and unknown fields reversed.** `show { a = "x" }`, where `show` takes `{ a : String, b : String }`, said `record has unknown field(s) not in the declared type: b`. Field `b` is missing, not unknown. The same record as an annotated value was already right. A function's parameter sits on the other side of the unifier from a declared value, and the record check did not allow for it. It does now, so an argument, a `|>` or `<|` pipe, an annotated value, a function result, a list element and an `if` or `case` branch all say `record is missing field(s): b` for a field the type has and the record lacks, and `record has unknown field(s) not in the declared type: c` for a field the record has and the type lacks. A record with both now names both in one message. Only the wording changes. The same programs are accepted and refused. (`rust/crates/ty/src/unify.rs`; `record_field_mismatch_wording.rs`.)

- **A fold whose accumulator is an anonymous record passed `sky check` and failed `go build`.** `List.foldl (\it acc -> { entries = it.label :: acc.entries, counts = … }) { entries = [], counts = counts } items`, where `items` is a list of named records, gave `acc.Entries undefined (type Main_Item_R has no field or method Entries)`. A closure passed to a list function has the param that takes each list element set to the list's own element type. The lowering picked that param as the first one whose type is an anonymous record, whatever its position. A named element is not anonymous, so the accumulator was picked instead and was given the element's record type. A local fold that takes the accumulator first (`\acc it -> …`) and a nested anonymous accumulator failed the same way. The element param is now found from the checked types: only a param whose type is the list's element type is changed. When the types do not tell, the old rule applies. Across the examples and apps, the runtime type-check count changes in one example only, which has one check fewer. (`rust/crates/lower/src/lower.rs`, `closure_elem_positions`; `codegen_anon_record_lambda_param_flow.rs`; corpus stratum `lambda_record_param`, 32 cases.)

## v0.27.13 — request host, binary responses, `List.repeat`, `Tuple` with no import (2026-10-23)

### ⚠ Breaking changes

- **`Server.Request` has a new field, `host : String`.** Code that builds a `Request` record by hand (a test helper, a mock) must now set `host`, for example `host = "localhost:8000"`. Code that only reads a request is not affected.
- **`List.repeat` is a new export named like `String.repeat`.** A module that imports `Sky.Core.List exposing (..)` together with `Sky.Core.String exposing (..)`, `Std.Css exposing (..)` or `Std.Ui.Grid exposing (..)`, and uses `repeat` bare, now gets `[E1012]`, which names both modules. Write it qualified (`List.repeat`, `String.repeat`), or narrow one `exposing` list.

### Added

- **`req.host`**: the name a request used, with the port (`a.localhost:8000`), from Go's `r.Host`. It is set on `Sky.Http.Server` routes, Sky.Live `App.api` routes, the console's request and the `App.withRequest` hook. `Dict.get "Host" req.headers` now works too (Go moves `Host` out of the header map, so it was always `Nothing`). An app that serves two domains from one backend can now tell them apart. (`runtime-go/rt/live.go`, `rt_server.go`; tests `request_host_bytes_test.go`, `request_host_bytes_flow.rs`.)
- **`Server.bytes contentType body`** answers a body byte for byte (an image, a PDF), and **`File.writeBytes path body`** writes exact bytes. `Bytes.fromBase64` then `Server.bytes "image/png"` serves a PNG. `File.readFileBytes` reads it back. (`sky-stdlib/Sky/Http/Server.sky`, `Sky/Core/File.sky`; `SyncFileConformanceTest`.)
- **`List.repeat : Int -> a -> List a`**, as in Elm. A count of 0 or less gives `[]`. (`ListConformanceTest`.)

### Fixed

- **`Tuple.first ( a, b )` with no import was `Undefined name: Tuple.first`.** Every `Tuple` function needed `import Sky.Core.Tuple as Tuple`, because only kernel modules resolved by qualifier alone, and `Tuple` is written in Sky. `Tuple` is now imported by default, as in Elm. An explicit import, or your own module or alias named `Tuple`, still wins. (`rust/crates/hir`; `tuple_default_import_flow.rs`.)
- **An unused name in a destructured lambda or function parameter broke `go build`.** `List.filter (\( q, a ) -> … a …)` type-checked, then failed with `declared and not used: v_10`. Case arms and `let` already discarded unused binders. Lambda and function parameters now do the same, for tuple, record, constructor and cons patterns. (`rust/crates/lower/src/lower.rs`; `codegen_unused_pattern_binder_flow.rs`.)
- **Sky.Spa: two record aliases with the same field names failed the split.** `TipForm = { text : String }` next to `PasteForm = { text : String }` gave "no codec for an anonymous record `{ text }`". The split now keeps every alias with a given set of field names, takes the alias the `Msg` constructor names, and never joins two aliases whose field types differ. (`rust/crates/project/src/spa_split.rs`; `spa_split_wires_two_aliases_with_the_same_field_names`.)
- **A Go dependency removed from `sky.toml` broke the build.** After a branch switch drops a `[go.dependencies]` entry, its generated files stay in `sky-ffi/`, and `go build` tried to fetch the package. The build now loads only the packages `sky.toml` declares, prints one warning that names the files it ignores, and removes stale copies from `sky-out/skyffi/`. (`rust/crates/project/src/build.rs`; `path_deps_flow.rs`.)
- **A `sky` stopped by another process printed nothing.** A memory watchdog's SIGTERM gave exit 143 and no output, and a Sky.Spa build said only "frontend failed to build". `sky` now prints `sky: stopped by SIGTERM from another process`, and a build step stopped by a signal names the signal and the settings that lower memory use (`SKY_GO_BUILD_JOBS`, `SKY_BUILD_SERIAL`). The exit status is unchanged. (`rust/crates/project/src/child_exit.rs`; `sigterm_notice_flow.rs`.)

### Repository tooling

- **`scripts/mem-guard.sh` stopped small `sky` commands under memory pressure.** With swap 80% full, the floor doubles to 2400 MB, and when other programs held the memory the guard stopped every `sky` started, a 74 MB `sky check --help` included. Under pressure it now stops only a process of `MEM_GUARD_MIN_VICTIM_MB` (default 1024) or more. The per-process limit is unchanged. (`scripts/test-mem-guard.sh`.)

## v0.27.12 — `toFloat`, strict `Pipeline.optional`, `foreign` as a name (2026-10-22)

### ⚠ Breaking changes

- **`Pipeline.optional` is strict on a present value.** See Migration below.
- **A line inside a definition that starts at column 1 with a lower-case name must be indented.** v0.27.11 let such a line continue the definition above it. It now begins a new declaration, as the layout rule says, and when the definition above needs the line this is one `[E0001]`: "This line starts at column 1, so it begins a new declaration. Indent it to continue the definition above." The shapes that changed are a line at column 1 that starts with a lower-case name and is: a body on the line after `=` (`answer =` and then `identity 1`), an operand after an operator at the end of the line above, a branch after `then`, `else`, `of` or `->`, a `let` binding or the expression after `in`, an item after an open `[`, `(` or `{`, a lambda body, or an annotation's type that starts with a type variable (`idf :` and then `a -> a`). Migration: indent the line (`sky fmt` always does). A line at column 1 that starts with anything else (a literal, an upper-case name such as `Task.run …` or `Just x`, a bracket, an operator, a `,`, or a keyword that cannot begin a declaration: `then`, `else`, `of`, `in`, `as`, `alias`, `exposing`) behaves as in v0.27.11. It continues the definition where the definition still needs more: after `=`, after an operator, after `then`, `else`, `of`, `->` or `in`, or inside an open bracket. After a complete expression it is an error, as before: `answer =`, `    1` and then `+ 2` at column 1 gives `expected a declaration`. The one new case is a keyword line that reads as a declaration named by the keyword (see Fixed), which was already an error. No example, stdlib module or test project in the repository had a changed shape.
- **`Decode.null`, `Decode.nullable` and `Decode.maybe` are new exports named like older ones.** A module that imports `Sky.Core.Json.Decode exposing (..)` together with `Sky.Core.Json.Encode exposing (..)` (`null`), `Std.Db.Decode exposing (..)` or `Std.Config exposing (..)` (`nullable`), or `Std.Codec exposing (..)` (`maybe`), and uses that name bare, now gets `[E1012]`, which names both modules. Write it qualified (`Encode.null`, `Decode.nullable`), or narrow one `exposing` list. `toFloat` in the Prelude breaks nothing: an explicit import (`Sky.Core.String exposing (..)`, `Std.Decimal exposing (..)`) still wins over the Prelude with no error. [#new-stdlib-names](docs/migration/v0.27.md#new-stdlib-names)

### Migration

`Json.Decode.Pipeline.optional` no longer hides a wrongly typed value. A field that is present and not `null`, and that the decoder rejects, is now an `Err` (for example `at .n: expected Int, got String`). Before, it silently became the default. Absent fields, `null` fields and a non-object input still give the default.

1. Run your tests and each JSON input once. A decode that now fails was reading a value of the wrong type.
2. If the payload is wrong, fix the decoder to match it (for example `Decode.string` where the field is a string).
3. If you want the old lenient behaviour for one field, say so in the decoder:

   ```elm
   -- before (v0.27.11): a wrongly typed "n" silently gave 0
   |> Pipeline.optional "n" Decode.int 0

   -- after: the same lenient behaviour, written out
   |> Pipeline.optional "n" (Decode.oneOf [ Decode.int, Decode.succeed 0 ]) 0
   ```

4. To keep `null` apart from an absent field, use the new `Decode.nullable`:

   ```elm
   |> Pipeline.optional "name" (Decode.nullable Decode.string) Nothing
   ```

A hand-written `Util.nullable` or `optionalField` that tests for `null` through `Decode.value` can now be replaced by `Decode.nullable` and `Pipeline.optional`.

### Added

- **`toFloat : Int -> Float`**, in `Sky.Core.Basics` and the Prelude, as in Elm. `toFloat 3 / 2.0 == 1.5`, with no import. Exact for every Int up to 2^53. Over a typed `Int` it compiles to a typed Go call (`rt.Basics_toFloatT`), with no runtime narrowing. (`sky-stdlib/Sky/Core/Basics.sky`, `runtime-go/rt/rt.go`, `rust/crates/lower`; tests `to_float_typed_emit.rs`, `basics_tofloat_test.go`, `MathConformanceTest`.)
- **`Decode.null`, `Decode.nullable` and `Decode.maybe`** in `Sky.Core.Json.Decode`, with Elm semantics. `null v` succeeds with `v` on JSON `null` only. `nullable d` gives `Nothing` on `null`, `Just` on a value `d` accepts and `Err` on a value `d` rejects. `maybe d` gives `Just` on success and `Nothing` on any failure. (`runtime-go/rt/stdlib_extra.go`; tests `json_optional_strict_test.go`, `JsonConformanceTest`.)
- **`sky init` writes a `.gitattributes`** that makes GitHub highlight `.sky` and `.skyi` files as Elm (GitHub Linguist has no Sky grammar yet, and Sky syntax is Elm). Every template variant writes it, and an existing `.gitattributes` is kept. (`rust/crates/sky/src/main.rs`; tests in `init_scaffold_flow.rs`; `docs/tooling/cli.md`.)

### Fixed

- **`Pipeline.optional` returned the default for a present value of the wrong type.** `JsonDecP_optional` dropped the inner decoder's `Err`, so `{"n": "7"}` decoded with `optional "n" Decode.int 0` as `Ok 0`. That hides an upstream schema change. It now follows the elm-json-decode-pipeline rule (see Migration). The inner decoder runs first, so a `Decode.nullable` decoder decides what `null` means. There is no `optionalAt` in Sky, and `required`, `requiredAt` and `custom` already returned the inner `Err`. (`runtime-go/rt/stdlib_extra.go`; test `TestPipelineOptionalPresentWrongTypeIsErr`.)
- **`foreign` can be used as a name.** The Rust lexer reserved `foreign` for a leftover top-level rule that the compiler parsed and then dropped. `docs/language/syntax.md` never listed it as reserved. `let foreign = "x"` failed with `expected a pattern` and a cascade of `expected RParen` errors. The keyword and its rule are removed. (`rust/crates/syntax`; test `foreign_is_an_ordinary_name`.)
- **A reserved word used as a name is one error that names the word.** Each of the 13 reserved words, misused as a name in any position (a value, a function argument, an operand, a list or tuple item, an `if` condition, a `case` subject, a parameter, a lambda parameter, a pattern, a `let` name, a top-level name or annotation, a type or type alias name, a record field, a record update, a field access, a type variable, a constructor argument type, an exposed value, an imported module or an import alias), now gives exactly one `[E0001]` ("`type` is a reserved word and cannot be used as a name …", with the list of reserved words). Two rules do this, not a check at each position. First, the file is cut into top-level units from its tokens alone: a unit starts at each line that begins at column 1 with a token that can begin a top-level declaration (a lower-case name, `type`, `import` or `module`; any other token there continues the line before), and a definition stays in one unit with its annotation. A column-1 line that starts with a keyword that cannot begin a declaration (`then`, `else`, `of`, `in`, `as`, `alias`, `exposing`) also begins a unit when it reads as a declaration named by that keyword: the keyword, zero or more lower-case names or `_` on the same line, then `=` or `:` (`else = 2`, `of x = 2`, `in : Int`). The grammar never puts `=` or `:` after these keywords, so such a line cannot continue anything, and after a broken declaration it keeps its own error (`g = case` and then `else = 2` gives two errors, naming `case` and `else`). The exception is `as name =`, which can end a `let` destructuring (`( a, b )` and then `as p = ( 1, 2 )`): it continues the unit before it when the two parse together past its `=` with no error. `alias R = Int` after a `type` line still continues. The parser never reads past the end of a unit, and it reports only the first syntax error of each unit. So there are no follow-on errors, and two broken declarations always give two errors, one in each. Second, a reserved word is eligible to be named only when the plain parse fails at the word or at the token directly after it (the construct the word starts could not even begin: `g = case`, `if of then …`), or when the token directly after the word starts a later line at a column less than or equal to the indentation (first-token column) of the word's own line. That token belongs to an enclosing block (a new arm, binding or declaration), so the word's construct could not begin: a bare `if`, `case` or `let` as a `case` arm body before the next arm, or as a `let` binding's value before the next binding. A validly started construct stays ineligible: in `if y` the next token is on the same line, and after `let` the binding is indented further. When the parse accepted the word and read more of its construct before it failed, the word is in its valid place and is never named, although renaming it would turn the unit into a function call that parses: `if y` with no `then` keeps `expected ThenKw`, `case y` with no `of` keeps `expected OfKw`, and a `let` cut off after its first binding keeps the parser's message, as in v0.27.11. An eligible word is named only when a trial proves it: the parser reads the word (and its later uses in the unit) as a fresh name and parses the unit again, and the word is named if the whole unit then parses with no error, or if the first error moves past it onto another reserved word that qualifies by the same rule (two or more misused words in one declaration: `f type =` with `of` as the body names `type`). A chain may start at any eligible word, before or after the place where the plain parse first fails, and each later word must be eligible on the parse with the earlier words renamed: `1 -> if` and then `2 -> then` as two `case` arms, `z = if` and then `w = then` as two `let` bindings, `1 -> if`, `2 -> 5` and `3 -> else`, `1 -> case` and then `_ -> of`, and `[ if` and then `, then` as list items each name the first word. A word whose only eligibility is a reserved word directly after it starts no chain (`if then 1 else 2` keeps `expected an expression`), and a keyword in its valid place is never eligible, so a chain never passes through it (`1 -> if y then a else b` and then `2 -> then` names only `then`). The earliest such word is named. So `if if then "a" else "b"` names the second `if`, `if of then …` names only `of`, and `let in = "x" in g in` names `in`. When no word qualifies, the parser's own message stays, so a valid keyword is never named as misused: `module Main exposing main` still says `expected LParen`, `if x 1 else 2` says `expected ThenKw`, and a branch left out (`if True then else "b"`) and a misused word followed by a mistake no rename fixes (`f type =` with `1 +` as the body) keep the parser's message. Known limit: several reserved words that lean on each other in one expression, where a misused word sits directly before the same keyword or another keyword in its valid place (`if if then else else 1`, `if then then else else 1`), can still give one plain `expected an expression` with no word named. It is still one error, and it never names a valid keyword. The tree that the LSP and `sky fmt` read is unchanged for valid code. `port` and `foreign` are ordinary names. `docs/language/syntax.md` lists the reserved words, and a parse test keeps the list in step with the lexer. (`rust/crates/syntax/src/parser.rs` `lexical_units`, `grammar.rs` `UNIT_START` and `NAME_ONLY_KEYWORDS`, `lib.rs` `explain_errors`, `misused_word` and `before_enclosing_item`; tests `reserved_word_in_every_name_position_is_one_named_error` (13 words in 69 positions), `a_second_broken_declaration_keeps_its_own_error` (13 words, 69 positions, 5 kinds of second error), `a_valid_keyword_is_never_named_as_misused`, `misused_keyword_next_to_a_valid_one_names_the_misused_one`, `errors_in_two_declarations_give_one_each`, `keywords_in_their_valid_places_still_parse`, `keywords_that_cannot_begin_a_declaration_continue_at_column_one`, `a_body_at_column_one_parses_unless_it_starts_with_a_lower_case_name`, `two_misused_words_in_one_declaration_name_the_first`, `a_chain_may_start_before_the_plain_first_error`, `two_and_three_misused_words_name_the_first` (20 bodies: case arms, let bindings, list and tuple items, adjacent and non-adjacent), `a_chain_never_passes_through_a_keyword_in_its_valid_place`, `the_keyword_name_repros_give_one_named_error_per_declaration`, `a_keyword_as_a_declaration_name_begins_its_own_unit` (7 keywords, 4 declaration shapes, 8 kinds of declaration before), `a_keyword_in_an_incomplete_construct_is_not_named`, `a_keyword_cut_off_after_its_first_part_is_not_named` (16 cut-off points of `if`, `case` and `let`, at the end of the file and before another declaration), `a_bare_keyword_before_an_enclosing_block_item_is_named` (`if`, `case` and `let` as an arm body or a `let` value, before the next arm or binding and at the last arm).)
- **A `let` with no binding is a syntax error.** `let in x` was accepted as an empty block. So a keyword used as the first binding's name (`let` and then `in y = …` on the next line) read as the end of the block, and the error landed far from the word. It is now `[E0001] expected a let binding`, and the misused word is named. Elm also refuses an empty `let`. No source in the repository has one. (`rust/crates/syntax/src/grammar.rs` `let_expr`; test `a_let_with_no_binding_is_an_error`.)
- **A `case` with no branch is a syntax error.** `case x of` with nothing after it type-checked and built, and the program stopped at run time with `CompilerBug … codegen reached an arm the exhaustiveness checker said was impossible`. It is now `[E0001] expected a case branch`. The Sky.Spa split wrote such a `case` (`spaEncodeFollow_`) for a follow-up codec that covers no constructor; it now writes a `_` branch there. (`rust/crates/syntax/src/grammar.rs`, `rust/crates/project/src/spa_split.rs`; tests `a_case_with_no_branch_is_an_error`, `the_follow_up_codec_parses_for_every_fallback_shape`.)

## v0.27.11 — A stopping server no longer strands its pages on the browser's error page (2026-10-17)

### Fixed

- **A server that is going away no longer tells its pages their session was lost, and a "session lost" reload waits until the server answers.** When a Sky.Live or Sky.Spa server stopped on SIGTERM, it released its sessions (and, for a Sky.Spa backend's `Server.listen`, its Sky Console sub-app) while the console's stream was still open: every session was ended, the stream answered `session-lost`, and the page reloaded at once into the stopped server and stayed on the browser's error page, where no script runs, until the user reloaded by hand. The release gate's console-live e2e failed this way now and then; it was reproduced on Linux (1 restart in 10 after a 45 s hold). A stream whose app releases its sessions now ends plainly, as `Live.stop` already did, and a real eviction still sends `session-lost`. After `session-lost` the client reloads only once its session ping is answered by anything but a network error or a 502, 503 or 504; it asks once a second, for up to 120 tries. (`runtime-go/rt/live.go`, `live_serve.go`, `live_client_asset.go`; tests `TestSSE_AppReleaseEndsTheStreamPlainly_EvictionStillSaysSo`, `TestLiveJS_LostSessionReloadsOnlyWhenTheServerAnswers`.)

## v0.27.10 — Same-named record aliases, Sky.Spa split fixes and Std.Image edits (2026-10-16)

### ⚠ Breaking changes

- **`Std.Image.trim` is a new export named like `Sky.Core.String.trim`.** A module that imports both `Std.Image exposing (..)` and `Sky.Core.String exposing (..)` and calls `trim` bare now gets `[E1012]`, which names both modules. Write `String.trim` (or `Image.trim`), or narrow one `exposing` list. [#new-stdlib-names](docs/migration/v0.27.md#new-stdlib-names)

### Added

- **`Std.Image.trim`, `crop`, `toAlpha` and `whiteToAlpha`**, so image clean-up needs no outside tools. `trim : Format -> Int -> Int -> String -> Task Error String` (`trim format threshold padding bytes`) cuts the edge rows and columns that are only margin (fully transparent, or at least `threshold` on red, green and blue) and keeps `padding` pixels around what is left; an image that is all margin is `Err InvalidInput`. `crop : Format -> Int -> Int -> Int -> Int -> String -> Task Error String` (`crop format x y width height bytes`) cuts out an area, clamped to the image; an empty area or a negative size is `Err InvalidInput`. `toAlpha : Rgb -> String -> Task Error String` makes one background colour transparent ("colour to alpha": each pixel keeps its own colour and gets the coverage that, laid back over the background, gives the original, so anti-aliased edges stay smooth), and `whiteToAlpha` is `toAlpha` with white. Both return PNG. `type alias Rgb = { red : Int, green : Int, blue : Int }` is exposed from `Std.Image`. For a logo on a white square: `trim`, then `whiteToAlpha`, then `resizeToFit Png`. Bytes that are not an image are an `Err`, never a panic. Backend only, like the rest of `Std.Image`. (`runtime-go/rt/image_edit_kernels.go`; tests `image_edit_kernels_test.go`, `ImageEditConformanceTest`.)

### Fixed

- **An Android build on a machine with no Android user directory.** The APK build made the debug keystore with `keytool` in `~/.android` without creating it, so a fresh machine (a CI runner) failed with `FileNotFoundException`. The build now uses the directory the SDK tools use (`ANDROID_USER_HOME`, else `ANDROID_SDK_HOME/.android`, else `~/.android`) and creates it first. (`rust/crates/sky/src/main.rs`, `shell_inputs.rs`; test `the_debug_keystore_directory_is_created_where_the_sdk_looks`.)
- **A `Sub.every` tick never reaches `update` after the `update` that removed its subscription.** In Sky.Live a tick that had woken up waited for the session lock while that `update` ran, then dispatched anyway; in the Sky.Tui, Sky.Cli and desktop loops a tick queued behind it was applied after it. The model then moved one step after the app stopped the timer. Both now check the timer when the tick is applied. (`runtime-go/rt/live.go`, `tea_loop.go`; tests `TestTimeEveryTickAfterStopDoesNotDispatch`, `TestTeaLoop_TickQueuedBehindStopIsDropped`.)

- **Two modules that each declare a record alias with the same name now each build their own record.** With `type alias Reply = { relevant : Bool, answer : String }` in one module and `type alias Reply = { text : String, notes : List String, flag : Bool }` in another, both modules type-checked and `sky check` passed, but every use of `Reply` as a constructor in one module built the other module's record: `Decode.map2 Reply …` received a 3-argument function, and the program panicked at run time with `CoerceFailure … rt.Coerce: expected main.A_Reply_R, got func(interface {}) interface {}` (under `sky build` and `sky test`). The lowering found a record-alias constructor by its bare name in a table where the last module won. It now takes the constructor from the module that declares it, for every use: applied, partly applied, passed as a value (`Decode.mapN`, `List.map`), in a top-level value and through `import M exposing (Reply)`. (`rust/crates/lower`; test `codegen_record_alias_ctor_collision_flow`; corpus stratum `alias_ctor_collision`.)
- **Sky.Spa: a server branch whose command the split cannot read no longer breaks the frontend build of a large `Msg`.** Such a branch makes every `Msg` constructor a possible follow-up, and the client decoder for follow-ups nested one level per constructor. With a few hundred constructors it passed the parser's nesting limit, and the frontend failed with hundreds of parse errors in generated `spaDecodeFollow_`. The decoder is now one flat `case`. Every `.sky` file the split writes is also parsed before it is written: a generator defect now stops the split with one message that names the file, not with parse errors in code you never wrote.
- **Sky.Spa: the split reads more server commands exactly.** A `let`-bound command list chosen by an `if` or a `case` (`ownerAlert = if owner then [ Cmd.perform … Sent ] else []`), `Cmd.batch (xs ++ ys)` over such lists, and a `let`-bound local function that returns `( model, cmd )` or a command (`refuse msg = ( { model | … }, Cmd.none )`) are now read through. Before, the first made the split warn "the command of server branch(es) … could not be read" and give every `Msg` a follow-up codec, and a perform inside a local function was not seen at all.
- **Sky.Spa: a pure helper keeps the imports it uses in the client copy.** A module that imports `Std.Db as Db exposing (SqlValue(..))` and has a pure helper such as `scope session id = Store.and_ [ Store.eq "id" (SqlString id), … ]` lost the import in its client copy, and the frontend failed with `Undefined name: SqlString`. The split dropped a server-only module's import unless a name spelled in it was used, so a constructor brought in by `T(..)` (or any name brought in by `exposing (..)`) did not count. The entry module and the generated `Shared` dropped such imports without checking at all. Every client file now keeps a server-only import while it uses a name the import binds, read from the module's exports, and drops it otherwise. A multi-line import is kept or dropped whole. Server code still never reaches the client.

## v0.27.9 — Builds are faster on every target and use less memory (2026-10-15)

### Build speed

A build now reuses what an earlier build compiled, in any directory, and the compiler and the Go toolchain do much less work on a large app. Measured on the `xtask bench-gen` app (Model fields = update arms = N, 8 modules) built with `sky build --target web:app`, v0.27.8 (`03d61922f`) against v0.27.9 (`9a665f22e`, the final commit), on a developer workstation (arm64), go1.26.1, median of 3 (`first` is the first of the 3) (`docs/perf/runs/build-speed-head-20261015/`; the v0.27.8 column is the run in `docs/perf/runs/build-speed-final-20261015/`, on the same machine the same day). On a medium production web:app whose `--target web:app` build had taken 25 to 38 min in field timings before this work (an 8-CPU VM, a Mac and a GitHub runner), a build on the same Mac took 21.8 s with peak memory 1.25 GB (a rebuild of unchanged source, `go build` and brotli cache hits; `docs/perf/runs/medium-webapp-20261015/`). The `bench-gen` app:

| N = 200 | v0.27.8 wall | v0.27.9 wall | v0.27.8 peak RSS | v0.27.9 peak RSS |
|---|---|---|---|---|
| first build | 139.4 s | 13.1 s | 2,781 MB | 621 MB |
| warm rebuild, same directory | 64.9 s | 1.6 s | 773 MB | 170 MB |
| a copy in a new directory | 129.7 s | 3.6 s | 2,976 MB | 594 MB |
| one view module edited | 123.5 s | 12.9 s | 2,989 MB | 614 MB |
| empty Go cache | 153.5 s | 31.8 s | 3,015 MB | 805 MB |

At N = 100 the first build went from 69.6 s to 4.5 s and a copy in a new directory from 50.6 s to 3.1 s. On a larger web:app shape (200 Model fields and 600 Msg arms, 400 of them server calls and 200 of those sending the whole Model, generated from `examples/62-app-notes`), the first build went from 1,575.7 s and 4,775 MB to 29.7 s and 1,100 MB (one run each). A Sky.Live (`--target web`) build of the N = 200 app in a new directory went from 7.0 s to 1.7 s, and `examples/13-skyshop` from 26.7 s to 4.7 s. A build with an empty Go cache compiles the Go runtime and standard library either way, so a Sky.Live or skyshop cold build barely changes. Peak RSS is the largest single process. Most of a v0.27.9 edit-rebuild is the brotli of the new wasm (9.8 s of the 12.9 s at N = 200, beside the backend leg). The wall time of a build with an empty Go cache varies with other load on the machine (20.6 to 36.3 s for the Sky.Live N = 200 app in one run), while its CPU time stays the same. Earlier runs are in `docs/perf/runs/build-speed-20261015/` (part-way through the work) and `docs/perf/runs/build-speed-final-20261015/` (`94c57af01`). The levers studied and not shipped (one Go package per module, a parallel front end, a linear unifier, one front-end load for `--target web:app`, `fast` brotli for edit rebuilds) are recorded with their measurements in `docs/perf/build-speed-decisions.md`.

- **Every `go build` passes `-trimpath`.** A Go package's cache key no longer includes its directory, so a new checkout, a CI workspace, each Sky.Spa leg and a desktop shell compile nothing that is already cached. All Go commands are made in one place (`rust/crates/project/src/go_cmd.rs`): the native build and its cgo retry, the wasm client, `sky doctor --warm-cache` (now with the project build's exact flags, so its objects are real cache hits) and the Sky Console hub. The wasm build now also gets Sky's GOFLAGS (`-mod=mod -buildvcs=false`). `--no-trimpath` (or `SKY_GO_TRIMPATH=0`) opts out; `sky run --profile` builds without it so `pprof -list` and Delve find the sources. (Tests `go_build_has_one_builder`; `go_build_cache_flow::a_copy_in_a_new_directory_compiles_nothing` counts zero compile actions under `go build -x`.)
- **`go build -p` is sized from the dependency compiles.** `main` compiles alone, so it no longer sets the parallelism. `-p` comes from the largest dependency compile (the generated `skyffi` package, estimated from its size, or a measured dependency peak) plus about 0.25 GB for each other compile. A 16 GB machine keeps Go's default; below 6 GB of room `-p` is at most 4. Each `go build` child is measured on its own, and the dependency peak is recorded in `sky-out/.sky-go-dep-peak-bytes`. New flag **`--go-jobs <n>`** (`SKY_GO_BUILD_JOBS` still works) sets `-p` by hand. (`rust/crates/project/src/go_jobs.rs`.)
- **A rebuild skips `go get` when every Go FFI module is pinned to an exact version.** The resulting `go.mod` / `go.sum` are stored under `sky-out/.sky-gomod/` and restored. On `examples/13-skyshop` with exact pins the second build ran 0 `go get` instead of 8 and produced the same binary. A floating spec (`latest`, a branch) still fetches every build. (`rust/crates/project/src/go_get_memo.rs`; test `go_build_cache_flow::an_exact_pin_is_fetched_once`.)
- **Large records type-check and lower with much less work.** A def's inferred types are read into one shared, hash-consed table instead of one owned copy per expression; the lowerer maps each distinct type to Go once; a field access or a record update on a closed record no longer unifies the whole record; binding a type variable no longer copies the record it binds to; and the type world is shared from the incremental store instead of copied per call (the Sky.Spa split's per-field encodability check and LSP hover were the main callers). A 1,200-field record codec type-checks in 0.41 s instead of 3.7 s and peaks at 144 MB instead of 3.7 GB. Types, diagnostics, LSP answers and the emitted Go are unchanged: every example's emitted Go was compared byte for byte. `SKY_TIMINGS=1` also prints work counters for type checking and lowering. (`docs/rust-rewrite/06-type-system.md`; tests `skydb/tests/typed_table_growth.rs`, `infer_readback_tests`, `world_is_the_same_with_and_without_fast_paths`.)
- **A top-level value (a CAF) is compiled once.** Its initialiser is now a named function `X__cafInit` that the accessor passes by name, so the Go inliner no longer copies the whole initialiser, with every closure in it, into each reader. A Sky.Spa backend reads its Model wire codec from every RPC codec, so the copies grew with the square of the Model size: at 200 Model fields the backend's `go build` of package `main` went from 98,873 compiled functions, 28.2 s and 4.7 GB to 13,123, 4.6 s and 1.1 GB. Laziness and once-only evaluation are unchanged; profiles and stack reports name the frame as the binding `X`. (`rust/crates/lower`; tests `codegen/tests/caf_accessor_shape.rs`, `sky/tests/caf_inline_scale_flow.rs`.)
- **A Sky.Spa wasm client compiles with much less memory.** `rt.Coerce`, `rt.coerceInner`, `rt.ResultCoerce` and `rt.MaybeCoerce` carried their reflect fallback in the generic body, so Go compiled it once per record type in the app's own package, and a client narrows each RPC response to its own record. The fallback is now compiled once, in `rt`. On a generated web:app with 400 Model fields and 400 RPCs the frontend `go build` went from 13.7 s and 4.3 GB to 3.7 s and 1.1 GB, and the whole `sky build --target web:app` from 101.5 s and 4.2 GB to 54.6 s and 1.1 GB. The emitted Go is unchanged; a failed narrowing panics with the same message and the same `CoerceFailure` class. (`runtime-go/rt/rt.go`; tests `rt/coerce_generic_shell_test.go`, `sky/tests/spa_frontend_generic_scale_flow.rs`.)
- **The Sky.Spa auto-split declares each wire record once per shape.** A server branch that sends the whole Model with Msg arguments embeds the Model as one field, and its codec writes the fields flat with the new `Codec.inline`. The JSON on the wire is byte for byte the same, and so is the SSR `sky-model` seed and the client's saved model: a wire record with the same fields as a project record (the Model) is declared in that record's order, so the one Go struct they share, and the key order `Codec.auto` writes, stay the Model's. On a generated app with 100 whole-model server arms the generated `Shared` module went from 47k to 6k lines and the backend leg from 85.7 s and 4.75 GB to 12.9 s and 2.2 GB. (Tests `spa_split_flow::whole_model_branches_share_one_model_wire_codec`, `generated_wire_grows_linearly_with_whole_model_branches`.) This changes the wire schema hash once: see Migration.
- **The `.br` files are written in-process, in parallel.** `sky build` of a client target compresses with the `brotli` crate instead of running the `brotli` tool: a large wasm is split into up to 8 parts (a function of its length only, so the bytes are the same on every machine) that compress at once. On a 52 MB Go wasm the `.br` takes 26 s instead of 81 s and is 0.3% larger; `brotli -d`, Node's zlib and Go's `andybalholm/brotli` all decode it. On the bench app at N = 200 a one-module edit-rebuild went from 33.8 s to 16.9 s (median of 3). The `brotli` tool is no longer needed and the "brotli not found" warning is gone. The `.gz` is still `gzip -9`, byte for byte. The `.gz` / `.br` of all assets are compressed at once, beside the backend leg when memory holds both.
- **New flag `--precompress=max|fast|off`** (or `SKY_PRECOMPRESS`; the flag wins). `max` is the default and what you deploy. `fast` is brotli 9 and `gzip -6`: on the same bench app an edit-rebuild took 7.5 s, with a `.br` 16% larger. `off` writes none. `--no-precompress` is a public alias of `off`. An unknown level fails the build. Every level first removes the `.br` / `.gz` it manages, so no stale variant from an earlier build is left behind. When `max` would not fit in the available memory (about 1.6 GB peak on a 52 MB wasm) the build warns and writes `fast`.
- **The Sky backend serves the precompressed files.** Every static mount (`Server.static`, the Sky.Live and sub-app static directories, the Sky.Spa `dist`, the desktop webview's `/static`) sends a `.br` or `.gz` as it is when the request accepts that encoding and the build's new `dist/sky-precompress.json` lists it with matching sizes and SHA-256. The manifest is not served: its path answers as a missing file does. Before, the backend ignored them and gzipped the raw file on every request. A `.br` / `.gz` you committed yourself is never served. Content-Type and Last-Modified come from the original file; each encoding has its own ETag; a Range request ranges over the variant, as nginx `gzip_static` does; every static response says `Vary: Accept-Encoding`. On the bench app a browser downloads the 2.2 MB `.br` instead of a 3.8 MB on-the-fly gzip of the 17.6 MB wasm. (`runtime-go/rt/static_precompressed.go`; tests `static_precompressed_test.go`.)
- **The wasm client links a constant build stamp**, so its bytes and its hashed name depend on its source only. A new commit or a new copy of the project no longer changes them: the precompress cache hits, the browser does not download it again, and the backend does not relink. The server's `/_sky/buildinfo` is unchanged.
- **A Sky.Spa SSR backend leg builds while the frontend leg builds** (when memory allows). The wasm name reaches the backend through its `skybuildinfo` package on the backend leg's stdin, so the backend's `main` no longer recompiles when only the frontend changes. The served page is unchanged. (`rust/crates/project/src/spa_wasm_handoff.rs`; `docs/skyspa/auto-split.md`.)
- **A Sky.Spa split runs the front end once per program.** `sky build` (and `sky check`) on a direct `Spa.app` entry no longer loads and type-checks the app a second time for the split: the split analyses the program the build's own front half already checked. At 200 Model fields and 200 `update` arms the split step falls from 0.62 s to 0.15 s and the whole build from 4.70 s to 4.20 s (median of 3). A split whose continuation stays on the server (its argument has no wire codec) no longer type-checks the program twice either; this applies to `sky spa-split`, `sky build`, `sky check` and `--target web:app`. A `--target web:app` build still checks the user's entry and then the derived client entry, as they are two programs. Diagnostics and the generated split sources are byte for byte the same. `--timings` (or `SKY_TIMINGS=1`) prints `note: front end: N source load(s), M type check(s)`. (`docs/perf/runs/build-speed-final-20261015/front-end-once.md`; tests `spa_split_checks_once::a_continuation_kept_on_the_server_does_not_check_the_program_twice`, `spa_split_flow::a_direct_spa_build_runs_the_front_end_once`.)
- **The desktop shell builds in a stable, locked directory** under Sky's cache instead of a new temporary directory each time, so it is no longer rebuilt and relinked on every build. Shells whose project is gone are removed, and beyond 8 the least recently used go.
- **The iOS and Android shells are built only when they change.** `mobile:ios`, `mobile:android` and the tablet targets no longer start each build with `rm -rf build`: the shell's files are written only when their bytes change, and swiftc (iOS) or aapt2, javac, d8, zipalign and apksigner (Android) run only when an input differs from the last complete build: the sources, `Info.plist` or the manifest, the resources and icon, native extension files, the bundle id, the signing key or entitlements, or the toolchain. Any changed input rebuilds from a clean `build/` directory, and the shell directory is locked during the build. On `examples/64-app-native` a rebuild runs no shell tool and saves about 1.5 s (iOS) and 2.2 s (Android). `sky package --release` still builds from a clean directory. (`rust/crates/sky/src/shell_inputs.rs`; tests `an_unchanged_ios_shell_runs_no_tool`, `an_unchanged_android_shell_runs_no_tool`; `docs/skyapp/native.md`, "Rebuilds".)
- **Over its cap (`SKY_GO_CACHE_MAX_GB`, default 10) the Go cache loses its least recently used entries**, down to 80% of the cap, instead of being wiped. (Test `an_over_cap_cache_keeps_its_newest_entries`.)
- **CI caches.** Cache `~/.sky/go-build`, `~/go/pkg/mod` and `~/.cache/sky/precompress`, keyed on the OS and a hash of `sky.toml` + `sky.lock`. `actions/setup-go` caches `~/.cache/go-build`, which Sky does not use. Never restore a cache that an untrusted job (a fork's pull request) can write into a release or deploy job. (`docs/tooling/cli.md`, "Caching builds in CI"; `templates/AGENTS.md`.)

### Migration

- **Sky.Spa: expect one "wire changed" reload on the first deploy of v0.27.9.** The split's wire schema hash (`[spa] wire` in the generated `sky.toml`, the `sky-wire` meta tag, the `X-Sky-Wire` header) is a hash of the generated `Shared` source, not of the payloads. That source changed with the per-shape wire records, so the hash changes once even though every request and response is the same bytes. A tab open across the deploy sends the old hash; the backend answers its next `/_rpc/` request with 409 `X-Sky-Status: reload`, the tab reloads, and it tells the user their last action was not sent (it is not replayed). Later deploys that do not change the wire keep the hash. With several replicas, roll them together as for any wire change.
- **An unknown path now answers 404, not 200. Point health checks at `/_sky/healthz`.** The app's `App.withNotFound` page (Sky.Live, the `Std.App` web targets, and the server-rendered first paint of a Sky.Spa `web:app` backend) was sent with HTTP 200, so a crawler indexed it as a page and a probe on a path the app does not declare (`/healthz`, `/health`) read the app as up. The same page is now sent with 404. A deploy script, load balancer or uptime check that probes such a path fails after the upgrade: probe `/_sky/healthz` (always 200 while the process serves) or `/_sky/readyz` (503 until the session store and database answer, and while draining), or declare the path (`App.api "GET /healthz" …`). Declared routes, static files, `/_sky/*` and API routes are unchanged.
- **Panic stack traces name files by module path.** Under `-trimpath` a built app's stack trace says `sky-app/main.go`, not the build machine's absolute path. Function names and line numbers are unchanged. Build with `--no-trimpath` (or `SKY_GO_TRIMPATH=0`) if a tool needs absolute paths.

### New

- **`Std.Codec.inline : (a -> r) -> ObjectCodec r r -> ObjectCodec a (r -> b) -> ObjectCodec a b`** adds an embedded record's fields to an object codec, flat. (`docs/stdlib.md`; `CodecConformanceTest`.)
- **`xtask bench-gen` and `scripts/bench-build.sh`.** The generator writes the build-speed benchmark app (a medium `Std.App` web app). The script measures wall time, CPU and peak memory of real builds (first, warm, new directory, one-module edit, empty Go cache), three runs each, and compares the medians to `docs/perf/build-budget.json`: a median above budget x 1.5 (and above a small slack) fails, and so does a platform with no budget entry. The `darwin-arm64` budget is seeded from `docs/perf/runs/build-speed-20261015/ci-shape.json`. CI runs it as the `build-perf` job: on every pull request and push to main, `rust-ci` measures the 50-field app against its budget keys (only when a build-speed input changed); the nightly measures the full set (the app at both sizes, `examples/13-skyshop`, every scenario) and uploads a proposed budget for its own platform.

### Fixed

- **Sky.Live lost an SSE frame queued before a session's first connection.** The session's fan-out relay started before the new connection was registered, so on a scheduling race the relay took a frame pushed before the first connection (an `init` command's result, a dispatch error banner) and delivered it to no connection. The connection now registers before the relay starts. The bug was also on v0.27.8. (`runtime-go/rt/live.go`, `TestHandleSSE_FrameQueuedBeforeFirstConnectionIsDelivered`: 10,000 first connections with a queued frame, red before the fix and green after.)
- **A PTY child that wrote and exited at once could lose its output on macOS.** The parent closed its copy of the PTY slave right after the spawn, so the child's exit was the slave's last close, which on macOS can discard output the reader has not taken yet. The runtime now holds the slave until the child has exited and its queued output is read, bounded by the exit grace, with per-cycle panic recovery and a close on every path. (`runtime-go/rt/process_spawn.go`, `TestProcessPty_OutputOfAChildThatExitsAtOnceIsKept`, `TestProcessPty_ReleaseClosesTheSlaveWhenADrainCyclePanics`.)
- **`Std.Watch` could report a file that was created and removed inside one window.** The batcher judged "inside the window" by when the backend delivered events; under load on macOS the window closed on the `Created` alone. Each `Created` path is now checked on disk when its batch closes, and one that is gone is left out with its later `Removed`. (`runtime-go/rt/watch.go`, `TestWatchCreatedThenRemovedAcrossTheWindowIsNotReported`.)
- **A very deep expression aborted the compiler and the language server with a stack overflow.** A 1,600-step `|>` pipeline, or a generated record codec with one step per field, overflowed the stack in lowering; in the LSP a 4,000-step pipeline in an open buffer aborted the server on its first diagnostics request. Every recursive expression and type walker (resolve, inference, unification, the occurs check, lowering, Go emission, the type table) now grows its stack on demand, so a 4,000-step pipeline and a 3,000-field record codec compile on the default stack. (`base::ensure_stack`; tests `sky-lsp/tests/deep_expression.rs`, `project/tests/deep_expression_emit.rs`, `sky/tests/deep_expression_flow.rs`.)
- **A record codec with a repeated JSON key decoded silently wrong.** Two `Codec.field` steps (or a `Codec.inline` record and the record around it) with the same key both read one value: `{"x":1}` decoded to `{ a = 1, b = 1 }`. `Codec.buildObject` now checks the keys once when the codec is built, and such a codec's `fromJson` returns an `Err` that names the key. Encoding is unchanged, no public type changed, and no codec in the repository repeats a key. (`CodecConformanceTest`, four repeated-key cases.)
- **`Accept-Encoding: *, gzip;q=0` got a gzip response.** The parser stopped at the first `gzip` or `*` entry. An entry that names the coding now wins over `*`, and a zero or unparsable q refuses. (`TestGzipStaticWildcardDoesNotOverrideAnExplicitRefusal`, `TestAcceptsCoding`.)
- **`sky spa-split` on a `Std.App` entry generated code that did not compile.** It split the raw entry instead of the `Spa.app` synthesised from the `App` value, so `sky spa-split --build` failed with [E1001] in generated code. It now splits what `sky build --target web:app` splits.
- **The Sky.Spa split called a bare enum on the wire a data-carrying union.** The refusal now names it as an enum and gives the `Codec.enum` binding.
- **A Sky.Spa split app whose `init` command reaches the server failed to build.** `update` arms that return `Cmd.perform <server task> ToMsg` were rewritten into an RPC, but `init` was copied into the wasm client verbatim, so the client failed with `Undefined name` and Sky reported a split defect. The client `init` now sends one RPC (`POST /_rpc/SpaInit_`); the backend runs `init`'s command and answers the follow-up Msgs, which the client dispatches through `update`. This covers a direct `Cmd.perform`, `Cmd.batch`, helpers, `let` bindings, qualified bindings of other modules and an `init` in a sibling module. (`spa_split::plan_init_rpc`; tests in `spa_split_flow.rs`.)
- **A Sky.Spa split backend lost the app's `[database]` settings.** The generated `backend/sky.toml` carried only `[live] store` / `storePath`, so a database-backed app built with `--target web:app` answered every read with "db.connect: no path given". The backend now carries the runtime tables the build bakes into the binary (`[database]`, `[log]`, `[analytics]`, `[jobs]`, `[env]`, `[security]`) verbatim. (`spa_split::emit_backend_runtime_sections`.)
- **A Sky.Spa split backend ignored the app's code configuration.** The `--target web:app` synthesis dropped `App.withConfig` and `App.withBase`, so the backend took its session store, TTL and CSRF switch only from `sky.toml` `[live]` or the environment, and its log, database and telemetry from `sky.toml`. Both builders are now carried into a `spaServerConfig_` boot task (`App.applyServerConfig`, new) that the backend runs before it listens, in the builder layer: operator env > code > default, as in the Sky.Live build. The boot line names `App.withConfig` as the store's source. (`Spa_applyServerSettings`; test `a_spa_backend_honours_the_store_the_app_names_with_with_config`.)
- **A Sky.Spa server branch that read a model field through a value derived from the model did not send that field.** `let m2 = { model | n = 0 } in if m2.flag …`, `let m2 = stamp model`, `(stamp model).flag` and a `case` on such a value read `flag` of the client model, but the request left it out. The backend rebuilt `flag` from `init ()` and could take another branch than Sky.Live, so a click ran no task, or the wrong one. The request now carries the field (or the whole model, where the read cannot be mapped to a field). A field written on a guard helper's allow path and kept on its reject path now rides the request too; before, the rejected branch answered `init ()`'s value for it. (`spa_partition::collect_reads`; fixture `spa-readset-noneleaf`.)
- **A Sky.Spa server branch's `Cmd.none` path reported a failure.** For an arm that runs one `Cmd.perform … Got` on one branch and returns `Cmd.none` on another (`if model.flag then ( model, Cmd.perform t Got ) else ( model, Cmd.none )`), the backend answered `Err "… carried no server task to run"` on the `Cmd.none` branch, and the client ran `Got (Err …)`: a failure the app never had. Sky.Live dispatches nothing there. The client now runs such an arm's conditions itself and sends no request on a `Cmd.none` branch. Where it cannot see the `Cmd.none` (a guard helper's reject path), the backend answers that no task ran (an empty result list), and the client dispatches nothing.
- **A Sky.Spa server arm froze the page unless its body was a direct tuple.** On `--target web:app`, an arm whose `( model, cmd )` tuple sat inside a `case`, an `if`, a `let` or a helper held later Msgs for its whole request (`Spa.rpcHold`), so the page froze while a slow call ran: a click showed no selection and no busy label until the server answered, and typed text applied late. Sky.Live shows them at once. Such an arm now runs async when every part the client runs reads no server data: the client runs the arm as written (a helper through a client copy), with each command that needs the server replaced by the request, and a `Cmd.none` branch sends no request. Helpers must be top-level functions called with all their arguments (directly or through `|>`), in the module that declares `update` or in a module the client already uses. An arm that reads or writes the signed session holds, and so does every arm that writes the model when `App.withGuard` reads the session (its trusted value is on the server). The build prints a note for every arm that holds: `` `Send` holds later Msgs while its request runs: <reason>. To run it async, as Sky.Live does: <change>. `` A client copy that does not compile makes its arm hold instead of failing the build.
- **A Sky.Spa `update` laid out with two-space indentation did not split.** The generated client `update` writes each arm's pattern at column 8. A client arm whose body sat at column 6 kept it there, left of its pattern, and a server arm's pattern carried the source's newline and indent, so the generated `update` did not parse. Client arms left of column 8 now move right as a block, and patterns are written trimmed.
- **A data race between the configuration refresh and running requests.** `SetSkyDefault`, `SetEnvPrefix` and `ApplyConfig` (which `Sky.Config.apply` runs from a live Task) rewrote the log level, the log format and the Sky.Live SSE buffer size while other goroutines logged and opened sessions. They are atomics now. (`TestEnvRefreshHooksAreRaceFreeAgainstReaders`, red under `-race` before.)
- **The desktop shell was rebuilt and relinked on every build** (a new temporary project each time). Fixed above.
- **Every build ran `go get` once per Go FFI module**, about 11 s on the first `examples/13-skyshop` build and seconds on each rebuild, and the binary could differ between builds. Fixed above for exact pins.
- **Over its size cap Sky wiped the whole Go cache**, so the next build of every project compiled everything again. Fixed above.
- **One large build pinned a project to `go build -p 1` for good.** `-p` was sized from the largest Go process ever measured for the project, kept at its maximum: after one `examples/13-skyshop` build every later build serialised hundreds of small dependency compiles. A second `go build` in one process could also record the first one's peak. Fixed above; each child is now measured on its own.
- **On Windows and FreeBSD Sky always built with `go build -p 1`**, because it could not read the available memory. It now reads it (`GlobalMemoryStatusEx`, `sysctl`).
- **The Sky Console hub build could rewrite `runtime-go/go.mod` / `go.sum`.** It runs with `-mod=readonly` again.
- **The precompress cache could be poisoned by two stores at once.** Each store now has its own temporary name, and a hit is checked by decompressing it.
- **`--precompress=off` and `sky run` kept `.br` / `.gz` from an earlier build**, and since a new Go toolchain's `wasm_exec.js` keeps GOROOT's old mtime when copied, the backend could serve the old glue. Every level now removes the variants it manages first, and the backend serves only what the manifest lists.
- **A resumed brotli download (Range with If-Range) got bytes of the raw file with no Content-Encoding.** A Range request that accepts the encoding now ranges over the variant. (`TestPrecompressedRangeAfterSidecar200`.)
- **The NotFound page was a soft 404.** An unknown path rendered the app's NotFound page with HTTP 200. It is now 404 with the same body, which still boots the client and starts a session, so the user can navigate away. Sky.Live sends the status from its page render (`live.go`); a `sky-nav` or Back/Forward fetch that gets the NotFound page patches it in as before (the client accepts a 404 that carries `X-Sky-View` and reloads for any other non-2xx). A Sky.Spa backend's server-rendered page takes its status from the route table (`Spa_ssrStatus`, the generated `ssrHandler`); a client-side navigation to an unknown route still renders NotFound in the browser with no request. A matched route is 200, also when its page constructor shows "not found" for an id it rejects. See Migration. (`TestLiveUnknownPathIs404WithTheNotFoundPage`, `TestSpaSSRStatus_404ExactlyWhenTheNotFoundPageRenders`, `TestNavJS_LiveClientAppliesNavigation` case 6b, `spa_split_flow::spa_unknown_deep_path_ssrs_the_not_found_page`.)
- **The Sky.Spa boot loader was never sent as brotli.** The backend serves `/spa-boot.<hash>.js` from memory, and it gzipped it on the fly even for a client that sends `Accept-Encoding: br` (every current browser). It now sends a brotli form built into the runtime: 15,763 bytes for the 59,003-byte script, with an exact Content-Length, an ETag of the brotli representation (a revalidation is a 304) and `Vary: Accept-Encoding`. A client that refuses brotli, and a Range request, get what they got before. (`runtime-go/rt/spa_boot_brotli.go`, rebuilt with `go test ./rt -run TestSpaBootBrotliIsCurrent -args -bless-spa-boot-brotli`; `TestSpaBackend_servesBootLoaderBrotli`, `TestSpaBootBrotliIsCurrent`.)
- **On macOS with a stripped PATH, machine memory was not detected.** The runtime ran `sysctl` by name, and `sysctl` is in `/usr/sbin`, so a process started by a systemd unit, a launchd job or a supervisor with an empty or short PATH printed "machine memory could not be detected; left on the Go defaults": no derived `GOMEMLIMIT`, and an `--embed` cluster sized as an unknown machine. The embedded-PostgreSQL liveness probe ran `ps` by name in the same way. Both now run the tool by its absolute path first (`/usr/sbin/sysctl`, `/sbin/sysctl`; `/bin/ps`, `/usr/bin/ps`) and look it up on PATH only after that. (`runtime-go/rt/system_tool.go`; `TestMacMemoryIsDetectedWithAnEmptyPath`, `TestPsIsFoundWithAnEmptyPath`.)

### Tests

- **Counted growth guards.** `sky/tests/build_growth_flow.rs` checks that generated Sky and emitted Go grow linearly from N to 2N (the mutation "one Model wire per whole-model arm" fails it). The harness gates `build-growth-linear` and `build-new-dir-compiles-nothing` carry falsifier proofs in `docs/coverage/falsifier-proofs.json`. `skydb/tests/typed_table_growth.rs` asserts that type read-back, interning, the Dict-key scan and Go type mapping grow linearly with record size.
- **The Sky.Spa differential split fuzzer (`xtask harness --only spa-diff-fuzz`) compares the leaf and the command each leg takes**, not only the model, and checks client-result roots. For a client-result arm the client runs itself, it checks that the client sends the request exactly on the leaf where the direct update performs. It fails when a Model field takes one value over every generated model. New fixture `tests/fixtures/spa-readset-noneleaf`; new falsifier `spa-diff-fuzz.condition-read-dropped`.
- **The differential split fuzzer builds the client leg of every async arm with the split's own emitter** and checks where it sends (exactly where the direct update's command is not `Cmd.none`) and, for an arm that makes its own model write in the client, that its model is the direct update's (the split applies no server write-set there). New fixture `tests/fixtures/spa-async-leaves` (`SPA_DIFF_FUZZ_EXPECTED` 46); new falsifiers `spa-diff-fuzz.async-arm-drops-write` and `spa-diff-fuzz.async-arm-sends-on-keep`. New tests in `spa_split_flow.rs` (`async_leaves_run_their_model_write_in_the_client`, `identity_arms_hold_and_a_guard_on_identity_holds_every_write`, `std_app_sibling_update_two_space_layout_runs_async_and_builds`) and a browser stage in `scripts/spa-rpc-order-e2e.sh` (`scripts/spa-async-arms-verify.mjs`): the app's model call is held open, and the page is read while the request is pending, in Chromium and WebKit, against Sky.Live.

## v0.27.8 — Every Sky Console control works, and a browser gate proves it (2026-10-07)

### Fixed

A field report said "many of the toggles/ranges aren't really working" in the Sky Console. A new browser gate, `scripts/console-controls-e2e.sh`, operates 103 controls and views (the embedded console in production shape, dev mode and the hub; Chromium and WebKit) and asserts what each one changes. On v0.27.7 it failed these control classes. Each is fixed at its root:

- **The range chips filtered the newest rows only, by a string compare.** The console read the newest 200 log lines (100 spans) and filtered them in the view, so on a busy app 24h, 7d and All showed the same rows and an older line could not be reached. The filter compared a UTC threshold string with log times stamped in the server's zone, so outside UTC it moved every range by the zone offset (west of UTC, 15m and 1h showed none of the app's own lines). A chip change did not read the tab again. The range is now a query parameter (`range=15m|1h|24h|7d|all`) that the server applies to its whole store, by instant, before its row limit, and a chip reads the tab at once. (`runtime-go/rt/console.go` `HandleConsoleLogs` / `HandleConsoleTraces`, `runtime-go/rt/console_query.go`; `sky-bundled/console/src/Main.sky` `scopeQuery`, `View.sky`; tests `TestConsoleLogs_RangeAppliesToTheWholeRingBeforeTheLimit`, `TestConsoleTraces_RangeSearchKeepsWholeTracesAndPages`.)
- **The range did nothing on Errors, Analytics, Overview and Metrics, where its chips still showed.** Errors now counts only the lines in the range, Analytics narrows its window to the range (never past 30 days, and the labels name it: "last 15 minutes"), and Overview and Metrics, which are process snapshots, show no chips. (`HandleConsoleErrors`, `runtime-go/rt/console_analytics.go` `consoleAnalyticsWindowFor`, `State.rangeApplies`; tests `TestConsoleErrors_RangeAndSearch`, `TestConsoleAnalyticsWindow_FollowsTheRange`.)
- **The searches and the session pivot only saw the newest rows.** The global search, the Logs and Traces search boxes and the session badge filtered the fetched rows in the view. They are now `q=` (repeatable, all terms must match) and `session=` parameters the server applies to its whole store: logs by message, route, request id, session, subapp and error; traces by span name or trace id, keeping every span of a matching trace; errors by message. The global search shows only on the tabs it filters. (`ConsoleTextMatch`; test `TestConsoleLogs_SearchSessionAndLevelSet`.)
- **A log row's trace badge opened a Traces tab without the trace** when 100 newer spans existed. The pivot is now a server-side trace search, found however old the trace is. `/traces` also honours `offset`, which it read and ignored, and sorts by start time. (`HandleConsoleTraces`.)
- **A late answer could overwrite the current one.** Each tab read now carries a generation number; an answer to a previous range, search or filter is dropped. (`Main.sky` `refetch`; test `TestConsoleUpdate_DropsAnAnswerToAnOlderRead`.)
- **The URL was written and never read.** `?range=` and `?q=` reached the address bar, but a console link or bookmark opened on the defaults, the tab was not in the URL, the sign-in form dropped the link, and returning to the defaults left a stale query in the address bar (the Sky.Live client removed an empty `data-sky-query` instead of applying it). The URL now carries `tab`, `range`, `q` and `service`; the console's init reads them; the token sign-in form returns to the console URL it was shown for (validated to stay under `/_sky/console`); and an empty `data-sky-query` strips the query. (`runtime-go/rt/console_app/register_v3.go` `initFromRequest`, `Main.initWith`; `runtime-go/rt/console_auth_v2.go` `consoleReturnTo` / `consoleLoginDest`; `runtime-go/rt/live_client_asset.go`; tests `TestConsoleInit_ReadsTheURLState`, `TestConsoleLogin_ReturnsToTheRequestedConsoleURL`, `TestConsoleLogin_PostRedirectsToTheFormsDestination`.)
- **A failed tab read flashed its error and hid it.** The overview read, which succeeds on every tick, cleared the error bar that a failing Logs, Traces, Errors, Metrics or Analytics read had just set. A read's answer now clears the bar only when that read set it. (`Main.sky` `failed` / `cleared`; test `TestConsoleUpdate_AGoodOverviewDoesNotHideAFailedTabRead`.)
- **The hub's focused service pane said the tabs would "auto-filter to the selected service once B6 ships".** They do; the hint now says so. (`sky-bundled/console/src/Overview.sky`.)
- **"Sign out" showed where there is no sign-in.** In dev mode and under `SKY_CONSOLE_AUTH=app` the link only reloaded the console. It now shows only in token mode, where it ends the console session. (`runtime-go/rt/console.go` `mountEmbeddedConsoleFor`.)
- **The hub console's level toggles ignored any selection of two or three levels**, and its range and searches ran on the newest 200 rows in the view. The hub reader now applies the level set, the range, the searches and the session in SQL before its limit, keeps whole traces on a trace search, and orders the error rollup and the metric labels stably (they reshuffled on every refresh). `Hub_readFiltered*` take the console's scope. (`runtime-go/rt/hub/bridge.go`, `runtime-go/rt/hub/store.go`, `runtime-go/rt/hub_bridge.go`; tests `TestHubConsoleLogs_LevelsRangeSearchAndSessionRunBeforeTheLimit`, `TestHubConsoleTraces_SearchKeepsTheWholeTraceAndRangeApplies`, `TestHubConsoleErrors_RangeAndSearch`.)
- **The console recorded itself.** Every read of an open console tab was a logged Msg dispatch, a set of spans and `sky_live_msg_*` series in the telemetry it shows: about one `msg_dispatch GotLogs` line a second per tab, which filled the Logs tab and pushed the app's own history out of the 10k-line ring within hours. The console sub-app now runs with quiet telemetry: no dispatch log, no Msg metric, and its spans (its loopback reads included) are not sampled. (`liveApp.quietTelemetry`, `runtime-go/rt/tracing.go` `quiet`; test `TestConsoleQuietTelemetry_RecordsNoSpans`.)
- **`sky console-serve` left its hub running after a SIGTERM.** The hub daemon was a child process, so a supervisor or a `kill` that signalled `sky` orphaned it with its port and its store. On Unix the hub now replaces the `sky` process. (`rust/crates/sky/src/main.rs` `cmd_console_serve`.)

### Tests

- **`scripts/console-controls-e2e.sh`** (release `gate-web` and the nightly): a fixture app (`rust/crates/sky/tests/fixtures/console-controls`) plus log lines, traces and analytics events seeded at 2 min, 30 min, 5 h, 3 d, 10 d and 40 d ago, behind 300 newer requests. For each control it asserts the rows on the page, the highlighted chip, the URL, the parameters of the console's read (through a recording proxy) and that the server's answer is what the page shows; and no console error, CSP violation or failed request. The app and the browser run in America/New_York; the embedded console is served over TLS with token sign-in and strict CSP. It also checks every summary figure the range drives (Analytics events, identified users and revenue grow by exactly the seeds each wider range adds), every search box with a partial match, no match (the empty state) and clearing, the Overview cards and System panel, the Metrics table, the span tree, the hub's charts and cards, and the error bar. Counts per browser, Chromium and WebKit alike: embedded 67, dev 5, hub 31; all pass on this release, three runs in a row. On v0.27.7: embedded 11/67, dev 4/5, hub 5/31.

### Development

- **A falsifier proof left a mutated compiler behind.** `harness --verify-falsifiers` reverts each mutation with its original mtime, and rebuilt afterwards only for a Rust-source mutation. config-matrix builds the release `sky` it measures, so a mutation of a Go runtime file (`config-matrix.invert-operator-env-provenance`) was compiled into `rust/target/release/sky`, the revert made that binary look fresh, and the next gate measured the mutated compiler: config-matrix's baseline came back red on a clean tree. A release or debug `sky` built during a mutated run is now rebuilt from the restored source, whatever the mutation's language. (`rust/crates/xtask/src/harness/falsify.rs` `post_revert_rebuilds`; test `a_debug_sky_built_under_the_mutation_is_rebuilt_after_the_revert`.)

## v0.27.7 — `==` compares the constructor; a program's own settings stay out of its children; the Nix dev shell writes no environment to disk (2026-10-06)

### Fixed

- **`==` returned True for two different constructors of the same custom type.** With `type T = A | B | C Int`, `A == B` was `True`, and so was `C 1 == D 1` for two constructors with equal fields. A type with a constructor that carries fields is lowered to one Go struct per constructor (`Main_T_A_V{}`, `Main_T_B_V{}`, `Main_T_C_V{V0: 1}`). The runtime's structural equality (`deepEq`, behind `==`, `/=`, `List.member`, `Test.equal`, `Test.notEqual` and `Sync.compareAndSwap`) compared two structs of different types field by field. That fallback is for two record structs with the same fields, and it never looked at which constructor each value was: two field-less structs were always equal. The value identity behind `Set`, `Cache` and the `Std.Ui.Lazy` fingerprint had the same fault: every nullary constructor keyed alike, so `Set.fromList [ A, B ]` held one element and a `Cache` read could return the value stored under another constructor. Two union values are now equal only when they have the same constructor (tag, and name where both carry one) and equal fields, at any depth: in a record, a list, a tuple, a `Dict`, a `Maybe` or `Result`, for a custom type from another module, and for a generic one at any instantiation. All three paths (equality, identity, ordering) now recognise a union value by its Go type through one recogniser, so a user record with fields named `tag` and `fields` is no longer mistaken for one by `compare` / `List.sort`. A `Nothing` now keys alike at every instantiation of `Maybe` in a `Set`. Enum-only types (`type U = X | Y`) were not affected. (`runtime-go/rt/union_value.go`, `runtime-go/rt/rt.go` `deepEq` / `unionTag` / `unionPayload`, `runtime-go/rt/identity_key.go` `writeUnionKey`; tests `TestUnionEqComparesTheConstructor`, `TestRecordWithTagFieldIsNotAUnion`, `TestUnionIdentityKeySeparatesConstructors`, `TestUnionMemberAndCompare`, `adt_equality_compares_the_constructor`, Sky.Test suite `tests/Lang/AdtEqualityTest.sky`, 26 cases.)
- **A Sky program leaked its own settings into the environment of every process it started.** The generated `init()` seeds `<PREFIX>_LIVE_PORT`, `<PREFIX>_LIVE_TTL` and every sky.toml-derived default with `os.Setenv`. A child Sky program (started with `Process.spawn`, `Process.run` or by any Go library) inherited them and read them as its OPERATOR's choice, the top of the precedence (operator env > builder > sky.toml). Its own `[live] port` and its own builder port both lost, and it tried to bind the parent's port. The same happened with every `Sky.Config.withX` value (`rt.ApplyConfig`), with the `--embed` cluster's DSN (`<PREFIX>_DB_PATH`, `DATABASE_URL`), and with the embedded Sky Console's parent URL, logout route, hub database path and per-boot internal token. That token authenticates `/_sky/console/api/*`, and every child process received it. A program's own values now live in an in-process table (`runtime-go/rt/procenv`). The process environment holds only what the operator set (the shell, `.env`, the container, or the program's own `System.setenv`), and that is still what children inherit, so an operator's `SKY_LIVE_PORT` still reaches a child. Inside the program nothing changes: the runtime's readers, `System.getenv` / `getenvOr` / `getenvInt` / `getenvBool` and `Secret.fromEnv` see the operator's value first, else the program's own. A Go FFI dependency that calls `os.Getenv` itself no longer sees a seeded or `withX` value; pass it from Sky (for example `System.getenvOr "DATABASE_URL" ""`). (`runtime-go/rt/procenv/procenv.go`, `runtime-go/rt/dotenv.go` `SetEnvDefault`, `runtime-go/rt/env_prefix.go` `skyGetenv` / `skyLookupEnv`, `runtime-go/rt/sky_config.go` `applyConfigValue`, `runtime-go/rt/pg_embed.go`, `runtime-go/rt/console_internal_token.go`, `runtime-go/rt/console.go`, `runtime-go/rt/live_serve.go`, `runtime-go/rt/rt_server.go`, `runtime-go/rt/hub/hub.go`, `runtime-go/rt/telemetry`; tests `TestSeededDefaultIsNotInheritedByChildren`, `TestOperatorEnvIsStillInheritedByChildren`, `TestAppliedConfigIsNotInheritedByChildren`, `TestSystemGetenvSeesTheProgramsOwnValues`, `TestConsoleInternalTokenIsNotInheritedByChildren`, `a_child_sky_program_keeps_its_own_port_and_inherits_the_operators`.)

### Security

- **The Nix dev shell no longer writes the environment to `$TMPDIR/env-vars`.** Entering it (`nix-shell -A shell` from `default.nix`) ran stdenv's `dumpVars`, which writes every exported variable as `declare -x NAME=value` to `$NIX_BUILD_TOP/env-vars`. That is the caller's TMPDIR, or `/tmp` on macOS when TMPDIR is under `/var/folders`, so a developer's secret environment variables were copied in plain text into a file in a shared temporary directory (seen as `/private/tmp/env-vars`). The dev shell now sets stdenv's `noDumpEnvVars`, which `nix develop` (the flake's `devShells.default`, the same derivation) also reads. `scripts/ci/nix-build-check.sh` now runs every `nix-build`, `nix-shell`, `nix build` and `nix develop` with a private TMPDIR (mode 700) that is removed on exit, so a future dump or temporary file never lands in a shared `/tmp`. If you entered the dev shell before this release, delete any `env-vars` file in your TMPDIR and in `/tmp`, and rotate the secrets it held. (`default.nix` `devShell`, `scripts/ci/nix-build-check.sh`; test `scripts/ci/nix-dev-shell-env-check.sh`, which enters both dev shells under a clean environment with one dummy variable and a scratch TMPDIR and fails if the environment reaches a file; `--with-build-check` also runs `nix-build-check.sh` and fails if it leaves anything in TMPDIR. `nix-build-check.sh` runs it, so the nightly `nix` job and the release `gate-nix` job do too.)

### Development

- **`scripts/mem-guard.sh` now watches Python.** It killed only compiler tooling at `MEM_GUARD_PROC_MB`, so a runaway Python helper (Xcode's bundled Python 3.9 behind the bare `python3` xcrun shim, process name `Python`) grew to 6.4 GB unnoticed. `Python`, `python`, `python3` and `python3.N` are now in the always-kill tier, matched on the basename of the full process path (`…/Python.app/Contents/MacOS/Python`). `node` and `claude` stay in the 10 GB panic tier. `scripts/test-mem-guard.sh` also exited 1 after printing `GATE PASS`: its exit trap's `kill` of the already-reaped watchdog failed under `set -e`. It now exits 0 on a pass. (`scripts/mem-guard.sh` `ALWAYS_KILL_RE`; `scripts/test-mem-guard.sh`, 37 assertions.)

## v0.27.6 — A Sky.Spa client resumes after a freeze without an error (2026-10-06)

### Fixed

- **Sky.Spa: after a hidden or frozen page resumed, the app's `App.withRpcError` handler got a failure for a request that the runtime never re-sent.** This regression came in v0.27.3. A phone app switch, a laptop lid, a closed browser and a tab restored from the back/forward cache all stop the page's JavaScript. A server call that was on the wire at that moment was judged on resume against the wall clock. Its 30 s abort timer was overdue and fired at once (or the dead connection failed). The coordinator then read its 60 s retry budget as spent and delivered the failure as FINAL without one re-send: the app showed its error message (for example "Something went wrong. Please try again.") and the red bar, until a refresh. A request that waited for a re-send across the gap, or whose re-send timer fired late, failed the same way. The budget and the fetch timeout now count only time the page could run. While the page is hidden (`visibilitychange`, `freeze`, `pagehide`) no request is given up. The return to a visible page gives every request the runtime tracks (on the wire or waiting) a fresh budget and re-sends the oldest at once. A freeze that no event announced is found by its effect: a timer that fires 5 s or more after it was due, or an attempt that outlived its 30 s abort by 5 s. That is a resume too, and the request is re-sent at once with the same request id, so the server runs it once. A client `Http.post` (not re-sent) whose abort timer was held by a freeze gets a fresh 30 s instead of an `Err Timeout`. A real outage on a visible page still ends after 60 s, as before. (`runtime-go/rt/spa_retry.go` `resumeLocked` / `setHidden` / `spentLocked`, `runtime-go/rt/http_wasm.go` `fetchOnce`, `runtime-go/rt/spa_neterror_wasm.go` `spaInstallRecovery`; tests `TestSpaResume_InFlightAcrossFreezeIsResent`, `TestSpaResume_ResendAfterFreezeIsImmediate`, `TestSpaResume_FailuresRightAfterResumeGetAFreshBudget`, `TestSpaResume_WaitingRequestAcrossFreeze`, `TestSpaResume_BudgetTimerFiredLateIsNotGiveUp`, `TestSpaResume_HiddenPageNeverGivesUp`, `TestSpaResume_FetchTimerSuspended`, `TestSpaResume_RealOutageStillEndsAfterTheBudget`; browser e2e `scripts/spa-resilience-e2e.sh` stage `fast`, the `resume` cases, Chromium and WebKit.)

## v0.27.5 — The unused-store line names who set the store (2026-10-05)

### Fixed

- **A Sky.Spa backend's "session store: none" line named the wrong source for the store.** v0.27.4 logged `[live] store / SKY_LIVE_STORE ("postgres") is not used.` whatever set the value. On a production web:app with no `[live]` section in sky.toml and no `SKY_LIVE_STORE` in the environment, the value came from the app's own top-level `config` binding (`Config.withSessions SharedWithDatabase`), which the generated `rt.ApplyConfig(Main_config())` writes into the process environment at boot. The line sent the operator to sky.toml and `/proc/<pid>/environ`, where the value was not. The line now names the one source that set the store: `set by Sky.Config.withSessions in the app's config`, ``set by `[live] store` in sky.toml``, or `set by SKY_LIVE_STORE in the environment`. No runtime path sets a session store for `--embed` or `[database] embedded = true`. Nothing else changes. (`runtime-go/rt/live_config_precedence.go` `resolveStoreKindSource`, `runtime-go/rt/spa_session_revocation.go`; tests `TestSpaSessionBootNamesWhereTheUnusedStoreCameFrom`, `a_spa_backend_names_the_config_binding_that_set_an_unused_store`.)

### Nix

- **Sky builds on stable Nix, with no flakes** (GitHub issue #216). `default.nix` holds every piece: a `callPackage`-able package function, a `callPackage`-able dev shell function and an overlay (`final: prev: { sky = final.callPackage package { }; }`). Called with no arguments it builds against the nixpkgs pins in `flake.lock`: `nix-build` builds Sky and `nix-shell -A shell` opens the dev shell. `flake.nix` is now a thin wrapper that exports the same pieces (`overlays.default`, `packages`, `devShells`, `apps`), and it no longer needs flake-utils.
- **The legacy Haskell dev shell is removed** (`nix develop .#legacy`).
- **The package reports the real version.** It said `0.18.0` since v0.18, and the binary printed `sky dev`. `default.nix` now reads the version from `rust/Cargo.toml` (see Versioning), and a flake build names its commit: `sky v0.27.5 (1a2b3c4)`.
- **The package installs `sky-ffi-inspect` beside `sky`**, built with Go 1.26, as the release archives do. The build source is filtered to the trees the binary embeds, so the examples, docs and the legacy compiler no longer enter the Nix store. `sky` gets the package's Go 1.26 as a fallback after the Go on your `PATH`.
- **CI builds both entry points** nightly (`nightly-sweep.yml`, job `nix`) and in the release gate (`release.yml`, job `gate-nix`): each `sky --version` must print the computed version (on a tag, the tag), and `sky-ffi-inspect` must inspect a real Go package (`scripts/ci/nix-build-check.sh`; test `the_nix_entry_points_are_built_by_the_nightly_and_the_release_gate`).

### Versioning

- **One version source: `[workspace.package] version` in `rust/Cargo.toml`.** Every crate inherits it (they all said `0.1.0`), `sky --version` prints it, and the Nix files read it. A source build adds its commit (`sky v0.27.5 (1a2b3c4)`, `-dirty` for uncommitted changes) from `git`, or from `SKY_GIT_REV` when that is set; a release sets it empty and prints exactly `sky v<tag>`. `SKY_BUILD_VERSION` and the `sky dev` fallback are gone: a build from source used to print `sky dev` and now prints its real version and commit. `sky upgrade` (without `--force`) and the update nudge still leave a source build alone. The "Sky upgraded" notice compares versions without the commit, and the app build stamp's `skyVersion` is the workspace version instead of `dev`. A release bumps the version in the same commit as its `## vX.Y.Z` heading: `docs_state_the_current_version.rs` fails any commit where the two differ, and `release.yml` refuses a tag that differs from either before it builds. (`rust/Cargo.toml`, `rust/crates/sky/build.rs`, `rust/crates/sky/src/main.rs` `version_string`, `rust/crates/project/src/build_stamp.rs` `compiler_version`; tests `the_workspace_version_is_the_newest_changelog_heading`, `no_nix_file_states_a_literal_version`, `version_string_is_the_workspace_version`.)

## v0.27.4 — Terminal output survives a large burst; "Reconnecting…" shows on time; honest store lines (2026-10-05)

### Fixed

- **The inline console's session store read as the app's store.** The console at `/_sky/console` keeps its sessions in its own in-process memory store, by design. It logged that store with the app's banner, `[sky.live] session store: memory (ttl=30m0s)`. A Sky.Spa backend (`--target web:app`) with no signed session never opens a session store, so this was the only store line in its log. With `[live] store = "postgres"` in `sky.toml` (or `SKY_LIVE_STORE=postgres`) and `ENV=production`, it read as the app ignoring the setting and falling back to memory. The console now logs `[sky.live] sub-app /_sky/console session store: memory (…)`. (`runtime-go/rt/live_store.go`, `subapp_inprocess.go`; test `TestSubAppStoreBannerNamesTheSubApp`.)
- **A Sky.Spa backend said nothing about its session store.** Every split backend now reports its store at boot. With a signed session it opens the sign-out record store and logs `[sky.spa] session store (sign-out records): postgres (…)`. With no signed session (no server branch writes a `Session` / `Maybe Session` model field) the model lives in the browser and there is no server-side session to keep: the backend logs `[sky.spa] session store: none.` and names a configured `[live] store` / `SKY_LIVE_STORE` that it does not use. Nothing else changes: such a backend never used a store. (`runtime-go/rt/spa_session_revocation.go`, `rust/crates/project/src/spa_split.rs`; tests `TestSpaSessionBootWithoutASessionSaysTheStoreIsUnused`, `TestSpaSessionBootWithASessionNamesTheSignOutStore`, `a_spa_backend_without_a_session_says_its_store_is_unused`.)
- **Std.Ui.Terminal lost output when one read was larger than the output ring.** The PTY pump wrote each read (up to 32 KiB) into the ring as one piece, and the ring keeps only the last `limit` bytes of a larger write, so the screen and the scrollback lost the start of that read. Under load, a terminal could drop lines from the middle of its scrollback. The pump now writes a large read in pieces no larger than the ring and the screen catches up after each piece. (`runtime-go/rt/process_spawn.go`; test `TestPumpFeedsTheScreenEveryByteOfAReadLargerThanTheRing`.)
- **Sky.Spa: "Reconnecting…" could fail to show during a real outage.** The indicator showed only when a re-send placed 3 s or more into the outage failed. Full jitter could bunch the first re-sends near the start, and the retry bucket could then stop automatic re-sends until the 60 s budget ended: a 10 s outage showed nothing, then the red bar. At the 3 s grace the runtime now re-sends the oldest waiting request once. If it fails, "Reconnecting…" shows. If it succeeds, the blip is over, nothing shows and the queue drains at once. A request paced by the server's `Retry-After` is not re-sent early: the server's answer already proves the outage. (`runtime-go/rt/spa_retry.go`; tests `TestSpaRetry_IndicatorShowsAtTheGraceWhateverTheSchedule`, `TestSpaRetry_GraceProbeShowsNothingForABlip`, `TestSpaRetry_GraceObeysRetryAfterAndStillShows`.)
- **The tag pre-push hook let a push through when it could not read the preflight stamp's age.** With GNU coreutils first on `PATH`, `stat -f %m` printed a file-system block, the age sum failed, and the hook still printed "allowing tag push". It now accepts only a whole-number mtime and refuses otherwise, and refuses a stamp dated in the future. The installer also wrote the hook into the caller's directory when run from outside the repository. (`scripts/install-git-hooks.sh`; test `pre_push_hook_fails_closed.rs`.)

### CI

- The sky crate tests run as nine T1 shards, not seven. The slowest shard had reached 955 to 1,003 s against a 990 s ceiling, so a slow runner failed `ci-green` while every test passed. The ceiling is unchanged.

## v0.27.3 — Sky.Spa rides out offline, sleep and overload by itself (2026-10-04)

### Fixed

- **One failed request froze a Sky.Spa client until Retry was pressed.** An installed web app switched away on a phone, or a laptop after sleep, often fails one request at the network level (typically a `Sub.every` poll). The client showed the red "Can't reach the server. [Retry]" bar at once, delivered the failure to `App.withRpcError` at once (so the app painted its own banner on top), and a hold RPC kept every later Msg waiting: taps did nothing until Retry or a reload, although the network was back. A request that hung (a radio asleep mid-request) never settled at all. The client now handles this by itself, on every `web:app`, desktop and mobile target, with no app code (`runtime-go/rt/spa_retry.go`, `http_wasm.go`, `spa_neterror_wasm.go`; tests `spa_retry_test.go`, `scripts/spa-resilience-e2e.sh`, Chromium and WebKit):
  - No answer, a timeout and the statuses 408, 425, 429, 502, 503 and 504 are transient. A request that does not settle in 30 s is aborted as a `Timeout`.
  - A server call (it carries a request id the backend deduplicates) and a client `Http.get` are re-sent with full-jitter backoff (1 s base, 30 s cap); a `Retry-After` header wins. One retry is in flight; failed requests are re-sent in the order they failed, so a click made while offline runs once, in order, on recovery. A request gives up after 8 attempts or 60 s.
  - `online`, the page becoming visible, `pageshow` and `focus` re-send at once with a fresh budget.
  - A retry token bucket per origin and, after a 429 or 503, client-side adaptive throttling of new requests protect a recovering server.
  - Nothing is shown while an outage is shorter than 3 s; then a small, non-blocking "Reconnecting…" indicator; the red bar only once the retry budget is spent.
- **`Sub.every` in a Sky.Spa client piled up and polled from hidden tabs.** A tick whose update calls the server is now skipped while its previous call is unsettled. While the page is hidden (or frozen) only the first such call goes out, and on return one fresh tick runs at once. A tick that only changes the client model (a clock, a stopwatch) is never held back. (`runtime-go/rt/spa_tick.go`; tests `spa_tick_test.go`, the `hidden` scenario of `scripts/spa-resilience-e2e.sh`.)
- **The stopwatch examples drifted.** `examples/21-tui-stopwatch`, `22-tui-stopwatch-ui` and `31-webview-stopwatch-ui` added 100 ms per tick, which runs slow whenever a window or webview throttles timers. They now derive the elapsed time from the time the tick carries.

### Added

- **`Sub.connection : (ConnectionState -> msg) -> Sub msg`** with `type ConnectionState = Online | Reconnecting | Offline { pending : Int }` (`import Std.Sub as Sub exposing (ConnectionState(..))`), for an app that wants its own connection indicator. A change of state reaches `update` even while a server call holds the queue. On Sky.Live and terminal targets it never fires.
- **`Sub.everyWithTime : Int -> (Int -> msg) -> Sub msg`**: `Sub.every` whose Msg carries the time of the tick (epoch milliseconds). `Sub.every` is a wake-up, not a clock: read the time the tick carries.

### Changed

- **`App.withRpcError` receives FINAL errors only.** A transient failure is re-sent by the runtime and reaches the handler only once the retry budget is spent. Apps no longer see blips: remove any app-level "network error, try again" banner.

## v0.27.2 — SQL NULL reads as "", fragment links keep the page, and clearer sky check and sky.toml messages (2026-10-02)

### Fixed

- **A SQL NULL column read as the text `"{1 <nil>}"`.** `Db.getField`, `Db.getString` and `Dict.get` on a row from `Db.query`, `Db.getById`, `Db.findOneByField`, `Db.findManyByField`, `Db.findByConditions` or `Db.unsafeFindWhere` rendered a NULL as the Go text of an internal `Maybe` (also in v0.26). Code that tested such a column for `""` saw a non-empty string, for example a `to_regclass(...)::text` probe on a fresh database. A NULL now reads as `""`, the documented "absent" value of these readers, on SQLite and PostgreSQL. Every column of a `Dict String String` row is now a `String` (an INTEGER column held a Go integer). `Std.Db.Decode`, `Db.queryDecode`, `Codec` and `Table` still see a NULL as `Nothing`. (`runtime-go/rt/db_auth.go`; tests `db_query_null_row_test.go`, `db_query_null_row_integration_test.go`, `StdDbLifecycleConformanceTest`.)
- **A Sky.Live page opened at a URL with a `#fragment` was blank when the app had no `Sub.onFragment`.** The client reports the fragment at load. Without a subscriber the server answered with an empty body, and the client patched that empty body in as the view. The server now answers a no-op event with 204 No Content, and the client never patches a 204. In-page anchor links and `/docs#section` deep links show the page again. Sky.Spa and the `Std.App` web targets were not affected. (`runtime-go/rt/live.go`, `live_client_asset.go`; test: the `plain` scenario of `scripts/nav-e2e.sh`, Chrome and WebKit.)
- **`sky check <module>` on a module with no `main` failed with "lowering found no entry `main`".** The path was taken as the program entry. A module that defines no `main` (and no `Std.App` `app`) is now checked the way a library check does: it and what it imports are type-checked, lowered and go-built, and `sky check` prints `Checked module <Name> …`. (`rust/crates/sky/src/main.rs`; test `library_check_flow.rs`.)
- **`sky check` with a non-exhaustive `case` (`[E3001]`) printed it as a warning, then failed with an empty `sky check:` line.** The build rejects a non-exhaustive `case`, so it is now reported as an error with its message, in text and in `--format json` (the summary and the diagnostic agree). The same severity filter let an `[E3001]` in a path dependency pass the dependency check and the Sky.Spa partition report; both now reject it. (`rust/crates/project/src/build.rs`; test `json_format_flow.rs`.)
- **`bin` or `root` in `sky.toml` with a path (`bin = "dist/fence"`) was ignored without a word, and the build wrote `sky-out/app`.** `sky check` and `sky build` now refuse such a value with an error that names the key and the fix: keep `bin` a name and use `sky build --out <dir>`. See `docs/sky-toml.md`. (Test `json_format_flow.rs`.)
- **The `sky.toml` migration hint printed a fixed example value**, such as `Live.withMaxBodyBytes 1048576`, whatever the project had set, and `Live.withInput Debounce`, which does not compile. Every `withX` line in the hint now carries the project's configured value, from the same code `sky config migrate` writes with. (`rust/crates/project/src/config_migration.rs`.)

### Changed

- **`[tool.<name>]` sections in `sky.toml` are for other tools.** Sky never reads a `[tool.*]` section (or its sub-tables and arrays of tables) and never warns about it. Any other section Sky does not read now gets ONE build warning that names its keys (it was one per key, on every build). A near miss of a Sky section (`[liv]`) asks "Did you mean `[live]`?"; another unknown section is told to move under `[tool.<name>]`. See `docs/sky-toml.md`, "Tool sections".

### Migration

- No code change is needed for most apps. Rebuild to pick up the fixes.
- Silent: a NULL column in a `Dict String String` row reads as `""`, not `"{1 <nil>}"`. Code that compared a column with `"{1 <nil>}"`, or treated any non-empty text as "present", now sees `""`. Every column of such a row is a `String`: read numbers with `Db.getInt` / `Db.getFloat` as before.
- Loud: `bin` and `root` in `sky.toml` must be single names. Change `bin = "dist/fence"` to `bin = "fence"` and build with `sky build --out dist`.
- A project tool's own `sky.toml` section: move `[sqlgen]` to `[tool.sqlgen]` (and teach the tool to read it there) to silence its warning.

## v0.27.1 — Sky.Spa RPCs keep their cookies, and a bounded console check (2026-10-02)

### Fixed

- **A Sky.Spa RPC lost the request's cookies when the app had a record alias that was exactly `{ body : String }`.** The v0.27.0 split left each generated handler body without a signature. It read the request only through `req.body`, so the compiler typed the request as that alias, converted it to the alias and back, and dropped every field except `body`. The session check then saw no cookie, and every RPC after sign-in ran signed out. The generated handlers are annotated `Handler` again, and the cause is fixed for all code: a record that the code reads only in part is never converted to an alias with exactly those fields when a wider record, such as `Request`, could be the value. Such a value now keeps every field. (`rust/crates/lower/src/goty.rs`; tests `codegen_open_row_alias_flow.rs` and `spa_split_flow.rs::spa_rpc_keeps_its_cookie_when_an_alias_is_exactly_body`.)
- **The Sky Console's call into `App.withConsoleAuth` has a time limit.** A check that hung (a stuck database query) stalled every console request and kept an open console stream running past its re-check. The check now has 5 seconds to answer. A check that takes longer refuses with 403 and logs a `console.auth.timeout` warning, its late answer is discarded, and an open console stream whose re-check times out ends. At most 32 timed-out checks may still be running; past that, console requests are refused at once. See `docs/skyapp/overview.md`.

### Migration

- No code change is needed. Rebuild a Sky.Spa app (`sky build`) so its split handlers are generated again.
- If you renamed a `{ body : String }` alias to work around the lost cookies, you can rename it back.
- A `withConsoleAuth` check must answer within 5 seconds, or the console request is refused. Keep the check to a session read.

## v0.27.0 — widget islands, `App.serve`, cookieless sessions, new crypto, process and UI modules, `--format json`, native packaging, and a stack-safe Task (2026-09-28)

### ⚠ Breaking changes and upgrading from v0.26

The short guide is **[`docs/migration/v0.27.md`](docs/migration/v0.27.md)**:
one bullet per change, old code and new code, split into changes that stop
the build and changes that compile but behave differently. Every v0.27.0
compile error for a changed API ends with a link to its entry there, and the
first run of the new `sky` prints the silent changes once. Run `sky install`
after the upgrade (the Go FFI surface format is now 3), then `sky check`.

Changes that stop the build (the error shows the fix):

- The value restriction: a top-level value with no parameters whose body is an application is not polymorphic inside a mutable or invariant type (`[E2012]`). [#value-restriction](docs/migration/v0.27.md#value-restriction)
- `any` in your own annotation is a hole the body fills, not a cast. [#any-in-annotations](docs/migration/v0.27.md#any-in-annotations)
- Ordering (`<`, `compare`, `min`, `max`, `List.sort`, `List.sortBy` keys, `Set`) needs a comparable type. [#comparable-bound](docs/migration/v0.27.md#comparable-bound)
- `Codec.auto`, `App.withDurable`, `Table.table`, `Jobs.define`, `Auth.signToken` need an encodable type (no function, `Secret`, key or handle). [#encodable-bound](docs/migration/v0.27.md#encodable-bound)
- `Crypto.aesGcmEncrypt` / `chacha20Encrypt` return a `Task`. [#aead-encrypt-is-a-task](docs/migration/v0.27.md#aead-encrypt-is-a-task)
- Go FFI: the `Result` is enforced, opaque Go values are nominal types, a pointer is a `Maybe`, map keys and callback results are typed, a Sky value for a Go interface is `[E2013]`, and an older `sky-ffi/` surface must be regenerated with `sky install`. [#ffi-result-enforced](docs/migration/v0.27.md#ffi-result-enforced), [#ffi-opaque-go-types](docs/migration/v0.27.md#ffi-opaque-go-types), [#ffi-pointer-is-maybe](docs/migration/v0.27.md#ffi-pointer-is-maybe), [#ffi-map-keys](docs/migration/v0.27.md#ffi-map-keys), [#ffi-callback-result](docs/migration/v0.27.md#ffi-callback-result), [#ffi-go-interface-params](docs/migration/v0.27.md#ffi-go-interface-params), [#ffi-surface-format-3](docs/migration/v0.27.md#ffi-surface-format-3)
- `Sky.Ffi` is stdlib-only, and fetched packages are type-checked. [#sky-ffi-is-stdlib-only](docs/migration/v0.27.md#sky-ffi-is-stdlib-only), [#registry-packages-are-checked](docs/migration/v0.27.md#registry-packages-are-checked)
- `Auth.verifyToken` returns `Result Error Json.Value`. [#auth-verifytoken-json](docs/migration/v0.27.md#auth-verifytoken-json)
- `Server.withCookie` is typed (four arguments); a `Cookie` value goes through the new `Server.addCookie`. [#server-withcookie-typed](docs/migration/v0.27.md#server-withcookie-typed)
- The constructors of `WebSocket`, `WebSocketServer`, `StreamId`, `StreamWriter` and `Cache` are hidden. [#opaque-handle-constructors](docs/migration/v0.27.md#opaque-handle-constructors)
- New stdlib names make a bare name that two `exposing (..)` imports both export ambiguous (`[E1012]`): `Done`, `Event`, `Running`, `Step`, `address`, `close`, `island`, `onIslandEvent`, `raw`, `rpc`, `serve`, `spawn`, `stop`, `toMaybe`, `value`, `withClientCrypto`, `withEmbedded`, `withName`, `withSessionTransport`. The error names the new export and both fixes. [#new-stdlib-names](docs/migration/v0.27.md#new-stdlib-names)
- A recursive `type alias` is `[E1016]`. [#recursive-type-alias](docs/migration/v0.27.md#recursive-type-alias)
- `Result.map` / `withDefault` / `andThen` / `mapError`, `Maybe.isJust` / `isNothing`, `identity`, `always` and `not` are type-checked (they had no signature, so any argument passed). [#stdlib-combinators-are-checked](docs/migration/v0.27.md#stdlib-combinators-are-checked)
- `init : () -> …` in `App.app` / `web` / `cli` / `tui`; new fields in `WebOpts` (`embedded`, `sessionTransport`), `WebSocketServerCfg` and `App.DurableWiring`; six new `Bundle.Permission` constructors; mobile builds need the permission for each native capability; `Spa.rpc` takes the body as a value. [#init-takes-unit](docs/migration/v0.27.md#init-takes-unit), [#webopts-record-literals](docs/migration/v0.27.md#webopts-record-literals), [#native-permissions](docs/migration/v0.27.md#native-permissions), [#spa-rpc-body-value](docs/migration/v0.27.md#spa-rpc-body-value)
- The Sky.Spa split refuses two wire records with one name, one module under several aliases, and a server arm it cannot read; `sky check` now refuses what the split refuses. [#spa-split-refusals](docs/migration/v0.27.md#spa-split-refusals), [#sky-check-runs-the-spa-split](docs/migration/v0.27.md#sky-check-runs-the-spa-split)
- Tooling: stdlib module names are reserved, `sky fmt` refuses a file that does not parse, `sky add` acts on the project root and refuses odd names, a store release refuses a local backend address, a dependency's native code is limited, `withClientCrypto` refuses a key inside a union, a TestFlight `--ipa` must match the project, and every download is checked against `checksums.txt`. [#stdlib-module-names-are-reserved](docs/migration/v0.27.md#stdlib-module-names-are-reserved), [#fmt-refuses-a-file-that-does-not-parse](docs/migration/v0.27.md#fmt-refuses-a-file-that-does-not-parse), [#sky-add-finds-the-project-root](docs/migration/v0.27.md#sky-add-finds-the-project-root), [#dependency-names-and-paths](docs/migration/v0.27.md#dependency-names-and-paths), [#release-refuses-local-addresses](docs/migration/v0.27.md#release-refuses-local-addresses), [#dependency-native-code](docs/migration/v0.27.md#dependency-native-code), [#client-crypto-keys-inside-unions](docs/migration/v0.27.md#client-crypto-keys-inside-unions), [#testflight-ipa-must-match-the-project](docs/migration/v0.27.md#testflight-ipa-must-match-the-project), [#upgrades-and-installs-verify-checksums](docs/migration/v0.27.md#upgrades-and-installs-verify-checksums)

Changes that compile but behave differently (the guide's Silent section has
each one): `toString` prints Sky syntax; `decodeString` and `Codec.fromJson`
refuse trailing text; `compare` orders custom types by declaration and NaN
last; handles belong to the session that opened them and their ids are
random; `File.readFileLimit`, `File.permissions`, `File.resolveWithin ""` and
PTY sizes above 500 x 200 are `Err`; `Process.close` ends the whole tree; a
panic in a `Task.parallel` branch reaches its caller; `Codec.auto` decodes a
union by its tag and refuses to encode a secret or handle; small-order
Ed25519 keys are refused; the loopback Host guard applies only outside
production; each `App.serve` app has its own cookie; the Sky.Spa cookie is
`sky_spa`; old Sky.Spa sessions are converted once; an open Sky.Spa tab
reloads once after a deploy that changed the wire; `X-Sky-Sid` carries a tag
of the id; `sky fmt` lays out a multi-line record update in the standard form.

Operations:

- **New tables.** The session store creates `sky_session_aliases` (a
  `sky:alias:` key on redis) at open, and a durable app with
  `Live.withRevocation` keeps `sky_session_bindings` in its revocation Db. The
  database role needs `CREATE` on the first start, or the store fails to open
  and production refuses to start. `sky db migrate --gen` never creates,
  alters or drops a `sky_*` table. With `--embed` and no `[live] store`, the
  Sky.Spa sign-out record is `spa-sessions.db` in `SKY_DATA_DIR`.
- **Session rotation on the wire.** For 60 s after sign-in, an event POST
  with the old Sky.Live id gets 409 with `Retry-After: 1`, and a page GET gets
  503 with `Refresh: 1`: keep a 5xx alert from firing on these. `POST
  /_sky/rotate` and `/_sky/sse-ticket` are new reserved paths. In cookie
  transport the `X-Sky-Sid` response header carries a one-way tag of the
  session id, never the id.
- **Native shells.** A shell built by v0.26.1 still gets `Native.notify`
  through its old entry point. Rebuild and ship the native shells with the
  backend to get the other v0.27.0 native features.
- **Rolling back to v0.26.1.** v0.26.1 ignores the Sky.Spa `sid` claim and the
  alias table, so a sign-out recorded under v0.27.0 is no longer enforced. It
  does not read `sky_spa` or a served app's `sky_sid_<name>` cookie, so those
  visitors sign in again. A Sky.Live session that holds a `Json.Value` or a
  `Decimal` does not decode on v0.26.1 and is lost. The new tables stay; drop
  them only when the rollback is final.

### ⚠ Security

- **A process, watcher, WebSocket or stream could be used from another
  Sky.Live session.** Handle ids were small per-boot counters, so a session
  could name another session's handle, and a handle saved before a restart
  reached a new resource. Now a `Process`, `Watcher`, `WebSocket` or
  `StreamId` opened in one session is `Err PermissionDenied` in any other,
  and handle ids (`Process`, `Watcher`, `WebSocket`, `WebSocketServer`,
  `StreamId`, `StreamWriter`, `Cache`) are random 62-bit values: a stale one
  is `Err` ("this handle is not live in this server"). The constructors of
  `WebSocket`, `WebSocketServer`, `StreamId`, `StreamWriter` and `Cache` are
  no longer exported. A v0.26.1 session that stored a handle still loads.
- **The tokens that hand a WebSocket upgrade or a stream to the server were
  counters in the response body.** A handler that echoes client input could
  return another request's token and take over its upgrade or stream. They
  are random now.
- **`Task.parallel`, `Task.parallelN` and `Task.spawn` branches lost the
  session, the trace context and the server-side-render guard.** A write
  (Db, File, Http.post) in a branch of a Sky.Spa server-side render was not
  suppressed, so a GET render could change data, and a process spawned in a
  branch had no owner. Branches now carry all three.
- **`File.resolveWithin` let a symlink out of the root.** A path with `..`
  after a component that does not exist passed the check. It is refused.
- **A paste into `Std.Ui.Terminal` could end bracketed paste early.** Control
  characters are removed from a paste (tab and Enter stay).
- **A packaged desktop app mounted the Sky Console with no login.** A
  `--target desktop` window ran an ordinary development server: an open
  console on its loopback port, which any local process can reach. A desktop
  window now binds loopback in every mode, keeps the Host guard in
  production, and mounts no console unless `SKY_CONSOLE_AUTH` names a mode.
- **A Sky Console cookie under `SKY_CONSOLE_AUTH=app` outlived the app
  sign-in.** The console accepted any validly signed `__Host-sky_console`
  cookie for its 4-hour life without asking `App.withConsoleAuth` again, and
  the console sign-out only cleared the browser's copy. An admin who signed
  out of the app, or lost the role, kept the console for up to 4 hours, and
  so did a copy of the cookie. Now each cookie carries a random id. The
  console runs the app's check again at most every 60 seconds per cookie, and
  a `Nothing` refuses with 403, revokes the id and clears the cookie. An
  already-open console tab follows the same rule: its live stream re-runs the
  check every second and ends (the tab stops receiving data and shows the
  403) when the check fails or the cookie is revoked, so access ends within
  61 seconds of an app sign-out or a demotion. The gate used to run only when
  the stream opened, and an open tab kept receiving live telemetry after the
  403. The console sign-out revokes the id on the server (in process memory,
  bounded, entries expire with the cookie), so a copy is refused at once and
  an open stream that uses it ends. Under `SKY_CONSOLE_AUTH=token` the
  sign-out now revokes the cookie on the server too, on the replica that
  served it: with several replicas, a copy stays valid on another replica
  until it expires (at most 4 hours). Rotating `SKY_CONSOLE_TOKEN` ends every
  console cookie on every replica at once. Cookies issued by an earlier build
  are refused once.
- **Two apps started with `App.serve` shared one session namespace.** A
  served app adopted any well-formed session id, so a cookie of one app was
  looked up in the other's store. Each served app now has its own namespace
  (cookie `sky_sid_<name>`, ids `<hex>.<name>`), named by the new
  `App.withName` or by its port, and never looks up another app's id.
- **`Sign.publicKeyFromBytes` accepted small-order Ed25519 keys.** The eight
  small-order points and non-canonical encodings are refused, by a direct
  point check (RFC 8032 §5.1.3) that does not read Go error text.
- **`X-Sky-Sid` named the session id in cookie transport.** A proxy or APM
  tool that logs response headers recorded a session credential. In cookie
  transport the header now carries a one-way tag of the id.
- **`Std.Analytics` in a Sky.Spa backend or an HTTP handler shared one state
  for every visitor**: one anonymous id, and one visitor's consent or
  `identify` applied to everyone. Identity and consent are per visitor.
- **A development Sky.Spa signing key could ship in an image.** The dev key
  is now `.skydata/spa-session-secret.dev`, which production never reads,
  and `sky init` writes a `.dockerignore` (`.skydata/`, `.env`, `*.db`, build
  outputs). A production key that cannot be persisted is an ERROR and a
  start-up report line.
- **`sky upgrade`, `install.sh` and the Docker image installed an unverified
  download.** Each now checks the archive against the release's
  `checksums.txt` and refuses a missing entry or a mismatch; `sky upgrade`
  works in a private directory. The release signs a build-provenance
  attestation for every asset (`gh attestation verify <file> -R
  anzellai/sky`).
- **A dependency could widen an app's native permissions.** A dependency's
  Android fragment may add only `<uses-permission>`, `<uses-feature>` and
  `<queries>`, a dangerous permission only when the app declares it, and a
  native call in a dependency needs its purpose string. A store release
  refuses every local or private-network backend address spelling. A key
  inside a user union is refused under `App.withClientCrypto`. `sky add`
  refuses a path or name with a quote, backslash or control character.

- **Sky.Spa sign-out did not end the session on the server.** The auto-split
  signs the session projection into the `sky_sid` cookie, and the backend
  checked only the token's signature and its 30-day `exp`. Sign-out removed
  the cookie in the browser, but a copy of the cookie taken before sign-out
  still signed the user in until it expired (seen behind a proxy on two
  split apps). The token now carries a session id (`sid`). Sign-out
  (`POST /_rpc/__spaSignOut`, which the client calls when its `Session`
  field goes to `Nothing`) records the id as ended for the rest of the
  token's lifetime, and every verification (RPC, SSR, console check,
  `/_sky/sub`) refuses an ended id. A change of the signed identity (sign-in,
  a switch of account, a server branch that clears the session) mints a new
  id and ends the old one, the same rule Sky.Live applies at sign-in. The
  record is an alias in the session store Sky.Live uses for a retired id
  (`sky_session_aliases` on sqlite / postgres, a `sky:alias:` key on redis),
  so with a shared `[live] store` / `SKY_LIVE_STORE` every replica refuses
  the old cookie. The split now copies `[live] store` / `storePath` into the
  backend manifest. With no store configured the record goes to
  `spa-sessions.db` in the data dir, so a single node keeps its sign-outs
  across a restart. In production a data dir that cannot hold that file is
  an error, never a silent in-memory store: every signed session is refused
  until the store opens, and a backend with a session projection and no
  store refuses to start (development keeps the in-memory fallback with a
  warning). The check fails closed: a store that cannot answer
  refuses the cookie, and a sign-out the store cannot record answers 503.
  A token signed before v0.27.0 has no `sid`. It is converted once, on its
  first request after the upgrade, to a token with a fresh `sid` and the
  same claims and expiry, so a signed-in visitor stays signed in; a replay
  of the old token more than 60 s later is refused. The Sky.Spa cookie is
  now `sky_spa` (it shared `sky_sid` with Sky.Live), and a browser's old
  cookie moves over on that request. When `SKY_SPA_SESSION_SECRET` is set
  and no shared store is configured, the backend warns that a sign-out holds
  only on the replica that served it.
  (`runtime-go/rt/spa_session_revocation.go`, `live_store_rotation.go`,
  `rust/crates/project/src/spa_split.rs`; tests
  `spa_session_revocation_test.go`,
  `spa_sign_out_revokes_the_signed_session_cookie`,
  `spa_split::live_store_section_tests`; docs
  `docs/skyspa/auto-split.md` §25, `docs/skyauth/overview.md`.)
- **The Sky.Spa split decided "a key never crosses a wire" on a type's bare
  name.** It read a `Msg` payload's types from the syntax, which drops the
  module, and looked each one up in the project's types by its last name. A
  `Started (Result Error ( Cpace.Pending, String ))` follow-up of an app that
  also declared `type alias Pending = { id : Int }` was given a codec for the
  app's record, so the key-on-wire rule for `withClientCrypto` was checked
  against the wrong type (the build then failed with `[spaEncodeFollow_] type
  mismatch: Pending vs record`). Every type the split generates code for is
  now resolved by its module: payload types through the resolver in the
  declaring module, the project's record and union shapes by qualified name,
  a user `Codec T` by nominal identity, the `Shared` copy seed from project
  types only, and the fuzz harness type map the same way. `Started` now does
  not cross, with the reason naming `Std.Crypto.Cpace.Pending`; the app's own
  `Pending` still crosses. (`rust/crates/project/src/spa_split.rs`,
  `spa_diff_harness.rs`, `spa_diff_gen.rs`, `ty/src/sig.rs`; tests
  `a_follow_up_payload_type_is_resolved_by_its_module_not_its_bare_name`,
  `a_device_key_on_a_continuation_is_still_refused`,
  `spa_split::type_identity_tests`.)
- **Sky.Live session fixation: the session id did not change at sign-in.**
  The page GET adopted any presented `sky_sid`, and `Live.bindSessionUser`
  stamped the signed-in user onto that same id. Someone who planted an id in
  a victim's browser (an id from their own visit, set through a sibling
  subdomain, plain HTTP or XSS) then shared the victim's signed-in session.
  Now every change of bound user (the first bind, a sliding-auth auto-bind,
  an account switch) moves the session to a new random id. The same session
  object is re-keyed, so the Model and the signing-in tab's live connection
  stay. The old id never acts on the session again: for 60 s a request with
  only the old cookie is answered `X-Sky-Status: session-rotating` (the
  client retries, no reload), then `session-lost`, and a page load with it
  gets a fresh id. The new id reaches only the tab that signed in: a
  one-time ticket on its SSE stream, exchanged at the new CSRF-checked
  `POST /_sky/rotate`, or the new cookie on that tab's next event POST, SSE
  connect or sky-nav fetch. Every other SSE connection of the session is
  closed, so a connection opened with the planted id before sign-in stops
  receiving the signed-in view. The record of a retired id lives in the
  session store (a `sky_session_aliases` table on sqlite / postgres, a
  `sky:alias:` key on redis), so every replica refuses it. A presented id
  that is not 32 lowercase hex (an id this runtime never minted) is never
  adopted. (`runtime-go/rt/live_session_rotation.go`,
  `live_store_rotation.go`, `live_session_rotation_test.go`.)
- **Revocation did not delete the durable snapshot.** `Auth.revokeUser` /
  `Auth.disableUser` evicted the session from the session store, but an
  `App.withDurable` snapshot keyed by the same id survived. The next page
  load with the old cookie restored the signed-in Model as an UNBOUND
  session, which the revocation gate lets through with a warning. Eviction
  now deletes the snapshot and retires the id before it returns, and a
  queued snapshot write can no longer recreate it. A durable app with
  `Live.withRevocation` also keeps each session's binding in the
  revocation Db (`sky_session_bindings`), so a Model restored after a
  restart is re-bound and gated: a user revoked while the process was down
  does not get the signed-in Model back.

- **Sky.Spa RPCs could be forged from another origin.** The auto-split
  backend mounted every `POST /_rpc/<Msg>` and `/_rpc/__spaSignOut` with
  `Server.api`, which is exempt from CSRF and checks nothing else, while the
  handlers authenticate with the `sky_sid` cookie that the browser attaches
  by itself. A `Content-Type: text/plain` POST from a foreign `Origin` (sent
  without a CORS preflight) reached the handler and ran its effect.
  `SameSite=Lax` limited this to same-site attackers (a sibling subdomain,
  another localhost port) and browsers without SameSite. The routes now use
  the new `Server.rpc` route kind: before the handler runs, the request must
  use the route's method (else 405), send `Content-Type: application/json`,
  and carry `Sec-Fetch-Site: same-origin` (or `none`) or an `Origin` equal to
  the app's public origin (else 403). `Origin: null` is refused. A request
  with neither header (curl, a server) passes with the JSON body. The public
  origin is the new `SKY_PUBLIC_URL`, else the request's scheme and `Host`.
  The wasm client already sends same-origin JSON, so apps need no change.
  (`runtime-go/rt/rpc_guard.go`, `spa_rpc_guard_test.go`,
  `spa_split_flow.rs::spa_rpc_origin_guard_and_sub_topic_authorisation`.)
- **Sky.Spa `GET /_sky/sub` streamed any topic to anyone.** The topic came
  from the query string with no check, so a per-user topic (`"user:42"`)
  reached every caller. The backend now rebuilds the visitor's model
  (`init`, the `withRequest` seed, and each session field from the verified
  `sky_sid` cookie), runs the app's own `subscriptions` on it, and streams
  the topic only when that `Sub` names it. Anything else is 403. No app
  change is needed (see Breaking changes for the one trade-off).
- **CSRF exemptions ignored the method.** `Server.api "GET /report"` also
  exempted `POST /report` from CSRF, including an app's own
  cookie-authenticated form post on that path. `Live.api` had the same
  flaw. Exemptions are now keyed by method and path; a spec with no method
  still exempts every method. The runtime's own exemptions had the same
  flaw and are keyed the same way: every method on `/_sky/console/*` and on
  `/_sky/observability/ingest` skipped the check, so the Sky Console's own
  state-changing requests (`/_sky/console/_sky/event`,
  `/_sky/console/_sky/rotate`) ran
  with no CSRF check for a signed-in admin. Now only `GET` probes
  (`/_sky/healthz`, `/readyz`, `/metrics`, `/buildinfo`, `/sse`, `/config`),
  the console's `GET` JSON API, the console login `POST` and sign-out, and
  the ingest `POST` are exempt. The console checks its own CSRF token like
  any Sky.Live sub-app, also when the host uses header sessions.
- **The Sky.Spa session cookie over HTTPS.** A regression test now pins
  that `sky_sid` gets `Secure` on a TLS request (or `X-Forwarded-Proto:
  https`) without `ENV` set. The emission-time check that adds it
  (`applySkyResponseHeaders`) already did so; nothing tested it for this
  cookie.
- **Dev WebSocket upgrades accepted every origin.** With no
  `Ws.withOriginPatterns`, a `Sky.Http.Server.WebSocket` upgrade outside
  production skipped the Origin check, so any website open in the
  developer's browser could open a socket to the local server. "Outside
  production" means only that `ENV` is unset, so a deploy that forgot `ENV`
  and bound `SKY_HOST=0.0.0.0` accepted every origin (cross-site WebSocket
  hijacking). The check is now never skipped. A client with no `Origin` and
  a same-host page pass. Outside production an empty pattern list adds
  loopback pages on any port (`localhost:5173`, `127.0.0.1:*`, `[::1]:*`,
  `*.localhost`) and the hosts in `SKY_ALLOWED_HOSTS`; every other origin
  gets 403. Production without patterns still refuses, and the 403 now names
  `Ws.withOriginPatterns`. (`runtime-go/rt/server_websocket.go`,
  `server_websocket_origin_test.go`.)
- **DNS rebinding reached the whole loopback dev listener.** Binding
  `127.0.0.1` keeps other machines out, not other websites: a page that
  points its own name at `127.0.0.1` could read every response of the local
  server, including the open dev console (logs, traces, analytics). When the
  listener is bound to loopback, every request whose `Host` is not an
  allowed name now gets 403 before any route runs (Sky.Live, SSE,
  `Sky.Http.Server`, the console, the Sky.Spa backend, the Sky.Webview
  loopback server). Allowed: `localhost`, `*.localhost`, loopback IPs, the
  bind address, `10.0.2.2` (Android emulator), the `SKY_APP_URL` host, and
  the names in the new `SKY_ALLOWED_HOSTS` (comma list, `*.example.test`
  wildcards, `*` turns the check off). A non-loopback bind (production,
  containers, `SKY_HOST=0.0.0.0`) is not checked, because a proxy may
  rewrite `Host` there. (`runtime-go/rt/host_guard.go`,
  `host_guard_test.go`.)

- **Two Sky.Live apps in one process shared security state.** A second app
  replaced the first one's console auth callback (its `consoleAuth` /
  `App.withConsoleAuth` check then decided who opens the first app's
  console), its sliding-auth config, and its revocation gate (the first app
  then checked revocations against the second app's database). The
  revocation verdict cache was keyed by user id alone, so a verdict for user
  `42` in one database answered for user `42` in another. Now the revocation
  gate, its cache key (the gate's database plus the user id) and the
  sliding-auth middleware are per app, the console auth callback belongs to
  the app that owns the process's one console, and two apps with different
  sliding-auth configs refuse to share a process (`Auth.setSlidingCookie`
  has no app in scope). (`runtime-go/rt/live_serve.go`,
  `live_serve_test.go`.)

### ⚠ Breaking changes

- **The value restriction (`[E2012]`).** A top-level definition with no
  parameters whose body is an application is no longer polymorphic in a
  type variable inside a mutable or invariant type (`Std.Sync.Ref`,
  `Std.Cache.Cache`, `Codec`, `Table`) or a function argument. Such a
  variable is one fixed type: a use that picks a type for it is `[E2012]`.
  This closes a silent wrong-value hole (one `Ref` shared at two types). A
  use that picks no type (`App.run appDef`) is unaffected. Give the
  definition a concrete type, or give a point-free function its parameter.
- **`any` in your own annotation is a hole the body fills,** not an
  unchecked cast. Callers see the filled type, and a misuse is `[E2001]`
  with a note that names the filled signature. Stdlib and kernel signatures
  keep their per-occurrence `any`, audited by a gate.
- **Ordering needs a comparable type.** `<`, `>`, `<=`, `>=`, `compare`,
  `min`, `max`, `List.sort`, the key of `List.sortBy` and `Set` elements take
  `Int`, `Float`, `String`, `Char`, `Bool`, and lists, `Maybe`, `Result`,
  tuples, closed records and custom types of those. A function, `Dict`,
  `Set`, `Secret`, key, handle or opaque stdlib type (`Decimal`, `Money`) is
  `[E2001]`: use `List.sortWith` with the type's own `compare`.
- **`Codec.auto`, `App.withDurable`, `Std.Db.Table.table` / `insert`,
  `Jobs.define` / `enqueue` and `Auth.signToken` need an encodable type.**
  A type that holds a function, a `Secret`, a key or crypto state, or a
  runtime handle is `[E2001]`, also through your own generic helpers. At
  run time `Codec.auto` refuses the same values (a classified
  `JsonEncodeFailure`) instead of writing `{}`.
- **Go FFI surface format 3.** Run `sky install` to regenerate `sky-ffi/`. A
  binding of an older surface whose wrapper converted a value unsoundly is
  refused with that fix; all-native bindings still build, with a warning.
  An opaque Go value has its own type (`Pkg.Thing`) and is no longer usable
  at any type. A Go pointer to a non-opaque type is a `Maybe` (nil is
  `Nothing`) in results, parameters, lists, fields and callbacks. A Go map
  with an `int`, `float` or `bool` key is a `Dict` with that key (it was
  `Dict String V`, and empty at run time). A callback passed to Go is typed
  from the Go signature, result included. A Sky value where Go wants an
  interface is the new `[E2013]`; a Go value passed where Go wants an
  interface is checked at run time (an `Err`, never a crash). A Go value is no
  longer a kernel `Value` (`examples/05-mux-server` now annotates
  `startServer : Mux.Router -> Result Error ()`).
- **`Auth.verifyToken` returns `Result Error Json.Value`** (it was
  `Result Error a`, an unchecked cast). Decode the claims with
  `Json.Decode`.
- **`Server.withCookie` is typed `String -> String -> String -> Response ->
  Response`** (it was `any`). Add a `Cookie` value with the new
  `Server.addCookie`.
- **New stdlib names can make an old bare name ambiguous (`[E1012]`).** A
  module that imports two modules with `exposing (..)` and uses one of
  `Done`, `Event`, `Running`, `Step`, `address`, `close`, `island`,
  `onIslandEvent`, `raw`, `rpc`, `serve`, `spawn`, `stop`, `toMaybe`,
  `value`, `withClientCrypto`, `withEmbedded`, `withName`, `withSessionTransport` bare
  may stop compiling. The error names the export that is new since v0.26.1
  and both fixes: the qualified name, or `import M exposing (name)`.
- **A Sky.Live session cannot use a process, watcher, client WebSocket or
  HTTP stream opened outside it** (in `main`, for example): open it in the
  session that uses it.
- **`File` and `Process` arguments that were clamped are refused.**
  `File.readFileLimit path n` with `n < 1` is `Err InvalidInput` (it read the
  whole file); `File.permissions` with a digit outside 0 to 7 gives -1,
  which `File.chmod` refuses; `File.resolveWithin ""` is `Err InvalidInput`;
  `Process.resize` / `withPty` above 500 columns by 200 rows is `Err
  InvalidInput`.
- **A served app on port 0 with a durable session store needs a name**
  (`|> App.withName "<name>"`): its sessions cannot be keyed by a port that
  changes each run.
- **Sky.Spa in production with no session store and an unwritable data dir
  refuses to start.** Set `SKY_LIVE_STORE`, or `SKY_DATA_DIR` to a writable
  directory.
- **Module names under `Sky.` / `Std.`, stdlib module names and kernel names
  are reserved.** A dependency may not define one, two dependencies may not
  define one module, and the app may not define an exact stdlib module or a
  dependency's module. Rename the module (`App.Log`).
- **`sky check` runs the Sky.Spa split analysis for a split target**, so it
  refuses what `sky build` refuses, with the same message.
- **`sky fmt` refuses a file that does not parse** (`[E0001]`, exit 1), in
  every mode.

- **`toString` prints Sky syntax.** `toString` / `Debug.toString` rendered
  a non-String value with Go's `%v`. They now print the Sky form:

  | Value | v0.26.1 | v0.27.0 |
  |---|---|---|
  | `True` | `true` | `True` |
  | `'a'` | `97` | `'a'` |
  | `()` | `{}` | `()` |
  | `Nothing` | `{1 <nil>}` | `Nothing` |
  | `Just 5` / `Ok "a"` | `5` / `a` | `Just 5` / `Ok "a"` |
  | `Just -1.5` | `-1.5` | `Just (-1.5)` |
  | `["a","b"]` | `[a b]` | `["a", "b"]` |
  | `{ name = "Ada", age = 40 }` | `{Ada 40}` | `{ age = 40, name = "Ada" }` (fields sorted) |
  | `Dict.fromList [(1, "a")]` | `map[1:a]` | `Dict.fromList [(1, "a")]` |
  | nullary union `Blue` | `2` | `Blue` |
  | `Error.io "disk full"` | the Go struct | `IO: disk full` |

  A String is still its text. Int and Float print as before. Multiline-string
  interpolation (`{{expr}}`) is not affected: it takes a `String` only, and
  the checker refuses any other type. For text that is stored or sent, use
  `String.fromInt`, `String.fromFloat`, a `Codec` or your own formatter, never
  `toString`. Code that parsed the old text must read the Sky form (see Fixed
  and `docs/migration/v0.27.md#tostring-prints-sky-syntax`).
- **`Json.Decode.decodeString` and `Codec.fromJson` refuse text after the
  JSON value.** `decodeString int "3 x"` was `Ok 3`; it is now an `Err`, and
  `Codec.fromJson` (which calls it) changes the same way. To read the first
  JSON value of a larger text (a model's answer with prose after it, a
  fenced block), cut the value out first
  (`docs/migration/v0.27.md#decodestring-rejects-trailing-text`).
- **Sky.Spa: a server RPC no longer replays the Msgs that arrived during it.**
  The client ran one RPC at a time, applied every Msg that arrived meanwhile,
  and on the answer re-ran those Msgs on top of it, without their Cmds. Now
  every Msg's `update` runs exactly once, in arrival order, with its Cmds, as
  on Sky.Live. A server arm whose own model write reads no server data is an
  async RPC: the client makes that write when the Msg runs, the request goes out
  at once, and the answer arrives later as its own Msg. A server arm whose own
  write needs server data (an inline `Task.run`, a server value) is a hold RPC:
  Msgs that arrive while it is in flight now WAIT until it answers, as they wait
  on a Sky.Live session during a synchronous update, instead of running at once
  and again later. Put a long wait (a long poll, a slow relay read) in a
  `Cmd.perform` from an arm whose write reads no server data. The contract is
  in `docs/skyspa/overview.md`, "Msg order and server calls".
- **`Spa.rpc` / `Spa.rpcWith` take the request body as a value.** The
  generated frontend builds it from the model the Msg ran on; `build : model ->
  body` is now `body : body`, and `rpcWith`'s residual is a `Cmd msg`. New
  `Spa.rpcHold` sends a hold RPC. Generated code needs no change (rebuild);
  a hand-written call passes the body instead of a function.
- **Sky.Spa: a continuation whose arm is client runs in the client.** A server
  arm `Cmd.perform serverTask ResultMsg` whose `ResultMsg` arm reaches no server
  effect used to settle on the server inside the RPC, from the request's copy
  of the model, and its write overwrote what the client did meanwhile. The RPC
  now answers with the task's result and the client runs `ResultMsg` when it
  arrives, on the model it holds then. `ResultMsg`'s argument now crosses the
  wire; when it has no wire codec, the continuation still settles on the server
  and the build says so in a note. `sky spa-partition` and `sky doc --diagram`
  report the split as it is built, with that rule applied. This applies to a
  root's own continuation only: a chain that passes through a server hop
  (`Navigated` → `GotIndex` reads a file → `GotItems`) still settles whole in
  the root's RPC, one round trip, with the root holding the client.

- **`App.app` / `App.web` / `App.cli` / `App.tui` take `init : () -> …`.**
  The builders fixed `init`'s seed to `()`, which every runner passes. Before,
  the terminal and client runners accepted any seed, so an `init : Page -> …`
  compiled for `terminal:*` and `web:app` and ran with a unit it read as a
  `Page`, and the `web` build reported the error at the `App.runLive` the
  build had written into `main`. Now it is one `[E2001]` at the `init` field
  on every target. An `init : a -> …` or `init _ = …` is unchanged. See
  Migration below.
- **`Std.Bundle.Permission` has six new constructors** (`LocationAlways`,
  `PhotoLibrary`, `Contacts`, `FaceId`, `LocalNetwork`, `Bluetooth`). A
  `case` over `Permission` in app code must handle them.
- **A native build refuses a capability without its permission.** `sky build`
  / `sky check --target mobile:ios|mobile:android` fails when the app calls
  `Native.authenticate` without `Bundle.FaceId`, `Native.capturePhoto` without
  `Bundle.Camera`, or `Native.geolocation` without `Bundle.Location` /
  `LocationAlways`. Before, the build succeeded and the OS denied the request
  at run time. Add `|> Bundle.withUsage Bundle.<P> "<why>"`. The Android
  build (`mobile:android`, `tablet:android`) also refuses `Native.notify`
  without `Bundle.Notifications`: Android 13 and later refuses an undeclared
  POST_NOTIFICATIONS without a prompt, so every notification was lost. Add
  `|> Bundle.withPermission Bundle.Notifications` (see Migration).
- **A native build refuses a native fragment that is not a valid property
  list or manifest fragment,** and one that sets a key Sky generates
  (`CFBundleIdentifier`, the version keys, transport security) to another
  value. Fragments used to be appended as text, whatever they held.
- **`Std.PubSub.publish` reaches every running Sky.Live app.** It has no
  update loop, so it cannot name an app; it used to publish to the FIRST app
  that started in the process only. With `App.serve` a process can run
  several apps, and a topic is a process-wide name, so the publish now goes
  to every running app (a stopped app receives nothing). One app per
  process, the common case, is unchanged.
- **`WebOpts` has two new fields, `embedded` and `sessionTransport`.** Code
  that builds a `WebOpts` record literally (not through
  `{ webDefaults | … }`) must add `embedded = False` and
  `sessionTransport = CookieSession`.
- **A web app's `port = 0` now means "a free port".** It used to fall back
  to `SKY_LIVE_PORT` or 8080. `App.address` (or the start-up line) names the
  port that was bound. An operator's `SKY_LIVE_PORT` still wins.

- **The Sky.Live session cookie is `__Host-sky_sid` when it is Secure.**
  Over HTTPS, behind a TLS proxy (`X-Forwarded-Proto: https`), in
  cross-origin iframe mode, or with `ENV` set to a non-dev value, the cookie
  is named `__Host-sky_sid` (sub-apps: `__Host-sky_<name>_sid`), which no
  sibling subdomain and no plain-HTTP response can set. Over plain HTTP it
  stays `sky_sid`. Both names are read, and a browser holding the old name
  keeps its session and is moved to the new name on its next response.
- **The session id changes at sign-in.** See Security above.

- **Sky.Spa `/_rpc/*` accepts only same-origin `application/json` POSTs.**
  A form, `text/plain` or cross-origin request gets 403, a wrong method 405.
  Behind a proxy that rewrites the `Host` header, or a tunnel, set
  `SKY_PUBLIC_URL` to the URL the browser uses.
- **Sky.Spa `/_sky/sub` streams only topics the app's `subscriptions` names
  for the verified session.** A subscription computed from a model field
  that is not a session field (a room id from navigation, a client-side
  filter) is evaluated with `init`'s value on the server, so that topic is
  refused (fail closed). A hand-written `Spa.app` entry whose
  `subscriptions` is not a top-level function of that name refuses every
  topic, and `sky spa-split` warns.
- **CSRF exemptions are keyed by method.** `Server.api "GET /x"` /
  `Live.api "GET /x"` no longer exempt `POST /x`.

- **`sky test` exits 2 when the suite does not build.** It exited 1, the
  same status as a failing test, so CI could not tell "a test failed" from
  "nothing ran". Now: 0 every test passed, 1 a test failed (or the test
  binary crashed while running, which includes a Go fatal error), 2 no test
  ran (a compile error, a `go build` failure, a suite module that did not
  resolve, or a test binary that could not start). A CI script that checks
  for exit 1 to detect a broken build must check for 2
  (`docs/tooling/testing.md`).
- **`Json.Encode.encode` of a NaN or infinite `Float` fails loudly.** It
  returned `""` (a silent wrong answer that code then sent or stored as
  JSON). JSON has no such number and `encode : Int -> Value -> String` has no
  error result, so it is now the classified `JsonEncodeFailure` panic: a 500
  for that request in a server, exit 1 with a structured log line in a CLI.
  Guard a Float you do not control with `Math.isNaN` before you encode it.

- **`Sky.Http.Server.WebSocket.WebSocketServerCfg` has two new fields,
  `onFrame` and `frameMode`** (set together by `withOnFrame`). Code that
  builds the cfg with `Ws.defaultCfg |> Ws.with…` is unaffected; a record
  literal must add `onFrame = \_ _ -> Task.succeed ()` and
  `frameMode = False`.

- **Code that ignores a Go FFI `Result` does not compile.** Every `sky add`
  binding returns `Result Error a`, but the checker gave each Go FFI
  reference a free type. `probe : Int` / `probe = Hex.encodedLen 3` passed
  `sky check`, the build narrowed a `Result` to an `Int`, and the program
  crashed at run time. The checker now types each call from the binding's
  pinned signature (`sky-ffi/<pkg>.kernel.json`): the `Result Error`
  wrapper, the argument count, and `String` / `Int` / `Float` / `Bool` /
  `()` / `List` / `Maybe` / tuple arguments and payloads. The error is
  `[E2001]` (type mismatch: `Result Error Int` vs `Int`) with a hint. Go
  opaque types (`*mux.Router`, `context.Context`, …) are typed too: each
  is its own nominal type (`Pkg.Router`), which no Sky type and no app type
  of the same name unifies with (see the Go FFI surface format 3 entry
  below). An unannotated helper that returns an FFI call carries the
  `Result` to its callers too.
- **`Sky.Ffi` is stdlib-only: `Ffi.kernel`, `Ffi.call`, `Ffi.callPure`
  and `Ffi.callTask`.** `Ffi.call*` call a Go binding by name with an
  unchecked result type, so in an application they bypassed the `Result`.
  `Ffi.kernel "Sym"` binds a runtime kernel and trusts the annotation you
  give it: `probe : String -> Int = Ffi.kernel "Crypto_sha256"` compiled
  and then failed at run time with a type mismatch, because the checker
  cannot compare the annotation with the kernel's real signature. An
  application gets `[E1011]` for each of them. Call the typed stdlib
  function instead (the hint names it: `Crypto_sha256` is
  `Crypto.sha256`), or `sky add` a Go package and call its binding. A
  project module is never exempt by its name: a module declared into the
  reserved namespace (`module Sky.Evil`) used to pass this check, and is
  now checked like any other application module. The compiler's own
  generated and bundled code keeps its grant: a Sky.Spa-generated project
  binds only the split's `Spa_*` kernels, and the Sky Console and doc
  server modules are trusted only while their text is the bundled source.
  The four are members of `Sky.Ffi` and of no other module: `Webview.kernel
  "Crypto_sha256"` (no import needed) used to pass `sky check` and panic at
  run time, because the check matched only the `Ffi` qualifier while the
  build bound `kernel` from any kernel module. The same member through any
  other kernel qualifier, an alias of one (`import Webview as W`) or an
  `exposing` list (`import Webview exposing (kernel)`, `exposing (..)`) is
  now `[E1011]` in every module, the stdlib included. A member of `Webview`,
  `Live`, `Tui`, `Cli` or `Jobs` that the stdlib does not define is
  `[E1001]` at check time (it was a codegen `[E4005]`).
- **A fetched registry package is checked like your own code.** Its
  modules under `.skydeps/` were trusted and never checked, so a package
  that bound a kernel with `Ffi.kernel` and a wrong annotation, or that
  used a Go FFI `Result` as its payload, passed `sky check` and panicked at
  run time. `sky check`, `sky build` and `sky test` now parse-check and
  type-check every package module, report an error under the package
  file (`.skydeps/<slug>/src/Evil/Probe.sky:8:5`), and give a package no
  `Sky.Ffi` at all: a package is pure Sky and ships no Go kernel. A
  package that does not type-check under this compiler now fails the
  build that uses it (`docs/tooling/cli.md`).

- **`Crypto.aesGcmEncrypt` and `Crypto.chacha20Encrypt` return
  `Task Error String`, not `Result Error String`.** Each draws a random
  nonce, which is an effect, so it now sits inside the effect system like
  `randomBytes`: building the value no longer encrypts, and running the Task
  twice gives two ciphertexts. Decrypt stays a pure `Result`. The new
  `Crypto.xchachaSeal` follows the same rule. See Migration below.

### Migration

The one-page guide with every change, old code and new code, is
`docs/migration/v0.27.md`. The notes below give the longer form of some
entries.

- **An `init` that reads its seed.** Write `init : () -> ( Model, Cmd Msg )`
  (or leave the seed unused, `init _ = …`). Read the request with
  `App.withRequest`, and the route with `App.withRoutes` /
  `App.withOnNavigate`. An annotation of the app value with a seed variable
  (`app : App.App HasFallback a Page Model Msg key`) names `()` instead
  (`App.App HasFallback () Page Model Msg key`).
- **An Android app that calls `Native.notify` declares the notification
  permission.** Add `|> Bundle.withPermission Bundle.Notifications` to the
  app's `bundle`. iOS needs nothing. `Native.notify` keeps its type
  (`String -> String -> Task Error ()`); a caller that treated `Ok` as "shown"
  is now right on Android 13 and later, and should handle
  `Err PermissionDenied` for a user who refuses.

- **A `Std.App` web app without a port setting now binds `sky.toml`'s
  port (8000 by default), not 8080.** To keep 8080, set `[live] port = 8080`
  in `sky.toml`, or `App.withConfig (App.WebConfig { App.webDefaults | port = 8080 })`.
  `SKY_LIVE_PORT` still overrides both.

- **AEAD encrypt is a Task.** In a `Task` chain, use the function directly.
  Where you need a `Result` (a pure helper, a test), run it:

  ```elm
  -- before
  case Crypto.aesGcmEncrypt key "payload" of
      Ok sealed -> …

  -- after (in a Task chain)
  Crypto.aesGcmEncrypt key "payload"
      |> Task.andThen (\sealed -> …)

  -- after (where a Result is needed)
  case Task.run (Crypto.aesGcmEncrypt key "payload") of
      Ok sealed -> …
  ```

  For new code prefer `Crypto.xchachaSeal key plaintext` (XChaCha20-Poly1305,
  24-byte random nonce) and `Crypto.xchachaOpen key sealed`. The output format
  of all three is the same shape, `base64(nonce || ciphertext || tag)`, but the
  ciphers are not interchangeable: open a value with the function that sealed
  it.

- **A Go FFI call used as its payload:** handle the `Result` where you call
  it. Before:

  ```elm
  newId =
      Uuid.newString ()          -- used as a String below

  greeting =
      "id: " ++ newId
  ```

  After, pick one:

  ```elm
  greeting =
      case Uuid.newString () of
          Ok id ->
              "id: " ++ id

          Err e ->
              "no id: " ++ errorToString e

  -- or keep a default
  newId =
      Result.withDefault "anonymous" (Uuid.newString ())

  -- or chain several calls
  result =
      Uuid.newString () |> Result.andThen (\id -> Store.insert id)
  ```

- **`Ffi.callPure "name" args` in application code:** `sky add` the Go
  package and call its binding, which returns `Result Error a`.

- **`Ffi.kernel "Module_name"` in application code:** call the stdlib
  function that wraps the kernel, usually `Module.name` (`Ffi.kernel
  "Middleware_withCors"` becomes `Sky.Http.Middleware.withCors`). The
  `[E1011]` hint names it when the stdlib has one.

- **Stop keying your own data by the session cookie.** Code such as
  `Dict.get "sky_sid" req.cookies` now reads a value that changes every time
  the signed-in user changes, and reads nothing over HTTPS (the name is
  `__Host-sky_sid`). Use the stable per-session key instead: the new
  `sessionKey` field of a raw Sky.Live `init` request seed, or
  `Cmd.perform (Live.sessionKey ()) GotKey` from anywhere in the session
  (`Live.sessionKey : () -> Task Error String`). It stays the same for the
  whole life of the server-side session, across every rotation.
- **A load balancer that hashes the `sky_sid` cookie for affinity** must also
  hash `__Host-sky_sid` on HTTPS, and moves a session once at sign-in (safe
  with the shared store that multi-replica already requires). A proxy-issued
  affinity cookie (Caddy `lb_policy cookie`) avoids both.
- **Sign-out / "start over":** use the new `Live.endSession : () -> Task
  Error ()`. It deletes the session's server state, durable snapshot and
  binding; its tabs reload into a fresh session. The documented
  `Cookie.expire "sky_sid"` pattern never worked (the cookie is HttpOnly)
  and is removed from the docs.
- **`App.DurableWiring` has a new `discard` field** (`String -> Task Error
  ()`, built by `App.withDurable` from the new `Durable.deleteSnapshot`). Code
  that builds a `DurableWiring` record by hand must add it.

- **Sky.Spa behind a Host-rewriting proxy or a tunnel:** set
  `SKY_PUBLIC_URL=https://app.example.com` (a comma-separated list for
  several). Caddy and nginx with `proxy_set_header Host $host` keep the
  Host and need nothing.
- **A per-room or per-page push topic:** key it on a session field
  (`"user:" ++ session.userId`), or name it in `subscriptions` from `init`'s
  model, so the server-side check can see it.
- **A route that relied on `Server.api "GET /x"` to exempt `POST /x`:** add
  its own `Server.api "POST /x"` (Bearer / HMAC clients), or make it a
  `Server.rpc "POST /x"` route when it authenticates with the browser's
  session cookie.
- **Dev behind a proxy name, on Codespaces, or through a LAN name:** a dev
  server on loopback answers only `localhost`-style names. Set
  `SKY_ALLOWED_HOSTS=app.test` (or `'*.app.github.dev'`) for the name the
  browser uses. The 403 body names the variable.
- **A dev WebSocket client on a non-loopback origin** (a front end served
  from another host name) needs `Ws.withOriginPatterns [ "front.test" ]` or
  that host in `SKY_ALLOWED_HOSTS`.
- **A deploy without `ENV` no longer accepts WebSocket upgrades from any
  origin.** Set `ENV=production` and `Ws.withOriginPatterns`, which
  production has always required.
- **`Ui.text` outside a paragraph is now its own wrapping box** (see
  Changed). To keep a label on one line, write `Ui.textNoWrap "label"`. To
  flow several texts as one line of prose, put them in a `Ui.paragraph`. A
  test or a CSS selector that matched the old bare text node directly under
  its parent now finds it inside `<span style="overflow-wrap: break-word;">`.

### Known limits in this release

- **Process tree.** On every platform, a descendant that clears its
  environment, leaves the session and double-forks is not ended by
  `Process.close`, the end of a session, `App.stop` or program exit. On the
  BSDs close ends the child's process group only. Nothing is gained by it: the
  process runs as the same user, with no new privilege.
- **Go interface parameters.** The checker refuses a Sky value for a Go
  interface parameter (`[E2013]`) in a direct call, a binding bound to a name
  or passed as a value, and an unannotated helper. An ANNOTATED generic helper
  (`send : a -> Result Error ()`) hides the value's type behind its variable,
  so the check happens at run time: the boundary returns an `Err` for a Sky
  runtime value and for a non-Go shape (doc 14 §9.7).
- **Documentation debt.** `rust/crates/project/src/doc_summary_debt.txt` lists
  767 older exported stdlib values whose doc comment has no summary line. It
  is a ratchet that only shrinks; every value new in v0.27.0 is documented.
- **`Std.Crypto.Cpace` is EXPERIMENTAL: awaiting external review** (stated in its module
  docs, `sky doc` and `docs/stdlib.md`). Its API may change in a later release,
  and it must not protect production data before that review.
- **New features have checked doc examples, not new `examples/` projects.**
  Widget islands, `Std.Ui.Canvas`, `Std.Ui.Terminal` with `Process.withPty`,
  the header session transport, `App.serve` and client crypto each have a
  full `module Main` example in their docs, which `scripts/doc-examples.sh`
  type-checks on every release.

### Changed

- **`compare` is total on Float and orders custom types by declaration.**
  `compare` orders -Inf < … < +Inf < NaN, and `compare nan nan` is `EQ`;
  `==`, `<`, `>`, `<=` and `>=` stay IEEE (`False` with a NaN operand).
  `compare`, `List.sort`, `List.sortBy`, `Math.min`, `Math.max` and `Set`
  order a custom type by constructor declaration order, then the arguments,
  and a record by field name (`Just _` before `Nothing`, `Ok _` before
  `Err _`, `False` before `True`); `Set.toList` is ascending. `List.sort`,
  `List.sortBy`, `Math.min` / `max` and the `Set` functions spell
  `comparable` in their signatures.
- **The loopback Host guard applies only outside production.** A production
  process on loopback behind a local proxy (`ENV=production
  SKY_HOST=127.0.0.1`) answers the proxied public Host again. Outside
  production the hosts in `SKY_PUBLIC_URL` (a comma list) are admitted as
  well as `SKY_ALLOWED_HOSTS`, and the 403 names every way in.
- **The Sky.Spa session cookie is `sky_spa`** (it shared `sky_sid` with
  Sky.Live). A browser's existing cookie moves over on its next request.
- **An out-of-range integer across the Go FFI is an `Err`**: a `uint64` above
  Int, an Int for a `uint8` or `int32` parameter, a callback argument. It was
  wrapped or truncated.
- **A Sky runtime value given to a Go interface parameter is an `Err`.** A
  `Secret`, a `Std.Sync` handle, a `Maybe`, a key type or a Noise / CPace
  state that reaches a Go interface slot through an annotated generic helper
  used to pass whenever it implemented the interface (`Secret` is a
  `fmt.Stringer`). The boundary now refuses it; String, Int, Float and Bool
  still convert.
  [#ffi-sky-value-to-a-go-interface](docs/migration/v0.27.md#ffi-sky-value-to-a-go-interface)
- **`Process.close`, the end of a session, `App.stop` and program exit end
  the child's process tree on Linux and macOS**, including a shell's
  background jobs. A process spawned without `withClearEnv` has
  `SKYPROC_TREE` in its environment (a random value that close uses to find
  its descendants). Two limits remain on every platform: a descendant that
  clears its environment, leaves the session (`setsid`) and double-forks (a
  deliberate daemon) cannot be told apart from any other process of the same
  user, so it is not ended; and on the BSDs, which this sweep cannot list,
  close ends the child's process group only. See "Known limits" below.
- **`aesKeyFromPassword` / `chachaKeyFromPassword`**: output unchanged, now
  pinned by an independent PBKDF2 vector; a salt under 16 bytes logs a
  warning once.
- **Sky.Spa nested handlers**: an inner and an outer `onClick` both run, as
  before, and the outer one carries the Msg of the view that was clicked, as
  on Sky.Live.
- **`[E1012]`** names a stdlib export that is new since v0.26.1 and shows
  both fixes.
- **`sky verify` in a project that has an `examples/` directory verifies the
  project** (fmt, check, tests). Only the Sky compiler repository sweeps the
  examples.
- **`sky add`, `remove`, `install` and `update` act on the nearest project**
  at or above the working directory, and refuse outside a project (they
  wrote a `sky.toml` into the working directory).
- **`sky test --format json` also writes the `SKY_TEST_JSON=<path>` report.**
  In `--format json`, a failure the command reported only on stderr carries
  that text as its diagnostic, a non-UTF-8 source file is named, parse
  errors are capped at 50 per file, and an internal panic still ends the
  stream with an error and the summary.
- **`sky init`** writes a `sky fmt`-clean scaffold with no legacy runtime
  keys in `sky.toml`, and `sky doctor` checks `SKY_AUTH_TOKEN_SECRET` only
  for a project that imports `Std.Auth`.
- **`sky doc`** shows the summary of a value documented with a plain `--` or
  `{-| -}` block, and union and opaque types with their type parameters
  (`type Ref a`).
- **A dependency's `native/<platform>` code is named in the build output**,
  and a local Sky path dependency's `native/` directory is used like a
  registry package's. A TestFlight `--ipa` must carry the project's
  `Bundle.withId` and `Bundle.withBuild`; the App Store Connect key is linked,
  never copied, into a private temporary directory.
- **`sky db migrate --gen` never creates, alters or drops a `sky_*` table.**
- **`sky package`**: `--upload` / `--ipa` with no value is a usage error.
  `sky fuzz --help` exits 0. `sky doc --api` outside a project refuses.
- **A dependency version `"0.1.3"` resolves to the tag `v0.1.3`**, and a
  version with no tag names the fix. `sky check` in a library (no entry)
  checks every module.
- **CI**: `scripts/nav-e2e.sh` runs in `gate-web` and the nightly,
  `scripts/example-e2e.sh` in the new `gate-example-e2e` release job, and
  every e2e script checks its tools with `require_tool`.

- **Recursion through `Task.andThen` no longer grows the Go stack (the Task
  trampoline).** A Task used to be a Go thunk, and each `andThen` forced its
  continuation's task inside its own Go frame, so
  `step n = work |> Task.andThen (\_ -> step (n + 1))` died at about two
  million steps with Go's fatal `stack overflow` (no error handler saw it, the
  process exited). A Task is now data: `rt.SkyTask[E, A]` holds an immutable
  task node, and one interpreter (`forceTask`,
  `runtime-go/rt/task_trampoline.go`) runs every Task with its own heap frame
  stack. It pops an `andThen` (or an `onError`) before it runs the task the
  continuation returns, so recursion through either runs at a constant stack:
  two million steps finish under a 1 MB stack cap. `Task.map`,
  `Task.mapError` and `Task.andThenResult` are frames of the same loop, and
  `Task.sequence` is folded by it. `rt.TaskCoerceT` between instantiations now
  copies one pointer and allocates nothing, so `Task.forever` and a recursive
  service loop hold a constant heap (10 s soak, 1.2 x 10^8 iterations, no
  growth). Measured on an M1 (`go test ./rt/ -run '^$' -bench BenchmarkTask
  -benchmem`): 10^5 `andThen` recursion steps 29.4 ms, 1,099,494 allocs →
  7.6 ms, 399,746 allocs; 10^6 steps fatal → 76 ms; `Task.loop` 10^6 127 ms
  → 109 ms; `Task.sequence` of 10^5 2.65 ms, 100,450 allocs → 0.57 ms, 110
  allocs. Behaviour is otherwise unchanged (effect order, short-circuit,
  `sequence` stopping at the first `Err`, `lazy` re-running per force). Two
  things change on purpose: a function with parameters forced as a Task, a
  Task applied to arguments, and a Task handed to `Task.lazy` as its thunk now
  fail as a classified `CoerceFailure` panic instead of passing the unforced
  value on; and a kernel thunk that returns a Result of a non-`any`
  instantiation is read as that Result (it used to be wrapped inside `Ok`).
  `Task.loop` stays the clearest form for a loop with explicit state. A
  recursive call that is NOT behind a continuation
  (`step (n - 1) |> Task.map f`) is still evaluated while the task is built,
  like any strict recursion. (`runtime-go/rt/task_trampoline.go`; tests
  `task_trampoline_test.go`, `rust/crates/sky/tests/task_trampoline_flow.rs`,
  three new `TaskLoopConformanceTest` cases; plan and review record
  `docs/history/v0.27/phase7-plan.md`.)
- **A `case` on a typed Result or Maybe reads its payload without a runtime
  narrowing.** `case parse s of Ok n -> … ; Err e -> …` emitted
  `rt.AsInt(_subj.OkValue)` and `rt.Coerce[Sky_Core_Error_Error](_subj.ErrValue)`
  even when the subject was an `rt.SkyResult[Sky_Core_Error_Error, int]`, so
  the field was boxed into `any` and asserted straight back. The payload is
  now read at its own Go type (doc 14 origin R8, lever §5.2). The coerce-floor
  census falls from 13,063 to 12,171 `narrow` tokens (52 of 75 projects
  tightened, none raised); it
  also removes the +32 Phase 3 had to bless for this shape. The embedded Sky
  Console is regenerated. (`rust/crates/lower/src/lower.rs` `bind_field_pat`;
  test `rust/crates/sky/tests/typed_result_payload_pattern.rs`.)

- **`Ui.text` wraps like a text box outside a paragraph (elm-ui style).**
  Before, it was a bare HTML text node wherever it sat. Two adjacent text
  nodes are ONE run to the browser, so in a `Ui.column`,
  `[ Ui.text "first", Ui.text "second" ]` showed `firstsecond` on one line;
  and the terminal renderer cut a long text at the edge of its box. Now,
  outside a paragraph, a text renders as its own
  `<span style="overflow-wrap: break-word;">`: a column shows one text per
  line, and a text wraps at word boundaries within the width it is given (a
  word longer than the line breaks instead of overflowing, and a short word
  such as a price in a fixed-width item of a crowded row is never broken). Sky.Live,
  Sky.Spa and the desktop window render the same markup. The terminal
  renderer (Sky.Tui) wraps the text at the cell width, and texts in a row
  share the width the other children leave. Inside a `Ui.paragraph` nothing
  changed: texts stay inline and flow together. `Ui.text ""` still renders
  nothing. New: `Ui.textNoWrap` for a text that stays on one line. The
  embedded Sky Console is regenerated. (`sky-stdlib/Std/Ui.sky`
  `renderText`, `runtime-go/rt/tui_ui.go` `tuiTextBox`; tests
  `UiTextWrapConformanceTest`, `tui_text_wrap_test.go`,
  `scripts/ui-canvas-terminal-e2e.sh`.)

### Added

- **`App.withName "<name>"`** names the session namespace of an app started
  with `App.serve`.
- **`Crypto.keyFromPasswordStrong { iterations, salt } password : Task
  Error Secret`**: PBKDF2-HMAC-SHA256 with at least 600 000 iterations and a
  16-byte salt, enforced.
- **`Std.Spa.serverRoute : String -> Route`**: a server path registered
  beside the client routes. A link to it is a full navigation even when a
  client route also matches it.
- **`Server.addCookie : Cookie -> Response -> Response`.**
- **`Std.Codec.dict : Codec comparable -> Codec v -> Codec (Dict comparable
  v)`**: a JSON array of `[key, value]` pairs. A Sky.Spa model or message
  field of type `Dict k v` crosses the wire with no hand-written codec.
- **Bounded type variables** (`comparable`, `number`, `appendable`,
  `encodable`) survive generalisation, so a helper's signature can state the
  bound its body needs.
- **New error codes**: `[E1016]` recursive type alias
  (`docs/errors/E1016-recursive-type-alias.md`), `[E2012]` value restriction,
  `[E2013]` a Sky value passed where a Go interface is required.
- **The first run of a new `sky` version prints, once, "Sky upgraded X ->
  Y"**, the silent changes and the link to `docs/migration/v0.27.md` (on
  stderr when stderr is a terminal; a `notice` record in `--format json`). A
  run in a script, CI or a pipe neither prints nor records it, so a person
  still sees it once. `sky upgrade` prints the guide link after it succeeds.
- **Every loud v0.27.0 break ends with its migration anchor**
  (`see docs/migration/v0.27.md#<anchor>`): the Go FFI `Result`, `[E1011]`,
  `init` taking `()`, the `Spa.rpc` body, the `WebOpts` / `WebSocketServerCfg`
  / `DurableWiring` literals, native permissions, registry packages and the
  Sky.Spa split refusals.
- **`sky init` writes a `.dockerignore`.**

- **`Std.Nav`: move the address bar from `update`.** `Nav.pushUrl` /
  `Nav.replaceUrl : String -> Cmd msg` and `Nav.clearFragment : Cmd msg`
  change the URL with the History API and no page reload. A path or query
  change routes like an in-app link (the routes, then `withOnNavigate`,
  once); a fragment-only change moves no page and reaches `Sub.onFragment`.
  Only a reference on the app's own site is followed (`/path`, `?query`,
  `#fragment`); anything else is refused with the classified error
  `NavRejectedUrl`. Sky.Live sends a `nav` frame to the tab whose action
  caused the update (kept for a tab that has not connected yet), which
  fetches the page like a `sky-nav` link; Sky.Spa applies it in wasm; in a
  Sky.Spa server arm the client runs the navigation when it sends the
  request, and a navigation the split cannot isolate is a build error. A
  terminal target ignores it. (`sky-stdlib/Std/Nav.sky`,
  `runtime-go/rt/nav.go`, `live_nav_delivery.go`, `live_wasm.go`,
  `live_client_asset.go`; tests `nav_test.go`, `nav_client_test.go`, the
  `spa_split_flow.rs` `a_server_arm_navigation_*` tests and
  `scripts/nav-e2e.sh`, Chrome and WebKit under `SKY_CSP=strict`.)

- **`Std.Sync`: a `Ref`, a `Mutex` and a bounded `Queue` for Task
  programs.** Several Tasks that run at once (`Task.parallel`, `Task.spawn`,
  concurrent handlers) had no lock, queue or compare-and-swap to share a
  counter, a cache or a work queue. `Ref a` has `get` / `set` / atomic
  `update` / `compareAndSwap`; `withLock : Mutex -> Task e a -> Task e a`
  releases the mutex however the task ends; `Queue a` has `push` (waits
  while full), `pop` (waits; `Nothing` once closed and empty), `popWithin ms`
  (`Err Timeout`), `close` and `size`. Every operation is a Task. Pure code
  needs none of it. The values are process-local (not in a Sky.Live model, not
  across replicas) and run on the server in a Sky.Spa app
  (`runtime-go/rt/sync_kernel.go`, `sky-stdlib/Std/Sync.sky`,
  `docs/stdlib.md` "Std.Sync"; `go test -race` in `sync_kernel_test.go`,
  conformance `SyncFileConformanceTest.sky`).
- **`Sky.Core.File`: metadata, links and a confinement check.**
  `stat` / `lstat : String -> Task Error FileInfo` (`kind` = `File` /
  `Directory` / `Symlink` / `Other`, `size`, `modified` in Unix milliseconds,
  `mode`), `realPath`, `readLink`, `chmod : Int -> String -> Task Error ()`,
  `permissions 6 4 4` (Sky has no octal literal), and
  `resolveWithin root path`, which follows every symlink and `..` and returns
  the path only when it stays inside `root` (`Err PermissionDenied`
  otherwise, and the last components may not exist yet). A downstream project
  kept a Go package only because a Sky port could let a symlink lead a client
  out of its workspace roots. Missing paths are `NotFound`, refused ones
  `PermissionDenied` (`runtime-go/rt/file_info.go`, `file_info_test.go`).
- **Decided, not built: a WebCrypto secure store in a plain browser.**
  `Native.secureSet` / `secureGet` keep returning `Err Unavailable` on
  `web:app` without a native shell. A non-extractable AES-GCM key in
  IndexedDB would not protect the values: script in the page (an XSS, a
  dependency, an extension) can still call the API and read every value, and
  the browser stores the key on disk beside the ciphertext, not in an
  operating-system key store. A store under the same name would promise the
  Keychain / Keystore guarantee without giving it. The threat analysis and
  what a web app does instead (the secret on the server behind the `HttpOnly`
  session cookie) are in `docs/skyspa/client-crypto.md`.

- **Let-polymorphism.** A let-bound function, lambda or syntactic value is
  now generalised, so one local helper can be used at two types:
  `field name decoder = Decode.decodeString (Decode.field name decoder) raw`
  works with `Decode.int` and `Decode.string`, and `twice x = ( x, x )` with
  `"a"` and `2`. Before, a let binding was monomorphic and the second use was
  `[E2001] type mismatch: Int vs String`, although
  `docs/language/types.md` promised full HM with generalisation. Sky keeps
  ML's value restriction: an application (`r = Task.run t`,
  `d = identity []`) stays monomorphic (doc 06 "Let-generalisation" gives the
  reason). A helper used at one type still compiles to the same typed Go; one
  used at two types compiles once, erased, like a polymorphic top-level
  function (`ty/tests/let_generalisation.rs`,
  `let_application_not_generalised.sky`).
- **`Module.value.field`.** `Shape.origin.x` reads the field `x` of the value
  `Shape.origin`. It was read as one name and failed
  `[E1001] Undefined name: Shape.origin.x`. A qualified path now ends at its
  first lower-case segment and the rest is field access, as in Elm
  (`qualified_value_then_field_is_field_access`).
- **Sky.Spa: several server RPCs in flight together.** Independent server
  Msgs no longer queue behind each other: an async RPC is sent when its Msg
  runs, and results run in the order they arrive. Two 1.5 s calls answer in
  about 1.5 s (`scripts/spa-rpc-order-e2e.sh`, Chromium and WebKit).
- **Sky.Spa: the client holds its own WebSocket.** `Sky.Core.WebSocket`
  (`connect`, `send`, `sendBinary`, `receive`, `receiveWithin`,
  `forEachMessage`, `close`, `closeWithCode` and the `onOpen` / `onMessage` /
  `onClose` / `onError` Subs) runs in the wasm client over the browser
  WebSocket API (`runtime-go/rt/websocket_wasm.go`), and the split classifies it
  as a client effect. `connect "/ws"` is same-origin (`ws:`/`wss:` after the
  page), so it passes a strict `connect-src 'self'`; serve it with
  `App.api "GET /ws"` and `Ws.upgrade`. A browser socket cannot send request
  headers or close with a code other than `Normal` / `Custom 3000-4999`; both
  are an `Err`, not ignored. Text and binary frames through a Sub-read and a
  Task-read socket are proven in Chromium and WebKit under `SKY_CSP=strict`
  (`scripts/spa-websocket-e2e.sh`).

- **`Sub.onFragment : (String -> msg) -> Sub msg`: the URL fragment on
  every web target.** The text after `#` reaches `update` when the page loads
  with one and on every `hashchange` (a link to `#section`, Back, a script);
  a removed fragment arrives as `""`. A browser never sends the fragment to
  the server, so the client reports it: Sky.Live's browser client posts it as
  the `__skyFragment` event, which the server delivers only to the app's
  `Sub.onFragment` leaf (a no-op without one), and the Sky.Spa wasm client
  reads `location.hash` itself. `Std.App` passes it through on `web`,
  `web:app`, desktop and mobile; a terminal app has no URL and the leaf does
  nothing there. (`runtime-go/rt/sub_fragment.go`, `live.go`,
  `live_client_asset.go`, `live_wasm.go`; tests `sub_fragment_test.go`,
  `live_fragment_test.go`, `spa_split_flow.rs`
  `the_url_fragment_reaches_update_on_live_and_builds_for_every_target`.)
- **Sky.Spa: keys on the device with `App.withClientCrypto` /
  `Spa.withClientCrypto`.** By default the split runs every Std.Crypto
  function that holds a secret key on the server. An app whose device must
  hold its own end of an end-to-end encrypted session now opts in: the
  key-holding members of `Noise`, `Cpace`, `Kx`, `Sign` and `Kdf` run in the
  wasm client (keys from `crypto.getRandomValues`), and the build refuses
  every flow that would move a key to the server: a key on any wire (RPC
  field, server Msg, follow-up, session projection, whatever codec the
  project declares), a branch that mixes a key operation with a server
  effect, a key operation in `init` / `withOnNavigate` / `withRequest` (they
  also run on the server for the first paint), and a key-holding model field
  that is not a top-level `Maybe`. A `Maybe` key field is written as
  `Nothing` in the first-paint model and the saved model, so neither the page
  HTML nor localStorage carries it. The marker is found by definition and
  must be reachable from `main`; without it the split is unchanged. Threat
  model (any script in the page can read a client key; use the strict CSP and
  `Native.secureSet` on native shells) in `docs/skyspa/client-crypto.md`.
  (`rust/crates/project/src/spa_partition.rs` `CLIENT_CRYPTO_MEMBERS`,
  `detect_client_crypto`, `client_crypto_refusals`; `spa_split.rs`
  `device_key_in`, `device_only_fields`; tests: partition unit tests,
  `project/tests/spa_client_crypto.rs`, `spa_split_flow.rs`
  `client_crypto_std_app_builds_and_leaves_keys_out_of_the_first_paint`, and
  `runtime-go/rt/noise_wasm_interop_test.go`, a Noise IK handshake between
  the Go wasm build under Node.js and a native Go responder.)
- **`Json.Decode.decodeValue : Decoder a -> Value -> Result Error a`.** Runs
  a decoder on a `Value` already in memory (a `Decode.value` sub-document, a
  `Json.Encode` tree, an `Encode.raw` document) without writing text. Pure.
  It gives the same answer as `decodeString d (Encode.encode 0 v)`: an
  `Encode.int` is a number `int` accepts, a key an `Encode.object` gives
  twice keeps its last value. (`runtime-go/rt/stdlib_extra.go`
  `JsonDec_decodeValue`, `json_decode_value_test.go`, Json conformance.)
- **Decision: `Json.Decode.value` does not keep object key order, and this is
  now documented.** A decoded object is a Go map, and `Encode.encode` writes
  its keys sorted byte-wise at every depth (`{"b":1,"a":2}` comes back as
  `{"a":2,"b":1}`); whitespace is not kept either. Keeping the source order
  needs an order-carrying object node from the parser, which every decoder
  then reads. Measured against the current parse with a token-driven parser
  (the way `encoding/json` reports key order): 3.4x the time and 2.5x the
  bytes on a 5-record document, 5.7x the time and 2.3x the bytes on 5,000
  records, on every `decodeString` (every JSON request body), to serve only
  the value-to-encode round trip. `Json.Encode.raw` keeps a document
  byte-for-byte and is the path for text whose exact bytes matter (a signed
  payload). `Encode.object` keeps the order given, as before.
- **Base32 in `Sky.Core.Encoding` (RFC 4648).** `base32Encode` /
  `base32Decode` (standard alphabet, padded), `base32EncodeNoPad` /
  `base32DecodeNoPad` (no `=`, the TOTP-secret form) and `base32HexEncode` /
  `base32HexDecode` (the extended-hex alphabet). The decoders accept only the
  canonical text of some bytes: lower case, a line break, the wrong padding
  or non-zero unused bits in the last symbol are an `Err` (Go's
  `encoding/base32` alone skips line breaks and ignores those bits, so two
  texts decoded to the same bytes). Tested with the RFC 4648 §10 vectors of
  both alphabets. (`runtime-go/rt/encoding_base32.go`,
  `encoding_base32_test.go`, Encoding conformance.)
- **`Std.Crypto.Noise`: the `Noise_IK_25519_ChaChaPoly_BLAKE2s` suite.**
  `Noise.initiatorWith` / `Noise.responderWith` take a typed
  `Suite` (`Sha256` | `Blake2s`); `initiator` / `responder` stay SHA256.
  `Noise.protocolName` names a suite. Tested against the four cacophony IK
  BLAKE2s vectors (the same `flynn/noise` v1.1.0 `vectors.txt` as the SHA256
  ones), a kernel round trip, and a SHA256/BLAKE2s mismatch that fails the
  handshake. (`runtime-go/rt/noise.go`, `noise_test.go`, Noise conformance.)
- **`Std.Ui.Canvas`: typed 2D scenes.** `Canvas.scene { width, height, label }
  shapes` draws rectangles, circles, ellipses, lines, polylines, polygons,
  paths from typed commands (`MoveTo`, `LineTo`, `QuadTo`, `CubicTo`,
  `ArcTo`, `Close`), text and groups, with fill, stroke, stroke width,
  opacity, font size, text anchors and transforms (translate, rotate,
  scale, in order). `onClick` gives a message; `onPointerDown`,
  `onPointerMove` (coalesced to one per animation frame) and
  `onPointerUp` give a typed `Point` in scene units, whatever size the
  scene is drawn at; `sceneWith` puts events on the whole scene. `label` is
  required and is the scene's accessible name. Sky.Live (and `--target
  desktop`) draws the scene as server-rendered inline SVG diffed like any
  element. The Sky.Spa client (`web:app` and the native shells) draws it on
  a batched `<canvas>`: the scene is a draw list the page's painter decodes
  in one call and draws in one pass per animation frame, a frame where a
  few shapes changed redraws only the region they cover, the backing store
  follows `devicePixelRatio`, pointer events are hit-tested against the
  painter's scene index (box, then path fill and stroke) and reach the
  shape and its groups as in SVG, and the canvas has `role="img"`, the
  label and a text alternative (`aria-describedby`: the label and the
  scene's texts). Sky.Tui rasterises the scene into Braille cells.
  (`sky-stdlib/Std/Ui/Canvas.sky`, `runtime-go/rt/scene_client.go`,
  `scene_canvas.go`, `scene_canvas_wasm.go`, `dom_render_wasm.go`,
  `runtime-go/rt/tui_scene.go`.)
- **`Std.Ui.Canvas` backends, measured** (`docs/perf/runs/canvas-20260930/`,
  method, raw JSON and figures there). Scenes of 10, 100, 1,000, 5,000 and
  20,000 mixed shapes (rectangles, circles, paths, texts), headed Chrome and
  WebKit at devicePixelRatio 2 under `SKY_CSP=strict`: static render,
  per-frame time with a few shapes moving and with every shape moving, click
  latency, hit-test time and memory, for SVG on Sky.Live and Sky.Spa and the
  canvas on Sky.Spa. No size is faster as SVG on Sky.Spa (10 and 100 shapes
  tie); from 1,000 shapes the canvas renders a scene 2.1 to 2.6 times
  faster, moves every shape 1.6 to 5.9 times faster (20,000 shapes: 896 ms
  against 3,714 ms a frame in Chrome, 775 against 4,578 ms in WebKit) and
  hit-tests 2.5 to 15 times faster, with 45 DOM elements whatever the size.
  So Sky.Spa draws every scene on the canvas (no size threshold) and
  Sky.Live, server-rendered, keeps SVG. On Sky.Spa a frame of a large scene
  is still `view` and the diff in wasm (about 190 ms at 5,000 shapes on
  either backend); Sky.Live does that work on the server (35 ms).
- **Sky.Live and the desktop window: adding many SVG children was quadratic
  in WebKit.** The clients parsed each new child of an `<svg>` through its
  own `Range`, and WebKit updates every live `Range` on each later DOM
  change: a patch adding 5,000 shapes took 93 s in WebKit (1,000: 315 ms).
  Both clients now parse through a detached element of the container's own
  kind: 5,000 shapes render in 138 ms in WebKit, and 20,000 in 395 ms in
  Chrome (was 3,096 ms). (`runtime-go/rt/live_client_asset.go`,
  `webview.go`; a WebKit case in `scripts/ui-canvas-terminal-e2e.sh` that
  fails at 10 s on the old client.)
- **`Std.Ui.Terminal`: an interactive terminal element bound to a PTY
  process.** `Terminal.init id`, `Terminal.attach toMsg process`,
  `Terminal.update toMsg msg` and `Terminal.view toMsg terminal attrs` wire a
  `Process.withPty` child to a built-in widget island (no script to load,
  strict-CSP clean). The terminal is emulated on the server: from the first
  `Process.screen` call the runtime runs every output byte through a VT100 /
  xterm screen as the process writes it (cursor movement, erase, insert and
  delete, scroll regions, the alternate screen, 16 / 256 / true colours in
  `;` and `:` forms, UTF-8 across reads, wide characters and combining marks,
  DEC line drawing, titles, the bell, and DSR / DA replies to the program).
  `Process.screen` returns screen-diff frames: scroll ops (a region moved by
  N rows, and which lines went to the scrollback), changed row spans as runs
  with their colours, the cursor, the title, the modes and the bell. Frames
  are at least 16 ms apart, so a flood of output is one frame per paint at
  most. The widget draws them on a `<canvas>`: one draw pass per animation
  frame over the rows that changed, batched `fillRect` / `fillText` per run.
  A transparent text layer over the canvas keeps mouse selection, copy and
  screen readers working, a polite live region announces new rows, and the
  mouse wheel scrolls the scrollback (1000 lines). A remount (a reload, a
  navigation back) is repainted by one frame from the current screen and
  its scrollback, not by replaying output bytes; every frame names the frame
  it applies on top of, so a widget that lost one on the way asks for the
  repaint, and a check frame after each burst finds a lost last frame
  within a second. Key presses and pastes go to `Process.write` (bracketed
  paste and cursor-keys modes honoured); the widget's measured size goes to
  `Process.resize`, which resizes the server screen first. Sky.Live and the
  desktop window; a Sky.Spa build (`web:app`, native client targets) refuses
  a program that uses it, naming the reason. (`sky-stdlib/Std/Ui/
  Terminal.sky`, `runtime-go/rt/term_screen.go`, `term_frame.go`,
  `process_screen.go`, `island_terminal.go`,
  `rust/crates/project/src/spa_partition.rs`.)
- **`Std.Ui.Terminal` design decisions, measured**
  (`docs/perf/runs/terminal-20260928/`, method and figures there). The first
  cut of this module rendered DOM `<span>` rows from the raw output sent as
  base64 over SSE. Measured against it on four workloads (`yes` 4 MiB,
  `seq 1 200000`, 300 `clear; ls -la` redraws, a 120 x 40 per-cell colour
  stress): the byte stream lost its last SSE frames under a flood (a full
  per-session SSE buffer drops island commands, and the widget had no way to
  notice), so after `yes` the terminal stopped short of the end; the DOM
  renderer spent 2.2 s of main thread on the `yes` stream and missed 83 of
  91 animation frames on the colour stress. The canvas renderer on server
  frames takes 34 ms from first frame to last paint on the same `yes` and
  misses 6 of 92 frames on the colour stress, and every flood ends on the
  right line; the wire carries 10x (`yes`), 6x (`seq`) and 52x (redraw) fewer
  bytes before compression. Decisions: the DOM span renderer is removed
  (the canvas was faster on every workload, and the text layer keeps
  selection, copy and screen readers and is the fallback without a 2D
  canvas); the raw-byte replay is removed (the screen is the source of
  truth, so nothing needs the bytes again); `Terminal.encodeOutput` and
  `Terminal.encodeExit` are removed with it (unreleased API).
  **Binary frames were measured and not built:** the same frames in a
  compact binary encoding, base64-encoded for SSE, are 35% smaller than JSON
  on the colour stress uncompressed, but through a gzip stream flushed per
  message (a compressing proxy on SSE) they save 4% on `yes` and are larger
  on `seq` (+21%), the redraws (+45%) and the colour stress (+2%). Under the
  10% threshold, a second (WebSocket) transport for terminal islands would
  have to be proven against the strict CSP, proxies, reconnect and the
  header-session transport for no measured saving, so frames stay JSON on
  the island SSE channel.
- **Tests:** conformance suites `UiTextWrapConformanceTest` (12) and
  `UiCanvasConformanceTest` (19: the exact SVG, the pointer markers, the
  terminal element); Go tests for the Braille cell golden, the text wrap,
  the pointer runtime (node), the canvas backend's draw list and patch
  routing and its painter in node against a recording canvas (one pass per
  frame, partial repaints, hit tests, pointer mapping, the text
  alternative, the device pixel ratio), the server terminal screen against known
  sequences and every frame applied to a model of the widget (random
  sequences, resizes and floods), the widget in node (the op model, gap
  detection, draw batching against a recording canvas, and Go-made frames
  applied by the JS model), a real shell on a PTY (remount repaint, a ring
  overflow, the check frame, resize), and the widget-command queue; a
  Sky.Spa split test; and `scripts/ui-canvas-terminal-e2e.sh` (Playwright
  under `SKY_CSP=strict`: scene pointer events on Sky.Live in Chromium and
  WebKit, the Sky.Spa canvas in Chromium and WebKit (labelled, text
  alternative, backing store at devicePixelRatio 2, shapes' pixels drawn, a
  new shape in exactly one more paint, hit tests), text wrapping, and a terminal bound to `sh` that draws `echo hi` on the canvas,
  copies a selection, runs a full-screen redraw loop within its frame
  budget, follows a resize, survives a dropped SSE connection and is
  repainted after a reload by one frame), wired into the release and nightly
  web gates.
- **Native shells: purpose strings, typed entitlements, secure storage,
  biometrics and release packaging** (`docs/skyapp/native.md`).
  - `Bundle.withUsage : Permission -> String -> Bundle -> Bundle` declares a
    permission with the text the OS shows in its prompt. Each constructor
    maps to its iOS / macOS `Info.plist` key and its Android permission; the
    table is in the guide. `withPermission` keeps a generic text, which a
    development build accepts and a release refuses (App Review rejects it).
  - `Bundle.withEntitlement` with `KeychainAccessGroup`, `AppGroup`,
    `AssociatedDomain`, `PushNotifications PushDevelopment|PushProduction` and
    `ICloudContainer`: typed Apple entitlements, validated, written into the
    signed app's `.entitlements`.
  - `Bundle.withBuild : Int -> Bundle -> Bundle` sets the store build number
    (CFBundleVersion, `android:versionCode`). It was always 1, so a second
    store upload was refused.
  - `Native.secureSet : String -> Secret -> Task Error ()`, `secureGet :
    String -> Task Error (Maybe Secret)` and `secureRemove`: the Keychain on
    iOS and macOS, an Android Keystore AES-256-GCM key on Android. With no
    native shell (a browser, a server, Windows / Linux desktop) they are
    `Err Unavailable`; there is no `localStorage` fallback. Decision: the value
    is a `Secret`, per the typed-secrets rule, so it redacts itself in every
    log path.
  - `Native.authenticate : String -> Task Error Bool`: LocalAuthentication on
    iOS and macOS, `BiometricPrompt` on Android 9+. Decision: `Ok False` is a
    biometric that did not match (a normal answer), `Err PermissionDenied` a
    cancel, `Err Unavailable` no hardware, none enrolled or locked out.
  - `sky package --release --target mobile:ios|mobile:android|desktop:mac`
    writes the store artefact to `sky-out/release/`: a signed `.ipa` built for
    devices (`SKY_IOS_SIGN_IDENTITY` + `SKY_IOS_PROVISIONING_PROFILE`, else an
    unsigned `-unsigned.ipa` with a note), a release `.apk` signed with the
    upload key (`SKY_ANDROID_KEYSTORE`, `SKY_ANDROID_KEYSTORE_PASSWORD`,
    `SKY_ANDROID_KEY_ALIAS`, optional `SKY_ANDROID_KEY_PASSWORD`) plus an
    `.aab` when `bundletool` is on PATH, and a `.app` + `.dmg`
    (`SKY_MACOS_SIGN_IDENTITY`, plus `SKY_MACOS_PROVISIONING_PROFILE` when the
    app asks for a restricted entitlement, else signed ad hoc with a note: an
    ad hoc signature leaves the restricted entitlements out and names them,
    because macOS kills an ad hoc signed app that asks for one). A release
    turns off the web inspector, and refuses, before any build: the
    development backend address or a local host, plain `http` (decision: a
    release sends its session over https only), a generic purpose string,
    missing Android signing, an iOS identity without a profile, and an
    entitlement the provisioning profile does not grant. Desktop packaging is
    macOS only (the desktop shell builds on macOS in this version).
  - `sky package --release --target mobile:ios --upload testflight` (also
    `tablet:ipad`) uploads the signed `.ipa` to App Store Connect, which makes
    it a TestFlight build. It runs Apple's `xcrun altool`: `--validate-app`
    first, then `--upload-package` only when validation passes. The API key
    comes from `SKY_ASC_KEY_ID`, `SKY_ASC_ISSUER_ID` and `SKY_ASC_KEY_PATH`
    (the `.p8`). Decision: the key file never goes on a command line; altool
    reads `AuthKey_<KEY_ID>.p8` from `API_PRIVATE_KEYS_DIR` (a private
    temporary copy when the file has another name, removed afterwards), and
    Sky never prints it. `--ipa <file>` uploads an `.ipa` packaged earlier,
    without a build. Before any build or network call it refuses, naming the
    fix: an unknown destination or a non-iOS target, no `Bundle.withId`, no
    `Bundle.withBuild` (and says it must rise for every upload), a missing key
    variable or a key path that is not a `.p8`, and a build not signed for App
    Store distribution (signing unset, so the build would be the unsigned
    `-unsigned.ipa`; an "Apple Development" identity; a profile that lists
    devices, is an enterprise profile or allows a debugger; with `--ipa`, an
    archive with no code signature or embedded profile). Apple's errors are
    printed as Apple wrote them, with the Sky fix for the common ones (build
    number already used, no app record, key not accepted, invalid profile,
    missing purpose string, missing icon), and the exit status is 1. The flow
    tests prove every path with a fake `xcrun` through the test-only
    `SKY_XCRUN`; the first real upload is the developer's, with their own key.
    Guide: `docs/skyapp/native.md` ("Upload to TestFlight"). A Play Console
    upload is not part of this: an Android build uploads its `.aab` in the
    Play Console.
  - The iOS simulator build carries its entitlements the way Xcode's does: in
    the executable's `__TEXT,__entitlements` and `__TEXT,__ents_der` sections
    (`ld -sectcreate`), with the application identifier and, when the app
    declares none, a keychain access group for its own id added, and an ad
    hoc signature with NO entitlements. The Keychain works on the simulator
    with no declared entitlement, and a declared restricted one (a keychain
    access group, an associated domain, push, iCloud) no longer stops the
    launch. Found downstream on the release branch: the first cut signed the
    simulator build ad hoc WITH the entitlements, so `simctl launch` failed
    with "No such process" (AMFI error -424, "adhoc signed but contains
    restricted entitlements"), and with none every `secureSet` / `secureGet`
    failed with Keychain status -34018. The team prefix is the one the first
    declared keychain access group carries, else `SKYSIMTEAM`; the device and
    release signing is unchanged.
  - The missing-purpose-string error names the user's own files: the line
    that calls the capability and the `bundle` binding to fix, or how to add
    one. An `App.app` entry is checked before the client entry is derived;
    the first cut reported the error from the derived project and ended with
    "the failure above is in the SYNTHESISED client entry".
  - `Native.scanCode : ScanOptions -> Task Error (Maybe ScannedCode)` scans a
    QR code or a barcode with the device camera (`CodeFormat`: `Qr`, `Aztec`,
    `DataMatrix`, `Pdf417`, `Ean8`, `Ean13`, `UpcE`, `Code39`, `Code93`,
    `Code128`, `Itf`, `Codabar`; a UPC-A code is reported as `Ean13`). iOS
    and iPadOS use VisionKit's `DataScannerViewController`; Android uses
    Camera2 and the ZXing decoder, and asks for the camera permission when
    it is not granted. `Ok Nothing` is a closed scanner, `Err
    PermissionDenied` a refused camera, `Err Unavailable` no camera scanner
    (a browser, the desktop window, a server, the iOS simulator). The build
    refuses the call without `Bundle.withUsage Bundle.Camera "…"`. Android
    dependency: ZXing core 3.5.3 (`com.google.zxing:core`, Apache License
    2.0), a plain Java jar compiled in by the shell's `javac` + `d8` build (the
    shell has no Gradle project, so ML Kit's Android archives, resources and
    native libraries are not an option). It is fetched once from Maven Central
    only for an app that calls `scanCode`, checked against its pinned SHA-256
    and cached in `~/.cache/sky/android/`. An app that ships it states the
    licence.
  - A recipe that scans a QR code (`Native.scanCode` in the native shells, a
    widget island where there is none) and draws one with `Std.Qr`
    (`docs/skyapp/native.md`, checked by `scripts/doc-examples.sh`).
  - `tablet:ipad` and `tablet:android` build the phone's native shell (the
    iOS app declares both device families; the APK has no form-factor
    split), and `sky package --release` packages them. The first cut built
    the responsive web bundle for them, so a tablet app had no secure store,
    biometric prompt or scanner.
  - Two release gates launch a probe app and read its own results back
    through its backend. `gate-native` (macOS) builds it for the iOS
    simulator as `mobile:ios` and as `tablet:ipad` with restricted
    entitlements declared, launches each on a booted simulator, and checks
    the Keychain round trip and that `Native.scanCode` and
    `Native.authenticate` answer `Err Unavailable` there; it also packages and
    verifies a signed Android release. `gate-native-android` (a Linux runner
    with KVM and an x86_64 emulator) builds it as `mobile:android` and
    `tablet:android`, launches each, and checks the Keystore round trip, the
    scanner opened and closed with Back (`Ok Nothing`), and
    `Native.authenticate` with no enrolled finger (`Err Unavailable`). The
    other `--ignored` legs skip the emulator test by name.
- **`--format json` for `sky check`, `sky build`, `sky test` and `sky fmt
  --check`.** Stdout carries only NDJSON: one LSP-shaped `diagnostic` line per
  diagnostic (`file` relative to the project root, a 0-based `range`,
  `severity`, `code`, `message`, `source`: `sky` or `go`), a `test` line per
  Sky.Test case under `sky test`, and one `summary` line, always last. Every
  line carries `"schema": 1`. Human text goes to stderr, and the exit code is
  the text mode's. To make that possible, a build's diagnostics are now
  structured values end to end (`BuildReport::diagnostics`): the text mode
  renders the same values, so the two modes cannot disagree, and the LSP maps
  a span to a range through the same function (`diagnostics::span_range`).
  `go build` errors are reported against the Go file `go` named. Lowering
  warnings and errors now carry the span of the expression being lowered (else
  the definition's name), so they have a file and range in json and a
  `src/Main.sky:11:1:` prefix in text (`lower::LowerDiag`; an unresolved name
  the resolver records carries its span too). A Sky.Spa `sky build` checks the
  app's own source before the auto-split, so an error in it is reported against
  `src/…` in both modes, and in json mode relays both split builds'
  diagnostics with a `"half": "frontend" | "backend"` key, mapped to the app's
  own file when the split copied the module unchanged. A split that refuses the
  app (`cannot auto-split: …`) is now its own diagnostic, not a pointer to
  stderr. The diagnostics that stay unlocated (whole-program or project-level
  conditions) are listed in `docs/tooling/cli.md`. Decisions taken: `schema` is on every line, not only the summary, so a streaming reader
  can check it before the end; a test case's `durationMs` is `null`, because
  Sky.Test runs every case in one pure pass with no clock between cases, and a
  made-up 0 would be wrong. (`rust/crates/sky/src/json_out.rs`,
  `rust/crates/sky/tests/json_format_flow.rs`, `docs/tooling/cli.md`.)
- **`sky add ./dir`: local path dependencies.** A directory with a `go.mod` is
  recorded as `"<module>" = { path = "../dir" }` under `["go.dependencies"]`,
  inspected for its FFI surface, and wired into the generated `go.mod` with
  `require` + `replace` on every build (the build rewrites `go.mod` each time,
  so the wiring comes from `sky.toml` and is never lost). A directory with a
  `sky.toml` or `.sky` sources is recorded under `[dependencies]` and its
  modules load from its source root. A relative path is relative to the
  project root, never the working directory; a Std.App or Sky.Spa build that
  copies the manifest into a generated project writes the path absolute.
  `sky remove` takes the name or the path, `sky install` re-inspects a Go path
  dependency, `sky update` leaves it alone with a note. A missing directory
  stops the build with an error naming it; a changed module path, or a Go
  module whose exported API changed since its surface was generated, is a
  build warning; `sky doctor` warns about a missing directory and about one
  outside the repository. The LSP loads a Sky path dependency's modules too,
  and `sky watch` rebuilds when a path dependency's sources change.
  (`rust/crates/project/src/path_deps.rs`,
  `rust/crates/sky/tests/path_deps_flow.rs`.)

- **Streaming child processes: `Process.spawn` (Sky.Core.Process).** Build a
  command with `Process.command` and `withArgs` / `withEnv` / `withClearEnv` /
  `withCwd` / `withPty { cols, rows }` / `withBufferSize`, then talk to the
  child while it runs: `readFrom` / `readWithin` (a Task) or the
  `Process.events` Sub (a TEA app), `write`, `closeStdin`, `resize` (PTY),
  `kill` (`Interrupt`, `Terminate`, `Kill`, `Hangup`), `wait`, `pid`,
  `close`. Output goes into a bounded ring per stream (1 MiB by default)
  addressed by absolute byte offsets: a slow reader never blocks the child,
  a reader can resume from any offset, and one that fell behind is told so
  (`dropped = True`). A process has one output consumer mode (Task or Sub);
  the second is refused. The child runs in its own process group, so `kill`
  reaches grandchildren; an exited child is always reaped; a child spawned
  from a Sky.Live session is closed with the session (and so on `App.stop`),
  and every child still running is killed when the program exits. A PTY is
  supported on Linux and macOS; elsewhere `spawn` with a PTY returns
  `Err Unavailable`. `Process.run` is unchanged.
- **File watching: `Std.Watch`.** `watch paths options`, then `next` (a
  Task) or the `changes` Sub, and `close`. Changes are coalesced over a
  debounce window (50 ms by default) into one batch in which each path
  appears once (`Created`, `Modified`, `Removed`, `Renamed old new`); an OS
  queue overflow or an unread backlog gives the batch `[ Overflow ]` (rescan).
  Options: `withRecursive`, `withDebounce`, `withIgnore`. Linux and macOS;
  elsewhere `Err Unavailable`.
- **`Process.events` and `Watch.changes` work in every TEA backend.** A new
  source subscription leaf runs in Sky.Live and in the single-process loops
  (Sky.Cli, Sky.Tui, Sky.Webview). When the model stops asking for it the
  runner stops reading before it releases its source, so no goroutine is
  left and no Msg arrives after the drop. A Sky.Cli app without input stays
  alive while such a subscription still runs.
- **Design decisions (unattended, safest default).** The PTY (posix_openpt,
  grantpt / unlockpt / ptsname as ioctls) and the watchers (inotify on
  Linux, kqueue on macOS) use the Go standard library only: `creack/pty` and
  `fsnotify` would add dependencies for the same system calls, and
  `fsnotify` is not a dependency of the runtime. Streams are identified by
  absolute offsets rather than by line so binary and terminal output stay
  intact. On a PTY, `closeStdin` types Ctrl-D (a terminal has no separate
  stdin to close). After `close`, a handle is forgotten: later calls on it
  return `Err InvalidInput`.

- **Crypto primitives: `Std.Crypto.Sign` (Ed25519), `Std.Crypto.Kx`
  (X25519), `Std.Crypto.Kdf` (HKDF-SHA256) and `Crypto.xchachaSeal` /
  `xchachaOpen` (XChaCha20-Poly1305).** Secret keys are opaque
  (`Sign.SecretKey`, `Kx.SecretKey`): they print `[REDACTED]` in every
  `toString`, log and JSON path, a session store refuses to save them, and
  their bytes leave only as a `Secret` (`secretKeyToBytes` /
  `secretKeyToBase64`), so the one step to a `String` is still
  `Secret.reveal`. Key import is `Result` (Err on a wrong length; an Ed25519
  public key must be a curve point). `Kx.sharedSecret` refuses a low-order
  peer key (the all-zero result) with an `Err`. `Kdf.expand` refuses a
  length outside 1..8160. Key generation and every seal are `Task`s; sign,
  verify, key agreement and HKDF are pure. `xchachaSeal` (24-byte random
  nonce) is now the recommended AEAD in the docs. Tested against RFC 8032,
  RFC 7748, RFC 5869 and draft-irtf-cfrg-xchacha vectors, with tampered,
  wrong-key, wrong-AD, bad-length and low-order cases
  (`runtime-go/rt/crypto_sign_kx.go`, `crypto_sign_kx_test.go`,
  `tests/conformance/tests/CryptoPrimitivesConformanceTest.sky`).
- **ChaCha20-Poly1305 and XChaCha20-Poly1305 with a caller-supplied
  nonce.** `Crypto.chacha20Poly1305Seal key nonce associatedData
  plaintext` (IETF, RFC 8439, 12-byte nonce) and
  `Crypto.xchacha20Poly1305Seal` (24-byte nonce) return the raw
  `ciphertext || tag`; `chacha20Poly1305Open` / `xchacha20Poly1305Open`
  reverse them. All four are pure and deterministic, for a protocol that
  fixes its own nonce (a counter, a transcript-derived nonce) or a
  published test vector. A key, nonce or input of the wrong length is
  `Err InvalidInput`, as is a failed authentication. Never use one nonce
  twice with the same key: it breaks both confidentiality and
  authenticity. The random-nonce `xchachaSeal` stays the recommended
  default. (`xchachaSealWith` / `xchachaOpenWith` are not this: they draw
  a random nonce and take only associated data.) Tested against the RFC
  8439 §2.8.2 and draft-irtf-cfrg-xchacha §A.3.1 vectors, with tampered,
  wrong-nonce, wrong-AD, wrong-key and bad-length cases. Secret-key
  operations, so the Sky.Spa split keeps them on the server.
- **`Std.Qr`: a pure QR Code encoder.** `Qr.encode level text` (byte mode,
  levels `Low` / `Medium` / `Quartile` / `High`, versions 1 to 40, mask by
  the standard's penalty rules), `size`, `isDark`, `rows`, and renderers
  `Qr.view` (an `Std.Ui` element), `Qr.toSvg` and `Qr.toTerminal`
  (half blocks in explicit black on white). Plain Go with no cgo, no
  reflection and no fmt: it builds for wasm and under TinyGo. Tested module
  by module against reference matrices from an independent encoder
  (rsc.io/qr v0.2.0, all eight masks, versions 1 to 40; the reference is a
  test fixture, not a dependency) (`runtime-go/rt/qr.go`, `qr_test.go`).
- **`Std.Crypto.Noise`: Noise_IK_25519_ChaChaPoly_SHA256.** An explicit
  `Handshake` value (`initiator` / `responder`, `writeMessage` /
  `readMessage`, `peer`, `isComplete`), then a `Transport` with a counter
  nonce per direction (`encrypt`, `decrypt`, `rekeySend`, `rekeyReceive`,
  `handshakeHash`, `transportPeer`). Decision recorded: **state values are
  single-use.** Sky values are immutable, so each step returns the next
  state; reusing an older value would reuse a ChaCha20-Poly1305 nonce, so it
  returns an `Err` instead (a shared guard updated by compare-and-swap).
  Consequence: do not keep a `Transport` in a top-level (memoised) binding
  that more than one code path uses. Passes the four IK vectors of
  flynn/noise's `vectors.txt` (cacophony format), and rekey interop vectors
  made with flynn/noise v1.1.0 (`runtime-go/rt/noise.go`, `noise_test.go`).
- **`Std.Crypto.Cpace`: the CPace PAKE, CPACE-X25519-SHA512
  (draft-irtf-cfrg-cpace-21), initiator-responder.** `start`, `respond`,
  `finish`, `messageData`. A short shared code gives both sides the same
  64-byte key without an offline dictionary attack. It passes the draft's
  Appendix B.1 vectors (generator, shares, K, ISK, and every low-order and
  non-canonical point of B.1.10). **It has not had an external security
  review; the module docs say so.** The Elligator 2 map uses constant-time
  field arithmetic vendored from the Go standard library
  (`crypto/internal/fips140/edwards25519/field`, BSD licence, in
  `runtime-go/rt/cpace_field.go`), because the generator is derived from the
  password. No new third-party Go module: everything is the standard library
  and `golang.org/x/crypto`.

- **Start and stop a Sky.Live app from a Task program: `App.serve`,
  `App.address`, `App.stop`** (and `Live.serve` / `Live.address` /
  `Live.stop`). `App.serve app : Task Error App.Running` starts the web app
  embedded (no signal handler, no process exit) and succeeds once the
  listener is bound; a port in use, a session store that refuses to start
  and the console boot check are its `Err`. Port `0` picks a free port and
  `App.address` names it (`host:port`). `App.stop` is graceful and bounded:
  the listener stops accepting, the app's SSE streams close, in-flight
  requests get 5 seconds, every session ends (timers, relays and topic
  subscriptions stop), the store closes, the port is free, and every
  process-wide registration the app made is removed (its `/_sky/readyz`
  probe, shutdown hook, accept-stopper, release-phase closer, publish
  target, and the console if it owned it). Stopping twice is safe. Two apps
  served in one process keep their own listener, routes, sessions, store,
  broker, revocation gate and sliding-auth middleware; the Sky Console,
  process settings, telemetry and CSRF exemptions are one per process
  (`docs/skylive/embedded.md` has the table). A dispatched `Std.App` build
  for a target that does not run Sky.Live (`terminal:*`, `web:app`,
  `mobile:*`, `tablet:<os>`, `desktop:<os>`) refuses an entry whose sources
  call `App.serve`. (`runtime-go/rt/live_serve.go`, `live_serve_test.go`,
  `rust/crates/sky/tests/app_serve_flow.rs`.)
- **Sky.Live sessions without cookies: the header session transport.**
  `App.withSessionTransport HeaderToken` (`Live.withSessionTransport
  "header"`, or the operator variable `SKY_LIVE_SESSION_TRANSPORT=header`,
  which wins) is for hosts that cannot keep cookies: a native shell whose
  custom-scheme handler drops `Set-Cookie`, some embedded web views. The
  page carries a session token in its boot config and the `X-Sky-Session`
  header; the client sends it in `X-Sky-Session` on every event POST,
  sky-nav fetch and rotation exchange, and reads the live stream with
  `fetch` (a one-time, 10-second, tab-bound SSE ticket is the fallback where
  streaming `fetch` is missing). No session cookie is set or read. The store
  keys the session by a hash of the token, and the runtime never logs it.
  Session-id rotation works: the new token is derived from the old one
  (`HMAC(oldToken, salt)`, only the salt is stored), `POST /_sky/rotate`
  returns it, and the rotating tab's next request with the old token is
  handed it. The header is the CSRF defence (a cross-site form cannot set
  it, a cross-origin fetch needs a preflight the runtime never grants), with
  the Origin / `Sec-Fetch-Site` check kept; no CSRF cookie is issued. A full
  page reload starts a new session (a navigation cannot carry a header).
  Nothing changes for an app that does not opt in.
  (`runtime-go/rt/live_session_header.go`, `live_session_header_test.go`,
  `live_js_header_session_test.go`, `scripts/header-session-e2e.sh`: Chromium
  with every cookie blocked, strict CSP.)
- **Design decisions taken for this release without the user** (the
  unattended v0.27 mandate): the header transport is opt-in and Sky.Live
  only; a Sky.Spa build refuses `App.withSessionTransport` and a server with
  `Server.rpc` routes refuses to start under `SKY_LIVE_SESSION_TRANSPORT=
  header`, because Sky.Spa authenticates `/_rpc` and `/_sky/sub` with the
  session cookie; a full reload in header mode starts a new session rather
  than keeping the token in `sessionStorage`; `App.stop` drains for 5
  seconds; `Std.PubSub.publish` reaches every running app; the console is one
  per process, owned by the first app that mounts it.

- **Widget islands: a third-party JS widget inside a view, with typed
  messages both ways.** `Ui.island { name, id, props } attrs` (and
  `Std.Html.island`) marks an element that a JavaScript widget owns (a code
  editor, a canvas painter). The server renders it empty and never patches
  inside it: the shared diff changes only its attributes (the `props`, as JSON)
  while its name and id hold, and replaces it when either changes, which
  remounts the widget. The widget registers from a same-origin file with
  `window.Sky.island(name, { mount(el, props, send), update(props),
  command(name, payload), destroy() })`; a `MutationObserver` drives the
  lifecycle on both clients. `Ui.onIslandEvent type decoder toMsg` (and
  `Std.Html.Events.onIslandEvent`) decodes the widget's `send(type, data)`
  with a Sky decoder into a typed Msg; a payload the decoder rejects is
  logged (class `IslandEventDecode`) and dropped. `Cmd.toIsland id name
  payload` calls the widget's `command` after the update: an SSE event
  `island` to every tab on Sky.Live, a microtask on Sky.Spa, held until the
  island mounts (up to 256 per island). Both clients keep the widget's
  element through HTML swaps, child reconciles and replaced ancestors, and
  restore the focus and selection inside it, so typing in a widget survives
  any number of re-renders. It runs under the strict CSP: the island runtime
  opens the Sky.Live client and the Sky.Spa boot loader. The widget's state
  lives in the browser (no server input authority): a remount (a reload, a
  lost session) starts from `props`. A terminal target renders the empty
  element and ignores the command; a Sky.Spa server branch cannot deliver
  it and the backend logs `SpaIslandCommandOnServer`. Decision taken for the
  unattended release: a widget event's type is matched without regard to case
  (HTML lower-cases attribute names). See docs/skyui/overview.md, "Widget
  islands". (`runtime-go/rt/island_core.go`, `island_client.go`,
  `island_wasm.go`; tests `island_test.go`, `island_client_test.go` and the
  browser gate `scripts/islands-e2e.sh`, Sky.Live and Sky.Spa under
  `SKY_CSP=strict`, in the release and nightly web gates.)
- **A `CustomEvent`'s `detail` reaches its handler.** `Events.on "<name>"`
  on an element that fires a `CustomEvent` (a web component, a third-party
  element) dispatched with no argument: both clients dropped the `detail`.
  Sky.Live now sends `[detail]` and the server decodes it into the handler's
  parameter like any wire argument; the Sky.Spa client decodes it the same
  way.
- **`Server.rpc : String -> (Request -> Task Error Response) -> Route`** —
  a route for JSON endpoints that authenticate with the browser's session
  cookie. It needs no CSRF token and refuses any request that is not a
  same-origin `application/json` call for its method. `SKY_PUBLIC_URL`
  names the public origin behind a Host-rewriting proxy
  (`docs/sky-toml.md`, `docs/stdlib.md`).
- **A start-up `bind` line.** The listening line keeps its shape (tools
  parse it) and reads `:8000` or `http://localhost:8000` whatever the real
  bind is. The line under it now states the address and the reason, in
  production too: `bind  0.0.0.0:8000  all interfaces (production default;
  SKY_HOST narrows)`, `bind  127.0.0.1:8000  loopback (dev default; ...)`,
  `bind  10.0.0.5:8000  from SKY_HOST`. The "exposed" console note is folded
  into it. Production still binds all interfaces by design.
- **`SKY_ALLOWED_HOSTS`** — extra Host names for the loopback dev listener
  and the default dev WebSocket origins (`docs/sky-toml.md`).

- **`Task.loop`, `Task.Step` and `Task.forever`: stack-safe Task loops.**
  `Task.loop : (state -> Task e (Step state a)) -> state -> Task e a` runs a
  step, then again for each `Loop newState`, until `Done a`; an `Err` stops
  it. The runtime runs each step to completion in a Go `for` loop, so the
  stack stays flat at any iteration count. Before v0.27.0 a loop written as
  recursion through `Task.andThen` grew the Go stack every step and, at two
  million iterations, stopped the process with a fatal Go stack overflow; the
  Task trampoline in this release makes that recursion stack-safe too
  (`docs/KNOWN_LIMITATIONS.md` #9, closed), and `Task.loop` stays the clearer
  form when the state is explicit. `Task.forever : Task e a ->
  Task e b` re-runs a task until it fails. `Step` is decoded by constructor
  name, never by tag. Import the constructors with
  `import Sky.Core.Task as Task exposing (Step(..))`
  (`runtime-go/rt/task_loop.go`, `task_loop_test.go`,
  `tests/conformance/tests/TaskLoopConformanceTest.sky`).
- **`Result.toMaybe : Result e a -> Maybe a`.** Works with and without
  `import Sky.Core.Result`.
- **`Result.fromMaybe : e -> Maybe a -> Result e a` and `Maybe.toResult :
  e -> Maybe a -> Result e a`.** `Just a` becomes `Ok a`, `Nothing` becomes
  `Err err`. The error comes first, as in Elm's `Result.fromMaybe`, so a
  pipeline reads `maybe |> Maybe.toResult err`. They are the same function
  under both modules. Like `Result.toMaybe`, each is a Sky definition plus a
  runtime kernel (`rt.Result_fromMaybe`, `rt.Maybe_toResult`), so it works
  with and without the import (a pure Sky definition alone is not reachable
  as `Maybe.x` without `import Sky.Core.Maybe`). Tests:
  `TestMaybeToResultKernels`, `CoreHelpersConformanceTest` (kernel path),
  `JsonConformanceTest` (imported path).
- **`Sky.Core.Tuple`**: `pair`, `first`, `second`, `mapFirst`, `mapSecond`,
  `mapBoth` (the Elm `Tuple` module). Pure Sky; import it as
  `import Sky.Core.Tuple as Tuple`. `fst` / `snd` stay.
- **`Json.Decode.value : Decoder Value`** — the JSON at a point, unchanged,
  as the `Value` type `Json.Encode` uses, so an unmodelled part of a
  document can be kept and written back. Numbers keep their exact text (an
  integer past 2^53 is not rounded).
- **`Json.Encode.raw : String -> Result Error Value`** — embed JSON text
  that is already serialised. The text is validated; invalid JSON is
  `Err InvalidInput`. Key order and number text are kept.

- **`Ws.withOnFrame` — the WebSocket server keeps the frame type.**
  `withOnMessage` gives the handler a `String` for text and binary frames
  alike, so a handler could not tell a binary protocol message from text.
  `withOnFrame : (WebSocketServer -> WebSocketMessage -> Task Error ()) -> …`
  hands it `Text s` or `Binary bytes` (the client module's type, the bytes
  unchanged). When it is set, `onMessage` is not called; a cfg without it
  behaves as before (`runtime-go/rt/server_websocket.go`,
  `server_websocket_frame_test.go`).
- **Task-based WebSocket client receive:** `WebSocket.receive`,
  `receiveWithin ms` and `forEachMessage` read a socket from a Task, so a
  CLI, a worker or a bridge (anything that is not a TEA loop) can read
  frames. `receive` is `Just frame`, then `Nothing` once the socket has
  closed (on every later call too), `Err Network` on a read failure;
  `receiveWithin` adds `Err Timeout`, which consumes no frame and leaves the
  socket open; `forEachMessage` runs a body per frame, stops at the first
  body `Err`, and always closes the socket. Concurrent receivers share the
  queue. A socket has one reader: `receive` on a socket a Sub reads is
  `Err InvalidInput`, and a Sub on a socket a Task reads is ignored and
  logged. A Task reader applies backpressure: the runtime no longer closes
  the socket after 30 s of a full queue, it stops reading until the Task
  receives (TCP slows the peer), and the heartbeat does not ping, and so
  does not time out, while the reader waits (`runtime-go/rt/websocket_task.go`,
  `websocket_task_receive_test.go`).
- **Embedded Sky.Live: `App.withEmbedded` / `Live.withEmbedded`.** Run a
  Live app as one Task in a larger program (`Task.spawn (App.run app)` next
  to a `Task.loop`). An embedded app installs no signal handler and never
  exits the process: a port already in use, the console boot check and a
  production session store that is unreachable become the `Err` of its
  Task. The host owns shutdown; the app's listener closes in the drain phase
  of the host's termination sequence, before its session store is released.
  Applies to the `web` / `tablet` targets (`docs/skylive/embedded.md`,
  `docs/skyapp/overview.md`, `runtime-go/rt/live_embedded_test.go`).
- **An end-to-end WebSocket frame test.** Nothing sent a WebSocket frame end
  to end before (the `examples/33-websocket-echo` verify file said
  `verify-cli` did; it did not). `task_ws_embedded_live_flow.rs` builds one
  Task program that serves `withOnFrame`, reads it back with `receive`, and
  runs an embedded Live app next to a `Task.loop`.

### Fixed
- **`sky fmt` split a multi-line record update badly.** It printed the first
  field on the `{ model |` line and the other fields at the outer indent
  (also in v0.26.1). It now prints `{ model` alone, then `| a = …` and
  `, b = …` one step in, and `}` under the `{`. An update that fits on one
  line stays on one line. Layout only; run `sky fmt` once to reformat.
- **The editor did not show a diagnostic's fix hint.** The LSP now shows the
  `Try: …` hint (with its `docs/migration/v0.27.md` link), and `sky check
  --format json` carries it as `suggestion`.
- **Hover hid what the checker fills in.** Hover shows the type the checker
  fills in for `any`, and keeps the `comparable` / `number` / `appendable`
  bounds of an inferred signature.
- **The editor reported a cascade error under an ambiguous name**
  (`[E1012]`). It reports only the ambiguity now.
- **Go to definition on a Go FFI binding did nothing.** It opens the
  binding's line in `sky-ffi/<slug>.skyi`.
- **`sky lsp` did not exit on `exit` while the client kept stdin open.** It
  exits with 0 after `shutdown` and 1 without.
- **A response that set more than one cookie sent only the first.** A
  response that passed through a typed binding kept only its first
  `Set-Cookie`. So a split Sky.Spa backend that moved a pre-v0.27 `sky_sid`
  to `sky_spa` never expired the old cookie, and a handler with two
  `Server.withCookie` calls lost the second. Every cookie now reaches the
  wire; `resp.headers` shows them under "Set-Cookie", joined by a newline.
- **`Ui.text` broke a short word in a fixed-width item of a crowded row.** At
  phone width a price such as "£4.50" showed as "£4.5" / "0". The text span
  now uses `overflow-wrap: break-word`, which still breaks a word longer than
  the line.
- **`Ok "s" |> Result.map k` passed `sky check` with `k : Int -> Int`.**
  Nine stdlib functions with no signature were checked as wildcards. Each
  now has its type, and a test fails on any exported stdlib value without
  one.
- **A Sky value reached a Go interface parameter through a named or passed
  binding.** `w = Pkg.writeTo` then `w "x" s`, or `apply Pkg.writeTo "x" s`,
  passed `sky check`. It is `[E2013]` now, as a direct call already was.
- **`Server.use` had no signature**, so `sky doc` left it out and a call was
  not checked. It is `(Handler -> Handler) -> List Route -> List Route`.
- **With the header session transport, WebKit could show the page after
  sign-in only with the next server frame.** The stream now opens through a
  ticket and a native `EventSource` in every browser.
- **A Sky.Spa backend's memory grew with its RPC dedupe cache.** Expired
  entries are released, and the cache has a byte limit.
- **A link to an `App.api` path that a client page route also matched
  rendered the client page** in a Sky.Spa client. The client now knows every
  `App.api` path as a server route.
- **A panic in a `Task.parallel` or `Task.parallelN` branch ended the
  process.** It is raised again on the task that waits for the branches, so
  a server answers 500 for that request and keeps running. A branch that
  panics after its caller returned is logged with its own stack.
- **A panic in a Sky.Live `Cmd.perform` Task ended the server.** It is
  logged, classified, and the tab shows the error banner. A panic while
  writing a durable snapshot is logged too, and that run keeps its last
  stored snapshot.
- **`Process.close` waited behind a `Process.write` blocked on a full
  pipe.** The end of a session releases its processes and watchers at the
  same time, with a bound. A process that no session owns is released after
  it exits (at once when its output and status were read, else 30 s later).
  On Linux, closing a PTY process ends its output reader while another
  process holds the terminal. Terminal answers to device queries are queued
  with a bound.
- **A top-level binding that opens a process or watcher was owned by the
  Sky.Live session that first used it.** It is owned by the process.
- **The terminal size has one bound** (500 columns by 200 rows) for the PTY,
  the screen and `Std.Ui.Terminal`, which drops a process that is no longer
  live (`Terminal.process` is `Nothing`, and the app can attach a new one).
- **`Std.Watch` left part of a tree unwatched past the descriptor or
  inotify limit.** It fails at start with an `Err` that names the limit, or
  gives an `Overflow` batch.
- **A dropped widget-island event is logged at most 20 times a minute**, and
  the next minute's first line counts the rest.
- **A record field read in compiled code gave a silent `nil`** when the
  value was not that record; it is a classified `CoerceFailure`. A Go map
  that reaches a `Dict` with a key or value that does not convert is a
  `CoerceFailure`, not a short `Dict`.
- **`Codec.auto` with a union blank decoded everything as the blank's
  variant.** It reads the tag and checks the payload. A `Json.Value` field
  round-trips (it was written as `{}`).
- **Pre-v0.27.0 Sky.Spa sessions stay signed in** (converted once), and an
  open Sky.Spa tab across a deploy that changed the wire reloads once and
  says the last action was not sent (follow-up writes were lost). Tabs from
  before v0.27.0 get their server follow-ups run inline.
- **Sky.Spa: one click could also run a second element's Msg** when the
  patch re-bound an element further up the click's path. An event runs the
  handlers of the view it was delivered to.
- **Sky.Spa: a link to a server-only path** (an `App.api` route, a sign-out,
  `/_sky/console`, a static file) showed the in-app not-found page. A
  same-origin link or `Nav.pushUrl` to a path with no client route, under
  `/_sky/` or `/_rpc/`, or on a `Spa.serverRoute`, is a full navigation.
- **The Sky.Spa RPC retry cache kept up to 4096 whole replies** past their
  10-minute expiry, so a busy backend's heap grew to hundreds of MB. Expired
  replies are released and the cache is capped at 16 MB.
- **Sky.Spa: a server branch that writes a field on only some paths** now
  sends that field with the request, and a whole-model write with a
  follow-up builds.
- **Sky.Live with the header session transport in WebKit**: the repaint
  after sign-in no longer waits for the next server frame.
- **`Native.notify` works in an iOS or Android shell built by v0.26.1.**
- **A record with a function field inside `Just` / `Ok` / `Err` or a sealed
  constructor, nested in a record, failed `go build` after `sky check`
  passed.**
- **A recursive `type alias` passed `sky check` and failed `go build`.** It
  is `[E1016]` at its declaration, with a `type` wrapper hint.
- **`import Sky.Core.Prelude exposing (String, Int)` was `[E1012]`
  ambiguous**; `import Page.B` now makes `Page.B.x` a valid reference, as in
  Elm; `[E1004]` carries the file and line of the shadowing declaration.
- **A wrong `case` scrutinee type printed one error per arm.** It is one
  error, and the AEAD encrypt that became a Task gets a migration hint. A
  constructor pattern with the wrong number of sub-patterns is `[E2007]` at
  the pattern, naming the constructor and both counts.
- **An unannotated top-level value that uses a later sibling exported an
  over-general type.** It is re-inferred until stable.
- **Go FFI**: a binding whose signature names an unexported type no longer
  breaks `go build` for every program that imports the package (it is
  skipped, noted in the `.skyi`); fallback wrappers return tuples and
  `Maybe` in the shapes the surface states; field getters no longer crash on
  a nil receiver; the generic identity-pointer binding returns a `Result`; a
  callback whose result does not convert is an `Err`, never a zero value; a
  callback of the wrong result type is a type error, not a compiler bug
  report.
- **`Bundle.withId` / `withName` inside a block comment or a string was read
  as the app's identity.** The last real call wins, as at run time.
- **`sky fmt` accepted a file that does not parse**, and `sky add` in a
  sub-directory wrote a new `sky.toml` there.

- **Sky.Spa logged a handled client Task error as an RPC failure.** A
  client-local `Cmd.perform` that failed, such as `Native.secureGet` in a
  browser (`Unavailable`) or a `Task.fail`, wrote `[sky.spa] RPC failed; kept
  last good model (no app-level handler for this transport error): …` to the
  console, although no RPC ran, the app's own Msg arm handled the `Err` and the
  model changed. A server RPC that the app routed into `update` with
  `App.withRpcError` wrote the same line. The client's result delivery logged
  every non-network `Err` it saw. It now delivers an `Err` to its Msg like an
  `Ok` and logs nothing. The loud line moved to the one place where it is
  true: the generated `Applied<Msg> (Err e)` arm of an app with no
  `App.withRpcError` now keeps the model and returns the new
  `Spa.reportRpcFailure e`, which logs it (a network error still arms the
  retry overlay instead). (`TestSpaPerform_*`, `TestSpaRpcDeliver_*`,
  `TestSpaReportRpcFailure_*`, `rpc_error_arm_routes_into_update`, and the
  `spa-handled-err` stage of `scripts/spa-rpc-order-e2e.sh` in Chromium and
  WebKit under `SKY_CSP=strict`.)
- **Sky.Live: a `Process.events` or `Watch.changes` Sub asked for again just
  after it was dropped could be refused.** Dropping a source Sub does not wait
  for its runner: an `update` that turns the Sub off runs on the runner's own
  goroutine, so the runner releases its claim on the process or watcher a
  moment after the dispatch returns. A dispatch that asked for the same source
  inside that window (a quick toggle) was refused as a second consumer
  (`[sky.sub] subscription process:N ignored: … already has an events Sub`),
  and the session got no more output until some later dispatch happened to
  re-request it. The new runner now takes the claim over: it waits until the
  stopping runner has released it, then resumes the stream where that runner
  stopped. A source held by a runner that is still running is refused, as
  before. (`TestLiveSourceSubReRequestedWhileReleasingIsHandedOver`,
  `TestSourceRunnerHandsOverAStoppingClaim`,
  `TestSourceRunnerDroppedDuringHandoverNeverClaims`; the flaky
  `TestLiveSourceSubDeliversAndTearsDown` now keeps its Sub requested until it
  drops it itself, so it waits on the runner it drops.)
- **Sky.Spa: an RPC's whole write was dropped when its follow-up Msg also ran
  inside a server chain.** An arm like "Add to basket" that writes the model
  and tracks the event (`Cmd.perform … Tracked`) answered `200`, but the basket
  stayed empty, and the console showed `[sky.spa] a server branch's follow-up
  could not be applied: … unknown follow-up Msg`. Another chain
  (`SignIn` → `SignedIn` → `Tracked`) made `Tracked` server-internal, so it was
  pruned from the client, the backend sent it as an empty tag `["",""]`, and
  the client kept the old model. A Msg a root returns to the client is now
  never server-internal (the chain still settles it on the server); the
  client applies the branch's write before it decodes the follow-ups, so an
  undecodable follow-up is reported and never takes the write with it; and the
  backend encoder has no empty-tag arm (a constructor that can never be a
  follow-up is dropped with the classified `SpaFollowUpOutsideWire` error).
  (`a_follow_up_msg_is_never_server_internal`,
  `a_follow_up_also_reached_by_a_server_chain_crosses_and_the_write_applies`,
  the basket scenario of `scripts/spa-rpc-order-e2e.sh` in Chromium and WebKit.)
- **`sky test` started no throwaway database when `DATABASE_URL` was empty.**
  An empty value counted as a DSN. It is now treated as unset, as the docs say
  for a project "given no DSN" (`an_empty_database_url_still_gets_the_throwaway_database`).
- **`Std.Watch` on macOS stopped reporting a file after an editor saved it.**
  A save by rename (write a temporary file, rename it over the original) was
  reported, and then no later change to that file was. The kqueue backend
  watches a file through a descriptor, and the kernel reuses a closed
  descriptor's number at once: the directory rescan closed the old file's
  descriptor and opened the new file under the same number, and the old
  file's delete event, still in the same batch of events, then matched the new
  descriptor and dropped the new watch. Descriptors are now closed after the
  batch, a file's delete or rename drops only that file's watch and rescans
  its directory, and a rescan watches any wanted file that has no watch. A
  watched directory (or a file root's directory) that is renamed away,
  replaced or deleted is re-armed at its path on macOS and Linux; before, on
  Linux the watch followed the moved directory under the old name, or ended.
  On Linux a save by rename is now `Modified`, as on macOS (it was `Created`).
- **`sky test` reported an imported module's parse error in another file.**
  With a module that sorts before the broken one and that the suite does not
  import, `sky test tests/LibTest.sky` printed `tests/LibTest.sky:5:31` and
  that file's line for an extra `)` at `src/Lib.sky:8:12` (text and
  `--format json`). A parse diagnostic named its file by the load order, and
  every other diagnostic by module id; `sky test` builds only the suite's
  imports, which is when the two differ. Registering a module now sets its
  file id to the module id, so every diagnostic names its own file.
- **A Sky path dependency was not checked.** A parse or type error in a
  module of a local `[dependencies] "x" = { path = "…" }` package passed
  `sky check` and `sky test` and failed at run time (`n ++ "x"` with
  `n : Int` panicked `TypeMismatch`). Its modules are now parse-checked and
  type-checked as the project's own, and their diagnostics name the
  dependency's file (`../widgets/src/Widget.sky:8:5`).
- **`sky build` kept a local Go path dependency's old FFI surface after its
  API changed.** A downstream project removed a function from its own Go
  package, and the build failed in generated code
  (`skyffi/hello_bindings.go:28:27: undefined: pkg.Wave`) until a manual
  `sky install`; deleting `sky-out` did not help. The build (and `sky check`,
  `sky test`) now re-inspects a Go path dependency whose exported-API
  fingerprint (`sky-ffi/<name>.pathsig`) changed, or whose surface is absent
  or unfingerprinted, before it loads the surface, and prints
  `… changed its exported API → sky-ffi/<name>.* refreshed`. A path
  dependency is the user's own code. A registry dependency keeps its pinned
  surface (`ffi_ops::refresh_stale_path_surfaces`,
  `path_deps::stale_go_surfaces`; `path_deps_flow.rs`).
- **`sky verify` refused a library package.** A package with no `entry`
  and no `Main` failed with `✗ check no entry module named Main` and skipped
  its tests. A library (no `entry`, and a `[lib]` table or no `Main` module)
  now has every module under its source root type-checked and `go build`t
  through a generated entry, in a scratch directory, its tests run, and only
  the entry binary is skipped (`test_verb_flow.rs`).
- **`sky test` and `toString` printed Go structs.** A failing `Test.equal`
  read `expected {0 a <nil>} but got {0 b <nil>}`. Values now print in Sky
  syntax: `expected Ok "a" but got Ok "b"`, `Err (Io "x")`,
  `{ age = 40, name = "Ada" }`, `[Circle 1.5, Empty]`, `Just (1, 'c')`,
  `Dict.fromList [(1, "a")]`. `toString` (and `Debug.toString`, and string
  interpolation) uses the same printer (`rt.SkyShow`, `sky_show.go`). A
  top-level String stays its text and a top-level Error stays
  `<Kind>: <message>`. Before, `toString (Just 5)` printed `5` and a `Bool`
  printed `true`. A union whose constructors all take no arguments
  (`type Color = Red | Green`) prints its constructor name everywhere, also
  inside a Maybe, a List or a tuple: it now lowers to a named Go int
  (`type Main_Color int`, it was the alias `= int`) with a generated
  `SkyEnumName` method, so the value keeps its Sky type at run time. The
  conversion to and from `int` is free, `rt.Coerce` and `rt.AsInt` convert
  by kind, and `%v` (Dict key encoding, logs) still prints the ordinal, so no
  narrowing was added (coerce-floor unchanged at narrow 12171, adapter 0).
- **`sky doc` listed an opaque type's constructors, and matching one was a
  naming error with no location.** `Std.Ui.Terminal` exports `Msg` without
  `(..)`, yet `sky doc` showed `type Msg = Ready | …`, and
  `case msg of Terminal.Ready ->` failed with a bare
  `Undefined name: Terminal.Ready`. `sky doc` (text, HTML, `--export`) now
  prints `type Msg` for a type exported by name alone, and the error points
  at the pattern (`src/Main.sky:11:9`) and says the type is exported without
  its constructors (`resolve.rs` `resolve_qual_ctor`, `hidden_ctor_type`).
  LSP completion already listed only exported constructors.
- **The CSRF 403 named a Go function.** Its hint said "exempt the route with
  `WithoutCsrf(path)`", which no Sky program can call. It now names
  `Server.api "POST /path" handler`, `Live.api` / `App.api`, the
  `Authorization` header and `SKY_CSRF=off`, and the body is built with a
  JSON encoder. An audit of the runtime's user-facing strings fixed the rest:
  `Ffi.callPure` on a non-pure binding returned a bare String error naming
  `rt.RegisterPure` (now an `InvalidInput` Error naming `Ffi.callTask`), and
  the console, sub-app and embedded-PostgreSQL errors named `Live_app`, a
  `console_app` blank import and `rt.EmbeddedPostgresBundleName` (now the Sky
  verb that fixes them). `user_hint_names_test.go` scans every string literal
  in the runtime for those names.
- **`File.copy`, `File.rename`, `File.tempFile` and `File.tempDir` acted when
  evaluated, not when their Task ran.** They returned a Result directly, so
  `let t = File.copy a b` copied although `t` never ran, and the SSR write
  guard was consulted at the wrong moment. They are thunks now, like every
  other `File` function, and their errors carry `NotFound` /
  `PermissionDenied` instead of `Io` (`file_info_test.go`).
- **An `as` binding around a nested constructor pattern failed `go build`.**
  `Wrap ((Ok req) as whole) ->` type-checked, and the Go read `.Tag` off an
  `any` payload (`_subj.Fields[0].Tag undefined`) when the union was on the
  `rt.SkyADT` bag, for example because another constructor names a type two
  stdlib modules define (`Keyed (Result Error Kx.SecretKey)`). The Sky.Spa
  split writes this form for every server arm that matches inside its
  argument, so a `withClientCrypto` app could not build its client. A
  constructor pattern on an erased subject now narrows it to the
  constructor's own type first, and the `as` name binds that narrowed value
  (`lower.rs` `narrow_ctor_subject`). The same fix covers `as` over a nested
  Maybe, user-union or tuple pattern, which failed the same way.
- **A Task-returning function in a Task slot inference leaves open failed
  `go build`.** `f : Int -> Task Error ()` called as
  `Task.andThen (\_ -> f c) |> Task.andThen (\_ -> …)` returned
  `rt.SkyTask[E, struct{}]` into a `rt.SkyTask[E, any]` slot. The call was
  labelled with the inferred type, not with `f`'s own Go type, so no
  conversion was emitted. A call of a parameter, a record field or a
  let-bound function now carries its real result type, and the slot's
  conversion (`rt.TaskCoerceT`, and the same for every other shape) follows.
  An audit found the same break in a `Task.sequence` list, an `if` branch, a
  record-field call and an `Int`-result Task.
- **`corpus/repro/` is now executed.** The pinned historical repros were
  listed in `coordinates.toml` but no gate built them, so a repro that stopped
  matching its `expect_stdout` stayed green. `pinned_repros_flow.rs` builds and
  runs every entry (and checks the file is well formed).
- **Sky.Spa: a client arm that used a Noise state failed after an RPC.** Under
  `withClientCrypto`, a `Seal` (a client arm that calls `Noise.encrypt` on the
  model's transport) clicked while a server RPC was in flight showed
  `STALE after 0 seals: InvalidInput: Noise.encrypt: this state value was
  already used` once the RPC answered, where Sky.Live showed `rpc done
  SEALS=1`: the client re-ran the arm on the request's copy of the model, with
  the spent transport. It now runs once (`TestSpaSched_ClientArmDuringRpcRunsOnce`,
  `scripts/spa-rpc-order-e2e.sh`).
- **Sky.Spa: a timer that starts a call only when none runs stalled.** Ticks
  that arrived during a call were re-run after the call's result, without
  their Cmds: the first saw `busy = False`, set it, and its new call never ran,
  so the page stayed at `BUSY=True STARTED=2 DONE=1` while Sky.Live kept
  calling. Each tick now runs once, when it arrives (`TestSpaSched_TimerKeepsCalling`;
  web:app and Sky.Live reach the same counts in `scripts/spa-rpc-order-e2e.sh`).
- **A `withRoutes` table that mixed page routes and `App.api` endpoints did
  not mount the endpoints on a client target.** `App.withRoutes routes`, with
  `routes = [ App.route "/" Home, App.api "GET /ws" h ]`, kept the whole table
  on the client side, and the backend answered 404 for `/ws`. The table is now
  split element by element (`partition_routes_splits_a_named_table_that_mixes_pages_and_api`).
- **Sky.Spa auto-split: ten defects a downstream app found.** Each has a
  fixture under `rust/crates/sky/tests/fixtures` and a `spa_split_flow.rs`
  test that builds the backend and the wasm client; where a server branch
  runs, the test also runs the split backend and the Sky.Live build of the
  same source and compares their answers.
  - **`withClientCrypto` ran no AEAD or MAC in the client.** A client arm
    that sealed under a `Kdf` key was refused as "client-held crypto and a
    server effect", and `Crypto.hmacSha256` forced an RPC. With the opt-in,
    the AEAD ciphers (explicit nonce, and the random-nonce seals that draw
    from `crypto/rand`), the keyed MACs, the password KDFs and RSA signing
    may run on either side; a wasm interop test proves the random-nonce seal
    and the explicit-nonce AEAD agree with the native build. Without the
    opt-in they stay server effects: the client then holds no key, so the key
    they take is a server secret. (`spa_partition.rs`
    `CLIENT_CRYPTO_PURE_MEMBERS`; `noisewasm/aead_js_test.go`.)
  - **Pure stdlib kernels were sent to the server.** `Ffi.kernel` families
    with no pseudo-module fell to the fail-closed default: `Bytes.slice`,
    `length` and `toHex` became RPCs. Every symbol family in the stdlib is
    now decided, and a test fails on a new one: `Bytes`, `Decimal`,
    `Compression`, `Std.Db.Decode` decoders, `Csv` parsing, `Money`
    formatting, `Std.Config` decoders, `Std.Db.Table` descriptions and
    `Time` formatting and calendar arithmetic run in the client; the clock,
    `Money`'s FX-rate table, `Cache`, `Email`, `PubSub`, `Trace`, HTTP
    streams and the server side of a socket stay server (a client
    `WebSocket` runs in the client). `Ffi.callPure` symbols are now read too, so
    `Money.convert` (the server's rate table) no longer ran in the client.
  - **A server-only `Net.send` removed the client's own `Main.send`.**
    Exclusion was by bare name across modules; it is now per module scope,
    read from the resolver, and the report names `Net.send`.
  - **A module whose functions all run on the server lost its types in the
    client** (`Undefined name: Shape.Batch`). A module whose type or
    constructor a client module names keeps a client copy with its types.
  - **A wire record copied into `Shared` lost the imports its fields need**
    (`Undefined name: Chan.Batch`). `Shared` now imports a pure module under
    the alias the record uses, and copies a type of a server module.
  - **A partly applied result Msg lost its argument.** `Cmd.perform task
    (Got url)` made the client call `update (Got resp.result)`. Such a
    command now crosses as a follow-up, the whole `Got url result`, and the
    stdlib `Http.HttpResponse` has a wire codec.
  - **A comment with parentheses above a server arm made the split refuse
    it.** Patterns are read with the lexer, so comments never matter.
  - **An inline `init` gave a backend that called an undefined `init`.** The
    synthesised client entry defines `init` and `update` at top level
    whatever the `App.app` record held: an inline, `let`-bound or hoisted
    lambda, a function under another name, an eta-expanded `update`.
  - **A model that is not a record broke the backend** (`String vs record`).
    It crosses the wire whole, in one `spaModel_` field.
  - **A wrong `init` seed was reported at `App.runLive`, or in generated
    code.** A `Std.App` build checks the user's own source first, for every
    target, and a record-literal argument that does not fit is reported at
    the field ("in the `init` field of the record passed to
    `Std.App.app`"); see the breaking change above.
- **`Native.notify` waits for the notification prompt, and a refusal is
  `Err PermissionDenied`.** The Android shell's notify bridge was a
  synchronous JavaScript call: at first launch it answered `Ok` while the
  POST_NOTIFICATIONS prompt was still on screen, and NotificationManager
  dropped the notification (on Android 13 and later it posts nothing without
  the permission, and says nothing). Reproduced on an API 35 emulator:
  `notify=ok` with the prompt showing, and nothing in `dumpsys
  notification`. `Native.notify` now goes through the native-shell protocol
  (`sky:notify`, `runtime-go/rt/native_shell.go`), and each shell replies only
  when the notification is posted: the Android shell asks the permission
  broker (`sky.perm.SkyPermissions`), which joins the start-up prompt, then
  checks that the app's notifications are on; the iOS shell waits for
  `requestAuthorization` before it adds the request. A refusal replies
  `denied:` on both. In a browser and the desktop window the Web Notification
  API runs as before. (Tests: `TestNotifyGoesThroughTheShellAndKeepsItsAnswer`
  with a mock shell; `native_notify_waits_for_the_notification_permission` on
  the shell templates; the emulator test
  `android_emulator_notify_at_first_launch_waits_for_the_notification_prompt`:
  no answer while the prompt shows, Allow posts it (it is in `dumpsys
  notification`), Don't allow is `Err PermissionDenied`.)
- **A permission the user refused is not asked for again in the same run.**
  The Android permission broker asked again when an operation came after the
  answer: "Don't allow" at the start-up prompt, then `Native.notify`, showed
  a second prompt and notify waited on it. Whether the call came before or
  after the user's tap decided the result, which made the notify emulator
  test fail once with no answer in 60 s. Reproduced by pressing "Don't
  allow" the moment the prompt shows (the broker's log: `result 23730
  [POST_NOTIFICATIONS] [-1]`, `ensure … waiting`, `request 23731`, and the
  prompt in front again). A refusal now holds for the rest of the run: an
  operation that asks after it is refused at once, as one that asked before
  it was; Settings can still grant it, and the next start asks again. The
  broker logs each request, answer and wait under the `SkyPermissions` tag.
  (Tests: `a_refused_permission_is_not_asked_for_again_in_the_same_run`; the
  notify emulator test presses "Don't allow" both after notify waits and the
  moment the prompt shows, and fails if a second prompt shows; 20 runs, 4
  from a cold boot, all green, with the answer both before and after the
  call in the broker's log.)
- **The Android emulator gates wait for a usable emulator, not only a booted
  one.** On a cold boot a SystemUI "isn't responding" dialog can cover the
  app, and a UI step (the permission prompt, Back to close the scanner) went
  to the dialog: the gate failed by luck of the boot. The emulator tests now
  wait for `sys.boot_completed`, the package manager and a resumed launcher,
  turn the animations off, and dismiss a focused system dialog ("Wait" on an
  ANR, "Close app" on a crash dialog, else the close-system-dialogs
  broadcast) before each app step; a UI lookup is retried once, and only
  after a dialog was found and dismissed. The `gate-native-android` job sets
  a 15-minute boot timeout, closes system dialogs and wakes the screen
  before the tests. A `uiautomator dump` that fails (on a freshly booted
  emulator it can time out) left the previous screen's file behind, and a
  lookup read that file and reported the prompt missing while it was on
  screen; the old file is now removed first and a failed dump is taken
  again. A failed emulator step saves evidence (the app's, ActivityManager's
  and the permission controller's log lines, the focused window, a
  screenshot, the UI tree and the backend log) under `SKYTEST_EVIDENCE_DIR`,
  which the job uploads when it fails. (Test: `android_emulator_a_system_dialog_is_dismissed_before_app_steps`
  raises a real crash dialog and checks it is found and dismissed; the four
  emulator tests passed after three cold boots, `-no-snapshot-load`.)
- **The Android emulator gate uses the CI emulator it is given, and rides
  out a dropped adb transport.** On its first CI run the runner's emulator
  went offline for over 40 s during the notify test (`adb install: device
  offline`). The next test then found no emulator in state `device` and
  started a second one from the same AVD beside it, which never got a
  resumed launcher in ten minutes on the runner: one transport drop failed
  two tests. The tests now take the listed emulator in any state, wait for
  its transport before they start, and when adb itself answers that the
  transport is offline or gone they wait for it (up to 180 s) and run that
  command once more; no other failure is retried, and every test still runs
  all its steps. What dropped the transport is not in that run's record
  (CPU saturation is not it: a run with `stress-ng` at load 17 on the
  4-vCPU runner passed with no drop), so the job now samples, every 3 s,
  the transport state, the host load and memory, the guest uptime and
  system_server's pid, and keeps the whole device log in the evidence it
  uploads on failure. That evidence caught a second race on CI: the notify
  test read `dumpsys notification` the moment the app reported `notify=ok`,
  but NotificationManager posts asynchronously, and on the CI emulator the
  record arrived 0.2 s after the check (the device log shows it posted and
  its sound played). The test now waits for the posted notification (up to
  20 s), and checks after a wait that a refusal posted none.
- **`Std.Ui.Terminal`: the server's screen could stay at the spawn size, so
  a row went missing (for example after Escape in vim).** `Terminal.attach`
  sends the first `Process.screen` read and the `Process.resize` to the
  widget's size in one `Cmd.batch`, and they run at once. The read made the
  screen at the size it read (the spawn size, 80x24); a resize that ran in
  between found no screen yet and resized only the PTY. The program then drew
  for the widget's size on a screen of 80 columns: vim's `^[` in the showcmd
  column wrapped at the bottom row and scrolled row 0 away, in about 3 runs in
  10 in Chromium and WebKit. The PTY bytes were the same in good and bad runs;
  a reload repainted the same wrong screen (its resize then corrected the
  size, not the content). The screen is now made, and every resize applied
  (the screen, the recorded size and the PTY's window size), under one lock
  (`procHandle.sizeMu`), so the screen and the PTY always end at the same
  size; concurrent resizes could also leave them apart before. The reported
  second symptom (a live widget on a stale alternate screen after a byte
  replay) did not reproduce here as such: in 2 of 10 replays on the old
  runtime the live screen had the same 80x24 size, and in 12 replays with the
  fix the live widget and the repaint agreed. (`runtime-go/rt/process_screen.go`, `process_spawn.go`;
  tests: `process_terminal_race_test.go`: a screen made during a resize, 200
  rounds of concurrent resizes, and a logged vim session fed with random cuts
  and timings while frames, repaints, catch-ups and resizes run from other
  goroutines, compared with a single-threaded feed, under `-race`;
  `scripts/ui-canvas-terminal-e2e.sh` terminal-race case: 16 fresh shells and
  a vim Escape in Chromium and WebKit, which fails on the old runtime.)
- **The native product name is made from the whole display name.**
  `Bundle.withName "Sky Probe"` with id `com.example.probe` built `Probe.app`
  with the executable and CFBundleName `Probe`: the name was the capitalised
  last part of the bundle id. It is now built from the whole display name as
  Xcode builds a module name (`Sky_Probe`: a character that is not an ASCII
  letter, digit or `_` becomes `_`), and CFBundleName and
  CFBundleDisplayName keep the name as written. An app with no `withName`
  takes its product name from the project name, as its display name already
  did.
- **`withClientCrypto`: a device key field and a server branch build, and a
  relay step always stays a client-result RPC.** An app with a `Maybe`
  key field (`hs : Maybe Noise.Handshake`) and any server branch did not
  build: the backend's first-paint encoder derived `Codec.auto` from `init`'s
  value, where a field `update` never sets is a free `Maybe a`, and the
  backend stopped with `[E2009]` (with no server branch there is no first
  paint, which is why the existing test passed). The encoder is now a
  top-level function typed with the model's alias, the key field is found
  from the alias even when the inferred model does not list it (before, such
  a field was not cleared at all), it is written `Nothing` in the first paint
  and the saved model, and it is set to `Nothing` again after every client
  decode. Second: of two relay steps of the same shape (a server arm that
  forwards hex and returns `model`, whose result reaches a client arm doing
  the Noise operation), `SendHello` → `GotMsg2` became a client-result RPC and
  `SendEcho` → `GotEcho` a server-internal chain, because `GotEcho` ends with
  `Cmd.none`; the chain's I/O then held the transport and the build refused
  it. A Msg whose arm reaches client-only code (a device-key operation, a
  `Std.Native` effect) is never settled on the server now, so both steps are
  client-result RPCs; the refusal stays for an arm that reads or writes a key
  field. Found on the way: a client-result root that also wrote the model lost
  that write (the answer carried only the task result); such a root takes the
  follow-up path, which applies the write and then the result Msg. Tests:
  `spa_client_crypto.rs`, `spa_split_flow.rs`
  `a_device_key_field_with_a_server_branch_builds_and_paints_nothing`, and a
  browser e2e, `scripts/spa-client-crypto-e2e.sh` (release and nightly): the
  wasm client completes a Noise IK handshake and a transport round trip
  through two relay steps against a Go responder
  (`runtime-go/rt/noisewasm/responder`).
- **Android: `Native.scanCode` at first launch waits for the camera prompt.**
  The shell asks for the declared run-time permissions when it starts, and a
  scan in `init` then asked for CAMERA again while that prompt showed. Android
  answers such a request at once with empty arrays, which the scanner read as
  a denial: `Err PermissionDenied` before the user answered, and the next
  launch scanned (found downstream on an Android 16 device). Every
  permission-gated operation now goes through one broker in the shell
  (`sky.perm.SkyPermissions`): a held permission answers at once, otherwise
  the caller waits for a prompt that covers it (joining the start-up request),
  the shell asks only when no prompt shows, and only a real denial is
  `PermissionDenied`. The same holds for the page's camera and microphone
  requests (`getUserMedia`, which were granted in the page without the app
  holding the permission) and for location (`onGeolocationPermissionsShowPrompt`
  granted before the app held it). Test: `native_shell_flow.rs`
  `android_emulator_scan_at_first_launch_waits_for_the_camera_prompt`
  (installed without the grant; scanCode does not answer while the prompt
  shows; "While using the app" opens the scanner, "Don't allow" is
  `PermissionDenied`), in the emulator release gate.
- **`Bundle.AssociatedDomain "applinks:…"` opens the app on the link's page,
  on Android and iOS.** On Android it did nothing: the manifest had no App
  Links filter. It now gets one `android:autoVerify` intent filter per
  `applinks:` host (`VIEW`, `DEFAULT` + `BROWSABLE`, `https`, the host and an
  optional port; a repeated domain or its `?mode=developer` form adds none),
  beside the filters and permissions the structured manifest merge keeps. The
  activity is `singleTask`: a link that starts the app opens its path on the
  backend's own address, and a link sent to the running app navigates it in
  place (`history.pushState` + `popstate`), so the app keeps its state. A
  first cut reloaded the page there, which left an open scanner dialog
  behind and made the next `Native.scanCode` fail with "a code scan is
  already open". The iOS shell had the entitlement but took no link either;
  it now handles `onOpenURL` / `NSUserActivityTypeBrowsingWeb` the same way.
  Only a declared host is routed. `webcredentials:` maps onto Android's
  shared sign-in (`asset_statements` in the app, `get_login_creds` in the
  site's file); `activitycontinuation:` and `appclips:` have no Android
  equivalent and the build names each one it leaves out. The macOS desktop
  window routes a link the same way: the release `.app` lists the hosts in
  `Info.plist` (`SkyLinkHosts`), and the window takes a universal link
  (`application:continueUserActivity:restorationHandler:`, added to the
  webview library's app delegate) and a URL sent to the app (the GetURL
  Apple event, `open -a <app> <url>`), as the first page at launch and in
  place while it runs. An ad hoc signature leaves the associated-domains
  entitlement out, and the build says that macOS then hands the app no
  universal link. The Android build writes the site's
  `/.well-known/assetlinks.json` with the SHA-256 digest of the signing
  certificate (`build/assetlinks.json` with the debug key,
  `sky-out/release/assetlinks.json` with the upload key under `sky package
  --release`) and prints where to serve it. The build also checks an
  associated domain's host (`<service>:<host>[:port][?mode=…]`).
  (`docs/skyapp/native.md` "Links into the app";
  `rust/crates/sky/src/native_pkg.rs` `link_domains`; tests: the native_pkg
  and manifest unit tests, and the native release gates: the Android
  emulator test opens `https://example.com/probe/deep` to start the app and
  `/probe/again` in the running app, and reads the routes the app reports;
  the app without the domain does not take the link; the macOS test
  `macos_desktop_app_opens_a_universal_link_on_its_page` opens links on the
  packaged `.app` with `open -a`, and sends the app delegate a universal-link
  activity through a hook built only with `-tags skytest_links`; the routing
  rule is `runtime-go/rt/native_links_test.go`.)
- **A Sky.Spa server branch can match inside its Msg's arguments.** The split
  sent the names a server arm binds and rebuilt the Msg on the backend from
  them, so an arm such as `Report (Ok line) -> (model, Cmd.perform
  (Log.println line) Reported)` became `update (Report p.line)` and the
  backend failed to compile with a type error in generated code. The first
  cut on this branch refused such an arm. The split now supports every
  pattern shape: nested constructors, literals, tuples, records, `as`
  bindings and wildcards. A constructor whose server arm matches inside an
  argument, or that has more than one server arm, sends each whole argument
  under a positional name: the client arm becomes `Report ((Ok line) as
  spaArg0_)` and the backend runs `update (Report p.spaArg0_) m`, so the
  app's own `case` picks the arm. Routing is per arm: a client arm of the
  same constructor (`Report (Err _) -> ( { model | status = "failed" },
  Cmd.none )`) stays in the client, and the backend takes the arm the client
  took, because the arms keep their order and Sky patterns are pure. The
  route's request and response are the union over the constructor's server
  arms. A plain-name server arm keeps the named wire form, so an app that
  split before builds the same code. A tuple-typed Msg argument now has a
  wire codec too (a JSON object keyed `"0"`, `"1"`, …). `sky doc --diagram
  wire` / `--api openapi` list one `/_rpc/<Msg>` endpoint per constructor
  from the same routes, and `sky fuzz --target web:app` diffs such arms
  (it skipped them before). The rule and the one remaining refusal are in
  `docs/skyspa/auto-split.md` §22. (`rust/crates/project/src/spa_partition.rs`
  `server_routes`; tests: `project/tests/spa_server_arm_args.rs`,
  `spa_split_flow.rs`
  `server_arms_that_match_inside_their_msg_arguments_behave_as_the_live_app`,
  which builds `tests/fixtures/spa-arm-patterns` both ways and compares each
  message over RPC with the Sky.Live app, and `fuzz_verb_flow.rs`.)
- **`sky fuzz --target web:app src/Main.sky` read `web:app` as the entry
  file** ("no such file: web:app"): the value of `--target`, `--iters` or
  `--seed` given before the file was taken as the file.
- **`sky add ./dir` works for a fresh local Go module.** A module whose
  `go.mod` declares a `go` line newer than the generated one (`go 1.26`
  against `go 1.25.0`), or requirements of its own, was not loadable after
  `require` + `replace`, and `sky add` failed with `inspector JSON parse:
  invalid type: null`. The wiring now runs `go get <module>@v0.0.0`, the
  inspector writes every list as `[]`, a failure names Go's own error, and a
  failed add leaves `sky.toml` and `sky-out/go.mod` as they were.
- **`sky install` refreshes an FFI surface made by another sky.** It compared
  only `kernel.json`, so a surface with the old Task-era `.skyi` header was
  reported `verified` and kept. Every generated file now carries a surface
  format stamp; `sky install` compares all three files and refreshes a
  surface with another stamp, and the build warns about such a surface.
- **`sky test <file>` builds only that suite and its imports.** A type error
  in another suite under `tests/` stopped every suite (exit 2).
- **`sky doc` prints record type aliases with their fields** (`type alias
  Chunk = { data : String , … }`, not `type alias Chunk`), and its first
  line names the stdlib it reads: the working tree inside the Sky repository,
  the embedded copy elsewhere.
- **Test harnesses stop the servers they start on every exit path.** A gate
  e2e run could leave its app server listening for hours. Every Node harness
  spawn goes through `scripts/lib/child-guard.mjs`, and every shell script
  that keeps a background PID traps EXIT, INT and TERM; an xtask test holds
  both rules.
- **`Json.Decode.decodeString` accepted text after the JSON value.** It read
  the first value and ignored the rest, so `decodeString int "3 x"` was
  `Ok 3` and two concatenated documents decoded as the first. The string
  must now be one JSON document; trailing whitespace is accepted, other text
  is an `Err`. `Codec.fromJson` calls it, so it changes too: see Breaking
  changes. (`runtime-go/rt/stdlib_extra.go` `jsonParseDocument`.)
- **`Std.App` web: `[live] port` in `sky.toml` had no effect, and
  `WebOpts.csrf` did nothing.** `Std.App` passed `WebOpts.port` (default
  8080) to `Live.withPort` on every build, so the default counted as an
  explicit builder value and beat the port `sky.toml` seeds: every `App.app`
  web app without `App.withConfig` bound :8080. `webDefaults.port` is now
  `-1`, which means "not set": no `Live.withPort` is passed, and the port
  comes from `<PREFIX>_LIVE_PORT`, then `[live] port`, then 8000 (the
  `sky.toml` default, the same as a `Live.app`). An explicit
  `{ webDefaults | port = n }` (`n >= 0`, `0` for a free port) still beats
  `sky.toml`, and the operator's env var still beats both. The field stays
  an `Int`, so existing record updates keep their type and no runtime
  narrowing is added. The audit of the other `WebOpts` fields found one more
  of the class: `csrf` was stored and never applied. `csrf = False` now turns
  the CSRF middleware off (as `Sky.Config.withCsrf False`); the default
  `True` leaves `<PREFIX>_CSRF` / `sky.toml` to decide. The other fields are
  a `Maybe` forwarded only when set, except `embedded : Bool` and
  `sessionTransport : SessionTransport`, which are always applied. (`sky-stdlib/Std/App.sky`,
  `rust/crates/sky/tests/std_app_flow.rs`
  `std_app_web_honours_sky_toml_port_and_explicit_web_config`,
  `runtime-go/rt/std_app_window_test.go`.)
- **`Cmd.toIsland`: a widget command is never lost silently (Sky.Live and
  Sky.Spa).** A flood of commands (400 in one update, in the
  `scripts/islands-e2e.sh` flood case) lost 384 of them on Sky.Live with
  nothing to tell the widget: the session's SSE buffer (16 frames) drops
  frames when full, the view was repaired by the connection's resync, and
  the widget kept stale state (a code editor that missed a `setValue`, a
  chart that missed its data). Now every command carries a per-island
  sequence number and each connection writes an `islandsync` map (the
  highest number sent or lost per island) on connect, at once after a drop,
  and with each heartbeat, after writing what is still buffered. The client
  resyncs an island whose frames skip a number or whose map entry is above
  what it received: the widget is destroyed, its element emptied, mounted
  again from the current props, and the app gets the island event `resync`
  (`{ reason }`: `lost`, `restart` after a server restart, `overflow` when
  the wait queue of an unmounted island overflowed, the one loss on
  Sky.Spa). The contract, "at least once in order, or an explicit resync",
  is in `docs/skyui/overview.md` (Widget islands). A lossless queue with
  backpressure was not chosen: it would stall `update` behind the slowest
  tab and could not hold what a dying connection or a restart takes with it.
  (`runtime-go/rt/live_island_delivery.go`, `island_client.go`,
  `live_client_asset.go`; tests `live_island_delivery_test.go`,
  `island_delivery_client_test.go` and the islands e2e flood case.)
- **Runtime tests that needed Node.js or PostgreSQL skipped silently.**
  Eight `runtime-go/rt` tests that run the embedded browser clients under
  node, and nine that drive a real PostgreSQL, called `t.Skip` when the
  tool was missing, and `go test` prints the same `ok` for a skipped test
  as for a passing one. They now fail, naming what to install, through one
  helper (`runtime-go/rt/live_gate_test.go`), with the one opt-out the Rust
  live tests already use: `SKY_LIVE_TESTS=skip` (any other value is an
  error). Every CI job that runs `go test ./rt/...` now installs node; the
  jobs without PostgreSQL binaries skip only the PostgreSQL tests, which
  the `integration-postgres` job and the release race job run with real
  binaries. The tests that need a PostgreSQL DSN (`SKY_TEST_POSTGRES_DSN`)
  go through the same helper (`requirePostgresDSN`), the Redis leg uses an
  in-process server, and an xtask guard fails on any other `t.Skip` in
  `runtime-go/rt`.

- **A point-free alias of a function-returning kernel failed `go build`.**
  `logged : Handler -> Handler` / `logged = Mw.withLogging` type-checked,
  but `Handler -> Handler` is a two-parameter Go function and the kernel
  takes one, so the lowering emitted the bare kernel and `go build`
  rejected it. The lowering now wraps it in a closure over both parameters.

- **An under-applied point-free function whose type ends in a function
  alias failed `go build`.** With `type alias Step = Int -> Int`,
  `add3 : Int -> Int -> Step` / `add3 = \a b c -> a + b + c` and a call
  `add3 1 2` called a three-parameter Go function with two arguments. The
  call now builds a closure over the missing parameter.

- **The Sky.Spa client drew SVG it built or patched as nothing.** The wasm
  renderer created every element with `document.createElement`, so a
  `<rect>` or `<circle>` under an `<svg>` was an HTMLUnknownElement: a
  `Std.Ui.Chart` rendered by the client (no SSR, or after a patch added a
  point) and every `Std.Ui.Canvas` shape a patch added were blank. Elements
  inside an `<svg>` (except under `<foreignObject>`) are now created in the
  SVG namespace. (`runtime-go/rt/dom_render_wasm.go`.)
- **A widget event sent from `mount()` during page load was lost.** The
  island runtime runs before the page's client binds its listeners (at
  `DOMContentLoaded` on Sky.Live, when the wasm hydrates on Sky.Spa), so a
  widget that registered while the page was loading and sent from `mount()`
  dispatched to no listener. The island runtime now holds such events and
  sends them once the client calls `Sky.__islandHostReady`.
  (`runtime-go/rt/island_client.go`, `live_client_asset.go`,
  `island_wasm.go`.)
- **A `Cmd.toIsland` pushed while a session had no SSE connection was
  lost.** A patch lost that way is harmless (a connecting tab gets a
  resync), but a widget command is not in the body: a reply to a widget
  that asked for its state during a page load or reload went to nobody.
  Such commands are now kept (up to 256) and delivered to the next
  connection. (`runtime-go/rt/live.go`,
  `live_island_pending_test.go`.)
- **Native fragments were merged as text, which produced invalid property
  lists.** Two `native/ios/app.entitlements` files (the project's and a
  library's), each a whole plist, became two XML documents in one file,
  which `codesign` rejects; a key two sources set (a library's
  `Info.plist.append` with `NSCameraUsageDescription` next to
  `Bundle.withPermission Camera`) appeared twice in one `<dict>`. Fragments
  are now read as trees and merged with a defined precedence (generated keys,
  then the app's declarations, then the project's fragment, then each
  dependency's): dictionaries merge by key, arrays are unioned, an override is
  reported, and a conflict Sky cannot resolve is an error naming the fix.
  `native/android/permissions.xml` fragments are merged the same way, so a
  permission two sources declare appears once. (`rust/crates/sky/src/plist.rs`,
  `xmlmini.rs`, `native_pkg.rs`.)
- **A Sky.Spa app's native shell was named "frontend"** (a Std.App client
  build's, after its target: "mobile-android"). The shell is built from the
  generated `.split/frontend` project, and the display name defaulted to that
  directory's name. It is now the app's name.
- **The iOS build did not find Xcode under a `DEVELOPER_DIR` without the iOS
  SDK** (a Nix or similar dev shell exports one for a macOS-only SDK), and
  reported "no iOS toolchain" on a machine whose Xcode works. The build now
  tries `DEVELOPER_DIR`, then the standard Xcode install, and passes the one
  with the iOS SDK to the build scripts.
- **A rebuild could not replace a read-only precompressed file.** A
  compressor keeps its input's permissions, and Go's `wasm_exec.js` is
  read-only when GOROOT is (a Nix store), so the next build's brotli failed
  with "Permission denied", the build said brotli was missing, and the
  `.br` file stayed stale. The build now removes the old output first.
- **The coverage ledger credited a CLI verb from any quoted token.** A verb
  counted as covered by the `cli-verbs` gate when its name appeared in quotes
  anywhere in a `*_flow.rs` file, so an argument handed to another program
  (`apksigner verify`) or a `sky db migrate` call counted as a test of `sky
  verify` or `sky config migrate`. The ledger now reads the argument list of
  each `Command::new(SKY)` builder (directly, through a local variable, or
  through a helper that forwards its argument list), and a subcommand verb
  counts only under its parent. `sky config migrate` got a real flow test.
- **Sky.Spa could not use a `Secret` the client holds.** `Secret.fromString`
  and `Secret.reveal` were classified as server effects (fail-closed), so a
  client branch that revealed a secret read from the device became a server
  branch whose `Msg` needed a codec a `Secret` does not have. They are now
  client-safe; `Secret.fromEnv` stays on the server.
- **A dropped Sky.Live frame from a WebSocket subscription left the page
  diverged.** When an `onMessage` / `onClose` delivery produced a frame the
  session's SSE queue could not take, the frame was counted and dropped, but
  the connections were not marked out of sync, so the browser did not
  resync (Time.every and Http.Stream deliveries already did). All external
  subscription deliveries now share one path that marks them.
- **The runtime did not compile for Windows.** The embedded-PostgreSQL
  supervisor and the Sky.Tui resize watcher called Unix-only functions
  (`syscall.Kill`, `Setpgid`, `SIGWINCH`) from shared files, so `sky build`
  on Windows failed in `go build`. They now go through build-tagged
  helpers, and a runtime test compiles the package for Windows, wasm, Linux,
  macOS and FreeBSD.

- **Sky.Spa treated every `Crypto` function as client-safe.** The auto-split
  classified the `Crypto` kernel family as pure as a whole, so key
  derivation (`aesKeyFromPassword`), keyed MACs (`hmacSha256`/`512`),
  `rsaSha256Sign`, the AEAD ciphers and `randomBytes` / `randomToken` could
  be placed in the wasm frontend, where the key or the secret is readable.
  `Crypto` is now classified per function: only hashing, `constantTimeEqual`
  and `rsaSha256Verify` stay on the client; every other member, and any
  member added later, runs on the server. The new modules follow the same
  rule (`Sign.verify` and public-key import/export are client-safe;
  generation, signing, key agreement, HKDF, Noise and CPace are server), and
  `Std.Qr` is client-safe. A Sky.Spa model field holding a `SecretKey`,
  `Noise.Handshake`, `Noise.Transport` or `Cpace.Pending` gets the same
  warning as a `Secret`. (`rust/crates/project/src/spa_partition.rs`
  `MIXED_KERNELS`, `spa_split.rs`.)
- **The docs said `Crypto.randomBytes` returns raw bytes.** It returns them
  hex-encoded (`2 × n` characters), and always has; `docs/stdlib.md` and the
  `Crypto.sky` doc comment now say so.

- **A second Sky.Live app in the process panicked at start.** The inline
  console registers at the fixed prefix `/_sky/console`, so a second app (a
  second embedded `App.run`, or a Live app next to a `Server.listen` with the
  console on) panicked "sub-app already mounted at /_sky/console". The first
  listener now owns the console, a second one mounts none and prints no
  console line, and `App.stop` releases it for the next app.
- **Per-app registrations were never removed.** A Sky.Live app registered
  its session store's `/_sky/readyz` probe, a shutdown hook, an
  accept-stopper and a release-phase closer for the process lifetime; after
  the app's store closed, `/_sky/readyz` would have reported 503 for a store
  that was closed on purpose. The registrations are scoped now and
  `App.stop` removes them; the inline console's own store closer is scoped
  the same way.

- **Sky.Spa dropped `App.withHead` on the static shell.** A `--target
  web:app` app whose backend has no per-request work (no server branch, no
  GET-safe `init` read, no routed `onNavigate`) is served the static
  `dist/index.html`, not an SSR page, and the wasm client ignored the head
  builder, so its `<script>`, `<link>` and `<meta>` never reached the page.
  The client now applies the head once at boot on a page the server did not
  render, from the first model, as Sky.Live and the SSR page do; a `<title>`
  sets `document.title`. (`runtime-go/rt/live_wasm.go`
  `spaApplyShellHead`; found by the widget-islands e2e, whose widget file is
  loaded through `App.withHead`.)
- **A partially applied Go FFI function did not build.** `Strings.repeat
  "ab"` emitted a Go call with too few arguments, which `go build`
  rejected. It is now a closure over the remaining arguments, so it can be
  passed to `List.map` like any Sky function.
- **A Go `(T, bool)` result was described as a tuple.** `sky add` wrote the
  comma-ok result as `(T, Bool)` while the binding returns `Maybe T`. New
  surfaces say `Maybe T`. The checker reads a `(T, Bool)` payload in an
  older surface as unchecked, so both `Ok (Just v)` patterns and older code
  still compile; run `sky install` to refresh the surface.
- **The editor merged every project's Go FFI surface.** With two projects
  open, a package pinned by one project was used for the other. The LSP now
  keeps one surface per project and checks each file against its own.
- **`xtask harness`'s `coverage-ledger` gate expected 171 assertions** after
  `Sky.Core.Tuple` added a surface (172). The constant is current.

- **`Server.withHeader` changed the response it was given.** It wrote into
  the response's headers map, so two responses derived from one shared base
  value leaked headers into each other. It now returns a copy. Names that
  differ only in case (`x-a`, `X-A`) were stored twice and applied in random
  order; they are now one header, and the last write wins. A headers `Dict`
  built by hand with two spellings emits the canonical one, on every run.
  `Middleware.withCors` and `Server.withCookie` no longer write into the
  handler's map either. (`runtime-go/rt/rt.go`, `response_cookies.go`,
  `server_with_header_test.go`.)
- **A CORS preflight on a path with two routes got a 405.** `Server.get
  "/p"` plus `Server.post "/p"` are registered per method, so Go's router
  answered `OPTIONS` itself and `Middleware.withCors` never saw the
  preflight. The preflight now goes to the route whose method it names
  (`Access-Control-Request-Method`); one that names no served method still
  gets a 405 with `Allow`.
- **`Server.use` discarded its middleware.** It returned the routes
  unchanged, so `Server.use (Middleware.withCors ...) routes`, the pattern
  the docs show, served no CORS headers. It now wraps every route's handler.
- **An IPv6 `SKY_HOST` could not bind.** `SKY_HOST=::1` produced the address
  `::1:8000`; it is now `[::1]:8000`.

- **`sky doc --diagram wire` and `sky doc --api openapi` said Sky.Spa RPCs
  required the CSRF token.** They never did. The wire table's Access column
  now reads `same-origin`, and the OpenAPI operations name the `sky_sid`
  session cookie and the same-origin guard.
- **`scripts/console-live-e2e.sh` passed having run nothing.** `CONSOLE_LIVE_E2E_ONLY`
  matched one exact name, so a comma-separated list drove no scenario and
  the gate printed PASS. It now takes a list, refuses an unknown name, and
  fails when no scenario ran.

- **The docs and the generated FFI catalogue said Go bindings return a Task.
  They return `Result Error a`.** Every generated `sky-ffi/<pkg>.skyi` opened
  with "Every call returns Task Error a" through `Sky.Ffi.callTask`, and ended
  each binding with "runtime wrap: Task Error". Neither was true: a binding
  runs the Go call where the expression is evaluated and returns its outcome
  as a `Result`, and generated bindings are not called through `callTask`.
  The catalogue now says so, lists each binding with its real `Result` type
  (the one `kernel.json` records), and shows how to defer a call:
  `Task.lazy (\_ -> Pkg.call args) |> Task.andThen Task.fromResult`. The
  `Result` is deliberate: handling it at each call site marks where code
  leaves Sky's guarantees, so the stdlib stays the first choice. AGENTS.md,
  the project template and the `sky add` docs now say this in one short
  paragraph. The deferral example in `docs/ffi/boundary-philosophy.md`
  returned a Task from `Task.lazy`'s lambda and did not type-check; it now
  uses the form above (`rust/crates/ffi/src/gen.rs`,
  `skyi_describes_result_not_task`).

- **`Task.spawn` dropped panics.** A panic in a spawned task was recovered
  by a bare `recover()` and discarded, so a background loop could die with
  no trace. It is now written to the log as a classified panic line (class,
  errId, hint, and the production stack policy), the same line a panic in
  `main` produces; the caller and the process keep running
  (`runtime-go/rt/rt.go`, `panic_recover.go`, `task_spawn_log_test.go`).
- **AGENTS.md named a deleted file as the home of kernel-only module docs.**
  It said they were hand-curated in `rust/crates/project/src/kernel_api.rs`
  under a `kernel_api_covers_registered_kernel_functions` gate; both were
  deleted in v0.19. It now says the `.sky` file is the one doc source for
  every stdlib module and names the gates that guard it.

- **A healthy but quiet sessionless WebSocket was closed after 10 minutes.**
  The sessionless reaper judged a socket by the time of its last delivered
  frame only. A socket whose heartbeat pings are answered now counts as alive
  (and is never idle-reaped), as does a Task-owned socket whose reader is
  waiting on a full queue (`runtime-go/rt/sessionless_reaper.go`).
- **`Server.listen` served at the call instead of building a Task.** The
  kernel bound the port and ran `ListenAndServe` while its argument was
  being evaluated, so `Task.spawn (Server.listen port routes)` blocked the
  caller inside the server and the rest of `main` never ran. It now returns
  a Task like every other effect; `main = Server.listen …` is unchanged
  (`server_listen_deferred_test.go`).
- **A model holding a `Json.Value`, a `Decimal` or a `Money` was not stored
  by the DB-backed session stores.** Found while testing `Json.Decode.value`.
  Three defects: `Json.Value` has no exported fields, so gob refused it; the
  session-value check PANICKED on a `Value` holding an object (it read map
  keys through an unexported field); and the gob type walk skipped every
  SkyADT after the first, so the `decimal.Decimal` inside a `Money` was never
  registered. The sqlite, postgres and redis stores fell back to the
  in-process copy, and the session was lost on restart and invisible to other
  replicas. `Json.Value` now encodes itself (exact number text and object
  key order kept), the check skips types that encode themselves, the walk
  visits every instance that can hold an interface, and a restarted process
  registers `Json.Value` and `Decimal` at boot. Tested against memory, sqlite,
  redis (miniredis) and a real PostgreSQL, and across a process restart
  (`runtime-go/rt/json_value_gob.go`, `json_value_session_gob_test.go`). The
  Redis pub/sub payload walk had the same skip and is fixed the same way.
- **`cargo test -p xtask` failed: `Sky.Core.Tuple` landed with no Family-S
  cover.** The stdlib-coverage ratchet counted 75 dark modules against a
  ceiling of 74. `Sky.Core.Tuple` is pure, so it is now covered rather than
  excused: two corpus cases (nominal and boundary) assert every member against
  Elm's `Tuple` semantics (`corpus/manifest.toml` 485 -> 487 cases).
- **A `Secret` in a model is refused by name.** It was already never written
  (gob refuses a struct with no exported fields), but by accident of its
  layout and with gob's generic message. The session check now names the
  Secret and its path, and `Secret` refuses gob encoding explicitly, so no
  later field change can write one to a store in clear.

## v0.26.1 — the app's own admins open the Sky Console, and `SKY_CONSOLE_AUTH=app` is closed (2026-09-27)

### ⚠ Security

- **`SKY_CONSOLE_AUTH=app` let every request into the Sky Console.** Two
  defects together:
  - The gate compared the check's typed result tags against the strings
    `"Err"`, `"Nothing"` and `"Just"`. Typed `Result` and `Maybe` values carry
    an int tag, so no comparison ever matched. `Nothing` and `Err` were read
    as "allow", with an empty identity.
  - The check was handed a `map[string]any` where the typed code expects a
    `Request` record. The conversion panicked before the check ran.

  A request with no session answered 200 and got a console session cookie.
  The gate now fails closed: it allows only `Ok (Just identity)` with a
  non-empty `subject`, and refuses `Nothing`, `Err`, a panic, an empty
  subject and any value it cannot read. The check receives the same `Request`
  a `Sky.Http.Server` handler gets
  (`runtime-go/rt/console_auth_callback_decision_test.go`).

  **Migration.** If you ran `SKY_CONSOLE_AUTH=app` on an earlier version, your
  console was open: upgrade. `app` with no check now refuses every console
  request (it used to admit everyone). Add `App.withConsoleAuth` (below), or
  use `SKY_CONSOLE_AUTH=token`. The README's production example paired `app`
  with a token and no check; it now shows `token`.

### Added

- **`App.withConsoleAuth`: the app's own admins open the Sky Console.** With
  `SKY_CONSOLE_AUTH=app`, `App.withConsoleAuth check` gives the console gate
  to the app: `check : Request -> model -> Task Error (Maybe Console.Identity)`
  returns `Just` an identity for a user who may see the console. No console
  token to share. `model` is the visitor's signed-in model, so a TEA app whose
  sign-in lives in `model.session` decides from it: on Sky.Live it is the
  model of the live session the visitor's cookie names, on a `web:app`
  backend it is `init`'s model with the session fields read from the verified
  `sky_sid` cookie. An app with its own session cookie reads `req` instead.
  It works on every web target: Sky.Live (`web`, `desktop`, through the new
  `Live.withConsoleAuthModel`) and the backend of a `web:app` split, which
  registers it with the new `Server.setConsoleAuth` before it listens. The
  wasm client never contains it. Before this, `Std.App` had no way to set the
  check, and `withConsoleAuth` failed a `web:app` build as an unknown builder.
  `scripts/console-live-e2e.sh` runs it behind Caddy for Sky.Live and Sky.Spa:
  no session and a non-admin get 403 and no console session; an admin app
  cookie gets in; a visitor who signs in through the app as a user gets 403
  and as an admin opens the console; the live channel holds past 40 s; the
  admin is back in by itself after a backend restart. See
  `docs/skyapp/overview.md`.
- **The Sky.Spa console scenarios run the backend where it runs in
  production.** `console-live-e2e` started a split backend from `sky-out/`,
  where `../frontend/dist` does not exist, so the wasm client 404ed and the
  page never hydrated. The console-only checks did not notice. They now run it
  from `.split/backend`, as `sky run` and the deploy layouts do.

### Fixed

- **A Go FFI type named like one of the app's types checked clean and then
  panicked.** Under `import Net.Http as GoHttp`, an annotation
  `GoHttp.Client` fell back to its bare name, so an app that also declared
  `type alias Client = { … }` got its own record there: `useIt { name = "x" }`
  type-checked where a Go `*http.Client` belongs, and passing the real Go
  value built and panicked (`CoerceFailure: expected main.Main_Client_R, got
  *http.Client`). A type named through a Go FFI package now has its own
  identity in the checker (`go@Net.Http.Client`, printed `Client`; it is never
  the app's type), and the lowering gives it the Go-opaque shape (`any`), the
  same wildcard a pinned FFI signature gives a Go-opaque type. The record is
  rejected with `[E2001]`; the Go value flows between FFI calls and an
  annotated helper and runs. The coerce-floor census is unchanged on every
  row (75 of 75, narrow 12171, adapter 0). This touches the Go FFI boundary,
  the doc 14 §4.1 floor: the change was authorised by the user on 2026-09-29
  for this fix only. (`rust/crates/ty/src/sig.rs` `rewrite_alias_refs`,
  `ty/src/nominal.rs` `go_type`, `lower/src/goty.rs` `app_to_go`; tests
  `ffi_go_type_identity_flow.rs`, `ffi_result_check.rs`, reject corpus
  `ffi_go_type_is_not_an_app_type.sky`.)
- **A record alias from a `[dependencies]` path package was not a record in
  the `web:app` split.** The split's analysis loaded the fetched registry
  packages but not the path packages, so `import Geo.Shape exposing (Point)`
  named a missing module and the build failed with `[update] type mismatch:
  Point vs record` on a program `sky check` and the Sky.Live build accepted.
  The analysis now uses the build's dependency loaders (registry packages
  trusted, path packages type-checked as app code and reported under their
  own path), and a dependency's record type crosses the wire: `Shared`
  imports its module under a generated alias and derives its codec.
  (`rust/crates/project/src/build.rs` `load_registry_dependencies` /
  `load_path_dependency_sources`, `spa_split.rs`; test
  `a_record_alias_from_a_path_dependency_crosses_the_split`, which runs the
  RPC against the Sky.Live build.)
- **An error in code the split derived said only "the failure above is in the
  SYNTHESISED client entry".** The app's source type-checks before the split
  runs, so such an error is a defect of the split. The build now maps each
  diagnostic back to the user's construct: a definition carried over is
  reported at the user's file and line, a rewritten one at the user's
  definition, a generated one (`spaEncodeFollow_`, `spaModelBlank_`, …) by the
  construct it came from (`Msg`, `Model`, `init`, the routes) and where that
  is. (`rust/crates/sky/src/split_diag.rs`.)
- **An unresolved type name was reported as the type error it caused.** `p0 :
  Geo.Shape.Point` under a plain `import Geo.Shape` (the qualifier is
  `Shape`) printed `[p0] type mismatch: Int vs Float`: the unresolved name
  fell back to the stdlib's `Std.Ui.Canvas.Point`. The build now reports the
  `[E1001] Undefined name` first. (`rust/crates/project/src/build.rs`; test
  `resolve_unresolved_type_ref_flow.rs`.)
- **A node test of the Sky.Live island client never ran.**
  `island_delivery_js_test.go` carried an implicit `GOOS=js` constraint from
  its name and `//go:build !js` from its header, so it built for no target.
  It is `island_delivery_client_test.go` now (it passes), and
  `TestNoHostTestIsHiddenByAFileNameSuffix` fails on the next such file.
- **A Sky.Spa split warning printed its prefix twice** (`warning [sky.spa]:
  warning [sky.spa]: …`).

- **`Live.withAuthSliding` never re-issued the sliding token.** The same
  string-tag comparison read a typed `Maybe` revocation check as the `Maybe`
  value itself. Calling it panicked, the panic counted as "revoked", and the
  token never slid, so users were signed out at the end of the window. It now
  reads the typed tag.
- **The `Std.Live.Console` example did not compile.** It called
  `Auth.sessionFromCookie`, which does not exist, and set a `Live.app` record
  field that was removed. It now shows a working check.

## v0.26.0 — a native tool call can carry provider state to the next turn (2026-09-26)

### ⚠ Breaking changes

- **`Std.Ai.Provider.ToolCall` has a new field, `continuation : Maybe String`.**
  Some native tool wires need state from one response to send the next
  request: the OpenAI Responses API continues with `previous_response_id`, and
  Gemini needs each function call's `thoughtSignature` sent back. A provider
  sets `continuation` in its `chatTools` result, and `nativeToolLoop` hands it
  back in the `Called` and `Returned` turns of the next call. It is opaque to
  Sky, it goes through the durable journal with the call, and the tool
  executor never sees it. The built-in chat-completions backend sets `Nothing`
  and sends nothing new on the wire.

  **Migration.** A `customTools` provider that builds a `ToolCall` record adds
  the field: `{ id = …, name = …, arguments = …, continuation = Nothing }`. Code
  that only reads `ToolCall` fields needs no change. A durable agent run
  journalled by an older Sky resumes: the missing field decodes to `Nothing`
  (`rust/crates/sky/tests/ai_toolcall_continuation_flow.rs`).

## v0.25.21 — the build identity is automatic on every build path (2026-09-26)

### Fixed

- **The build identity is automatic for every build path.** In v0.25.20 the
  version, commit and build time reached the app only as `-X` linker flags on
  the `go build` that `sky build` ran itself. An app whose deploy extracted
  `git archive HEAD` (no `.git`), ran `sky build --target web:app`, then
  cross-compiled the backend's `sky-out/` with its own
  `CGO_ENABLED=0 GOOS=linux go build` reported
  `{"commit":"dev","builtAt":"unknown","skyVersion":"dev"}` in production, and
  a build with no `.git` reported `unknown` even from `sky build`. The stamp is
  now generated Go source (the `sky-out/skybuildinfo/` package), so any
  `go build` of `sky-out/` carries it. It is resolved once at the project root, and every
  build leg embeds the same values. The commit comes from `SKY_BUILD_COMMIT`
  (optional), else git in the project directory or any parent, else the commit
  variable your CI sets by default (`GITHUB_SHA`, `CI_COMMIT_SHA`,
  `CIRCLE_SHA1`, `BUILD_SOURCEVERSION` and eleven more), else `src-<hash>` of
  the project's source files. The build time comes from `SKY_BUILD_EPOCH`
  (optional), else the commit time, else the newest source file time. It is
  never the wall clock, so a no-change rebuild still links nothing.
  `/_sky/buildinfo` also reports `source` (`git`, `ci:<VAR>`, `content`,
  `override` or `ldflags`). Your own `-ldflags "-X sky-app/rt.buildCommit=..."`
  still wins. You configure nothing.
- **The gate build cache keys on the build identity.** Its key ignored the
  commit, the CI commit variables and source times, so a cache hit could
  restore a binary stamped with another commit. The key now includes the
  resolved stamp (`scripts/lib/gate-build-cache.sh`).
- **A slow Go module proxy no longer fails a release.** The release build
  fetched the `sky-ffi-inspect` modules inside `go build`, with no retry, and
  one TLS handshake timeout on proxy.golang.org failed the first v0.25.21 tag
  run after every gate was green. The fetch now retries up to five times with
  back-off, and the build then runs with `GOPROXY=off`, so it cannot reach the
  network again (`.github/workflows/release.yml`).
- **The exporter hot-path test counts slow calls.** It bounded the single
  slowest of 10,000 `Submit` calls, so one GC pause on a shared macOS runner
  failed it (p99 2.2 µs, one 64.7 ms sample). It now fails when more than 10
  calls take over 1 ms. That also catches a sparse stall the old bound let
  through: 25 calls slowed to 2 ms passed before and fail now
  (`runtime-go/rt/exporter_test.go`). The slow-spool test had the same 50 ms
  bound on its slowest call against a 100 ms spool delay, too close to
  separate noise from a synchronous write. The delay is now 1 s and the bound
  500 ms (`runtime-go/rt/exporter_spool_test.go`).

## v0.25.20 — Sky.Spa boots behind any proxy; streams outlive 30 s; the Console shows live data (2026-09-26)

A patch over v0.25.19. Two v0.25.19 changes broke a Sky.Spa app behind a proxy
that serves only the wasm from `dist/`: the client never booted. The fixes
below were tested against real deployment layouts (a real Caddy with HTTPS,
HTTP/2, compression, two upstream slots and a strict CSP; a whole-`dist/`
static host; a base path; a stale page after a redeploy) and against real apps
in their own deploy layouts. The same work found that the Sky Console showed no
data under console auth since v0.25.17, and that every `Server.listen` host cut
long-lived streams (the console, `Server.Stream`, WebSockets) every 30 s.

### Fixed

- **The Sky Console shows live data again when console auth is on.** With
  `SKY_CONSOLE_AUTH=token` or `app` (and always under `ENV=production`) the
  console header stayed on "Sky — · dev · uptime 0s" and every panel stayed
  empty (v0.25.17 – v0.25.19). The console's reads of `/_sky/console/api/*` did
  not send the internal token that the API requires, so every read was refused,
  and the failure was not shown. The console now sends the token, a failed read
  is shown under the header ("Telemetry read failed: …"), and the header says
  "waiting for telemetry" until the first read arrives.
- **Build identity is real.** `sky build` now stamps the app binary with the
  compiler version, the project commit and a build time. The console header
  and `/_sky/buildinfo` showed `dev` / `dev` / `unknown` before. The build time
  is the commit time of `HEAD`, never the wall clock, so a rebuild of unchanged
  sources links nothing again. For a build with no `.git` (for example a
  Docker context) set `SKY_BUILD_COMMIT` and `SKY_BUILD_EPOCH` (Unix seconds);
  without them both show `unknown`. An `-ldflags` already in `GOFLAGS` is kept,
  and then no stamp is written.
- **Streams are no longer cut every 30 s on a `Server.listen` host** (every
  `Sky.Http.Server` app and every `Sky.Spa` backend). The server's 30 s read and
  write deadlines cut the console's live channel, `Sky.Http.Server.Stream`
  responses (the Sky.Spa push topic) and WebSockets in the middle of the body.
  Behind a proxy this showed as "aborting with incomplete response … unexpected
  EOF" (Caddy) and `net::ERR_HTTP2_PROTOCOL_ERROR`, with the page on
  "Reconnecting" about every 33 s. Each stream now lifts the deadlines for its
  own connection.
- **A page whose session is gone recovers by itself.** After a restart with the
  `memory` session store (every redeploy), on a replica that never saw the
  session, after expiry, or when the console login refuses the stream, the
  live channel now gets one classified `session-lost` event. The page shows
  "Session ended. Reloading…" and reloads once, which starts a new session or
  shows the login form. If a reload does not help (a third loss in 60 s), the
  page stops and says so, instead of reconnecting for ever. The server logs
  each case at info as `live.sse.session_lost` with its reason. This applies to
  every Sky.Live page, not only the console.
- **One console login works across processes.** The console cookie key now
  depends on `SKY_CONSOLE_TOKEN` only. Two upstream slots, or the old and new
  process of a redeploy, accept the same console login. Before, a tab that
  moved to the other process was refused.

- **The Sky.Spa backend serves its own boot loader.** v0.25.19 moved the wasm
  loader into the file `/spa-boot.<hash>.js`, but only the frontend `dist/`
  held it. Behind a proxy that serves only the wasm pair (`*.wasm`,
  `/wasm_exec.js`) from `dist/` and forwards every other path, the backend did
  not answer the loader with script, the browser refused to run it, and the
  SSR page never became interactive. The backend now serves the loader from
  memory, as the Sky.Live runtime serves its client, with gzip, an immutable
  cache header and the runtime's security headers.
  Workaround for v0.25.19: serve `/spa-boot.*.js` from `dist/` at the proxy.
- **A missing Sky-owned asset is a 404, never a page.** A request for a stale
  `/spa-boot.<hash>.js`, a `/_sky/*.js` or `/_sky/*.css` that does not exist,
  or the wasm pair when `dist/` is not reachable, got the HTML of the SPA
  NotFound page (or of a Sky.Live page) with status 200. It is now a plain
  `404`, so a stale page fails loudly.
- **A root route parameter no longer captures the wasm pair.** With a route
  such as `App.route "/:slug"`, the backend sent `/wasm_exec.js` and
  `/main.<hash>.wasm` to the SSR handler, which answered with HTML. Those
  names now go to the `dist/` file server first.
- **The SSR page names the right wasm without the dist.** The backend found
  the frontend's `main.<hash>.wasm` by reading `../frontend/dist` at run time.
  A backend that could not reach the dist named `/main.wasm`, which does not
  exist, and the client never booted. `sky build` now writes the name into
  the backend before it builds it. An SSR split therefore builds its legs in
  order (frontend, then backend) instead of in parallel.
- **Sky.Live under a sub-path accepts events again.** With
  `SKY_LIVE_BASE_PATH` set behind a proxy that strips the prefix, the page
  embedded the CSRF token of a cookie the runtime never set, and every click
  was a `403`. The page now reads the token under the name the CSRF check uses
  for the same request path.
- **A committed static file serves without a hand copy.** The Sky.Spa backend
  mounts the app's declared static dir live (for runtime uploads) in front of
  the `dist/` copy of the same files. A deploy that shipped the binary and
  `dist/` got a `404` for every committed asset under that prefix until it
  copied them next to the binary. A file missing from a sub-path static mount
  now falls back to the `/` static mount at the same path.

`docs/skyspa/overview.md` ("Deploying behind a proxy") states which paths must
reach the backend and which a static host may serve.

### Removed

- The unused Go-side console data bridge (`hydrateInitialModel` and its
  helpers in `runtime-go/rt/console_app`). Nothing called it; its test passed
  while the real data path was broken.

### Tests

- `runtime-go/rt/console_app/console_live_data_test.go`,
  `runtime-go/rt/live_sse_session_lost_test.go`, a console cookie-key test, and
  build-stamp tests in `rust/crates/project`.
- `scripts/console-live-e2e.sh`: the console in a real browser, for a Sky.Live
  app, a Sky.Spa backend and an analytics fixture, directly and behind a real
  Caddy (HTTPS, HTTP/2, `encode zstd gzip`, `flush_interval -1`, two upstream
  slots, strict CSP). It checks live values, the Logs, Traces and Analytics
  tabs, 40 s with no "Reconnecting", and recovery from a backend restart. It
  runs in the nightly sweep and in the release `gate-web` job, and it fails on
  v0.25.19.

## v0.25.19 — unknown exports are compile errors; strict CSP with no inline script; App.withAppUrl for native shells (2026-09-26)

A patch over v0.25.18. Every fix has a regression test that failed before it.
No public function signature changes.

### Migration

- **A module may only expose what it defines.** An `exposing (…)` entry that
  names a value the module does not define, a type it neither defines nor
  imports, or constructors of a local alias is now the
  new error `[E1015] UNKNOWN EXPORT`. Before, such a program compiled and could
  panic at run time (below). Fix: restore the definition or remove the name
  from the list. Re-exposing an imported *type* is still allowed; re-exposing an
  imported *value* never worked (it compiled to `nil`) and is now rejected,
  so define a wrapper instead. See `docs/errors/E1015-unknown-export.md`.
- **A qualified type the module does not export is an error.** `M.Foo` in an
  annotation, where `M` neither declares nor lists `Foo`, and `Nope.Foo` with no
  such import, are now `[E1001]`. `import M exposing (Foo)` for such a `Foo` is
  `[E1011]`. Both used to resolve silently to an unrelated nominal type.
- If your app emitted `data-sky-eval`, it no longer runs. Use
  `data-sky-path` (URL sync), a Sky message, or a same-origin script file
  that watches for a marker element.
- A test or tool that read `var __skyCsrfToken = "…"` out of the page must
  read the `sky-live-cfg` JSON block instead.

### Compiler

- **A dangling export compiled and then panicked.** A module kept a deleted
  function in its `exposing` list and another module called it qualified
  (`Responses.decodeResponse body`). `sky check` and the editor reported
  nothing: the name was still published, the checker gave it a fresh type
  variable that the call site then fixed, and codegen emitted `any(nil)` for the
  function value, so the program panicked with `NilDereference`. Now the
  exporter reports `[E1015]` at the list, and independently every use is an
  unknown name at the use site (`[E1001]` for `M.x` and `exposing (..)`,
  `[E1011]` for `exposing (x)`), with a message that names the dangling export.
  Tests: `rust/crates/hir/tests/dangling_export.rs`, the reject fixture
  `dangling_export_value.sky`, and LSP `didOpen` / two-module tests in
  `rust/crates/sky-lsp/tests/`.
- **A Go-FFI function passed as a value compiled to `nil`.** `List.map
  Hex.encodedLen xs` or `r |> Result.andThen Stripe.addressLine1` passes the
  FFI function itself rather than calling it. Lowering handled only the call
  shape, so the bare reference became `nil` with a `foreign ref` warning, and
  the program panicked with `NilDereference` when the value was applied.
  `examples/13-skyshop` had four such sites on its Stripe shipping-address path.
  The value now lowers to a closure over the FFI wrapper, with each argument
  narrowed as the call form narrows it. Found while making lowering refuse
  `nil`. Test: `rust/crates/sky/tests/ffi_value_flow.rs` (it panicked on
  v0.25.18).
- **Lowering never emits `nil` for a name it cannot resolve.** A reference with
  no definition behind it, an error-recovery node, an unknown constructor, or a
  Go-FFI reference used as a value with no emitted form used to lower to `nil`
  (with at most a warning). Each is now a hard lowering error, so the build
  stops before `go build`: an internal compiler error for the shapes the
  front end already rejects, and the existing Go-FFI message for an FFI value.
  Test: `rust/crates/lower/tests/no_nil_for_unresolved_ref.rs`.

- **The Sky.Spa split no longer writes a dangling export.** When the split
  dropped a server-tainted binding (`head` reading an environment variable) from
  the client copy of a module, the module header still listed it. The split now
  removes every value a generated module no longer defines from its `exposing`
  list. Test: `prune_own_exposing_drops_values_the_module_no_longer_defines`
  and `web_app_drops_server_tainted_head_from_the_client`.

### Tooling

- **`sky doctor` no longer asks a library for an entry file.** On a project with
  `[lib]` in `sky.toml` and no `entry`, doctor reported "✗ entry file
  `src/Main.sky` does not exist". A library is imported, never run. Doctor now
  checks what a library needs instead (at least one `.sky` module under the
  source root) and still checks an `entry` the library names explicitly.
  Tests: two new cases in `rust/crates/sky/tests/doctor_flow.rs`.
- **`sky test` printed every compile error twice.** A suite passed by a relative
  path (`sky test tests/FooTest.sky`) loaded the `tests/` tree twice, because
  `tests` and its absolute path compared unequal, so each diagnostic appeared
  twice. The root is now canonicalised and the build checks a module reached
  twice only once. Test: `compile_error_in_a_relative_suite_path_is_reported_once`.
### Set the backend address a native shell loads — `App.withAppUrl` / `SKY_APP_URL`

The iOS, Android and desktop shells that `sky build --target mobile:ios`,
`mobile:android` and `desktop:<os>` generate hard-coded the backend address
(`http://localhost:8951/`, `http://10.0.2.2:8951/`). A device build showed a
blank web view, because a phone cannot reach the build machine's
`localhost`, and every build needed a hand edit of the generated `App.swift`
that the next build overwrote.

- New builder `App.withAppUrl : String -> App … -> App …` declares the
  address. The build reads it statically from the entry: a string literal or
  a top-level `String` constant, followed through local helpers. A value
  computed at run time is a build error that names the builder. On `web`,
  `tablet` and terminal targets it does nothing.
- `SKY_APP_URL` at build time overrides the builder. The desktop shell also
  reads it at run time.
- With neither set, the default is unchanged: `localhost` (iOS),
  `10.0.2.2` (Android), `127.0.0.1` (desktop) on `PORT` (8951 when unset).
- The value must be an absolute `http://` or `https://` URL with a host. The
  build refuses anything else and names the source. A missing trailing `/` is
  added.
- Plain `http://` to a host that is not local gets an iOS
  `NSExceptionDomains` entry and an Android network security config for
  exactly that host (never `NSAllowsArbitraryLoads`), plus a warning to use
  `https://` for a production device build. An `https://` address permits no
  cleartext on Android.
- The build summary prints the address and its source, for example
  `loads https://app.example.test/ (App.withAppUrl)`.
- When the load fails, the iOS and Android shells show a native message with
  the URL and the error instead of a blank page.

See `docs/skyapp/overview.md` and `docs/sky-toml.md` (`SKY_APP_URL`).
### Every page works under a strict Content-Security-Policy (no inline script)

Sky now runs under `script-src 'self' 'wasm-unsafe-eval'` with no hashes, no
nonces, no `'unsafe-inline'` and no `'unsafe-eval'`. A reverse proxy that sent
that policy used to break the Sky Console ("Executing inline script violates …
script-src"), every Sky.Live page and every Sky.Spa page, because their scripts
were inline.

- **Sky.Live** (and so the Sky Console, a Live sub-app): the client is now the
  same-origin file `/_sky/live.<hash>.js` (under the base path for a sub-app,
  for example `/_sky/console/_sky/live.<hash>.js`), cached as immutable. The
  session id, CSRF token, base path, view id and banner settings are in a
  `<script type="application/json" id="sky-live-cfg">` block that the client
  reads. The browser downloads the client once per runtime version, not on
  every page load.
- **Sky.Spa**: the wasm loader is the file `dist/spa-boot.<hash>.js` (next to
  `wasm_exec.js` and `main.<hash>.wasm`, precompressed with them). Both
  `dist/index.html` and the SSR page load it with
  `<script src="/spa-boot.<hash>.js" data-wasm="/main.<hash>.wasm">`. Static
  hosting needs no change: it is a normal file in `dist/`.
- **Fallback console shell** and **`sky doc --serve` / `--export`**: their
  scripts are files too (`/_sky/console-shell.<hash>.js`,
  `api/search.<hash>.js`).
- **`data-sky-eval` is removed.** No runtime path calls `eval` or
  `new Function` any more. Use `data-sky-path` for URL sync, or an event
  that the app handles. `examples/13-skyshop` is migrated.
- **New: `SKY_CSP=strict`** makes the runtime send a strict policy itself
  (Sky.Live pages, `Sky.Http.Server` responses and static files), for an app
  with no proxy. It is opt-in: unset, the headers do not change. It never
  overwrites a policy that the app already set. See `docs/sky-toml.md`.
- **Bundled apps rebuild when their source changes.** `sky doc --serve`,
  `sky doc --tui` and the console hub cached their built app by version
  alone, so a compiler whose bundled source or runtime changed within one
  version served the old app. The cache key now also carries the embedded
  asset fingerprint. `rust/crates/sky/tests/doc_flow.rs` found it: the stale
  doc server answered 404 for the new search script.

Regression tests: `runtime-go/rt/csp_strict_test.go` (no inline executable
script on the Live, Spa and console pages; no `eval` / `new Function` in
any runtime script; the `SKY_CSP` contract), the Rust tests that pin the
dist loader to the runtime copy, and `scripts/csp-e2e.sh` (the Console's six
tabs, a Sky.Live page, a `Std.Ui` form with CSRF, and both Sky.Spa boot
paths in Chromium, through a proxy that sends the policy and with
`SKY_CSP=strict`, with zero `securitypolicyviolation` events). On the
previous runtime the e2e reports a `script-src` violation and a dead page
for every scenario.

## v0.25.18 — Sky.Spa restores only for the same user; pages hydrate in place; far less build memory; LSP hover (2026-09-25)

A patch over v0.25.17. Every fix has a regression test that failed before it.
No public function signature changes.

### Migration

- **Sky.Spa saved state now belongs to one signed-in identity.** A `web:app`
  app restores its saved model on a full load only when the session identity
  it was saved under equals the identity the server sends. Signing in, signing
  out or a different user in another tab restores nothing, deletes the saved
  copy and starts from the server's page. A basket filled before sign-in is not
  carried over. The storage key is now `sky:spa:model:v2`; the old
  `sky:spa:model` key is deleted on the first load, so every user starts once
  from the server's page after the upgrade. See `docs/skyspa/overview.md`,
  "Client persistence and identity".

### Sky.Spa (`--target web:app`)

- **A full load could show another person's data.** `localStorage` held one
  model for every tab of an origin. With a practitioner signed in in one tab
  and a patient link (another session identity) in a second tab, a full load of
  the first tab restored the patient's page and data under the practitioner's
  session. Found in a real app. Fixed by the identity rule above. Tests:
  `runtime-go/rt/spa_persist_identity_test.go` and the two-tab
  `spa-identity-slot` step of `scripts/spa-restore-e2e.sh`.
- **Pages hydrate in place on a real app.** Two causes made the client throw the
  server's page away and rebuild it (`[sky.spa] SSR hydrate skipped, full
  rebuild`):
  - Std.Ui emitted nestings the HTML parser rearranges, for example the `el`
    label of a `Ui.link` inside a `Ui.paragraph` (`<p><a><div>`). Inside a
    paragraph a block element now renders as a `<span>` with the same style,
    and a nested link, button, form or heading gets a tag the parser keeps. The
    page looks the same. 136 container/child pairs rearranged before; none do
    now (`tests/Std/UiParserSafeNestingTest.sky`).
  - From a visitor's second load on, the server puts a `__sky_csrf` hidden input
    first in each POST form. The client now steps over exactly that input and
    keeps it when it patches the form, so a form posted before the client runs
    stays valid.
- **With JavaScript off, the page was covered by the "Loading…" overlay
  forever.** A `<noscript>` style now hides it, so links and native form posts
  work.

### Tooling

- **Go builds a large app with far less memory.** On a 22k-line Sky.Spa app,
  one `go tool compile` of the backend's generated `main` package peaked at
  5.6 GB, the embedded console's package at 4.8 GB with Go inlining on, and
  `go build` can run two such compiles at once: enough to crash a 16 GB
  machine. Two generated shapes caused it, both nests of closures that Go's
  inliner copies once per level. A tail `if` / `case` / `let` was an
  immediately-called closure, so an `else if` chain or a `case` of `case`s
  nested one per level (the app's `update` became 7,871 closure bodies); these
  are now plain Go statements. A curried value of three or more arguments (a
  record constructor handed to `Codec.object`: 74 nested closures for a
  74-field record) is now one closure over an argument slice (`rt.CurryN`).
  Behaviour is unchanged. Measured with `go build -p 1`, go1.26.1:
  `main` 5.6 GB / 18.3 s → 2.2 GB / 6.7 s; the console 4.8 GB / 10.8 s →
  0.5 GB / 1.4 s with inlining on; `link` 3.4 GB → 0.7 GB. Tests:
  `rust/crates/sky/tests/go_compile_shape.rs` (closure depth and a measured
  compile budget), `rust/crates/lower/src/shape.rs`, `runtime-go/rt/curry_test.go`.
- **`sky build` limits `go build -p` to what memory holds.** When the available
  memory does not hold one compile per CPU plus 1 GB, `sky build` passes
  `go build -p <n>` with the number of compiles it holds (at least 1). The
  per-compile peak is estimated from the size of `main.go` and raised to the
  largest Go process measured on earlier builds (`sky-out/.sky-go-peak-bytes`).
  `SKY_GO_BUILD_JOBS=<n>` sets it yourself, and a `-p` in `GOFLAGS` is kept. The
  decision is printed under the `--timings` table.
- **The compiler uses far less memory on a large module.** The backend leg of a
  22k-line Sky.Spa app (its generated `Shared` module has 12,300 lines) peaked
  at 6.6 GB in `sky` and the memory guard stopped it. It now peaks at 0.74 GB,
  and typecheck plus lowering take 15 s instead of about 60 s. A 10k-line app's
  backend leg falls from 534 MB to 145 MB. The cause was one shape: each step of
  a `Codec.object … |> Codec.field …` pipeline has a type that holds the full
  record constructor, and the compiler kept one expanded copy per expression.
  The per-definition type tables and the Go-type memo now share equal types,
  `resolve` no longer copies a whole module per call, and the call-site record
  harvest reads back only the call arguments it needs. The emitted Go is
  byte-identical. Test: `rust/crates/project/tests/large_module_memory.rs`.
- **`--timings` shows peak memory.** Each phase line now also gives the
  process's peak resident memory when the phase ended, so the phase that
  allocates is the first one whose figure jumps.
- **`sky lsp` hover and go-to-definition.** A record field now answers in a
  record literal, an update, a pattern, a `type alias` declaration and a
  `.field` accessor, not only at `r.field`. It shows the declared type
  (`user : User`) and names the alias. Go-to-definition reaches a field of an
  alias in another module. A function hover includes its `-- |` doc comment,
  and a builtin or kernel function (`identity`, `modBy`) shows its type instead
  of `?`. A type hover shows the declaration and its doc, not only `type Name`.
  A qualified type (`T.User`), a type variable, a builtin constructor (`Just`)
  and `True`/`False` now answer. Renaming a local bound by a record pattern
  (`{ age }`) is refused, because it would rename the field. Test:
  `rust/crates/sky-lsp/tests/hover_matrix.rs`.
- **Faster rebuilds and smaller server binaries.**
  - A rebuild with no change no longer re-links both Sky.Spa halves: on a
    10k-line app it takes 4.4 s instead of 32 s.
  - The `.gz` / `.br` files are cached by content, so brotli level 11 runs only
    when the wasm changes. The level is unchanged. `sky run` skips them.
  - Every Sky.Live and Sky.Spa server binary shrinks from 229–499 MB to about
    62 MB, and links faster. The embedded Sky Console's generated closures made
    Go emit symbol names of up to 50 MB; with the closure shapes above gone, the
    longest name is about 200 bytes with inlining on.
  - New `sky build --timings` (or `SKY_TIMINGS=1`) prints the time of each
    build phase.
- **The two Sky.Spa halves build in parallel only when memory allows.** Each
  half needs its `sky` process (which stays in memory while its `go build`
  runs) plus its largest Go compile. The halves run together only when free
  memory holds both halves plus 1 GB, otherwise one after the other; in
  parallel each half's `go build -p` is set from the memory both share. The
  figures are estimated from the generated sources and raised to what the
  previous build measured. The 22k-line app now needs about 4.7 GB for both
  halves, so it builds them in parallel on a 16 GB machine.
  `SKY_BUILD_SERIAL=1` forces serial and the new `SKY_BUILD_PARALLEL=1` forces
  parallel. The build prints its choice.
- **One `sky` version no longer wipes another's Go build cache.** A `sky` with a
  different embedded runtime ran `go clean -cache` on the shared
  `~/.sky/go-build`, so two versions in use at once forced each other into cold
  compiles. The cache is content-addressed, so the clean is gone; the size cap
  and Go's own trim still reclaim old entries.

### Sky Console

- The Console's generated Go (`runtime-go/rt/console_app/main.go`) had drifted
  from its Sky source since v0.25.16, so the shipped Console did not have the
  newer stdlib and compiler fixes. It is regenerated and checked in a browser
  (all six tabs). `ci-green` now regenerates it on every commit and fails on
  any difference.

### Gates and CI

- **The memory guard watches the Go compiler.** `scripts/mem-guard.sh` watched
  the `go` command, but `go build` does its work in child processes
  (`compile`, `link`, `asm`, `cgo`), which it did not see. It now applies the
  same per-process limit to them, matched by their `…/pkg/tool/<os_arch>/` path
  so an unrelated `link` binary is never a target
  (`scripts/test-mem-guard.sh`).
- **The release workflow runs the full suite again.** A "lean release" setting
  had switched off the workspace tests, T1, both T2 jobs and the falsifier
  proofs at release time, so v0.25.17 was tagged without them (they passed
  afterwards in a nightly run on the tag). They are back, and the release
  workflow now also runs the browser and terminal tests, `verify-all-web`,
  `doc-examples`, the Postgres race tests and falsifier proofs for T2–T4. A new
  test fails if a release gate is switched off or dropped from the release's
  `needs:`.
- **Falsifier proofs are incremental.** Each proof records a hash of the gate's
  inputs; a run proves again only the gates whose inputs changed (`--all` proves
  every gate, and nightly and release pass it). Two harness bugs are fixed: a
  gate with two mutations was recorded by the last one alone, and two runs at
  once could overwrite each other's results.
- **The release workflow now passes on the full suite.** With every gate back on,
  several jobs had outgrown their time limits or had never run in a release:
  - `verify-ci-green` listed a commit's check runs without paging. A commit
    with more than 30 check runs hid `ci-green` on page 2, so a release was
    refused although `ci-green` had passed. It now asks for `ci-green` by name.
  - The gate harness hung while hashing proof inputs for a large gate set. It
    wrote the whole path list to `git hash-object --stdin-paths` before reading
    its output, so the two blocked each other once the pipe filled. Two release
    jobs sat silent until their time limit. The list is now written from a
    thread; a test hashes 5,000 long paths under a 60 s limit.
  - The harness prints each gate's verdict and time as it finishes, so a job
    stopped at its limit shows what ran.
  - T1 runs as four parallel shards, and the workspace tests, the corpus gates
    and the falsifier groups are split so each job fits its limit. A workflow
    test fails if a T1 gate is in no shard.
  - The real-database tests install pgvector, as the nightly job does.
  - `coerce-floor --bless` kept only the first two recorded transitions in the
    golden's header and deleted every later one. It now keeps the header.
  - The coverage ledger named whichever mutation of a multi-mutation gate was
    recorded last, so a falsifier run earlier in the same CI job made
    `coverage-ledger --check` fail on an unchanged tree. It now names the first
    mutation the registry declares.
- **`scripts/gates-for-change.sh`** picks the narrowest gates for the files a
  change touches, for local runs.
- **Gates share built examples** through a content-keyed cache
  (`scripts/lib/gate-build-cache.sh`; `SKY_GATE_CACHE=off` disables it).

## v0.25.17 — app-surface soundness sweep: Sky.Live, Sky.Spa, Std.App, Sky.Tui/Cli (2026-09-24)

A patch over v0.25.16. A bug in a Sky.Spa button (a re-rendered row kept sending
the message from its first render) started a full audit of every app surface
against "if it compiles, it works". Six audits reproduced every defect listed
here in a real browser or a real terminal; the full list, with the test for each
fix, is `docs/history/v0.25.17/audit-register.md`. Every code fix has a
regression test that failed before it, and two real apps (a shop and a
multi-tenant clinic app, both `web:app`) were run end to end in a browser
against v0.25.16 before the tag; documentation fixes and layout-only
example fixes were checked by hand. The new browser and terminal gates run
nightly. No public function signature changes.

### Migration

Three kinds of program that used to compile and then fail at run time are now
compile errors:

- **`[E2010]` — `onSubmit` handler.** `onSubmit` takes a `Msg`, a `record -> Msg`,
  or a `Dict String String -> Msg`, and every record field must be `String`,
  `Int`, `Float`, `Bool`, or a `Maybe` of those. `onSubmit 42`, or a record with a
  `List` field, used to crash or deliver zeroes. Fix: give the form record only
  those field types, and name each control after its field (`Ui.name "age"`).
  At run time a submitted field decodes strictly: a `String` with no control is
  `""`, an unticked box is `False`, an empty `Maybe` is `Nothing`, and a number
  that is missing or does not parse drops the submit with a logged `FormDecode`
  error (it used to arrive as `0`).
- **`[E2011]` — pub/sub payload mismatch.** On a literal topic, every
  `Cmd.publish` and `Sub.subscribeTopic` must agree on the payload type. The
  error names both sites. Fix: publish the type the subscriber decodes.
- **`[E1014]` — unknown operator.** Sky has no `!=`. "Not equal" is `/=`. Any
  other operator used to compile and then run as an arithmetic `+`, so `s != ""`
  crashed the first time it ran. Fix: write `/=` (the error names the
  operator and gives the Sky spelling).

`sky check` now checks the same target a bare `sky build` builds (`--target`,
else `[app] target` in `sky.toml`, else `web`). A terminal-only `App.app` that
sets neither and has no `App.withNotFound` used to pass a bare `sky check` and
then fail `sky build`; now both report the missing not-found page. Fix: add
`[app] target = "terminal:tui"` to `sky.toml`, or `|> App.withNotFound ()`.

One public type gained constructors, which breaks an exhaustive `case` over it:

- **`Std.Durable.SnapshotEvent`** now has `RestoreFailed Error` and
  `PersistFailed Error`, next to `Restored` and `Persisted`. Before, a snapshot
  that no longer decoded (after a `Model` field was added or renamed) arrived
  as `Restored Nothing`, and a failed write arrived as `Persisted`. The app
  could not tell either failure from success. `applyRestore` handles both by
  keeping the current model. If you match `SnapshotEvent` yourself, add the two
  arms, show the error, and do not `snapshotCmd` over a snapshot that failed to
  restore, because that write replaces the only copy of the old data.

Two examples had these defects: `08-notes-app` passed a string to `onSubmit`,
which never ran, and `13-skyshop` used `!=` in sixteen places, so filtering
products crashed.

### Sky.Live (`--target web`) and the desktop webview

- An element with two or more handlers (for example `onChange` and `onEnter`)
  dispatched the first handler for every event. Each event now resolves its own
  handler.
- A click that crossed a re-render on a slow network could act on another row.
  Each render has a version. A click resolves against the render the user saw,
  and a click on an expired render is dropped, never replaced by another
  message.
- Setting an input to `""`, unticking a checkbox, or moving a radio from the
  model now updates the page. A value the model sets on the focused input
  applies once the server has acknowledged the user's keystrokes. As in Elm,
  the page writes an input only when its rendered value changes, so text the
  user types stays even when `update` does not store it.
- `Ui.onFile` and `Ui.onImage` dispatch. Every event type the view declares is
  bound. Enter no longer overtakes the last typed characters. A cleared number
  input sends `""`, not `"0"`. IME composition dispatches once, on commit.
- The session is persisted after every dispatch path (command results, timers,
  pub/sub, streams). Subscriptions restart after a server restart. Out-of-order
  SSE frames are applied in order. `withNotFound` works on every request. A
  crash in `update` shows a small banner. Two tabs on different routes no longer
  share one route after a reconnect.
- The dev "Console" badge no longer breaks in-app navigation. It sat between
  the page and its script, so a `sky-nav` pasted the whole document into the
  page (a second badge, and "script revival rejected" warnings). It is now a
  small tab on the right edge, clear of app controls.
- Text typed right after an update cleared the field (Enter to send, then keep
  typing) is kept under the cleared value, not lost or run together. A retried
  event keeps its original order. A burst of clicks queued on one render (30
  taps) resolves against that render, where the late ones used to be refused.
- With `withDurable` and `withRequest`, a restore no longer replaces the
  fields `withRequest` derives from the current request.

### Sky.Spa (`--target web:app`) and the auto-split

- Security: `App.withGuard` attached through a helper function was dropped with
  no warning. The compiler now reads the `App` value from the syntax tree, and
  any builder it cannot account for fails the build. The guard sees every field
  it reads, and it also runs on the client for client-only messages.
- Server calls run in dispatch order, are built when they are sent, and never
  overwrite an edit the user made while a call was in flight.
- A follow-up command from a server branch now runs. The client dispatches the
  follow-up messages. Retry never repeats an action the server already ran, and
  it keeps every failed call in order.
- Every `web:app` app saves its model for a reload. On reload, the fields the
  server settled for that page (the session fields, `withRequest`, and the
  finished `init` and `onNavigate` chains, which the page names) come from the
  server's first paint. Every other field keeps its saved value, and a page the
  server did not load still loads its data.
- A server branch that returns a let-bound command, or `Cmd.batch` over
  `List.map`, is read exactly. When a command still cannot be read, a follow-up
  message with no wire codec is a build warning, not an error, and at run time
  the backend drops it with a logged `SpaFollowUpOutsideWire` error.
- A failed sign-in (a branch that keeps the model and sets an error) no longer
  resets fields such as the current page. The request carries the whole model
  when a branch answers with it.
- `Cmd` from the prelude (no `import Std.Cmd`) is analysed like `Std.Cmd`. A
  message that `init` or the navigation hook dispatches is never removed from
  the client.
- `import Std.App as A` and an inline `App.run (App.app …)` work. A second app
  value in the entry file no longer replaces fields. `sky check` checks the
  target a bare `sky build` builds.
- Hydration verifies text as well as structure. Adjacent text (`text "a"` next
  to `text b`) and a valued `Input.multiline` now hydrate; before, every such
  page was rebuilt on load. Route parameters decode the same
  way on the server, on the client and in Sky.Live.
- A page the server rendered from its data is no longer repainted empty and
  loaded again: the client boots from the server's model, and it does not run
  `init` or `onNavigate` again when the server finished them (the page says
  which). An app whose `onNavigate` changes the view now hydrates instead of
  rebuilding.
- A record alias whose field names an imported record type (`{ messages : List
  Message }` with `Message` from another module) could resolve that field to a
  stdlib type of the same name. The generated server response then carried
  empty records, so a chat history loaded as blank rows. Field types now
  resolve through the importing module, as the type checker does.

### Shared diff (all web targets)

- Keyed rows (`Std.Ui.Keyed`, named form fields) keep their identity. A new
  children patch reuses DOM nodes, so a row that changes key never keeps a stale
  id, and a focused input keeps its text and focus when siblings are inserted.
- A changed root tag, a style change from `Ui.onPseudo`/`Ui.breakpoint`, and a
  select whose options re-render are all patched correctly.
- A button whose handler changes in place no longer keeps its old, released
  listener ("call to released function" on Sky.Spa).
- A form whose submit handler or `action` differs from the form that was in the
  same place gets new, empty fields. A typed password no longer shows in the
  next page's field of the same name.
- On Sky.Spa, key events carry the key, `onCheck` carries the Bool, and a
  re-rendered button always sends the current message.
- `Ui.onKeyDown` no longer crashes the view. The stdlib is now type-checked
  against its own annotations, which is how that defect was found.
- Checkbox and radio labels are real `<label>` elements, so a click on the label
  toggles the control.
- Every `Std.Ui` radio group names its radios (the group's `Ui.name`, else a
  stable id), so the browser groups them: one selection, and the arrow keys
  move within the group.

### Terminal (`terminal:tui`, `terminal:cli`, `App.tui`, `App.cli`)

- Security: `App.withGuard` is enforced on `terminal:cli` and `App.tui`.
- `App.withDurable` works on the TUI. A snapshot that no longer decodes after a
  model change is kept on disk and logged, never reset to `init` and
  overwritten. This also covers Sky.Live.
- Keys that arrive together use the current screen. Focus follows the element,
  not its list position. Forms submit (`Ui.onSubmit`, `Ui.onEnter`),
  `Input.multiline` is editable, and sliders show and step their value.
- Input split across reads (a paste, a multibyte character, an escape sequence)
  no longer freezes the app or loses characters. Alt keys decode, and Ctrl-C
  always quits.
- `Ui.width` on an input no longer makes the view 50,000 rows tall. Every update
  repaints. Focus markers no longer cover the label.
- Every `Sub.every` runs, on every target, and a timer that is still requested
  keeps running across updates. `Cmd.publish` / `Sub.subscribeTopic` work in
  the terminal loops. The CLI waits for running commands at end of input.
  `App.withInput` works on the TUI.
- A desktop window whose server fails to start exits at once and names the
  cause, instead of waiting about 50 seconds. A `Ui.html` node shows its text
  in the TUI, not `[raw]`.

### Gates

New nightly gates: `tui-e2e.sh`, `spa-vdom-identity-e2e.sh`,
`live-client-e2e.sh`, `spa-rpc-consistency-e2e.sh`, `ui-forms-e2e.sh`,
`spa-stale-handler-e2e.sh` and `spa-examples-e2e.sh`. A new Go test runs 20,000
random tree transitions through Go models of the Sky.Live and Sky.Spa appliers,
with zero mismatches; the shipped appliers are covered by the browser gates.
The `coerce-floor` golden moves by +141 `narrow` net (12850 to 12991); adapter
and dispatch stay at 0. The golden header records the source of every row that
moved (new stdlib code paths, changed examples, and -17 in 13-skyshop from the
removed `!=`).

New public builders: `Std.Cli.withGuard` and `Std.Tui.withOnLine` (the terminal
backends for `App.withGuard` and `App.withInput`). `Std.Spa` gains `rpc`,
`rpcWith`, `followUps`, `reportError`, `withGuard`, `withPersistDecoder` and
`withPersistSeedFields`, which the auto-split emits into generated code; apps
do not call them directly.

## v0.25.16 — the Sky-managed Go build cache is never cleaned under a running build (2026-09-23)

A patch over v0.25.15. `sky upgrade` is safe from any v0.25.x — a dev-tooling
fix, no source-breaking change and no change to emitted code.

Sky keeps its own Go build cache (`~/.sky/go-build`) and cleans it when the
compiler's embedded runtime changes or the cache goes over its size cap. That
clean used to run with no coordination, so a `sky build` starting while another
one was compiling could wipe the objects the other was reading: `go` then failed
with "could not import X: no such file or directory" and "package X is not in
std", and the failure looked random (it hit the release gate suite, where tests
build in parallel, and could hit a `--target web:app` build whose two legs run
concurrently). The cache dir now carries an advisory lock: every `go build` holds
it shared for its whole run, and a clean takes it exclusively or skips until the
next build. Nothing changes for a user-set `GOCACHE`, which Sky never manages.

## v0.25.15 — build the Sky.Spa two legs serially to fit a small CI runner (2026-09-23)

A patch over v0.25.14. `sky upgrade` is safe from any v0.25.x — a dev-tooling
addition, no source-breaking change and no change to emitted code.

Adds `SKY_BUILD_SERIAL` for Sky.Spa builds. A `sky build --target web:app` builds
the backend and frontend legs concurrently. Each leg is a whole `sky build` (a
large Sky front-end plus the Go toolchain), so the concurrent peak is roughly the
sum of the two — enough to OOM-kill the build on a small hosted CI runner (2
cores / 7 GB), while it passes on a laptop. Set `SKY_BUILD_SERIAL=1` to build the
legs one after the other, trading wall-clock for a memory peak of the larger leg
instead of their sum. The default is unchanged (concurrent); only the environment
variable opts into serial. Use it where a private-repo CI runner cannot hold the
concurrent build.

## v0.25.14 — a tuple built in a lambda no longer panics; a clear error for an un-derivable Codec.auto (2026-09-23)

A patch over v0.25.13. `sky upgrade` is safe from any v0.25.x. Two fixes, both
closing "if it compiles it works" breaks found in a real app.

Fixes a runtime panic on a tuple built inside a lambda. A tuple of four to nine
elements built in a lambda passed to a type-erased higher-order function — for
example `Maybe.map (\r -> ( r.days, r.unit, r.price, r.package )) (List.head
rows)` — type-checked but panicked at run time with `CoerceFailure — rt.T4[…]
cannot be cast to …`. The lambda's result type is erased, so the tuple's element
types erased with it, and the runtime's tuple narrowing only covered 2- and
3-tuples; a 4-to-9-tuple hit a strict cast and panicked. The narrowing now covers
all tuple sizes. The workaround (mapping the fields one at a time) is no longer
needed.

Turns an un-derivable `Codec.auto` into a compile error. `Codec.auto` derives a
codec by reflecting over a witness record value. When a `List <Record>` field's
witness list is empty (`items = []`) and nothing pins the element type, the
element used to erase to `any` and the built binary panicked at decode with
`Codec.auto: cannot decode kind interface`. The compiler now reports this at
compile time as `[E2009]`:

```text
-- UN-DERIVABLE CODEC ELEMENT ---------------------- src/Main.sky:21:41 [E2009]

`Codec.auto` cannot derive an element codec for this `List` field: its element
type is not determined here.
```

Fix it by annotating the codec binding (`myCodec : Codec MyRecord`), giving the
witness a non-empty list, or setting the field's codec explicitly (`Codec.list
<elementCodec>`). This fires only when the element is genuinely undetermined — an
annotated binding, a non-empty witness, and a polymorphic codec helper are all
accepted. (The nominal case that reflected over a named record type was already
fixed in v0.25.12; this closes the remaining unannotated case.)

## v0.25.13 — a clear error when you ask for a type's private constructors (2026-09-22)

A patch over v0.25.12. `sky upgrade` is safe from any v0.25.x — a diagnostics
fix, no source-breaking change and no change to emitted code.

Fixes a baffling error message. When you write `import Std.Ai.Provider exposing
(Provider(..))` — asking for the constructors of a type the module keeps opaque
(`Std.Ai.Provider` exposes `Provider`, but its constructors are private) — the
compiler used to bind no constructor, so a later bare `Custom` in your code fell
through to an unrelated same-named constructor in scope (`Std.Ui`'s `Custom Int
Int`), and you got a mismatch like `Int -> Breakpoint vs Provider` that named
neither the real cause nor the offending import. The compiler now reports the
cause at the import itself:

```text
-- OPAQUE TYPE -------------------------------------- src/Main.sky:6:35 [E1013]

module `Std.Ai.Provider` exposes the type `Provider` but not its constructors
```

Like the ambiguity cause (`E1012`), this is reported ahead of the downstream type
error it would otherwise hide. Use the module's own API (here `Provider.custom`
and friends) instead of the private constructors.

The same check uncovered a real under-exposure in the standard library:
`Std.Ui.Responsive` exposed the type `DeviceClass` but not its constructors
(`Phone | Tablet | Desktop | BigDesktop`), even though user code is meant to
pattern-match on them. `Std.Ui.Responsive` now exposes `DeviceClass(..)`, so
`import Std.Ui.Responsive exposing (DeviceClass(..))` and matching on `Phone` work
as intended. No other standard-library type was affected.

## v0.25.12 — a project type may share a stdlib type's name again (2026-09-22)

A patch over v0.25.11. `sky upgrade` is safe from any v0.25.x — a codegen
correctness fix, no source-breaking change.

Fixes an "if it compiles it works" break. A project type whose BARE name matched
a stdlib type — for example a `type Turn` in your own module, while
`Std.Ai.Provider` also has a `Turn` — could mis-compile. The emitted Go struct
for a stdlib record (here `Provider`'s custom-implementation struct) named the
field's type after the PROJECT's type (`Core_Turn_Turn`), while the function
value assigned to it, lowered inside the stdlib module, correctly used the stdlib
type (`Std_Ai_Provider_Turn`). `sky check` passed but `go build` rejected the
struct literal (`cannot use func(…) as func(…) value in struct literal`). The
cause: a type declaration lowered its field and constructor-payload types without
its declaring module set, so a bare name resolved through the flat, last-writer-
wins nominal map instead of the module-scoped one that function bodies already
use. Declarations now resolve the same way, so a bare name prefers its own
module's type. The workaround (rename your type, or qualify the constructor) is
no longer needed.

## v0.25.11 — Spa `sky run` shares one persistent embedded cluster (2026-09-22)

A patch over v0.25.10. `sky upgrade` is safe from any v0.25.x — a dev-tooling fix,
no source-breaking change and no runtime behaviour change for a deployed app.

Fixes the embedded PostgreSQL data dir for a Sky.Spa `sky run`. A `web:app` /
`desktop` run spawns the generated backend from `.split/backend`, and the runtime
defaults its data dir to `<cwd>/.skydata` — which was `.split/backend/.skydata`,
INSIDE the build tree that every rebuild wipes. So an `--embed` cluster (and the
`--embed` session-secret file) were recreated on each build, and `sky db ps` —
which looks beside the project — never saw them. `sky run` now points the
spawned backend at the project's own `.skydata` (an absolute path), so every
target shares one persistent cluster outside the wiped tree and `sky db ps` sees
it. A `SKY_DATA_DIR` you set yourself still wins. This only affects local
`sky run`; a deployed app (which consumes a DSN or runs `./app --embed` directly)
is unchanged.

## v0.25.10 — faster type lowering on record-heavy apps (2026-09-22)

A patch over v0.25.9. `sky upgrade` is safe from any v0.25.x — a compile-speed
change only. The emitted Go is byte-for-byte identical to v0.25.9 (verified
across the whole example + app corpus by the `coerce-floor` census), so there is
no source-breaking change and no behaviour change.

Speeds up the type-lowering phase of every build. The compiler maps each Sky
type to its Go type, and the record-to-nominal resolution that dominates that
map used to run once per record OCCURRENCE — the same record type re-resolved at
every site it appears (as a value, a `List` element, a field of another record).
It is now memoised per distinct type, so the cost scales with the number of
distinct types, not the number of uses. On a large multi-module app the lowering
phase drops from tens of seconds to a few. Programs with few types see no change;
none see slower builds.

The memo is provably output-preserving: a record's Go type can depend on the
resolution context (the cycle guard for self- and mutually-nested record
aliases), so a context-dependent result is never cached. Guarded by a unit test
that fails if a context-tainted resolution is ever served, and by the corpus-wide
`coerce-floor` byte census.

## v0.25.9 — nested-record-field lambda over a list no longer mis-types (2026-09-21)

A patch over v0.25.8. `sky upgrade` is safe from any v0.25.x — a codegen
correctness fix, no source-breaking change.

Fixes an "if it compiles it works" break in an app that has a TEA `Model`. An
inline lambda that reads a nested record field over a list — for example
`List.all (\r -> r.clinic.billingOverride == "comped") clinicRows` where
`clinicRows : List ClinicRow` and `ClinicRow` has a `clinic : Clinic` field —
could mis-type. When the app's `Model` also has a field of the same name but a
different type (a common shape: `Model` holds `clinic : Maybe Clinic` for the
currently-selected clinic), the compiler resolved the lambda's inferred subset
row `{ clinic | … }` to the `Model` on the field NAME alone. It then treated
`r.clinic` as `Maybe Clinic`, so `sky check` passed but `go build` failed with
`… .BillingOverride undefined (type rt.SkyMaybe[…] …)`. The subset now resolves
to the `Model` only when the field set is unambiguously the `Model`'s — a field
the `Model` wraps in `Maybe` while another record holds it bare sends the row to
the sound reflective path instead. The workaround (lift the lambda to a
top-level annotated helper, `List.all isComped clinicRows`) is no longer needed.

## v0.25.8 — first-paint SSR restore fix + much faster builds (2026-09-20)

A patch over v0.25.7. `sky upgrade` is safe from any v0.25.x — a runtime fix plus
build-tooling changes, no source-breaking change. One migration note: a project
with Go (FFI) dependencies regenerates its FFI surface on its next `sky install`
(the generated wrappers moved to a `skyffi` package — see Build speed below).

### Build speed

- **Sky now keeps its own isolated, size-bounded Go build cache** at
  `~/.sky/go-build`, so it can manage its footprint and refresh it on upgrade
  without ever touching the cache your other Go projects use. It is pruned past a
  cap (`SKY_GO_CACHE_MAX_GB`, default 10 GB), and a changed compiler fingerprint
  (a `sky upgrade`) reclaims the previous version's now-dead entries. Set your own
  `GOCACHE` to opt out and manage it yourself. `sky doctor --warm-cache` (run
  automatically by `sky upgrade`) compiles the runtime for native and wasm so the
  first build is warm rather than a cold multi-minute compile.
- **Sky.Spa builds the native backend and the wasm frontend in parallel**, so a
  SPA's build wall-clock is the slower leg, not the sum of both.
- **Generated FFI wrappers now live in a `skyffi` package, not `package rt`.**
  Previously any project with Go deps changed the `rt` source set and recompiled
  the whole runtime for its distinct FFI surface; now base `rt` is byte-stable and
  its compiled object caches across every project and every Sky release.

### Fixed

- **Sky.Spa: a model restored from localStorage now paints on the first SSR
  load, not only after a later rebuild.** On a full page load of an SSR route the
  server renders its HTML from the SSR seed model. The client then restored its
  persisted model from localStorage but HYDRATED the restored tree onto the
  seed-rendered DOM — binding event handlers without patching the server's text,
  attributes or children — so restored scratch state (a message list, a cart,
  filled inputs) stayed invisible until some later interaction forced a full
  rebuild. The client now paints such a first load in two steps: it hydrates the
  SEED render (which matches the server DOM by construction), then diff-patches to
  the restored model through the normal path, preserving node identity, focus and
  caret. A load whose restored model equals the seed still does a single hydrate,
  exactly as before.
- Apps that worked around this by adding a hidden element with two adjacent text
  children (to force hydration to be skipped everywhere) no longer need it.

## v0.25.7 — a bring-your-own `Std.Ai` provider extension point (2026-09-19)

A patch over v0.25.6. `sky upgrade` is safe from any v0.25.x — additive stdlib
only, no breaking change.

### Added

- **`Std.Ai.Provider.custom` and `customTools`** — wrap any
  `List Message -> Task Error ChatResponse` as a `Provider`. This is the
  extension point for a backend the stdlib does not ship: a different wire format
  (Anthropic, Gemini), a proprietary API such as the OpenAI Responses API, a local
  process, or a test double. The result is an ordinary `Provider`, so it composes
  with `router`, `Std.Ai.Agent`, `Policy`, `Trace`, and `cost` unchanged.
  `custom` wraps a chat-only backend (its `chatTools` degrades to a plain chat
  that returns no tool calls, so it works with the prompt-based `Std.Ai.Tool`
  loop); `customTools` also supplies a native tool-calling implementation, a full
  peer of the built-in `openai` provider. The foundation stays vendor-neutral:
  provider-specific logic lives in a user module or a Sky package, not the stdlib.

## v0.25.6 — Enter-to-send, a configurable stream-header timeout, and a Markdown code-colour fix (2026-09-19)

A patch over v0.25.5. `sky upgrade` is safe from any v0.25.x — additive stdlib +
runtime only, no breaking change.

### Added

- **`Std.Ui.onEnter : msg -> Attribute msg`** — fire a `Msg` when the user presses
  Enter WITHOUT Shift, so a chat-style composer sends on Enter while Shift-Enter
  still inserts a newline. The client also calls `preventDefault` on the sending
  keystroke, so a `<textarea>` does not also insert a line. It lowers to a
  synthetic `"enter"` event that each delivery path binds as a keydown listener
  firing only on `Enter && !shiftKey`: Sky.Live (server-driven JS), Sky.Spa
  (client wasm), and the WebView desktop shell. Also exposed from
  `Std.Html.Events` and `Std.Ui.Events`.
- **The streaming response-header timeout is env-configurable** via
  `SKY_HTTP_STREAM_HEADER_TIMEOUT` (default 30s, same as before). A slow upstream
  that streams — a cold local LLM taking tens of seconds to emit its first token,
  for example — no longer trips the hard-coded 30s streaming header deadline; set
  a larger value (e.g. `180s`) for such a backend. The whole-request
  `SKY_HTTP_CLIENT_TIMEOUT` is unchanged.

### Fixed

- **Markdown inline code and code blocks now set an explicit light text colour.**
  `Std.Markdown` gave code spans and code blocks a dark background but no text
  colour, so on a dark-inheriting page the code text rendered dark-on-dark —
  invisible until selected. Both now set `color:#e6e6ec` alongside the dark
  background, so code is legible.

## v0.25.5 — Sky.Spa carries App.api routes past a cons `::` (2026-09-18)

A patch over v0.25.4. `sky upgrade` is safe from any v0.25.x — no language or
stdlib change.

### Fixed

- **`App.api` routes are carried to the SPA backend when `withRoutes` prepends a
  page route with cons (`::`).** `App.withRoutes (App.route "/" Home :: apiRoutes)`
  — the idiomatic way to put one page route in front of a list of `App.api`
  endpoints — left the whole cons expression as one client-side operand, so the
  auto-split dropped the api routes and never mounted them: the same-port JSON API
  returned the SSR page instead of your handler. The route partitioner now
  normalises a top-level cons chain (`head :: tail`) into `[ head ] ++ tail`
  before splitting, so a `::`-written `withRoutes` mounts its `App.api` endpoints
  on the backend exactly like a `++`-written one. A Sky.Spa app's `App.api` JSON
  API now serves on the same port as the UI and the RPC.

## v0.25.4 — Native desktop apps work end to end (2026-09-18)

A patch over v0.25.3. `sky run --target desktop` (Sky.Live in a native window)
and `sky run --target desktop:mac` (a Sky.Spa native app) now open a window that
renders your app. Before this, desktop had never worked end to end: the window
crashed on macOS, and past the crash it rendered blank or never opened at all.
`sky upgrade` is safe from any v0.25.x — no language change; one new stdlib
function (`Task.spawn`).

### Fixed

- **The desktop window no longer crashes on macOS.** `--target desktop` created
  the system webview off the main thread (it ran under `Task.parallel`), so
  `webview.New` faulted during cgo ("signal arrived during cgo execution"). The
  Live server now runs on a spawned goroutine and the webview opens on the main
  goroutine, and the process main goroutine is pinned to the main OS thread — so
  the window opens whether or not the app uses embedded PostgreSQL (whose startup
  used to migrate the main goroutine off thread 0 before the window opened).
- **The desktop window renders your app, not a blank page.** It navigated to a
  hardcoded `localhost:8000` after a fixed 800ms delay; it now navigates to the
  Live server's configured port and waits until the server answers with a success
  status, so a slow boot (embedded PostgreSQL) no longer shows a blank window.
- **`sky run --target desktop:mac` opens the window in one command.** It built the
  native shell but ran only the backend, so no window ever opened. It now starts
  the backend and opens the window together, and closing the window stops the
  app. `web:app` / `tablet` still run the backend in the foreground for browser
  access.

### Added

- **`Task.spawn : Task e a -> Task e ()`** — run a task on a background goroutine,
  fire-and-forget (its result and errors are discarded). For a long-running
  background task (a server loop, a poller) that must run alongside the caller
  while the caller keeps its own thread. For a result you need back, use
  `Task.parallel` / `parallelN`.

## v0.25.3 — Sky.Spa auto-split soundness + a type-resolution fix (2026-09-17)

A patch over v0.25.2. It closes two soundness bugs (a silent data loss and a
mislabelled type) plus three auto-split ergonomics, all found building a real
app. `sky upgrade` is safe from any v0.25.x / v0.24.x — no language or stdlib API
change.

### Fixed

- **Sky.Spa RPC request now carries preserved-and-returned model fields
  (soundness).** A server `/_rpc/<Msg>` response is the union of every field any
  internal branch writes, but the request carried only the fields read. A field
  written on one branch and merely preserved (`{ model | … }`) on the branch that
  ran was in the response yet not the request, so the server rebuilt it as the
  empty-model default and shipped that back — silently clobbering the client's
  value. The request set is now `read ∪ (write − always-written)`: a preserved
  field rides the request; a field the server assigns fresh on every path (a file
  read, a chain result, an optimistic flag) stays out. The OpenAPI spec and the
  `wire` diagram match the corrected request.
- **A project type no longer loses to a same-named stdlib type in the emitted Go
  (soundness).** A record-alias field annotated with a bare type name whose tail
  matched a stdlib type in the compile set — e.g. your own
  `type alias Message = { author, body }` versus `Std.Ai.Provider.Message`, which
  every `Std.App` build pulls in transitively and you never import — was silently
  lowered to the stdlib record's shape, mislabelling the struct and serialising
  the wrong JSON keys. A module's own type now shadows a same-named import, as it
  should.
- **Sky.Spa auto-split: `update` in a sibling module with `App.withRpcError` now
  builds.** A sibling `update` (qualified in `App.app`, or whose server arm calls
  a kernel directly) is carried into the client split, and its failed-RPC handler
  resolves in the regenerated sibling.
- **Sky.Spa auto-split: a multi-line `exposing ( … )` list no longer breaks the
  generated `import Shared`** — the import lands after the whole statement, not
  inside the list.
- **`sky run --target web:app` now finds the project's `.env` and `public/`.** The
  split backend runs from its own directory; the project's cwd-relative runtime
  inputs are staged there before launch.

### Tooling

- **`scripts/spa-hydration-verify.mjs`** — an end-to-end WASM hydration harness
  that runs the compiled Sky.Spa client in headless Chromium and checks the
  server-rendered model survives client hydration (the leg unit tests cannot
  cover).

## v0.25.2 — Audit-grade diagrams + `sky doc --api openapi` (2026-09-16)

A patch over v0.25.1. Everything is additive — new `sky doc` tooling only, no
language or stdlib change — and `sky upgrade` is safe from any v0.25.x / v0.24.x.

### Added

- **Audit-grade architecture diagrams — `sky doc --diagram`.** Because a Sky app
  is `update : Msg -> Model -> (Model, Cmd Msg)` — pure, total, and exhaustively
  matched — the whole behaviour is statically decidable, so the diagrams are
  complete and provable, not hand-drawn approximations. Every artefact is a real,
  submittable SOC2 / ISO 27001 document:
  - **`journey`** — the behaviour graph as a trust-boundary swimlane data-flow
    diagram: each page, the actions its view can dispatch, their effects and
    `/_rpc` (or SSE) lane, navigation, and async continuations. Confidential flows
    (carrying a `Secret`, a `Std.Auth` session, or a PII-named field) are marked;
    named external systems (real hosts) become the sub-processor list.
  - **`components`** — a C4 container / system-architecture diagram: browser
    client, application server, data store (with its real tables), and each
    external system, in trust zones with their protocols.
  - **`wire`** — API + authentication call-paths: every `/_rpc` and raw HTTP
    endpoint with its access requirement (CSRF-exempt flagged), request/response
    shapes, and the ordered effect → store trace.
  - **`telemetry`** — the audit-logging & monitoring surface.
  - **`audit`** — `sky doc --diagram audit --out <dir>` writes the whole pack
    (every diagram as SVG + Markdown, plus a data-inventory and a sub-processor
    register, and a control-mapped `index.md`) in one command.
  - Formats: `--format svg` (self-contained, the submittable artefact), `md`, or
    `puml`. Each diagram maps to a named SOC2 CC / ISO Annex A control.

- **`sky doc --api openapi` — a generated OpenAPI 3.1 spec.** The app's HTTP API,
  derived statically from the typed source with no annotations: the declared
  routes plus the `/_rpc` operations (tagged `rpc`; `--no-rpc` for declared routes
  only), typed request/response schemas (Sky types → JSON Schema), and the CSRF
  security scheme. `--format yaml|json`, `--out <path>`. It imports cleanly into
  Swagger UI / an API gateway (validated with `@redocly/cli`). `--api proto` /
  `grpc` / `asyncapi` are planned — the flag shape reserves them.

## v0.25.1 — Durability completion + native function-calling (2026-09-15)

A patch over v0.25.0. Everything is additive — nothing existing changed, and
`sky upgrade` is safe from any v0.25.0 / v0.24.x.

### Added

- **Zero-annotation durable apps — `App.withDurable`.** Make any `Std.App` app
  durable with one builder line and NO change to `model` / `msg` / `update`:

  ```elm
  App.app { init = init, update = update, view = view, subscriptions = subscriptions }
      |> App.withNotFound NotFound
      |> App.withDurable db modelCodec
  ```

  The backend loop restores the Model on start and snapshots it after each
  update, so the state up to the last completed `update` survives a restart. On
  web (Sky.Live) the snapshot is keyed by the session id, so a Model survives a
  process restart even on the default in-process memory session store (as long as
  the `sky_sid` cookie survives). On the terminal backends (`App.cli` / `App.tui`)
  it is keyed by a run id — use `App.withDurableId "<id>" db modelCodec` to key or
  share runs. The Model must be `Codec`-serialisable data (no function fields). An
  in-flight effect is at-most-once; use `Durable.step` when an effect needs
  exactly-once. See `docs/skyapp/overview.md`.

- **`Std.Durable` v2.**
  - **History compaction** — `Durable.compact db retentionMs` collapses terminal
    runs' journals while keeping their summary, bounding table growth.
  - **Worker versioning** — `registerVersioned` stamps a run's version at `start`,
    and `pollWith` reconciles a resumed run against the registered defs
    (`FailSafe` / `PinToStart`) for rolling deploys.
  - **Model snapshot substrate** — `Durable.saveSnapshot` / `loadSnapshot`, the
    pure-Sky layer `App.withDurable` is built on.

- **Native OpenAI function-calling — `Provider.chatTools`.** A native
  function-calling turn (a `tools` request parameter and `tool_calls` in the
  response), alongside the existing prompt-based `Std.Ai.Tool` protocol.
  `Agent.nativeToolLoop` runs the native tool loop as a durable workflow, so each
  model call and tool call stays a journalled, exactly-once step.

### Fixed

- **Codegen: a ctor-destructured lambda parameter is now typed from its pattern.**
  A named let-binding lambda that destructured a single-constructor union
  parameter under `List.map` (in a non-sealed-prefix module) erased the parameter
  to `any` and emitted a field access on `any` — it type-checked but failed
  `go build`. The parameter is now typed from its pattern when the signature is
  absent, and the `Std.Ai.Tool` accessor workaround is removed.

Adds two new stdlib layers and their end-to-end capstone. `sky upgrade` is safe
from any v0.24.x — nothing existing changed.

### Added

- **`Std.Durable` — durable, resumable workflows.** A multi-step process that must
  survive a restart (checkout / payment sagas, order fulfilment, onboarding,
  approvals). Mark side-effect boundaries with `Durable.step`; each step's result
  is journalled, so a resumed run replays completed steps instead of re-running
  them. `Durable.sleep` / `awaitSignal` suspend passively (a waiting run holds no
  process); a worker `Durable.poll` claims and advances due runs. Pure Sky over
  `Std.Db` (Postgres or SQLite), exactly-once proven. See
  `docs/design/durable-execution.md`.

- **`Std.Ai` — the LLM / agentic layer.** Built on `Std.Durable`:
  - **`Std.Ai.Provider`** — a swappable chat backend over `Sky.Core.Http`:
    `openai` and `compatible` (any OpenAI-compatible endpoint — a gateway, vLLM,
    or a local llama.cpp), a `router` that picks a backend per call by a pure
    policy (and composes), typed `Message` / `Usage` / `ChatResponse`, and `cost`
    pricing a usage in `Std.Money`.
  - **`Std.Ai.Agent`** — `oneShot` and `toolLoop` run an agent as a durable
    workflow, so every model call and tool call is a journalled step and is
    EXACTLY-ONCE across a resume (a crashed run never re-bills the model).
  - **`Std.Ai.Tool`** — the prompt-based tool protocol.
  - **`Std.Ai.Policy`** — the action firewall: the model proposes a typed
    `Action`, a pure `Policy` returns a `Decision`, and only `Allow` runs the
    effect. The LLM is never the authorisation boundary; `NeedsApproval` pairs
    with `Durable.awaitSignal` for human approval.
  - **`Std.Ai.Trace`** — per-run token + cost ledger, priced in `Std.Money` as an
    exact decimal (never a float) and summed over `Std.Decimal`, rolled up per run.
  - **`Std.Ai.Memory.Pg`** — long-term memory on PostgreSQL + pgvector (ships in
    the embedded bundle): `search` (vector nearest-neighbour by cosine distance)
    and `hybridSearch` (vector blended with a keyword score).
  - Every model and integration boundary is `Sky.Core.Http`, so the whole layer
    is testable offline with the mock-by-default test mode. See
    `docs/design/std-ai.md`.

- **`Durable.runId : Ctx -> String`** — a workflow can key per-run records (a cost
  trace, an audit row) to its own run id.

- **`examples/66-slack-agent`** — the capstone: a 24/7 Slack bot that answers an
  @mention with an LLM agent run as a durable workflow, then replies in-thread.
  One app wires the whole stack — durable exactly-once model call, the outbound
  Slack post behind the `Std.Ai.Policy` firewall, and a `Std.Ai.Trace` cost
  record. Ships on SQLite, runs on embedded PostgreSQL in production unchanged.

- **`sky build` precompresses the Sky.Spa wasm client.** The dist bundle now
  ships `main.<hash>.wasm.gz` (gzip -9) and, when the `brotli` tool is installed,
  `main.<hash>.wasm.br` (brotli -11, ~27% smaller than gzip on wasm) — plus the
  same for `wasm_exec.js`. A static host or `file_server { precompressed br gzip }`
  serves the smallest variant the client accepts, with the raw file as the floor.
  `brotli` is optional: absent, `sky build` warns once with an install hint and
  falls back to gzip. The stale-bundle clean now also removes old `.br`/`.gz`.

## v0.24.5 — Audit-grade architecture diagrams + one fuzz command (2026-09-13)

Refines v0.24.4's testing and diagram features. One breaking CLI change: the
`sky spa-diff-fuzz` verb is retired, folded into `sky fuzz --target` (below).
`sky upgrade` is otherwise safe from any v0.24.x.

### Changed

- **`sky doc --diagram` is now audit-grade, and PlantUML replaces Mermaid.** The
  four kinds are redrawn to the conventions an architecture review and a SOC2 /
  ISO audit actually use, still generated from the typed IR so they cannot drift:
  - `components` → a **C4 container diagram** with dashed trust-boundary zones
    (browser untrusted / server trusted / external), the data stores listing the
    real `Std.Db` table names, the audit-log egress sink, the auth boundary on
    the `/_rpc` crossing, and the pure-vs-effectful action split made concrete.
  - `wire` → a **data-flow diagram** with the client/server trust boundary, the
    full `/_rpc` request/response contract (per-endpoint effect families), and a
    separate HTTP-endpoints section that now includes raw `App.api` routes such
    as an inbound webhook, drawn as an external entity crossing the boundary.
  - `journey` → a real **TEA state machine**: pages are states, navigating Msgs
    are transitions (parallel edges collapsed, no label overlap), and the actions
    split into typed **Pure** (client-only UI) and **Effectful** (server, with
    the effect families) sections.
  - `telemetry` → a **data-egress inventory** grouped internal / external / consent.
  Three formats: `puml` (default, renders in any PlantUML tool), `md` (tables),
  and a self-contained `svg` we draw ourselves with no external tool; `--out
  <path>` writes to a file. Every diagram is target-aware across Sky.Spa /
  Sky.Live / Sky.Tui / Sky.Cli / Sky.Http.Server, and is titled by the app name
  (from `sky.toml`), not a machine-local file path.
- **One fuzz command: `sky fuzz [--target <t>]`.** `sky fuzz` always runs the
  model no-panic net; when `--target` selects a Sky.Spa client split (`web:app`,
  `mobile*`, `desktop:<os>`, `tablet:<os>`) it additionally runs the differential
  split oracle (each random `(Model, Msg)` run directly and through the split,
  asserting they agree). A non-split target, or none, runs the model net alone. A
  Postgres app that carries its DSN in `.env` now fuzzes offline cleanly.

### Removed

- **`sky spa-diff-fuzz`** — retired and folded into `sky fuzz --target web:app`.
  Its differential-oracle library and its registered T2 gate are unchanged, so
  no coverage is lost.

Full reference: [testing a Sky project](docs/tooling/testing.md) and the
`sky doc --diagram` section of [the CLI reference](docs/tooling/cli.md).

## v0.24.4 — Automated testing + architecture diagrams (2026-09-13)

Two additive feature families: a testing suite that derives its inputs from the
app's own types and effects, and read-only architecture diagrams generated from
the compiler's typed view of the program. No breaking changes; `sky upgrade` is
safe from any v0.24.x.

### Added

- **`sky fuzz` — a model-based no-panic fuzzer for any TEA app (Sky.Live or
  Sky.Spa).** It derives a `Msg` generator from the app's own `Msg` union, folds
  random `Msg` sequences from `init ()` through the real `update`, and asserts no
  unclassified panic. Every sequence is a valid input by construction (a client
  can send any `Msg`, in any order), so there is no oracle to write and nothing
  to seed. It runs offline under test mode, so a `[database]` app fuzzes against
  a throwaway database. Exits non-zero on the first panicking sequence,
  reproducible with `--seed`.
- **`sky spa-diff-fuzz` — a differential split fuzzer for Sky.Spa (a free
  oracle).** It runs each random `(Model, Msg)` directly and again through the
  client/server split, and asserts the two agree. A dropped read-set /
  write-set field or a `Msg`-argument collision diverges the two paths and is
  caught mechanically, with no hand-written oracle and no real credentials.
- **Test mode: mock-by-default outbound HTTP, deterministic effects, ephemeral
  database.** A project with a `.env.test` file runs `sky test` in test mode:
  every outbound HTTP request is intercepted (a `tests/mocks/*.json` fixture
  answers it, an unmatched request fails closed, so the app's error path runs for
  free), `SKY_TEST_SEED` / `SKY_TEST_CLOCK_MS` make `Random` / `Uuid` / `Time`
  reproducible, a `[database]` app is given a throwaway offline database
  (embedded Postgres, or a redirected SQLite file), and `SKY_TEST_LOG_CAPTURE`
  captures the app's logs for a scenario to read back. A whole payment-webhook
  scenario now runs offline and deterministically.
- **`sky test --scaffold-mocks` — generate mock fixtures from the typed
  boundary.** It walks the app's outbound `Http` calls and writes a fixture
  skeleton per call under `tests/mocks/`, with the method and a host-independent
  URL match pre-filled; you fill only the response `body`. It handles a direct
  `Http.get`, a piped `request` builder, and a `base ++ "/path"` URL. It never
  overwrites an existing fixture.
- **`sky doc --diagram <kind>` — read-only architecture diagrams from the typed
  IR.** Four kinds, each answering one question, each read from the resolved
  program so they cannot drift: `components` (modules and the external
  capabilities each reaches, with the Sky.Spa client/server lanes), `wire` (the
  auto-derived RPC contract — request reads + args, response writes — so a
  dropped field is visible at a glance), `telemetry` (a privacy inventory: every
  tracking / logging call site and where it goes), and `journey` (pages plus an
  annotated user-action inventory). Renders as Mermaid, or a table with
  `--format md`; reuses the auto-split's own effect classification, so a diagram
  and the split can never disagree.

Full reference: [testing a Sky project](docs/tooling/testing.md) and the
`sky doc --diagram` section of [the CLI reference](docs/tooling/cli.md).

## v0.24.3 — Sky.Spa: Msg-arg/Model-field collision + blocking hydration overlay (2026-09-12)

A patch fixing two issues found running shop-app's basket in production. No
breaking changes; `sky upgrade` is safe from any v0.24.x.

### Fixed

- **A Msg argument whose name collides with a Model field was dropped from the RPC
  request.** `SetRegion region` where the Model also has a `region` field: under
  the whole-model request (v0.24.2), the Model field shadowed the arg, so the
  generated handler ran `update (SetRegion p.region)` against the OLD model value
  and the newly chosen value was silently lost — switching region in the basket
  did nothing. The colliding arg now rides a reserved, collision-proof
  `spaMsgArg_<name>` field in the request, threaded identically through the request
  type, the client dispatch, and the handler, so the Model field (for
  reconstruction) and the arg (for the constructor) both survive.
- **The first-paint loading affordance now blocks interaction.** The v0.24.2
  progress cursor + bar signalled loading but did not stop clicks, so during the
  wasm boot a user could click into not-yet-live controls and think the site was
  broken. A full-viewport overlay now intercepts pointer events and shows
  "Loading…" until the client hydrates, with a 12s safety timeout so a failed wasm
  load never locks the page.

## v0.24.2 — Sky.Spa: correct RPC read-set + hydration affordance (2026-09-12)

A patch release fixing two issues found running a real **Sky.Spa** app in
production. No breaking changes; `sky upgrade` is safe from any v0.24.x.

### Fixed

- **Server RPC read-set was incomplete for a value read through a helper.** When
  an `update` branch computed its result by threading a model-derived value into a
  helper — e.g. `recompute (clear { model | region = r })`, where `recompute`
  reads `model.basket` — the auto-split dropped `basket` from the RPC request. The
  server then ran the branch against a fresh `init ()` (an empty model) and
  returned a wrong, input-independent result — a silent wrong answer. The read-set
  now over-approximates to the whole model whenever a model-derived value flows
  into a callee (the sound behaviour the analysis already took for a bare `model`
  argument), so the server reconstructs the client's real state. Identity fields
  are still taken from the verified session cookie, never the wire. (An
  e-commerce shop mispriced shipping and VAT — recomputed on an empty basket — for
  every basket change and region switch.)
- **First-paint clicks are no longer silently dead.** A wasm client attaches its
  handlers only after it boots and hydrates; on the heavy web target that is not
  instant, so a click on the server-rendered page before boot did nothing with no
  feedback. The SSR page (and the static shell) now mark `<html>` with
  `data-sky-hydrating` at first paint — a progress cursor and a thin top loading
  bar — which the client clears the moment it hydrates. The not-yet-interactive
  state is visible instead of a click vanishing.

## v0.24.1 — Sky.Spa transparent carry + Std.Image (2026-09-11)

A patch release that closes the gaps a normal **Sky.Live** app hit when targeting
a wasm client (`--target web:app`, and the same auto-split backing `desktop` /
`mobile` / `tablet`). The goal: a Live-shaped app **just works** as a client SPA
with **zero app refactor** — every gap is closed in the compiler auto-split and
the Sky.Spa runtime, not by the author adding code. Proven on a real, unchanged
e-commerce site. Also adds `Std.Image` (backend image resize). No breaking
changes; `sky upgrade` is safe from any v0.24.0.

### Sky.Spa: a Live app targets a wasm client unchanged

- **Forms POST, never GET.** A submit-handled `<form>` renders `method="post"` at
  SSR, and the wasm client now intercepts the submit — `preventDefault`, collects
  the field values, and builds the Msg's record — so a password never leaks into a
  URL and sign-in works. Previously the wasm client did neither: a native submit
  went out as GET, and the form Msg received an empty string and panicked.
- **Runtime uploads serve.** The generated backend serves the app's live static
  dir at its declared prefix (before the `dist` catch-all), so a file written at
  runtime (an admin image upload) is served immediately — not only the build-time
  snapshot.
- **Stateless signed session.** A server RPC branch that gates on `model.session`
  / `isAdmin` no longer trusts the forgeable wire model: the backend signs the
  identity into an httpOnly `sky_sid` cookie on the establishing branch and
  verifies it on every RPC + SSR, taking the session from the cookie. No server
  session store — the backend stays stateless and horizontally scalable. Closes a
  privilege-escalation hole under `--target web:app`. Set one shared
  `SKY_SPA_SESSION_SECRET` (≥ 32 bytes) per multi-replica deployment, or a lone
  node auto-generates and persists one.
- **Client state survives reload.** The wasm client persists the whole model to
  `localStorage` and rehydrates it over the SSR seed on boot, taking the
  server-verified session from the seed — so a dismissed cookie banner, a basket,
  and the signed-in view survive a reload. The native shells (iOS / Android /
  desktop) persist Web Storage so this holds across a relaunch too.
- **Image upload is wired.** `Ui.onImage` / `onFile` reach the app under `--target
  web:app` (the wasm client had no handler before, so an admin upload silently did
  nothing).

### `Std.Image` — backend image resize + thumbnails

- New stdlib module: `resizeToFit`, `thumbnail`, `dimensions`, on raw
  `Sky.Core.Bytes`, backed by Go `image/jpeg` + `image/png` +
  `golang.org/x/image/draw`. A typed `Format` option (`Jpeg q` / `Png` /
  `Preserve`) lets the caller choose the output format + quality. Preserves aspect
  ratio, never upscales. Server-classified, so the codec never ships in the wasm
  client.

## v0.24.0 — Sky.Spa migration maturity (2026-09-10)

A minor release that hardens the **Sky.Spa** auto-split (`--target web:app`) so a
NORMAL modular Sky.Live app migrates to a client SPA without restructuring. The
proof is a real multi-module e-commerce site (Std.Db, Std.Auth, Stripe): it now
builds both legs and runs end-to-end — hydrate, browse, add-to-basket with a
server-computed total, sign-in — with no secret reaching the client. No breaking
changes; `sky upgrade` is safe from any v0.23.x.

### A real modular app splits without hand-surgery

- **`update` in any module, `Msg` co-located with its wire types.** The split
  locates `update` wherever it is declared (a sibling module, not only the entry)
  and regenerates it there. A module that declares both the `Msg` union and the
  RPC wire types splits cleanly: structural records are shared, a nominal union is
  owned by the generated `Shared` module and its uses re-pointed, so no author
  restructuring is forced.
- **Per-binding module partition.** A module that mixes a pure helper with server
  effects emits only its pure subset to the wasm client; the effectful bindings
  stay server-side. Taint is per-binding, cross-module and transitive.
- **Codecs are derived, errors cross the wire.** A plain record wire field gets a
  `Codec.auto` codec synthesised for it (no hand-written codec); a codec that
  lives beside DB code is copied into `Shared`; `Error` and `Result Error a`
  serialise across the RPC by default (the log stays server-side; `App.withRpcError`
  controls handling). A shape that genuinely cannot round-trip errors with an
  actionable message naming the type.
- **Server effects chain server-side.** `Cmd.perform serverTask ToMsg` settles
  entirely on the server within the triggering RPC and returns the final model
  diff — for an all-server chain, a client-handled result, a guard-wrapped
  branch, and a deep multi-hop chain (e.g. a checkout finalize that fans out to
  email plus analytics). A result Msg reachable only from server code is never
  given a client `/_rpc` route.
- **The write-set that rides an RPC is narrowed soundly.** Only the fields a
  branch provably writes cross the wire — through field-preserving `Model -> Model`
  chains, delegates (including the model as a later argument), and higher-order
  guard wrappers (`requireAdmin model (\_ -> …)`) — never dropping a real write (a
  fresh record stays whole-model).
- **The synthesised entry carries what the client needs.** The `view`/`head`
  bindings and the app `main`'s boot-time setup (schema, migrations, seed) are
  preserved — the setup runs in the backend `main` before it listens; a
  server-tainted `view` gets a precise diagnostic.

### The one genuine SPA requirement

A Sky.Spa **client view must be pure** — a wasm client has no database, no
environment, no server clock, so a view reads from the Model, never queries `Db`
or reads env. The compiler now names each impure read and points at the fix (load
it server-side, put it in the Model). This is inherent to client rendering (Elm
requires it too), not the compiler dictating layout.

## v0.23.4 — Sky.Spa versus Sky.Live parity (2026-09-08)

A patch release closing seven behaviour gaps between the **Sky.Spa** client
(`--target web:app`) and the **Sky.Live** server-driven runtime, so a
`Std.App` app behaves the same on either target. No breaking changes.
`sky upgrade` is safe from any v0.23.x. One additive builder, `App.withRpcError`,
is new and opt-in.

### Sky.Spa — parity with Sky.Live

- **A cold deep link now boots.** The SSR shell referenced `wasm_exec.js` and the
  wasm by a relative path, so a load straight onto `/blog/<slug>` fetched
  `/blog/wasm_exec.js` (404) and the wasm never started. Both are now
  root-absolute (`/wasm_exec.js`, `/<name>.wasm`).
- **SSR fills per-route data like Sky.Live.** The server settle now seeds `init`
  from the real request (`withRequest`), fires `onNavigate` for the resolved
  route, and settles each command, so a deep route's first paint carries real
  content. A destructive effect that a GET settle would run self-suppresses, and
  that suppressor now also covers `Store.insert`/`upsert` and
  `File.copy`/`File.rename` (a GET can never mutate).
- **A panic in the wasm client no longer white-screens the app.** A classified
  panic (a `DivisionByZero`, an `rt.Coerce` panic) from `update` or `view` on a
  click, a keystroke, or a `sky-nav`/popstate navigation is recovered: the last
  good model is kept and the next event still dispatches, mirroring Sky.Live's
  server dispatch.
- **A failed RPC can reach your `update`.** A failed `POST /_rpc/<Msg>` was
  surfaced loudly (a console error, a retry overlay) and kept the model, but had
  no route into the app's own error handling. The new opt-in
  `App.withRpcError (\err -> SomeMsg err)` dispatches the error into `update`, so
  your view can show it. Without it the loud-log behaviour stands.
- **`withRequest`, `withGuard`, `withOnNavigate` survive the App-to-Spa
  synthesis, and the guard is enforced server-side.** The `/_rpc` handler
  re-applies `withRequest` to the model before the guard runs, so the guard reads
  request-derived identity fields, not the client-supplied wire payload the wasm
  client can forge.
- **An unknown deep path server-renders the NotFound page** (a real 200 SSR of
  your NotFound view) instead of a bare static 404, via a new
  `Server.staticNotFound` catch-all.
- **A model field `Codec.auto` cannot round-trip is caught at build time**, not
  left to degrade at runtime. The check now flags a `Set` field (it erases to
  Go `any`, so the SSR embed cannot decode it back) and a `Secret` nested inside
  a `Maybe`/`List`/`Dict`/record, not only a top-level `Secret`.

### Under the hood

- New builder `App.withRpcError : (Error -> msg) -> App … -> App …`. Web (Sky.Live)
  and terminal targets have no RPC boundary and ignore it.

## v0.23.3 — Sky.Spa raw-HTML hydration fix (2026-09-08)

A patch release fixing a **Sky.Spa** (`--target web:app`) client-hydration bug in
`Html.raw`. No breaking changes — `sky upgrade` is safe from any v0.23.x.

### Sky.Spa — `Html.raw` content survives client hydration

- **A `<style>` (or any raw HTML) injected via `Html.raw` in the view no longer
  vanishes when the wasm client hydrates.** SSR wrote a raw node's content inline
  into its parent (a real `<style>` with its CSS as text), but the wasm client
  wrapped raw content in a `<span>` and set `span.innerHTML` — so a `<style>`'s
  CSS ended up inside an inert `<span>` and was never applied, and the SSR node
  was wiped-and-rebuilt on first paint. A site that injected global CSS (syntax
  highlighting, a responsive/hamburger nav, an overflow guard) through a body
  `Html.raw` `<style>` lost all of it on the SPA — the nav failed to collapse on
  mobile and horizontal overflow was no longer clipped. The client now renders a
  raw node's content **byte-identically to SSR** (inline into the parent, parsed
  in the parent's element context so a `<style>`'s CSS applies), adopts the
  SSR-rendered raw node **in place** instead of rebuilding it, and — a related
  latent bug — the diff now reconciles a raw node whose text **changes** (dynamic
  raw content had silently stopped updating, on the Sky.Live server path too).
  `Html.raw` remains the trusted-raw escape hatch: content is passed through
  verbatim, never double-escaped.

### Under the hood

- **CI**: the macOS determinism `repro` gate now shards 3-way so the T1 tier
  stays under its time budget after the coverage additions; the release gate
  reclaims disk between its heaviest tiers so the full-suite run fits a runner.

## v0.23.2 — Sky.Spa SSR/hydration fixes (2026-09-07)

A patch release fixing three **Sky.Spa** auto-split (`--target web:app`) defects
found taking a real `Std.App` site (a full Sky.Live app with routes, an admin
area, and a DB-backed blog) to production as a client SPA. No breaking changes —
`sky upgrade` is safe from any v0.23.x. If you build with `--target web:app`,
upgrade: all three can hit a real app.

### Sky.Spa — `--target web:app` end-to-end on a production app

- **Nested-record collections no longer vanish on hydration.** A model with a
  nested-record collection (e.g. `posts : List Post`) rendered on first paint via
  SSR, then rendered **empty** after the wasm client hydrated — silently, with no
  console error. The synthesized client model decoder was an inline
  `Codec.fromJson (Codec.auto ({ …, posts = [] }))` literal; in the heavily
  constrained split-frontend module that literal type-checks to a structural row
  and lowers the empty collection with its element type erased to `[]any`, which
  the runtime codec cannot decode — so the decode failed and the boot path fell
  back to `init`'s empty model. The decoder now derives its codec from an
  explicitly-annotated top-level blank (`spaModelBlank_ : Model`), pinning the
  nominal element type so the SSR-embedded model round-trips into the client
  losslessly. A non-empty `#sky-model` blob that fails to decode now logs a loud
  `console.error` before falling back, so encoder/decoder drift can never again
  hide as missing data. (`List String` never triggered it — a `String` element
  round-trips through `[]any` unharmed; only nested records lost structure.)
- **A page route that is also a `GET` API route no longer panics the backend at
  boot.** When one path is both an `App.route` page and an `App.api "GET …"`
  endpoint, the split registered both an SSR page handler and the API handler on
  the same `GET` mux pattern, so the backend panicked on the duplicate pattern and
  crash-looped. The split now dedupes by method+path — the explicit `App.api`
  handler wins and the auto SSR page-mount for that exact method+path is
  suppressed (a `POST` API route on a page path is a distinct pattern and is left
  alone). Sky.Live was unaffected (single dispatcher).
- **The app's declared static directory is served under `--target web:app`.** The
  split backend served only the wasm `dist/`, so an app's declared `static` dir
  (`WebConfig { static, staticUrl }` / `[live] static`) 404'd — e.g. a site's
  `brand/` image assets. The split now copies the declared static dir into the
  frontend `dist/`, so the backend serves it same-origin at the same URL Sky.Live
  would.

### Type checker — a module's verdict no longer depends on unrelated modules

- **A stdlib signature that names a type without importing it is now resolved
  deterministically.** A handful of stdlib signatures (e.g. `Auth.setSlidingCookie
  : Request -> …`) name a type without an explicit `import`, relying on a
  program-wide alias fallback. That fallback was last-writer-wins, so in a
  multi-module project where an unrelated module declared a same-named type (e.g.
  a test's local `Request`), the last-loaded definition could win and shrink the
  signature's type — making a well-typed module FAIL to type-check purely because
  of another module elsewhere in the project (and pass when compiled alone). The
  fallback is now first-writer-wins; since the loader adds the stdlib before any
  project module, the stdlib definition always wins and a module's verdict is
  independent of unrelated modules. Emission is unchanged for non-colliding names.

## v0.23.1 — Sky.Spa fixes (2026-09-06)

A patch release focused on **Sky.Spa**: `--target web:app` now works on real
`Std.App` apps, plus bounded concurrency and `Std.Db` by-id fixes. No breaking
changes — `sky upgrade` is safe from any v0.23.x.

### Sky.Spa — `--target web:app` on real apps

Two spa-split defects that broke the auto-split for non-toy apps:

- **`App.webDefaults` no longer breaks the split.** The `App.app`→`Spa.app` view
  synthesizer detected the view family with a substring match on `App.web`, which
  also matched `App.webDefaults` — so a normal `Std.Ui` `App.app` web app that used
  `App.withConfig (WebConfig { App.webDefaults | … })` was misclassified as an
  `App.web` (`Std.Html`) app and failed with `Html Msg vs Element Msg`. Detection
  is now at a call boundary, so `App.webDefaults` is never mistaken for the
  `App.web` builder. This hit essentially every real `Std.App` web app trying
  `--target web:app`.
- **Explicit `Spa.postJson`/`getJson` branches stay client-side (#195).** spa-split's
  taint analysis was classifying a client-local branch whose only server contact is
  an explicit `Spa.postJson` (with its own codec) as server-tainted, then trying to
  synthesize a whole-Model RPC and failing to derive a codec for an aliased record
  field (`no codec for a field of type any`). `Std.Spa` is the client framework, so
  such a branch is now correctly CLIENT. Fixes `examples/60-spa-todos`.
- **No more silent builder drops / swallowed errors.** `App`→`Spa` synthesis now
  warns when a builder step it cannot carry (`withHead`, `withRequest`, `withConfig`)
  is dropped, and `--target web:app` reports the file:line of a synthesis type error
  (plus the staged `.skyapp/web-app/` entry) instead of just an error count.

### Other fixes

- **`Task.parallelN limit tasks`** — bounded, cancellable-launch fan-out for
  `Task e a`, so concurrent work under load can't storm goroutines/connections
  (`Task.parallel` remains unbounded — reach for `parallelN` at scale).
- **`Std.Db` by-id contract** — `getById`/`updateById`/`deleteById` handle a
  String-typed numeric id without panicking; `getById` returns `Ok (Just row)` /
  `Ok Nothing`; `setRole` returns unit; a decode path that returned `Nothing` for
  every row is fixed.

### Under the hood

- The example sweep now fresh-builds every SPA / `Std.App` example (`--target
  web:app` auto-split), with a structural gate that fails if any example escapes
  every build gate — closing the CI gap that let the #195 breakage ship green.
- A cross-replica Sky.Live session-continuity gate (two `./app` on a shared
  PostgreSQL store, cookie A→B); release-gate count ratchets made deterministic.

## v0.23.0 — one app builder, typed secrets (2026-08-28)

The whole app surface now goes through a single builder, and every secret in the
stdlib is a typed, self-redacting value instead of a bare `String`. Two large
workstreams — one of them breaking.

### `Std.App` — one builder, one `--target`

Describe an app once — `App.app { init, update, view, subscriptions }` — and a
build-time `--target family[:variant]` picks the backend; `App.run` is the single
entry. `App.app` takes a `Std.Ui` view that renders across web, terminal, and
desktop; `App.web` takes a `Std.Html` view; and new **`App.cli`** / **`App.tui`**
take a hand-authored `String` view for the terminal (the first-class successors
to `Std.Cli.program` / `Std.Tui.program`). Config layers in two typed pieces —
`withBase` (cross-target log / database / telemetry) and `withConfig` (a
per-target variant whose name matches the `--target` family). A String-view app
pins its backend with `[app] target = "terminal:cli"` in `sky.toml`.

The five per-shape front doors — `Std.Live`, `Std.Spa`, `Std.Tui`, `Std.Cli`,
`Std.Webview` — are now **deprecated for direct use** (they still compile; `sky
doc` groups them under "deprecated — use Std.App"). Nothing in user code needs to
import them directly any more.

### ⚠ Breaking — secrets are a typed `Sky.Core.Secret`, not `String`

Every secret-bearing argument in the stdlib is now the opaque `Sky.Core.Secret`,
which redacts itself (`[REDACTED]`) in every log / print / JSON / `%v` path. This
is a signature change — existing code that passes a `String` will not type-check
until it is wrapped:

| API | before | after |
|---|---|---|
| `Auth.signToken` / `verifyToken` / `signSlidingToken` | `String` key | `Secret` key |
| `Jwt.hs256` | `String` | `Secret` |
| `Jwt.rs256` | one `String` key | private `Secret`; verify moved to **`rs256Verify : String`** |
| `Crypto.aesGcmEncrypt`/`Decrypt`, `chacha20*`, `aesKeyFromPassword` | `String` key | `Secret` |
| `Http.withBearer` / `withApiKey` | `String` | `Secret` |
| `Cli.readPassword` | returned `String` | returns `Secret` |

**Migration:** wrap at the boundary — `Secret.fromEnv "MY_VAR"` (recommended) or
`Secret.fromString runtimeString` — and unwrap only through the greppable
`Secret.reveal`. A committed string *literal* to any of these is now a deliberate
compile error (secrets must not be committed to source). DB connection passwords
are also redacted in connect-error logs. Full guide:
`docs/security/secret-migration.md`.

### Soundness

- **Fixed a cross-module type-collision miscompile.** A local type whose
  unqualified name shadowed a kernel type — e.g. a user `type Route` next to
  `Std.Live.Route` — could bind the foreign kernel handle to the local nominal
  and panic at runtime (`rt.Coerce`) while `sky check` passed. `Std.Live.Route`
  is now a declared opaque type (matching `Std.Spa` / `Sky.Http.Server`), and
  codegen no longer resolves a bare kernel-implicit name to a same-named local —
  closing the class for every kernel-implicit name (`Session`, `Request`,
  `Response`, …), not just `Route`.
- **New `xtask erasure-fuzz` gate.** It generates well-typed erasure-crossing
  programs and builds *and runs* them, asserting `type-check ⟹ go build ⟹ no
  panic` — a permanent guard for the "compiles clean, panics at runtime" class.

### Type checking & diagnostics

- **Unknown qualified kernel members are rejected at `sky check`, not codegen.**
  Calling a member a kernel module does not have — `List.sum`,
  `Basics.remainderBy`, or an unknown member of a `.sky`-migrated module such as
  `Live.nope` / `Jobs.nope` / `Tui.nope` — now fails at type-check with a clear
  `[E1001]` "no member" error and a did-you-mean, instead of type-checking to
  `any` and failing later with a codegen `[E4005]`. A new `xtask kernel-members`
  drift gate keeps the compiler's kernel tables, the stdlib `.sky` `exposing`
  lists, and the runtime exports in sync — with a proven falsifier — so the class
  cannot silently return. (`sortWith`/`sortBy`/`filterMap` are now importable
  both qualified and via `exposing`; the phantom `List.parallelMap` /
  `Io.readBytes` are gone.)
- **Compiler hints link to public docs.** Diagnostics that reference a guide —
  the typed-`Secret` migration hint above, the `[observability]` / `sky.toml`
  build notes, the config-migration notice, and the `sky doc` deprecation notes
  on the retired front-door modules — now point at a full
  `https://github.com/anzellai/sky/blob/main/docs/…` URL instead of a
  repo-relative `docs/…` path that a `sky upgrade` user has no way to open.

### Reliability

- **`sky install` no longer fails on a transient inspector-spawn race.** The Go
  FFI inspector (`sky-ffi-inspect`) is retried on `ETXTBSY` ("text file busy") —
  the case where a just-built inspector binary is still held open by the linker
  at the instant it is executed — so a first inspection after a rebuild no longer
  fails spuriously.

## v0.22.1 — Sky.Spa: one command to run a split app (2026-08-25)

### `sky build` / `sky run` auto-split a Sky.Spa app

Running a split Sky.Spa project used to take three steps — `sky spa-split
src/Main.sky --out .split --build`, then `cd .split/backend && ./sky-out/app`.
Now the two commands you reach for first Just Work on a `Spa.app` entry:

- **`sky build src/Main.sky`** derives the wasm frontend + native backend (+ the
  shared codec) under `.split/` (`--out` to override) and builds both.
- **`sky run src/Main.sky`** does that and runs the backend — which serves the
  frontend + `/_rpc` + `/_sky/console` + `/_sky/metrics` same-origin, one binary.

**`--target` and `--embed` compose** with the split: `--target
web|desktop|ios|android` selects the frontend delivery shell, `--embed` bundles
PostgreSQL into the backend, and they combine (`sky build --embed --target ios
src/Main.sky`, `sky run --embed src/Main.sky`). Only `sky check` (type-checks the
shared source), an explicit `--wasm` (raw client build), and a project already
generated by a prior split skip the auto-split. The explicit `sky spa-split
<entry> --out <dir> [--build] [--target] [--embed] [--broker]` stays as the
advanced form for when you want the generated trees kept at a chosen path.

Detection keys on the entry importing `Std.Spa`; the generator marks its output
projects so building the generated frontend never re-splits.

## v0.22.0 — Sky.Spa: one language, every platform (2026-08-24)

### Sky.Spa — client-side wasm apps, now a supported feature

Sky.Spa graduates from preview to a supported part of the stdlib (`Std.Spa`). You
write the same `Model / Msg / update / view` you would for Sky.Live, and the whole
TEA loop compiles to `GOOS=js GOARCH=wasm` and runs on the client — pure `update`
branches with zero round-trip. Highlights:

- **Auto-split** — `sky spa-split <entry>` derives a wasm frontend + a stateless
  native backend + a shared codec contract from one project; effectful branches
  become typed RPCs, pure UI branches stay client-local.
- **`Std.Native`** — 19 client device capabilities as typed effects
  (`Task Error a`): clipboard, local storage, geolocation, share, vibrate,
  notifications (native iOS/Android bridge), battery, online status, language,
  dark-mode, open-URL, set-title, file/photo/camera pickers — plus `Native.bridge`,
  a user-extensible primitive so an app (or a library) registers its OWN native
  capability without a compiler change.
- **`Std.Bundle`** — cross-platform packaging identity in code (`withName` / `withId`
  / `withIcon` / `withVersion` / `withPermission` / `withAsset`), so `sky build
  --target web|desktop|ios|android` fills the Info.plist / AndroidManifest / icons.
- **Native libraries** — a Sky package may ship `native/ios/*.swift` /
  `native/android/*.java` + entitlement/manifest fragments; `sky add --sky` +
  `import` pulls in the Sky wrapper AND its native code, linked into the shell.
- Examples `60-spa-todos` … `64-spa-native` (web + iOS + Android).

### ⚠ Breaking changes — Sky.Live config: what was silently ignored now takes effect

Every Sky.Live setting (`port`, `store`, `storePath`, `ttl`, `idleEvict`) now
resolves through ONE precedence rule, highest first:

> **operator env (shell or `.env`) → `Live.withX` builder call →
> seeded default (`sky.toml` / compiler) → hardcoded fallback**

This was always the documented intent (and was already `withPort`'s behaviour),
but the four settings actually resolved through three different orders. The
resolution now lives in one function (`runtime-go/rt/live_config_precedence.go`),
measured end-to-end by the `config-matrix` gate. What that changes for a running
app — in each case, **a builder or variable that was silently ignored now takes
effect**, so an app relying on the broken behaviour will see it change:

- **`Live.withTtl` now works.** Its value could never reach the runtime before —
  the `sky.toml`-seeded default (1800s when unset) always won. An app that calls
  `withTtl` now gets the TTL it asked for; an operator's `SKY_LIVE_TTL` still
  overrides it.
- **`SKY_LIVE_STORE` and `SKY_LIVE_STORE_PATH` now beat `Live.withStore` /
  `Live.withStorePath`.** Previously those builders silently beat the operator's
  environment (the code read the env var only when no builder value was set), so
  a session store could not be repointed (e.g. at a mounted volume) without a
  recompile. If your app calls either builder AND the environment carries a
  different operator-set value, the store now follows the environment.
- **`SKY_STREAM_DEBUG` and `SKY_HTTP_CLIENT_TIMEOUT` now work from a `.env`
  file.** Both were read before `.env` loading, so setting them there did
  nothing — the latter left every outbound HTTP request pinned at the 30s
  default even when a longer timeout was configured the documented way. Only a
  shell `export` worked before; both routes work now.
- **A sub-app's explicit config no longer loses to the host's `sky.toml` seed.**
  The inline console sets its own 30m session TTL, and a host `[live] ttl` used
  to override it; it now keeps its own value. An operator's env still overrides
  everything.

Not changed: `Live.withPort` and `Live.withIdleEvict` already resolved in this
order, and an app that never calls a builder observes exactly what it observed
before — verified cell-by-cell against the measured baseline
(`docs/coverage/config-matrix.json`).

## v0.21.1 — a codegen fix the nightly caught the morning after v0.21.0 (2026-08-20)

**Codegen fix (the reason to upgrade).** An **annotated row-polymorphic
record-update function** passed as a value to a typed higher-order function
(`List.map bump xs`, where `bump : { r | n : Int } -> { r | n : Int }` updates a
record and `xs`'s element type is concrete) emitted the callback with an erased
Go signature while the call site emitted the monomorphised `rt.List_mapT` twin —
so the generated Go failed `go build` with a `func(any) any` vs
`func(Rec) Rec` type error. It type-checked, so `sky check`/`sky build` surfaced
it as a confusing Go error rather than a clean Sky one; no program that built
was ever wrong from it. The reference is now typed by the symbol's real emitted
signature, so it falls back to the erased `rt.List_mapAny` and builds. v0.21.0
shipped with this; v0.21.1 does not.

**Why v0.21.0 missed it.** The trigger is a synthetic combination real code
avoids (all 60 examples and two production apps built and deployed fine); only
the exhaustive **T2 build-run corpus**, which is nightly-only, exercises it — and
it caught it the morning after the tag. The release gate now runs the full suite
(CLAUDE.md §0.2.1), so a gate we own can no longer find a regression one tier too
late.

**Gate hygiene (no user-facing effect).** `11-fyne-stopwatch` (a Fyne GUI
example whose FFI can't build on headless CI) is excluded from the coerce-floor
floor with a reason, undoing a stray macOS re-bless that broke the nightly
example-sweep.

## v0.21.0 — one config front door, and telemetry you can afford to keep (2026-08-19)

> **Upgrade note.** Two things change behaviour. (1) The `[auth]` `sky.toml`
> section is **removed** — `driver` / `tokenTtl` / `cookieName` were seeded into
> every app and read by nothing; a build now prints a migration LIST telling you
> to delete them (nothing else to do). (2) In **development** the server now
> binds **loopback (127.0.0.1)**, not every interface — so a zero-config app no
> longer publishes its unauthenticated dev console to your LAN. Set `SKY_HOST` to
> override either way; production still binds all interfaces. Everything else is
> additive, opt-in, or a fix.

This release gives cross-cutting configuration a single typed front door, makes
authenticated sessions survive activity instead of a hard cutoff, and makes the
telemetry the console records something you can keep on a real database without
watching it eat the disk.

### New — the `Sky.Config` front door

- **Typed cross-cutting config.** A top-level `config` binding, built with
  `Sky.Config` `withX` builders — `withLog` / `withDatabase` / `withSessions` /
  `withJobs` / `withCsrf` / `withTelemetry` — replaces the stringly-typed
  `sky.toml` sections for everything but the app's own shape. One precedence,
  shared with `Live.withX`: **operator env > `withX` > seeded `sky.toml` default
  > fallback**. An app that writes no `config` binding is unchanged.
- **Legacy config prints a migration LIST.** When a legacy `sky.toml` key is
  seeding an app, `sky build` / `sky run` name each key and the `withX` builder
  it moves to, so the port from `sky.toml` to `config` is mechanical.
- **`sky config migrate`** rewrites a legacy `sky.toml` into a typed `config`
  binding.

### New — auth that survives activity

- **Sliding (rolling) `Std.Auth` JWTs.** Opt-in re-issue on an authenticated
  request past half the token's life, with an **absolute-lifetime cap** (a
  never-logged-out session can't live forever) and a builder-owned cookie (no
  SameSite downgrade on re-issue). The non-auth `sky_sid` session already slid;
  this brings the JWT in line, so an active user is not cut off at a fixed time.
- **User revocation + suspension.** `Auth.revokeUser` / `disableUser` — a single
  shared-table gate each session evaluates about itself; a revoked verdict
  **evicts** the session (retiring its server-side goroutines), not just a 404.
  No broker, no cross-replica fan-out.

### New — telemetry you can afford to keep

- **A real database size report.** On startup and hourly, one
  `telemetry.storage_size` log event: per-table + whole-database bytes, a
  growth-per-day projection, and — where the runtime owns the disk (SQLite,
  embedded PostgreSQL) — free space with a "disk nearly full" flag. For a remote
  database, set `SKY_TELEMETRY_DB_CAPACITY` (e.g. `100GB`) for a quota-based
  flag. Every figure before this was arithmetic.
- **Counter coalescing** (`SKY_TELEMETRY_AGGREGATION_WINDOW`, default off) keeps
  one cumulative counter row per window instead of one per interaction —
  lossless for rate/delta.
- **Histogram coalescing** (`SKY_TELEMETRY_HISTOGRAM_AGGREGATION_WINDOW`, default
  off) persists a histogram as cumulative OpenMetrics `_bucket`/`_sum`/`_count`
  rows per window — a lossy, bucket-resolution trade for a reader that consumes
  bucket rows.
- Each `SKY_TELEMETRY_*` storage setting also has a `Sky.Config` builder
  (`withTelemetryAggregationWindow`, `withTelemetryHistogramWindow`,
  `withTelemetryDbCapacity`, `withTelemetrySynchronousCommit`); env still wins.

### ⚠ Breaking changes

- **`[auth]` `sky.toml` section removed.** `driver` / `tokenTtl` / `cookieName`
  were read by no runtime code (`Auth.signToken` takes its TTL as a Sky
  argument; the auth cookie name is not a runtime setting). A build prints the
  migration list; delete the section.
- **Development binds loopback.** The dev listener was on `0.0.0.0`, exposing the
  unauthenticated dev console + `/_sky/metrics` on the LAN. Dev now binds
  `127.0.0.1`; production binds all interfaces; `SKY_HOST` overrides either.

### Fixed / Security

- **CSRF cookie isolation for bundled sub-apps.** The CSRF cookie was a global
  name at `Path=/`, so a host and its in-process sub-apps shared it (403s after a
  sub-app visit). Now per-app named, mirroring the session cookie.
- Two silent telemetry/analytics retention failures (a `recover()` that
  swallowed a panic and killed retention; an unbounded shared-pool `SELECT` on
  every Analytics-tab load) fixed with per-cycle recover + windowed/indexed
  queries.

### Performance

- **`Cmd.perform` concurrency is bounded** (per-session + global permits) so a
  client firing effects faster than they complete can no longer spawn unbounded
  concurrent effect work; deadlock-free (the dependent-perform spawn is
  fire-and-forget) and parallel-fetch is not serialised.
- **`Std.Ui` render fast path** — a typed `HtmlToVNode` path removes the top
  allocator on attribute-heavy views.

---

## v0.20.3 — the PostgreSQL Sky ships, and the pool it never configured (2026-08-15)

> **Upgrade note.** One thing you can measure changes: the PostgreSQL connection
> pool is now sized, where it was previously left on Go's `database/sql`
> defaults. If your app sustains more than 32 concurrent database operations, or
> you count idle connections on a shared server, read ⚠ Breaking changes below.
> Everything else is additive, and every knob has an override.

`sky` now ships and supervises PostgreSQL across four tiers, so running the same
engine in development that you run in production is the easy path rather than
the one you set up yourself. Developing on SQLite and deploying on Postgres is
how dialect differences reach users. The rule that makes it work is that **the
app binary never knows which tier it is in** — it consumes a DSN, and only the
provisioner changes.

Getting there meant looking at what `Std.Db` does with a PostgreSQL once it has
one, and the answer was: less than it claimed. Hence the breaking change below.

### ⚠ Breaking changes

- **The PostgreSQL connection pool is configured.** It previously was not:
  `Db.connect` clamped SQLite to one connection and let every other driver fall
  through on Go's `database/sql` zero values — `MaxOpenConns = 0`
  (**unlimited**), `MaxIdleConns = 2`, no connection lifetime, no idle reaping —
  behind a source comment asserting those defaults were "already sane". They
  were not, in both directions: unlimited is how a burst reaches `FATAL: sorry,
  too many clients already` (PostgreSQL's own `max_connections` default is 100
  and each backend is a process), and two idle connections is how a pool that
  briefly grew to twenty throws eighteen away and re-dials them on the next
  burst.

  The default is now **4 × CPU, clamped 4–32** on a long-lived host, and
  **2 × CPU, clamped 2–8** when the runtime detects serverless (the same
  `K_SERVICE` / `AWS_LAMBDA_FUNCTION_NAME` fingerprints the telemetry exporter
  already uses; force it with `SKY_RUNTIME_MODE=vm` / `=serverless`).
  `MaxIdleConns` is set **equal to** `MaxOpenConns`, connections retire after
  **30 minutes**, and an idle one is reaped after **5 minutes** (**60 seconds**
  serverless).

  Two consequences deserve stating plainly:

  - **An app that genuinely sustains more than 32 concurrent database
    operations will now queue rather than open more backends.** For most apps
    this is the fix rather than the regression — unlimited is how you reach
    `too many clients` — but it is a change in behaviour under load, not only
    in configuration.
  - **Each app now holds more idle connections than before**, because idle was
    2. On one PostgreSQL serving several Sky apps, that changes the arithmetic:
    the server sees the sum, not any one pool.

  *Migration:* nothing to do unless one of the above describes you. If it does,
  set the number you want — `[database] maxOpenConns` / `maxIdleConns` /
  `connMaxLifetime` / `connMaxIdleTime` in `sky.toml`, or
  `<PREFIX>_DB_MAX_OPEN_CONNS` and friends in the environment. Raising the
  ceiling is a decision about your server's `max_connections` budget, which is a
  fact about your deployment the app cannot see — which is why it is explicit
  rather than automatic. `maxOpenConns = 0` still means unlimited and is
  honoured, with a warning saying what it means.

- **The runtime's own PostgreSQL pools are bounded too.** A Sky.Live app on
  Postgres opens several pools in one process and they share one server's
  budget, and each was on the same unconfigured defaults — the session store,
  the hottest of them, unbounded. The Sky.Live session store and the
  `Std.Analytics` store are now a **quarter of the app pool, clamped 2–8**; they
  do small point work with sub-millisecond service times, so a handful of
  connections sustains far more than the app's query pool needs. Raising
  `<PREFIX>_DB_MAX_OPEN_CONNS` raises them proportionally, so one knob still
  governs the whole process's footprint. Telemetry persistence takes a fixed 4
  (it cannot import the sizing without a cycle).

  **What they add up to matters more than any one of them**, and it is worked
  through in
  [`docs/skydb/embedded-postgres.md`](docs/skydb/embedded-postgres.md#connections-and-capacity):
  an 8-core process now asks for 56 connections, so **two of them exceed
  PostgreSQL's default `max_connections = 100`** and the second is refused. That
  is a real ceiling to plan against — and it is still the improvement, because
  the number it replaces was unbounded.

### Not changed — deliberately

Recorded because each is the change a reader would reasonably expect alongside
the above, and each was declined:

- **Transaction isolation is untouched.** `Std.Db.transaction` still begins at
  the driver default (READ COMMITTED on PostgreSQL); internally `Opts == nil`
  reproduces the historical `Begin()` exactly. Raising the default to
  SERIALIZABLE would start surfacing `40001 serialization_failure` to apps that
  have never seen one and carry no retry — a breaking change wearing a bug fix's
  clothes.
- **The SQLite single-connection clamp stands.** It is a correctness constraint,
  not a tuning choice: SQLite has one global writer lock, and a second
  connection reintroduces the `SQLITE_BUSY` class. The pool keys are therefore
  *ignored* on SQLite, with a warning naming the one you set, rather than
  silently honoured into a regression.
- **The emitted Go is byte-stable.** Every program's `main()` gains four
  prologue calls for the embedded tiers; they are no-ops without a bundle. The
  `repro` gate is 53/53 byte-identical, and `coerce-floor` and the oracle-parity
  gates pass unchanged.

### Added — `sky` ships and supervises PostgreSQL

Four tiers, one app binary. Full design, trade-offs and operational detail:
[`docs/skydb/embedded-postgres.md`](docs/skydb/embedded-postgres.md); the verbs
are in [`docs/tooling/cli.md`](docs/tooling/cli.md) and the keys in
[`docs/sky-toml.md`](docs/sky-toml.md).

- **`sky db start` / `stop` / `ps`** — a per-project cluster in `.skydata/pg/`
  (gitignored) on a **unix socket**, so there is no port to race over and
  nothing on the network. Tuned small (`shared_buffers = 32MB`), so an idle
  project cluster costs tens of megabytes. `sky db ps --all` lists every cluster
  on the machine.

  Lifetime follows the verb. `sky run` / `sky watch` are **ephemeral** — they
  start the cluster and stop it on exit, ref-counted so two concurrent runs do
  not stop each other's database. `sky db start` is **persistent** and stays up
  until `sky db stop`, which is the mode for running `./sky-out/app` repeatedly.

- **`sky db provision --embed`** fetches Sky's own PostgreSQL build into
  `~/.sky/postgres/<version>/`, checksum-verified and installed atomically, and
  pins the version in `sky.toml` as `[database] postgresVersion`. The pin is not
  decoration: binary discovery prefers it over a newer cached build, so a
  checkout on another machine gets the PostgreSQL the project states rather than
  whichever that machine provisioned last. `SKY_POSTGRES_BIN` still outranks it.

- **`sky build --embed src/Main.sky`** bundles PostgreSQL **into the binary** —
  `./sky-out/app --embed` (or `SKY_EMBED_POSTGRES`) then runs its own database
  with nothing installed on the host, in `--data-dir <path>` / `SKY_DATA_DIR` /
  `./.skydata`. A directory the system may empty (`/tmp`, `/var/tmp`,
  `/dev/shm`, `$TMPDIR`) is refused rather than silently used for a database.
  `SKY_DB_OP=migrate` makes a deployed binary self-migrate against the cluster
  it just started, and exit.

  Cost is an estimated ~25–30 MB compressed (the only bundle measured to date
  is `postgres-14.21-darwin-arm64` at 7.5 MB, which added 7.63 MB to the
  binary — the archive plus ~87 kB of metadata; the 25–30 MB projects a larger
  release bundle that is not yet published — see `docs/skydb/embedded-postgres.md`).
  Cross-compilation honours `GOOS`/`GOARCH`, and
  a target with no published bundle is refused before the build rather than
  producing a binary carrying the host's PostgreSQL. `--embed` is a *build*
  flag: `sky run --embed` exits 2 and points at `[database] embedded = true`.

  An app stops only the cluster it **started**. One that finds a live
  postmaster — from `sky db start`, say — adopts it, uses it, and leaves it
  running on exit, naming it and how to stop it. Under `--embed` shutdown is
  ordered: stop accepting, drain in-flight work to completion, then
  `pg_ctl stop -m fast`.

- **`sky db provision --shared`** provisions one host cluster serving several
  apps: `--app <name>` issues a database and a role **per app** (that role gets
  `CONNECT` on its own database and `PUBLIC` is revoked, so one app cannot read
  another's), authenticating with `scram-sha-256`. `--service` writes a systemd
  unit or launchd job; `--backup` schedules a daily per-app `pg_dump`. Tuning
  comes from the host's real RAM and CPU (`SKY_PG_TUNE_MEM_MB` overrides it
  inside a cgroup-limited container). Running as root is refused, re-running
  `--app` is idempotent, and `--rotate-password` issues a new credential — the
  stored one is a SCRAM verifier and cannot be read back.

  Provisioning refuses to touch a role or database of that name that Sky does
  not own, and refuses a cluster it did not harden (one still carrying
  `local all all trust`), rather than adopting someone else's PostgreSQL.

- **`sky doctor`** gains an `embedded-postgres-missing` check — it fires only
  when `[database] embedded = true` and no PostgreSQL is discoverable, and
  `sky doctor --fix` provisions one. `sky init` now gitignores `.skydata/`
  alongside `sky-out/`, `.skycache/` and `.skydeps/`.

- **`[database] embedded = true`** is the opt-in. With it, `sky run` starts this
  project's cluster and hands the app `<PREFIX>_DB_PATH`; the app is unchanged,
  calling `Db.connect ()` and reading a DSN exactly as it does against a managed
  server.

  **`embedded = true` (or `--embed`) alongside `path` / `url` / `SKY_DB_PATH` /
  `DATABASE_URL` is an error, not a precedence rule** — refused before the build
  by the toolchain, and at startup by a binary that finds both. It names the
  first offending source. There is no safe answer: preferring the cluster means
  the app
  writes to a throwaway local directory while you believe it is talking to the
  server you named, and preferring the DSN means the opt-in is a line of
  configuration that does nothing.

> **Bundles are not published yet.** `sky db provision --embed` resolves a
> release built by `.github/workflows/postgres-bundle.yml`, and no
> `postgres-bundle-v*` tag has been cut — so it has nothing to fetch until one
> is. The paths that work today are `SKY_POSTGRES_BIN`, a local bundle, or a
> system PostgreSQL, all of which `sky db start` accepts.

### Added — PostgreSQL pool + transaction configuration

- **`[database] maxOpenConns` / `maxIdleConns` / `connMaxLifetime` /
  `connMaxIdleTime`**, each with a `<PREFIX>_DB_*` environment override.
  Durations accept Go syntax (`"30m"`, `"90s"`, `"1h30m"`) or a bare integer
  read as seconds, because that is what an operator arriving from a JDBC or
  pgbouncer config will write; `0` disables a limit. A typo'd number warns and
  falls back rather than silently becoming a default. **You should not need
  these** — reach for them when you know your server's connection budget and how
  many instances share it.

- **`[database] isolation` and `txRetry`**, both opt-in and both off by default.
  `isolation` accepts `read uncommitted` / `read committed` / `repeatable read`
  / `serializable`, in any case and with spaces, hyphens or underscores;
  `snapshot` and `linearizable` are deliberately refused because PostgreSQL
  implements neither and accepting them would turn a config typo into a runtime
  error at the first transaction. `txRetry` retries a transaction that fails
  with `40001` / `40P01`, classified by **SQLSTATE, never by message text**,
  with exponential backoff from 5 ms capped at 200 ms.

  > `txRetry` requires a **replayable** transaction body and the runtime cannot
  > check that for you. Retrying means running the body again — and a `Task`
  > body may already have sent an email, charged a card or called a third-party
  > API before the conflict was detected. `ROLLBACK` undoes none of that: the
  > database's half of the work is atomic, the outside world's half is not.
  > Enable it only when every effect inside the body is a write on the same
  > transaction or genuinely idempotent.

### What is in a bundle, and what is not

- **Built from source in CI**, PostgreSQL **18.6** pinned, for `linux-amd64`,
  `linux-arm64`, `darwin-amd64` and `darwin-arm64`. Windows is out of scope —
  use a system PostgreSQL and `SKY_POSTGRES_BIN`.
- **`psql` is deliberately excluded.** It links GNU readline, which is GPL-3.0,
  and that would relicense the binary you ship. A bundle carries `postgres`,
  `initdb`, `pg_ctl`, `pg_dump`, `pg_dumpall` and `pg_restore` — enough to run,
  back up and restore, which is what an embedded database owes you. Use your own
  `psql` against the DSN.
- **Extensions**: `pg_trgm`, `pgcrypto`, `hstore`, `citext`, `btree_gin`,
  `btree_gist`, `pg_stat_statements` and `postgres_fdw` from contrib, plus
  **pgvector** 0.8.6 and **pg_partman** 5.5.0 (both PostgreSQL Licence). PostGIS
  (GPL-2.0), TimescaleDB (TSL) and Citus (AGPL-3.0) are excluded on licence
  grounds, not on merit.
- **Every bundle publishes an SBOM** listing each linked library, its licence
  and a verdict, and a **GPL / LGPL / AGPL link gate** fails the build if one
  reaches the artifact. The gate reads the built binaries rather than the
  configure line, walks every shared object (extensions are `dlopen`ed, so
  checking `postgres` alone would miss them), follows symlinks — a GPL library
  shipped as a symlink is still shipped — and refuses to report a verdict at all
  when `objdump`/`otool` is missing rather than passing by default. It now runs
  per-commit, so a red verdict blocks a merge.
- `NOTICE.md` carries the PostgreSQL copyright and the `psql` rationale.

### Known, and documented rather than discovered

- **Ctrl-C during `sky run` does not stop the cluster.** SIGINT reaches the
  whole process group, so `sky run` never runs its cleanup and the cluster is
  left up holding a stale reference. It is self-healing — the next registry read
  prunes it — and `sky db ps` / `sky db stop` see it meanwhile.
- **Two concurrent `./app --embed` on one data directory**: the one that started
  the cluster exiting first stops it underneath the one that adopted it. The
  adopter prints and exits non-zero rather than losing data silently.

## v0.20.2 — the gates that only ran at release (2026-08-13)

No compiler, stdlib or runtime change. Every entry here is CI enforcement, and
it is tagged so the line has a clean marker rather than because a user gains a
feature: `sky upgrade` from v0.20.1 changes nothing you can observe in a build.

Recorded because the omissions were real, and each is now something that goes
RED rather than something someone remembers.

### Gates that existed and did not run

- **The editor-parity corpus could shrink for a whole cycle.** `LSP_EXPECTED`
  pins it at 49 cases, but that assertion lived in a harness body that only
  `--tier t1` executes — a RELEASE invocation. Per-push CI calls `xtask lsp`
  directly and checked only that the cases which RAN passed, so deleting cases
  stayed green until tag day. Now enforced per-push; zero cases and a missing
  report are failures too.
- **A killed build reported itself as a rejected program.** The corpus runner
  kept only a boolean status and discarded the exit code and signal, so four
  `go build`s killed on a constrained runner read as a codegen regression in the
  `record_update` family and took three CI rounds to tell apart. It now names
  the signal and says NO DIAGNOSTIC when the build emitted no error of its own.
- **The required-check fan-in could only see one workflow file.** A second
  push-triggered workflow with a failing job would not have blocked a merge.

### Gates that could not be trusted

- **An ordinary `cargo test` rewrote a tracked proof ledger.** The falsifier
  proof timestamp refreshed on any test run, so it measured when someone last
  ran the tests rather than when the mutation was last proven — and `git status`
  after testing was never clean. `SKY_PROOF_LEDGER` redirects it; the suite now
  leaves the tree clean.
- **A reject witness was red for two reasons.** `ambiguous_type_name.sky` called
  a name that does not exist, so it carried an unknown-name defect alongside the
  ambiguous-type defect it exists to pin. The declared-codes-subset rule kept it
  green either way.

## v0.20.1 — the paragraph that was not a paragraph, and the tier nobody ran (2026-08-13)

### Fixed — `Std.Ui`

- **`el` inside `paragraph` emitted a `<div>`, and the browser hoisted it out of
  the `<p>`.** The highlight-a-phrase pattern `paragraph`'s own docstring
  recommends — `Ui.paragraph [] [ Ui.el [ Font.bold ] (Ui.text "Sky.Live"),
  Ui.text " — web UI" ]` — produced flow content inside a paragraph, which the
  HTML parser closes the paragraph *before*. So the rendered document was a
  paragraph, then a sibling block, then a bare text run outside any paragraph:
  the highlighted label broke onto its own line and the text after it lost the
  paragraph's formatting. Visible on any bullet list built this way.

  Two independent faults produced it, and fixing either alone still rendered
  wrong: the TAG (a generic node fell back to `div` regardless of context) and
  the DISPLAY (`flex` inside a text run). Inside a paragraph, `el` is now a
  `<span>` with `display: inline`, and `row`/`column` become `inline-flex`, so a
  highlighted phrase wraps with its sentence instead of splitting it. Nothing
  outside a paragraph changes — five accept-parity assertions pin that, because
  keying on parent context is exactly how a fix like this flattens every layout
  in every app.

  The regression test asserts on the EMITTED MARKUP, because nothing else could
  tell the two renderings apart: the broken version compiled, type-checked, ran,
  and passed every existing gate.

### Fixed — `Std.Markdown`

- **Blockquotes and images render.** `> quote` consumes its marker and renders
  with a left rule (typed `Border` attributes, so it follows the theme);
  `![alt](url)` renders a real `<img>`. Both were previously "deliberately not
  supported in v1", with the marker or a literal `!` left in the text. An
  image's `src` goes through the same URL guard as a link's `href`, so
  `![x](javascript:…)` becomes `about:blank` and `data:image/…` still works.

### Toolchain

- **`sky check`/`sky build` no longer compile a runtime file the compiler
  deleted.** The build materialised `runtime-go/rt` into `sky-out/rt` and never
  pruned it, so upgrading across a release that REMOVES a runtime source left
  the old file behind and `go build` failed on helpers that were correctly gone
  — an error naming a file you never wrote, surviving every rebuild until you
  thought to wipe `sky-out/`. Nothing caught it because the examples are built
  from a wiped slate, and the wipe is what hides this class.

### Internal — gates

Not user-visible, recorded because the mandate for this cycle was that a gate
which cannot fail is worse than no gate.

- **The harness T2 tier ran in no workflow at all** — 383 behavioural
  assertions, including the `Dict` key-type × access-shape crossing built after
  #174's `Dict.foldl` panic reached a release. It now runs nightly. Per-push was
  tried first and reverted: it costs 25+ minutes on a runner against a 900s
  per-push ceiling, and raising that ceiling to fit it would be the budget drift
  the ceiling exists to catch.
- **Three release-only gates were red on `main`** while per-push CI was green —
  the conformance census, the coverage denominator ratchet, and the coverage
  ledger. All three now pass, and the denominator's shrink is accounted for by
  name rather than re-baselined.
- **The kernel-signature surface went 93 → 69 unsigned members** across the
  v0.20 line, and the remainder now carries a dated review (2027-02-12) enforced
  by a test, plus a test pinning the count so the hand-maintained number cannot
  drift again.
- **A missing Neovim reported a *green* editor-parity gate in CI.** It now fails
  there and still skips locally.

### Added

- **`Std.Markdown` renders blockquotes and images.** `> quote` consumes its
  marker and renders with a left rule (typed `Border` attributes, so it follows
  the theme); `![alt](url)` renders a real `<img>`. Both were previously
  "deliberately not supported in v1", with the marker or a literal `!` left in
  the text. An image's `src` goes through the same URL guard as a link's `href`,
  so `![x](javascript:…)` becomes `about:blank` and `data:image/…` still works.

### Fixes

- **`Std.Markdown` documented a hard line break it never implemented.** The
  module and `docs/stdlib.md` both listed "trailing-double-space → `<br>`" as
  supported. Nothing in the parser ever looked for it, so the break was silently
  dropped. This is the same class as the tables defect fixed below, inverted —
  so the unsupported set is now a machine-checked declaration with a dated
  expiry (`rust/crates/project/tests/declared_stdlib_gaps.rs`) rather than a
  comment, and CI goes red on its own when a date arrives.

- **`Std.Markdown` ordered lists stopped working at the eleventh item.** The
  marker test was equality against the hard-coded prefixes `"1. "`…`"10. "`, so
  `11. k` silently became a paragraph in the middle of a list. The digit run is
  now scanned, and the marker is stripped by that same scan — previously it
  split on the first `". "` anywhere in the line, so `1. See fig. 2 here` lost
  everything up to `fig. `.

- **`Std.Markdown` horizontal rules were a list of five literals.** `------`
  (six dashes) rendered as a paragraph while `-----` was a rule, and `"----"`
  appeared in the list twice. Any run of three or more `-`, `*` or `_` is now a
  rule, which is what the docstring already claimed.

- **`Std.Markdown` headings did not parse inline markup.** `# **Bold**` rendered
  the asterisks literally.

- **`List.sort` and `List.sortBy` sorted the RENDERING, not the value.**
  `List.sort [ 10, 9, 2 ]` returned `10, 2, 9`; `[ -1, -20, 3 ]` came back
  unchanged; `List Float` and `List Char` were wrong the same way (a `Char` is a
  rune, and its rendered form is its decimal code point, so `[ 'a', '~', 'B' ]`
  sorted as `~ B a`). `List String` was correct, which is why it survived.
  Both now share the ordering dispatch `<` / `>` / `compare` already used, so
  the four cannot disagree. `List.sortWith` was always correct — it takes your
  comparator.

- **`Std.Markdown` did not filter link URLs, against its own promise.**
  `Markdown.render "[x](javascript:alert(1))"` emitted
  `<a href="javascript:alert(1)">` verbatim, while the module documents itself
  as *"safe to feed UNTRUSTED markdown … no bluemonday-equivalent sanitiser
  needed"*. HTML-escaping does not help: the payload contains no metacharacter.
  Fixed in `Std.Ui`, at the single site every URL-bearing attribute passes
  through, so `Ui.link`, `Ui.image`, a form `action` and a hand-written
  `Ui.htmlAttribute "href" …` are all covered.

  **Behaviour change:** an `href` / `src` / `action` whose scheme is
  `javascript:`, `vbscript:`, or `data:` other than `data:image/` now renders as
  `about:blank`. Every other URL — relative, `https:`, `mailto:`, `tel:`,
  `blob:`, `#fragment`, custom app schemes — is unchanged.

- **`Std.Markdown` documented tables as unsupported while rendering them.**
  The docstring now matches the parser, and says what the genuinely unsupported
  constructs do instead (a blockquote keeps its `>` marker; an `![alt](url)`
  renders as `!` plus a link).

## v0.20.0 — the tests that find bugs, and the 30 they found (2026-08-11)

> **Upgrade note.** Two classes of program that used to compile are now
> rejected, and both were accepting genuinely broken code — see
> ⚠ Breaking changes below. Everything else is additive.

This release is mostly about the test suite, which sounds like an internal
matter and is not: overhauling it surfaced **~30 defects in the compiler,
runtime, stdlib and tooling**, several of which produced wrong answers or
runtime panics from code that compiled clean.

### ⚠ Breaking changes

- **An ambiguous unqualified name is now an error `[E1012]`.** Two modules that
  both `exposing (..)` the same name, referenced without a qualifier, used to
  compile and silently resolve to whichever module was imported LAST — so
  reordering two import lines changed what your program computed. Sky now
  refuses to pick.

  *Migration:* qualify the reference (`Alpha.label`), or narrow one import's
  `exposing (…)` list. The compiler names both modules and both qualified forms.

  The implicit prelude is deliberately exempt: `Sky.Core.Prelude exposing (..)`
  alongside `Sky.Core.Math exposing (..)` still compiles, because `sky init`
  emits the prelude import unconditionally and its presence is not a choice you
  made. Verified across every example and six real applications: **no working
  program changes meaning.**

- **An over-applied kernel-qualifier call is now an error `[E2007]`.**
  `Path.join "a" "b"` type-checked and then failed `go build` with a raw Go
  message (`too many arguments in call to rt.Path_join`). It now reports
  `join is declared as 1-arg, called with 2 arg(s)` with source context.

  *Migration:* `Path.join [ "a", "b" ]` — it takes a list of segments.

- **A failing `main : Task Error ()` now exits non-zero.** It previously exited
  0 and printed nothing, so a failed job looked like a successful one. Scripts
  that relied on the old exit status will now correctly see a failure.

- **Emitted Go changed.** Record field reads and tuple projections on named
  aliases no longer round-trip through runtime coercion. This is a
  correctness/performance improvement with no source change required; it is
  listed here because generated output is not byte-identical to v0.19.

### Fixed — correctness

- **A misspelled import could panic at run time.** `import Std.NoSuchModule as
  Nope` type-checked, emitted Go, passed `go build`, and panicked with
  `rt.AsInt: expected numeric value, got <nil>`. Unrecognised paths fell through
  to the Go-FFI classification, whose references resolve leniently to `nil` — but
  a `Std.*` / `Sky.*` path can never be a Go package. Now rejected `[E1001]` at
  the import, for all four shapes (call, value reference, type reference, and an
  import that is never used). The un-aliased spelling was always rejected; only
  the alias path was open.

- **`Std.Jobs` silently degraded to an in-process memory queue** on all four
  store-failure paths — enqueued jobs lost on restart, never shared between
  replicas, no error. Now a hard startup failure under `ENV=production`, with
  `memory` still available as a deliberate opt-in.

- **A failed job's `last_error` was a Go struct dump** (`{0 Error [7 {msg
  <nil>}]}`) — the operator's only record of why a job dead-lettered.

- **`Store.insert` returned rows-affected instead of the assigned id.**

- **Postgres was broken in three field-builder kernels** which never rebound
  `?` to `$n`.

- **`Input.checkbox` never emitted the `checked` attribute**, and
  `Std.Ui.Events.onInput` had the wrong signature.

- **`Live.withPort` lost to the compiler-injected `sky.toml` port default.**

### Fixed — configuration that was honoured by nothing

Each of these read as configured and was wired to nothing:

- **`[jobs]` was parsed by no one**, while the runtime's own error told
  operators to "set sky.toml `[jobs]` store_path" and, under `ENV=production`,
  refused to start. Now parsed (`store`, `storePath`) and documented.
- **`[live] input`** — the runtime hardcoded `"debounce"` behind an `// or
  "blur"` comment. Now selectable, with an unrecognised value falling back
  loudly rather than being served to a client that would ignore it.
- **`[auth] session_ttl`** and three siblings, shipped in two examples: three
  are not keys at all and `session_ttl` is `tokenTtl` misspelled, so both
  examples advertised a 24-hour session and got the default.

**Any unrecognised key in a runtime config section now produces a build
warning** naming the accepted keys — the parser used to drop them in silence.

### Fixed — tooling

- **`sky test` reported `0 passed`, exit 0, on a file full of tests.**
- **`sky db` verbs destroyed the project's built binary.**
- **`sky check ≡ sky build`** is restored for the kernel-qualifier surface: 94
  advertised members across 15 pseudo-modules had no Sky signature, so the arity
  gate self-disabled and a raw Go error could reach the user. A ratcheting
  census freezes the remaining 93, and a lowering backstop guarantees none of
  them reaches `go build` unchecked.
- **`[database] driver` in `sky.toml` was decorative.**
- The bundled Sky Console had not compiled for ten days.

### Fixed — install

- `install.sh` accepts **`INSTALL_DIR`** (alongside `SKY_INSTALL_DIR`), creates
  the target directory when it does not exist, falls back to `~/.local/bin`
  when `/usr/local/bin` is not writable, and warns when the chosen directory is
  not on `PATH`.

### Internal — the test suite that found all of the above

Not user-visible, but it is why this release exists:

- **~23 gates that could not fail** were found and fixed. `xtask` exited 0 on an
  unknown subcommand; `grep "0 fail"` matched inside `"10 fail"`; SKIP counted
  as PASS; a golden encoded the output of an example whose database call was
  dead code. Every gate now declares a mutation that must turn it red, and an
  empty mutation list fails the **build**.
- **A combinatorial corpus** of 432 cases across five families — stdlib
  behaviour at empty/boundary/unicode/failure edges, rejection by diagnostic
  code with a paired accepted twin, and properties of the emitted Go.
- **A coverage ledger** that is generated, ratcheted, and names what is still
  uncovered: 127 of 141 surfaces at "asserted or better".
- **CI wall-clock** cut from ~2200s to under the 15-minute tier budget by
  parallelising and splitting, never by raising the ceiling.

## v0.19.13 — SECURITY: Sky.Live session binding (2026-08-09)

> **Security release. Upgrade and redeploy every Sky.Live app.** A session-fixation
> flaw let one client act as another. Rebuild with `sky upgrade` and redeploy — no
> app code changes are required.

### Security

- **`/_sky/event` accepted a session id from the request body without binding it
  to the caller's session cookie (session hijack).** Every Sky.Live dispatch
  posts a `sessionId` in its JSON body; the server looked the session up by that
  value alone. `handleSSE` had always required the matching cookie —
  `handleEvent` never did. Anyone who learned another user's session id could
  therefore drive that session: dispatch messages into it, mutate its Model, fire
  its handlers, and read whatever the resulting view rendered. On a multi-tenant
  deployment that reaches another tenant's data, because the session carries the
  identity.

  **CSRF did not protect this.** Sky's CSRF check is a double-submit comparison
  of header to cookie and was never bound to the session id, so a request
  carrying the attacker's *own* valid CSRF pair passed the check and still drove
  the victim's session. Requests under `/_sky/console/…` skipped CSRF entirely.

  The session id is not a secret in practice: while the cookie is `HttpOnly`, the
  same value is rendered into page JavaScript and echoed in request bodies, so it
  is exposed to XSS, browser extensions, shared screenshots, and proxy/access
  logs.

  **Fixed:** `/_sky/event` now resolves the session from the request cookie and
  refuses a body id that does not match it. A request with no session cookie is
  refused rather than falling back to the body value (a mismatch-only rule is
  defeated by simply omitting the cookie). The refusal is byte-identical to the
  existing "session not found" response, so it cannot be used to probe which
  session ids exist. `handleSSE` now resolves through the same helper, so the
  cookie-name derivation has one definition and cannot drift — including for
  console sub-apps, which use their own cookie name and correctly reject a decoy
  under the default name. The session cookie is re-issued on dispatch, so a page
  left open past the cookie TTL keeps working instead of failing every click.

### ⚠ Breaking changes

- **An app served cross-origin in an iframe now fails cleanly instead of
  limping.** `/_sky/event` requires the session cookie, so a deployment where the
  browser blocks third-party cookies — a cross-origin iframe *without*
  `SKY_LIVE_FRAME_ANCESTORS` set — now returns a session-lost reload rather than
  dispatching. Such a deployment was already broken: SSE could not connect and
  the Model was wiped on every page load. The part that appeared to work was the
  flaw itself. **Migration:** set `SKY_LIVE_FRAME_ANCESTORS` to the embedding
  origin (which also sets `SameSite=None; Secure` on the session cookie), or
  serve the app same-origin.

### Fixed

- **`curl … | sh` failed when `/usr/local/bin` did not exist.** The installer
  never created its target directory, so on a fresh macOS, a slim container image
  or a CI runner without that path the writability test failed, the script fell
  through to `sudo mv` into a directory that was not there, and the install died
  with a bare "No such file or directory". The directory is now created — plainly
  if possible, with `sudo` if the parent needs it, and falling back to
  `~/.local/bin` when there is no writable system location and no `sudo` rather
  than failing. A second defect on the same path: `chmod +x` ran unprivileged
  even when the `mv` had needed `sudo`, so it failed on the root-owned binary and
  `set -e` aborted *after* the file had landed, leaving a non-executable `sky`.
  Both now go through the same privilege path.
- **`INSTALL_DIR` is accepted as well as `SKY_INSTALL_DIR`** (and the existing
  `--dir` flag); `SKY_INSTALL_DIR` wins if both are set. The installer also warns,
  with the exact `export PATH=…` line, when the install directory is not on your
  `PATH` — previously a install to `~/.local/bin` reported success and then
  `sky` was not found.
- **The release preflight could not stamp its own success from a git worktree,**
  so `scripts/preflight-tag.sh` passed every gate and the pre-push hook still
  refused the tag. Inside a worktree `.git` is a file, not a directory, so the
  literal `$REPO_ROOT/.git/last-preflight-pass` path named nothing. Both the
  script and the hook installer now resolve it via `git rev-parse
  --git-common-dir`.

- **The `sendBeacon` unload flush was rejected on every CSRF-enabled app, losing
  debounced input on tab close.** `sendBeacon` cannot set request headers, so the
  batch could not carry `X-Sky-Csrf` and was refused with `csrf_missing` — the
  batch path was effectively dead for default-configured browser apps. The beacon
  now carries its token in the request body; the middleware accepts a body-borne
  token only for the Live event path, only for `POST` with `application/json`,
  and only when no header was supplied, comparing it constant-time against the
  `__sky_csrf` cookie. This is the same double-submit binding, not an exemption —
  a cross-origin page still cannot read the cookie. (The body is deliberately
  kept as JSON: switching it to a CORS-safelisted content type would have let a
  cross-origin beacon fire with no preflight.)

### Docs

- `docs/skylive/architecture.md` no longer advertises a session id passed "cookie
  or query param", nor an `/_sky/sse?session=<id>` form that never existed. The
  wire-protocol spec now states that the session cookie is the authority for
  `/_sky/event`.
- `docs/skylive/production-resilience.md` claimed the CSRF token was
  `HMAC(key, sid)` — session-bound. It is not: the token is 32 random bytes with
  no session binding. Corrected to describe what the code actually does. A
  genuinely session-bound token remains future work.

## v0.19.12 — codegen: pattern-destructure + Dict-of-records correctness (2026-08-08)

### Fixed

- **Tuple/record pattern destructuring on an erased subject (#170, #172).** A
  tuple pattern whose subject arrived type-erased — a callback param a
  higher-order function erases (`List.foldr (\x (a, b) -> …)`), a `let`/`case`
  over an `any`-typed value — emitted `_t0.V0 undefined (type any has no field
  V0)` and failed `go build`. Same class for a record pattern on an erased ADT
  payload (`case status of Loaded { x, y } -> …`). The tuple and record pattern
  arms now read their fields reflectively (`rt.TupleField` / `rt.Field`) when the
  subject is erased, matching the `Cons`/`List`/`fst`/`snd` arms that already did.
- **Nested constructor pattern on a generic ADT payload (#172).** Matching
  `Loaded (Just xs)` where `Loaded`'s payload is a generic `a` narrowed the
  payload to its nominal before testing the inner pattern, closing
  `_v.V0.Tag undefined`.
- **Row-polymorphic record update through `foldl`/`foldr` dropped fields (#171).**
  A record updated inside a fold callback (`\item acc -> { acc | value = … }`)
  was lowered to a subset struct that dropped the fields the callback didn't
  touch, so a fold accumulator came back with those fields zeroed. Now preserved.
- **`Dict k (List Record)` correctness (#173).** Three defects, all fixed:
  - an annotated `Dict k (List Record)` returned an **empty** Dict at runtime
    (the typed-map narrow dropped every entry whose value needed a reflect
    narrow);
  - `Dict.keys` / `Dict.toList` on a `Dict Int _` returned the stringified keys
    narrowed to `0` (`[0, 0, …]`) — `Dict.keys` now reconstructs the typed keys
    like `Dict.toList` already did;
  - a record stored in the Dict's value list dropped the fields the builder
    lambda didn't access (`item.name` came back `""`). More broadly, a record
    held as an open-row subset view no longer silently loses its un-accessed
    fields when stored in any container and read back.

  The workaround from the issue (dropping the annotation) is no longer needed.

## v0.19.11 — Sky.Live: bounded session-store memory (tiered cache) (2026-08-05)

### Fixed
- **Durable session stores now bound RAM to the *active* working set instead of
  every session held for the TTL.** Previously the sqlite / postgres / redis
  session stores kept the live `liveSession` pointer (~tens of KB each — Model +
  rendered tree + handlers) of EVERY session in an in-RAM `memCache` until its
  full TTL expired. Under sustained cookie-less traffic — crawlers and bots each
  minting a session — that accumulated `rate × TTL` sessions in RAM, enough to
  OOM a small VM over hours-to-days even with little *human* traffic (it wedged a
  1 GB instance on a 30-minute TTL, and was far worse on a 30-DAY TTL). The
  stores now **evict an idle session's live pointer from `memCache` after a short
  window** (default **5 min**) when it has no active SSE connection — persisting
  a fresh blob first, then tearing down its goroutines — and keep the blob on
  disk / in the external store until the full TTL, **resurrecting it from disk on
  the next request** (single-flight; the reconnecting SSE re-establishes its
  loops). RAM then tracks SSE-connected + recently-active sessions rather than
  everything-within-TTL. On-by-default; no app changes required — an abandoned
  tab / bot session evicts and a returning user resurrects transparently (one
  full re-render on wake). Sessions with a non-gob-encodable Model (the
  memCache-only fallback) are never evicted, so nothing is lost. The in-memory
  store is unaffected (no disk backing). Rebuild or `sky upgrade` to pick it up.

### Added
- **`SKY_LIVE_IDLE_EVICT`** (and `Std.Live.withIdleEvict`) — the idle-evict
  window for the tiered session cache above. Default `5m`; set `0` / `off` or a
  value `>= ttl` to disable (falls back to the previous all-within-TTL
  behaviour). Only the durable stores (sqlite / postgres / redis) honour it.

## v0.19.10 — Sky.Live: navigation scrolls the new page to the top (2026-08-04)

### Fixed
- **Sky.Live navigation now scrolls to the top of the new page**, like a normal
  browser navigation. Previously the runtime restored the pre-patch scroll
  position on every full-body/patch cycle — correct for in-place updates, but it
  meant navigating to a new page (a `sky-nav` link click, a programmatic
  `Navigate`, or any page change) landed you at the *old* page's scroll offset,
  so the new page often appeared anchored mid-page or at the bottom. The runtime
  now distinguishes a real page navigation (the URL pathname changed → scroll to
  top) from an in-place update (SSE tick, same-page event, a filter change that
  keeps the path → leave the scroll exactly where the user had it). Rebuild or
  `sky upgrade` to pick it up; no app changes required.

## v0.19.9 — Security: console API auth no longer trusts a loopback IP (2026-08-04)

### Security
- **The `/_sky/console` read APIs are no longer reachable unauthenticated behind
  a reverse proxy.** The console auth gate (`consoleAccessAllowed`) previously
  treated any request from a loopback `RemoteAddr` as trusted. Behind a reverse
  proxy — the app on `127.0.0.1`, the proxy terminating TLS — **every** request's
  `RemoteAddr` is loopback, so the console `overview` / `logs` / `traces` /
  `metrics-summary` / `errors` / `analytics` endpoints (telemetry that can carry
  PII and secrets) were served **without authentication** in production, and an
  app-side SSRF could reach them too. The gate now authenticates the in-process
  console sub-app by a per-boot internal token (and still accepts the operator's
  `SKY_ADMIN_TOKEN`), falling through to the existing cookie / `SKY_CONSOLE_AUTH`
  gate otherwise, and **never trusts a source IP**. No configuration change is
  required — rebuild or `sky upgrade` to pick up the fix. Anyone running a
  Sky.Live or Sky.Http.Server app behind a proxy with `SKY_CONSOLE_AUTH` set
  should upgrade.

## v0.19.8 — Reliability-hardening pass: 11 fixes + comprehensive e2e coverage (2026-08-02)

A ground-up test-coverage pass across the compiler, standard library, Sky.Live,
LSP, and tooling — driven by the observation that the existing gates prove
"compiles + matches the oracle", not "behaves correctly at runtime". Adversarial
behavioral tests (driving the real Sky-source API through the compiled binary,
with boundary / malformed / platform-dependent inputs) surfaced **11 real
"compiles-clean, behaves-wrong" bugs**, all fixed at root cause and each now
guarded by a permanent regression test. Rebuild with this version to pick up the
runtime fixes; no code changes required.

### Fixed — stdlib correctness (adversarial conformance suites)

- **`Json.Decode.int` / `Codec.int` corrupted large integers and was
  platform-dependent.** JSON numbers were parsed via `float64`, so any integer
  beyond 2^53 (a Snowflake ID, a nanosecond timestamp, a large counter) lost
  precision on round-trip — and `max int64` decoded correctly on macOS but errored
  on Linux (an out-of-range `float64`→`int64` conversion is implementation-defined
  in Go). Now parsed via `json.Number`: the full int64 range round-trips
  losslessly on every platform.
- **`Money.allocate` dropped a cent when splitting a NEGATIVE total.** `allocate 3`
  of `-$100.00` returned `[-33.33, -33.33, -33.33]` (sums to -99.99), violating the
  documented "parts sum to the input exactly" contract — a real defect for refunds
  / chargebacks. The residue is now distributed by sign + magnitude.
- **`Std.Time.addMonths` dropped the year when going BACKWARD across a year
  boundary.** `addMonths -1` of Jan 2023 gave Dec **2023** (should be Dec 2022) —
  the month floored correctly but the year used truncating integer division. Fixed
  via a single floored total-month index.
- **`Sky.Core.Time.timeString` was host-timezone-dependent.** A function documented
  as "pure formatting" returned different output on different machines; now pinned
  to UTC like every other formatter.
- **`Sky.Core.Bytes.length` / `slice` were rune-based on a byte buffer.**
  `Bytes.length "世界"` returned 2 (runes) instead of 6 (bytes), and `slice` used
  rune indices — silently corrupting binary payloads. Now byte-accurate.
- **`Std.Auth.passwordStrength` panicked on a valid password.** The kernel returned
  `Ok ()` where the type promised `Result Error String`, crashing on the success
  path. Now returns the documented `"weak"` / `"fair"` / `"strong"` category. (The
  auth-BYPASS surface — tampered-signature / `alg:none` / expired / wrong-secret —
  was already correctly rejected; that's now covered by an adversarial suite too.)
- **`Sky.Core.Uuid.parse` never returned `Just`.** It returned a `Result` where the
  type is `Maybe String`, so every outcome read as `Nothing` (a valid UUID couldn't
  be parsed). Fixed to return `Just` / `Nothing`.

### Fixed — Sky.Live production incidents

- **Idle sessions disconnected after ~20-30 minutes ("reconnecting… refresh fixes
  it").** The CSRF cookie's lifetime was keyed to the session TTL, so with
  `SKY_LIVE_TTL` set (the documented production pattern) it expired during idle
  while the server session kept sliding on the SSE heartbeat — the next event POST
  then 403'd and the tab stranded until a manual refresh. The CSRF cookie now
  outlives an idle-sliding session (30-day floor). This is the root cause behind
  the resilience work in v0.19.4-7; the earlier passes fixed adjacent modes but
  missed this one. Now covered by a browser end-to-end test.
- **A misconfigured session store silently became in-memory.** An unrecognised
  `store` value (a typo, or a documented-but-unimplemented backend) fell through to
  the memory store — losing every session on restart, never shared across replicas.
  An explicitly-configured unknown store now fails loud in production (warns +
  memory in dev), matching the v0.19.4 fail-loud policy for known stores.

### Fixed — tooling + compiler

- **`sky db migrate` silently dropped `UNIQUE`, serial `AUTOINCREMENT`/`BIGSERIAL`,
  and `DEFAULT` constraints** that `sky db push` preserved. The committed-migration
  path (the recommended production flow) rendered weaker DDL than the direct-create
  path — so a `UNIQUE` column accepted duplicates on SQLite, and on Postgres a
  serial primary key rendered as a plain `BIGINT` with no sequence, breaking every
  insert. Both paths now render through one shared renderer, so they cannot diverge.
- **Bare `Math` constants (`Math.pi`, `Math.e`, `Math.inf`, `Math.nan`, …) failed
  `go build` when used directly.** Passing one straight to a `Float -> Float`
  function, or using it in a comparison, type-checked but didn't compile (the
  constant lowered to `any`). Now lowered to its typed value.

### Changed

- **Firestore removed from the documented Sky.Live session-store options.** It was
  listed (`CLAUDE.md`, `sky.toml`, docs) but never implemented, and is a poor fit
  for a session store (per-request latency + cost, and it doesn't provide the
  cross-instance broadcast broker Redis does). Use `memory` / `sqlite` / `postgres`
  / `redis`. (Firestore as an application database via the Go SDK / FFI is
  unaffected — that's a separate, working capability.) An explicit
  `store = "firestore"` now fails loud rather than silently degrading.
- `Time.timeString` and `Bytes.length`/`slice` change output for non-ASCII / large
  inputs (see Fixed above) — these correct clearly-documented behavior; code that
  depended on the buggy output should adopt the corrected semantics.

### Added — test coverage (no user-facing API change)

Behavioral hardening so the above class of bug is caught going forward: 12 new
adversarial stdlib conformance suites (Decimal, Money, Jwt/Auth, Encoding, Csv,
Compression, Time, Random, Math, Dict/Set, Regex, Uuid) driving the real API
through the compiled binary; CORS/BasicAuth + real-Postgres + cross-process-gob
integration tests; browser end-to-end tests for the Sky.Live idle-survival and
handler-desync-recovery paths; LSP diagnostics + `sky` verb (watch/doctor/doc/
profile/add) coverage; compiler codegen/lower/inference snapshot tests; a nightly
full example sweep; and `xtask welltyped`, a type-directed differential fuzzer that
diffs the compiler against the reference implementation on generated well-typed
programs. macOS CI now runs the behavioral conformance + golden gates too, so a
platform-dependent regression (like the int64 one) is caught on both platforms.

## v0.19.7 — Sky.Live: SSE drop-resync + cross-restart session persistence (2026-08-01)

The final two fixes in the Sky.Live resilience pass — the two hardest silent-
failure modes, each designed test-first and adversarially grilled before landing.
Pure-runtime + codegen; rebuild with this version to pick them up.

### Fixed — a dropped SSE frame no longer silently diverges the page

Under backpressure (a slow tab, or a burst of ticker/pub-sub frames), the server
could drop a frame from an over-full per-connection buffer. If the next patch's
targets happened to still exist in the now-stale DOM, it applied over the wrong
base with nothing detecting it — the page silently diverged from the server until
the next detectable miss. The server already knows about every such drop, so it
now flags the affected connection and ships an inline full-body resync on the
same stream (fresh sequence number, so it supersedes any stale buffered frame).
A healthy connection never triggers one; verified race-free.

### Fixed — a session with an `any`-typed field could vanish on restart

Sky.Live persists a session's Model with `gob`. A concrete type that only ever
lived in an `any`-typed Model field (nil at init, set later by a Msg) was
invisible to the boot-time registration, and gob's type registry is per-process —
so after a restart the new process couldn't decode it, and the session was
silently dropped and lost. The compiler now emits a whole-binary registration of
every record and ADT type at boot, so every process (including the one that
restarts and decodes) can round-trip any `any`-field value. Deterministic
(byte-stable) output — no effect on any program that wasn't hitting this.

## v0.19.6 — Sky.Live session-persistence fidelity + view-determinism check (2026-08-01)

Two more runtime fixes from the resilience pass (the parts of the deep follow-up
that were sound to ship; two larger items — an SSE drop-resync and compiler-
emitted gob registration — remain designed for a dedicated change). Pure-runtime.

### Fixed — a session could look persisted but silently wasn't (gob registration)

The type-registration used to persist a session's Model marked a type as
"registered" *before* the registration call that can fail (recovering the
panic). A failed registration was then remembered as done, so it was never
retried, every later save of that session failed, and the session silently
dropped to an in-memory-only fallback — lost on the next restart. Registration
now caches the success flag only when it actually succeeds. The per-session
"couldn't persist, using memory" fallback also increments a
`sky_live_session_encode_fail_total{store}` metric, so a "looks-persisted-but-
isn't" session in a durable deploy is now visible instead of a buried log line.

### Added — opt-in `view()` determinism check

`view(model)` must be a pure function of the model — handler IDs and the SSE diff
both depend on the same model rendering to the same tree. A `view` that reads
`Time.now` / `Random` / `Uuid.v4`, or iterates a raw Go map instead of
`Dict.toList`, drifts the tree between renders (stale clicks, dropped patches).
Set `SKY_LIVE_VIEW_DETERMINISM_CHECK=1` in dev to have the runtime render `view`
a second time and warn if the tree shape differs. Opt-in (never on in production,
off by default) because the second render doubles the side effects of an impure
view — move nondeterminism into `update`/`Cmd` and keep `view` pure.

## v0.19.5 — Sky.Live resilience, part 2: CSRF/route/sub-app/panic hardening (2026-08-01)

Five more runtime fixes for hidden Sky.Live production-failure modes (the second
batch after v0.19.4). All pure-runtime — rebuild with this version to pick them up.

### Fixed — long-lived tabs no longer start 403-ing every click (CSRF cookie)

The CSRF cookie was a session cookie (no expiry). Browsers that clear session
cookies on tab-discard / sleep-wake (Safari/ITP, Chrome tab discard) dropped it
while a Sky.Live SPA stayed open; the next POST regenerated a new cookie but the
page still sent the old token → **403 on every click until a manual reload**. The
cookie is now persistent and re-issued on each request (sliding), keyed to the
session TTL, so it survives those evictions.

### Fixed — a typed route parameter no longer panics the page

A route whose `Page` constructor takes a non-`String` parameter (e.g.
`AppDetailPage Int`) panicked at request time (`reflect: Call using string as
type int`) — compile-clean, then aborting every visit to that URL. Route
parameters are now coerced to the constructor's parameter type (int/float/bool),
and an unconvertible value (`/product/abc` for `ProductPage Int`) degrades to a
warning instead of crashing the request.

### Fixed — a crashing handler is now observable instead of a silent dead button

A panic in a session's `update`/`view` was recovered but logged only to stderr —
so a deterministic panic for a given `Msg` turned that control into a permanent
silent no-op with nothing to grep. It now emits a structured Error log (visible
in `Std.Log` + the console + metrics) with a correlation id and sets a
user-visible notification.

### Fixed — the dev console no longer opens a second connection to your database

The inline `/_sky/console` mounts as a sub-app that ran its own store selection
and inherited the host's `SKY_LIVE_STORE`, opening a **second** pool against your
DB (SQLite writer contention; a redundant Postgres pool) — and, with v0.19.4's
fail-loud store policy, a console store-connect failure could take down the host.
Sub-app sessions are ephemeral, so a sub-app with no explicit store now uses an
in-process memory store.

### Added — multi-replica pub/sub heads-up

In production, if the pub/sub broker is in-process (any non-Redis store with no
`SKY_LIVE_BROKER_URL`), the runtime now logs a one-time note that cross-replica
broadcasts (`Cmd.publish`, cross-instance multi-tab fan-out) won't reach other
replicas — so a multi-replica deploy doesn't silently drop them. Single-instance
deploys can ignore it.

## v0.19.4 — Sky.Live production resilience: self-healing desync + fail-loud stores (2026-08-01)

A set of runtime fixes for a class of Sky.Live bugs that passed `sky check` +
`go build` + tests, looked healthy in production, then stranded or silently
degraded real users in ways that were very hard to debug. All pure-runtime — your
app picks them up by rebuilding with this version. No app-code or schema change.

### Fixed — a live client now always recovers from a view desync (no more "refresh to fix it")

After a deploy changed your `view` (or an SSE connection dropped and the DOM went
stale), a click could hit a handler ID the server's current render no longer had.
The server returned a bare `404 "handler not found"` the client couldn't recover
from — it showed a "reconnecting/disconnected" banner and only a **manual page
refresh** brought it back. This was the most common cause of the "idle for a while,
then it's disconnected, refresh fixes it" reports.

Now the server re-renders the current view and returns it with a typed
`X-Sky-Status: desync` signal; the client applies it, refreshing the DOM and its
handler IDs so the next click works — **self-heals in one round-trip, no manual
refresh**. Session-loss is a separate `X-Sky-Status: session-lost` signal that
reloads deterministically (no more sniffing the response body).

### Fixed — an explicitly-configured session store now fails loud instead of silently becoming in-memory

`[live] store = "postgres"` (or `sqlite`/`redis`) that couldn't connect at boot
used to silently fall back to an **in-memory** store — sessions then vanished on
every restart ("sessions randomly die"), while every health signal stayed green.
Now the runtime retries with backoff (to ride out the database-not-ready boot
race), then, if still unreachable, **fails loud in production** (refuses to start
so your orchestrator restarts it and you see the cause). Dev keeps a loud-warning
memory fallback so a DB-less `sky run` still works. Set `SKY_LIVE_STORE=memory`
to opt in to in-memory sessions deliberately.

### Fixed — `/_sky/readyz` no longer lies

The readiness endpoint returned `200` even when the session store / DB was
unreachable, so orchestrators kept routing to a broken replica. It now pings the
session store and the app DB, returning `503` when either is down.

### Fixed — a transient database blip at boot no longer bricks the app until a restart

`db = Task.run (Db.connect ())` is evaluated once and cached. A first-connect
failure (a boot race, a momentary blip) used to freeze that handle to an error
for the whole process lifetime — every query failed until a manual restart. The
connection is now a self-healing pool: a boot-time failure logs a warning and the
next query reconnects transparently once the database is available.

### Fixed — session-lifecycle edges (idle logouts / stale-connection 404s)

- The `sky_sid` cookie now **slides**: it's re-issued with a fresh lifetime on
  each page load, tracking the server-side TTL, so an actively-used session past
  the original cookie window is no longer silently logged out mid-use.
- An open SSE connection now **keeps its session alive** (and tears the
  connection down when the session is evicted) — a connected-but-idle tab is no
  longer evicted under a live connection.
- Reads slide the TTL on Postgres/SQLite/Redis stores too (previously only
  writes did), matching the in-memory store.

## v0.19.3 — onNavigate crash fix, cross-module `case` fix, conformance suite, `sky db reset`/`drop` (2026-08-01)

### Added — `sky db reset` + `sky db drop`

Two destructive dev-DB verbs, both accepting an optional `[table]` (default: all of
the project's declared `db : Store.Project` tables) and a `--yes`/`-y` to skip the
confirmation prompt:

- **`sky db reset [table]`** — empties data (keeps the schema + `_sky_migrations`
  ledger, resets autoincrement). Postgres `TRUNCATE … RESTART IDENTITY CASCADE`;
  SQLite `DELETE` + `sqlite_sequence` reset (FK-safe).
- **`sky db drop [table]`** — drops the declared tables **plus `_sky_migrations`**
  (a fresh "never ran migrate/push" state); a single `drop <table>` leaves the
  ledger. Postgres `DROP … CASCADE`; SQLite `DROP` (FK-safe).

Both prompt for confirmation on a TTY, refuse on a non-TTY (and in production)
without `--yes`, and scope to the app's **declared** tables — for a total wipe
(sessions/analytics/unrelated tables) use the database's own `DROP SCHEMA`. New
stdlib surface: `Store.resetProject`/`dropProject`/`resetTable`/`dropTable`.

### Fixed — `sky.toml` `[live]`/`[auth]` values with inline comments

A `[live]`/`[auth]`/`[log]`/`[database]` value carrying a trailing `# comment`
(e.g. `store = "postgres"   # sessions in the shared Postgres`) was baked into the
emitted `init()` as `SetSkyDefault("LIVE_STORE", "postgres\"   # …")` — the value
kept the closing quote **and** the comment, so it never matched `case "postgres"`
in the runtime and the setting silently fell back (e.g. sessions to the in-memory
store) on a **raw-binary deploy** (running the compiled `sky-out/app` directly,
not via `sky run`). The scalar parser now drops the inline comment and strips the
surrounding quotes (a `#` *inside* a quoted value is preserved), and section
headers tolerate a trailing comment. (`read_sky_toml_config` /
`parse_toml_scalar` in `crates/project/src/build.rs`; regression
`scalar_values_strip_inline_comments_and_quotes`.)

### Fixed — `Std.Live.withOnNavigate` crashed every page at runtime

`withOnNavigate` was typed `(String -> msg)`, but the runtime hands the callback
the **`Page` value** (it dispatches `model.Page` after each route change). A user
callback therefore lowered to `func(string)`, and the runtime's `reflect.Call`
passed it a `Page` — panicking with `reflect: Call using <Page>_V as type
string` on **every** page load (`onNavigate` fires on the initial mount too, so
every GET 500'd). `sky check` and `go build` both passed; the failure was
reflect-dynamic and only surfaced at runtime. The signature is now
`(page -> msg)` — a `\_ -> Msg` callback stays fully polymorphic, and
`\page -> case page of …` pins to your `Page` union. Regression:
`ty` test `withonnavigate_page_callback`.

If you wrote `withOnNavigate (\path -> …)` expecting a URL string, the value is
the destination `Page`, not the path — read the URL from the model instead.

### Added — console "Sign out" (embedded mode only)

The embedded Sky Console (mounted inside a user app) now shows a **Sign out**
link that clears the `__Host-sky_console` login cookie via a new
`/_sky/console/_logout` route. It appears **only** in embedded mode — a
standalone `sky console-serve` hub / aggregator has no login cookie, so it
renders no sign-out (driven by `SKY_CONSOLE_LOGOUT_URL`, which the embedded
mount injects and the hub does not).

### Fixed — `Std.Db.Store` multi-column `ORDER BY` was reversed

`orderAsc`/`orderDesc` prepend each term, so a chained
`q |> orderAsc "sort_pos" |> orderAsc "id"` rendered `ORDER BY id, sort_pos` —
the **last** call became the **primary** sort key, silently corrupting any
multi-column sort. It surfaced as a broken image-reorder gallery: the rows
displayed in `id` order (random UUIDs) instead of `sort_pos` order, so the
up/down arrows became no-ops. `orderTail` now reverses the accumulated terms so
the **first** call is the primary key. Single-column ordering is unchanged.

### Fixed — `Std.Ui.button` implicitly submitted enclosing forms

A `<button>` with no `type` defaults to `type="submit"`, so a `Ui.button` inside
a `Ui.form` submitted the form on click (firing the form's `onSubmit`, or
double-firing alongside the button's own `onPress`) — e.g. a "Cancel" action
button would SAVE the form. `Ui.button` now defaults to `type="button"`; a real
submit control overrides with `Ui.htmlAttribute "type" "submit"`.

### Fixed — `Std.Log.*With` dropped all structured fields

`Log.warnWith`/`infoWith`/`errorWith`/`with`/`debugWith` take a k-v list, but the
runtime only handled `[]any`. A homogeneous Sky list (all strings — the common
case) lowers to Go `[]string`, so every structured field was silently dropped
(logs showed just the message, no fields — in both plain and JSON output). The
attrs are now reflected into the field bag regardless of slice type.

### Added — compiler warning for memoised effect-reads (stale-CAF footgun)

A zero-arg top-level binding is a memoised CAF (evaluated once, cached for the
process). If it forces a **fresh-value** effect (`Time.now`/`Uuid.v4`/`Random.*`)
or a **mutable-store read** — even laundered through a helper (`listActive =
withConnList (\c -> Store.query …)`) — the value freezes and never reflects later
writes/clock ticks. The compiler now warns and suggests the `name () = …`
function form, while suppressing the blessed memoised-handle contract
(`db = Task.run (Db.connect())`).

### Fixed — `Codec.fromJson` on an ADT panicked; `Codec.auto` decoder was lenient

Two reflective-codec bugs the new conformance suite surfaced:
- **`Codec.fromJson` on a `Codec.enum`/`taggedUnion` PANICKED** (process abort,
  `CoerceFailure`) on a decode failure instead of returning `Err` — a runtime
  crash from well-typed code. `JsonDec_fail` returned a bare string rather than a
  proper `Error` ADT, which the `ResultCoerce[Error, a]` wrap on `fromJson`'s
  result couldn't narrow; now returns `ErrDecode`, plus a defensive guard in
  `coerceInner` so no decode path can crash the runtime.
- **`Codec.auto`/`autoCamel`/`autoWith` decoded permissively** — a missing
  required field or a wrong-typed field silently became the zero-value default
  (`Ok`, silent data corruption). Now STRICT: errors on an absent required
  (non-`Maybe`) field, a type mismatch, a fractional number where an `Int` is
  expected, and an unknown enum value — matching the explicit
  `object`/`field`/`buildObject` decoder. A `Maybe` field absent/null still
  decodes to `Nothing`.

### Fixed — `Sky.Core.List` ops were O(n²) in time (now O(n))

Every list-BUILDING op (`map`/`filter`/`reverse`/`append`/`concat`/`range`/`zip`/
`indexedMap`/`take`/`drop`) was a pure-Sky CPS loop that cons'd per element, and
immutable prepend on the `[]any` list is O(n) — so each op was **O(n²) in time**
(200k elements ≈ 7.5 min). The v0.17 CPS rewrites fixed constant *stack* but not
*time*. These ops are now O(n) runtime kernels (Go `append`-loops, same `[]any`
representation, constant stack) — a 1,000,000-element fold now runs in a fraction
of a second. `isEmpty`/`length` are kernel aliases too.

### Fixed — `String.toInt` now trims surrounding whitespace

`String.toInt "  42  "` returned `Nothing` while `String.toFloat` and the typed
`String_toIntT` both trim — trimming silently depended on the codegen path.
`String.toInt` now trims, consistently.

### Fixed — cross-module same-named ADT crashed `case` at runtime

Two modules that each declared a same-named ADT with the same variant names
(`type Prim = Leaf String | Node Int` in both) miscompiled every `case` on one
module's value: the pattern lowerer resolved the bare constructor name through a
last-writer-wins map, so `case alphaValue of Leaf s -> …` emitted its variant
type-assertions against the *other* module's variant struct. The value never
matched, so the exhaustiveness-checked `case` fell through to a runtime
`panic` (and, through the reflective `Codec.taggedUnion` decode path, an
`interface conversion` panic). Constructor *construction* already resolved the
correct module; only the pattern side didn't. Now every `case` arm asserts
against its own module's variant struct. Byte-identical output for any program
that wasn't hitting the collision.

### Added — stdlib behavioral conformance suite (`tests/conformance/`)

A `sky test` suite layer (`scripts/conformance.sh`, wired into CI + the release
gate) that asserts documented stdlib semantics with ADVERSARIAL inputs — the
behavioral layer the corpus gates + differential oracle don't cover (they prove
"builds" + "matches oracle", not "behaves correctly at runtime"). It already
caught several compiles-clean-behaves-wrong bugs (Store multi-column order,
memoised-CAF stale reads, `Log` dropped attrs, `fromJson`-ADT panic, list
stack-safety, cross-module same-named ADT `case`) — each is now a permanent
assertion.

## v0.19.2 — Analytics on Store, Store partial-column update, sign-out un-attribution (2026-07-31)

### ⚠ Breaking

- **`Analytics.recentEvents` now returns `List AnalyticsEvent`, not `List String`.**
  The built-in analytics aggregates moved onto `Std.Db.Store` (see below), so
  `recentEvents` hands back typed rows instead of JSON-object strings. If you
  render it, read fields off the record instead of treating each item as a string:

  ```elm
  -- before (each item was a JSON string):
  List.map (\s -> Ui.text s) (Analytics.recentEvents 20)

  -- after (typed AnalyticsEvent rows — read .event / .ts / .userId):
  List.map (\e -> Ui.text (e.event ++ " · " ++ String.fromInt e.ts)) rows
  ```

  `.props` / `.context` remain JSON text on the record. No other analytics API
  changed shape.

### Added — query analytics on `Std.Db.Store`

`Std.Analytics` events are now queryable, aggregatable and patchable with the
same typed `Std.Db.Store` API as any other table — so building custom insights
(and our own internal tooling) gets the "if it compiles it works" guarantee
instead of bespoke query kernels.

- **`Analytics.eventsStore : Store AnalyticsEvent`** — a Store over the
  `analytics_events` table. `AnalyticsEvent` is the stdlib envelope (typed
  columns: `id` / `ts` / `event` / `userId` / `anonymousId`) plus the open
  metadata bag (`props` JSON — any keys your `event`/`trackEvent` emit — and
  device `context` JSON).
- **`Analytics.openStore : () -> Task Error Db`** — a connection to the analytics
  store (the console DB or the `[analytics] dbPath` override), for use with
  `eventsStore`. Query the envelope columns directly; reach for
  `Store.selectRaw` + `json_extract`/`->>` for the JSON props — same on SQLite and
  Postgres. The consent-gated WRITE (`track`) stays in the runtime; this is the
  read / query / update / aggregate side.
- The built-in aggregates **`totalEvents` / `uniqueUsers` / `eventCounts` /
  `recentEvents` are now plain `Std.Db.Store` queries over `eventsStore`** (Sky,
  not Go kernels) — so a schema change is caught at compile time and they're a
  worked example of the Store API. **Breaking:** `recentEvents` now returns
  **`List AnalyticsEvent`** (typed rows — read `.event`/`.ts`/`.userId`) instead
  of `List String` (JSON-object strings); `.props`/`.context` stay JSON text.
- **Console recent-event stream shows the page path.** A `page_view` row in the
  Sky Console's Analytics tab now renders the `props.path` next to the event name
  (`page_view  /shop/necklaces`) instead of a bare, un-actionable `page_view`.
  The path is lifted from the props JSON in Go (dialect-agnostic — same on SQLite
  and Postgres); any event tagged with a `path` prop shows it. (`analyticsRecentEvents`
  in `runtime-go/rt/console_analytics.go`; regression `TestAnalyticsRecentEventsPath`.)

### Added — `Std.Db.Store` partial-column update

Closes the one basic single-table op Store couldn't do: a **partial-column
`UPDATE`** (`SET` a subset of columns and leave the rest untouched). `update` /
`updateWhere` are codec-driven and rewrite the WHOLE record — so patching one
column meant either dropping to raw SQL or a racy read-modify-write, and you
couldn't even name a column absent from the codec's read shape.

- **`Store.setFields conn store pkValue [ ( "col", SqlValue ) … ]`** — PATCH by
  primary key. `Store.updateFields conn store cond [ … ]` — PATCH by `Cond`.
  Only the named columns are written; column names accept the record field or
  the snake column; values bind as `SqlValue` params (injection-safe).
- **`Store.adjust conn store cond [ ( "col", delta ) … ]`** — atomic relative
  change (`SET col = col + delta`), the one write whose value depends on the
  column's CURRENT value (counters / stock / balances) without reading first.
- See `examples/55-store-partial-update`.

### Fixed

- **`Std.Analytics` — signing out now un-attributes the session.** With
  `Live.withAnalyticsIdentify`, the identify resolver is the session's identity
  authority: `Just id` identifies, but `Nothing` was a no-op that left the
  *previous* user id stamped on the session — so after sign-out
  (`model.session` → `Nothing` → resolver returns `Nothing`) every subsequent
  auto page-view (and the persisted session blob) kept attributing events to the
  signed-out user. The resolver is now symmetric: `Nothing` / `Just ""`
  **clears** the user id, reverting the session to anonymous, and the cleared
  state persists on the next render. Signed-in and explicit-`identify`-only apps
  are unaffected. (`runtime-go/rt/analytics_kernel.go`
  `analyticsApplyIdentity`; regression
  `TestAnalyticsApplyIdentityClearsOnSignOut`.)

- **`sky fmt` — multi-line record field values now break onto their own line,
  aligned.** A record field whose value spanned multiple lines (a list, nested
  record, or `case`) was left inline after `field = `, with its continuation
  `,`/`]` indented to a fixed depth that aligned with nothing — e.g.
  `routes = [ route "/" Home` followed by `,` items two columns in. The
  formatter now breaks a multi-line (or over-wide) value onto the next line,
  indented one step, so `[`/`,`/`]` (and `{`/`,`/`}`) line up:
  ```elm
  , routes =
      [ route "/" Home
      , route "/about" AboutPage
      ]
  ```
  Single-line values that fit stay inline. Idempotent + comment-preserving
  across the corpus (fmt gate); reformatted the stdlib + examples to match.

## v0.19.1 — record field-set collision codegen fix (2026-07-30)

### Fixed

- **Codegen — record field-set collision (`sky check` passed, `go build`
  failed).** Two record aliases that share a field-**name** set but differ in
  field **types** — e.g. a user's `EnvForm {key, value : String}` and the new
  `Std.Analytics.EventProp {key, value : PropValue}`, which `Std.Live` pulls in
  transitively — collided in the structural-record resolver. It keyed records by
  field name only, so the first-registered alias arbitrarily won and the other's
  function parameters were emitted with the WRONG Go struct (`form.value` typed as
  `PropValue` instead of `string`), producing a `go build` failure that
  `sky check` never caught. The resolver now keeps every candidate per
  field-name set and selects the one whose field **types** match; parametric
  aliases (`Cfg msg`) are unaffected (their type-var slots stay wildcards, with
  the concrete arg recovered as before). This surfaced in v0.19.0 because
  `Std.Analytics.EventProp` was new — any Sky.Live app with a `{key, value}`-ish
  record could hit it. Regression: `examples/54-record-fieldset-collision`.
- Docs carried over from the v0.19.0 line: the README quick-start sample + a sharp
  v0.18→v0.19 `Live.app` breaking-change callout, and the raw-`api`-handler change
  (`Dict String any -> Response` → `Request -> Task Error Response`, now in
  `routes`) documented in the migration guide.

## v0.19.0 — codec-driven persistence, file-based DB migrations + Std.Analytics (2026-07-30)

### Breaking — TEA app config is now a typed builder

`Live.app` / `Tui.app` / `Tui.program` / `Cli.program` no longer take a row-open
**record literal**. The six required fields go inside `config { … }` (which
produces an opaque, hover-able `AppConfig`), and optional fields
(`head` / `guard` / `consoleAuth` / `analytics` / `status` / …) attach with
`withX` builders in a pipe. `Webview.app` keeps its closed record (no optional
fields).

- **Why:** the row-open record was untyped — it hovered as `?` and drifted from
  the docs. The builder makes the config a real checkable type and unifies the
  kernel-module docs onto one source (`sky doc`, LSP hover, and the type-checker
  now all read the module's `.sky` file). New optional attributes like
  `withAnalyticsIdentify` are only reachable through it.
- **Migration (mechanical):**
  ```elm
  -- before
  main = Live.app { init = init, update = update, view = view
                  , subscriptions = subscriptions, routes = [...], notFound = Home
                  , head = headFor, analytics = { pageViews = True } }
  -- after
  main = Live.app
      (Live.config { init = init, update = update, view = view
                   , subscriptions = subscriptions, routes = [...], notFound = Home }
          |> Live.withHead headFor
          |> Live.withAnalytics { pageViews = True })
  ```
  Full field→builder table for every app shape:
  [`docs/history/v0.19/migration-builder-cfg.md`](docs/history/v0.19/migration-builder-cfg.md).
- **Raw `api` endpoints changed shape too.** The old separate `api` cfg field is
  gone; `api "METHOD /path" handler` now returns a `Route` and lives in the
  `routes` list next to `route`. The handler signature is
  **`Request -> Task Error Response`** — `Request` is a typed record
  (`.method` / `.path` / `.headers` / `.params` / `.query` / `.cookies` / …), and
  the return is `Task Error Response` (wrap a plain `Response` in `Task.succeed`).
  Pre-v0.19 `Dict String any -> Response` handlers must migrate to the record +
  Task shape.

### Added — file-based database migrations (`sky db`)

Define your schema with `Std.Db.Store` + `Std.Codec` and expose
`db : Store.Project`; Sky generates and applies committed migration files —
**no live database needed to diff**. One committed file is dialect-correct on
SQLite *and* PostgreSQL (verified end-to-end on both).

- `sky db init` — scaffold `db/migrations/` + `db/schema.json`.
- `sky db migrate --gen [name]` — diff the type-derived schema against the
  committed snapshot and write a migration file. New required columns get a safe
  `NOT NULL DEFAULT <zero>` backfill; `Maybe` fields become nullable;
  dropped/retyped columns are **quarantined** (never silently applied). On a TTY,
  gen asks whether a dropped column was renamed (rewritten to one `renameColumn`,
  data preserved), dropped for good, or skipped, and lets you set a custom
  backfill default.
- `sky db status` — ✓ applied / ○ pending per committed file vs the live
  `_sky_migrations` ledger; **exits non-zero while anything is pending** (a
  ready-made deploy gate).
- `sky db migrate` — apply the committed files through the checksummed ledger, at
  most once each, dialect-correct for the connection.
- `sky db seed` — run your entry module's `seed : Db -> Task Error ()`.
- `sky db push` — the no-migration-files dev loop: sync the live DB to your types
  (create missing tables, add new columns). `sky run` gains `--db-push` /
  `--db-migrate` / `--db-seed` flags to run those steps before serving.
- **Self-migrating binaries.** `sky build` embeds `db/migrations/` into the app,
  so a deployed `SKY_DB_OP=migrate ./app` applies them with no source tree and no
  `sky` toolchain on the host. Run it once as a deploy step; replicas booting
  without `SKY_DB_OP` never migrate (safe to scale out).

Walkthrough: [`docs/tooling/cli.md`](docs/tooling/cli.md#database).

### Added — codec-driven persistence (`Std.Codec` + `Std.Db.Store`)

Write **one `Codec` per type**, reused for JSON *and* dialect-safe DB
(schema + read + write) — no hand-written row mappers, no `SqlValue` lists.
The recommended default for record-shaped tables. See
[`docs/skydb/overview.md`](docs/skydb/overview.md).

- **`Std.Codec`** — `Codec.auto blank` reflection-derives a codec from a
  zero-value witness (scalars → columns, `Maybe` → nullable, list/nested/ADT →
  JSON blob, nullary enum → readable name). Columns/JSON keys are **snake_case
  by default** (`priceMinor` → `price_minor`); `Codec.autoCamel` keeps camelCase;
  **`Codec.autoWith [ ("col", codec) ] blank`** overrides specific fields while
  auto-deriving the rest (a `Bool` stored 0/1, a custom enum format) with no
  full hand-written codec. `toJson` / `fromJson` / `fromJsonSafe`.
- **`Std.Db.Store`** — codec-driven CRUD. Schema builders pipe onto the store
  (each takes the record field *or* snake column; a typo fails fast): `serial`
  (auto-increment PK), `unique`, `defaultNow` / `defaultText` / `defaultInt`,
  **`touchOnUpdate`** (a timestamp DB-stamped on insert *and* auto-bumped to
  `now()` on every update — no raw SQL), **`defaultWith`** (app-side computed
  default, e.g. a UUID PK), **`defaultBool`** (`TRUE`/`FALSE` on Postgres,
  `1`/`0` on SQLite), `generated`.
- **`Std.Db.Schema.toProject`** — bridge explicit `Schema.Table` definitions into
  a `Store.Project` so a `Schema.Table`-based app reaches the migration tooling
  (`sky db push` / `sky db migrate --gen`) with one line —
  `db = Schema.toProject allTables` — no rewrite into codec stores. Table
  name / PK / `UNIQUE` / `NOT NULL` / `DEFAULT` / autoincrement carry through;
  secondary indexes stay on `createSchema` (which renders `withIndex`).
- Writes: `insert`, **`insertMany`** (one multi-row INSERT for bulk/time-series),
  `update` (by PK), `updateWhere` (by `Cond`), **`upsert`** (`INSERT … ON
  CONFLICT DO UPDATE`), `delete`, `deleteWhere`.
- Reads: `all` / `findBy` + a composable, injection-safe query builder
  (`where_` / `and_` / `or_` / `not_` / `eq`…`inList` / `orderAsc` / `limit` /
  `toList` / `toMaybe` / `count`), `sqlOf` (filter by a typed value via its
  codec), and **`selectRaw codec sql params`** — run any SQL (JOIN / `GROUP BY` /
  aggregate) and decode each row into a typed projection record (the sqlx split;
  deliberately not an ORM).

### Added — `Std.Analytics` product analytics

Typed product analytics for Sky apps — open payload builder with typed prop
values (`Money` lossless, `Pii` a distinct redactable type), pluggable sinks
(stderr / JSONL / custom POST), a SQLite store, and a Sky Console **Analytics**
tab. See [`examples/52-blog-analytics`](examples/52-blog-analytics).

- Consent defaults to **`Granted`** — enabling analytics captures fully and
  `identify` attaches the user, which is what most apps want. Privacy-conscious
  apps show a consent banner and downgrade with `setConsent Anonymous` / `Denied`.
  Consent + identity are session-scoped. Only an **explicit** `setConsent` is
  persisted as a choice — a session that merely rode the framework default
  follows the *current* default on restore, so the `Granted` default reaches
  sessions already stored in a DB-backed store (they don't stay stuck on a
  previous default), while an app's explicit `Anonymous`/`Denied` is respected
  verbatim across restart / replica reshuffle.
- **Sky.Live auto page-views** — `Live.withAnalytics { pageViews = True }`; add
  **`Live.withAnalyticsIdentify (\model -> Maybe String)`** to attribute an
  already-authenticated session from the first render.

### Fixed

- **Codegen (subset-record).** A function that read only some fields of a record
  parameter *and* returned the whole record via `Ok`/`Just` narrowed the
  constructor's type-arg to an anonymous subset struct, failing `go build`. `Ok`/
  `Just` now take the payload type from the argument's own type.

### Added — `sky upgrade` prints release notes

After a successful upgrade, Sky prints the notes for every version between the
old and new binary, flagging any release that carries a breaking-change /
migration section. `sky upgrade --notes` previews the notes without upgrading.

## v0.17.0 — typed-emit soundness floor (2026-06-28)

Release plan: [`docs/v0.17/release-plan.md`](docs/history/v0.17/release-plan.md).
Judge re-verdict: REFRAMED 100% ACHIEVED + VERIFIED.

### Compiler

- **Typed-emit wrap-target gate.** `resolveWrapParams` +
  `resolveWrapParamsCtx` now gate HM-override on enclosing-scope T-var
  presence. Closes the wrong-typed wrap class (8 go-build errors on
  `examples/00-standard-libs` → 0; 131/131 runtime). Symbol-level
  diagnosis at `docs/v0.17/session-2026-06-28-diagnosis.md`.

- **rt.Coerce residual surface — documented sound.** All Coerce-family
  sites on the canonical `examples/26-ui-showcase` benchmark enumerated
  across 8 safety classes with explicit soundness proofs at
  `docs/v0.17/rt-coerce-residual-surface.md`. Zero "unknown / unsafe"
  remainders. Closes the rock-solid soundness claim under the reframed
  v0.17.0 goal.

- **`scopeStateRef` IORef contract + audit spec.** Per CLAUDE.md §0.3
  criterion #3 locked wording. Compile.hs:496-595 documents the
  bracket-scoped (Class A) + monotonic-accumulating (Class B) write
  semantics; `Sky.Build.ScopeStateRefAuditSpec` machine-verifies the
  writer counts (25 + 17) + the layering invariant. Pattern mirrors
  `Sky.Build.AnonRecordWriterAuditSpec`.

- **Per-panic-class emission-time regression locks.**
  `Sky.Build.PanicClassGateSpec` adds the emission leg of the
  three-leg soundness stool (runtime classification at
  `runtime-go/rt/panic_recover_test.go` + example sweep / verify-cli /
  WellTypedFuzzer real-world leg + this emission-time leg). 11 tests
  covering C1-C7 panic classes.

### Limitations closed in v0.17

See [`docs/KNOWN_LIMITATIONS.md`](docs/KNOWN_LIMITATIONS.md) for the
full current-state catalog. Items closed since v0.16.x:

- Negative literal arguments (`f -1` parses as `f (-1)`)
- Multi-line function signatures (both `: T` and `-> T` continuation)
- Zero-arg call shape arity gate (`[E2007]` StrictHmArityGate)
- `Css.*` keyword constants are bare values (`Css.zero`)
- `Dict.toList` typed-key inference works inline AND let-bound
- `sky check` validates Go interface satisfaction empirically
- All list ops on constant Go stack (CPS / accumulator rewrites)
- 3-tuple literals at top-level
- Sky.Live `init` receives full `Request`
- URL-driven route matches fire `Navigate` Msg

### Docs

- **Cleanup pass.** 22 v0.17 design notes + 2 v0.16.13 handoffs moved
  to `docs/archive/`. 39 MB of build artifacts under
  `docs/v0.16.x-console/parametric-cfg-repro/sky-out/` deleted.
- **`docs/session-protocol.md` folded into `CLAUDE.md` §0.4** as a
  durable Session Methodology section (phase pattern, agent +
  grilling, three-leg soundness stool, N-strikes circuit-breaker,
  reframed-vs-literal goal handling, push discipline, context
  discipline).
- **`docs/KNOWN_LIMITATIONS.md` refreshed** to v0.17.0 state.

## v0.15.3 — typed let-binding RHS + sibling-helper call sites (2026-05-25)

### Codegen

- **Closed `interface conversion: Cfg_R[Msg] vs Cfg_R[any]` panic
  in the REVERSE direction from v0.15.2.** Surface: a library
  module (sky-editor's `Editor.view`) defines `view : Cfg msg ->
  Element msg` whose body forwards `cfg` to sibling polymorphic
  helpers (`editorBody cfg`, `toolbar cfg onCheck`, `diagnostics
  cfg onDismissCheck`). v0.15.2 closed the *literal*-into-typed-
  slot direction (`Cfg_R[any]{...}` → `Cfg_R[Msg]`); v0.15.3
  closes the *typed-source*-into-erased-slot direction
  (`Cfg_R[Msg]` arg → `Cfg_R[any]` callee param at the sibling
  call site, plus `Cfg_R[T1]` arg → `Cfg_R[any]` sibling call
  inside the generic body itself).
  - **Symptom in production:** clicking the Source tab in the
    a private deploy platform file editor panicked at every render with
    `Cfg_R[State_Msg] vs Cfg_R[any]`.
  - **Fix mechanism (4 surgical changes, all in `Sky.Build.Compile`):**
    1. `letBindingType` — types the RHS of a zero-param let-
       binding from the source region or HM solver, gated on
       `canRouteTyped` (only record literals, lambdas, and
       control flow get typed routing — Can.Call/Access pass
       through untyped so FFI return wrappers like `rt.AsListT`
       don't strip Result-Ok wrappers).
    2. `Can.Access` typed-field-access path — now also fires
       when `inferExprType` returns an ambig TVar but
       `lookupLambdaType` carries the concrete `TAlias`
       (function param via `withScopedLambdaTypes` from the
       dep-emission registration). Includes a secondary check
       via `lookupLambdaGoStr` to catch the lazy-rendering race
       where the Go-string registry is active but the Sky-type
       registry isn't yet populated.
    3. `coerceArg` — short-circuits `any(arg).(Foo_R[any])`
       nominal cast when source's static Go type is the SAME
       parametric record alias base. Lets Go's call-site type
       inference pin the callee's T from the source's
       instantiation, which is the only correct behaviour
       across Go's nominal generic typing.
    4. Param registration in dep-emission (`goStringBindings` +
       `inferredArgTys`) now includes parametric record alias
       params, not just func-typed ones — so the call-arg short-
       circuit has the info to fire.
  - **Regression test:** `test-files/v0.15-stress/src/Widget/
    Form.sky` is a synthetic library mirroring sky-editor's
    `Editor.sky` shape (top-level polymorphic `view cfg`,
    sibling helpers, mixed `_ -> msg` + bare `msg` fields,
    Std.Ui body, let-extracted polymorphic fields). The L1-L7
    assertion in `examples/00-standard-libs`-style `Main.sky`
    fails on v0.15.2, passes on v0.15.3.

### `defToStmts` zero-param let-binding

- `Can.Def name [] body` now consults the same `letBindingType`
  helper before lowering, so `main`'s top-level let-bindings of
  record literals emit as `Setup_R[Msg]{...}` instead of the
  type-erased `Setup_R[any]{...}` shape that propagated the
  panic at downstream call sites.

### Known gap (documented in regression test)

- Passing a let-bound func-typed field-access (`let submit =
  cfg.wfSubmit in submitProbe cfg submit`) to a SAME-MODULE
  generic helper still emits `rt.Coerce[func(P) any](submit)`,
  which fails Go's call-site inference against the callee's
  `func(P) T1` slot. Workaround in user code: pass the field
  directly (`submitProbe cfg cfg.wfSubmit`). Sky-editor's
  actual code does NOT hit this — it passes such fields to
  Std.Ui kernels (`Ui.onSubmit cfg.onSubmit`) where the kernel's
  reflect-adapter handles the conversion. The synthetic
  `submitProbe` case is commented out in the regression test
  with a forward-looking note for the next iteration.

### Verification gates (all green pre-merge)

- Cabal test: 306 examples, 0 failures, 1 pending (matches v0.15.2).
- 27/27 examples build clean from wiped slate.
- `examples/00-standard-libs` stdlib smoke test: 120/120 assertions pass.
- `sky check` clean on `examples/{12-skyvote, 13-skyshop,
  19-skyforum, 26-ui-showcase, 00-standard-libs}` + synthetic
  stress test + a private control plane.
- `scripts/verify-cli.sh`: 13 pass / 0 fail / 1 skip.
- `scripts/verify-all-web.sh`: 10 pass / 0 fail + console-e2e green.
- `scripts/lsp-test-nvim.sh`: 17/17 LSP requests pass (hover,
  completion, goto-def across kernel calls, field access, let-
  bindings, lambda params, case patterns).
- a private control plane: generated Go for `Editor_view` /
  `Editor_view__Msg_...` no longer emits the panic-causing
  `any(cfg).(Editor_Cfg_R[any])` cast at sibling helper calls.


## v0.15.2 — Cfg_R[any] panic fix + version propagation (2026-05-24)

### Codegen

- **Closed `interface conversion: Cfg_R[any] vs Cfg_R[Msg]` runtime
  panic** at every place a `Can.Record` literal sits in a typed
  call-arg slot whose Go target is a parametric record alias
  instantiation. Surfaced by a private deploy platform's Editor (`Editor.view
  editorCfg` at AppDetail.sky:Source tab) on every mount — Go
  generic types are nominal, so `any(Cfg_R[any]{...}).(Cfg_R[Msg])`
  fails at runtime even though Go's type checker accepts it.
  - **Fix:** call-arg lowering at every site (`zipWithDefault
    coerceArg exprToGo`, `coerceCallArgsAt`'s `coerceOne`,
    `kernelCoerceArg`, bare ctor-call zip) now routes
    `Can.Record` literals targeting parametric record slots
    through `exprToGoExpectGo` → `lowerRecordLiteralTo`, which
    emits the literal with the target's concrete type args
    directly (no nominal-type-assert wrapper).
  - **Symmetry:** the same pipeline also routes `Can.Lambda` at
    typed `func(...) ...` slots through `lowerTypedLambda` (was
    already happening at some call sites; now uniform across all
    five).
  - **Edge cases handled:** the new arms are uniformly gated on
    `not (containsGenericTypeParam ty)` so call sites where σ
    hasn't pinned the callee's TVar (`Cfg_R[T1]`) fall back to
    the legacy `coerceArg` path — emitting `Cfg_R[T1]{...}` at
    the caller would trigger `undefined: T1` since T1 names the
    callee's type variable, not in scope here. The existing
    `exprToGoExpectGo` arms (record-field-init, list-elem) are
    unchanged because they're only reached from contexts where σ
    is already concrete.
  - Stage E shipped the parametric record alias struct generation
    + Stage E.2 routed the record-field-init context; v0.15.2 closes
    the call-arg context that Stage E missed.

### `sky build`

- **`sky build` now injects `-ldflags "-X sky-app/rt.skyVersion=<compiler version>"`** into the underlying `go build`. Every Sky-built app's `/_sky/buildinfo` now reports the actual Sky version that built it instead of the default `"dev"`. No deploy-script ceremony — a tagged Sky binary built with `cabal install -ldflags="-X main.skyBuildVersion=0.15.2"` propagates that string to every app it compiles.
  - **Why:** pre-v0.15.2, the `rt.skyVersion` package-level var defaulted to `"dev"` and was only populated by the Sky compiler's own release CI (`-X main.skyBuildVersion=...`). The compiler's own version never reached the apps it built — every deployed Sky app reported `"skyVersion":"dev"` regardless of which tagged compiler had built it.
  - **Migration:** none. Existing apps rebuild → buildinfo flips from `"dev"` to the real version on next `sky build`. Deploy scripts that previously injected the ldflag manually (none in the public examples) can remove that step.

## v0.15.1 — Docs: `SKY_ADMIN_TOKEN` canonical (2026-05-24)

- **Docs: `SKY_ADMIN_TOKEN` is the canonical env var** for gating
  `/_sky/metrics` and `/_sky/console` in production. The v0.15.0 doc
  refresh accidentally kept `SKY_METRICS_TOKEN` (a v0.14.21 legacy
  alias) as the recommended name in `README.md` + `CLAUDE.md` +
  `templates/CLAUDE.md`. Runtime behaviour unchanged — both
  `SKY_METRICS_TOKEN` (v0.14.21) and `SKY_CONSOLE_TOKEN_SECRET`
  (v0.14.20) are still honoured by `adminTokenSecret()` in
  `runtime-go/rt/subapp.go`.

## v0.15.0 — Type-directed lowering (2026-05-24)

### Type system

- **Type-directed lowering throughout.** Sub-expressions at lambda
  bodies, record-field inits, list elements, and call args lower with
  the slot's typed Go form propagated. The solver writes a per-region
  type map (`globalRegionTypes`); `LowerCtx` threads the expected
  type down through `exprToGoExpectGo`. Closes the long-standing
  parametric-record-alias bug class (every Surface 1/2/3 is now
  shipped). Architecture: [`docs/v1-rfc/type-soundness-deep-analysis.md`](docs/history/v1-rfc/type-soundness-deep-analysis.md).
- **Go generics on parametric record aliases.** `type alias Cfg msg
  = { onSubmit : msg, label : String, ... }` now emits
  `type Cfg_R[T1 any] struct { OnSubmit T1; Label string; ... }`
  with per-instance type args (`Cfg_R[Msg]`, `Cfg_R[Int]`). Callback
  fields keep their typed callee parameter — no more `func(any) any`
  fallback at parametric-record slots.
- **Inline lambdas keep their typed shape at record-field slots.**
  `{ onSubmit = \s -> Tag ("L:" ++ s), ... }` against `Cfg Msg` now
  emits `func(string) Msg` for the lambda, not `func(any) any`.
- **Cross-alias call without the alias-chain workaround.** Structurally-
  equal records can be passed across module boundaries without the
  `type alias State.FileForm = Editor.Form` redirect. The redirect
  remains a valid idiom but is no longer required.
- **Same-module polymorphic call re-instantiation.** Annotated `f :
  Cfg msg -> msg` called with `msg=Int` AND `msg=Bool` in the SAME
  module both work — sibling references alpha-rename per call site.
  Previously the first call pinned `msg`.
- **Wildcard-`any` soundness gate.** `view : Model -> any` returning
  a String against an expected `Model -> Html msg` slot now correctly
  surfaces as a type error. Mid-development the v0.15 same-mod
  CForeign change wrongly treated wildcard-only sigs as polymorphic;
  the final gate requires at least one non-`any` freeVar before
  routing through CForeign. The pair `Canonicalise.Type.freeTypeVars`
  (collects wildcards) + `Instantiate.fromAnnotation` (filters them
  + per-occurrence fresh UF var) is documented in CLAUDE.md as
  load-bearing.

### Type errors / diagnostics

- **TAlias type-args propagate through readback + showType +
  typeStructEq.** Errors like `Cfg Msg vs Cfg Int` are now shown
  with their type args instead of the unhelpful `Cfg vs Cfg`.
- **Unify.hs App1 ↔ Alias same-name bridge.** Recursive parametric
  alias bodies (`type alias Tree a = { value : a, kids : List (Tree
  a) }`) unify with external `TAlias` references correctly.
- **Canonicaliser parametric-alias var substitution (Surface 1).**
  Sky source can now access fields on `Cfg msg`-typed function
  parameters without dropping to structural inference.

### Limitations closed in v0.15 (with the older list trimmed)

- ~~Let bindings with parameters after multi-line case~~
- ~~Zero-arity functions reading env vars memoised at init()~~
- ~~`exposing (Type(..))` for user-module ADT constructors~~
- ~~`import X as Alias` leaks the alias into codegen~~
- ~~`let` bindings don't support forward references~~
- ~~Parametric record alias bugs (Surfaces 1, 2, 3)~~

### Verification

- 27/27 examples clean-build from a wiped slate
- 120/120 stdlib Sky.Test assertions (`examples/00-standard-libs`)
- 21/21 v0.15 parametric-record-alias stress test sections
- 306/306 cabal tests (0 failures, 1 pending) — including the LSP
  `DiagnosticsSpec` "TEA with Live.app: wrong view return type
  surfaces as a real diagnostic" case
- `scripts/verify-all-web.sh` — 10/10 Sky.Live + Sky.Http.Server
  Playwright runs + console-e2e
- `scripts/verify-cli.sh` — 13/13 CLI / Tui / Cli (Fyne X11 skipped)
- a private deploy platform clean rebuild + runtime probe (`/`, `/_sky/healthz`,
  `/_sky/buildinfo`, console mounted)

## Unreleased

### Std.Ui — surface complete

- **Background**: `image url`, `linearGradient angle stops`, `gradient css` (raw CSS escape).
- **Border**: `widthEach { top, right, bottom, left }`, `solid` / `dashed` / `dotted`, `shadow { offsetX, offsetY, blur, spread, color }`, `glow blur color`, `innerShadow {…}` (rendered with CSS `inset`).
- **Font**: `italic`, `underline`, `letterSpacing em`, `wordSpacing em`, plus weight helpers `semiBold` / `extraBold` / `black`.
- **Region** (new + wired through): semantic landmarks now route to real HTML tags via the renderer — `mainContent` → `<main>`, `navigation` → `<nav>`, `footer` → `<footer>`, `aside` → `<aside>`, `heading n` → `<h1>`..`<h6>`. Plus `label text` → `aria-label="..."`, `announce` → `aria-live="polite"`, `announceUrgently` → `aria-live="assertive"`. Previously these helpers existed but the renderer didn't dispatch — they all rendered as `<div>`.
- **Nearby positioning**: `above` / `below` / `onLeft` / `onRight` / `inFront` / `behind` — wraps the parent with `position: relative` and the nearby element with `position: absolute` + matching offsets. Use for tooltips, popovers, dropdown menus, badges.
- **Input**: typed wrappers for `email`, `username`, `search`, `currentPassword {show: Bool}`, `newPassword {show: Bool}`. New `radio` / `radioRow` / `slider` controls (radio uses string-valued `RadioOption` to sidestep deeply-polymorphic-record HM friction). `placeholder` text now actually renders as the HTML `placeholder=` attribute. `LabelHidden` emits `aria-label` for screen-reader access.
- **Overflow** (new): `clip` / `clipX` / `clipY` / `scrollbars` / `scrollbarX` / `scrollbarY`.
- **`Ui.html` escape hatch**: now wraps an arbitrary Std.Html VNode via the new `Raw any` Element variant. Previously collapsed to `Text ""` (placeholder).
- **Compiler-side**: `Html.aside` registered in the kernel registry so the renderer's `<aside>` dispatch resolves to `rt.Html_aside`. `Html.main` was already registered.
- **Limitation #14 doc clarification**: the documented "use `Ui.text ""` instead of `Ui.none`" workaround was misleading. `Ui.none` works fine when annotations use bare `Element Msg` (via `import Std.Ui exposing (Element)`) rather than the qualified `Ui.Element Msg`. Updated `docs/skyui/overview.md` accordingly.

### Licence + attribution

- **Relicensed to Apache License 2.0** (was MIT). Existing MIT releases (v0.10.0 and earlier) keep their original MIT terms; v0.10.1 onwards ships under Apache 2.0. The relicense brings:
  - **Patent grant** from contributors (Apache 2.0 §3) — perpetual, irrevocable patent licence for what their contribution covers.
  - **Patent-retaliation clause** — anyone initiating patent litigation against Sky users for the contribution loses their grant.
  - **Trademark clause** (§6) — the licence does not grant rights to use the "Sky" name / trademarks.
  - **NOTICE file mechanism** (§4(d)) — a structured way to propagate prior-art attribution through forks. `NOTICE.md` at the repo root.
  Same permissive philosophy as MIT (commercial use, modify, fork, sublicense all allowed). See [CONTRIBUTING.md](CONTRIBUTING.md) for what this means for contributors. Same week, the [Std.Ui — Sky.Live polish + 4 compiler reliability fixes](https://github.com/anzellai/sky/pull/36) PR also lands.
- **Per-file derivative-work attribution** strengthened on the ten files in `src/Sky/` adapted from elm/compiler (BSD-3-Clause, © Evan Czaplicki). Each file's header now names the upstream module + licence + copyright, and `NOTICE.md` lists every adapted file with its origin and reproduces the full BSD-3-Clause licence text. This satisfies BSD-3-Clause clauses 1 + 2 (source-form + binary-form attribution).
- **Defensive endorsement-clause cleanup**: removed promotional uses of "Elm" (and the prior promotional uses of "elm-ui") from user-facing docs / READMEs / runtime comments. Factual technical references — "Elm-compatible syntax", "matches Elm's behaviour", "Elm convention", per-file derivative-work attribution — stay because they are descriptive, not promotional.

### Effect boundary (stdlib)

- **Breaking — `Std.Db.*` migrated from `Result Error a` to `Task Error a`.** `Db.connect`, `Db.open`, `Db.exec`, `Db.execRaw`, and `Db.query` now return `Task Error a`. Their runtime helpers (`runtime-go/rt/db_auth.go`) wrap their bodies in `func() any { ... }` thunks so the actual SQL defers to the goroutine spawned by `Cmd.perform` instead of blocking Sky.Live's `update()`.
  - **Why:** DB ops can take hundreds of milliseconds, can fail meaningfully, and compose naturally with `Task.parallel` / `Task.andThen` / `Cmd.perform`. Typing them as Result was a pre-Sky.Live legacy that forced every effectful pipeline to either bridge through `Task.fromResult` or block the dispatcher.
  - **Migration in this branch:** every `Lib/Db.sky` (08-notes-app, 12-skyvote, 17-skymon) and `Lib/Games.sky` (16-skychess) wrapper kept its Result-shaped public API by bridging through `Task.run` internally — consumers (Main.sky, Page/*.sky) need no changes. `examples/07-todo-cli/src/Main.sky` was rewritten as a proper Task-chained CLI demonstrating the canonical error-propagation pattern. `examples/18-job-queue/src/Main.sky` was simplified to drop the now-unnecessary bridge helpers in `saveSnapshot`/`loadHistory`. `examples/13-skyshop` is unaffected (it uses Firestore, not Std.Db).
  - **For new app code:** prefer composing Task-returning Db calls directly (`Db.exec db "INSERT..." [...] |> Task.andThen ...`) and dispatch via `Cmd.perform`. Use the Lib-layer `Task.run` bridge only when wrapping a singleton conn for synchronous case-pattern matching inside an existing update branch.

- **Added — `Task.onError` and `Task.mapError`.** Mirror their Result counterparts. `Task.onError : (e -> Task e2 a) -> Task e a -> Task e2 a` recovers from a Task error by producing a new Task — the canonical primitive for converting DB / FFI errors into 4xx/5xx HTTP responses, Sky.Live notifications, or CLI exit codes. `Task.mapError : (e -> e2) -> Task e a -> Task e2 a` adds context to an error before propagation.

- **Added — kernel sigs for `File.*`, `Process.*`, `Io.*`, `Crypto.randomBytes`, `Crypto.randomToken`** (Bucket A2 of the audit). Type-only addition: the runtime helpers already returned Task thunks, the docs/stdlib tables already promised Task; HM now enforces what the runtime had silently delivered. Net-zero migration.

- **Codegen fix — `coerceArg` now handles `SkyTask` params.** Previously, passing a value to a function expecting a typed `rt.SkyTask[E, A]` param emitted `any(arg).(rt.SkyTask[E, A])` direct assertion, which panicked at runtime against `func() any` from runtime helpers and against `SkyTask[any, any]` from cross-instantiation pass-through (Go generics are nominal). Fixed by routing parametric SkyTask param targets through `rt.TaskCoerceT`, mirroring the existing `SkyResult`/`SkyMaybe` handling. Also extended the same wrap to the `VarLocal` call-result path. This unblocked the entire Db.* migration.

- **Doctrine clarification in CLAUDE.md ("Effect Boundary: Task — two-tier in practice").** The audit considered migrating *every* effectful op to Task (println / Slog / Os.getenv / Os.getcwd / Time.now / Time.unixMillis) and concluded these stay sync. Reasons documented in CLAUDE.md under "Why theory ≠ practical here" — `let _ = println …` discard pattern, module-level `apiKey = Os.getenv "X" |> Result.withDefault ""` config reads, "stamp this row" timestamp use sites. Sky picks the Elm-pragmatic position over the Haskell-purist one: real I/O that benefits from composition goes through Task; sync convenience effects that don't benefit stay sync.

### Sky.Live

- **Breaking — default HTML template no longer loads Inter from Google Fonts.** The shell document emitted by `Live.app` previously preconnected to `fonts.googleapis.com` / `fonts.gstatic.com`, fetched the Inter family, and forced `font-family: 'Inter' … !important` on `body` and `.font-sans`. All four lines have been removed.
  - **Why:** third-party request on every cold page load (offline dev, GDPR, every visitor's IP logged with Google), plus an `!important` rule that fought app-level typography. There was no opt-out.
  - **Behaviour now:** the `<head>` ships only `<meta charset>` and `<meta viewport>`. Headings and body inherit the browser default (Times/Arial) until the app sets typography itself.
  - **Migration:** apps that want a webfont add it explicitly — e.g. a `Html.styleNode` in the view's head fragment, a self-hosted `@font-face` in a `Css.stylesheet`, or a `<link>` served from `Server.static`. Apps that were silently relying on the default Inter will look unstyled until they set their own font.
  - **Privacy/a11y wins:** no third-party network request from the runtime, and no `!important` override blocking accessibility-first apps that self-host (e.g. Atkinson Hyperlegible).
