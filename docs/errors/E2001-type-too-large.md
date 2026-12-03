# [E2001] TYPE ERROR: too large to check

`[E2001]` is the general type error. This page covers one case of it: a type
that has too many nodes once its type aliases are expanded.

```text
-- TYPE ERROR ------------------------------------------ src/Main.sky:60:5 [E2001]

This type is too large to check: with its type aliases expanded, it has more
than 1048576 nodes. A chain of type aliases in which each alias uses the one
before it more than once grows the type at each step. Shorten the chain, or
make a step a custom type (`type Pair = Pair T T`), which is not expanded. See
docs/errors/E2001-type-too-large.md
```

The checker gives this message for an alias in an annotation. For the type
of an expression it says "written out, it has N nodes, and the limit is
1048576 nodes" in place of the first sentence's ending.

Added in v0.32.5.

## What it covers

A type alias is expanded wherever it is used. When each alias of a chain uses
the alias before it more than once, the expanded type grows at each step:

```elm
-- doc-example: skip
type alias T0 =
    Int


type alias T1 =
    ( T0, T0, T0 )


type alias T2 =
    ( T1, T1, T1 )

-- ... T12 has about 800 000 nodes, T30 about 10^14
```

The checker measures the expanded size before it builds it. The limit is
2^20 (1 048 576) nodes. A type over the limit is this error at each place that
names it: an annotation, a `let` annotation, a custom type's constructor
argument and a record alias's field. The checker does not build the type, so
the check stays fast and small.

Ordinary programs are far below the limit. A record alias of a thousand fields
is a few thousand nodes.

## Why it is an error

Before v0.32.5 the checker had no size limit. It built the whole expanded
tree before any check ran, so such a chain used all the memory of the machine.
It also stopped expanding at a depth of 40 aliases, which gave a false
`record vs T` mismatch for a deep but small alias. That depth limit is gone: a
deep alias now expands, and only the size is limited.

## How to fix it

Make one step of the chain a custom type. A custom type is a name, not an
expansion, so the growth stops there:

```elm
-- doc-example: skip
-- before
type alias T1 =
    ( T0, T0, T0 )


-- after
type T1
    = T1 T0 T0 T0
```

Build a value with the constructor (`T1 a b c`) and read it by matching on it.
Or shorten the chain, so that no alias uses the one before it many times.
