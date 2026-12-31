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
  `DoSignIn { password : String }`) and is not reported. The constructor may
  reach `onSubmit` through a helper's parameter (v0.35.1): `signInForm
  DoSignIn` with `signInForm toMsg = Ui.form [ Ui.onSubmit toMsg ] …`, also
  through a second helper, and the helper's annotation (`signInForm :
  (SignInForm -> Msg) -> Element Msg`) names the record too.
- A field of the `Msg` type, or of a type a Msg holds (v0.35.1). A `web:app`
  Msg crosses the wire and the build refuses a `Secret` in it, so the payload
  is what the page sends, like a form record. The server arm that receives it
  wraps it with `Secret.fromString`. The `Msg` type is the union named `Msg`
  and the first argument type of `update`'s annotation.
- A function parameter whose every use is an argument of a constructor of the
  `Msg` type or of a type the Msg holds, matched by the constructor's name
  (v0.35.3). In `view model token = Ui.form [ Ui.onSubmit (Submit
  token) ] …`, `token` (a reset token the page reads from its URL) only becomes
  a Msg payload, which does not warn (above), and the update arm wraps it with
  `Secret.fromString`. A pipeline into the constructor (`token |> Submit`) and
  a field of a record payload (`Submit { token = token }`) count too. A parameter that is also used another way (`"Bearer " ++
  token`) still warns.

Each field or parameter warns once.

## Where a `Secret` is refused

The build refuses a `Secret` in a type a `Codec` describes and in the model of
a client app (`web:app` and the native targets), because neither has a place
for a value that must not be written out. There the warning does not ask for a
`Secret` (v0.35.1). It names the pattern that works:

- **A codec row.** A field of a type that a `Codec`, `Store` or `Table`
  annotation names, that `Codec.object` builds, or that such a type holds (a
  stored row, `Std.Session` state):

  ```text
  warning: src/Main.sky:12:7: [E2021] `token : String` holds a credential as a
  String in a type a Codec describes, and the program decodes, stores or
  composes that codec. A Codec refuses a `Secret`, so do not store the
  credential itself: store its digest (a field such as `tokenDigest`, from
  Crypto.sha256 (Secret.reveal token), and look the row up by the digest), or
  seal it with Crypto.xchachaSeal (a field such as `tokenSealed`) when the
  program must read it back. A codec used only with Codec.toJson / toValue /
  toXml (a response body) does not warn. See
  docs/errors/E2021-credential-as-string.md
  ```

  A field named for the digest or the sealed value (`tokenDigest`,
  `tokenSealed`) is not a credential name, so the warning goes away.

- **A codec the program only sends** (v0.35.6). A top-level `name : Codec T`
  whose every use is the codec argument of `Codec.toJson`, `Codec.toValue` or
  `Codec.toXml` (a JSON response that hands a bearer token to the client)
  does not warn, and nor does a type only such codecs describe. A Codec
  refuses a `Secret`, so there is nothing to change in the codec. The check
  does not follow the JSON text: if you store it (`Db.exec` with
  `Codec.toJson c v` as a parameter), store a digest or a sealed value
  instead, as for a codec row. A codec that is also decoded, stored, composed
  into another codec or passed to a helper still warns. The exemption means
  the checker no longer points at a credential your API hands out as a JSON
  String: send such a value only over TLS, to the client it belongs to, and
  keep it out of logs.

- **The model.** A field of the `Model` alias (also as named by `update`'s
  annotation), or of a type the model holds (a `Page`). On Sky.Live the model
  stays on the server, so make it a `Secret`. In a client app every model field
  reaches the browser, so keep the credential out of the model: send it to a
  server arm in a Msg (a link token the page reads from its URL, for example),
  wrap it there with `Secret.fromString`, and keep what later requests need in
  `Std.Session` state (`App.withSessionState`) as its digest or sealed with
  `Crypto.xchachaSeal` (docs/skyspa/session-state.md).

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
