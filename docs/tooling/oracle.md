# The reference oracle for the pure core

`xtask oracle` (v0.33.0) checks that a compiled Sky program computes what
the language says it computes. A small-step evaluator over the resolved HIR
states the answer of each program in its subset. The gate builds the same
module with the real compiler, runs the Go, and compares the two: the same
`String`, or the same classified failure.

The oracle is partial on purpose. It models the pure core exactly and says
"outside the subset" for everything else. It never guesses an answer.

```sh
cd rust
cargo run --release -p xtask -- oracle                  # the release size: 293 programs
cargo run --release -p xtask -- oracle --welltyped=3000 --corpus=450
cargo run --release -p xtask -- oracle --outside        # also list what was left out, and why
cargo run --release -p xtask -- oracle --dump=/tmp/o    # write each in-subset module and its answer
cargo run --release -p xtask -- oracle --corpus-scan    # per corpus stratum: in or out of the subset
cargo run --release -p xtask -- harness --only oracle   # the gate
```

## How it works

The evaluator (`rust/crates/xtask/src/oracle/eval.rs`) is a CEK machine. Its
control is "evaluate this expression in this environment" or "return this
value to the top frame", and its continuation is an explicit stack of frames.
Each step does a bounded amount of work. A deep Sky recursion grows a `Vec`,
never the Rust stack.

It reads the HIR that the type checker and the lowerer read
(`hir::SkyDb::resolve`), the stdlib's included. A stdlib function written in
Sky (`Maybe.withDefault`, `Maybe.map`, `List.foldl`, `List.head`) runs from its
own HIR body. A stdlib function written as `Ffi.kernel "List_map"` runs the
primitive of that name in `oracle/prims.rs`. Each primitive is written from
the Go runtime's definition (`runtime-go/rt/rt.go`, `int_checked.go`,
`kernel_twins.go`), and its comment names it.

Each program is one module that exposes `checkValue : String`. The programs
come from three sources:

| Source | What the oracle compares |
|---|---|
| The well-typed generator (`welltyped_gate::Gen`, the seeds of `xtask welltyped`) | `main` is renamed `wtMain`, and `checkValue` renders it: `String.fromInt` for an Int, the String itself, `"True"` / `"False"` for a Bool |
| The single-module behavioural cases of the corpus (`corpus::all_cases`) | the oracle's value against the Go, and against the value the corpus generator constructed |
| The oracle's own fixtures (`oracle/fixtures.rs`) | the answer stated in the fixture, the oracle and the Go: checked Int overflow, total `//` and `%`, `modBy` signs, Float `/` by zero, `List.range` past the Int range, folds, strings, `let` recursion, ADTs and records |

Corpus cases are taken round-robin over the strata, so every stratum the
subset reaches is in the sample. Programs the oracle expects to fail are built
one per project; the others are built 30 to a project, one Go build each,
with a `Main` that prints every `checkValue` after a marker. A batch that does
not answer for each member is rebuilt one program at a time, so a divergence
names its program.

A divergence is a compiler or runtime bug, or a bug in the oracle's model.
Either one fails the gate.

## The subset

### In the subset

- Values: `Int` (64-bit, checked), `Float` (as a value, see below), `String`,
  `Char`, `Bool`, `()`, `List`, tuples, records, and constructors of any
  union type (`Maybe`, `Result` and the program's own).
- Expressions: literals, lists, tuples, records, record update, field access
  and `.field` accessors, lambdas, application (partial and over-saturated),
  `if`, `case` with every pattern form (wildcard, variable, literal, tuple,
  list, `::`, record, `as`, constructor), `let` with local functions that call
  each other in any order and destructures, top-level values (evaluated once)
  and functions, unary minus, every operator (`|>`, `<|`, `>>`, `<<`, short
  `&&` / `||` included).
- Bind lines (`p <- e`) whose value is a `Maybe` or a `Result`.
- Classified failures: `NumericOverflow` (Int `+ - *`, unary minus, `^`,
  `minInt // -1`, a `List.range` span past the Int range) and
  `DivisionByZero` (Float `/` by zero, either sign).
- Total operations: `n // 0` and `n % 0` are 0, `minInt % -1` is 0, `modBy 0 n`
  is 0, and `modBy` takes the divisor's sign.
- Stdlib functions written in Sky in `Sky.Core.*`, through their HIR bodies.
- The modelled kernels:
  - `Basics`: `+ - * / // % ^ == /= < > <= >= ++ && ||`, `not`, `modBy`,
    `identity`, `always`, `fst`, `snd`, `clamp`, `toFloat`.
  - `List`: `::`, `map`, `indexedMap`, `map2`, `filter`, `filterMap`,
    `concatMap`, `foldr`, `reverse`, `take`, `drop`, `append`, `concat`,
    `range`, `repeat`, `zip`, `isEmpty`, `length`.
  - `String`: `fromInt`, `toInt`, `length`, `isEmpty`, `append`, `concat`,
    `join`, `reverse`, `toUpper`, `toLower`, `trim`, `contains`, `startsWith`,
    `endsWith`, `repeat`, `left`, `right`, `dropLeft`, `dropRight`,
    `fromChar`. Lengths and positions count code points.

### Outside the subset

A program that reaches any of these is counted, named with the reason
(`--outside`), and not compared:

- Any kernel not listed above: `Dict`, `Set`, `Array`, `Char.*`, `Math.*`,
  `Regex`, `Json.*`, `Bytes`, `Crypto`, `Time`, `Random`, `Uuid`, every `Std.*`
  module, `Basics.toString`, `Basics.compare`, `List.sort*`, `String.split`,
  `String.lines`, `String.slice`, `String.replace`, `String.pad*`,
  `String.toFloat`.
- `String.fromFloat`, and a generated program whose `main` is a `Float`: the
  Go runtime has two Float renderings (`'f'` and `'g'`), and which one a call
  takes is not modelled. A Float is modelled as a value (arithmetic, equality,
  order) only, and an operation that gives a non-finite Float stops the
  evaluation.
- `String.toUpper`, `toLower`, `trim` and `toInt` of a non-ASCII string: Go's
  Unicode case maps and spaces differ from Rust's.
- Order (`<`, `>` and so on) of anything but `Int`, `Float`, `String` and
  `Char`; `==` on functions.
- Effects: every `Task`, `Cmd`, `Sub`, a bind line over a `Task` or a decoder,
  `println`, and every Go FFI reference (`sky add`, `Ffi.*`).
- `RecursionLimit`: the Go runtime's recursion limit is not modelled. A
  continuation deeper than 200,000 frames, or more than 4,000,000 steps, is
  outside the subset.
- `List.range` and `List.repeat` of more than a million elements, and
  `String.repeat` of more than ten million bytes.
- `Int ^` a negative exponent.
- Corpus cases that span several modules, and the corpus strata that need an
  effect or a kernel above (`task_slot`, `dict_key_crossing`, most of
  `stdlib_edge`, the `Task` half of `let_bind`).

## The gates

| Gate | Tier | Programs | Budget | Measured (developer workstation, warm Go cache) |
|---|---|---|---|---|
| `oracle` | T1 (release `gate-t1-2`) | 23 fixtures + 120 generated + 150 corpus = 293 | 900 s | 22 s, 20 Go builds |
| `oracle-deep` | T3 (nightly `harness-t3`, release `gate-app`) | 23 + 3000 + 450 = 3473 | 2400 s | 135 s, 126 Go builds |

The assertion count is exact: one per program. The generator and the corpus
give at least the stated number of in-subset programs, or the gate fails
rather than compare fewer.

The falsifier (`oracle.flip-add`, `oracle-deep.flip-add`) sets
`FLIP_ADD_IN_EMITTED_GO` in `oracle/mod.rs`. The gate then rewrites the first
`rt.AddInt(` of fixture `add`'s emitted Go into `rt.SubInt(` and rebuilds it
with `go build`. The compiled program prints 38 where the oracle says 42, and
the gate goes red. `harness --verify-falsifiers --only oracle,oracle-deep`
proves it.
