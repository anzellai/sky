# [E1019] HIGHER-KINDED TYPE

An error from v0.35.0; a warning, `[W1019]`, in v0.34.5. A type variable is
applied to type arguments, as in `m a`.

```text
-- HIGHER-KINDED TYPE ------------------------------ src/Main.sky:4:5 [E1019]

4 | f : m Int -> m String
  |     ^^^^^ a type variable with arguments

`m Int` applies the type variable `m` to type arguments. Sky has no
higher-kinded types: a type variable stands for a whole type and takes no
arguments. Write the concrete type (`List a`, `Maybe a`), or one function per
type. See docs/errors/E1019-higher-kinded-type.md
```

The v0.34.5 warning:

```text
warning: src/Main.sky:4:5: [W1019] `m Int` applies the type variable `m` to
type arguments, which Sky does not support (no higher-kinded types). Today the
arguments are ignored: `m` stands for a whole type, so `m Int -> m String`
means `m -> m`. In v0.35.0 this is the error [E1019]. Write the concrete type
(`List Int`, `Maybe a`). See docs/errors/E1019-higher-kinded-type.md
```

A warning in v0.34.5 (a patch release does not refuse code that compiled), an
error from v0.35.0.

## Why

Sky's type system is Hindley-Milner, with no higher-kinded types
(`docs/KNOWN_LIMITATIONS.md` item 1). A type variable names one whole type,
such as `Int` or `List String`. It cannot be a type constructor that waits for
arguments, so `m Int` has no meaning.

The checker ignores the arguments of such a type: `m Int -> m String` means
`m -> m`. This annotation type-checks, although it says the function turns a
number container into a string container:

```elm
-- doc-example: skip
f : m Int -> m String
f x =
    x
```

What it does at run time: the function takes any value and gives it back
unchanged, at the same type. `conv [ 1, 2, 3 ]` is `[ 1, 2, 3 ]`, still a
`List Int`, and using it as a `List String` is a type error, so the program
neither fails at run time nor gives a value of the wrong type
(`tests/conformance/tests/HigherKindedAnnotationTest.sky`). The annotation
only says something the checker does not check, and a type alias such as
`type alias Box m = { value : m Int }` cannot be used at all.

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
