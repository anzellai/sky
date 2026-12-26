//go:build !js

package rt

import (
	"bytes"
	"reflect"
	"strings"
	"testing"
)

// ── #475: a row-painted frame shows what a full repaint shows ──
//
// The bytes are replayed into the runtime's own terminal model (vtScreen,
// term_screen.go, the emulator behind Std.Ui.Terminal), so the test compares
// the cells (text and colour) and the cursor of a row paint with those of a
// full repaint.

// assertRowPaintMatchesFull paints each frame in turn through one painter
// and, after each, compares the screen and the cursor with a fresh full
// repaint of that frame.
func assertRowPaintMatchesFull(t *testing.T, cols, rows int, frames ...string) {
	t.Helper()
	var buf bytes.Buffer
	p := &tuiStringPainter{w: &buf}
	scr := newVTScreen(cols, rows)
	for k, f := range frames {
		buf.Reset()
		p.paint(f, cols, rows, false, nil)
		scr.feedString(buf.String())

		var fb bytes.Buffer
		fp := &tuiStringPainter{w: &fb}
		fp.paint(f, cols, rows, false, nil)
		full := newVTScreen(cols, rows)
		full.feedString(fb.String())

		got, want := strings.Join(scr.text(), "\n"), strings.Join(full.text(), "\n")
		if got != want {
			t.Fatalf("frame %d: row paint shows\n%s\nfull repaint shows\n%s\nbytes %q", k, got, want, buf.String())
		}
		if !reflect.DeepEqual(scr.lines, full.lines) {
			t.Fatalf("frame %d: the cells differ in colour (bytes %q)", k, buf.String())
		}
		if scr.cx != full.cx || scr.cy != full.cy || scr.cursorOn != full.cursorOn {
			t.Fatalf("frame %d: row paint leaves the cursor at %d;%d (shown %v), full repaint at %d;%d (shown %v); bytes %q",
				k, scr.cy+1, scr.cx+1, scr.cursorOn, full.cy+1, full.cx+1, full.cursorOn, buf.String())
		}
	}
}

func TestTuiRowPaintCursorAtEndOfLastRow(t *testing.T) {
	// The view places the cursor on row 1, column 5, with a cursor shape
	// and visibility sequence at the end of its last row.
	cur := "\x1b[1;5H\x1b[3 q\x1b[?25h"
	assertRowPaintMatchesFull(t, 20, 6,
		"hello world\nsecond\nlast"+cur,
		"hello world\nSECOND\nlast"+cur,      // another row changes
		"hello world\nSECOND\nlast\x1b[2;3H", // only the cursor moves
		"hello world\nSECOND\nLAST\x1b[2;3H",
		"hello world\nsecond\nLAST\x1b[2;3H", // last row unchanged, cursor kept
	)
}

func TestTuiRowPaintCursorWithColourAndRelativeMoves(t *testing.T) {
	assertRowPaintMatchesFull(t, 30, 8,
		"\x1b[31mtitle\x1b[0m\nbody one\nbody two\x1b[A\x1b[3G",
		"\x1b[31mtitle\x1b[0m\nbody ONE\nbody two\x1b[A\x1b[3G",
		"\x1b[32mtitle\x1b[0m\nbody ONE\nbody two\x1b[A\x1b[3G",
		"\x1b[32mtitle\x1b[0m\nbody ONE",
		"\x1b[32mtitle\x1b[0m\nbody ONE\nnew row",
	)
}
