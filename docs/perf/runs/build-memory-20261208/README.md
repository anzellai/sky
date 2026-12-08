# Build memory of the synthetic Sky.Spa app on Go 1.27.4 (v0.33.2)

v0.33.2 makes Go 1.27.4 the toolchain the release and CI build with. The
release gate `spa_build_tree_peak_stays_under_budget` then failed: release
run 48067334465 measured a process-tree peak of 2986 MB with the legs in
order, against a budget of 2940 MB (the v0.32.5 figure of 2556 MB plus 15%).
This run finds the cause.

- **code**: branch `fix/v0332-go-floor` at `9eaad987f` (v0.33.2 candidate).
  The Sky compiler is the same in both columns. Only the Go toolchain changes,
  through `GOTOOLCHAIN`.
- **machine**: a developer workstation (arm64), darwin/arm64, 2026-12-08.
- **app**: the gate's own app, `FIELDS = 1400`
  (`rust/crates/sky/tests/spa_build_tree_peak.rs`).
- **command**: `GOTOOLCHAIN=<version> SKY_LIVE_TESTS=require cargo test -p sky
  --locked --test spa_build_tree_peak -- --ignored --nocapture`, one run per
  version, one after the other.

| Figure | go1.26.11 | go1.27.4 | change |
|---|---|---|---|
| tree peak, legs in order | 2474 MB | 2851 MB | +15.2% |
| largest process, legs in order (wasm `main` compile) | 2386 MB | 2763 MB | +15.8% |
| largest `sky` leg | 2094 MB | 2102 MB | +0.4% |
| tree peak, default plan (serial here, for lack of memory) | 2402 MB | 2884 MB | +20.1% |

The release runner (ubuntu-26.04, 16 GB, run 48067334465, go1.27.4) measured
2986 MB with the legs in order, its largest process the 2918 MB `compile`.

## Finding

The increase is in the Go compiler, not in Sky. The `sky` legs are the same
on both toolchains, within 0.4%. The wasm `main` compile of Go 1.27.4 needs
about 16% more memory than Go 1.26.11 on the same generated package.

## The new budgets

- With the legs in order: the runner's 2986 MB plus 15%, which is 3434 MB.
- The default plan: the parallel figure of 3904 MB (release run 46975970320,
  go1.26) plus the increase measured here for the largest compile
  (2763 - 2386 = 377 MB), plus 15%: 4924 MB. The legs of the default plan
  ran in order on this workstation, so the parallel figure on go1.27.4 comes
  from the next release run, which prints it.

A machine that must keep the old peak builds with Go 1.26.11, which passes
Sky's toolchain floor.
