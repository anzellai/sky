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
  the batch is tried again.
- `Audit.jsonLines path` appends one JSON object per line to a file (mode
  0600, directories 0700). The file is synced before the event counts as
  written. One process writes one file. When the file is removed or rotated
  away, the next write opens the path again and starts a new chain there.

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

They go to the log `Audit.install` names. Without one, `Std.Auth` writes to
`sky_audit_events` in the database it was given, and the console writes to
the JSON Lines file `.sky/audit/audit.jsonl` (`SKY_AUDIT_PATH` names another
file). A Std.Auth action takes its queue place before it runs, so a full
queue refuses the sign-in or the change (`"audit"` / `"Backpressure"`)
instead of dropping its event, and a sign-in returns its user id only after
the event is written. The runtime does not know which admin called
`Auth.setRole`, so the actor of an account change is `app`: record your own
event with the admin as the actor too.

## Where it runs

On the server. A Sky.Spa client calls it through the backend (`Audit_` is a
server kernel family).
