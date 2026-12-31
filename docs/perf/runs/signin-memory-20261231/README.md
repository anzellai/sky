# Sign-in memory of a Sky.Live and a Sky.Spa app (#558), 2026-12-31

Apple M1, 8 cores, 16 GB, macOS. Go 1.27.5. The app is a small task board
(Std.Auth sign-up and sign-in, Std.Db.Store on SQLite, a Std.PubSub topic
every session reloads on). `measure-sky.sh` is the Sky part of the
comparison's `measure.sh`: the same load (50 users at once, each signs up,
signs in and makes 20 API calls), then a fresh process with 20 browser tabs
that each sign up through the page (`live-wasm.mjs`, which adds each tab's
wasm and JS heap). Every number is the median of 3 runs.

Two memory figures. `ps` RSS on macOS keeps the pages a process has given
back to the OS (`MADV_FREE_REUSABLE`) until the system needs them, so it
does not fall when Go returns memory. The kernel's `phys_footprint`
(`footprint -p`) does fall, and is what a Linux RSS shows after the same
return. Both are given.

The variants, web target (`fp-*-web.*`):

- **v0.35.5**: the release before.
- **gate only**: one default Argon2id hash per CPU (within 128 MiB), stock
  golang.org/x/crypto/argon2.
- **gate + release (shipped in v0.35.7)**: the gate, and when the gate
  empties for 500 ms the runtime runs `debug.FreeOSMemory`.
- **off-heap copy (measured, not kept)**: a copy of x/crypto's argon2
  (v0.62.0) that ran in caller memory, mapped outside the Go heap and
  unmapped as hashes finished. The owner chose to keep the stock library.

| MB | v0.35.5 | gate only | gate + release | off-heap copy |
|---|---|---|---|---|
| Peak RSS during the load | 664.2 | 659.5 | 681.3 | 183.4 |
| RSS 1 s after the load | 667.5 | 661.1 | 681.5 | 98.7 |
| Footprint 1 s after the load | 446 | 622 | 76 | 76 |
| Footprint 15 s after the load | 75 | 592 | 76 | 57 |
| Footprint with 20 signed-in tabs | 343 | 370 | 73 | 181 |
| Footprint added per tab | 16.6 | 17.95 | 3.1 | 8.5 |
| RSS added per tab | 16.82 | 18.17 | 18.14 | 8.7 |
| Sign-up p95 under the load (ms) | 851 | 835 | 842 | 795 |
| Failed requests | 0 | 0 | 0 | 0 |

The same app as `web:app` (`fp-a2-webapp.*` shipped, `fp-b-webapp.*`
off-heap copy): footprint 70 / 74 MB 1 s after the load, 32 / 45 MB with 20
tabs (1.1 / 1.75 MB per tab), peak RSS 678.7 / 180.3 MB, sign-up p95 831 /
859 ms, 0 failed requests, 14.3 MB of wasm memory in each browser tab. On
v0.35.5 the app did not build for `web:app` (a split defect, fixed in
v0.35.7) and every API write failed there (#555), so a copy with the
sign-in helper written into each arm ran one 5-tab run: 680.9 MB RSS after
the load, 24.13 MB per tab, 20.0 MB of wasm per tab (`dbg-webapp.*`).

## Where a tab's memory goes (web)

`diag-tabs.sh` runs the app in development mode with the leak probe, on the
database the load left (101 tasks on the board), opens 20 tabs, and reads
the live heap after a forced GC and the heap profile
(`GODEBUG=memprofilerate=1` in `breakdown-offheap-web-db-exact.json`, so
every allocation is counted). The live heap does not depend on the Argon2id
variant (`breakdown-before-web-db.json`: 1.21 MB per tab too).

| Part | MB per tab |
|---|---|
| Session model (the tasks list, the user) | 0.02 |
| Kept view tree (`prevTree`, the VNodes and their attributes) | 0.82 |
| Kept rendered HTML (`lastComputedBody` / `lastShippedBody`, one shared string) | 0.33 |
| SSE and connection buffers (bufio, not goroutine stacks) | 0.04 |
| Session store copy (the memory store keeps the session itself) | 0.00 |
| Other | 0.01 |
| Live heap per tab | 1.21 |

The rest of v0.35.5's 16.6 MB per tab was Argon2id garbage: each 19 MiB
hash is Go heap, `GOGC=400` sets the next goal at five times the live heap
with the hashes in it, and an idle process does not reach that goal, so it
does not collect.
