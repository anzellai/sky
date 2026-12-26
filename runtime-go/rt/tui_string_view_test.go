//go:build !js

package rt

import (
	"bytes"
	"io"
	"strings"
	"testing"
	"time"
)

// ── #447: App.withEscapeTimeout ──

func TestTuiEscapeTimeoutFromConfig(t *testing.T) {
	d, err := tuiEscapeWait(map[string]any{})
	if err != nil || d != tuiEscTimeout {
		t.Fatalf("no builder: %v, %v (want the 50 ms default)", d, err)
	}
	for ms, want := range map[int]time.Duration{0: 0, 5: 5 * time.Millisecond, 1000: time.Second} {
		d, err := tuiEscapeWait(Tui_withEscapeTimeout(ms, map[string]any{}))
		if err != nil || d != want {
			t.Fatalf("withEscapeTimeout %d: %v, %v", ms, d, err)
		}
	}
	for _, ms := range []int{-1, 1001} {
		if _, err := tuiEscapeWait(Tui_withEscapeTimeout(ms, map[string]any{})); err == nil ||
			!strings.Contains(err.Error(), "withEscapeTimeout") {
			t.Fatalf("withEscapeTimeout %d must be refused naming the builder: %v", ms, err)
		}
	}
}

func TestTuiDecoderWaitsTheEscapeTimeoutOnlyAfterEsc(t *testing.T) {
	dec := &tuiKeyDecoder{escWait: 3 * time.Millisecond}
	if evs := dec.feed([]byte{0x1b}); len(evs) != 0 || !dec.waiting() {
		t.Fatalf("a lone ESC must be held: %v", evs)
	}
	if got := dec.timeout(); got != 3*time.Millisecond {
		t.Fatalf("after ESC the wait is the escape timeout: %v", got)
	}
	if evs := dec.flush(); len(evs) != 1 || evs[0].kind != "escape" {
		t.Fatalf("flush gives Escape: %v", evs)
	}
	// A split UTF-8 character is not an escape sequence: it keeps the
	// default wait, so a 0 ms escape timeout never breaks a character.
	dec = &tuiKeyDecoder{escWait: 0}
	if evs := dec.feed([]byte{0xc3}); len(evs) != 0 {
		t.Fatalf("half a character must be held: %v", evs)
	}
	if got := dec.timeout(); got != tuiEscTimeout {
		t.Fatalf("a split character waits the default: %v", got)
	}
	if evs := dec.feed([]byte{0xa9}); len(evs) != 1 || evs[0].value != "é" {
		t.Fatalf("the character: %v", evs)
	}
}

// A 0 ms escape timeout delivers a lone Esc at once through the reader.
func TestTuiKeyReaderZeroEscapeTimeout(t *testing.T) {
	r, w := io.Pipe()
	got := make(chan keyEvent, 4)
	go tuiRunKeyReader(r, 0, func(ev keyEvent) bool { got <- ev; return true })
	start := time.Now()
	w.Write([]byte{0x1b})
	select {
	case ev := <-got:
		if ev.kind != "escape" {
			t.Fatalf("got %v", ev)
		}
		if el := time.Since(start); el > 40*time.Millisecond {
			t.Fatalf("Esc took %v with a 0 ms timeout", el)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("no Esc")
	}
	w.Close()
}

// ── #446: Sub.terminalSize ──

func TestSubTerminalSizeIsCollected(t *testing.T) {
	toMsg := func(x any) any { return x }
	m := newSubManager(make(chan any, 1))
	m.update(func(any) any {
		return Sub_batch([]any{Sub_none(), Sub_terminalSize(toMsg)})
	}, nil)
	if m.terminalSizeToMsg() == nil {
		t.Fatal("the terminalSize leaf must be found in a batch")
	}
	m.update(func(any) any { return Sub_none() }, nil)
	if m.terminalSizeToMsg() != nil {
		t.Fatal("a removed terminalSize leaf must be gone")
	}
}

func TestTuiSizeFeedSendsOnceAtStartAndOnEachChange(t *testing.T) {
	toMsg := func(x any) any { return x }
	var f tuiSizeFeed
	msg := f.next(toMsg, 80, 24)
	rec, ok := msg.(map[string]any)
	if !ok || rec["cols"] != 80 || rec["rows"] != 24 {
		t.Fatalf("first size: %#v", msg)
	}
	if f.next(toMsg, 80, 24) != nil {
		t.Fatal("the same size twice must not be sent")
	}
	if m := f.next(toMsg, 100, 30); m == nil || m.(map[string]any)["cols"] != 100 {
		t.Fatalf("a resize must be sent: %#v", m)
	}
	// Sub removed, then added again: the size is sent again.
	if f.next(nil, 100, 30) != nil {
		t.Fatal("no Sub, no Msg")
	}
	if f.next(toMsg, 100, 30) == nil {
		t.Fatal("a Sub added again must get the current size")
	}
}

// ── #449: String view paints only changed rows ──

func TestTuiStringPainterWritesOnlyChangedRows(t *testing.T) {
	var buf bytes.Buffer
	p := &tuiStringPainter{w: &buf}
	frame := "line one\nline two\nline three"
	p.paint(frame, 80, 24, false, nil)
	first := buf.String()
	if !strings.Contains(first, tuiClearScreen) || !strings.Contains(first, "line two") {
		t.Fatalf("the first frame is a full repaint: %q", first)
	}
	if !strings.HasPrefix(first, tuiSyncBegin) || !strings.HasSuffix(first, tuiSyncEnd) {
		t.Fatalf("a frame is wrapped in synchronized output: %q", first)
	}

	buf.Reset()
	p.paint(frame, 80, 24, false, nil)
	if buf.Len() != 0 {
		t.Fatalf("an unchanged frame writes nothing: %q", buf.String())
	}

	buf.Reset()
	p.paint("line one\nline 2\nline three", 80, 24, false, nil)
	out := buf.String()
	if strings.Contains(out, tuiClearScreen) {
		t.Fatalf("a one-row change must not clear the screen: %q", out)
	}
	if !strings.Contains(out, "\x1b[2;1H") || !strings.Contains(out, "line 2") {
		t.Fatalf("the changed row is written at row 2: %q", out)
	}
	if strings.Contains(out, "line one") || strings.Contains(out, "line three") {
		t.Fatalf("unchanged rows must not be written: %q", out)
	}
	if !strings.Contains(out, "\x1b[2;1H\x1b[0m\x1b[2Kline 2") {
		t.Fatalf("a changed row is erased before it is written (#475): %q", out)
	}

	// A shorter frame erases the rows it no longer has.
	buf.Reset()
	p.paint("line one", 80, 24, false, nil)
	out = buf.String()
	if !strings.Contains(out, "\x1b[2;1H\x1b[0m\x1b[2K") || !strings.Contains(out, "\x1b[3;1H\x1b[0m\x1b[2K") {
		t.Fatalf("rows 2 and 3 must be erased: %q", out)
	}

	// After a resize the next frame is a full repaint.
	p.reset()
	buf.Reset()
	p.paint("line one", 80, 24, false, nil)
	if !strings.Contains(buf.String(), tuiClearScreen) {
		t.Fatalf("after a resize the frame is a full repaint: %q", buf.String())
	}
}

// A colour that a row starts in (set on an earlier row) is restored when the
// row is painted alone, so a partial paint shows what a full repaint shows.
func TestTuiStringPainterCarriesTheColourIntoARow(t *testing.T) {
	var buf bytes.Buffer
	p := &tuiStringPainter{w: &buf}
	p.paint("\x1b[31mred\nstill red\x1b[0m\nplain", 80, 24, false, nil)
	buf.Reset()
	p.paint("\x1b[31mred\nstill RED\x1b[0m\nplain", 80, 24, false, nil)
	out := buf.String()
	if !strings.Contains(out, "\x1b[2;1H\x1b[0m\x1b[2K\x1b[31mstill RED") {
		t.Fatalf("row 2 must start in red: %q", out)
	}
}

// Rows that wrap, or more rows than the terminal has, fall back to a full
// repaint: the row of a line on the screen is not known then.
func TestTuiStringPainterFallsBackWhenRowsDoNotMap(t *testing.T) {
	var buf bytes.Buffer
	p := &tuiStringPainter{w: &buf}
	p.paint("a\nb", 10, 5, false, nil)
	buf.Reset()
	p.paint("a\n"+strings.Repeat("x", 11), 10, 5, false, nil)
	if !strings.Contains(buf.String(), tuiClearScreen) {
		t.Fatalf("a wrapping row must repaint in full: %q", buf.String())
	}
	buf.Reset()
	p.paint("1\n2\n3\n4\n5\n6", 10, 5, false, nil)
	if !strings.Contains(buf.String(), tuiClearScreen) {
		t.Fatalf("more rows than the terminal must repaint in full: %q", buf.String())
	}
}

// The line prompt (App.withInput) is drawn on the bottom row, and only
// when it or the view changed.
func TestTuiStringPainterPrompt(t *testing.T) {
	var buf bytes.Buffer
	p := &tuiStringPainter{w: &buf}
	p.paint("view", 80, 10, true, []rune("ab"))
	if !strings.Contains(buf.String(), "\x1b[10;1H\x1b[2K> ab") {
		t.Fatalf("the prompt is on the bottom row: %q", buf.String())
	}
	buf.Reset()
	p.paint("view", 80, 10, true, []rune("ab"))
	if buf.Len() != 0 {
		t.Fatalf("nothing changed: %q", buf.String())
	}
	buf.Reset()
	p.paint("view", 80, 10, true, []rune("abc"))
	out := buf.String()
	if !strings.Contains(out, "> abc") || strings.Contains(out, "view") {
		t.Fatalf("only the prompt is written: %q", out)
	}
}
