# `sky audit`: known vulnerabilities in your app's Go

A Sky app compiles to Go. The generated Go module holds the Sky runtime's own
Go dependencies and every Go module you added with `sky add`, and it is
built with the Go toolchain on your PATH. `sky audit` checks all three for
known vulnerabilities before you deploy.

```sh
sky install          # once, when the app has `sky add` modules
sky audit            # build the app, then check its generated Go
sky audit --no-build # check the modules of the last build
sky audit --offline  # check nothing: report "not checked" and exit 1
sky audit --ignore GO-2025-3553=2027-01-31:"no fixed release; the parser is not reachable"
sky audit --vex app.vex.json   # also write the findings as VEX statements
sky audit --licences           # a separate check: licences against a policy
sky audit --posture --env-file prod.env   # a separate check: the production posture
```

`sky verify` runs the audit as a step after the build, and `sky doctor`
reports the result of the last audit.

## What it checks

`sky audit` finds each Go module the build wrote: `sky-out/` (or
`.skyapp/<target>/sky-out/` for a `Std.App` entry), and for a Sky.Spa app the
backend and the `js/wasm` frontend under `.split/`. Each module goes through
two scanners.

| Scanner | Fails on |
|---|---|
| govulncheck v1.10.0, symbol level | a vulnerable function the app's code calls, and any advisory against the standard library of the Go toolchain on PATH |
| OSV-Scanner 2.7.1, over `go.mod` | a known vulnerability in any required module, called or not |

OSV-Scanner leaves out the standard library: the `go` line of a `go.mod` is a
minimum, not the toolchain. govulncheck checks the toolchain that really
builds the app.
When `GOTOOLCHAIN` switches to another release (for example Go 1.26 on `PATH`
and `GOTOOLCHAIN=go1.27.5`), `sky audit` puts the `go` of the switched
toolchain first on govulncheck's `PATH`, so govulncheck reads the standard
library at that release (v0.35.3). Before, it type-checked the Go 1.27
standard library as Go 1.26, the module did not load, and the audit reported
NOT CHECKED.

An OSV record can name a module version that its own advisory says is not
affected. `sky audit` carries a short list of such record errors, each checked
by hand, scoped to one advisory, one module and the versions the advisory
clears, and with an end date (`RECORD_ERRORS` in
`rust/crates/sky/src/audit.rs`). It prints each as "set aside until <date>"
with its reason, never silently. Since v0.35.3 the list holds
GHSA-fjhj-hvgg-j937 for the root `otlptrace` module from v1.3.0, until
2027-01-31.

Each failure names its fix:

```text
  VULNERABLE: sky-out: the Go toolchain go1.27.3 has 1 known standard-library
  advisory (GO-2026-6859): install go1.27.4 or later (https://go.dev/dl/) and build again
  VULNERABLE: sky-out: github.com/golang-jwt/jwt/v4 v4.5.1 GO-2025-3553 is called
  (Parser.ParseUnverified): Excessive memory allocation during header parsing in
  github.com/golang-jwt/jwt; fixed in v4.5.2: `sky add github.com/golang-jwt/jwt/v4@v4.5.2`
```

- A module you declared with `sky add`: `sky add <module>@<fixed version>`.
- A module the Sky runtime or another module brings in: `sky upgrade` to a
  Sky release that requires the fixed version, or update the module that
  requires it.
- The Go toolchain: install the Go release the line names, then build again.

## Setting a finding aside until a date

Sometimes a finding cannot be fixed yet: no fixed release exists, or the fix
waits for a Sky release. `--ignore` sets one advisory aside for a stated
reason, up to a stated day:

```sh
sky audit --ignore GO-2025-3553=2027-01-31:"no fixed release; the parser is not reachable"
sky verify --ignore GO-2025-3553=2027-01-31:"no fixed release; the parser is not reachable"
```

- The value is `<ID>=<YYYY-MM-DD>:<reason>`. The id, the date and the reason
  are all required. A value without one of them, or with a date that is not a
  real day, is a usage error (exit 2). The reason may contain `:` and `=`.
- Repeat the flag for each advisory. Any id of an OSV group matches the
  group (`GO-2025-3553` or its `GHSA-` alias). A Go toolchain line with
  several standard-library advisories is set aside only when each of them
  has an ignore.
- The ignore applies up to and including its day (UTC). An ignored finding
  is printed as `ignored until <date>: <reason>: <finding>` and does not fail
  the audit. The record `sky doctor` reads lists it under `ignored`.
- Past the date the ignore no longer applies. The finding fails the audit
  again, and the expired ignore is itself a failure that names it, even when
  its finding is gone: renew it with a new date and reason, or remove it.
- An ignore that matches no finding is printed as a note. An ignore never
  sets aside "NOT CHECKED".

There is no environment variable and no `sky.toml` key for this. The ignores
are on the command line of the job that runs the audit, where a reviewer sees
them.

## VEX statements: which findings affect the app

A scanner that reads an SBOM lists every advisory in every module. `--vex`
writes the audit's findings as VEX statements, so a reviewer sees which ones
affect the app and why:

```sh
sky audit --vex app.vex.json                       # OpenVEX 0.2.0
sky audit --vex app.cdx.json --format cyclonedx    # CycloneDX 1.6 VEX
```

The audit runs as before (it fails on a finding), and also writes the file.
One advisory, with its aliases, gets one statement over every module the
audit checked:

| What the audit knows | OpenVEX status | CycloneDX state |
|---|---|---|
| govulncheck found a call path from the app to a vulnerable symbol | `affected` | `exploitable` |
| govulncheck found the module or package, and no call path | `not_affected` with `vulnerable_code_not_in_execute_path` | `not_affected` with `code_not_reachable` |
| only osv-scanner reports it (no call analysis) | `under_investigation` | `in_triage` |
| an `--ignore` names it and no scanner reports it for this build | `fixed` | `resolved` |

- An advisory that any checked module reaches is `affected`. It is never
  written as `not_affected`, whatever another module or an ignore says.
- An `--ignore` never changes a status. Its date and reason go into the
  statement (`action_statement`, `impact_statement` or `status_notes`).
- When the audit could not check a module (`--offline`, no network), an
  ignore that matches no finding is `under_investigation`, never `fixed`.
- The product is the app (`pkg:generic/<name>@<version>` from `sky.toml`),
  and each module is a subcomponent with its package URL, the same one the
  SBOM of `sky doc --evidence sbom` uses.

## Licences: `sky audit --licences`

`sky audit --licences` checks the licence of every Go module the build
links, plus the Sky runtime (Apache-2.0) and the Go standard library
(BSD-3-Clause), against a policy. It exits 1 on a module the policy refuses.

```sh
sky audit --licences                      # the default policy
sky audit --licences --policy policy.toml # your policy
```

A module's licence is the SPDX id of the licence file at its root, read from
the Go module cache (`go env GOMODCACHE`). The default policy:

- allows `0BSD`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `CC0-1.0`,
  `ISC`, `MIT`, `MIT-0`, `MPL-2.0`, `PostgreSQL`, `Unlicense` and `Zlib`;
- denies the GPL, LGPL and AGPL families and `SSPL-1.0`;
- refuses a licence on neither list, until a person adds it to one;
- refuses a module with no licence file, or with a text it does not know,
  unless the policy allows it.

A policy file is TOML. Each key it gives replaces the default:

```toml
[licences]
allow = ["MIT", "Apache-2.0", "BSD-3-Clause", "MPL-2.0"]
deny = ["AGPL-3.0-only", "GPL-3.0-only"]
unknown = ["example.com/internal/tool"]   # or: unknown = true
```

A key the file does not know, or a line it cannot read, is a usage error
(exit 2), so a policy is never applied half read. A module whose source is
not in the module cache is "NOT CHECKED" and fails the check: run
`sky install` and check again. `--no-build` checks the last build.

## Production posture: `sky audit --posture`

Most production incidents come from configuration, not code. Sky's secure
defaults can be changed in code and by the operator's environment.
`sky audit --posture` reads both, without running the app, and exits 1 on a
finding. `sky doc --evidence posture` writes the same report as a file
(Markdown, or `--format json`) and exits 0.

```sh
sky audit --posture                                # the builders in code
sky audit --posture --env-file deploy/prod.env     # and the deploy environment's names
sky audit --posture --policy policy.toml           # and stricter requirements
sky doc --evidence posture --env-file deploy/prod.env --out posture.md
```

- **Code.** The program is type-checked first, as `sky check` does it (a
  program with a type error is refused, exit 2). Then each `with…` builder
  that sets a control is read with its argument from the checked program:
  `withCsp`, `withHsts`, `withFrameAncestors`, `withSessionTransport`,
  `Config.withCsrf`, `withConsoleAuth`, `withAdmission`, the request limits,
  `Config.withSessions`, `withPublicEgress`, the telemetry builders,
  `withRpcErrorDetail` and the trusted proxies. Only the code that the
  program reaches from `main` (and from `config` of the entry module) counts,
  because only that code is in the binary. A builder in a function that
  nothing calls sets nothing and is not read. A builder in a helper that the
  app calls is read. When its argument is a parameter of the helper
  (`withPolicy p a = App.withCsp p a`), the argument at each call site is read
  (`|> withPolicy Csp.off`). When its argument is a top-level value
  (`App.withHsts noHsts`), the body of that value is read. A comment, a
  string or an `import` line is not a builder. A PostgreSQL or Redis URL
  literal in the reached code gives the TLS facts, and its text is never
  printed, because it can hold a password.
- **`sky.toml`.** `[database]` `url`, `path` and `embedded`, and `[app] target` (a
  terminal app serves no HTTP, so the web controls are "not applicable").
- **The environment, names only.** `--env-file` reads the NAMES of a deploy
  environment file (`NAME=value`, `export NAME=value`). Each value is dropped
  as its line is read, so no value can reach the report. A control that the
  environment sets says "value not read". Without `--env-file` those
  controls are "not known", and they give no finding.

Each control has a state and a source (`default`, `code`, `sky.toml`,
`environment`):

| Control | What it reports |
|---|---|
| `env` | the production gate: `ENV` (or `<PREFIX>_ENV`) in the deploy environment |
| `csp` | the Content-Security-Policy: the strict default, a policy from code, or off |
| `hsts` | Strict-Transport-Security on production HTTPS responses |
| `frame_ancestors` | which origins may frame the app |
| `cookies` | the session cookie's flags, or the header session transport |
| `csrf` | CSRF protection, on unless `Config.withCsrf False` |
| `console_auth` | the Sky Console mode: `SKY_CONSOLE_AUTH`, `SKY_CONSOLE_TOKEN`, `App.withConsoleAuth`, `App.withConsoleOidc`. A production token console with no second factor (no `SKY_CONSOLE_TOTP_SECRET`, no OIDC) is a low finding |
| `metrics_token` | the bearer token of `/_sky/metrics` (`SKY_ADMIN_TOKEN`) |
| `admission` | admission limits (`App.withAdmission`, `SKY_ADMISSION_*_LIMIT`) |
| `request_limits` | body, upload, event-rate and timeout limits |
| `session_store` | the session store kind, and whether several replicas can share it |
| `database_tls` | TLS to PostgreSQL (`sslmode` of a URL in code, the embedded cluster). A remote URL with no `sslmode` is medium: it may be plaintext or TLS with no certificate check. An explicit `sslmode=disable`, `allow`, `prefer` or `require` is info, "declared: sslmode=…". `verify-ca` and `verify-full` give no finding |
| `redis_tls` | TLS to Redis. `rediss://` gives no finding. A remote `redis://` or `skip_verify=true` is info, a declared choice |
| `egress` | the outbound HTTP guard (`App.withPublicEgress`, `App.withOriginsOnly`, `SKY_HTTP_EGRESS`) |
| `telemetry` | what telemetry keeps of URLs and client addresses |
| `error_detail` | whether server errors reach clients in full |
| `trusted_proxies` | which proxies may set `X-Forwarded-For` |
| `health` | the `/_sky/healthz` and `/_sky/readyz` probes |

A finding has a severity (`high`, `medium`, `low`, `info`) and a fix. An
`info` finding is a declared choice, for example `sslmode=disable` behind a
service mesh: it is printed, and it does not fail the gate. For example,
`Config.withCsrf False` is high, `App.withRpcErrorDetail` is medium, and a
deploy environment without `ENV` is high. A new `sky init` project, with or
without `--production`, has no finding.

A policy file can require a stricter state. Each requirement the build
cannot show is a high finding:

```toml
[posture]
console_auth = "app"        # or "token"
session_store = "shared"    # postgres or redis, stated in code or sky.toml
egress = "public"           # App.withPublicEgress, or "origins": App.withOriginsOnly
admission = "bounded"       # App.withAdmission or SKY_ADMISSION_*_LIMIT
csp = "on"
hsts = "on"
database_tls = "required"   # sslmode=verify-full in code, or embedded PostgreSQL
env = "required"            # --env-file with ENV in it
```

The same file can hold the `[licences]` table of `sky audit --licences`.
`--check` is accepted, for CI scripts that pass it: the gate writes nothing
either way.

## It never passes without checking

The audit fails, and says "NOT CHECKED", when it cannot give an answer:

- there is no network for the first fetch of a scanner, or for the Go
  vulnerability database (`vuln.go.dev`) or OSV (`api.osv.dev`), which every
  run asks;
- a generated module does not load;
- the host has no pinned scanner build;
- there is no generated module (the app was not built).

`--offline` makes this explicit: it runs no scanner, reports each module as
not checked, and exits 1. `sky verify --offline` fails its audit step the
same way. `sky verify --skip-audit` leaves the step out and prints
`audit NOT CHECKED (--skip-audit)`: use it only where another job runs the
audit.

## The scanners are pinned

`sky audit` uses the same pins as the Sky release gate
(`scripts/ci/supply-chain.sh`), and a unit test fails when the two differ.

- govulncheck has no binary release. `sky audit` downloads
  `golang.org/x/vuln@v1.10.0`, refuses it unless its module hash is the
  pinned one, then installs it with `go install`. Go's checksum database
  checks the same hash.
- osv-scanner is downloaded from its pinned GitHub release URL and refused
  unless its SHA-256 is the pinned one. Pins exist for Linux and macOS on x64
  and arm64, and for Windows on x64 and arm64.

Both go once into `~/.cache/sky/audit/` (or `$XDG_CACHE_HOME/sky/audit/`).
Nothing is installed system-wide, and nothing is fetched from an unpinned URL.
To prepare a machine with no network, copy that directory from a machine that
ran `sky audit`.

## The record `sky doctor` reads

Every audit writes `sky-out/sky-audit.json`: the verdict, each problem, and
the SHA-256 of each `go.mod` it checked. `sky doctor` reads it with no
network:

| Check id | Severity | Meaning |
|---|---|---|
| `audit-failed` | error | the last audit of this build failed or could not check; the lines say why |
| `audit-stale` | warn | a `go.mod` changed since the last audit: run `sky audit` again |

A project that was never audited gets no doctor finding. `sky verify`, the
release gate for a project, runs the audit.
