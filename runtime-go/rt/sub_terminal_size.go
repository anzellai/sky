package rt

// Sub.terminalSize — the size of the terminal, in character cells, for a
// terminal app (#446). Sky-side surface:
//
//	Std.Sub.terminalSize : ({ cols : Int, rows : Int } -> msg) -> Sub msg
//
// On `terminal:tui` (an App.tui String view or an App.app Std.Ui view) the
// loop sends the size once when the Sub is first requested (at start for a
// Sub in the first `subscriptions`) and again after a resize that changes it.
// Resizes are coalesced: SIGWINCH signals that arrive while the loop is busy
// are one signal, and a size equal to the last one sent is not sent again.
// `terminal:cli` (a line-oriented program, no screen) and the web, desktop
// and mobile targets have no terminal screen: there it never fires, like
// Sub.viewport on a terminal. The leaf is built on every target so one
// `subscriptions` compiles everywhere.

// Sub_terminalSize builds the "terminalSize" Sub.
func Sub_terminalSize(toMsg any) SkySub {
	return subT{kind: "terminalSize", toMsg: toMsg}
}

// terminalSizeRecord is the `{ cols, rows }` record the Msg carries. The
// lower-case keys are the Sky field names; a typed record narrows from it at
// the call site (rt.Coerce), as for Native.selection.
func terminalSizeRecord(cols, rows int) map[string]any {
	return map[string]any{"cols": cols, "rows": rows}
}

// tuiSizeFeed decides when a terminal loop sends the size: when the Sub is
// requested and nothing was sent for it yet, and when the size changed since
// the last one sent. Removing the Sub forgets the last size, so a Sub added
// again gets the current size at once.
type tuiSizeFeed struct {
	cols, rows int
	sent       bool
}

// next returns the Msg to dispatch for the current size, or nil.
func (f *tuiSizeFeed) next(toMsg any, cols, rows int) any {
	if toMsg == nil {
		f.sent = false
		return nil
	}
	if f.sent && f.cols == cols && f.rows == rows {
		return nil
	}
	f.cols, f.rows, f.sent = cols, rows, true
	return SkyCall(toMsg, terminalSizeRecord(cols, rows))
}
