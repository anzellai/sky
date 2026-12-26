# [E2021] CREDENTIAL AS STRING

A warning. A record field or a function parameter holds a credential (a
password, an API key, a token) as a `String`.

```text
warning: src/Main.sky:8:7: [E2021] `apiKey : String` holds a credential as a
String. Make it a `Secret` (import Sky.Core.Secret as Secret exposing (Secret)): it
redacts itself in logs and JSON, and the build keeps it out of the browser.
Wrap it where it enters with Secret.fromEnv / Secret.fromString, and call
Secret.reveal only where a call needs the text. See
docs/errors/E2021-credential-as-string.md
```

Added in v0.33.0. The build does not stop. `sky check --format json` reports it
with `"severity": "warning"` and `"code": "E2021"`.

## Why

A `String` prints as itself. A credential held as a `String` reaches a log line,
a JSON body, an error message or a `web:app` model, and nothing in the build
says so. `Sky.Core.Secret.Secret` is opaque: it prints and encodes as
`<redacted>`, the build refuses it in a `Codec`, a `web:app` model, a Msg and a
topic, and `==` on it is `[E2018]` (compare with `Crypto.constantTimeEqual`).

## What it covers

The check reads the declared types in your own modules (never the stdlib or a
dependency). It warns when both of these hold:

- The declared type is `String` or `Maybe String`, in a record field (a type
  alias, a constructor payload or an annotation) or in a top-level function's
  annotation, at the position of a named parameter.
- The name has a credential word as its head noun: `password`, `passwd`, `pwd`,
  `passphrase`, `passcode`, `secret`, `token`, `credential`, `bearer`,
  `apiKey` / `api_key`, `privateKey`, `accessKey`, `signingKey`,
  `encryptionKey`, `masterKey`. The match is on the words of the name, in any
  case, so `newPassword`, `refresh_token`, `clientSecret` and `secretHex` warn.

It does not warn on:

- A name about a credential, where another word follows the credential word:
  `passwordHash`, `tokenUrl`, `tokenCount`, `apiKeyName`, `tokenExpiresAt`.
  Only a word that names the value itself may follow (`passwordConfirm`,
  `apiKeyValue`, `secretHex`).
- `csrfToken` / `xsrfToken` and the pagination cursors (`pageToken`,
  `nextPageToken`, `continuationToken`).
- A top-level parameter named only `token` that the function reads as a lexer
  or parser token (v0.34.5): its body compares it (`==`, `/=`) with a string or
  char literal of at most 8 characters, or cases on it with such a literal
  pattern. `isHash token = token == "#"` and `case token of "let" -> …` do not
  warn. A real credential is never that short, so `token == "dev-token-1234567"`
  still warns, and so do `"Bearer " ++ token` and a more specific name such as
  `accessToken`. Record fields stay strict: a field named `token` warns.
- A `Ui.form` submit record. Its fields must be `String` (`[E2010]`), so the
  record is the payload of the constructor passed to `onSubmit`
  (`Ui.onSubmit DoSignIn`, with `DoSignIn SignInForm` or
  `DoSignIn { password : String }`) and is not reported.

Each field or parameter warns once.

## How to fix it

Make it a `Secret` where it enters the program, and keep it one:

```elm
-- doc-example: skip
import Sky.Core.Secret as Secret exposing (Secret)

type alias Config =
    { apiKey : Secret }

config : Config
config =
    { apiKey = Secret.fromEnv "PAYMENTS_API_KEY" }
```

A value from a request or a form goes through `Secret.fromString` at the server
boundary:

```elm
-- doc-example: skip
DoSignIn form ->
    signIn form.email (Secret.fromString form.password)
```

Pass the `Secret` to the stdlib functions that take one (`Http.withBearer`,
`Http.withApiKey`, `Auth.signToken`, the `Crypto` keys). Call `Secret.reveal`
only at the one call that needs the text. To store a credential, hash a
password with `Std.Auth`, and seal any other secret with `Crypto.xchachaSeal`.

Since v0.33.0 the credential arguments of `Std.Auth` (passwords and tokens to
verify), `Jwt.decode`, `Middleware.withBasicAuth` and `Std.Email` (API keys,
the SES secret and the SMTP password) take a `Secret`.

A session or verification token that you keep in a database is stored as its
SHA-256, not as the token. Look it up by the digest:

```elm
-- doc-example: skip
tokenDigest : Secret -> String
tokenDigest token =
    Crypto.sha256 (Secret.reveal token)
```

If the name is not a credential (a parser token, for example), rename it so its
last word says what it is (`lexeme`, `tokenKind`).
