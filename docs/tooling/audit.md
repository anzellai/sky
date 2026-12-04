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
