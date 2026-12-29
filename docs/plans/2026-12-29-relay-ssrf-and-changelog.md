# Fix the relay SSRF and add the `sky check --security` changelog entry

Type: fix

## Goal

`sky check --security` (#528) found one real fault in this repository:
`apps/relay` `/api/fetch?url=` fetches the URL a caller names, with private
addresses allowed (SSRF). This change refuses private, loopback and reserved
addresses for a URL the caller gives, keeps the default target working, and
makes the corpus run of the analysis report zero findings. It also adds the
`CHANGELOG.md` entry for `sky check --security`, which #528 left out because
the PIV link check read code spans in older entries as broken links.

This change is based on the branch of #528 (`feat/check-security`): the
corpus test it changes exists only there. Merge it after #528.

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
   `grep -n '^## ' CHANGELOG.md | head -2`.

## Design

1. In `fetch`, a `?url=` request gets `Http.publicOnly`. The default target
   (the operator's own `/upstream` on loopback) does not, so it keeps
   working. `App.withPublicEgress` is not used: it would refuse the default
   loopback target too.
2. The corpus test `rust/crates/project/tests/security_corpus.rs` loses its
   one reviewed finding. Its list is now empty, so any finding over
   `examples/` and `apps/` fails it.
3. `CHANGELOG.md` gets a `## Unreleased` section with `### Added` (the
   `sky check --security` text from #528) and `### Fixed` (the relay).
4. No change to the PIV kit here: the root fix is anzellai/piv#15. This
   change proves it on the real file: `piv validate` passes with
   `CHANGELOG.md` changed.

## Risks and rollback

- A client of `/api/fetch?url=` that names a private host now gets a 502
  with `PermissionDenied`. That is the fix. No test or gate does this
  (fact 4).
- The default `/api/fetch` must still reach `/upstream`. Checked by running
  the relay (Tests).
- Rollback: revert the commit. Nothing stores state.

## Tests

- The corpus test with an empty reviewed list fails when the fix is
  removed: with `|> Http.publicOnly` deleted it reports
  `("apps/relay", "sky/ssrf", "src/Handlers.sky", "Handlers.fetch")`.
  Command: `cd rust && cargo test -p project --test security_corpus`.
- A run of the built relay: `GET /api/fetch` gives 200 from `/upstream`;
  `GET /api/fetch?url=http://127.0.0.1:<port>/upstream` and
  `?url=http://10.0.0.1/` give 502 with `PermissionDenied … public-only
  policy`.
- `apps/relay` still type-checks and builds (`sky check src/Main.sky`), and
  the `apps-relay` harness gate passes.

## Done criteria

1. `cd rust && cargo test -p project --test security_corpus` passes with an
   empty reviewed list.
2. `sky-out/sky check --security apps/relay` exits 0.
3. `cd rust && cargo run --release -q -p xtask -- harness --only apps-relay`
   passes.
4. `python3 -I piv.pyz validate` passes with `CHANGELOG.md` changed.
5. Every check of the pull request is green: `gh pr checks <n> -R anzellai/sky`.

## Progress log

- 2026-12-29: the fix, the corpus test change and the changelog entry are
  written. The mutation check and the relay run match the Tests section.
