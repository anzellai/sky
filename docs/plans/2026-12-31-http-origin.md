# v0.35.6: an outbound HTTP host from config or a literal (`Origin`, `Http.atOrigin`)

Type: feat

## Goal

`sky check --security` reports `sky/ssrf` when untrusted data reaches the URL
of `Http.defaultRequest`, `Http.withUrl`, `Http.get`, `Http.post` or a
WebSocket. Today the only fixes are `Http.publicOnly` (for a URL that a user
supplies) or a suppression. A service that calls its own configured
upstreams (a payment provider, an identity provider, a sibling service) has
no typed way to say "the host comes from configuration, only the path comes
from data". Consumers see findings that they cannot fix cleanly (a downstream app:
6 open `sky/ssrf` alerts, one a real bypass of a `startsWith` check with
`localhost:80` as user info in front of `@evil.com`).

This change adds an opaque `Origin` type (RFC 6454: scheme, host, port), made
only from configuration (`Origin.fromEnv`) or a literal
(`Origin.fromString "https://..."`), and `Http.atOrigin origin segments`, which
percent-encodes every path segment. A request built this way carries its
origin: the runtime refuses it when its URL no longer has that origin, and
refuses a redirect to another origin. The analyser does not report such a
request. The owner approved the shape on 31 Dec 2026. It ships as the
v0.35.6 patch so that consumers that install the current release (the CI of a downstream
app) can use it.

The same pull request documents the secure way to use Sky (a row per rule
family in the "what to use" tables) and makes `sky check` and
`sky check --security` part of the development loop, in `AGENTS.md`,
`CLAUDE.md`, `templates/AGENTS.md` and `templates/CLAUDE.md`.

## Facts

- `sky-stdlib/Sky/Core/Http.sky`: `HttpRequest` and `HttpEgress` are public
  record aliases. `HttpEgress = { publicOnly, allowPrivate, secretHeaders }`;
  `defaultEgress` builds it. No source in this repository or in the downstream apps
  builds an `HttpEgress` literal outside `Http.sky`
  (`grep -rn "secretHeaders =" --include=*.sky`). Two examples build an
  `HttpRequest` literal with `egress = Http.defaultEgress`
  (`examples/28-streaming-chat`, `examples/32-sse-relay`); they keep
  compiling. `runtime-go/rt/console_app/main.go` holds a generated
  `Sky_Core_Http_HttpEgress_R` and is regenerated.
- `runtime-go/rt/http_egress.go`: `httpEgressFromRecord` reads the `egress`
  field by name (`recordField`), so a new field is read the same way. The
  dial-time rule (`egressDialRule`: metadata always refused, `publicOnly`)
  and `skyCheckRedirect` (secret headers dropped on a cross-origin
  redirect) are the one place every client gets its policy. `Http.request`
  (`stdlib_http_server.go` `httpRequestDo`) and `Http.Stream.open`
  (`http_stream.go`) both call `httpEgressFromRecord` and
  `withEgressPolicy`.
- `runtime-go/rt/secret.go`: `Secret_fromEnv` reads `procenv.Getenv` on each
  call. A top-level constant is a lazy CAF (`rt.LazyCaf`, measured on a
  probe build with sky v0.35.5), so a read "at start-up" needs the build to
  name the variables.
- `rust/crates/lower/src/lower.rs` `lower_main` emits the start of `main`
  (`rt.ApplyConfig`, `rt.AiDeviceRegister` from `LowerConfig.device_slots`,
  which `project/src/build.rs` fills before the lowering). That is the
  pattern for a start-up check that the build collects.
- `rust/crates/ty/src/check.rs` `regex_literals` / `[E2014]` validates a
  literal argument of `Regex.fromString` at compile time (the Call, `|>`
  and `<|` forms).
- `rust/crates/project/src/security/`: sinks are `(module, name, arg)` rows
  in `catalogue.rs` (`SSRF` rows for `Http.get/post/defaultRequest/withUrl`,
  `WebSocket.defaultCfg/connect`). A stdlib call that is not a sink passes
  the taint of its arguments to its result and reports nothing
  (`engine.rs` header). A record update (`{ r | url = x }`) only merges
  taint, and `Http.request` is not a sink, so today
  `{ req | url = tainted } |> Http.request` is not reported.
- `rust/crates/project/src/spa_partition.rs`
  `ffi_symbol_families_are_all_decided` fails while a kernel prefix of the
  stdlib is in no table, so the `Origin` prefix is added to the server-only
  table.
- Sky stdlib modules (`Std.Ai.Provider`, `Std.Ai.Store`, `Std.Analytics`,
  `Std.Ai.Cloud.Google`) call `Http.request` with plain URLs.
- The downstream apps install the current Sky release in CI
  (`.github/actions/install-sky/action.yml`, `gh release view`).

## Design

1. **Module `Sky.Core.Http.Origin`** (beside `Sky.Core.Http.Stream`),
   `@stability stable` (so a consumer's build shows no experimental note),
   exposing `Origin`, `fromEnv`, `fromEnvOr`, `fromString`, `toString`. `type Origin = Origin_OPAQUE`; the Go value is `rt.Origin`
   (scheme, host, port, the variable it came from, and the reason when it
   is not valid). Not a secret: it prints as its text.
2. **What an origin is.** `http` or `https` (any case, kept lower case), a
   host (a name, an IPv4 address or a bracketed IPv6 address, kept lower
   case, IPv6 canonical), and an optional port 1 to 65535 (the default port
   of the scheme is dropped, so `https://a.example:443` equals
   `https://a.example`). One trailing `/` is allowed and dropped. Refused,
   never stripped: user info (`@`), a path other than `/`, a query, a
   fragment, an empty host, an empty label or a trailing dot, a backslash,
   `%`, a host that is not ASCII (no IDNA conversion), an IPv6 zone, an
   empty port, a port with a leading zero, a numeric host that is not a
   plain dotted IPv4 address (`127.1`, `0x7f.0.0.1`, `2130706433`,
   `010.0.0.1`: the WHATWG rule), a space or a control character, another
   scheme. Refusing
   keeps a typo in a setting from turning silently into another URL. One
   case table (`runtime-go/rt/testdata/origin-cases.tsv`) is read by the Go
   tests and by the compiler's `[E2023]` test, so the two rule sets cannot
   drift.
3. **`Origin.fromEnv : String -> Origin`.** Reads the variable once per
   process (cached per name) through `procenv`. A missing, empty or invalid
   value gives an origin that is not valid, with a reason that names the
   variable. At start-up: the build collects every `Origin.fromEnv` whose
   argument is a string literal or a zero-parameter `String` constant of the
   project, with the top-level definition that holds it; the lowering keeps
   the names of the definitions that dead-code removal keeps (a module
   shared by several programs asks each only for what it calls), and `main`
   calls
   `rt.OriginCheckEnv(required, optional)` after the run-once modes
   (`rt.AiDeviceExportIfAsked`, `rt.MaybeApplyEmbeddedMigrationsAndExit`)
   and before the program's own work. It is not emitted for the client half
   of a `web:app`, and it does nothing in a wasm build or when
   `SKY_TEST_MODE` is on (`sky test`): there a request built from an invalid
   origin is still refused when it is sent. (`SKY_TEST_MODE` set in
   production would skip only this fail-fast step; a production app already
   refuses to start with a test-only variable set.) A constant whose body is
   not a literal (`"SVC_" ++ cell`) is a computed name: it is checked when
   it is first read. One bad variable stops the program before
   it serves anything: exit 1, one line per bad variable on standard error
   (`[sky.http] the origin variable PAYMENTS_URL: it has user info`). No
   message, at start-up or in a request error, prints the value: a refused
   value often holds user info with a token. The reason names only the
   class (user info, path, port, scheme). A name the build
   cannot see (computed at run time) is checked when it is first read: a
   request built from that origin then fails with a `PermissionDenied`
   error, domain failure `http` / `EgressRefused`, reason `origin`, whose
   text names the variable. The program does not panic. The start-up check
   reads each literal variable into the per-name cache, so a later
   `System.setenv` does not change it. The value is read once per process, so a test that changes the variable between cases
   sees the first value (documented). A `sky test` run with HTTP mocks
   needs the variables too, because the origin check runs before a mock
   answers.
4. **`Origin.fromString : String -> Origin` takes a string literal only.**
   A new compile error `[E2023]` (INVALID ORIGIN), with
   `docs/errors/E2023-invalid-origin.md`, found next to `[E2014]`, refuses
   an invalid literal and every other use of `Origin.fromString`: a
   non-literal argument, a partial application, a reference passed as a
   value (`List.map Origin.fromString`, `Origin.fromString >> f`). The
   check runs on the program's modules, not on the stdlib module that
   defines the function. The allowed forms are
   `Origin.fromString "..."`, `"..." |> Origin.fromString` and
   `Origin.fromString <| "..."`, by the resolved name (an import alias or
   `exposing (fromString)` too). It covers every module that the build
   type-checks: the project and its path and package dependencies. A
   compile error is simpler and stronger
   than an analyser rule: there is no run-time parse of text that the
   program computed, and nothing to suppress. A host that changes per
   environment uses `fromEnv`; a URL that a user supplies uses
   `Http.publicOnly`.
5. **No loopback constructor.** A draft had `Origin.loopback : Int`. A port
   from request data would reach every local service (a proxy admin port,
   a debug port), so it is left out.
5a. **`Origin.fromEnvOr : String -> Origin -> Origin`**: the fallback when
   the variable is not set or is empty (a production process logs once that
   it uses the fallback, naming the variable) (a local default for development,
   as downstream code does today with a hand-written `envOr "PSP_URL"
   "http://127.0.0.1:8095"`). A value that is set must be a valid origin;
   with a literal name the start-up check covers it (as optional: only a
   value that is set is checked).
6. **`Origin.toString : Origin -> String`**: the canonical text
   (`https://a.example:8443`), for a log line or a cache key. An origin that
   is not valid gives `""`.
7. **`Http.atOrigin : Origin -> List String -> HttpRequest`.** The URL is the
   origin plus `/` and each segment percent-encoded (Go `url.PathEscape`:
   `/`, `?`, `#`, `%`, `\` and spaces are encoded; `@ : = & + $` stay, which
   cannot change the host because the authority is the fixed prefix and the
   runtime parses the URL again). A segment `.` or `..` is kept as `%2E` /
   `%2E%2E` in the URL and the request is refused when it is sent
   (decision 9): it would change the path at a server that normalises the
   path. An empty segment is allowed only last (a trailing `/`); an empty
   segment before it (`//`) is refused when sent. With no segment the URL
   is the origin and `/`. The request is `defaultRequest` with
   `egress.origin = Just origin`.
8. **`Http.withQuery : List ( String, String ) -> HttpRequest -> HttpRequest`**
   appends `?k=v&...` (or `&...` when the URL has a query), each key and
   value encoded with Go `url.QueryEscape`, in the given order, before a
   `#fragment`. It works on any request.
9. **`HttpEgress` gains `origin : Maybe Origin`** (`Nothing` in
   `defaultEgress`). When it is `Just o`, the runtime refuses:
   - an origin that is not valid (decision 3),
   - a URL whose origin is not `o` (for example `withUrl` after `Http.atOrigin`),
   - a URL path with a `.` or `..` segment: the escaped path is decoded
     once and then split on `/` and `\`, so `..%2Fadmin` and `..\admin`
     are refused (a server that decodes `%2F` or reads `\` as `/` would go
     up the path); a double-encoded dot (`%252e`) is outside the check,
   - an empty segment that is not the last, on the path as sent,
   - a header that a proxy or a mesh reads to choose the destination
     (`l5d-dst-override` for Linkerd, `X-Envoy-Original-Dst-Host` for
     Envoy and Istio, `X-Forwarded-Host`, `X-Forwarded-Server`,
     `Forwarded`, `X-Host`, `X-Original-Host`, `X-Http-Host-Override`,
     `X-Original-Url`, `X-Rewrite-Url`, and `Host`, which Go never sends
     from the header map but which a later change must not open; matched
     in any case and with `_` for `-`): with it the
     request could reach another service while the URL keeps the origin.
     This is a list of the routing headers of the meshes and proxies in
     use (Linkerd in the maintainer's sandbox) and common gateways; a new mesh adds its
     header here,
   - an `egress.origin` that holds anything other than an `rt.Origin`
     (fail closed),
   - a redirect to another origin; a same-origin redirect follows the
     rules that exist,

   all as `EgressRefused` with the reasons `origin`, `origin-mismatch`,
   `path-segment`, `routing-header` and `redirect`. The comparison runs on the parsed
   `*url.URL` that Go sends (scheme, `Hostname()` lower case and IPv6
   canonical, effective port, no user info, no opaque part), against the
   origin itself, never a string prefix: before the request is sent (so a
   test-mode mock does not hide it), in `skyEgressTransport.RoundTrip`
   (every hop of both clients) and in `skyCheckRedirect`. The dial-time
   check stays as it is: a host of an origin that resolves to a metadata
   address is refused, and one that resolves to a private address is
   refused under `publicOnly` (DNS rebinding is still caught at dial time).
   The field holds an opaque `Origin`, so a program can set it only with an
   origin it already holds; the URL check makes it useless to set it to a
   different origin.
10. **Analyser.** `Http.atOrigin` and `Http.withQuery` are not sinks: the host
    comes from the `Origin`, and data in a segment or a query cannot change
    it. Untrusted data into `Http.defaultRequest`, `withUrl`, `get`, `post`
    and the WebSocket calls stays `sky/ssrf`. New `sky/ssrf` sinks:
    - `Origin.fromEnv` and `Origin.fromEnvOr` argument 0 ("the name of the
      variable that holds the origin"), because request data must not
      choose which variable gives the host. `Http.publicOnly` in the same
      definition does not silence it (a public host in another variable is
      still the wrong host).
    - The positional record constructors: `Http.HttpRequest` argument 1
      (`Http.HttpRequest "GET" url …`, also partly applied, and passed as
      a value: `List.map (Http.HttpRequest "GET") urls`) and
      `WebSocket.WebSocketCfg` argument 0 (also `List.map2
      WebSocket.WebSocketCfg urls hs`), as `(module, name, arg)` rows.
    - The `url` field of a record literal or record update whose inferred
      type has the shape of `HttpRequest` or `WebSocketCfg`, or (for the
      request) is an open row with a `url` field: `setUrl u r = { r | url
      = u }` has the type `{ a | url : b }` and may be given an
      `HttpRequest`. This is a new kind of sink in `engine.rs`
      (`catalogue::RECORD_SINKS`, `record_field_sink`), not a
      `(module, name, arg)` row.

    Both are removed by `Catalogue::without "sky/ssrf"` with the rest of
    the rule (the mutation test). The record sink follows the `sky/ssrf`
    rules for `Http.publicOnly` and `App.withPublicEgress` (it protects a
    URL as `defaultRequest` does); the `fromEnv` sink fires even with them.
    WebSocket has no origin form in this change, so its findings stay; the
    fix text says `Http.publicOnly` does not apply to it. The `sky/ssrf` help text becomes: "Build the request
    with Http.atOrigin from an Origin (config or literal); for URLs that users
    supply, Http.publicOnly."
11. **Strict mode (`App.withOriginsOnly`, `SKY_HTTP_EGRESS=origins`) does
    not ship now.** The stdlib's own Sky modules call `Http.request` with
    plain URLs (Facts), so each needs a stdlib-only request path first, and
    Live, Server and App each need the builder. That is a larger change
    with its own risk. It is filed as a GitHub issue and listed in the
    changelog as later work. Today `SKY_HTTP_EGRESS=origins` is an unknown
    value and fails closed to public-only, which stays true.
12. **Wasm client.** The `Origin` kernels are server-only in the Sky.Spa
    tables (fail-closed), so an `Http.atOrigin` call in a `web:app` runs on the
    server, where the runtime checks the origin. The wasm runtime does not
    read `egress.origin`.
13. **Names.** `Origin` (RFC 6454 and the Fetch standard),
    `Http.atOrigin`, `Http.withQuery`. A draft named the builder `Http.at`:
    it collides with `Json.Decode.at` and `Std.Config.at`
    (`hir/tests/stdlib_collisions.rs`), which a patch may not do. The new
    module's `fromEnv`, `fromString`, `toString` overlap Secret, Regex and
    others like every module of the kind, and are listed in
    `EXPECTED_NEW_MODULE_OVERLAPS`. None clashes with `sky build --target`,
    `HttpEgress`, `publicOnly`, `allowPrivate` or `withPublicEgress`.
14. **Docs.** `sky doc` text in the two `.sky` files; `docs/security/README.md`
    and `docs/security/check-security.md` (`#sky-ssrf` fix text and the two
    new sinks); `docs/errors/E2023-invalid-origin.md`; `AGENTS.md`,
    `CLAUDE.md`, `templates/AGENTS.md`, `templates/CLAUDE.md`: an "Outbound
    HTTP" row and one short row per rule family that Sky already has (SQL,
    commands, file paths, raw HTML, redirects, FFI, secrets), each linking
    to `docs/security/check-security.md`, and a short "Security in the
    development loop" section: run `sky check` and `sky check --security`
    on every change and before every commit, fix each finding or record a
    reviewed `sky-security: ignore` reason, never merge with an open
    finding, and upload `--format sarif` in CI (the workflow in
    `docs/security/check-security.md`). `sky run` without an
    `Origin.fromEnv` variable exits 1; the docs say so, with the fix (set it
    in `.env`). The `CHANGELOG.md` `## v0.35.6` section and the version bump
    in `rust/Cargo.toml` in the same commit, with a `### Migration` note for
    the one source change: a hand-written `HttpEgress` record literal (not
    an `HttpRequest` literal that uses `Http.defaultEgress`) needs
    `origin = Nothing`. An `HttpRequest` holds an opaque `Origin` now, so it
    is no longer `Encodable` (a request kept in a Model, a codec or a job
    payload stops compiling; none is known). The note also says that a
    program and a container need each `Origin.fromEnv` variable set, and a
    `sky test` run needs it for a test that sends such a request.
15. **Commit type `feat`, not `feat!`.** No known source has an
    `HttpEgress` literal, and the stability policy lets a patch add a field
    with a `Migration` note, as v0.35.3 added `sky check --security` in a
    patch.

## Risks and rollback

Accepted residual risks (bounded, documented in
`docs/security/check-security.md` "What it does not find", decided by the
author under the owner's standing brief to accept bounded, recorded
residual risks):

- R1. A project's own record alias with the exact `HttpRequest` shape,
  built with its positional constructor, is not followed by the analyser
  (the sinks are the stdlib's names and the stdlib record shapes). The
  runtime checks still apply. Write requests with `Http.defaultRequest` or
  `Http.atOrigin`.
- R2. A header value is not a sink, as before this change. A request that
  is not built from an `Origin` (or whose `origin` a program sets back to
  `Nothing`) may carry a routing header from data; the runtime refuses the
  routing headers only on an `Http.atOrigin` request.
- R3. `System.setenv` with request data before the first read of a
  computed `Origin.fromEnv` name changes that origin; a literal name is
  frozen at start-up. `System.setenv` is not a sink today.
- R4. Request data may choose between origins that the code holds (a
  `Dict` of configured origins): each is an operator's host, which is the
  intent.
- R5. The record sink has no per-field taint: `{ r | url = r.url ++ "/x" }`
  after `Http.atOrigin` with request data in a segment is reported (a false
  positive; such code should add a segment instead).
- R6. A mesh route or gateway that routes on a custom header or on the
  first path segment (named below).

- A hand-written `HttpEgress` literal stops compiling (a missing field).
  None found in this repository or the downstream apps. The changelog names the fix.
  Rollback: revert the pull request; no data changes.
- A start-up check that exits could stop a program that never calls the
  origin on its main path. That is the intent: the variable is part of the
  configuration of the program. A name computed at run time is checked late
  (decision 3) and fails one request, not the process.
- The analyser treats `Http.atOrigin` as clean. `Origin.fromString` takes only a
  literal (a compile error otherwise), and untrusted text in the name of
  `Origin.fromEnv` or in the `url` of a request record is still reported
  (decisions 4 and 10).
- Residual, bounded and documented in `docs/security/check-security.md`: a
  mesh route or a gateway can route on any header or on the first path
  segment. The runtime refuses the known routing headers, but a route that
  matches a custom header (`x-tenant`) or a first segment that request data
  fills can still choose another backend behind the same origin. The rule:
  a mesh route must not match a header that carries request data, and the
  leading segments of an `Http.atOrigin` call to a gateway stay literal.
  `withHeader` stays no sink (the header value cannot change the host).
- The `fromEnv` cache holds one entry per variable name. A computed name
  from request data is a finding, so the cache stays small.
- The new field changes the Go struct of `HttpEgress`. Files that print it
  (`runtime-go/rt/console_app/main.go`, emit goldens) are re-pinned after
  reading the diff; the reject-corpus count moves with the new `[E2023]`
  case.

## Tests

Written first, each fails before its part lands.

- Go (`runtime-go/rt/http_origin_test.go`): the shared case table; spaces
  and controls; `fromEnv` missing / empty / invalid / cached; no message
  holds the value; `OriginCheckEnv` exits 1 and names only the bad
  variable; segment
  encoding (`/`, `..`, `@`, `?`, `#`, `%`, `\`, space, unicode);
  `withQuery` encoding, order and fragment; refusals of decision 9 against
  `httptest` servers, through `Http.request` and `Http.Stream.open`
  (mismatch after `withUrl`, `https://a.example@evil.com`, `:443` written
  out, mixed case, IPv6 forms, cross-origin redirect refused, same-origin
  redirect followed, dot and empty segments, invalid origin, test mode);
  DNS rebinding through an origin host still refused (the stub resolver of
  `http_egress_test.go`); a record without the field has no origin.
- Rust: `[E2023]` on each refused case of the shared table, on a
  non-literal argument, a partial application and a reference passed as a
  value (also through `>>`), and none on each accepted case in the three
  call forms (`rust/crates/ty/tests/origin_literal.rs`); `main` emits
  `rt.OriginCheckEnv` with the literal and constant names and nothing for a
  program without `Origin.fromEnv` (`rust/crates/project/tests/
  origin_env_startup.rs`); security corpus cases: `Http.atOrigin` with request
  data in a segment and a query is clean, `defaultRequest` / `withUrl`
  after `Http.atOrigin` with request data is `sky/ssrf`, `{ req | url = x }`, a
  request record literal and a WebSocket config literal or update with
  request data are `sky/ssrf`, `Origin.fromEnv` with a request value is
  `sky/ssrf` also with `Http.publicOnly` in the definition; the mutation
  test removes `sky/ssrf` and these findings go.
- Sky (`tests/Core/Http/OriginTest.sky`, run by `sky test`):
  `Origin.toString` of literals, `Http.atOrigin` URL text, `withQuery`.
- Behaviour (`rust/crates/sky/tests/origin_startup_flow.rs`, builds and
  runs a program): with `Origin.fromEnv "X"` and no `X` the program exits 1
  naming `X` and not printing the value; with `X` set it prints the
  `Http.atOrigin` URL.

## Done criteria

- `cargo test -p ty --test origin_literal`, `cargo test -p project --test
  security_rules --test security_corpus --test origin_env_startup`,
  `cargo test -p sky --test origin_startup_flow` and `cargo test -p ty`
  pass. `sky-out/sky test tests/Core/Http/OriginTest.sky` passes.
- `go test ./rt/ -run 'Origin|Egress'` passes in `runtime-go`.
- `scripts/gates-for-change.sh` passes on the branch.
- The dispatched release check (`gh workflow run release.yml --ref
  feat/http-origin`) is green, and rust-ci and `piv/validate` are green on
  the pull request.
- The release v0.35.6 is tagged and published (`gh release view v0.35.6
  -R anzellai/sky`), so downstream CI installs it.
- The release image: `docker run --rm --pull always anzel/sky:latest
  --version` prints
  `sky v0.35.6` after the tag run.
- The docs work: `grep -l "sky check --security" AGENTS.md CLAUDE.md
  templates/AGENTS.md templates/CLAUDE.md | wc -l` is 4; `grep -l
  "Security in the development loop" AGENTS.md templates/AGENTS.md | wc
  -l` is 2; `test -f docs/errors/E2023-invalid-origin.md`; the strict-mode
  issue exists (`gh issue list -R anzellai/sky --search withOriginsOnly`).
- No break and no new finding in the downstream Sky apps that follow the
  latest release (their names and the exact commands are in the private
  companion of this plan, `*.private.md`, which is not committed): for each
  of their tracked `sky.toml`, `sky install`, then `sky check` and
  `sky check --security --format sarif` with sky v0.35.5 and with
  `sky-out/sky`. Pass: `sky check` exits as with v0.35.5, and the sorted
  `ruleId uri:line` lists of the two SARIF files are equal. A new finding is
  allowed only when it is a true positive, listed in the pull request, with
  an issue or a fix in that app. This runs before the tag.
- The downstream app that asked for this change (its own pull request,
  after this release): with `sky-out/sky`, over every tracked `sky.toml`,
  `sky install && sky check --security --format sarif` exits 0 or 1 with a
  report, and over all reports the `sky/ssrf` results sum to 0, with no
  added `sky-security: ignore` or `withPublicEgress` line and no higher
  `properties.suppressed`.
- The cargo commands run in `rust/`.

## Progress log

- 2026-12-31: plan written. Design review round 1: CHANGES (loopback port,
  record-update bypass, spa table, PathEscape text, empty segments,
  the downstream app criterion, commit type). Revised: `Origin.loopback` removed,
  `fromString` literal-only as a compile error, record-update sink added.
  Round 2: CHANGES (request record literal, value in messages,
  `publicOnly` silencing the `fromEnv` sink, test names, the downstream app
  commands). Revised: typed record sink, no value in any message, the
  `fromEnv` sink not silenced, leading-zero port refused, the Origin
  kernels server-only in a `web:app`, commands named. Round 3: CHANGES
  (open-row helper, `Http.at` collision, check before the run-once modes,
  path rule order, routing headers, the downstream app mapping). Revised: open-row
  record sink, `Http.atOrigin`, the check after the run-once modes and off
  in test mode, decode-then-split, routing headers refused,
  `Origin.fromEnvOr`, numeric hosts refused, the 6 rewrites named.
  Exception: owner 2026-12-31, standing brief (CLAUDE.md "review-round
  limits"): a fourth design round instead of asking the owner.
  Round 4: CHANGES (positional constructors, `fromEnvOr` sink, Envoy
  header, other consumers). Revised: constructor and `fromEnvOr` sinks,
  more routing headers, a no-new-finding check on the downstream apps. Exception as above for a fifth round. Round 5: CHANGES (the
  the downstream app check missed the 7 service projects, the consumer check had no
  command, routing by custom headers unnamed). Revised: per-project
  commands, the comparison script over every tracked `sky.toml` of six repos, the
  residual named, `Host` refused, the image check. Exception as above for
  a sixth round. Round 6: CHANGES (a user alias constructor, the origin
  removed before a routing header, `System.setenv`, module-wide collection
  of names, the consumer rule for true positives, docs criteria).
  Revised: DCE-based collection, the start-up cache freeze stated, the
  production fallback log, `_` in header names, R1 to R6 accepted and
  documented, the docs and true-positive criteria. Exception as above for
  a seventh round.
  Round 7: APPROVE (no blocker). Its majors and minors, taken in the
  implementation and noted here so the approved text stays as reviewed:
  a constructor applied inside a decoder pipeline (`Decode.succeed
  Http.HttpRequest |> required "url" …`) is a further residual R7, named in
  `docs/security/check-security.md`; a decoded segment `.;x` / `..;x` is
  refused like a dot segment; the path, header and origin rules run on each
  hop in `skyEgressTransport.RoundTrip` (a test covers a same-origin
  redirect); `Sky.Core.Http.Origin` is reached only by an explicit import
  (no kernel qualifier), so a project module named `Origin` keeps working;
  the comparison script runs before the tag, fails on a missing SARIF and on a
  changed `sky check` exit; the docs criterion greps "Http.atOrigin" in the
  four files; the issue criterion uses `--json number --jq length`.
- 2026-12-31: after the approval, two phrases of the plan that quoted a URL
  with user info were reworded (the `piv validate` secret scan reads them as
  credential URLs); the meaning is the same, and the design record was
  written again for the new hash.
- 2026-12-31: before the first push, the names of the maintainer's
  downstream apps were moved to the private companion of this plan (the
  repository's `.private.md` rule); the checks are the same, and the design
  record was written again for the new hash.
