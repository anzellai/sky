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

// Sub_onQuitSignal builds the "quitSignal" Sub (#460). Sky-side surface:
//
//	Std.Sub.onQuitSignal : (String -> msg) -> Sub msg
//
// On `terminal:tui`, while it is subscribed, SIGHUP, SIGTERM and SIGINT do not
// end the program at once: the loop sends `toMsg "hangup"` / `"terminate"` /
// `"interrupt"`
// to `update`, which can save its work with the model it has, and the
// runtime then waits tuiQuitGrace before it restores the terminal and exits
// 128 + signal as before (a second signal exits at once). A Sub, not an Err
// from App.run, because only `update` has the model the work is in. Other
// targets never send it.
func Sub_onQuitSignal(toMsg any) SkySub {
	return subT{kind: "quitSignal", toMsg: toMsg}
}

// quitSignalToMsg finds the "quitSignal" leaf of a Sub tree; several leaves:
// the last one wins.
func quitSignalToMsg(sub any) any {
	StackGuard()
	s, ok := sub.(subT)
	if !ok {
		return nil
	}
	switch s.kind {
	case "quitSignal":
		return s.toMsg
	case "batch":
		var found any
		for _, c := range s.batch {
			if f := quitSignalToMsg(c); f != nil {
				found = f
			}
		}
		return found
	}
	return nil
}

// Sub_onResume builds the "resume" Sub. Sky-side surface:
//
//	Std.Sub.onResume : msg -> Sub msg
//
// On `terminal:tui` the loop sends `msg` each time the program runs again
// after a stop: an App.suspend, a SIGTSTP from outside, or a SIGSTOP from
// outside, each followed by SIGCONT (`fg`). The runtime has already taken
// the terminal again and repainted the frame; the Msg is for work such as
// reading again a file another program changed meanwhile. Other targets, and
// an OS with no job control (Windows), never send it.
func Sub_onResume(msg any) SkySub {
	return subT{kind: "resume", toMsg: msg}
}

// resumeMsgOf finds the "resume" leaf of a Sub tree; several leaves: the
// last one wins.
func resumeMsgOf(sub any) any {
	StackGuard()
	s, ok := sub.(subT)
	if !ok {
		return nil
	}
	switch s.kind {
	case "resume":
		return s.toMsg
	case "batch":
		var found any
		for _, c := range s.batch {
			if f := resumeMsgOf(c); f != nil {
				found = f
			}
		}
		return found
	}
	return nil
}

// Tui_suspend is App.suspend: a Cmd that suspends a terminal app to the
// shell, as Ctrl-Z does in a cooked terminal (tuiSuspendProcess). On
// `terminal:tui` on a Unix it gives the terminal back, stops the process
// group, and on `fg` takes the terminal again and repaints. On every other
// target, and on an OS with no job control (Windows), it does nothing.
func Tui_suspend() SkyCmd {
	return cmdT{kind: "suspend"}
}
