# Sky.Tui overview

> **Status**: the Rust compiler (`rust/`, `cargo build --release -p sky`)
> is the Sky compiler (the earlier compilers were removed in v0.29.0).
> Verified by the example sweep + compiler test
> suite (`cargo test` + xtask gates). See
> [`../history/compiler/journey.md`](../history/compiler/journey.md) for the changelog.


**Terminal-rendering TEA backend.** Sky.Tui runs an `init` / `update`
/ `view` / `subscriptions` app the same way Sky.Live runs a web app —
but the view function paints to ANSI terminal cells instead of HTML.
The same `Std.Ui` element tree renders in both backends, so a
counter, a stopwatch, or a small dashboard ports between the browser
and the terminal with no view rewrites.

**You write it through `Std.App`.** Don't import `Std.Tui` in app
code — write one `App.app` (or `App.tui`) value and pick the terminal
at build time with `--target`:

| `--target` | Backend | View | Builder |
|---|---|---|---|
| `terminal:tui` | Sky.Tui — full-screen, raw mode, alt-screen | `model -> Element msg` (Std.Ui) **or** `model -> String` | `App.app` / `App.tui` |
| `terminal:cli` | Sky.Cli — line-oriented, non-raw terminal | `model -> String` | `App.cli` |

A `Std.Ui` `Element` view under `App.app` renders full-screen ANSI on
`terminal:tui` — the exact same view function that renders HTML on
`--target web` and a native window on `--target desktop`. `Std.Tui` /
`Std.Cli` themselves are the low-level runtimes `Std.App` composes;
you never call them directly.

```elm
module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.String as String
import Sky.Core.System as System
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)
import Std.Ui.Font as Font


type alias Model =
    { count : Int }


type alias KeyEvent =
    { kind : String, value : String }


type Msg
    = Increment
    | Decrement
    | Quit
    | NoOp


init : () -> ( Model, Cmd Msg )
init _ =
    ( { count = 0 }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Increment -> ( { model | count = model.count + 1 }, Cmd.none )
        Decrement -> ( { model | count = model.count - 1 }, Cmd.none )
        Quit      -> ( model, Cmd.perform (System.exit 0) (\_ -> NoOp) )
        NoOp      -> ( model, Cmd.none )


view : Model -> Element Msg
view model =
    Ui.column [ Ui.padding 16, Ui.spacing 8 ]
        [ Ui.el [ Font.bold ] (Ui.text ("Count: " ++ String.fromInt model.count))
        , Ui.row [ Ui.spacing 8 ]
            [ Ui.button [] { onPress = Just Decrement, label = Ui.text "-" }
            , Ui.button [] { onPress = Just Increment, label = Ui.text "+" }
            ]
        ]


subscriptions : Model -> Sub Msg
subscriptions _ =
    Sub.none


onKey : KeyEvent -> Msg
onKey k =
    if k.kind == "char" && k.value == "q" then
        Quit

    else
        NoOp


appDef =
    App.app
        { init = init, update = update, view = view, subscriptions = subscriptions }
        |> App.withOnKey onKey
        -- The same App.app also builds for `--target web`, which needs a
        -- not-found page (a bare `sky check` / `sky build` checks that target).
        |> App.withNotFound ()


main =
    App.run appDef
```

Pin the terminal backend so a bare `sky build` / `sky run` picks it
(an explicit `--target` still wins):

```toml
# sky.toml
[app]
target = "terminal:tui"
```

`sky run src/Main.sky` builds and launches the binary. The terminal
switches to alt-screen, raw mode, and mouse tracking; teardown on
exit (Ctrl-C, `Quit`, panic, SIGTERM) restores the user's primary
screen. `App.withOnKey onKey` attaches the raw key-event handler
(`KeyEvent -> Msg`) the terminal backend delivers — the runner maps
it to the low-level `Tui.withOnKey`.

> **Runner-direct form.** `main = App.runTui appDef` builds the TUI
> backend without a `--target` flag or `sky.toml` pin. `App.run` +
> `--target terminal:tui` is the portable default.

## Status: stable

Sky.Tui shipped as part of v0.12 and has tracked Sky.Live in the
27-example regression sweep since. The surface follows the same
backwards-compatibility discipline as Sky.Live — `examples/21..24`
exercise the full primitive set on every release.

## What works

| Area | Details |
|---|---|
| Layout | row, column, wrappedRow, paragraph (word-wrap), textColumn, grid + gridColumns, el |
| Text | `Ui.text` wraps at word boundaries within the cells it is given (v0.27.0; in a row, texts share the width the other children leave); `Ui.textNoWrap` stays one row, cut at its box |
| Canvas | `Std.Ui.Canvas` scenes rasterised into Braille cells (2 × 4 dots per cell): shapes filled and stroked on the dot grid, a cell in the colour of the last shape that set a dot in it, text on the cell grid at its anchor. The scene is sized from its CSS px through the logical-pixel canvas and scaled down to fit, keeping its aspect ratio. Opacity below 0.2 hides a shape; stroke width and pointer events do not apply |
| Islands | a widget island (and so `Std.Ui.Terminal`) renders its empty element |
| Sized elements | text, link, image, button, input, form |
| Length | px, fill, fillPortion N, content, shrink, minimum N L, maximum N L, vh N, vw N |
| Padding / spacing | padding N, paddingXY x y, paddingEach { top, right, bottom, left }, spacing N |
| Alignment | centerX/Y, alignLeft/Right/Top/Bottom |
| Borders | solid / dashed / dotted with `widthEach`, rounded, color |
| Text styling | bold, italic, underline, lineThrough, fg/bg colour (truecolour SGR; suppressed under `NO_COLOR`) |
| Headings | h1 – h6 with distinct visual markers (`═ ─ ▌ ▎ ▏ ·`) |
| Inputs | text, password (masked), checkbox (☐/☑), radio (○/●), slider, multiline textarea |
| Events | onClick, onInput, onFocus, onSubmit (form record-decode), onKeyDown |
| Mouse | left-press, scroll wheel (3 cells/notch). Release / drag / middle / right-click deferred |
| Nearby overlays | above, below, onLeft, onRight, inFront, behind |
| Wide chars | CJK + emoji + ZWJ family — proper grapheme clusters via `github.com/rivo/uniseg` |
| Bracketed paste | up to 1 MiB; multi-line paste no longer fires phantom Enter |
| Modifier keys | Ctrl-Left/Right do word-jump; Shift/Alt/Ctrl flags reach user `onKey` |
| Resize | SIGWINCH triggers re-layout; `Sub.terminalSize` reports the new size |

The runtime restores the terminal in every exit path: panic, signal
(SIGTERM/HUP/QUIT/INT), `System.exit`, normal `Quit` Msg. mosh
sessions don't end up with a corrupted readline.

## The terminal loop contract

The terminal backends (`terminal:tui` Element and String views,
`terminal:cli`) share one update core (`runtime-go/rt/tea_loop.go`), so
these rules hold on all of them:

| Concern | Rule |
|---|---|
| Quitting | **Ctrl-C quits** and is not delivered to `onKey` (raw mode turns SIGINT into a byte only the runtime can act on), unless the app adds `App.withCtrlCAsKey` (v0.34.4): then Ctrl-C reaches `withOnKey` as `{ kind = "ctrl", value = "c" }` and the app quits when it decides (`System.exit 0`). With that builder and no key handler, Ctrl-C still quits. Without an `onKey` handler, `q` also quits, unless it is typed into an input. Stdin EOF quits. |
| No handlers | `App.tui` without `withOnKey` runs (quit with `q` / Ctrl-C). `terminal:cli` without `withInput` reads no input: it runs `init`, its Cmds and its `Sub.every` timers, and exits 0 when nothing is left to happen. |
| `App.withInput` | `terminal:cli` reads stdin lines. `terminal:tui` shows a one-line prompt under the view (Element and String views); Enter sends the line and clears the prompt. The same source takes the same lines on both targets. |
| Stdin EOF (cli) | The program exits only after every in-flight `Cmd.perform` has landed and rendered. |
| `App.withGuard` | Runs before `update` on every terminal target, as on the web. |
| `App.withDurable` | Restores the model at start and snapshots it after each update, on every terminal target. A stored snapshot that no longer decodes is logged as `DurableRestoreFailed`; the app boots from `init` and does NOT write snapshots for that run, so the stored one is kept until it is migrated or removed. |
| `Sub.every` | Every `Sub.every` is honoured. A timer whose interval is still requested keeps running (and its phase) across updates, so a slow timer fires under a stream of faster Msgs. Two subscriptions on one interval both dispatch. |
| `Cmd.publish` / `Sub.subscribeTopic` | In-process bus: a publish is delivered to the app's own subscriber on that topic (echo by default, as on Sky.Live). `Cmd.publishNoEcho` has no other subscriber to reach in a single program. |
| Keys | A read can split a UTF-8 rune, an escape sequence or the bracketed-paste end marker; the decoder keeps the tail across reads (a lone ESC is the Escape key after 50 ms, or after `App.withEscapeTimeout`). ESC + key is Alt+key (`alt = True`). Ctrl- and Alt-keys bypass a focused text input so global hotkeys reach `onKey`. |
| Focus (Element view) | Focus follows the element, not its tab index: identity is the `id` attribute, else the tag, events and text. Keys queued behind a Msg act on the repainted frame. |
| Forms (Element view) | A `Ui.form` with `onSubmit` is not a tab stop. Enter in one of its single-line inputs (or a `type="submit"` button) submits it: named controls (`Ui.name`) fill the handler's record (String / Int / Float / Bool fields). A field that does not decode is a classified `InvalidInput` in `notification` and the exit summary, never a zero-filled record. `onEnter` fires on Enter first. |
| Inputs | `Input.multiline` is an editable textarea (Enter inserts a newline). A slider shows its value between `min` and `max`; Left / Right step it by `step`, Home / End jump to the ends. |
| Layout | A `fill` height inside a content-sized parent sizes to its content (so `Ui.width` on an `Input`, which hoists a fill to the control, keeps it one row). A root `height fill` fills the viewport. |
| String views | Line breaks are written as CR LF, so each line starts at column 0 in raw mode. After the first frame only the rows that changed are written (each from the colour it starts in, its tail erased), inside synchronized output (`ESC[?2026h` / `l`; a terminal without it ignores the mode); an unchanged frame writes nothing. The first frame after a resize, and a frame with a line wider than the terminal or more lines than it has rows, is a full repaint (v0.34.4). |
| `Sub.terminalSize` | `Sub.terminalSize Resized` sends `{ cols, rows }` (character cells) when the subscription starts and after each resize that changes the size, coalesced; the same size never arrives twice. `terminal:tui` only (String and Element views); it never fires on `terminal:cli` or on a web, desktop or mobile target (v0.34.4). |
| `App.withEscapeTimeout ms` | The lone-Esc wait (default 50 ms), 0 to 1000; another value stops the app at start with an `InvalidInput` error naming the builder. Only a held Esc waits this long: half of a UTF-8 character keeps the 50 ms wait, so `withEscapeTimeout 0` never splits a character. Code only, no environment variable (v0.34.4). |
| `Sub.onQuitSignal` | SIGHUP (`"hangup"`, the terminal closed), SIGTERM (`"terminate"`) and an outside SIGINT (`"interrupt"`) reach `update` as a Msg while the app subscribes, so it can save its work; the runtime then waits 5 s before it restores the terminal and exits 129 / 143 / 130 (quit sooner with `System.exit 0`). A second signal exits at once. Without the subscription these signals end the program at once, as before (v0.34.4). A Sub and not an `Err` from `App.run`, because only `update` has the model the work is in. |
| `App.suspend` / `Sub.onResume` | Ctrl-Z is a key in raw mode, so the app returns `App.suspend` from `update` to suspend to the shell. The runtime gives the terminal back (cooked mode, the main screen, the cursor shown in its default shape, every mouse and paste mode off), sends SIGTSTP to the process group and stops; on `fg` (SIGCONT) it takes raw mode, the alternate screen and the app's modes again, repaints the whole frame, sends `Sub.terminalSize` when the size changed, then `Sub.onResume`'s Msg. A SIGTSTP from outside suspends the same way; after a SIGSTOP from outside the runtime repaints on SIGCONT. A process group that no job control shell started (an orphaned group) is not stopped, because nothing could continue it: the terminal is given back and taken again at once. Unix only: on Windows the command does nothing (v0.34.4). |
| `App.withPaste` / `App.withMouse` | Turn bracketed paste (2004) and SGR mouse tracking (1000, 1002, 1006: press, release, wheel, drag with a button held) on for a String view, and deliver typed Msgs: `withPaste` one `String` per paste (line breaks as `"\n"`, tabs kept, any other control character as `·`; a paste over 1 MiB comes as several Msgs in order, each at most 1 MiB, and no pasted byte is ever a key; a paste with no end marker ends after 1 s with no input), `withMouse` an `App.MouseEvent` `{ action, button, col, row, shift, alt, ctrl }` (`col` / `row` from 0; `action` is `"press"`, `"release"`, `"drag"`, `"move"`, `"scrollUp"`, `"scrollDown"`, `"scrollLeft"`, `"scrollRight"`). Without them the events reach `onKey` as before. On an Element view the runtime still uses the mouse for focus, clicks and scrolling, and the handlers also get every mouse event and a paste with no text input focused (v0.34.4). |
| Modes off on exit | Every exit path (a quit, Ctrl-C, `System.exit`, a panic, SIGTERM, SIGHUP, the end of the `Sub.onQuitSignal` grace) and a suspend turn bracketed paste, focus events and every mouse mode off, whether the runtime or the app turned them on. |
| Not a terminal | When stdin is not a terminal (piped input, a CI job) the app does not start: `App.run` fails with an `Io` error of domain `"tui"`, code `"NotATerminal"` (`"UnsupportedTerminal"` for `TERM=dumb`), and the runtime prints nothing itself (v0.34.4). Unhandled, the default `main` prints the message once and exits 1, as before. To fall back, handle it: `main = App.run app \|> Task.onError (\\e -> if Error.domain e == Just "tui" then runPlain () else Task.fail e)`. |
| Target | An `App.tui` / `App.cli` (String view) app builds only for `terminal:tui` / `terminal:cli`: `sky check` and `sky build` refuse it on every other target, naming the fix (v0.34.4). |

## Logical-pixel canvas

Attach a logical-pixel canvas via a `TerminalConfig` passed to
`App.withConfig`. The runtime computes `pxPerCell` from the live
terminal size and scales every `Ui.padding 8`, `Ui.spacing 4`,
`Ui.px N` to character cells. Default 1280×720 matches a typical web
canvas — Std.Ui apps written for the browser look right in the
terminal without re-tuning. Tweak `canvasWidth` for denser layout.
(`App.withConfig (App.TerminalConfig …)` maps to the low-level
`Tui.withCanvasWidth` / `Tui.withCanvasHeight`.)

```elm
appDef =
    App.app
        { init = init, update = update, view = view, subscriptions = subscriptions }
        |> App.withOnKey onKey
        |> App.withConfig
            (App.TerminalConfig { App.terminalDefaults | canvasWidth = 1024, canvasHeight = 768 })


main =
    App.run appDef
```

## Auth guard middleware

The `App.withGuard` builder attaches a guard —
`Msg -> Model -> Result Error ()`. Returning `Err reason` skips the
update and (if your model has `notification` / `notificationType`
fields) writes the rejection into them for the view to render. The
same guard function works under every backend (the runner maps it to
`Tui.withGuard` on both `terminal:tui` views, `Cli.withGuard` on
`terminal:cli` and `Live.withGuard` on the web), so authentication logic
stays portable.

## Sky.Cli — line-oriented TEA (`--target terminal:cli`)

For apps that DON'T want raw-mode and full-screen rendering, build
with `App.cli` and `--target terminal:cli`: the view returns a
`String`, `App.withInput` maps each stdin line to a `Msg`, and the
runtime runs on a regular non-raw terminal. Useful for piped scripts
and CI diagnostics.

```elm
appDef =
    App.cli
        { init = init, update = update, view = view, subscriptions = subscriptions }
        |> App.withInput onLine
```

```toml
# sky.toml
[app]
target = "terminal:cli"
```

`Cli.readPassword : () -> Task Error Secret` (a helper of the
line-oriented runtime) reads a line from stdin with terminal echo
disabled — wraps `golang.org/x/term`'s ReadPassword. Falls back
gracefully on non-TTY stdin.

## Examples

| # | Name | Description |
|---|------|-------------|
| 20 | cli-counter | `App.cli` — TEA on stdin lines (`--target terminal:cli`) |
| 21 | tui-stopwatch | `App.tui` — bubbletea-style stopwatch, String view (`terminal:tui`) |
| 22 | tui-stopwatch-ui | `App.app` — Std.Ui `Element` view rendered full-screen (same view works under `--target web` too) |
| 23 | tui-todo | Sky.Tui — todo CRUD demo |
| 24 | tui-kitchen-sink | Sky.Tui — every supported Std.Ui primitive in one screen |

## Environment variables

| Var | Purpose |
|---|---|
| `NO_COLOR` | Suppress colour SGR (bold / underline / reverse retained) |
| `TERM=dumb` | Refused before raw mode with the classified error `UnsupportedTerminal` (domain `"tui"`) |
| `SKY_TUI_QUIET=1` | Suppress unsupported-attribute warnings on exit |
| `SKY_TUI_LOG=1` | Write a ledger of warnings to a log file |

## Reliability floor

These are enforced runtime invariants — every panic / signal /
malformed input path was audited before the experimental tag.

| Concern | Floor |
|---|---|
| Goroutine panic | `safeGo` wrapper restores TTY before exiting |
| External SIGTERM / SIGHUP / SIGQUIT / SIGINT | Trapped → tuiTeardown → exit 128+signum |
| Panic on main goroutine | Deferred tuiTeardown + DECSTR soft reset on exit |
| ANSI injection via user text | `sanitiseRune` strips control bytes (0x00-0x1F, 0x7F) |
| Wide-char column drift | uniseg-backed `displayWidth` / `iterGraphemes` |
| Resource exhaustion (runaway view height) | Hard cap `tuiMaxContentH = 50,000`; soft warn at 10,000 |
| `TERM=dumb` / non-TTY stdin | Refused before raw mode |
| Readline corruption after exit | DECSTR (`\x1b[!p`) + charset reset + scroll-region reset + cursor-shape reset (`\x1b[0 q`, v0.34.4) on every teardown path, Ctrl-C included |

## Prior-art attribution

The TEA shape (`init` / `update` / `view` / `subscriptions`) is
adapted from elm-lang's `Browser.element`. `bubbletea`'s renderer
inspired the `safeGo` + alt-screen lifecycle. See `NOTICE.md`.

## See also

- `docs/skyapp/overview.md` — `Std.App` + `--target`, the front door for every app shape (web / terminal / desktop).
- `docs/skylive/overview.md` — the web-side TEA backend that shares the same `Std.Ui` element tree.
- `docs/skyui/overview.md` — the layout DSL itself.
- `examples/24-tui-kitchen-sink/src/Main.sky` — every supported primitive in one screen.
