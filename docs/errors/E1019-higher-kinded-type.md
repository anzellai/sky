# [E1019] HIGHER-KINDED TYPE

An error since v0.35.0 (the warning `[W1019]` in v0.34.5). A type variable
is applied to type arguments, as in `m a`.

```text
-- ERROR -------------------------------------------- src/Main.sky:4:5 [E1019]

4 | f : m Int -> m String
  |     ^^^^^ a type variable with arguments

`m Int` applies the type variable `m` to type arguments. Sky has no
higher-kinded types: a type variable stands for a whole type and takes no
arguments, so the checker would ignore them (`m Int -> m String` would mean
`m -> m`). Write the concrete type (`List Int`, `Maybe a`), or one function
per type. Before v0.35.0 this was the warning [W1019].
See docs/errors/E1019-higher-kinded-type.md
```

It is reported once for each applied type variable, in an annotation, a type
alias or a constructor payload, in the project's own modules and in its
dependencies.

v0.34.5 only warned (a patch release does not refuse code that compiled):

```text
warning: src/Main.sky:4:5: [W1019] `m Int` applies the type variable `m` to
type arguments, which Sky does not support (no higher-kinded types). Today the
arguments are ignored: `m` stands for a whole type, so `m Int -> m String`
means `m -> m`. In v0.35.0 this is the error [E1019]. Write the concrete type
(`List Int`, `Maybe a`). See docs/errors/E1019-higher-kinded-type.md
```

## Why

Sky's type system is Hindley-Milner, with no higher-kinded types
(`docs/KNOWN_LIMITATIONS.md` item 1). A type variable names one whole type,
such as `Int` or `List String`. It cannot be a type constructor that waits for
arguments, so `m Int` has no meaning.

In v0.34.5 the checker ignored the arguments of such a type: `m Int -> m
String` meant `m -> m`. This annotation type-checked, although it says the
function turns a number container into a string container:

```elm
-- doc-example: skip
f : m Int -> m String
f x =
    x
```

What it did at run time in v0.34.5: the function took any value and gave it
back unchanged, at the same type. `conv [ 1, 2, 3 ]` was `[ 1, 2, 3 ]`, still
a `List Int`, and using it as a `List String` was a type error, so the
program neither failed at run time nor gave a value of the wrong type. The
annotation only said something the checker did not check, and a type alias
such as `type alias Box m = { value : m Int }` could not be used at all. So
v0.35.0 refuses it.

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
