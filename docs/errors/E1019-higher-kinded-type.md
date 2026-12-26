# [E1019] HIGHER-KINDED TYPE

A type variable is applied to type arguments, as in `m a`.

```text
-- HIGHER-KINDED TYPE ------------------------------ src/Main.sky:4:5 [E1019]

4 | f : m Int -> m String
  |     ^^^^^ a type variable with arguments

`m Int` applies the type variable `m` to type arguments. Sky has no
higher-kinded types: a type variable stands for a whole type and takes no
arguments. Write the concrete type (`List a`, `Maybe a`), or one function per
type. See docs/errors/E1019-higher-kinded-type.md
```

Added in v0.34.5.

## Why

Sky's type system is Hindley-Milner, with no higher-kinded types
(`docs/KNOWN_LIMITATIONS.md` item 1). A type variable names one whole type,
such as `Int` or `List String`. It cannot be a type constructor that waits for
arguments, so `m Int` has no meaning.

Before v0.34.5 the checker ignored the arguments of such a type. This
annotation type-checked, although it turns a list of numbers into a list of
strings:

```elm
-- doc-example: skip
f : m Int -> m String
f x =
    x
```

## How to fix it

Write the type constructor you mean:

```elm
-- doc-example: skip
f : List Int -> List String
f xs =
    List.map String.fromInt xs
```

For code that must work over several containers, write one function per
container (`List.map`, `Maybe.map`), or pass the operation in as a function
argument.
