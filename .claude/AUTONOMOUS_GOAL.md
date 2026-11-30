# Autonomous goal: Sky v0.32.3, v0.32.4 and the leak gate (verbatim, set 2026-11-29)

Branch `fix/v0323-build-memory` (v0.32.3, merged as 6a3532d28), then `fix/v0324-build-memory` from that main. The previous mandate (v0.32.0) is complete.

> please handle everything throuhg 0.32.3 + then work on the remaining tasks + this leak check/test completely e2e, in 100% unattended + autonmous + PIV loops.
> and after 0.32.4 (or whichever the e2e completes with outstanding tasks) + verified, redeploy all my private apps -- you have my permissions to do pr merges + redeploy etc. including [one private app, see the private companion] qa deploy.
> you could also make repo/code migrations if needed, nothing requires my actions... unless you're genuinely blocked.
>
> you have my full permissions, go

## The agreed scope

1. **v0.32.3** (issue #350, the faster release):
   - The declaration world is no longer deep-copied (`Arc::make_mut` through `DerefMut for World`).
   - No front-end `sky` process stays alive while `go build` runs.
   - Every Rust compiler warning is removed.
   - Release suite green, then tag, then roll out.
2. **The remaining build-memory fixes** (#350):
   - Cause 1: ground types are shared in the union-find, not copied at each instantiation.
   - Cause 3: schemes are stored as shared sub-trees, not owned expanded trees.
   - Cause 5: one type table for all defs in the lowerer.
   - Cause 6: the parent does not lower and emit the unsplit app before the split.
   - A build-memory regression gate.
3. **A memory-leak gate for compiled Sky programs:**
   - About six representative built apps: Sky.Live, a Sky.Spa backend, an HTTP API, WebSocket plus SSE, a Task worker, and `Std.Cache` plus pub/sub.
   - Each is driven through many session open and close cycles, with traffic and reconnects.
   - After a forced GC, goroutines and file descriptors return to baseline, and the live heap reaches a plateau (allowing for the documented fixed-size rings).
   - A short form runs in the release suite, and a long soak runs in the nightly.
   - Every leak the gate finds is fixed in the same release.
4. **After the final release** (v0.32.4, or whichever release completes the scope) is verified:
   - Bump all the private apps, migrate them where needed, merge, and redeploy them all. One private app (named in the private companion) gets a QA deploy only, never a `v*` tag.
   - The private app list is in the gitignored companion file.

Done is decided only by an independent Judge against the words above.
