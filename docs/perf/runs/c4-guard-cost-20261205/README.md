# C4 stack guard — cost in a frame that calls a function value

What `rt.StackGuard` costs in a user function that calls its function
argument, where the cost comes from, and what the leaf twin
(`rust/crates/lower/src/lower/rec_depth.rs`, `LeafPlan`) gives back.

## The program

`Main.sky` (this folder): `step f x = f (f x)`, called once per element of
`List.range 1 100000` through `List.foldl` with the leaf closure
`\y -> y + 1`. `hof_bench_test.go.txt` is a Go benchmark (save it as `hof_bench_test.go`) placed in the emitted
`sky-out/` directory of that program (package `main`, the same `rt`), so the
arms run the emitted code exactly. Each arm calls the same expression; only
the callee differs:

| arm | callee |
|---|---|
| `HOFBeforeGuarded` | `Main_step`: opens with `rt.StackGuard()` (v0.32.6 before the leaf twin) |
| `HOFAfterLeafTwin` | `Main_step__skyleaf`: the call the compiler now emits (`main.go:83`) |
| `HOFUnguardedV0325` | a copy of `Main_step` with no guard (the v0.32.5 shape) |

## Conditions

| | |
|---|---|
| Host | Apple M1, 8 cores, 16 GB, macOS 27.0.1, arm64 |
| Go | go1.27.3 darwin/arm64 |
| Tree | `fix/v0326-security` (v0.32.6 release branch), 2026-12-05 |
| Method | `go test -run XXX -bench HOF -count 5 .` in the emitted `sky-out/` |

## Result (ns/op = one fold over 100,000 elements)

| arm | runs | median |
|---|---|---|
| guarded `Main_step` | 631,549 / 627,681 / 629,400 / 628,732 / 634,873 | 629,400 (3.80x) |
| leaf twin `Main_step__skyleaf` | 178,622 / 168,786 / 165,467 / 165,047 / 165,871 | 165,871 (1.00x) |
| unguarded (v0.32.5) | 164,632 / 165,724 / 165,592 / 166,668 / 165,321 | 165,592 (1.00x) |

Raw output: `bench-after-leaf-twin.txt`. The leaf twin is within 0.2% of
the unguarded code (median against median; the first leaf-twin run is the
warm-up outlier).

## Where the cost came from

Same method, extra arms (one run of five, 2026-12-05):

- `rt.StackGuard()` alone: 2.0 ns per call.
- `Main_step` with `//go:noinline` and no guard: 499,114 to 506,160 ns/op.

So of the 3.8x, about 3.0x is lost inlining and 0.8x is the guard. With the
guard call, `Main_step` costs 99 in Go's inliner (`-gcflags=-m=2`: "function
too complex: cost 99 exceeds budget 80"), so it is not inlined into the fold
closure and the closure `\y -> y + 1` is called through a function value
instead of being inlined. The guard is one assembly call (`stackhi.Hi`), a
load and a compare, but its call alone pushes the function over the budget.

`CHANGELOG.md` recorded 165 / 311 µs for this shape. That figure is not
reproduced here: on this host and Go the guarded call measures 629 µs.

## The change

A call whose every function argument is a leaf (a closure literal, or a
top-level function, whose own frame calls no Sky function and no function
value and hands no function to Go code) goes to `<F>__skyleaf`, a copy of F
with no guard, when F is in no recursive group and needs its guard only
because it calls its own function parameters. A leaf cannot lead back into
Sky code, so no recursion passes through that call. Any other call keeps the
guarded F: a recursion through a callback (`knotLam n = applyRec (\k ->
knotLam k) n`) is still the classified `RecursionLimit`
(`rust/crates/sky/tests/recursion_depth_guard_flow.rs`, shape `paramlam`).

## Not measured here

The plan's other two targets (the `bench_app` and `examples/26-ui-showcase`
load runs within 2%) were not run in this pass: the load harness of
`hof-dispatch-20260815` needs its own load generator and a kill-by-pattern
step that this session's rules forbid.
