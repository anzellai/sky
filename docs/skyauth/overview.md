# Std.Auth overview

> **Status**: the Rust compiler (`rust/`, `cargo build --release -p sky`)
> is the Sky compiler (the earlier compilers were removed in v0.29.0).
> Verified by the example sweep + compiler test
> suite (`cargo test` + xtask gates). See
> [`../history/compiler/journey.md`](../history/compiler/journey.md) for the changelog.


**Authentication, in the box.** Sky ships with Argon2id password hashing, JWT signing/verification, and database-backed user registration / login with sign-in limits as kernel modules. No `passport`, no hash-cost tuning, no separate auth service — `import Std.Auth as Auth` and you have the surface every web app needs.

```elm
module Main exposing (main)

import Std.Auth as Auth
import Std.Db as Db
import Sky.Core.Task as Task
import Sky.Core.Secret as Secret exposing (Secret)
import Std.Log exposing (println)


-- A demo password. Real code wraps the submitted value with Secret.fromString.
demoPassword : Secret
demoPassword =
    Secret.unsafeFromString "correct horse battery staple"


main =
    Db.open "sqlite" "users.db"
        |> Task.andThen
            (\db ->
                Auth.register db "alice@example.com" demoPassword
                    |> Task.andThen
                        (\userId ->
                            Auth.login db "alice@example.com" demoPassword
                                |> Task.andThenResult
                                    (\uid ->
                                        Auth.signToken
                                            (Secret.fromEnv "SKY_AUTH_TOKEN_SECRET")
                                            { sub = uid }
                                            3600
                                    )
                                |> Task.andThen
                                    (\jwt ->
                                        println ("Token for user " ++ String.fromInt userId ++ ": " ++ jwt)
                                    )
                        )
            )
        |> Task.run
```

## Credentials are Secrets (v0.33.0)

Since v0.33.0 every credential argument in `Std.Auth` is the opaque `Secret`
type (`import Sky.Core.Secret as Secret exposing (Secret)`). This includes
passwords, tokens to verify and signing keys. A `Secret` redacts itself in
every log, print and JSON path.

Wrap a credential where it enters the program:

- From the environment, use `Secret.fromEnv "NAME"`.
- From a request, a header or a `Ui.form` submit record, use
  `Secret.fromString form.password` in the server arm or handler. A form
  record field stays a `String` (`[E2010]`).
- In a test or a fixture, use `Secret.unsafeFromString "literal"`.
  `Secret.fromString` with a string literal is a compile error.

`==` on a value that holds a `Secret` is refused (`[E2018]`). A session
token that you keep in a database is stored as its SHA-256
(`Crypto.sha256 (Secret.reveal token)`), and you look it up by that digest.
`signToken` and `signSlidingToken` still return the token as a `String`.

## What's in the surface

`Std.Auth` is intentionally small — these are the operations every app needs and nothing more. Pick the layer that fits your app:

### Layer 1 — primitives (bring your own user table)

If you already have a users table and just want to hash passwords + issue JWTs:

| Function | Type | Notes |
|---|---|---|
| `Auth.hashPassword` | `Secret -> Result Error String` | Argon2id (RFC 9106), 19 MiB, 2 passes, 1 lane, PHC string |
| `Auth.hashPasswordWith` | `PasswordHasher -> Secret -> Result Error String` | Argon2id with raised parameters: `Auth.argon2id \|> Auth.withMemoryKiB n \|> Auth.withIterations t \|> Auth.withParallelism p`. Lower than the defaults is `InvalidInput`. |
| `Auth.hashPasswordCost` | `Secret -> Int -> Result Error String` | bcrypt at an explicit cost, 10 or more (lower only in test mode) |
| `Auth.verifyPassword` | `Secret -> String -> Result Error Bool` | the password, then the stored hash (a `String`). Argon2id or bcrypt hash, constant-time compare |
| `Auth.passwordStrength` | `Secret -> Result Error String` | `"weak" / "fair" / "strong"` category label |
| `Auth.signToken` | `Secret -> a -> Int -> Result Error String` | HMAC-SHA256 JWT, expirySeconds from now; `a` is your claims record / dict. The signing key is an opaque `Sky.Core.Secret` — wrap at the boundary (`Secret.fromEnv "VAR"` / `Secret.fromString runtimeStr`). |
| `Auth.verifyToken` | `Secret -> Secret -> Result Error Value` | the key, then the token (wrap a cookie value with `Secret.fromString`); the verified claims as a `Json.Value`; decode them with `Json.Decode` (`Decode.decodeValue (Decode.field "sub" Decode.string)`). HS256 only, `exp` required, 30 s clock skew. |
| `Auth.verifyTokenWith` | `{ audience : Maybe String, issuer : Maybe String } -> Secret -> Secret -> Result Error Value` | `verifyToken` plus an `aud` / `iss` check |

These return `Result` (synchronous CPU work), so they compose naturally inside any handler:

```elm
import Std.Auth as Auth
import Sky.Core.Result as Result


-- Sign a session token from your own user record
type alias Claims = { sub : Int, role : String }

issueToken : User -> Result Error String
issueToken user =
    Auth.signToken
        secret
        ({ sub = user.id, role = user.role } : Claims)
        86400  -- 24h
```

### Passwords: Argon2id, and old bcrypt hashes

New hashes are Argon2id at the OWASP minimum (`m=19456` KiB, `t=2`, `p=1`, a
16-byte random salt, a 32-byte key), stored as
`$argon2id$v=19$m=19456,t=2,p=1$<salt>$<key>`. `verifyPassword` and `login`
also accept the bcrypt hashes that releases before v0.33.0 stored, and
`login` replaces such a hash (or an Argon2id hash below the defaults) with a
current one on the next successful sign-in. You change nothing.

Argon2id uses memory on purpose. At most 128 MiB of hashing memory is in use
across the process at once (six default hashes), and no more default hashes
than the process has CPUs. Further sign-ins wait for a slot, so a burst
cannot exhaust the host. A hasher above 128 MiB runs alone. When the last
hash of a burst finishes and no other starts within half a second, the
runtime collects and returns the freed memory to the OS (v0.35.7), so a
burst of sign-ins does not leave the process large.

### Tokens

`verifyToken` (and `verifyTokenWith`, the Sky.Spa session cookie, sliding
auth and the console handshake) accepts a token only when its header says
HS256, it carries `exp`, and its `iat` is not in the future, with 30 s of
clock skew. Every refusal is the same `PermissionDenied` ("verifyToken:
invalid token"). The reason is in the server log (`auth.token-refused`), not
in the answer. For a token another service verifies without the shared
secret, sign it with Ed25519: `Auth.signTokenWithClaims (Jwt.eddsa key)
claims`, verified with `Jwt.decode (Jwt.eddsaVerify publicKey) now (Secret.fromString token)`.
`Sky.Core.Jwt` has key floors too: `Jwt.hs256` refuses a secret under 32
bytes, and `Jwt.rs256` / `Jwt.rs256Verify` refuse an RSA key under 2048 bits.

`signToken`'s claims arg is parametric (`a`): pass any record, dict or primitive that has a JSON form (a function, `Secret`, key or handle is refused at compile time). `verifyToken` returns the verified claims as a `Json.Value`; decode the fields you need with `Json.Decode` (since v0.27.0: it used to return any type the call site annotated, an unchecked cast).

### Layer 2 — built-in user table (zero schema work)

If you don't already have a users table, `Auth.register` / `Auth.login` create one for you (`id`, `email`, `password_hash`, `role`, `created_at`) and return `Task` because they touch the database:

| Function | Type | Notes |
|---|---|---|
| `Auth.register` | `Db -> String -> Secret -> Task Error Int` | Creates `users` table on first call. Returns user id. An email that has an account fails as `Conflict`, with no SQL text (v0.35.7). |
| `Auth.login` | `Db -> String -> Secret -> Task Error Int` | Returns the authenticated user id on success. One refusal for an unknown email, a wrong password and a disabled account. Per-email ceiling only. |
| `Auth.loginWith` | `LoginOptions -> Db -> String -> Secret -> Task Error Int` | `login` with per-address limits: `Auth.loginOptions \|> Auth.fromClient ip \|> Auth.withAttemptLimit n windowSeconds` |
| `Auth.setRole` | `Db -> Int -> String -> Task Error ()` | Promote / demote. |

Schema is portable across SQLite and Postgres — the `id` column uses `INTEGER PRIMARY KEY AUTOINCREMENT` on SQLite and `SERIAL PRIMARY KEY` on Postgres automatically. The tables are created once per `Db` handle.

### Sign-in limits

`login` and `loginWith` count failed sign-ins in the app's database (the
table `sky_auth_attempts`, one row per failure per key, keys stored as
SHA-256 hashes, rows older than a day removed). Every replica on that
database shares the counts.

| Key | Limit per window | Applies to |
|---|---|---|
| email and client address | `n` (default 5) | `loginWith` with `fromClient` |
| client address | 20 × `n` (100) | `loginWith` with `fromClient` |
| email | 10 × `n` (50) | `login` and `loginWith` |

The window is 15 minutes unless `withAttemptLimit` says otherwise. The
email ceiling is looser on purpose: a guesser spread over many addresses is
slowed, while the account's owner, on an address of their own, still signs
in until the ceiling is reached. A success clears the pair's count. Over a
limit, the answer is `PermissionDenied` with the domain failure `auth` /
`TooManyAttempts` (`Error.domain`, `Error.retryAfter`), and no password is
checked.

```elm
signIn : Db -> Request -> String -> Secret -> Task Error Int
signIn db req email password =
    Auth.loginWith
        (Auth.loginOptions |> Auth.fromClient (Server.clientIp req) |> Auth.withAttemptLimit 5 900)
        db
        email
        password
```

Precedence: `withAttemptLimit` in code, then `SKY_AUTH_LOGIN_MAX_ATTEMPTS`
(it may only lower the default `n`, follows the `[env]` prefix, and is not
read when the code calls `withAttemptLimit`), then the default.
`withAttemptLimit` takes 1 to 1000 attempts and a window of 1 second to 1
day. The address is counted without its port, and an IPv6 address by its
/64. Pass `Server.clientIp req`: it is the peer, or the address a trusted
proxy (`App.withTrustedProxies`) names, never a header the client set.

## Walkthrough — register / login / protected route

A complete `Sky.Http.Server` flow. Three handlers: register a user, log them in (set a cookie), and gate a route on the cookie.

```elm
module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Task as Task
import Sky.Core.Dict as Dict
import Sky.Http.Server as Server
import Sky.Http.Server exposing (Request, Response)
import Std.Auth as Auth
import Std.Db as Db
import System
import Sky.Core.Secret as Secret
import Sky.Core.Error as Error exposing (Error)
import Sky.Core.Result as Result
import Sky.Core.Json.Decode as Decode


secret =
    Secret.fromEnv "AUTH_SECRET"


main =
    Db.connect ()
        |> Task.andThen
            (\db ->
                Server.listen 8000
                    [ Server.post "/register" (handleRegister db)
                    , Server.post "/login"    (handleLogin db)
                    , Server.get  "/me"       (handleMe db)
                    ]
            )


-- POST /register — creates a user, returns the new id
handleRegister : Db -> Request -> Task Error Response
handleRegister db req =
    case ( Server.formValue "email" req, Server.formValue "password" req ) of
        ( "", _ ) ->
            Task.succeed (Server.withStatus 400 (Server.text "email + password required"))

        ( _, "" ) ->
            Task.succeed (Server.withStatus 400 (Server.text "email + password required"))

        ( email, password ) ->
            Auth.register db email (Secret.fromString password)
                |> Task.andThen
                    (\uid ->
                        Task.succeed
                            (Server.json ("{\"id\":" ++ String.fromInt uid ++ "}"))
                    )


-- POST /login — verifies, signs a token, sets it as an HttpOnly cookie.
-- The attrs are spelled out with `withCookie name value attrs resp`. A
-- cookie built with `Server.cookie name value` and added with
-- `Server.addCookie` gets `Path=/; HttpOnly; SameSite=Lax`, and the runtime
-- adds `Secure` on its own signals (see "Production checklist").
handleLogin : Db -> Request -> Task Error Response
handleLogin db req =
    case ( Server.formValue "email" req, Server.formValue "password" req ) of
        ( "", _ ) ->
            Task.succeed (Server.withStatus 400 (Server.text "email + password required"))

        ( _, "" ) ->
            Task.succeed (Server.withStatus 400 (Server.text "email + password required"))

        ( email, password ) ->
            Auth.login db email (Secret.fromString password)
                |> Task.andThenResult
                    (\uid -> Auth.signToken secret { sub = uid } 86400)
                |> Task.andThen
                    (\token ->
                        Task.succeed
                            (Server.text "ok"
                                |> Server.withCookie "sky_auth" token "Path=/; HttpOnly; Secure; SameSite=Lax"
                            )
                    )


-- GET /me — reads the cookie, verifies, returns the claims


handleMe : Db -> Request -> Task Error Response
handleMe db req =
    case Server.getCookie "sky_auth" req of
        Just token ->
            case Auth.verifyToken secret (Secret.fromString token) |> Result.andThen (Decode.decodeValue (Decode.field "sub" Decode.int)) of
                Ok sub ->
                    Task.succeed (Server.json ("{\"sub\":" ++ String.fromInt sub ++ "}"))

                Err _ ->
                    Task.succeed (Server.withStatus 401 (Server.text "invalid token"))

        Nothing ->
            Task.succeed (Server.withStatus 401 (Server.text "not signed in"))
```

`Task.andThenResult` is the bridge that chains `Auth.signToken` (Result) after `Auth.login` (Task) without nested case-matching. See [Effect Boundary](../../AGENTS.md#language-essentials) for the bridge cheatsheet.

> The `Server.withCookie "sky_auth" token "…"` above sets a **fixed-expiry**
> cookie, which is the right shape for this Sky.Http.Server flow. For a
> **rolling** Sky.Live session that re-issues on activity under an absolute cap,
> use `Auth.signSlidingToken` + `Live.withAuthSliding` + the builder-owned
> `Auth.setSlidingCookie` setter instead — a hand-rolled `Server.withCookie` for
> the sliding cookie is unsupported (its attributes would drift from the
> re-issue). See [Sliding session tokens](#sliding-rolling-session-tokens).

## Configuration — there is no `[auth]` section

**`Std.Auth` is not configured from `sky.toml`.** It is a library: `signToken`
takes the secret + TTL as **arguments**, and your handler sets the session
cookie (`Server.withCookie`). There was nothing for a config layer to seed, so
the inert `[auth]` block (`driver` / `cookieName` / `tokenTtl`) was **deleted** —
it was parsed, seeded into `SKY_AUTH_*` and read by nothing for four minor
versions. A residual `[auth]` key now raises the standard inert-key build
warning.

Configure `Std.Auth` from your own code, reading whatever environment variables
you choose at the call site:

```elm
secret = Secret.fromEnv "SKY_AUTH_TOKEN_SECRET"   -- opaque Secret; redacts itself in logs
ttl    = System.getenvOr "SKY_AUTH_TOKEN_TTL" "86400" |> String.toInt |> Result.withDefault 86400

token  = Auth.signToken secret claims ttl
```

These `SKY_AUTH_*` reads are a **convention in your code**, not runtime settings —
nothing in `runtime-go/` reads them, and the compiler no longer seeds any of
them from `sky.toml`. Set them in the environment (shell, `.env`, secret
manager).

> **`SKY_AUTH_TOKEN_SECRET` is an environment variable, never a config-file
> value.** No runtime check reads it: `Auth.signToken` takes the secret as an
> argument and refuses one shorter than 32 bytes. `sky init` writes the name
> into the generated `.env`, and `sky doctor` checks its length in a project
> that imports `Std.Auth`. Putting a signing key in a committed file is the worst
> outcome — it is ignored *and* leaked.

**Never commit a real secret.** `SKY_AUTH_TOKEN_SECRET` lives in `.env`
(gitignored) for local dev and in the deployment env for production.

## Production checklist

- **Rotate `SKY_AUTH_TOKEN_SECRET` periodically.** All outstanding tokens become invalid on rotation. Plan a deploy window.
- **Minimum 32 bytes** for the secret. `Auth.signToken` and `verifyToken` refuse a shorter secret with an error. `Jwt.hs256` has the same floor.
- **`Secure` is not in the attribute default — the runtime adds it, on two
  signals.** A cookie built with `Server.cookie name value` and added with
  `Server.addCookie` gets `Path=/; HttpOnly; SameSite=Lax`
  (`Server_withCookie` in `runtime-go/rt/rt.go`), with no `Secure` in the
  string. (Before v0.27.0 `withCookie` was typed `any` and took this shape as
  its two- and three-argument forms; it is now the four-argument form only.) The runtime then
  adds `; Secure` when either signal is true (`cookieSecureFor` in
  `runtime-go/rt/cookie_secure.go`):

  1. **the response goes back over HTTPS** — direct TLS,
     `X-Forwarded-Proto: https`, or `X-Forwarded-Ssl: on`; or
  2. **the production gate is on** — `ENV` (or `<PREFIX>_ENV`) set to
     anything that is not `dev` / `development` / `local`
     (`productionFromEnv` in `rt/observability.go`).

  Signal 1 is checked at the point the response is written, where the
  request is in hand, so it covers a deployment that forgot to set `ENV`
  but does terminate TLS. **Neither signal fires under `sky run` on
  `http://localhost`, or in CI over plain HTTP with no `ENV`** — and that
  is deliberate: a `Secure` cookie on a plain-HTTP origin is never sent
  back, so adding it there would break every local login. If your CI or
  staging tier serves auth over plain HTTP, the cookie has no `Secure`
  attribute and nothing will tell you.

  Cookies whose name carries the `__Host-` / `__Secure-` prefix, and any
  cookie sent `SameSite=None`, are `Secure` unconditionally — the spec
  requires it.

  To pin the attributes yourself, use `Server.withCookie name value attrs
  resp` (`String -> String -> String -> Response -> Response`), which passes your string
  through (the runtime may still append `; Secure`, never a second copy) —
  that is what the login handler above uses:

  ```elm
  resp |> Server.withCookie "sky_auth" token "Path=/; HttpOnly; Secure; SameSite=Strict"
  ```

  `Server.cookie` is **not** an override: it takes only a name and a value
  (`Server_cookie` in `rt.go`) and carries no attribute control at all; add
  it to a response with `Server.addCookie : Cookie -> Response -> Response`.

  > This bullet used to read "`Server.withCookie` defaults to
  > `HttpOnly; Secure; SameSite=Lax`. Use `Server.cookie` to override" —
  > both halves false. A reader following it shipped a session token with
  > no `Secure` attribute and had no way to notice, because the named
  > remedy has no parameter that could have fixed it.
  >
  > It was then corrected to say `Secure` is added "only when the process
  > is in production", which was accurate at the time and is now too
  > narrow: the decision moved to the point the response is written, so
  > the HTTPS signal applies as well. Line-number citations were dropped
  > in the same pass — they were stale within a day.
- **Password hashing**. The Argon2id default is the OWASP minimum. Raise it with `Auth.hashPasswordWith` if you can spare the memory and latency. `hashPasswordCost` (bcrypt) refuses a cost below 10 outside test mode.
- **Sign-in limits**. Use `Auth.loginWith` with `Auth.fromClient` so one address cannot try many passwords. Also rate-limit `/register` with [`Sky.Http.Middleware.withRateLimit`](../stdlib.md).
- **No test variables in production**. With `ENV` set to a production value the app refuses to start while `SKY_TEST_*`, `SKY_EMAIL_DRY_RUN` or `SKY_LEAK_PROBE_TOKEN` is set.
- **Validate password strength at registration**. `Auth.passwordStrength password` returns `Result Error String` where the body is `"weak" / "fair" / "strong"`; reject `"weak"` at registration as a baseline.

## Security-critical kernels require typed arguments

Every public Auth kernel (`hashPassword` / `hashPasswordCost` / `passwordStrength` / `signToken` / `verifyToken` / `register` / `login` / `setRole`) is typed, and the checker holds every slot to its type at compile time: a `String` slot to `String` and, since v0.33.0, a credential slot to `Secret`. Application code cannot bind an untyped kernel (`Ffi.kernel` is `[E1011]`), and since v0.27.0 an `any` in your own signature is filled from the body, so a non-String value is a type error, not a runtime surprise.

```elm
bridge : any
bridge = 42

main =
    case Auth.hashPassword (Secret.fromString bridge) of   -- E2001
        Ok h  -> println h
        Err _ -> println "bad"
```

```text
-- TYPE ERROR ----------------------------------- src/Main.sky:13:10 [E2001]
[main] type mismatch: `String` vs `Int`. `bridge`'s signature uses `any`. Since
v0.27.0 each `any` in a signature is filled from the body, so `bridge : Int`.
```

The fix is always to annotate the bridging binding with a concrete type (`String`, or a type alias whose body is `String`) before it reaches the kernel.

**Runtime defence in depth.** If a non-String value reaches the kernel through some other path (an FFI return whose Go type doesn't match its Sky annotation, etc.), the runtime returns a typed Err with a **fixed** message — `<kernel>: expected String`. The actual Go type of the offending value is captured in a server-side audit log (`[WARN] auth.boundary kernel=<tag> goType=<%T> reason=non-string-arg`) and **never** leaks into the user-visible error message. That blocks the timing / log-scraping reconnaissance an attacker would otherwise use to learn how the upstream binding is shaped.

## Sky.Live integration

Inside a Sky.Live app, the auth flow lives in `update`:

```elm
type Msg
    = SubmitLogin LoginForm
    | LoginResult (Result Error Int)


update msg model =
    case msg of
        SubmitLogin form ->
            ( { model | loading = True }
            , Cmd.perform (Auth.login model.db form.email (Secret.fromString form.password)) LoginResult
            )

        LoginResult (Ok userId) ->
            ( { model | session = Just userId, loading = False }, Cmd.none )

        LoginResult (Err _) ->
            ( { model | error = Just "invalid credentials", loading = False }, Cmd.none )
```

`form.password` is a `String` field of the submit record (`[E2010]`).
`Secret.fromString` wraps it where it enters the program, in the server arm.
For password fields specifically, see [the form-with-passwords pattern](../../AGENTS.md#pinned-defaults--the-preferred-way-to-write-sky) — submit on form submit, never round-trip the secret through Model.

## Sliding (rolling) session tokens

A fixed-expiry token forces a bad trade: a **short** `exp` logs active users
out mid-session; a **long** `exp` means a stolen token is valid for the whole
window. Sky.Live offers an **opt-in sliding token** that re-issues a fresh short
window on activity — so an active user stays signed in while an **idle** token
still lapses on schedule — under a hard **absolute-lifetime cap** that no amount
of activity can extend.

It has three parts:

1. **`Auth.signSlidingToken secret claims { windowSeconds, maxLifetimeSeconds }`**
   — issue the token at login. It stamps `iat`, `exp = iat + windowSeconds`,
   `aexp = iat + maxLifetimeSeconds` (the immutable cap), and `w = windowSeconds`
   as its own signed claim. It rejects `windowSeconds > maxLifetimeSeconds` with
   an `Err`.
2. **`Live.withAuthSliding { cookie, secretEnv, sameSite, revokedCheck }`** — the
   builder that mounts the re-issue middleware and OWNS the cookie's attributes.
3. **`Auth.setSlidingCookie req token resp`** (the token is a `Secret`) — the builder-owned setter the
   **login handler** uses to write the cookie with the SAME attributes the
   re-issue will use.

The one-line opt-in. `Live.withAuthSliding` is a **Sky.Live low-level builder** —
`Std.App` composes Sky.Live but does not surface this sliding-session hook, so mount
it on a `Std.Live` app directly (a Sky.Live app with a login `api` route):

```elm
secret =
    Secret.fromEnv "SKY_AUTH_TOKEN_SECRET"


-- login handler: sign a sliding token and set it with the builder-owned setter
login req =
    case Auth.signSlidingToken secret { sub = "42" } { windowSeconds = 900, maxLifetimeSeconds = 86400 } of
        Ok token ->
            Task.succeed (Server.json "{\"ok\":true}" |> Auth.setSlidingCookie req (Secret.fromString token))

        Err _ ->
            Task.succeed (Server.withStatus 500 (Server.text "sign failed"))


main =
    Live.app
        (Live.config
            { init = init, update = update, view = view
            , subscriptions = subscriptions
            , routes = [ Live.route "/" Home, Live.api "POST /login" login ]
            , notFound = Home
            }
            |> Live.withAuthSliding
                { cookie = "sky_auth"
                , secretEnv = "SKY_AUTH_TOKEN_SECRET"
                , sameSite = "Strict"
                , revokedCheck = Nothing
                }
        )
```

**The login handler MUST use `Auth.setSlidingCookie`, not a hand-rolled
`Server.withCookie`.** The middleware re-issues the cookie on later requests, but
it **cannot read cookie attributes off a request** — browsers send only
`name=value`, never `Path` / `SameSite` / `Secure`. So the login setter and the
re-issue both build the cookie from the ONE config the builder registered
(`Path=/`, HttpOnly, the builder's `SameSite`, `Secure` by the shared
`cookieSecureFor` rule, and the sliding Max-Age). A hand-rolled
`Server.withCookie` for the sliding cookie would drift from the re-issue's
attributes and is **unsupported**.

`secretEnv` is the **name** of the environment variable holding the HMAC secret
— never the secret value. The operator owns it; the middleware reads it at
request time.

### The stolen-token exposure delta

This is the standard sliding-session trade-off, stated plainly: **continuous use
of a stolen token slides it all the way to `aexp`, not just to the next `exp`.**
An attacker who keeps a stolen token active holds the session until the absolute
cap — the window does not save you against *continuous* abuse; it only expires an
*idle* token. Two things bound the exposure:

- **The absolute cap (`maxLifetimeSeconds`).** No activity extends the token past
  `aexp`. Pick a cap you are willing to have a stolen token live to.
- **`revokedCheck` — a per-subject revocation hook** `sub -> Task Error Bool`,
  consulted at **re-issue time only** (not per request — the hot path stays
  cheap). Return `True` to stop the slide; the token then lapses at its current
  `exp`. Wire it to your "session revoked / password changed / user disabled"
  check so a compromised session can be cut off within one window instead of
  waiting for the cap. If you pass `Nothing`, there is no check and
  **revocation latency equals `maxLifetimeSeconds`** — so keep the cap short when
  you skip the hook. (A revocation-check error fails **closed**: the slide stops,
  the token still lives to its current `exp`.)

### The SSE caveat

The token slides on **interaction** — an event `POST` or a page `GET`, where the
server writes response headers — **not on the SSE heartbeat.** An SSE stream's
headers are written once, at connect, so the heartbeat that keeps the *server*
session alive cannot re-issue the *cookie* mid-stream (the same limitation the
Sky.Live session cookie has). A tab that sits idle under a live SSE longer than
`windowSeconds` between interactions will let its auth token lapse. **Set
`windowSeconds` comfortably above your expected SSE-idle gaps** (a few minutes of
inactivity between clicks is typical; `900` = 15 min is a reasonable floor).

## User revocation & suspension (PULL model)

Sliding `revokedCheck` stops a *token* from re-issuing, but it does nothing for a
session that is already live inside a Sky.Live app. For that — "log this user
out **now**", "ban this account" — Sky ships a **pull-model** revocation gate:
the state lives in one shared table, and every session checks **itself** against
it on each interaction, with no broker, no cross-instance fan-out, and no
session index.

There are **two independent states**, and the distinction matters:

| API | Meaning | Enforced by |
|---|---|---|
| `Auth.revokeUser db userId` | **Kill existing sessions/tokens.** Stamps `revoked_at = now`. Anything issued *before* now stops working; a **fresh login afterwards is fine**. Revoke ≠ ban. | The session gate + the sliding `revokedCheck` (wire it to `Auth.isRevoked`). |
| `Auth.disableUser db userId` | **Ban the account.** Sets `users.disabled_at`. The user **cannot log in again** (refused with the same answer as a wrong password, after the password check) and any live session is evicted. Reverse with `Auth.enableUser`. | `Auth.login` + the session gate. |

Read the combined verdict with `Auth.userAccessState db userId issuedAt : Task Error AccessState` (`Active` / `Revoked` / `Disabled`, with `Disabled` taking precedence), or the booleans `Auth.isRevoked` / `Auth.isDisabled`.

### Signing out one session is not revoking the user

`Auth.revokeUser` ends **every** session and token of a user issued before now:
the user is signed out on every device. A normal sign-out ends **one** session,
and it must end it on the server, not only in the browser. Clearing a cookie
does not stop a copy of that cookie that someone took earlier.

| Where the session lives | Sign-out that ends it on the server |
|---|---|
| Sky.Live (`sky_sid` is a random id for a server-side session) | `Live.endSession ()`. The id is dead in the shared store; a copy of the cookie gets a fresh, signed-out session. |
| Sky.Spa auto-split (`sky_sid` is a signed token the split backend mints) | Automatic. Clearing the `Session` field in the client (or a server branch that changes it) ends the token's session id in the session store, so a copy of the cookie is refused. Use a shared store with several replicas. See [Sign-out ends the signed session](../skyspa/auto-split.md#25-sign-out-ends-the-signed-session-v0270). |
| A token the app mints itself (`Auth.signToken` / `signSlidingToken` in its own cookie) | The token is stateless: it is valid until its `exp`, whoever holds it. Keep its lifetime short (a sliding token with a small `windowSeconds`), and on a sign-out that must end every copy, call `Auth.revokeUser` and check `Auth.isRevoked db sub iat` (or the sliding `revokedCheck`) on each request. |

### Wiring it into a Sky.Live app

Three steps:

1. **Register the gate** with `Live.withRevocation db` — hand it the **same `Db`
   you pass to `Std.Auth`** (the shared table lives there, *not* on the session
   store, which defaults to in-memory and is not shared across replicas). This
   is the enabling signal: until you call it, the gate is inert and public
   apps pay nothing.
2. **Bind sessions to users at login** with `Live.bindSessionUser userId`
   (performed as a `Cmd`), so the gate has a subject to check. A sliding-auth
   (token) app **auto-binds** from the verified token `sub` and never needs
   this call; a session-based app must make it. A session that reaches the gate
   **unbound** under an enabled gate raises a **loud runtime warning** and
   `sky doctor` lint — it is never silently treated as allowed.
   Binding a user (the first bind, and every change to a different user) also
   moves the session to a **new session id**, so an id planted in the browser
   before sign-in is dead afterwards (session fixation); see
   [Session ids change at sign-in](../skylive/overview.md#session-ids-change-at-sign-in).
   Sign out with `Live.endSession ()`: it ends the session, its durable snapshot
   and its binding.
3. **Revoke / disable** from an admin action. **Sky provides the mechanism; your
   app owns the "is the caller an admin?" authorization** — call `revokeUser` /
   `disableUser` only after your own admin check.

Like sliding tokens, `Live.withRevocation` / `Live.bindSessionUser` are **Sky.Live
low-level builders** not surfaced through `Std.App`, so wire them on a `Std.Live` app
directly:

```elm
import Std.Live as Live exposing (app, config, withRevocation, bindSessionUser)
import Std.Auth as Auth

-- At login, bind the session so revocation can reach it:
update msg model =
    case msg of
        LoggedIn userId ->
            ( { model | user = Just userId }
            , Cmd.perform (Live.bindSessionUser userId) (\_ -> Ignore)
            )
        -- Admin action (gate on YOUR OWN is-admin check first):
        AdminRevoke targetId ->
            ( model, Cmd.perform (Auth.revokeUser model.db targetId) (\_ -> Ignore) )
        AdminBan targetId ->
            ( model, Cmd.perform (Auth.disableUser model.db targetId) (\_ -> Ignore) )

main =
    app
        (config { init = init, update = update, view = view
                , subscriptions = subscriptions
                , routes = [ {- … -} ], notFound = Home }
            |> Live.withRevocation db   -- the SAME db Std.Auth uses
        )
```

On a `Revoked` / `Disabled` verdict the session is **evicted**: its goroutines
(tickers, subscribers, in-flight `Cmd.perform` completions) are retired, its
blob is dropped from the store, and the browser gets the standard
`session-lost` signal (a full reload). The gate sits inside the one dispatch
funnel every mutation path shares, so a revoked session **mutates nothing** —
not even a `Sub.every` tick or a completing effect races through.

### `userId` is a String — key it exactly

The admin APIs take a **`String`** user id, not an `Int`. That is deliberate:
an OAuth subject is a string, and a numeric id passed as a String is stored
**exactly**. A numeric JWT `sub` decodes as a float64 and **loses precision
above 2⁵³** — so if your ids can get that large, carry them as Strings
end-to-end. The runtime canonicalises every id (string verbatim; an integer to
its decimal text) on **both** the write and the read, so `revokeUser db 42`-style
callers and the gate never disagree.

### Read freshness and the ≤TTL latency knob

The gate reads `revoked_at` / `disabled_at` **fresh from the shared table on
every evaluation** by default, so a revoke on replica A stops a dispatch on
replica B immediately — the verdict is **never** stored on the session blob. If
The window is `0`: a fresh read every time — instant, at the cost of one
indexed point-lookup per interaction. Since v0.33.0 no setting raises it: a
cache window would let a revoked session act for up to that long on another
replica, no code builder sets one, and **`SKY_LIVE_REVOCATION_CACHE_TTL`** may
only lower the window, so a positive value is logged once and ignored. A same-replica `revokeUser` / `disableUser`
invalidates that user's cache entry immediately regardless of the TTL.

## Second factors: TOTP and passkeys (v0.34.0)

PCI DSS 8.4 asks for multi-factor authentication for administrative access.
Two modules add a second factor after the password sign-in. Both keep their
data in the app's database (tables `sky_auth_totp`, `sky_auth_recovery`,
`sky_auth_passkeys`, `sky_auth_passkey_users`,
`sky_auth_webauthn_challenges`, created on first use), count failed tries
against the user (5 per 15 minutes, then `PermissionDenied` with
`"auth"` / `"TooManyAttempts"`, shared by both factors and by every
replica), and write a `Std.Audit` event for every change and every use.

### `Std.Auth.Totp`: an authenticator app (RFC 6238)

```elm
import Std.Auth.Totp as Totp

factor : Db -> Totp.Totp
factor db =
    Totp.totp db (Secret.fromEnv "TOTP_KEY") "Acme"
```

1. `Totp.enrol (factor db) userId user.email` starts an enrolment and returns
   `{ secret, uri }`. Show `uri` as a QR code (`Std.Qr`) and `secret` for
   manual entry, once. A user with a confirmed authenticator gets
   `Conflict`: `Totp.remove` it first.
2. `Totp.confirm (factor db) userId code` turns the factor on with the first
   code from the app (within 15 minutes) and returns ten recovery codes
   (`ABCDE-FGHIJ`). Show them once.
3. At sign-in, after `Auth.loginWith`, call `Totp.verify (factor db) userId code`.
   `Totp.useRecoveryCode` takes a recovery code in its place.

Codes are 6 digits for 30 seconds (HMAC-SHA-1), which every authenticator app
reads. `verify` accepts one step of clock drift either side
(`Totp.withWindow` sets 0 to 3), and a code works once: a step at or before
the last accepted step is refused, also when two requests race. The secret
(20 random bytes) is stored sealed with XChaCha20-Poly1305 under a key
derived from the `Secret` you pass (32 bytes or more, keep it out of the
database). Recovery codes are stored only as SHA-256 hashes, and each works
once. `Totp.recoveryCodes` makes a new set and ends the old one.
`Totp.code` gives the RFC 6238 code for a raw key at a time (the RFC test
vectors pass for SHA-1, SHA-256 and SHA-512).

Audit actions: `auth.totp.enrolStart`, `auth.totp.enrol`,
`auth.totp.verify`, `auth.totp.remove`, `auth.recovery.use`,
`auth.recovery.regenerate`.

### `Std.Auth.Passkey`: WebAuthn passkeys (experimental)

Only a program that calls a `Passkey` function links go-webauthn: the build
sets the Go tag `sky_passkey` for it, and every other binary carries none of
it.

A passkey is a key pair on the user's device. The browser signs a challenge
from the server, and the signature names the site, so a phishing page cannot
use it. The server half checks the answer with
[go-webauthn](https://github.com/go-webauthn/webauthn): the challenge, the
origin, the relying party, user verification, the signature and the sign
count. The browser half is a script the runtime serves at
`/_sky/passkey.js` (`Passkey.scriptUrl`), a widget island named
`"sky-passkey"` (`Passkey.islandName`). It runs under the strict
Content-Security-Policy on Sky.Live and Sky.Spa.

```elm
import Std.Auth.Passkey as Passkey

rp : Passkey.RelyingParty
rp =
    Passkey.relyingParty "app.example.com" "Acme" [ "https://app.example.com" ]

-- In the view, once:
Ui.island { name = Passkey.islandName, id = "passkey", props = Encode.object [] }
    [ Ui.onIslandEvent "passkey" Passkey.answerDecoder PasskeyAnswer ]

-- In the head: the script, after the Sky client.
Html.node "script" [ HA.src Passkey.scriptUrl, HA.attribute "defer" "" ] []
```

The flow, in `update`:

1. Begin on the server: `Passkey.beginRegistration db rp userId user.email`
   (a signed-in user adds a passkey) or `Passkey.beginSignIn db rp Nothing`
   (a sign-in with no user name; `Just userId` for a second factor). Each
   returns a `Challenge { id, options }`.
2. Ask the browser: return `Passkey.create "passkey" challenge` or
   `Passkey.get "passkey" challenge` from the arm that gets the challenge.
3. The answer arrives as the island event `"passkey"`. When `ok`, pass the
   `response` to `Passkey.finishRegistration db rp challengeId "Laptop" response`
   (returns the credential id) or `Passkey.finishSignIn db rp challengeId response`
   (returns the user id). When not `ok`, `error` is the browser's error name
   (`NotAllowedError` when the user cancelled).

A ceremony works once and expires after 5 minutes. A credential whose sign
count goes backwards (a cloned authenticator) is refused. `Passkey.list` and
`Passkey.remove` manage a user's passkeys. Audit actions:
`auth.passkey.register`, `auth.passkey.signIn`, `auth.passkey.remove`.

**Sky.Spa.** `Challenge` and `Answer` cross the wire in a Msg like a
project record (the split derives their codecs).
`rust/crates/sky/tests/fixtures/mfa-e2e` is a full app, on both targets.

**Tests.** `runtime-go/rt/auth_passkey_test.go` registers and signs in with
a software authenticator (P-256, `none` attestation) and checks the
refusals (another origin, a used ceremony, a sign count that goes back, an
expired ceremony). `scripts/mfa-e2e.sh` signs in with TOTP and with a
passkey in Chromium with a virtual authenticator, on Sky.Live and Sky.Spa.

## Audit events (v0.34.0)

Every sign-in, sign-out and account change writes a `Std.Audit` event, so
the app has an audit trail with no extra code:

| Call | Action | Outcome |
|---|---|---|
| `Auth.login`, `Auth.loginWith` | `auth.signIn` | `Success`, or `Denied` for a wrong password, an unknown email, a locked account and too many attempts |
| `Auth.signOut db userId` | `auth.signOut` | `Success` |
| `Auth.register` | `auth.register` | `Success`, or `Failure` (the email is taken) |
| `Auth.setRole`, `revokeUser`, `disableUser`, `enableUser` | `auth.roleChange`, `auth.revoke`, `auth.disable`, `auth.enable` | the result of the change |

The events go to the log `Audit.install` names, else to stdout as JSON lines
(v0.34.2; v0.34.0 wrote the table `sky_audit_events` in the same database:
install a log with `Audit.store db` to keep that). Refused `loginWith` sign-ins
that carry a client address are merged per account and address into one
event per minute with a `count`; `login` (no address) is never merged. The action takes its place in
the audit queue before it runs: a full queue refuses the sign-in or the
change with `"audit"` / `"Backpressure"`, and a sign-in returns the user id
only after its event is written. `Auth.signOut` only writes the event: end
the session as the table above shows. See
[security/audit-log.md](../security/audit-log.md).

## See also

- [`examples/12-skyvote`](../../examples/12-skyvote/) — full Sky.Live voting app with email + password auth
- [`examples/13-skyshop`](../../examples/13-skyshop/) — multi-role auth (customer / artist / admin) on Firestore
- [`examples/17-skymon`](../../examples/17-skymon/) — admin-only dashboard with JWT-cookie session
- [Sky.Db overview](../skydb/overview.md) — the database layer Auth.register / Auth.login uses
- [Standard library reference](../stdlib.md) — full kernel surface
