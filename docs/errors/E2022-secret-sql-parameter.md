# [E2022] SECRET AS SQL PARAMETER

A `Secret` (or a `Std.Crypto` secret key, or a value that holds one) is passed
as a SQL parameter.

```text
-- SECRET AS SQL PARAMETER ---------------------- src/Main.sky:31:61 [E2022]

29 | markUsed : Db -> Secret -> Task Error Int
30 | markUsed db token =
31 |     Db.exec db "UPDATE resets SET used = 1 WHERE token = ?" [ token ]
   |                                                             ^^^^^^^^^

[markUsed] `Db.exec` binds a `Secret` as a SQL parameter. A `Secret` redacts
itself, so the database would compare the redacted text and match no row,
with no error. Pass the text at this one call with `Secret.reveal`, for
example `Db.exec db sql [ Secret.reveal token ]`, or store a digest of the
secret (`Crypto.sha256 (Secret.reveal token)`) and look the row up by it. See
docs/errors/E2022-secret-sql-parameter.md
```

Added in v0.35.3.

## Why it is refused

`Db.exec`, `Db.query`, `Db.queryDecode` and `Db.unsafeFindWhere` take their
parameters as `List a`, `Db.findOneByField` and `Db.findManyByField` take the
value as `a`, and `Table.select`, `Table.findBy`, `Table.update` and
`Table.delete` take the value at a free type, so the type checker accepts a
`Secret` there. A `Secret` prints and encodes as its redacted form, so before
v0.35.3 the PostgreSQL driver bound that text. A lookup matched no row and
returned `Ok`, and a write stored the text `[REDACTED]` and returned `Ok`: a
silent wrong answer. If a PostgreSQL app wrote a `Secret` this way, find the
damaged rows (`SELECT … WHERE col = '[REDACTED]'`) and issue a new token or
secret there (for example a new reset link) unless the original is kept
elsewhere: the app never wrote the real value.

## What it covers

The check runs after the types are known, at every call of the functions
above, in a direct call and in a `|>` / `<|` pipeline. It looks inside a
`Maybe`, a tuple, a record and the constructors of a custom type. A helper
whose parameter goes on to one of those parameter slots is checked at its own
calls, so `run db sql params = Db.exec db sql params` called with
`[ token ]` is refused too, and so is a helper that puts its parameter in the
list itself (`find db tok = Db.query db sql [ tok ]`).

The runtime refuses a `Secret` (and a `Std.Crypto` secret key or protocol
state) bound as a SQL parameter as well, on SQLite and PostgreSQL, with an
`Err` that names this page. So a shape the check does not see fails loudly
and writes nothing: a helper bound in a `let`, a partial application
(`List.map (Db.exec db sql) lists`), a point-free helper
(`run db = Db.exec db "…"`), helpers that call each other in a cycle, a
list built by a generic function, and a
`Std.Db.Table` row record with a `Secret` field.

## How to fix it

Reveal the text at the one call that needs it:

```elm
-- doc-example: skip
markUsed : Db -> Secret -> Task Error Int
markUsed db token =
    Db.exec db "UPDATE resets SET used = 1 WHERE token = ?" [ Secret.reveal token ]
```

For a token you store and look up later, store its digest, not the token, and
look the row up by the digest:

```elm
-- doc-example: skip
findReset : Db -> Secret -> Task Error (List (Dict String String))
findReset db token =
    Db.query db "SELECT * FROM resets WHERE token_digest = ?"
        [ Crypto.sha256 (Secret.reveal token) ]
```

`Std.Db.Store` and `Std.Codec` already refuse a `Secret` in a stored type
(`Codec.auto` needs an encodable type), so this applies to the raw `Std.Db`
and `Std.Db.Table` calls.
