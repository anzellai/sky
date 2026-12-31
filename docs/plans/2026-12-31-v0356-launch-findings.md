# v0.35.6 fixes: sign-in memory, PubSub outside Sky.Live, Auth conflicts, terminal audit, [E2021]

Type: fix

## Goal

Fix issues #554, #555, #556, #557 and #558, found while building a small
task-board app on v0.35.5, and a Sky.Spa split defect found while measuring
it, in one patch release (v0.35.6). Each fix has a test that fails on the old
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
  heap goal is five times the live heap including the hashes in flight.
  `go test -run TestArgon2BurstDoesNotGrowTheGoHeap` with the old KDF: 12
  hashes grow `HeapSys` by 240 MiB.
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
  `Ok 0`. It stays `Err Unavailable` when `SKY_LIVE_BROKER_URL` names a
  cross-instance broker and nothing in the process can publish through it.
- #556: while a terminal loop owns the screen, the default sink writes to
  stderr when stderr is not a terminal, else to a rotated file of the run
  under `<SKY_HOME or ~/.sky>/audit/terminal/` (newest 16 runs). A write
  that fails fails its action, naming the fix. The loop prints the file on
  exit.
- #557: a top-level `name : Codec T` whose every reference is the codec
  argument of `Codec.toJson` / `toValue` / `toXml` is encode-only; its
  fields and the types only it describes do not warn. The codec-row
  message no longer claims "stored row or session state".
- #558: `rt/argon2mem` is x/crypto's Argon2id (v0.62.0, assembly included)
  with `IDKeyInto`, which runs in caller memory. `rt` maps that memory
  outside the Go heap (anonymous mmap on unix, heap elsewhere), unmaps a
  finished region at once beyond one, and the last after 2 s idle. The
  gate allows one default hash per CPU, within the existing 128 MiB.
- Split: a top-level def that builds a server-internal constructor (matched
  by identity), and its callers, are tainted, so the client copy drops them
  and the backend keeps them. If `init` or `subscriptions` calls one, the
  split stops with an error naming it.

## Risks and rollback

- The fork must give the same key as x/crypto. A test compares 60 random
  parameter sets in reused dirty memory and pins one vector; a hash from
  v0.35.5 verifies.
- mmap failure falls back to the heap, so a hash never fails for want of a
  mapping.
- `PubSub.publish` returning `Ok 0` instead of `Err` changes a program that
  matched the error; the broker-URL case still errs, so a cross-instance
  publish is never silently dropped.
- Rollback: revert the commit of the fix; each fix is its own commit.

## Tests

- `runtime-go/rt/auth_conflict_test.go` (SQLite and PostgreSQL).
- `runtime-go/rt/live_pubsub_task_test.go`, `live_pubsub_no_echo_test.go`.
- `runtime-go/rt/audit_terminal_test.go`.
- `rust/crates/project/tests/credential_string_lint.rs`
  (`a_codec_that_is_only_encoded_does_not_warn`).
- `runtime-go/rt/argon2mem/argon2mem_test.go`,
  `runtime-go/rt/auth_argon2_memory_test.go` (gate: 16 MiB heap growth for
  12 hashes, regions unmapped), `runtime-go/rt/live_session_memory_test.go`
  (gate: 160 KiB live heap per session of a 200-element page).
- `rust/crates/project/tests/spa_server_chain.rs`
  (`a_pure_helper_building_a_server_internal_msg_stays_on_the_server`).

## Done criteria

- `go test ./rt/...` in `runtime-go` passes with `SKY_TEST_POSTGRES_DSN` set.
- `cargo test -p project` passes.
- `cargo test -p sky --test spa_split_flow` passes.
- `sky build --target web:app src/Main.sky` of the task board succeeds.
- `measure-sky.sh` (median of 3) after the change: web after-load RSS under
  150 MB, web:app 0 failed requests and all 20 tabs see the write
  (`after2-*.summary.json`).
- rust-ci, piv/validate and a dispatched `release.yml` on the branch are
  green on the final head.

## Progress log

- 2026-12-31: fixes and tests written; local gates green (see the PR).
  Measured before and after with `measure-sky.sh` and `diag-tabs.sh`.
