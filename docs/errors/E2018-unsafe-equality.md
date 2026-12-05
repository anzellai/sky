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

The check is structural:

* **A custom type** is opened for a secret: with `type Creds = Creds Secret`,
  `Creds a == Creds b` is refused. A union that holds a function in a
  constructor is not refused here.
* **Equality through a function** is followed. A parameter that reaches `==`
  or `/=` in a function's body, directly or as the argument of another such
  function, is checked at every call of the function, in a direct call and in
  a `|>` / `<|` pipeline. So `List.member secret keys` and a helper `same a b = a == b` called with a `Secret` are refused.
  The helper itself is accepted: its `==` sees a type variable.
  A comparing function passed as a value, unapplied or partly applied
  (`List.map2 same xs ys`, `List.map2 (sameUnder "k") xs ys`, a `let`
  helper), is checked at the type of that use: a compared parameter it
  leaves open must not hold a function or a secret.
* **Ordering** a `Secret` (`compare`, `<`, `List.sort`, a `Dict` or `Set`
  key) is refused by the `comparable` bound, since an opaque type is not
  comparable.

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
