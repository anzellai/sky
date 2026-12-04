# [E2017] TYPE TOO COMPLEX

Checking one definition took more steps than the checker's budget.

```text
-- TYPE TOO COMPLEX ------------------------------------------------ [E2017]

[p5] `p5` is too complex to type-check: checking it took more than 250000
steps. A chain of definitions in which each one uses the one before it more
than once (`p1 x = p0 (p0 x)`) doubles the size of its type at each step. Give
the definition a type annotation with a smaller type, or make a step a custom
type (`type Pair a = Pair a a`). If the program is correct and only large,
raise the limit with `sky check --check-budget <steps>`. See
docs/errors/E2017-type-too-complex.md
```

Added in v0.32.6.

## What it covers

The checker counts its work for each definition: the type variables it makes,
the unifications, the nodes of each type it instantiates and the nodes of each
type it writes out. Past the budget it stops checking that definition and
reports this error, naming it.

A type can grow exponentially without an alias. Here each step applies the
step before it twice, so `p<k>` returns 2^k nested pairs:

```elm
-- doc-example: skip
p0 x =
    ( x, x )


p1 x =
    p0 (p0 x)


p2 x =
    p1 (p1 x)

-- ... p8 has a type with 2^256 leaves
```

Before v0.32.6 `sky check` on such a chain ran for minutes and grew without
limit; a longer chain could never finish and used all the memory of the
machine. Now it is this error in about a second.

The default budget is 250 000 steps: ten times the largest definition
measured over the examples, the Layer-2 apps, the bundled apps and the `sky
init` templates (`examples/13-skyshop`, 24 178 steps). A typical project's
largest definition takes 2 600 to 10 300 steps, far below it.

## How to fix it

Write a type annotation, or make one step a custom type, which is a name and
not an expansion:

```elm
-- doc-example: skip
type Pair a
    = Pair a a


p0 : a -> Pair a
p0 x =
    Pair x x
```

If the program is correct and only large (a generated module, a very large
`view`), raise the budget for one run:

```bash
sky check --check-budget 2500000 src/Main.sky
sky build --check-budget 2500000 src/Main.sky
```

The flag takes a whole number of steps; `0` restores the default. There is no
environment variable and no `sky.toml` setting for it.
