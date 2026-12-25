//go:build !js

// Package rt — Sky.Tui typed-builder config kernels (v0.19 Path A).
//
// Mirror of live_config.go for the terminal backend. `Tui.config { init,
// update, view, subscriptions }` produces an opaque AppConfig; optional
// fields (onKey / guard / canvasWidth / canvasHeight) are attached with the
// `withX` builders. The built object is a map[string]any keyed with the
// exact PascalCase names Tui_app reads via rt.Field(cfg,"…") (tui_ui.go),
// so Tui_app is UNCHANGED. The same four invariants as live_config.go hold
// (exact keys / values `any` / unset optional ABSENT; store callbacks
// verbatim; shallow-clone before set; sub-records Field-readable).
//
// NOTE: Tui_app ignores Routes/NotFound (they were vestigial in the old
// row-open record), so `Tui.config` takes only the four genuinely-read
// required fields.
package rt

import (
	"fmt"
	"time"
)

// Tui_config builds the opaque AppConfig from the four required fields.
func Tui_config(req any) any {
	return map[string]any{
		"Init":          fieldOrNil(req, "Init"),
		"Update":        fieldOrNil(req, "Update"),
		"View":          fieldOrNil(req, "View"),
		"Subscriptions": fieldOrNil(req, "Subscriptions"),
	}
}

// tuiCfgSet returns a shallow clone of the config map with key=val set
// (invariants 1–3), identical discipline to liveCfgSet.
func tuiCfgSet(cfg any, key string, val any) any {
	src, ok := cfg.(map[string]any)
	if !ok {
		src = map[string]any{}
	}
	out := make(map[string]any, len(src)+1)
	for k, v := range src {
		out[k] = v
	}
	out[key] = val
	return out
}

// Tui_withOnKey — `onKey : KeyEvent -> msg` raw key-event handler.
func Tui_withOnKey(fn, cfg any) any { return tuiCfgSet(cfg, "OnKey", fn) }

// Tui_withDurable — the durable wiring record (Std.App.withDurable); Tui_program
// restores the model at start (fixed run id) and snapshots it after each update.
func Tui_withDurable(d, cfg any) any { return tuiCfgSet(cfg, "Durable", d) }

// Tui_withOnLine attaches a line-input handler (App.withInput on
// terminal:tui): a runtime prompt whose Enter dispatches onLine(line).
func Tui_withOnLine(fn, cfg any) any { return tuiCfgSet(cfg, "OnLine", fn) }

// Tui_withGuard — `guard : msg -> model -> Result Error ()` per-Msg gate.
func Tui_withGuard(fn, cfg any) any { return tuiCfgSet(cfg, "Guard", fn) }

// Tui_withCanvasWidth — `canvasWidth : Int` logical design width (default 1280).
func Tui_withCanvasWidth(w, cfg any) any { return tuiCfgSet(cfg, "CanvasWidth", w) }

// Tui_withCanvasHeight — `canvasHeight : Int` logical design height (default 720).
func Tui_withCanvasHeight(h, cfg any) any { return tuiCfgSet(cfg, "CanvasHeight", h) }

// Tui_withEscapeTimeout — `ms : Int`, how long a lone Esc waits for the rest
// of an escape sequence before it is the Escape key (App.withEscapeTimeout).
// The value is checked when the app starts (tuiEscapeWait).
func Tui_withEscapeTimeout(ms, cfg any) any { return tuiCfgSet(cfg, "EscapeTimeout", ms) }

// tuiEscapeMaxMs bounds App.withEscapeTimeout. A longer wait makes every Esc
// feel late, and no terminal splits one sequence over a second.
const tuiEscapeMaxMs = 1000

// tuiEscapeWait is the lone-Esc wait of a terminal app config: the
// App.withEscapeTimeout value, else tuiEscTimeout. A value outside
// 0 .. tuiEscapeMaxMs is an error naming the builder, and the app does not
// start (a bad builder value fails loudly, never silently clamped). There is
// no environment variable: the wait is code only.
func tuiEscapeWait(cfg any) (time.Duration, error) {
	v := fieldOrNil(cfg, "EscapeTimeout")
	if v == nil {
		return tuiEscTimeout, nil
	}
	ms := AsInt(v)
	if ms < 0 || ms > tuiEscapeMaxMs {
		return 0, fmt.Errorf("App.withEscapeTimeout: %d ms is outside 0 to %d", ms, tuiEscapeMaxMs)
	}
	return time.Duration(ms) * time.Millisecond, nil
}

// Tui_withCtrlCAsKey (App.withCtrlCAsKey, #457): Ctrl-C goes to the app's key
// handler as { kind = "ctrl", value = "c" } instead of ending the program.
func Tui_withCtrlCAsKey(cfg any) any { return tuiCfgSet(cfg, "CtrlCAsKey", true) }

// tuiCtrlCQuits says whether Ctrl-C ends the program: always, unless the app
// asked for it as a key (App.withCtrlCAsKey) AND has a key handler to receive
// it, so an app can never be left with no way out.
func tuiCtrlCQuits(cfg any, onKeyFn any) bool {
	takes, _ := fieldOrNil(cfg, "CtrlCAsKey").(bool)
	return !takes || onKeyFn == nil
}

// tuiNotATerminal is the error of a terminal app started where it cannot
// run: stdin is not a terminal, or TERM cannot render ANSI (#458). It is a
// classified failure (domain "tui", code "NotATerminal" / "UnsupportedTerminal")
// so the app can handle it (`App.run app |> Task.onError …`, `Error.domain`);
// the runtime prints nothing itself, and an app that does not handle it gets
// the message once from the default `main`, exit 1.
func tuiNotATerminal(code, msg string) any {
	return Err[any, any](ErrDomain(errKindIo, msg, DomainFailure{Domain: "tui", Code: code, RetryAfterMs: -1}))
}

// Tui_withOnPaste (App.withPaste): the loop turns bracketed paste on and a
// paste reaches `onPaste` as one String, its line breaks as "\n".
func Tui_withOnPaste(fn, cfg any) any { return tuiCfgSet(cfg, "OnPaste", fn) }

// Tui_withOnMouse (App.withMouse): the loop turns SGR mouse tracking on
// (press, release, wheel, drag with a button down) and each event reaches
// `onMouse` as an App.MouseEvent record (tuiMouseRecord).
func Tui_withOnMouse(fn, cfg any) any { return tuiCfgSet(cfg, "OnMouse", fn) }
