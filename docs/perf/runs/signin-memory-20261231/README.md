# Sign-in memory of a Sky.Live and a Sky.Spa app (#558), 2026-12-31

Apple M1, 8 cores, 16 GB, macOS. Go 1.27.5. "Before" is sky v0.35.5, "after"
is the v0.35.6 branch. The app is a small task board (Std.Auth sign-up and
sign-in, Std.Db.Store on SQLite, a Std.PubSub topic every session reloads
on). `measure-sky.sh` is the Sky part of the comparison's `measure.sh`: the
same load (50 users at once, each signs up, signs in and makes 20 API
calls), then a fresh process with 20 browser tabs that each sign up through
the page (`live-wasm.mjs`, which adds each tab's wasm and JS heap). RSS is
`ps -o rss`. Every row is the median of 3 runs, except where it says not.

| MB | web before | web after | web after, `GOGC=100` | web:app before | web:app after |
|---|---|---|---|---|---|
| Idle | 25.3 | 25.3 | 27.4 | 25.6 (1 run) | 25.6 |
| Peak during the load | 661.3 | 181.1 | 163.4 | 680.9 (1 run) | 178.1 |
| 1 s after the load | 664.5 | 109.9 | 72.1 | 680.9 (1 run) | 93.8 |
| 15 s after the load | 664.5 | 90.9 | 53.1 | 680.9 (1 run) | 74.8 |
| With 20 signed-in tabs | 356.7 | 193.0 | 154.2 | 145.9 (5 tabs, 1 run) | 63.1 |
| Added per tab | 16.58 | 8.37 | 6.31 | 24.13 (5 tabs, 1 run) | 1.87 |
| Browser wasm memory per tab | - | - | - | 20.0 (5 tabs, 1 run) | 14.3 |
| Failed requests (all runs) | 0 | 0 | 0 | 200 | 0 |

web:app before: v0.35.5 did not build the app for `web:app` (a split
defect, fixed in v0.35.6), so the "before" column builds a copy with the
shared sign-in helper written into each arm, and every API write failed
(`PubSub.publish` had no Sky.Live app, #555), so its tabs never saw a write.
Its 20-tab runs timed out on the sign-up click and only one 5-tab run
completed (`dbg-webapp.*`).

## Where a tab's memory goes (web)

`diag-tabs.sh` runs the app in development mode with the leak probe, on the
database the load left (101 tasks on the board), opens 20 tabs, and reads
the live heap after a forced GC and the heap profile (`GODEBUG=memprofilerate=1`
in `breakdown-after2-web-db-exact.json`, so every allocation is counted).
Live heap per signed-in tab, after the fix:

| Part | MB per tab |
|---|---|
| Session model (the tasks list, the user) | 0.02 |
| Kept view tree (`prevTree`, the VNodes and their attributes) | 0.82 |
| Kept rendered HTML (`lastComputedBody` / `lastShippedBody`, one shared string) | 0.33 |
| SSE and connection buffers (bufio, not goroutine stacks) | 0.04 |
| Session store copy (the memory store keeps the session itself) | 0.00 |
| Other | 0.01 |
| Live heap per tab | 1.21 |

The live heap per tab is the same before and after (1.21 MB, see
`breakdown-before-web-db.json`). What changed is the rest of the RSS. Each
Argon2id hash (19 MiB) was on the Go heap, so the GC goal was the live heap
plus every hash in flight, times five (`GOGC=400`), and an idle process does
not reach its goal to collect it: 20 sign-ups held 18 MB of RSS per tab with
1.21 MB live (`breakdown-before-web-db.json`). Now a hash runs in memory
outside the Go heap, and that memory is unmapped as the hashes finish. What
is left above the live heap is GC headroom (`GOGC=400`; `GOGC=100` takes the
per-tab figure from 8.37 to 6.31 MB) and freed pages that macOS keeps in a
process's RSS until it needs them.
