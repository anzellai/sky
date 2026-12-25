//go:build !js

package rt

import (
	"io"
	"strings"
	"testing"
	"time"
	"unicode/utf8"
)

// collectPaste runs the key reader over r and returns every event until r
// ends.
func collectPaste(t *testing.T, r io.Reader) []keyEvent {
	t.Helper()
	var evs []keyEvent
	done := make(chan struct{})
	go func() {
		tuiRunKeyReader(r, tuiEscTimeout, func(ev keyEvent) bool { evs = append(evs, ev); return true })
		close(done)
	}()
	select {
	case <-done:
	case <-time.After(30 * time.Second):
		t.Fatalf("key reader did not finish a large paste in 30 s")
	}
	return evs
}

// A bracketed paste larger than tuiPasteMax stays a paste until its real end
// marker: it arrives as ordered paste chunks of at most tuiPasteMax bytes
// that together are the exact text, and no byte of it becomes a key. Before
// the fix the paste ended at 1 MiB and every later byte (the end marker too)
// was one key, one update and one repaint each: a 2 MB paste took an hour.
func TestKeyReader_LargePasteIsChunkedNotKeys(t *testing.T) {
	// Multi-byte runes and CRLF line breaks, so a chunk cut could split a
	// rune or a "\r\n" pair.
	unit := "héllo wörld 😀 ok\r\n"
	var b strings.Builder
	for b.Len() < 5_000_000 {
		b.WriteString(unit)
	}
	body := b.String()
	want := strings.ReplaceAll(body, "\r\n", "\n")

	pr, pw := io.Pipe()
	go func() {
		pw.Write([]byte("\x1b[200~"))
		// Terminal-sized writes.
		for i := 0; i < len(body); i += 4096 {
			end := i + 4096
			if end > len(body) {
				end = len(body)
			}
			pw.Write([]byte(body[i:end]))
		}
		pw.Write([]byte("\x1b[201~x"))
		pw.Close()
	}()
	start := time.Now()
	evs := collectPaste(t, pr)
	took := time.Since(start)

	var got strings.Builder
	pastes, keys := 0, 0
	for i, ev := range evs {
		if ev.kind != "paste" {
			if i == len(evs)-1 && ev.kind == "char" && ev.value == "x" {
				continue
			}
			keys++
			continue
		}
		pastes++
		if len(ev.value) > tuiPasteMax {
			t.Fatalf("chunk %d is %d bytes, over tuiPasteMax", pastes, len(ev.value))
		}
		if !utf8.ValidString(ev.value) {
			t.Fatalf("chunk %d splits a UTF-8 character", pastes)
		}
		got.WriteString(ev.value)
	}
	if keys != 0 {
		t.Fatalf("%d bytes of the paste became key events (of %d events)", keys, len(evs))
	}
	if last := evs[len(evs)-1]; last.kind != "char" || last.value != "x" {
		t.Fatalf("key after the paste = %+v, want char x", last)
	}
	if got.String() != want {
		t.Fatalf("chunks total %d bytes, want %d exact bytes", got.Len(), len(want))
	}
	if pastes < 5 {
		t.Fatalf("%d paste events for a 5 MB paste, want chunks of at most 1 MiB", pastes)
	}
	if took > time.Second {
		t.Fatalf("5 MB paste took %v, want well under a second", took)
	}
	t.Logf("5 MB paste: %d chunks in %v", pastes, took)
}

// The end marker split across reads right after a chunk boundary still ends
// the paste, and the key after it is a key.
func TestKeyDecoder_LargePasteSplitEndMarker(t *testing.T) {
	d := &tuiKeyDecoder{}
	body := strings.Repeat("a", tuiPasteMax+tuiPasteMax/2)
	evs := feedAll(d, "\x1b[200~", body[:tuiPasteMax], body[tuiPasteMax:]+"\x1b[2", "01", "~z")
	var got strings.Builder
	for _, ev := range evs[:len(evs)-1] {
		if ev.kind != "paste" {
			t.Fatalf("non-paste event %+v inside the paste", ev)
		}
		got.WriteString(ev.value)
	}
	if got.String() != body {
		t.Fatalf("paste total %d bytes, want %d", got.Len(), len(body))
	}
	if last := evs[len(evs)-1]; last.kind != "char" || last.value != "z" {
		t.Fatalf("key after the paste = %+v, want char z", last)
	}
	if d.pasting {
		t.Fatalf("decoder still in paste mode after the end marker")
	}
}

// A paste with no end marker (a broken terminal) ends after the idle bound
// tuiPasteTimeout and delivers what came. The keys after it are keys.
func TestKeyReader_PasteWithoutEndMarkerEndsWhenIdle(t *testing.T) {
	pr, pw := io.Pipe()
	got := make(chan keyEvent, 8)
	go tuiRunKeyReader(pr, tuiEscTimeout, func(ev keyEvent) bool { got <- ev; return true })
	start := time.Now()
	if _, err := pw.Write([]byte("\x1b[200~half a paste")); err != nil {
		t.Fatal(err)
	}
	select {
	case ev := <-got:
		if ev.kind != "paste" || ev.value != "half a paste" {
			t.Fatalf("got %+v, want the paste text", ev)
		}
		if took := time.Since(start); took < tuiPasteTimeout/2 || took > 3*tuiPasteTimeout {
			t.Fatalf("paste ended after %v, want about %v", took, tuiPasteTimeout)
		}
	case <-time.After(5 * tuiPasteTimeout):
		t.Fatalf("paste with no end marker never ended")
	}
	pw.Write([]byte("q"))
	select {
	case ev := <-got:
		if ev.kind != "char" || ev.value != "q" {
			t.Fatalf("key after the ended paste = %+v, want char q", ev)
		}
	case <-time.After(time.Second):
		t.Fatalf("key after the ended paste never arrived")
	}
	pw.Close()
}
