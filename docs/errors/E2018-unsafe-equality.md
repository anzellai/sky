# [E2018] UNSAFE EQUALITY

`==` or `/=` compares a function, a `Secret`, a `Sign.SecretKey` or a
`Kx.SecretKey`.

```text
-- UNSAFE EQUALITY ------------------------------ src/Main.sky:24:5 [E2018]

22 | allowed : Secret -> Bool
23 | allowed given =
24 |     given /= expected
   |     ^^^^^^^^^^^^^^^^^

[allowed] `/=` compares a `Secret`. An ordinary comparison stops at the first
byte that differs, so the time it takes tells an attacker how much of a guess
is right. Compare the bytes in constant time with
`Crypto.constantTimeEqual (Secret.reveal a) (Secret.reveal b)`, or check a MAC
with `Crypto.hmacSha256Verify key message mac`. See
docs/errors/E2018-unsafe-equality.md
```

Added in v0.32.6.

## What it covers

Equality is `a -> a -> Bool` with no bound, so the type checker accepts it at
every type. After the types are known, the checker refuses `==` and `/=` when
an operand's type is, or holds (in a tuple, a record, or a type argument such
as `Maybe Secret` or `List (Int -> Int)`):

* **a function.** Sky cannot tell whether two functions are equal. The answer
  would depend on how the program was compiled, not on what the functions do.
* **a `Secret`** (`Sky.Core.Secret`), **a `Sign.SecretKey`** or **a
  `Kx.SecretKey`** (`Std.Crypto`). An ordinary comparison returns at the first
  byte that differs. Its timing tells an attacker how many leading bytes of a
  guessed key, token or password are right, one byte at a time.

A type variable is accepted: `same a b = a == b` checks, and so does its call
with a `Secret`. A custom type is not opened, so a union that holds a function
in a constructor is not seen.

## How to fix it

Compare secret bytes in constant time:

```elm
-- doc-example: skip
allowed : Secret -> Bool
allowed given =
    Crypto.constantTimeEqual (Secret.reveal given) (Secret.reveal expected)
```

Check a MAC with `Crypto.hmacSha256Verify key message mac`, which computes the
MAC and compares it in constant time. A stored password is checked with
`Auth.verifyPassword`, never with `==`.

For functions, compare the data the functions are built from: keep a tag (a
custom type) next to the function and compare the tags.
