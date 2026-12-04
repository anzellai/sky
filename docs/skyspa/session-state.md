# Session state: server-only data for each session (`Std.Session`)

Added in v0.32.6 ([#374](https://github.com/anzellai/sky/issues/374)).

The model of a client app (`web:app` and the other Sky.Spa targets) lives in
the browser. The browser can read every field of it: the server-rendered seed,
the saved model in `localStorage` and every RPC answer carry the model. That
is correct for what the page shows. It is wrong for data that must stay on the
server, such as a cart's server-side prices, a fraud score, a token of a
third-party service or the step of a server-driven flow.

`Std.Session` keeps that data on the server: one typed record per session,
read and written by server code only, never sent to the browser.

## When to use it

Use session state for a value that:

- server arms read or write, and
- the page does not show, or shows only in a reduced form (a count, a total, a
  flag).

Keep everything the page shows in the model. Keep data that belongs to the
user across sessions (orders, a profile) in the database. Session state is
for one session: it ends at sign-out, at a change of the signed-in user and
when the session expires.

The build helps you find candidates. The trust report (`sky-out/spa-trust.txt`)
warns about a model field that only server arms write and that no client code
reads: it reaches the browser for no reason, and the warning names this page.

## The API

```elm
-- doc-example: skip
type State s                                  -- opaque

state : Codec s -> s -> State s               -- the codec and the fresh value
withMaxBytes : Int -> State s -> State s      -- the size limit (default 16384)
get : State s -> Task Error s
update : (s -> s) -> State s -> Task Error s  -- atomic, returns the new value

App.withSessionState : Session.State s -> App ... -> App ...
Live.withSessionState : Session.State s -> AppConfig model msg -> AppConfig model msg
```

Declare one state record for the app, give it to `App.withSessionState`, and
use `Session.get` / `Session.update` in server arms of `update`. Map the task
to what the page needs before it reaches a `Msg`:

```elm
module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error as Error exposing (Error)
import Sky.Core.Task as Task
import Std.App as App
import Std.Cmd as Cmd
import Std.Codec as Codec exposing (Codec)
import Std.Session as Session
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)


type alias Basket =
    { items : List String
    , coupon : String
    }


basketCodec : Codec Basket
basketCodec =
    Codec.auto { items = [], coupon = "" }


basket : Session.State Basket
basket =
    Session.state basketCodec { items = [], coupon = "" }
        |> Session.withMaxBytes 4096


type alias Model =
    { count : Int
    , note : String
    }


type Msg
    = Add String
    | Show
    | Counted (Result Error Int)


init : () -> ( Model, Cmd Msg )
init _ =
    ( { count = 0, note = "" }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Add sku ->
            ( model
            , Cmd.perform
                (Session.update (\b -> { b | items = sku :: b.items }) basket
                    |> Task.map (\b -> List.length b.items)
                )
                Counted
            )

        Show ->
            ( model
            , Cmd.perform
                (Session.get basket |> Task.map (\b -> List.length b.items))
                Counted
            )

        Counted (Ok n) ->
            ( { model | count = n, note = "" }, Cmd.none )

        Counted (Err e) ->
            ( { model | note = Error.toString e }, Cmd.none )


view : Model -> Element Msg
view model =
    Ui.column
        []
        [ Ui.text ("Items: " ++ String.fromInt model.count)
        , Ui.text model.note
        , Ui.button [] { onPress = Just (Add "sku-1"), label = Ui.text "Add" }
        , Ui.button [] { onPress = Just Show, label = Ui.text "Show" }
        ]


app =
    App.app
        { init = init
        , update = update
        , view = view
        , subscriptions = \_ -> Sub.none
        }
        |> App.withSessionState basket
        |> App.withNotFound "missing"


main =
    App.run app
```

The same source runs on every web target. On a client target the `Add` and
`Show` arms become server routes (`Session` is a server effect, like `Db`); on
Sky.Live (`web`, `tablet`) the whole loop already runs on the server.

### Semantics

- **No record until a write.** A session has no record until a server write.
  `get` gives the fresh value (the second argument of `state`) until then.
  Writing a value equal to the fresh value deletes the record.
- **`update` is atomic.** `update f` reads the record, applies `f` and writes
  the result with a compare and swap on a version number. `f` must be pure: it
  can run more than once. Updates of one session in one backend process take
  turns, so two tabs never race each other. Between replicas, a lost compare
  and swap waits a short random time (full jitter, 0.5 ms doubling to 8 ms)
  and tries again, at most 8 times, then fails with `Contended`. No write is
  lost in silence.
- **One read per request.** `get` reads the store once per request and keeps
  the value; `get` then `update` in one request is one read and one write.
- **A retried RPC does not apply twice.** The Sky.Spa client re-sends a failed
  RPC with the same request id, and the backend answers a repeated id from the
  answer it already gave (§20 of `auto-split.md`), so the update runs once.
  This holds for a request that carries the session cookie. A first request
  with no cookie is not cached (its answer mints the cookie, and a replay must
  not hand that cookie to another client): its retry runs again and mints a
  new anonymous session, so no record gets the update twice.
- **Server-rendered pages read, never write.** During the server render of a
  page (the SSR settle), `get` runs and `update` is suppressed, because a page
  `GET` never changes state. The command then runs once on the client, which
  calls the server arm.
- **No new hold rule.** An arm that uses session state is an ordinary server
  arm. Its model write needs the answer, so it follows the normal Msg-order
  rules (`overview.md`, "Msg order and server calls").

## The four errors

Every error is in the domain `"session"` (`Error.domain e == Just "session"`).
The texts are fixed and never carry a stored value, a session id or a token.

| Code | Kind | Retryable | Meaning |
|---|---|---|---|
| `StoreUnavailable` | `Unavailable` | yes | The session store did not answer. The call fails closed: nothing is read or written. |
| `TooLarge` | `InvalidInput` | no | The new value is larger than the limit. Nothing was written. |
| `Contended` | `Unavailable` | yes | Too many concurrent changes from other replicas. Try again. |
| `NoSession` | `InvalidInput` | no | No web request is in scope: a CLI, a background job, or an app without `withSessionState`. |

A stored value that the codec cannot decode (the type changed in a deploy)
reads as the fresh value. The log names the class of failure only.

## Storage

The record lives in the app's session store, the same store that holds the
Sky.Spa sign-out records and the Sky.Live sessions (`[live] store` /
`SKY_LIVE_STORE`):

| Store | Where the record is |
|---|---|
| `sqlite` (the default for a split backend) | table `sky_session_state (sid, version, body, expires_at)`, created on first use |
| `postgres` | the same table |
| `redis` | hash `sky:state:<sid>` with fields `v` and `b`, expiring with the session |
| `memory` | a map in the process (development, one instance) |

On a client target the record is keyed by the session id inside the signed
`sky_spa` cookie. A visitor with no cookie gets one at the first `update` (or
on the first page), with an id and no claims. A response that sets the cookie
is sent with `Cache-Control: private, no-store`, so no shared cache keeps it.
`get` with no cookie answers the fresh value and makes no store call. On
Sky.Live the record is a slot of the server-side session and is saved with it.

The record ends with the session: its lifetime is the cookie's
(`App.withSessionLifetime`, 30 days by default), and the store's periodic
clean-up removes expired records.

## Scale and performance

- An arm that makes no `Session` call does no session state I/O.
- An arm that uses it costs at most one store read and one atomic write.
- Replicas that share a store (`postgres` or `redis`) see the same state with
  no sticky sessions. `sqlite` is one instance, or several processes on one
  host that share the file.
- One record is at most 16 KiB of JSON by default. `Session.withMaxBytes`
  sets another limit in code. The operator variable
  `SKY_SESSION_STATE_MAX_BYTES` may only lower it, never raise it.

## Security model

- **Never on the wire.** The state is not in the model, in a `Msg`, in a
  pub/sub topic, in the server-rendered page or seed, in an RPC answer, in an
  error answer, in the cookie or in the saved client model. The build refuses
  the state type (aliases expanded) and `Session.State` in the model, in any
  `Msg` payload and in a topic payload, on every target (`[E2020]`,
  `docs/errors/E2020-session-state.md`). The split also refuses the state type
  on every wire codec.
- **Server code only.** A client-run `view`, `subscriptions` or other client
  code that reaches `Session.get` / `Session.update` is a build error that
  names the definition. Terminal targets (`terminal:cli`, `terminal:tui`)
  refuse `Std.Session`.
- **Secrets stay out of the model.** A `Secret` or a crypto key in the model
  of a server-rendered client app is a build error whose fix is session
  state (the first paint would write it into the page). A device key of
  `App.withClientCrypto` is the one exception: it is written as `Nothing`.
- **Sign-out and identity.** Sky.Spa sign-out (the client clearing its
  `Session` field, or a server arm that clears it) ends the session id first,
  then deletes the record. A copy of the cookie taken before sign-out cannot
  read or recreate it. A change of signed identity starts a fresh record. On
  Sky.Live a sign-in rotation and `Live.endSession` clear the state.
- **Fail closed.** A store that does not answer gives `StoreUnavailable`.
  Nothing falls back to the model or to the browser.
- **Production.** With `SKY_SPA_SESSION_SECRET` set (several replicas) and an
  explicit `memory` store, the backend refuses to start: each replica would
  keep its own state.
- **Trust report.** `sky-out/spa-trust.txt` names the state type and the
  store (`session state (server only, never sent to the browser): Basket,
  store sqlite`) and, for each server arm, whether it reads, writes, both or
  neither. Session state is not an authorisation effect: an arm that only
  uses session state needs no `App.withGuard`, because a caller can only
  reach its own session's record.
- **Warnings.** The report warns about a model field only server arms write
  and no client code reads, and about an arm that changes the signed session
  and writes session state in the same step (the identity change starts a
  fresh record, so that write is dropped).

## Limits

- One state record per app, declared once.
- The state is per session, not per user: a second device has its own.
- The function given to `update` must be pure. It can run more than once.
- `Std.Session` does not run in a CLI, a TUI or a background job (`NoSession`).
- The client never sees the state, so the page cannot show it without a server
  arm that maps it to model data.

## Migration from a model field

A field that only server arms use and that the page does not show:

1. Move the field into a record type and declare it:
   `cart = Session.state cartCodec fresh`, then `|> App.withSessionState cart`.
2. Remove the field from `Model` and from every `Msg` payload.
3. In each server arm, replace a read of `model.field` with `Session.get cart`
   and a write with `Session.update f cart`, inside the arm's `Cmd.perform`.
4. Map the result to what the page needs (`|> Task.map summary`) and store
   that in the model.
5. Rebuild. `[E2020]` names any place the state still reaches the wire, and the
   trust report shows the arms that read and write it.

The old field's value in saved client models is ignored after the change:
the saved model no longer has the field.

## Tests

- `runtime-go/rt/session_state_test.go`, `session_state_p6_test.go`,
  `session_state_store_test.go`: the store contract on memory, SQLite, Redis
  and PostgreSQL, concurrency (200 concurrent updates, two tabs, two
  replicas), replicas, sign-out, identity change, size limit, store down,
  Sky.Live slot.
- `rust/crates/sky/tests/spa_session_state_e2e_flow.rs`: a real backend, a
  canary searched for on every wire path, rid dedupe, two backends on one
  store, the same trace on Sky.Live, the production refusal.
- `rust/crates/ty/tests/session_state_check.rs` and
  `rust/crates/sky/tests/spa_session_state_flow.rs`: `[E2020]` and the split
  refusals.
- `scripts/session-state-browser-e2e.sh`: Chromium and WebKit never hold the
  canary in `localStorage`, `sessionStorage`, the cookie, the page or any
  response.
