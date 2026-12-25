//go:build !js

package rt

import (
	"testing"
	"time"
)

func TestTuiMouseRecordDecodesSgrReports(t *testing.T) {
	for _, c := range []struct {
		in               string
		action           string
		button, col, row int
		shift, alt, ctrl bool
		ok               bool
	}{
		{"0;1;1:M", "press", 1, 0, 0, false, false, false, true},
		{"2;10;4:m", "release", 3, 9, 3, false, false, false, true},
		{"33;7;2:M", "drag", 2, 6, 1, false, false, false, true},
		{"35;7;2:M", "move", 0, 6, 1, false, false, false, true},
		{"64;3;3:M", "scrollUp", 0, 2, 2, false, false, false, true},
		{"67;3;3:M", "scrollRight", 0, 2, 2, false, false, false, true},
		{"28;2;2:M", "press", 1, 1, 1, true, true, true, true},
		{"0;0;1:M", "", 0, 0, 0, false, false, false, false},
		{"junk", "", 0, 0, 0, false, false, false, false},
	} {
		rec, ok := tuiMouseRecord(c.in)
		if ok != c.ok {
			t.Fatalf("%q: ok = %v, want %v", c.in, ok, c.ok)
		}
		if !ok {
			continue
		}
		if rec["action"] != c.action || rec["button"] != c.button || rec["col"] != c.col || rec["row"] != c.row ||
			rec["shift"] != c.shift || rec["alt"] != c.alt || rec["ctrl"] != c.ctrl {
			t.Fatalf("%q: got %v", c.in, rec)
		}
	}
}

func TestTuiPasteTextKeepsLinesAndDropsEscapes(t *testing.T) {
	if got := tuiPasteText("a\tb\nc\x1b[2Jd\x07\u009b"); got != "a\tb\nc·[2Jd··" {
		t.Fatalf("got %q", got)
	}
}

// The typed record reaches a handler that declares its Go record type.
func TestTuiRecordArgFillsATypedRecord(t *testing.T) {
	type mouse struct {
		Action   string
		Col, Row int
		Ctrl     bool
	}
	var got mouse
	fn := func(m mouse) any { got = m; return "ok" }
	rec, _ := tuiMouseRecord("16;4;5:M")
	if SkyCall(fn, tuiRecordArg(fn, rec)) != "ok" || got != (mouse{Action: "press", Col: 3, Row: 4, Ctrl: true}) {
		t.Fatalf("got %+v", got)
	}
}

// App.suspend does nothing in a loop that cannot suspend (Sky.Cli, a
// webview), and is queued as a runtime Msg in one that can.
func TestTuiSuspendCmdOnlyReachesAFullScreenLoop(t *testing.T) {
	msgCh := make(chan any, 4)
	l := newTeaLoop(msgCh, nil, nil, nil)
	l.runCmd(Tui_suspend())
	time.Sleep(50 * time.Millisecond)
	if len(msgCh) != 0 {
		t.Fatal("a loop that cannot suspend must ignore App.suspend")
	}
	l.suspendable = true
	l.runCmd(Cmd_batch([]any{Tui_suspend()}))
	select {
	case m := <-msgCh:
		if _, ok := m.(tuiSuspendMsg); !ok {
			t.Fatalf("got %#v", m)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("App.suspend never reached the loop")
	}
}

func TestSubOnResumeIsFoundInABatch(t *testing.T) {
	tree := Sub_batch([]any{Sub_none(), Sub_onResume("first"), Sub_batch([]any{Sub_onResume("last")})})
	if got := resumeMsgOf(tree); got != "last" {
		t.Fatalf("got %v", got)
	}
	if resumeMsgOf(Sub_none()) != nil {
		t.Fatal("no leaf, no Msg")
	}
}

// With no terminal loop running, a suspend does nothing.
func TestTuiSuspendWithNoLoopDoesNothing(t *testing.T) {
	if retaken, stopped := tuiSuspendProcess(); retaken || stopped {
		t.Fatal("no loop: nothing to give back")
	}
}
