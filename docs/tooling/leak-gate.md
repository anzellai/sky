# The memory and CPU leak gate (`xtask leak-gate`)

The leak gate builds six small Sky apps, drives each one through many sessions
with traffic and reconnects, and then checks that the process returns to where
it started: the same goroutines, the same open files, a live heap that stops
growing, and an idle CPU near zero.

```bash
cd rust
cargo run --release -p xtask -- leak-gate                       # short profile, all six apps
cargo run --release -p xtask -- leak-gate --profile release     # more cycles
cargo run --release -p xtask -- leak-gate --profile soak        # the nightly soak
cargo run --release -p xtask -- leak-gate --only live,stream    # some apps only
cargo run --release -p xtask -- harness --only leak-idle        # the short form as a harness gate
```

Build the compiler first (`./scripts/build.sh`): the gate builds the apps with
`sky-out/sky`, and the runtime it measures is the one embedded in that binary.

## The apps

The apps are under `tests/leak/`. They are not `examples/` members.

| App | Shape | One session does |
|---|---|---|
| `live` | Sky.Live, a `Sub.every` ticker per session | page, SSE open, 3 clicks, SSE drop, SSE resume, 1 click, close |
| `spa` | Sky.Spa backend (`--target web:app`), a Std.Breaker port call | first paint (a new signed session), 3 RPCs, each with an outbound HTTP call |
| `api` | Sky.Http.Server JSON API, a Std.Sync counter | 4 requests on new connections, one of them a 404 |
| `stream` | WebSocket and SSE on Sky.Http.Server | WebSocket echo and clean close, WebSocket dropped with no close frame, SSE dropped mid-stream |
| `worker` | a Task worker on a bounded Std.Sync queue | 4 jobs, each a `Task.parallelN` fan-out under `Task.timeout` |
| `cache-pubsub` | Sky.Live, Std.Cache and `Cmd.publish` / `Sub.subscribeTopic` | every session's SSE open at once, 3 clicks each (each click churns the cache and fans out to every open session), half the streams resume, all drop |

A round is one warm-up round, then a number of measured rounds of a number of
sessions. Sky.Live apps run with `SKY_LIVE_TTL=2s`, so a closed session expires
and is reaped a few seconds after its round.

## What it checks

After each round the gate waits for the sessions to expire, asks the app for a
forced garbage collection, and reads the open file descriptors from the OS
(`/proc/<pid>/fd` on Linux, `lsof` on macOS). After the last round it reads the
process CPU time from the OS (`/proc/<pid>/stat` on Linux, `ps` on macOS) at the
start and the end of an idle window in which it sends nothing.

Five assertions per app, 30 in all, whatever the profile:

1. Every request of every round answered as expected.
2. Goroutines after every round are at most the baseline plus 3.
3. Open file descriptors after every round are at most the baseline plus 3.
4. The live heap after the last round is at most the baseline plus 1 MiB, or
   plus 3% of the baseline when that is larger (`heap_slack`).
5. Idle CPU over the window is at most 2% of one core.

Before the warm-up round the gate fills the two fixed-size telemetry rings
with the app's own kind of request, until the probe reports them full:

* the telemetry log ring (`telemetry.NewStore`, 10,000 entries);
* the telemetry span ring (1,000 spans).

The baseline is taken after the warm-up round, so the full rings are in it, and
so is state that is made once and then reused: the HTTP client's idle
connection pool, the cache's bounded map, the topic broker. What the heap slack
still covers is named in `HEAP_SLACK_BYTES` and `heap_slack`
(`rust/crates/xtask/src/leak_gate.rs`): the per-route metric series, the
Std.Cache LRU of `cache-pubsub` (64 entries), the HTTP client pool of `spa`,
and allocator noise. Without the ring fill the heap grew by about 0.2 MiB a
round in `live` as the log ring filled, which looks the same as a leak.

A tolerance is never raised to make a leak pass. A leak the gate finds is fixed
at its root, with a Go regression test.

## The leak probe

The gate reads goroutines and the heap from `/_sky/leak-probe`
(`runtime-go/rt/leak_probe.go`). It runs `runtime.GC` twice and
`debug.FreeOSMemory`, then answers the goroutine count and the live heap as
JSON, with the fill of the two telemetry rings. `?stacks=1` adds the goroutine
dump; the gate writes it to `$TMPDIR/sky-leak-gate-<app>-stacks.txt` when the
goroutine assertion fails. `?heap=1` adds the heap profile; the gate keeps the
baseline and last-round profiles in `$TMPDIR/sky-leak-gate-<app>-heap-*.txt`.

The probe is test-only:

* It is mounted only when `SKY_LEAK_PROBE_TOKEN` holds a token of at least 32
  bytes. There is no `sky.toml` key and no builder.
* It is never mounted in production (`ENV` / `SKY_ENV` not a development
  spelling), whatever the variable says, and it answers 404 if the process turns
  production on after it is mounted.
* Every request must send `Authorization: Bearer <token>`. A wrong or missing
  token gets 401.

`runtime-go/rt/leak_probe_test.go` proves each rule, and that the probe is
absent by default.

## Profiles and where they run

| Profile | Measured rounds | Sessions per round | Idle window | Where |
|---|---|---|---|---|
| `short` | 3 | 15 | 10 s | per commit: the `leak-gate` job in `rust-ci.yml`, a need of `ci-green` (the harness gate `leak-idle`) |
| `release` | 8 | 30 | 20 s | the release workflow's `gate-leak` job, a need of `release:` |
| `soak` | 40 | 50 | 60 s | the nightly `leak-soak` job |

`rust/crates/xtask/tests/workflows_parse.rs` fails the build if one of the three
leaves its fan-in.

## Measured baselines

The `release` profile on the dev host (macOS, arm64), 2026-11-30, after the
fixes below. The heap is the live heap after a forced GC, with both rings full.

| App | Goroutines | Open fds | Heap baseline | Heap last round | Idle CPU over 20 s |
|---|---|---|---|---|---|
| `live` | 7 | 7 | 9.33 MiB | 9.38 MiB | 0.01 s |
| `spa` | 9 | 9 | 9.39 MiB | 9.39 MiB | 0.00 s |
| `api` | 6 | 7 | 9.06 MiB | 9.06 MiB | 0.00 s |
| `stream` | 6 | 7 | 9.39 MiB | 9.40 MiB | 0.00 s |
| `worker` | 7 | 7 | 9.09 MiB | 9.15 MiB | 0.00 s |
| `cache-pubsub` | 7 | 7 | 9.25 MiB | 9.31 MiB | 0.00 s |

Goroutines and fds were the same after every round as at the baseline.

## Falsifiers

`leak-idle` is registered with the gate harness and declares two mutations,
proven by `harness --verify-falsifiers --only leak-idle`:

* `leak-idle.leak-a-goroutine-per-session` starts a task that never ends in
  each `live` session's `init`. The goroutine assertion goes red.
* `leak-idle.spin-when-idle` starts a second `worker` loop that never blocks.
  The idle CPU assertion goes red.

## Leaks it found

* **A session with a `Sub.every` never expired.** Each tick persisted the
  session through the store's `Set`, which slid the TTL. A closed tab kept its
  Model, its ticker goroutine and its SSE relay goroutine for the life of the
  process, and the tickers of all closed tabs kept the CPU busy (measured: two
  goroutines per closed session, 10% of a core idle after 60 sessions). A model
  change the server makes on its own (a tick, a topic or source message, a
  `Cmd.perform` result) now keeps `lastSeen` (`persistSessionQuiet`). Test:
  `runtime-go/rt/live_quiet_write_test.go`.
* **An expired session stayed up to a minute.** The session reap ran every
  60 s whatever the TTL. It now runs every half TTL for a TTL under two minutes
  (`cleanupIntervalFor`). Test: `runtime-go/rt/live_store_reap_interval_test.go`.
