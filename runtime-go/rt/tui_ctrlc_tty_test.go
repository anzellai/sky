//go:build !js

package rt

import (
	"io"
	"os"
	"testing"
)

// #457: Ctrl-C quits by default; App.withCtrlCAsKey hands it to the app's
// key handler instead. With no key handler it still quits, so an app can
// never be left with no way out.
func TestTuiCtrlCQuitsUnlessTheAppTakesIt(t *testing.T) {
	onKey := func(any) any { return nil }
	plain := map[string]any{}
	takes := Tui_withCtrlCAsKey(plain)
	if !tuiCtrlCQuits(plain, onKey) {
		t.Fatal("by default Ctrl-C quits")
	}
	if tuiCtrlCQuits(takes, onKey) {
		t.Fatal("with withCtrlCAsKey and a key handler, Ctrl-C goes to the handler")
	}
	if !tuiCtrlCQuits(takes, nil) {
		t.Fatal("with no key handler Ctrl-C still quits")
	}
	if len(plain) != 0 {
		t.Fatal("the builder must not change the config it was given")
	}
}

// The Std.Ui loop: Ctrl-C is a quit by default, and a key the app gets
// (through onKey) with withCtrlCAsKey.
func TestTuiAppLoopCtrlCAsKey(t *testing.T) {
	ev := keyEvent{kind: "ctrl", value: "c"}
	s := &tuiAppState{onKeyFn: func(k any) any { return "got" }}
	if out := s.handleKey(ev); !out.quit {
		t.Fatal("by default Ctrl-C quits the Std.Ui loop")
	}
	s.ctrlCAsKey = true
	out := s.handleKey(ev)
	if out.quit || len(out.msgs) != 1 || out.msgs[0] != "got" {
		t.Fatalf("with withCtrlCAsKey Ctrl-C reaches onKey: %+v", out)
	}
}

// #458: when stdin is not a terminal the runtime prints nothing itself; the
// app's Task fails with a classified error (domain "tui", code
// "NotATerminal") that the app can handle with Task.onError, and that the
// default `main` reports once, as before.
func TestTuiNotATerminalIsAnErrTheAppSees(t *testing.T) {
	r, w, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	defer w.Close()
	er, ew, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	savedIn, savedErr := os.Stdin, os.Stderr
	os.Stdin, os.Stderr = r, ew
	cfg := map[string]any{"Init": func(any) any { return nil }, "Update": func(any) any { return nil }, "View": func(any) any { return "" }}
	results := []any{tuiProgramRun(cfg), tuiAppRun(cfg)}
	os.Stdin, os.Stderr = savedIn, savedErr
	ew.Close()
	printed, _ := io.ReadAll(er)
	if len(printed) != 0 {
		t.Fatalf("the runtime must not print the error itself: %q", printed)
	}
	for i, res := range results {
		rr, ok := res.(SkyResult[any, any])
		if !ok || rr.Tag != 1 {
			t.Fatalf("result %d: want an Err, got %#v", i, res)
		}
		f, ok := DomainOf(rr.ErrValue)
		if !ok || f.Domain != "tui" || f.Code != "NotATerminal" {
			t.Fatalf("result %d: want domain tui / NotATerminal, got %+v (%v)", i, f, ok)
		}
	}
}
