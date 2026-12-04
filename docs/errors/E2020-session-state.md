# [E2020] SESSION STATE

A rule of `Std.Session` state is broken. The session state is server-only
data for each session, declared once with `App.withSessionState st` (or
`Live.withSessionState st`) and read and written by server code with
`Session.get st` and `Session.update f st`.

```text
-- SESSION STATE ------------------------------- src/Main.sky:88:16 [E2020]

86 |     App.run
87 |         (App.app { init = init, update = update, view = view, subscriptions = subs }
88 |             |> App.withSessionState basket
   |                ^^^^^^^^^^^^^^^^^^^^^^^

[main] the Msg constructor `Loaded` carries the session state
(`{ coupon : String, items : List String }`). A Msg goes to the browser on a
client target (`web:app`), so the state would too. Give `Loaded` only what the
page needs: map the task first, for example
`Session.update f st |> Task.map summary`. See
docs/errors/E2020-session-state.md
```

Added in v0.32.6.

## What it covers

On a client target (`web:app` and the other Sky.Spa targets) the model and
every `Msg` go to the browser. The state must not, so the checker refuses,
on every target:

- the state type (aliases expanded) or `Session.State` in the model;
- the state type or `Session.State` in a payload of a `Msg` constructor,
  also inside a union of your own;
- the state type or `Session.State` in the payload of a pub/sub topic;
- a second `withSessionState` (an app has one session state);
- `Session.get` / `Session.update` on a handle that is not the declared one;
- `Session.get` / `Session.update` in a program that declares no state (the
  call could only fail with `NoSession`).

A state type that is a plain value (`Int`, `String`, `List String`) is not
looked for in the model, because a field of the same type says nothing about
where its value came from. `Session.State` itself is always refused.

## How to fix it

Keep the state on the server and send only what the page shows:

```elm
-- doc-example: skip
AddItem sku ->
    ( model
    , Cmd.perform
        (Session.update (\b -> { b | items = sku :: b.items }) basket
            |> Task.map (\b -> List.length b.items)
        )
        ItemCount
    )

-- ItemCount : Result Error Int -> Msg
```

Put every server-only value in one record type and declare it once.

The guide: [docs/skyspa/session-state.md](../skyspa/session-state.md).
