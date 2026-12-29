# Move dependencies to current upstream (Dependabot #516, #517)

Type: fix

## Goal

Take the newest stable upstream of the dependencies that Dependabot proposed in #516 (runtime-go)
and #517 (rust), after a supply-chain and change-risk study of each. Current releases close known
flaws: pgx v5.14.1 fixes two SQL injection flaws in the simple protocol that every Sky app on
PostgreSQL uses. Hold a package only for a stated reason.

## Facts

- `runtime-go/rt/db_auth.go` sets `pgx.QueryExecModeSimpleProtocol` for the app database, so pgx's
  argument sanitizer writes each argument into the SQL text. pgx v5.13.0 does not read an unquoted
  identifier as one token: it takes `$$` at the end of `col$$` as a dollar quote and the `e'` of the
  type name in `name'\'` as an E'' string (GHSA-xj8m-whmx-jxhc, both shapes named in pgx's
  v5.14.0 CHANGELOG, fixed v5.14.0). It also misreads an `E''` string continued on the next line
  (GHSA-m6r9-8553-h4xj, fixed v5.14.1). No non-test file in `runtime-go/rt` calls `CopyFrom`.
- `runtime-go/rt/data_tls.go` reports `sslmode=verify-ca` as verified TLS. With no root
  certificate, pgx v5.13.0 did not check the host name (GHSA-w722-7wvf-5whx, fixed v5.14.0).
- `runtime-go/go.mod` holds go-redis at v9.21.0 (#438) for build cost. The #516 build-perf failure
  is that cost: app50-web/cold peak RSS median 1.68 GB against a 1.06 GB x 1.25 budget, steady
  over 3 reps; app50-web:app/cold 8.02 x reference against 6.38 x 1.25. A local compile of the
  go-redis package alone: v9.21.0 911 MB / 3.6 s, v9.24.1 1730 MB / 6.4 s. pgx is neutral.
- #517 fails to build in three places: `serde_saphyr::Options::underscored_numbers_as_strings`
  is renamed (`rust/crates/xtask/tests/support/yaml.rs`), and nix 0.32 `unistd::dup2` takes
  `AsFd` (`rust/crates/sky/src/json_out.rs`).
- base64 0.23 turns on a `simd-unsafe` feature by default (unsafe count 3 to 63). Sky uses only
  `general_purpose::STANDARD` (`rust/crates/sky/src/release_sig.rs`). serde-saphyr (2.2.0 on main
  and 3.2.0) already pulls base64 0.23.1 with default features, so main already compiles
  `simd-unsafe` (`cargo tree -e features -i base64@0.23.1`). Turning it off in sky alone has no
  effect, so sky takes plain `base64 = "0.23.1"`.
- Differential runs: pulldown-cmark 0.12.2 and 0.13.6 give identical HTML for all 402 Markdown
  files under docs/, templates/ and README.md with render_md's options. serde-saphyr 2.2.0 and
  3.2.0 read and write every workflow file identically. They differ on `!str 5` and on an integer
  too large for f64 (now an error, before a rounded float).
- The full study is in the PR body.

## Design

1. pgx v5.13.0 to v5.14.1 (puddle v2.2.4 comes with it). No code change.
2. go-redis stays at v9.21.0. Reason: +90% compile memory and +76% compile time for every Sky
   app, which fails the build-perf gate, and no advisory names v9.21.0. `.github/dependabot.yml`
   gets an `ignore` entry for go-redis `>= 9.22.0` with this reason, so the weekly group does not
   propose the held range again; a v9.21.x patch is still proposed. Tracking issue #529 records the
   hold, the measured cost and the two ways to lift it (accept and re-seed the budget, or compile
   the redis client only into apps that can use it). The figures are the ones in go.mod
   (linux/amd64): v9.21.0 0.93 GB, v9.22.0 1.19 GB, v9.24.1 1.64 GB.
3. salsa, salsa-macros, salsa-macro-rules 0.29.0; serde-saphyr 3.2.0; pulldown-cmark 0.13.6;
   nix 0.32.0; base64 0.23.1 (the version main's lock already holds through serde-saphyr).
4. `yaml.rs` uses `allow_numeric_underscores: false`, the documented replacement.
5. `json_out.rs` uses `nix::unistd::dup2_stdout` / `dup2_stderr`, the same dup2(2) onto fd 1 and
   fd 2 that the code did with raw fds.
6. After the merge, #516 and #517 are closed with a comment naming the merge commit and, for
   #516, the go-redis hold. Dependabot then rebases nothing over this change.
7. CHANGELOG `## Unreleased` gets a Security entry and a Migration entry (verify-ca now checks
   the host name with no root certificate). `docs/skydb/overview.md` says so in its TLS table.
   No version bump, no tag.

## Risks and rollback

- A deploy with `sslmode=verify-ca`, no root certificate and a certificate that does not name the
  host stops connecting. The Migration entry names the fix (`sslrootcert=`).
- salsa 0.29 changes internal cache code; skydb tests and the CI suite cover it.
- Rollback: revert the merge commit.

## Tests

- `runtime-go/rt/db_simple_protocol_sanitize_test.go` (live PostgreSQL, through `Db.connect`):
  three queries (`col$$`, `name'\'`, a continued `E''` string) return the literal and the
  argument. The first two fail on v5.13.0, the third on v5.14.0.
- `runtime-go/rt/pg_verify_ca_host_test.go` (linux): verify-ca with no root certificate refuses a
  certificate for another host with `x509.HostnameError`. Fails on v5.13.0.
- `rust/crates/xtask/tests/workflows_parse.rs`: quoted and `!!str` scalars stay text, an
  over-long integer is refused. The last check fails on serde-saphyr 2.2.0.
- Existing: openapi YAML round trip, skydb tests, json_format_flow, sigterm_notice_flow.

## Done criteria

- `cargo check --workspace --all-targets` passes locally, and the Rust tests above pass locally.
- The Go tests run on Linux in CI: `TestLiveDbSimpleProtocolSanitizerReadsSqlAsPostgres` in the
  `integration-postgres` job (`go test -tags integration ./rt/ -run Postgres -v`, its PASS line in
  the log), `TestPgVerifyCaWithoutRootChecksTheHostName` in the `runtime-rt` job (`go test
  ./rt/...`, no skip path in the test). Both were also run locally (the first on macOS against
  pgx v5.13.0, v5.14.0 and v5.14.1, the second in a Linux container against v5.13.0 and v5.14.1).
- Every check on the PR is green (`gh pr checks <n> --required=false`, all pass; the ruleset
  requires only `piv/validate`, so this is checked by hand), and `gh workflow run release.yml --ref deps/upstream-2026-12`
  is green.
- `python3 -I /private/tmp/claude-501/s/148737712812/scratchpad/pivtool/piv.pyz validate` passes.
- The last commit on the branch carries `Piv-Review: final DONE`:
  `git log -1 --format=%B deps/upstream-2026-12 | grep 'Piv-Review: final DONE'`.
- `gh pr view 516 --json state` and `gh pr view 517 --json state` say CLOSED.

## Progress log

- 2026-12-29: study done, changes made, narrow tests green locally.
- 2026-12-29: design review round 3 APPROVE. Notes kept for the release: the verify-ca change
  needs a URL change only (no code change), so it fits a patch under `### Migration`; the owner
  picks the release line. The go-redis `ignore` also stops Dependabot security PRs for
  `>= 9.22.0`; the Dependabot alert and `sky audit` still report an advisory, and #529 names an
  advisory as a reason to lift the hold.
- 2026-12-29: the CHANGELOG entries (design 7) are left out of this PR. Any edit to
  `CHANGELOG.md` makes `piv validate` scan the whole file, and its `docs.link` check reads
  inline code (a generic call followed by parentheses) as Markdown links: 8 blocking
  findings on lines this change does not touch, which the file's own rule forbids rewriting.
  Reported to the PIV kit. The entry text goes to the owner with the PR for the next release.
  `docs/skydb/overview.md` still carries the verify-ca note.
