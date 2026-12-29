# Fix the relay SSRF and import path, and add the `sky check --security` changelog entry

Type: fix

`piv` derives `feat` from the diff to `main` until #528 merges, because the
diff holds #528's commits. The records are written for that type.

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
4. Before this change, no gate or test called `/api/fetch`. The `apps-relay` harness gate calls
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
7. Before this change, `importFromFile` in `apps/relay/src/Handlers.sky` passed the caller's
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
   coverage test covers `Std.Csv`. The engine of #528 also follows a stdlib
   function passed bare as a value (`Task.andThen File.readFile`): before,
   that form hid every sink, and the fixed import code uses it.
4. The `apps-relay` gate gets four probes: the default `/api/fetch` is
   served (200, `relay-upstream`); a caller URL to `127.0.0.1` is refused
   (502, `PermissionDenied`); `?file=sample.csv` is read (200, 3 rows, the
   header row counted); a path out of `imports/` is refused (400 with
   `PermissionDenied`, so an unparsable file does not pass for a refusal).
   Three new mutations prove them: `apps-relay.allow-private-fetch` (drop
   `Http.publicOnly`), `apps-relay.read-any-import-path` (read the path as
   given) and `apps-relay.join-import-path` (join the path by text, so only
   the refusal probe can go red). Its
   expected count goes from 12 to 16, and the proof ledger
   (`docs/coverage/falsifier-proofs.json`) and the coverage ledger are
   regenerated.
5. The corpus test also fails on any suppressed finding over `examples/` and
   `apps/`, so a suppression comment cannot hide a finding from it.
6. The corpus test `rust/crates/project/tests/security_corpus.rs` loses its
   one reviewed finding. Its list is now empty, so any finding over
   `examples/` and `apps/` fails it.
7. `CHANGELOG.md` gets a `## Unreleased` section with `### Added` (the
   `sky check --security` text from #528) and `### Fixed` (the relay).
8. No change to the PIV kit here: the root fix is anzellai/piv#15. This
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
  `Http.publicOnly` in it), as #528 documents. On a pull request the corpus
  test guards only that `Http.publicOnly` is in `fetch`, and that the import
  path goes through `File.resolveWithin`. Where they sit is guarded only by
  the runtime probes of the `apps-relay` gate, which run in `release.yml`
  and the nightly (fact 8), not on each pull request.
- The refusal of `?file=` names the resolved path, which shows the server's
  working directory to the caller. Accepted for this test app, as the
  address in the `?url=` refusal is.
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
- A flow case for the new sinks, in both forms:
  `Csv.parseStreamFromFile req.body`, `Task.andThen Csv.parseStreamFromFile`
  and `Task.andThen File.readFile` after tainted data, and
  `Config.loadFromFile req.body`, fire `sky/path-traversal`; after
  `File.resolveWithin` neither the bare nor the lambda form fires. Command:
  `cd rust && cargo test -p project --test security_rules file_readers_are_path_sinks_in_both_forms`.

## Done criteria

1. `cd rust && cargo test -p project --test security_corpus --test security_rules`
   passes.
2. `cd rust && cargo run -q -p sky -- check --security ../apps/relay` (a
   binary built from the head) exits 0.
3. `cd rust && cargo run --release -q -p xtask -- harness --verify-falsifiers --only apps-relay`
   passes: 16 assertions, and each of the five declared mutations goes red.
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
- 2026-12-29: design review round 2: CHANGES (2 blocker, 2 major, 6 minor).
  Fixed: the import refusal probe asserts `PermissionDenied`, and a
  join-by-text mutation proves it alone; the engine follows a bare stdlib
  function passed as a value, with positive and negative flow cases in both
  forms; `Config.loadFromFile` has a flow case; the corpus test refuses
  suppressed findings; the only guards of where the fixes sit, and the path
  in the refusal, are written in Risks; facts 4 and 7 read as the state
  before the change.
- 2026-12-29: design review round 3: APPROVE (0 blocker, 2 major, 8 minor),
  recorded. Fixed in code: a stdlib reader under another name (a top-level
  value or a `let` name) is followed, with a flow case
  (`aliased_file_readers_are_followed`); the corpus test texts no longer
  offer a suppression; the changelog names the import fix and the new sinks;
  the docs list the file readers that are still not sinks. Notes kept here
  so the approved text stays as it is: criterion 3 is run with `--all`
  (`harness --verify-falsifiers --all --only apps-relay`), because without
  it a recorded proof is carried; Tests means the three new mutations, five
  in all; `apps-relay.read-any-import-path` proves that the good path needs
  the `imports/` root, and `join-import-path` proves the refusal; the Goal's
  "stdlib file readers" means the two named in Design 3; the release cost of
  `apps-relay` in `docs/perf/ci-gate-costs.json` is refreshed after its
  first release run.
