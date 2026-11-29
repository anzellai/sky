# Direct-send accepts only declared constructors

This page is for a Sky.Live app (`--target web` or `tablet`) whose page
JavaScript sends a `Msg` with `window.__sky_send("Name", args)`.

- Kind: loud at run time. The app builds, and a direct-send event of an
  undeclared constructor then gets HTTP 403. The reply and the server log name
  the fix.
- Who is affected: an app whose own script calls `__sky_send` with no handler
  id: `window.__sky_send("Name", args)`, or `window.__sky_send("Name", args,
  options)` with an options object as the third argument. A string third
  argument is a handler id (`window.__sky_send("Name", args, handlerId)`,
  options fourth), and such a call is not a direct-send. Events that the view binds (`Events.onClick`, `Ui.onInput`, `Ui.onFile`,
  `Events.on "<name>"`, widget islands) are not affected. The runtime's own
  events (`__skySessionPing`, `__skyResync`, `__skyFragment`,
  `__skyViewport`) and the `Sub.onFragment` / `Sub.onBreakpoint` /
  `Sub.viewport` subscriptions are not affected.

## What changed

A POST to `/_sky/event` with a `Msg` name and no handler id is a direct-send.
The server builds the `Msg` from the name and the JSON arguments that the
browser sends. Before this change it accepted any constructor of the app's
`Msg` type. A browser could therefore send a `Msg` that the app only makes on
the server (the result of a `Task`), or an action with a payload that the
view did not render. Now the server accepts only the constructors that the
app names with `App.withDirectSend`. With no declaration, it accepts none.

## How to see it

The browser console shows:

```
[sky.live] event refused (403): Msg constructor "FirebaseAuth" is not accepted by direct-send. Declare it with App.withDirectSend [ "FirebaseAuth" ]
```

The server log shows, once for each constructor:

```
[sky.live] direct-send of Msg constructor "FirebaseAuth" refused (direct-send): the app does not declare it. If the page's JavaScript must send it, add App.withDirectSend [ "FirebaseAuth" ]
```

`update` does not run for the refused event.

## The fix

Old code:

```elm
appDef =
    App.web { init = init, update = update, view = view, subscriptions = subscriptions }
        |> App.withNotFound NotFound
```

```js
window.__sky_send("FirebaseAuth", [ idToken ]);
```

New code:

```elm
appDef =
    App.web { init = init, update = update, view = view, subscriptions = subscriptions }
        |> App.withNotFound NotFound
        |> App.withDirectSend [ "FirebaseAuth" ]
```

The script does not change.

Name only the constructors that a script must send. Do not name a `Msg` that
the server makes (a `Task` result such as `Saved (Ok record)`), or an action
whose payload comes from your view. If a script sends such an action now,
give it its own constructor that carries only what the script knows, and look
up the rest on the server. Still check in `update` that the session may do
what the `Msg` asks: the arguments come from the browser.

A name that is not a constructor of your `Msg` type has no effect. The app
warns about it at start:

```
[sky.live] App.withDirectSend names "FirebaseAuh", which is not a constructor of the app's Msg type; it has no effect
```

An app that uses `Std.Live` directly (deprecated) writes
`Live.withDirectSendAllowed [ "FirebaseAuth" ]` on its `Live.config`.

A `web:app` (Sky.Spa) build has no direct-send path. It lists
`withDirectSend` in its "not carried" build warning and builds, so one source
builds for both targets.
