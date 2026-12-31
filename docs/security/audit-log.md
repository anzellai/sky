# `Std.Audit`: a tamper-evident audit trail

An audit trail says who did what, to what, when, from where, and with what
outcome. PCI DSS 10.2 and SOC 2 CC7.2 ask for one. Telemetry is not an audit
trail: it is sampled, and it is redacted. `Std.Audit` (v0.34.0) writes typed
audit events that are never sampled and never dropped, into a hash chain
that shows a change, a removal or a reordering.

```elm
import Std.Audit as Audit exposing (Outcome(..), Pressure(..))

auditLog : Task Error Audit.Log
auditLog =
    Audit.config (Audit.store db)
        |> Audit.withSink (Audit.jsonLines "/var/log/app/audit.jsonl")
        |> Audit.withPressure "payment.*" Wait
        |> Audit.open

voidInvoice : Audit.Log -> Request -> User -> String -> Task Error ()
voidInvoice log req user id =
    let
        _ <- Audit.event user.email "invoice.void" ("invoice:" ++ id) Success
                |> Audit.withSource (Server.clientIp req)
                |> Audit.record log
    in
    Invoices.void id
```

Open the log once, at the top level, and share it: a top-level binding with
no parameters runs once (`log = Task.run auditLog`). Then call
`Audit.install log` once, so the events the runtime writes itself go to the
same log (see below).

## The event

| Field | Meaning |
|---|---|
| `actor` | Who acted: a user id, an email, `app`. Must not be empty. |
| `action` | What was done, as a dotted name: `invoice.void`, `auth.signIn`. Must not be empty. |
| `target` | What it was done to: `invoice:42`, `user:7`. |
| `outcome` | `Success`, `Failure` (allowed, but it did not complete) or `Denied` (refused by a rule: a role, a limit, a wrong password). |
| `source` | Where the request came from: `Server.clientIp req`, a job name. |
| `requestId` | The request id. Empty means the id of the request the record runs in, which is the trace id the logs and the console show. |
| `detail` | Extra text as key and value pairs (`Audit.withDetail "reason" "duplicate"`), at most 64. |
| time | Set by the runtime when the event is recorded, in Unix milliseconds. The caller cannot set it. |

A field over 4096 bytes is refused with `InvalidInput`, not cut. Text that is
not valid UTF-8 is made valid before the event is hashed.

## Sinks

- `Audit.store db` appends to the table `sky_audit_events` in a SQLite or
  PostgreSQL database. The table is created on first use. Several replicas
  on one database share one chain: on PostgreSQL a transaction-scoped
  advisory lock puts their writes in order, and on SQLite the primary key on
  the sequence number refuses a second writer that read the same head, and
  the batch is tried again. The table keeps 400 days of events (v0.34.2):
  a background task deletes older rows in batches of 500, each in one short
  transaction, and moves a checkpoint (table `sky_audit_checkpoint`: the
  sequence number and hash of the last deleted event, signed with HMAC-SHA256
  under the sink's key, or SHA-256 without one). `verify` starts from the
  checkpoint, so the rows that stay still verify, and a changed checkpoint
  or a row cut after it is found. `Audit.withRetention days` keeps another
  number of days and `Audit.keepForever` deletes nothing;
  `SKY_AUDIT_RETENTION_DAYS` applies when the code sets neither. One table
  has one pruner and one checkpoint, so every store log on one database must
  have the same retention and key (`Audit.open` refuses another with
  `InvalidSetting`). A role that may not create `sky_audit_checkpoint` prunes
  nothing (pruning without a checkpoint would break `verify`) and the log
  says once how to create it.
- `Audit.jsonLines path` appends one JSON object per line to a file (mode
  0600, directories 0700). The file is synced before the event counts as
  written. One process writes one file. It rotates at 64 MB and keeps 5
  older files (v0.34.2): `path` moves to `path.1`, `path.1` to `path.2`, and
  the oldest beyond the limit is deleted, so the disk holds at most about six
  times the cap. The chain runs on across the files, and `verify` reads the
  kept files oldest first, then `path`. `Audit.withRotation mb files` sets
  other limits; `SKY_AUDIT_MAX_MB` and `SKY_AUDIT_KEEP` apply when the code
  sets none. When the file is removed, the next write opens the path again
  and starts a new chain there; when an outside rotator moves it to
  `path.1`, the chain continues in the new file. A rotation moves the older
  files up first, so only a successful move replaces the oldest kept file;
  a rotation that fails (a rename refused) is logged, the event is written
  to the current file, and a later write tries again without deleting a
  kept file: it moves only the files below the lowest missing number, so a
  gap left part way is filled from below, and `verify` lists every kept
  file, gaps or not. `SKY_AUDIT_MAX_MB` (1 to 1048576) and `SKY_AUDIT_KEEP` (1 to
  1000) outside their bounds are an `InvalidSetting` naming the variable.
  `withRetention` or `keepForever` on a file, and `withRotation` on a store,
  are refused when the log opens.

A log can have several sinks (`Audit.withSink`). `record` returns when every
sink has the event. Each sink keeps its own chain.

## The chain

Each event holds its sequence number in the sink and the hash of the event
before it. Its own hash covers every field, the time, the sequence number
and that link, written as canonical JSON. The first event links to 64 zeros.
`Audit.verify sink` reads the whole chain and returns `Intact count head`, or
`Broken seq reason` for the first event that does not check:

- a changed field: "the hash does not match the event's content",
- a removed or inserted event, or two events in another order: "expected
  event N, found event M", or "the previous-hash field does not match".

Two limits, and what to do about them:

- A person who can write the table can also compute a new chain. Give the
  sink a key, `Audit.store db |> Audit.withKey key` (a `Secret` of 32 bytes
  or more), and the hash is HMAC-SHA256 under that key. A new chain made
  without the key does not verify. Keep the key out of the database.
- Events cut from the end leave a shorter chain that still verifies. Keep
  the `head` that `verify` returns somewhere else (a ticket, another system,
  a daily report). A later `verify` must show that head at the same count.

## Back-pressure: an action never goes ahead without its event

A log has one writer and a bounded queue (1024 events, `Audit.withQueue n`).
The writer takes everything that is queued as one batch: one transaction for
a store sink, one write and one sync for a file. `record` waits until every
sink has written the event.

When the queue is full, the action's `Pressure` decides:

- `FailAfter ms` waits at most `ms` milliseconds for room, then `record`
  fails with `Unavailable` and the domain failure `"audit"` /
  `"Backpressure"` (retryable, attributes `action` and `waitedMs`).
  `Audit.isBackpressure` recognises it. The default is `FailAfter 2000`.
- `Wait` waits for room without a bound.

`Audit.withPressure "invoice.void" Wait` sets one action,
`Audit.withPressure "payment.*" (FailAfter 100)` every action with that
prefix, and `Audit.withDefaultPressure` the rest. An exact name wins over a
prefix, and a longer prefix over a shorter one.

A sink that fails to write fails `record` with `"audit"` / `"SinkFailed"`.
Record the event before you report the action as done, and treat an `Err`
from `record` as a reason not to go ahead. No event is ever dropped: it is
written, or the caller gets an `Err`.

The load test (`runtime-go/rt/audit_test.go`,
`TestAuditNoEventLostUnderBackpressure`) runs 32 writers against a slow sink
and a queue of 4. Every record is written or refused with `Backpressure`,
and the number of `Ok` answers equals the number of events in each sink,
whose chains verify.

## The runtime's own events

The runtime writes these events itself:

| Action | Written by | Actor | Target |
|---|---|---|---|
| `auth.signIn` | `Auth.login`, `Auth.loginWith` (`Success`, or `Denied` for a wrong password, a locked account or too many attempts) | the email | `user:<id>` |
| `auth.signOut` | `Auth.signOut` | `user:<id>` | `user:<id>` |
| `auth.register` | `Auth.register` | the email | `user:<id>` |
| `auth.roleChange`, `auth.revoke`, `auth.disable`, `auth.enable` | `Auth.setRole`, `revokeUser`, `disableUser`, `enableUser` | `app` | `user:<id>` |
| `auth.totp.*`, `auth.passkey.*`, `auth.recovery.*` | every second-factor change and use (`Std.Auth.Totp`, `Std.Auth.Passkey`) | `user:<id>` | `user:<id>` |
| `console.*` | every Sky Console sign-in, sign-out and action ([observability.md](../observability.md#sky-console-access-roles-and-audit)) | the console identity | the console path |

They go to the log `Audit.install` names. Without one (v0.34.2), they go to
stdout, one JSON line per event, in one chain per process:

```json
{"level":"info","msg":"audit","event":"audit","seq":7,"time":1765600000000,"actor":"anonymous","action":"console.signIn","target":"/_sky/console/login","outcome":"denied","source":"203.0.113.9","requestId":"…","detail":[["method","token"]],"prev":"…","hash":"…"}
```

No file and no table is written by default, so the disk use of an app that
installs no log does not grow with its traffic. A platform that keeps
stdout (Cloud Logging, CloudWatch, a log shipper) keeps the events. For a
retention a regulator asks for, ship stdout to durable storage, or install
a log with `Audit.store db` (400 days by default). `SKY_AUDIT_PATH` sends
the events to a rotated JSON Lines file instead of stdout. v0.34.0 wrote
them to `sky_audit_events` in the database Std.Auth was given and to
`.sky/audit/audit.jsonl`; see [the migration notes](../migration/v0.34.md).

**Terminal apps** (v0.35.6). A Sky.Tui or Sky.Cli loop (`--target
terminal:tui` / `terminal:cli`) draws on the terminal that stdout is, so a
JSON line there is drawn over the UI. While such a loop runs, the default
log writes the runtime's own events to stderr when stderr is redirected
(`./app 2>>audit.jsonl`), one chained line per event as on stdout. When
stderr is a terminal too, it writes them to a file of the run's own,
`<SKY_HOME or ~/.sky>/audit/terminal/<program>-<start ms>-<pid>.jsonl`,
with the rotation of every audit file (`SKY_AUDIT_MAX_MB` /
`SKY_AUDIT_KEEP`); the newest 16 runs of a program keep their files. The
guarantees are the same: an event is written before its action counts as
done, nothing is sampled or dropped, and an event that cannot be written
fails its action with an error that names the fix. When the loop gives the
screen back it prints one line on stderr that names the file
(`audit events: …`). `SKY_AUDIT_PATH` and `Audit.install` choose the place
as before. A Task program with no loop keeps stdout.

**Merged repeats.** An anonymous client can repeat a refused sign-in as
often as it likes. So a refused `console.signIn`, `auth.signIn`,
`auth.passkey.signIn`, `auth.totp.verify` or `auth.recovery.use` that
carries a client address is merged per account and address (an IPv6 client
by its /64): the first in a minute is written at once, the rest are counted,
and one event with the account and target and the details `count` and
`merged` is written when the minute ends. One address writes events for at
most 5 accounts a minute. Its refusals for further accounts are one event a
minute with the actor `multiple` and the details `count`, `accounts` and
`sample` (the first ten accounts); `accounts` counts up to 64 and then
reads `>=64`.

**Named accounts.** What is guaranteed differs by where the refusal comes
from. **Std.Auth names every account past 5 failures in its limit window.**
A refused `auth.signIn` whose account has more than 5 failed sign-ins in
Std.Auth's limit window (Std.Auth's own exact count in `sky_auth_attempts`,
the count its limit check reads, shared by every replica) is its own named
event, merged per account per minute: never part of `multiple`, and not
subject to the per-address limit, however many decoys or addresses an
attacker uses. A sign-in that Std.Auth refuses at a per-address limit
checks no password, so it counts toward that address only, not toward the
account's failures. The account key is the email as the limit counts it
(trimmed, lower case), so every spelling of one email is one key and, when
it names no account, one tag. A named event merged from several addresses
lists them in the detail `sources` (up to 10 client addresses, an IPv6
client by its /64) and counts the refusals from other addresses in
`other_sources`. **The Sky Console counts the rest.** It has no account table,
so its refused sign-ins follow only the per-address rule above: up to 5
accounts per address are named, and the others are counted in `multiple`
with a sample. Sky Console page views, API reads and the
console's own polling (`console.view`, `console.api.read`, `console.Tick`)
are merged per session per five minutes. Merging happens before any sink,
so it applies to stdout, a file and a table alike. The maps that count are
bounded (4096 keys each; an evicted key's count is written by a background
task).

**Not merged.** A refusal with no client address is not merged by address:
`Auth.login` (it takes no address), a TOTP or recovery code check and a
passkey sign-in each write one event per refusal, until a Std.Auth account
passes 5 failures in its limit window (then its refusals are its named
event, merged per account per minute). An installed store grows at that rate, so
pass the client address (`Auth.loginWith` with `Auth.fromClient`) where you
can.

**Account names.** A refused `auth.signIn` names the account as typed only
when an account with that email exists (the login's own lookup decides;
a refusal by the attempt limit looks the email up once, the same for a
known and an unknown email). Any other typed text is recorded as
`unknown:` and 16 hex digits: an HMAC-SHA256 of it under a random key of the
process, taken over the email as Std.Auth's limit counts it (trimmed, lower
case), so every spelling of the same text gives the same tag within one
process (repeats can be counted) and a password typed into the email field is not written. Tags
differ after a restart.

**Fail closed.** A merged event counts as written only when the last write
for its key was confirmed and the log's last write succeeded. Until then
every event is written, so when the sink cannot write, every audited action
is refused until a write succeeds. A failed write puts its window and count
back.

**Shutdown.** At a graceful shutdown the audit hook stops all merging (every
later event is written on its own) and writes the counts so far; the counts
are written once more just before the stores close. Each of these waits
only for what is left of the shutdown budget: when the sink stalls, the
counts it could not see written are logged (action, actor, source, count)
and the shutdown goes on.

**Retries.** A merged event whose write fails is put back and tried again
on a later tick, up to 3 failures in a row (counted per key, so new
refusals do not reset it); then its action, actor, source and count are
logged (`audit.merged_not_written`). Once shutdown has started a failed
merged write is logged at once, never put back.

**Tamper evidence.** Only `Audit.withKey` makes a chain tamper-evident
against someone who can rewrite it: without a key the hashes are plain
SHA-256, and so is the signature of a pruned table's checkpoint, which anyone
who can write the table can recompute. The stdout chain of the runtime's own
events has no key; its evidence is the log store you ship stdout to.
`verify` of a rotated file cannot see that the oldest rotated files were
removed (the files carry no checkpoint): keep the head hash `verify`
returns, and an older copy, somewhere else.

**Stdout.** The audit lines and the app's log lines are written whole, one
at a time, under one lock, so they never interleave on a pipe. A reader
that stops reading stdout blocks the writers, as it blocks all logging.

A Std.Auth action takes its queue place before it runs, so a full
queue refuses the sign-in or the change (`"audit"` / `"Backpressure"`)
instead of dropping its event, and a sign-in returns its user id only after
the event is written. The runtime does not know which admin called
`Auth.setRole`, so the actor of an account change is `app`: record your own
event with the admin as the actor too.

## Where it runs

On the server. A Sky.Spa client calls it through the backend (`Audit_` is a
server kernel family).
