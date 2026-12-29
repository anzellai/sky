# Fix the relay SSRF and import path, and add the `sky check --security` changelog entry

Type: fix

## Goal

`sky check --security` (#528) found one real fault in this repository:
`apps/relay` `/api/fetch?url=` fetches the URL a caller names, with private
addresses allowed (SSRF). A review then found a second fault that the
analysis missed: `/api/import?file=` reads any path the caller names through
`Csv.parseStreamFromFile`, which was not a path sink. This change refuses
private, loopback and reserved addresses for a URL the caller gives, reads an
import file only from `imports/`, adds the stdlib file readers outside
`Sky.Core.File` to the path sinks, proves both fixes at run time in the
`apps-relay` gate, and makes the corpus run of the analysis report zero
findings. It also adds the
`CHANGELOG.md` entry for `sky check --security`, which #528 left out because
the PIV link check read code spans in older entries as broken links.

This change is based on the branch of #528 (`feat/check-security`): the
corpus test and the analysis it changes exist only there. The pull request
targets `main`, because `rust-ci` runs only for a pull request into `main`.
So until #528 merges, its diff also holds #528's commits. Merge it after
#528. If #528 is squash-merged, merge `main` into this branch again before
the merge, and record a new final review.

## Facts

1. `fetch` in `apps/relay/src/Handlers.sky` builds the request from
   `Server.queryParam "url" req`, else from `baseUrl ++ cfg.upstreamPath`
   (the relay's own loopback `/upstream` route). Command:
   `grep -n '^fetch' -A12 apps/relay/src/Handlers.sky`.
2. `sky check --security apps/relay` reports `sky/ssrf` at the
   `Http.defaultRequest` of `fetch` on `feat/check-security`. Command:
   `sky-out/sky check --security apps/relay` on that branch.
3. `Http.publicOnly` refuses private, loopback and reserved addresses for one
   request, after DNS, at connect time. Command:
   `sed -n 207,222p sky-stdlib/Sky/Core/Http.sky`.
4. No gate or test calls `/api/fetch`. The `apps-relay` harness gate calls
   `/health`, `/api/me`, `/api/token` and `/api/limited`. Command:
   `sed -n 1601,2000p rust/crates/xtask/src/harness/bodies.rs | grep -o 'layer2::[a-z_]*(port, "[^"]*"' | sort -u`.
5. The link-check fault is fixed at its root in the PIV kit: anzellai/piv#15
   (`fix: skip inline code spans in the docs link check`, with a test in
   `tests/test_v12.py`) is merged and published to the kit's `dist` branch,
   which `piv/validate` fetches on every run. Command:
   `git -C <piv clone> log --oneline -1 origin/main` and
   `git ls-remote https://github.com/anzellai/piv refs/heads/dist`.
6. `main` has no `## Unreleased` section after the v0.35.2 release. Command:
   `git show origin/main:CHANGELOG.md | grep -n '^## ' | head -2`.
7. `importFromFile` in `apps/relay/src/Handlers.sky` passes the caller's
   `?file=` to `Csv.parseStreamFromFile` unchecked, and
   `Csv.parseStreamFromFile` and `Config.loadFromFile` read a file by its
   path. Command: `grep -n '^importFromFile' -A3 apps/relay/src/Handlers.sky`
   and `grep -nE '^(parseStreamFromFile|loadFromFile) *:' sky-stdlib/Std/Csv.sky sky-stdlib/Std/Config.sky`.
8. The `apps-relay` gate is a T1 harness gate with declared mutations
   (`Expect::Falsifiable`). It runs in `release.yml` and the nightly, not on
   each pull request. Command:
   `grep -n 'name: "apps-relay"' -A8 rust/crates/xtask/src/harness/registry.rs`.

## Design

1. In `fetch`, a `?url=` request gets `Http.publicOnly`. The default target
   (the operator's own `/upstream` on loopback) does not, so it keeps
   working. `App.withPublicEgress` is not used: it would refuse the default
   loopback target too.
2. `importFromFile` resolves the caller's path with
   `File.resolveWithin "imports" path` before `Csv.parseStreamFromFile`. A
   sample file `apps/relay/imports/sample.csv` makes the good path testable.
3. The catalogue of #528 gets `Std.Csv.parseStreamFromFile` and
   `Std.Config.loadFromFile` as `sky/path-traversal` sinks, and the catalogue
   coverage test covers `Std.Csv`.
4. The `apps-relay` gate gets four probes: the default `/api/fetch` is
   served (200, `relay-upstream`); a caller URL to `127.0.0.1` is refused
   (502, `PermissionDenied`); `?file=sample.csv` is read (200, 3 rows); a
   path out of `imports/` is refused (400). Two new mutations prove them:
   `apps-relay.allow-private-fetch` (drop `Http.publicOnly`) and
   `apps-relay.read-any-import-path` (drop `File.resolveWithin`). Its
   expected count goes from 12 to 16, and the proof ledger
   (`docs/coverage/falsifier-proofs.json`) and the coverage ledger are
   regenerated.
5. The corpus test `rust/crates/project/tests/security_corpus.rs` loses its
   one reviewed finding. Its list is now empty, so any finding over
   `examples/` and `apps/` fails it.
6. `CHANGELOG.md` gets a `## Unreleased` section with `### Added` (the
   `sky check --security` text from #528) and `### Fixed` (the relay).
7. No change to the PIV kit here: the root fix is anzellai/piv#15. This
   change proves it on the real file: `piv validate` passes with
   `CHANGELOG.md` changed.

## Risks and rollback

- A client of `/api/fetch?url=` that names a private host now gets a 502
  with `PermissionDenied`. That is the fix. No test or gate does this
  (fact 4).
- The default `/api/fetch` must still reach `/upstream`. Checked by running
  the relay (Tests).
- A client of `/api/import?file=` that names a path outside `imports/` now
  gets a 400. No test or gate did this before.
- The analysis sanitiser for `sky/ssrf` covers the whole definition (any
  `Http.publicOnly` in it), as #528 documents. The runtime probes of the
  gate, not the analysis, guard where `Http.publicOnly` sits.
- The refusal message names the resolved private address. A caller can learn
  that an internal name resolves. Accepted for this test app.
- `/api/fetch?url=` stays an open fetcher of public hosts. That is the
  purpose of this test app.
- Rollback: revert the commit. Nothing stores state.

## Tests

- The `apps-relay` gate with its four new probes, and its falsifier run: the
  two new mutations each turn it red. Command:
  `cd rust && cargo run --release -q -p xtask -- harness --verify-falsifiers --only apps-relay`.
- The corpus test with an empty reviewed list. It fails when the SSRF fix is
  removed (it then reports `("apps/relay", "sky/ssrf", "src/Handlers.sky",
  "Handlers.fetch")`). Command:
  `cd rust && cargo test -p project --test security_corpus`.
- A flow case for the new sink: `Csv.parseStreamFromFile req.body` fires
  `sky/path-traversal`, and `File.resolveWithin` before it does not. Command:
  `cd rust && cargo test -p project --test security_rules csv_file_read_is_a_path_sink`.

## Done criteria

1. `cd rust && cargo test -p project --test security_corpus --test security_rules`
   passes.
2. `cd rust && cargo run -q -p sky -- check --security ../apps/relay` (a
   binary built from the head) exits 0.
3. `cd rust && cargo run --release -q -p xtask -- harness --verify-falsifiers --only apps-relay`
   passes: 16 assertions, and every declared mutation goes red.
4. `cd rust && cargo run --release -q -p xtask -- coverage-ledger --check`
   passes.
5. `python3 -I piv.pyz validate` passes with `CHANGELOG.md` changed, after
   the final review record.
6. Every check of the pull request into `main` is green:
   `gh pr checks <n> -R anzellai/sky`.

## Progress log

- 2026-12-29: the fix, the corpus test change and the changelog entry are
  written. The mutation check and the relay run match the Tests section.
- 2026-12-29: design review round 1: CHANGES (1 blocker, 2 major, 5 minor).
  Fixed: runtime probes and mutations in the `apps-relay` gate (blocker);
  the base and merge order stated (major 1); the import path traversal
  fixed and the Csv and Config file readers made sinks (major 2); the README
  rows, the binary for criterion 2, the accepted risks.
