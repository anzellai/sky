# v0.35.7 fixes: sign-in memory, PubSub outside Sky.Live, Auth conflicts, terminal audit, [E2021]

Type: fix

## Goal

Fix issues #554, #555, #556, #557, #558 and #563, found while building a small
task-board app on v0.35.5, and a Sky.Spa split defect found while measuring
it, in one patch release (v0.35.7). Each fix has a test that fails on the old
code. No Argon2id parameter changes, no breaking change.

## Facts

Measured on main d09b876f4 (Sky 0.35.5), go1.27.5, darwin/arm64 (Apple M1,
16 GB). The measuring scripts and the raw data are in
`docs/perf/runs/signin-memory-20261231/`.

- #554: `Auth.register` with a taken email returns
  `FFI: auth.register: constraint failed: UNIQUE constraint failed:
  users.email (2067)` (`runtime-go/rt/db_auth.go`, `authRegisterBody`).
  `Passkey.finishRegistration` returned `Conflict` for every insert error,
  also a database fault (`auth_passkey.go`).
- #555: `PubSub.publish` returns `Err Unavailable` when no Sky.Live app is
  registered (`live_pubsub_task.go`), so it fails in a Task program, on
  `terminal:tui` / `terminal:cli` / `desktop`, and on a Sky.Spa backend
  (`web:app`), where every API write of the task board returned 500 (200 of
  200 creates in the web:app run of `dbg-webapp.jsonl`).
- #556: with no `Audit.install` the default sink writes JSON lines to
  stdout (`audit_bounds.go`), which a Sky.Tui loop draws on.
- #557: `[E2021]` gives the codec-row message, "a stored row or session
  state", for a codec used only with `Codec.toJson`
  (`rust/crates/project/src/credential_lint.rs`).
- #558: web target, median of 3: 664.5 MB after the load, 16.58 MB per
  signed-in tab. With a forced GC the live heap per tab is 1.21 MB on the
  post-load database (`breakdown-before-web-db.json`). Each Argon2id hash
  allocates 19 MiB on the Go heap (`argon2.IDKey`), and with `GOGC=400` the
  heap goal is five times the live heap including the hashes in flight. An
  idle process does not reach that goal, so it never collects: after a
  12-hash burst the retained heap stays 228 MiB above where it started
  (`TestArgon2BurstGivesItsMemoryBack` with the release turned off). On
  macOS `ps` RSS keeps pages a process has returned; `footprint`'s
  phys_footprint does not, so the measurements give both.
- Found on the way: `sky build --target web:app` of the task board fails
  with `[E1001] Undefined name: SignedIn` in the generated client. A pure
  helper `authenticate` builds `Cmd.perform … SignedIn`, `SignedIn` is
  server-internal and pruned from the client Msg, and the helper stayed in
  the client (`spa_partition.rs`, taint pass).

## Design

- #554: `dbIsUniqueViolation` reads the driver's typed error (pgconn
  SQLSTATE 23505, SQLite `SQLITE_CONSTRAINT_UNIQUE` / `PRIMARYKEY`), never
  the text. `authWriteError` maps it to `Conflict` with a message that
  names no table or SQL; any other error stays `Ffi`. Used by register,
  `Totp.enrol`, recovery codes and `Passkey.finishRegistration`.
- #555: Task-shaped publish also reaches attached TEA loops (each of the
  four loops attaches itself for its run) and the brokers of Sky.Spa
  backends (`Spa_newBroker` registers its broker). With no target it is
  `Ok 0`. It stays `Err Unavailable`, delivering nothing (so a retry
  cannot deliver twice), when `SKY_LIVE_BROKER_URL` names a cross-instance
  broker and no Sky.Live app or Sky.Spa backend runs in the process. A
  Sky.Spa backend built with a baked `--broker` URL registers its own
  broker, so it publishes through it.
- #556: while a terminal loop owns the screen, the default sink writes to
  stderr when stderr is not a terminal, else to a rotated file of the run
  under `<SKY_HOME or ~/.sky>/audit/terminal/` (newest 16 runs). A write
  that fails fails its action, naming the fix. The loop prints the file on
  exit.
- #557: a top-level `name : Codec T` whose every reference is the codec
  argument of `Codec.toJson` / `toValue` / `toXml` is encode-only; its
  fields and the types only it describes do not warn. The codec-row
  message no longer claims "stored row or session state".
- #558: Std.Auth keeps golang.org/x/crypto/argon2 unchanged (the owner's
  decision; a copy that ran in memory outside the Go heap was measured and
  not kept, see Progress log). The gate allows one default hash per CPU,
  within the existing 128 MiB. When the gate empties and no hash starts
  within 500 ms, the runtime runs `debug.FreeOSMemory` (a GC, then the
  free pages go back to the OS), at most once per 2 s
  (`auth_argon2_release.go`). The Argon2id parameters are unchanged.
- #563: `check_let_duplicates` (`hir/src/resolve.rs`, at the start of
  `resolve_let`) walks the `=`, destructure and bind lines of one block in
  source order; a later `=` line, local function or destructure that
  repeats a name is `[E1002]` with both spans, a later bind line may rebind
  (it is visible only below it, and a bind line's `e` sees only the lines
  above, so it reads the way it runs), an annotation line does not count,
  and a destructure pattern that binds a name twice is `[E1003]`. Inner
  scopes may still shadow.
- Split: a top-level def that builds a server-internal constructor (matched
  by identity), and its callers, are tainted, so the client copy drops them
  and the backend keeps them. If `init` calls one, the client dispatches
  the Msg, so it is not server-internal and the client keeps the helper and
  the constructor (`init_calling_a_msg_building_helper_keeps_both_in_the_client`).
  A refusal that names the helper guards `init` / `subscriptions` should
  the two analyses ever disagree.

## Risks and rollback

- The release is a full GC with the world stopped briefly; it runs only
  after the gate has been empty for 500 ms, at most once per 2 s, so a
  steady stream of sign-ins never pays it
  (`TestArgon2ReleaseWaitsForTheBurstToEnd`).
- During a burst the peak stays: up to one 19 MiB hash per CPU is live
  heap, and `GOGC=400` sets the goal from it. Only the after-burst memory
  is cut.
- `PubSub.publish` returning `Ok 0` instead of `Err` changes a program that
  matched the error. The broker-URL case still errs when nothing in the
  process can publish through the broker. Not covered: a broker URL that
  does not dial makes the app fall back to in-process (an existing,
  logged behaviour of `maybeOverrideBroker`), and a publish there is `Ok`.
- #557: the encode-only check does not follow the JSON text. A codec whose
  `Codec.toJson` output is then stored (a `Db.exec` parameter) no longer
  warns; the E2021 doc says to store a digest there.
- #555: the Err case reads `SKY_LIVE_BROKER_URL` (and honours
  `SKY_LIVE_BROKER=inprocess`). A Task program in a deploy whose
  cross-instance delivery comes from `store=redis` alone gets `Ok 0`, as
  it reaches nothing in its own process. A Sky.Spa backend broker is not
  unregistered on `App.stop`; a publish to a stopped one reaches nobody.
- #556: the terminal sink is used whenever a terminal loop runs, also
  when stdout is redirected (`app > out`); the release notes say so.
- Rollback: the PR is squash-merged, so a revert of the squash commit
  removes all of it. To pull out one fix, revert its files (each fix has
  its own files and tests, listed under Tests) in a new patch.

## Tests

- `runtime-go/rt/auth_conflict_test.go` (SQLite and PostgreSQL).
- `runtime-go/rt/live_pubsub_task_test.go`, `live_pubsub_no_echo_test.go`.
- `runtime-go/rt/audit_terminal_test.go`.
- `rust/crates/project/tests/credential_string_lint.rs`
  (`a_codec_that_is_only_encoded_does_not_warn`).
- `runtime-go/rt/auth_argon2_release_test.go` (gate: after a 12-hash
  burst the retained heap is within 24 MiB of where it started; a hash in
  the settle window cancels the release),
  `runtime-go/rt/live_session_memory_test.go` (gate: 160 KiB live heap per
  session of a 200-element page).
- `rust/crates/ty/tests/reject/corpus/let_duplicate_name*.sky` and
  `let_destructure_binds_a_name_twice.sky` (five reject-corpus files),
  `rust/crates/ty/tests/accept/let_rebind_with_bind_lines.sky`, and
  `rust/crates/hir/tests/let_duplicate_name.rs`.
- `rust/crates/project/tests/spa_server_chain.rs`
  (`a_pure_helper_building_a_server_internal_msg_stays_on_the_server`).

## Done criteria

- `go test ./rt/...` in `runtime-go` passes with `SKY_TEST_POSTGRES_DSN` set
  (in CI: the release workflow's Go runtime jobs). It holds the in-repo
  gates of each fix: `TestAuthRegisterTakenEmailIsConflict*`,
  `Test_PubSubPublishTask_*`, `TestAuditTerminal*`,
  `TestArgon2BurstGivesItsMemoryBack`, `TestArgon2ReleaseWaitsForTheBurstToEnd`,
  `TestArgon2GateCapacityFollowsCPUs` and `TestLiveSessionHeapStaysUnderLimit`.
- `cargo test -p project` passes (`credential_string_lint`,
  `spa_server_chain` with
  `a_pure_helper_building_a_server_internal_msg_stays_on_the_server`).
- `cargo test -p sky --test spa_split_flow` passes.
- `cargo test -p ty --test reject --test accept_corpus` and `cargo test -p hir --test let_duplicate_name` pass.
- rust-ci, piv/validate and a dispatched `release.yml` on the branch are
  green on the final head.

The RSS table in `docs/perf/runs/signin-memory-20261231/README.md` is
evidence for the release notes, not a criterion: it needs the comparison
checkout outside this tree and macOS `ps` RSS is noisy.

## Progress log

- 2026-12-31: fixes and tests written; local gates green (see the PR).
  Measured before and after with `measure-sky.sh` and `diag-tabs.sh`.
- 2026-12-31: design review round 1 CHANGES. Taken: done criteria are
  in-repo gates (B1); `GOMEMLIMIT` holds back the Argon2id memory (M1); a
  version gate for the copy (M2); rollback restated for a squash merge
  (M3); a broker-URL Err delivers nothing and the claim is narrowed (M4);
  the PostgreSQL test uses its own schema (m1); the comment on
  password-derived data is narrowed (m2); the E2021 doc says what the
  exemption no longer points at (m3). Found on the way: an intermittent
  `TestAdmission_HookSeesTheLegacySpaSession` (the "damaged" token kept
  its signature about once in 256 seconds, because base64 padding bits do
  not carry data); the test now changes a signature character.
- 2026-12-31: design review round 2 APPROVE. Taken: the #557 limit in the
  doc and Risks, `SKY_LIVE_BROKER=inprocess` gives no Err (test), the
  store=redis and stopped-Spa-backend cases in Risks, the redirected-stdout
  note in the release notes.
- 2026-12-31: the owner chose to keep golang.org/x/crypto/argon2. The
  off-heap copy (`rt/argon2mem`, 157 lines different from x/crypto
  v0.62.0, pinned by an output-equality test, not RFC 9106 vectors) is
  removed, with its `GOMEMLIMIT` reserve and version gate. #558 is now the
  CPU gate plus a release when the gate empties. Measured (median of 3,
  `docs/perf/runs/signin-memory-20261231/`): footprint 1 s after the load
  446 MB on v0.35.5, 622 MB with the gate only, 76 MB with the gate and
  the release, 76 MB with the copy; sign-up p95 851, 835, 842, 795 ms.
  macOS `ps` RSS keeps returned pages, so `phys_footprint` is the figure.
  The branch history moved to `fix/v0.35.6-launch-findings-v3` so that no
  commit holds the copy or a scanner finding.
- 2026-12-31: design review round 3 APPROVE. Taken: a test for a client
  `init` that calls such a helper (the Design said the split refuses it;
  the split keeps both in the client, which is correct, and the Design now
  says so).
- 2026-12-31: main took v0.35.6 for another change (#553), so this
  release is v0.35.7: the branch merges main, the CHANGELOG heading and
  the workspace version say 0.35.7, and the docs that name the release
  say v0.35.7.
- 2026-12-31: design review round 4 APPROVE. Taken: the Argon2id release
  tests set their timing under the lock and stop a timer an earlier test
  armed (`argon2ReleaseForTest`); `TestArgon2`, `Test_PubSubPublishTask`
  and `TestAuditTerminal` join `STRESS_RUN` in
  `scripts/ci/go-test-stress.sh`; `TestAuthWriteErrorMapsAUniqueViolationToConflict`
  covers the mapping the Totp, recovery-code and Passkey writes share; the
  `Err Unavailable` text names a Sky.Spa backend too. Not taken: a Sky.Spa
  backend broker stays registered after `App.stop` (a publish to it
  reaches nobody; the list grows by one per serve/stop cycle, which a
  process does a few times at most).
- 2026-12-31: #563 added to this release (a bug found during it): a name
  defined twice in one `let` block is `[E1002]`. A scan of every `.sky`
  file and doc block in the repository found no existing code that relies
  on it; the CHANGELOG has a Migration note.
- 2026-12-31: design review round 5 CHANGES (blocker): rebinding a name
  with a later bind line ran correctly on v0.35.6 and was refused, which a
  patch must not do. Fixed: a later bind line never counts as a duplicate;
  the case moved to the accept corpus. The Migration note now says exactly
  what fails, `[E1003]` included.
- 2026-12-31: design review round 6 APPROVE. Noted: a second definition
  with no reader above it was not a wrong answer before and is refused now,
  as a duplicate top-level name is; the Migration note says when the old
  code was wrong. Two annotation lines of one name stay unchecked.
