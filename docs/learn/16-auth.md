# Auth

When you own the users, `Std.Auth` is the default: Argon2id password hashing, JWT
cookies, and database-backed register/login — no separate auth service, no
hand-rolled crypto.

```elm
import Std.Auth as Auth
```

## Register and log in

`register` and `login` touch the database, so they're `Task`s. If you don't have a
users table, `register` creates one (`id`, `email`, `password_hash`, `role`,
`created_at`):

The password is a `Secret` (since v0.33.0). Wrap the submitted text where it
enters the program, with `Secret.fromString`:

```elm
import Sky.Core.Secret as Secret exposing (Secret)

signUp : Db -> String -> String -> Task Error String
signUp db email submitted =
    let
        password = Secret.fromString submitted
    in
    Auth.register db email password
        |> Task.andThen (\_ -> Auth.login db email password)
        |> Task.andThen
            (\user ->
                -- issue a signed session token, valid 24h
                case Auth.signToken sessionSecret user 86400 of
                    Ok token -> Task.succeed token
                    Err e -> Task.fail e
            )
```

## Hashing and verifying directly

If you manage your own user rows, the primitives are pure-fallible (`Result`), so
they're easy to test:

```elm
-- Auth.hashPassword   : Secret -> Result Error String       (Argon2id)
-- Auth.verifyPassword : Secret -> String -> Result Error Bool (Argon2id or bcrypt, constant-time)

checkLogin : Secret -> String -> Bool
checkLogin password storedHash =
    Result.withDefault False (Auth.verifyPassword password storedHash)
```

## Tokens

`signToken` and `verifyToken` are an HMAC-SHA256 JWT pair. `signToken` takes the
secret, your claims (a record or dict), and an expiry in seconds; `verifyToken`
returns the verified claims as a `Json.Value`, which you decode with
`Json.Decode`. The token to verify is a `Secret` too: wrap the cookie value with
`Secret.fromString`.

```elm
-- Auth.signToken   : Secret -> a -> Int -> Result Error String
-- Auth.verifyToken : Secret -> Secret -> Result Error Value
--
-- userId =
--     Auth.verifyToken secret (Secret.fromString token)
--         |> Result.andThen (Decode.decodeValue (Decode.field "sub" Decode.int))
```

## Two rules

- **Secrets are typed `Secret`, and never interpolated.** The signing key comes
  from an environment variable (`Secret.fromEnv "SKY_AUTH_TOKEN_SECRET"`), never
  a literal in source, and a `Secret` redacts itself in every log and JSON
  path. Unwrap it only with `Secret.reveal`. Passwords and tokens are `Secret`s
  too. In a test, `Secret.unsafeFromString "literal"` makes one.
- **Gate at the view, not per route.** Let routing pick the page as usual, then in
  your view outer-`case` on `model.session`: signed-out always renders the sign-in
  surface, whatever page was requested. One `currentPath` function keeps the URL
  honest. The [Sky.Live guide](../skylive/overview.md) shows the pattern.

For OAuth (Google/GitHub) or an external provider (Auth0/Clerk), reach past
`Std.Auth` only when the product needs it — otherwise the built-in module is the
secure, reviewed default. Full surface: the [Std.Auth guide](../skyauth/overview.md).

**[Next → Deploying](17-deploying.md)**
