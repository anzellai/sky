# Pattern matching

> **Status**: the Rust compiler (`rust/`, `cargo build --release -p sky`)
> is the Sky compiler (the earlier compilers were removed in v0.29.0).
> Verified by the example sweep + compiler test
> suite (`cargo test` + xtask gates). See
> [`../history/compiler/versions.md`](../history/compiler/versions.md) for the changelog.


Pattern matching is exhaustive — missing variants cause build errors, not runtime panics.

## Case expressions

```elm
describe : Shape -> String
describe shape =
    case shape of
        Circle radius ->
            "circle of radius " ++ String.fromFloat radius

        Rect w h ->
            "rect " ++ String.fromFloat w ++ "x" ++ String.fromFloat h

        Polygon points ->
            "polygon with " ++ String.fromInt (List.length points) ++ " vertices"
```

## Pattern types

| Pattern | Example |
|---------|---------|
| Literal | `0`, `"hello"`, `True` |
| Variable | `x` (binds anything) |
| Wildcard | `_` (binds nothing) |
| Constructor | `Just x`, `Ok value`, `Nothing` |
| Tuple | `( a, b )`, `( _, y, _ )` |
| Record | `{ name, age }` (destructure) |
| Cons | `head :: tail` |
| List | `[]`, `[ x ]`, `[ x, y, z ]` |
| As pattern | not supported |

## Destructuring records

```elm
greet : User -> String
greet { name, age } =
    name ++ " (" ++ String.fromInt age ++ ")"
```

Records can be destructured in function parameters as well as case branches.

A pattern in a function parameter, a lambda parameter or a `let` destructure
must match every value, because there is no second branch to take (v0.32.0).
A variable, `_`, `()`, a record, a tuple, an alias and the constructor of a
type with one variant are accepted there, also nested. A literal, a list or
cons pattern, `True` / `False` and a constructor of a type with two or more
variants (`\(Just x) -> x`) are `[E3001]`: match them with `case`. The
pattern of a [bind line](syntax.md#bind-lines) (`p <- e`) follows the same rule.

## Nested patterns

```elm
result =
    case maybeResult of
        Just (Ok value) ->
            value

        Just (Err _) ->
            fallback

        Nothing ->
            fallback
```

Supported arbitrarily deep — `caseDepth` in the lowerer generates unique `__subject_N` temporaries per level.

## Exhaustiveness

The exhaustiveness check (`ty::usefulness`, Maranget usefulness over the whole
pattern matrix) runs after type-check. A `case` must cover every value of its
subject, at every depth, not only every head. It reports:

- Missing ADT constructors in case expressions.
- Missing `True` / `False` in boolean matches.
- Literal-only patterns (e.g. matching `0`, `1`, `2` without a wildcard).
- Missing nested shapes (since v0.33.0). Every arm head can be present and a
  value inside one can still be missed:

```elm
describe result =
    case result of
        Ok (Just v) ->
            v

        Err _ ->
            ""
```

This is `[E3001]`, and the error shows a value that no arm takes:

```text
This `case` does not cover all cases — missing: Ok Nothing. Add a branch for
it, or a last `_ ->` branch.
```

Other nested shapes the check refuses: `( True, _ )` with `( _, True )`
(misses `( False, False )`), `x :: xs` alone (misses `[]`), and a
`case ( msg, model.page )` that names every message and every page but not
every pair. Fix it with a branch for the value the error shows, or with a last
`_ ->` branch for every value the other branches do not match. A binder
pattern (a function or lambda parameter, a `let` destructure, a bind line)
names the value it misses in the same way. A match too large to prove within
the checker's step budget is also `[E3001]` ("too complex to prove
exhaustive"): add a `_ ->` branch.

A pattern head must name a constructor in scope. A head that names none
(`LT`, a misspelt `Wrapp`) is `[E1001]` from the resolver, in every pattern
position, with the nearest constructor when there is one. Since v0.35.0 the
Prelude's `Order` (`LT | EQ | GT`, Elm's) is in scope with no import, so
`case compare a b of LT -> …` matches it. A module that declares its own `LT`
uses its own; an imported `LT` used bare is `[E1017]`.

These are build errors. If you genuinely want to panic on an unmatched case, pattern-match a wildcard:

```elm
    case n of
        0 -> "zero"
        _ -> "anything else"
```

## Guards

Not supported — use `if` inside the branch:

```elm
describe : Int -> String
describe n =
    case n of
        0 ->
            "zero"

        _ ->
            if n > 0 then
                "positive"
            else
                "negative"
```

## Match expressions and codegen

A case on an ADT subject lowers to a chain of tag checks + typed field access:

```go
func() any {
    __subject := subjectExpr
    if __subject.Tag == 0 {
        radius := __subject.V0
        return /* Circle body */
    }
    if __subject.Tag == 1 {
        w := __subject.V0; h := __subject.V1
        return /* Rect body */
    }
    panic("sky: internal — codegen reached unreachable case arm (compiler bug)")
}()
```

The `panic` is unreachable when exhaustiveness checking is enabled — it's a compiler-bug trap, not a runtime hazard.
