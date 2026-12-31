//go:build !js

// Sky.Tui — full-screen terminal UI backend.
//
// A Sky.Tui program follows the same TEA shape as Sky.Live / Sky.Cli
// (init / update / view / subscriptions), with two TUI-specific tweaks:
//
//   - view : Model -> String          — full-screen render, repainted
//                                       on every Msg
//   - onKey : Key -> Msg              — translate a keypress to a Msg
//
// Compared to Sky.Cli (line-oriented, blocking ReadLine, view = prompt),
// Sky.Tui uses raw mode + alt-screen so:
//
//   - Every keystroke fires immediately (no Enter required)
//   - Arrow keys / function keys decode to typed Key constructors
//   - The view OWNS the screen — clear-and-redraw between frames
//   - Sub.every actually drives visible animation (clocks, spinners)
//
// On exit (Quit Msg → user-initiated, or Ctrl-C from outside the
// program), terminal state is restored and the alt-screen is dropped
// so the user's shell prompt comes back as if the program were never
// there. Panics inside dispatch are recovered so a Sky-side bug can't
// leave the terminal in raw mode.
//
// Sky-side surface:
//
//   type alias KeyEvent =
//       { kind : String       -- "char" | "enter" | "escape" | ...
//       , value : String      -- for "char": the char; "ctrl": the letter
//       }
//
//   main =
//       Tui.program
//           { init = init
//           , update = update
//           , view = view
//           , subscriptions = subscriptions
//           , onKey = onKey
//           }
//           |> Task.run
//
// Why a record instead of a Sky ADT (KeyChar / KeyEnter / KeyCtrl)?
// The runtime would need to look up user-defined constructors by name
// to synthesise Sky-side values, and the codegen doesn't yet expose a
// "construct ADT value by source-name + args" hook. A record is dead
// simple from Go (`map[string]any{"Kind": k, "Value": v}` lands as
// a Sky record literal at the boundary), and pattern-matching on
// `(k.kind, k.value)` is ergonomic enough.
//
// If/when codegen gains a ctor registry, the surface can graduate to a
// typed `Key` ADT without changing the runtime's decoding logic — only
// the `tuiKeyToSky` shim swaps record-build for ctor-call.
//
// Key kind strings (the runtime constants):
//
//   "char"      — printable rune: value is the character ("a", "?", "é")
//   "enter"     — Enter / Return key
//   "escape"    — Esc key, alone (not start of a CSI sequence)
//   "backspace" — Backspace / Delete-back
//   "tab"       — Tab key
//   "space"     — Space bar
//   "up"        — Arrow Up (CSI A)
//   "down"      — Arrow Down (CSI B)
//   "right"     — Arrow Right (CSI C)
//   "left"      — Arrow Left (CSI D)
//   "ctrl"      — Ctrl-<letter>: value is the lowercase letter ("c", "z")
//   "other"     — escape sequence we didn't decode: value is the raw
//                 byte string

package rt

import (
	"encoding/json"
	"fmt"
	"io"
	"os"
	"os/signal"
	"reflect"
	"strconv"
	"strings"
	"unicode/utf8"

	"golang.org/x/term"
)

const (
	tuiAltScreenEnter = "\x1b[?1049h"
	tuiAltScreenExit  = "\x1b[?1049l"
	tuiCursorHome     = "\x1b[H"
	tuiClearScreen    = "\x1b[2J"
	tuiHideCursor     = "\x1b[?25l"
	tuiShowCursor     = "\x1b[?25h"
)

// keyEvent is the Go-side representation of a decoded keypress.
// It maps to a Sky Key value via tuiKeyToSky.
//
// Modifier bits are populated by the decoder for sequences that
// carry them (CSI 1;<mod><letter> for modified arrows / F-keys,
// CSI <num>;<mod>~ for modified Home/End/etc.). For unmodified
// keys all three modifier flags are false.
type keyEvent struct {
	kind  string // "char", "enter", "escape", "backspace", ...
	value string // KeyChar string, KeyCtrl letter, KeyOther escape seq
	shift bool
	alt   bool
	ctrl  bool
}

// Tui_program is the Task-shaped entry point. Calling it returns a
// thunk; Task.run forces it and the program runs until it quits.
//
// Quitting (the documented rule, shared with Tui.app): Ctrl-C exits a
// terminal program and restores the terminal, and is not delivered to
// onKey — raw mode turns the terminal's SIGINT into a 0x03 byte, so the
// runtime is the only thing that can honour it, and an app that forwards
// every key to onKey (a total `\key -> ...`) could otherwise never be
// interrupted. The one exception is App.withCtrlCAsKey (#457): an app that
// asks for Ctrl-C AND has an onKey handler gets it as a key
// (tuiCtrlCQuits). A program with NO onKey handler and no line input also
// quits on `q`. Stdin EOF exits too.
func Tui_program(cfg any) any {
	return func() any {
		return tuiProgramRun(cfg)
	}
}

func tuiProgramRun(cfg any) any {
	StackGuard()
	initFn := fieldOrNil(cfg, "Init")
	updateFn := fieldOrNil(cfg, "Update")
	viewFn := fieldOrNil(cfg, "View")
	onKeyFn := fieldOrNil(cfg, "OnKey")
	onLineFn := fieldOrNil(cfg, "OnLine")
	onPasteFn := fieldOrNil(cfg, "OnPaste")
	onMouseFn := fieldOrNil(cfg, "OnMouse")
	subsFn := fieldOrNil(cfg, "Subscriptions")
	guardFn := fieldOrNil(cfg, "Guard")
	dur := durableCtxOf(fieldOrNil(cfg, "Durable"))
	if initFn == nil || updateFn == nil || viewFn == nil {
		return Err[any, any](ErrInvalidInput(
			"Tui.program: cfg must define init / update / view"))
	}
	escWait, err := tuiEscapeWait(cfg)
	if err != nil {
		return Err[any, any](ErrInvalidInput(err.Error()))
	}

	// Stdin must be a TTY for raw mode. Piped stdin (e.g. testing) is
	// rejected with a useful error rather than mysteriously hanging.
	stdin := os.Stdin
	fd := int(stdin.Fd())
	if !term.IsTerminal(fd) {
		return tuiNotATerminal("NotATerminal",
			"Tui.program: stdin is not a terminal — use a real TTY (or test the program shape via Sky.Cli)")
	}

	oldState, err := term.MakeRaw(fd)
	if err != nil {
		msg := "Tui.program: cannot enter raw mode: " + err.Error()
		fmt.Fprintln(os.Stderr, msg)
		return Err[any, any](ErrIo(msg))
	}

	// Publish state for safeGo's panic recovery + the signal handler.
	state := &tuiState{fd: fd, raw: true, oldState: oldState}
	tuiInstallState(state)
	cleanShutdown := installCleanShutdown()
	quitCh := make(chan struct{})
	defer func() {
		close(quitCh)
		tuiTeardown()
		tuiUninstallState()
		close(cleanShutdown)
		tuiFlushWarnings()
	}()

	fmt.Print(tuiAltScreenEnter)
	state.altScreen = true
	fmt.Print(tuiHideCursor)
	state.cursorHidden = true
	fmt.Print(tuiClearScreen)
	fmt.Print(tuiCursorHome)
	// App.withMouse / App.withPaste turn their modes on; every exit path
	// (tuiTeardown) and a suspend turn every mode off again.
	state.modes = tuiModeEscapes(onMouseFn != nil, true, onPasteFn != nil)
	state.mouseEnabled, state.bracketedPaste = onMouseFn != nil, onPasteFn != nil
	fmt.Print(state.modes)

	// msgCh is the unified Msg pipe (keys, sub ticks, Cmd results,
	// published payloads, resizes). eofCh signals stdin EOF / error.
	msgCh := make(chan any, 64)
	eofCh := make(chan struct{})
	loop := newTeaLoop(msgCh, updateFn, guardFn, dur)
	// A Task-shaped PubSub.publish reaches this loop's subscribers (#555).
	defer loop.attach()()
	loop.suspendable = tuiCanSuspend
	var jobs tuiJobControl

	safeGo("Tui.program key reader", func() {
		defer close(eofCh)
		StackGuard()

		tuiRunKeyReader(stdin, escWait, func(ev keyEvent) bool {
			select {
			case msgCh <- tuiKeyMsg{ev: ev}:
				return true
			case <-quitCh:
				return false
			}
		})
	})
	tuiWatchResize(msgCh, quitCh)
	tuiWatchJobControl(msgCh, quitCh)

	// Initial state.
	initRes := SkyCall(initFn, struct{}{})
	model := tupleFirst(initRes)
	// Durable: restore the persisted model (if any) before the first render.
	model = dur.bootFixed(model)
	if cmd := tupleSecond(initRes); cmd != nil {
		loop.runCmd(cmd)
	}

	subMgr := loop.subs
	subMgr.update(subsFn, model)
	defer subMgr.stopAll()
	tuiSetQuitHook(tuiQuitHookFor(subMgr, msgCh, quitCh))
	defer tuiSetQuitHook(nil)

	// Line input (App.withInput on a String-view TUI): the runtime owns
	// a one-line prompt on the bottom row; Enter dispatches onLine.
	var line []rune
	painter := &tuiStringPainter{w: os.Stdout}
	render := func() {
		cols, rows := tuiTermSize(fd)
		tuiRenderProgram(painter, viewFn, model, onLineFn != nil, line, cols, rows)
	}
	// Sub.terminalSize: the size at start and after each resize that changes
	// it. Each size Msg is applied in turn until the Sub has the current size.
	var sizes tuiSizeFeed
	feedSize := func() {
		for n := 0; n < 4; n++ {
			cols, rows := tuiTermSize(fd)
			msg := sizes.next(subMgr.terminalSizeToMsg(), cols, rows)
			if msg == nil {
				return
			}
			model = loop.apply(msg, model)
			subMgr.update(subsFn, model)
		}
	}
	feedSize()
	render()

	for {
		var raw any
		select {
		case raw = <-msgCh:
		case <-eofCh:
			return Ok[any, any](struct{}{})
		}
		var appMsg any
		switch m := raw.(type) {
		case tuiQuitSignalMsg:
			f := subMgr.quitSignalToMsg()
			if f == nil {
				continue
			}
			if appMsg = SkyCall(f, m.name); appMsg == nil {
				continue
			}
		case tuiResizeMsg:
			painter.reset()
			feedSize()
			render()
			continue
		case tuiSuspendMsg, tuiContMsg:
			// App.suspend, SIGTSTP or SIGCONT: the whole frame is drawn
			// again on the terminal taken back, then Sub.onResume.
			var repaint, resumed bool
			if _, ok := m.(tuiSuspendMsg); ok {
				repaint, resumed = jobs.suspend()
			} else {
				repaint, resumed = jobs.cont()
			}
			if repaint {
				painter.reset()
				feedSize()
				render()
			}
			if appMsg = subMgr.onResumeMsg(); !resumed || appMsg == nil {
				continue
			}
		case tuiKeyMsg:
			ev := m.ev
			if ev.kind == "ctrl" && ev.value == "c" && tuiCtrlCQuits(cfg, onKeyFn) {
				return Ok[any, any](struct{}{})
			}
			// App.withPaste / App.withMouse: their events go to their own
			// handler; without one they reach onKey as before.
			if ev.kind == "paste" && onPasteFn != nil {
				if appMsg = tuiPasteMsg(onPasteFn, ev); appMsg == nil {
					continue
				}
				break
			}
			if ev.kind == "mouse" && onMouseFn != nil {
				if appMsg = tuiMouseMsg(onMouseFn, ev); appMsg == nil {
					continue
				}
				break
			}
			if onLineFn != nil {
				handled, submitted, text := tuiLineEdit(&line, ev)
				if submitted {
					appMsg = SkyCall(onLineFn, text)
				} else if handled {
					render()
					continue
				}
			}
			if appMsg == nil {
				if onKeyFn == nil {
					if onLineFn == nil && ev.kind == "char" && ev.value == "q" && !ev.alt {
						return Ok[any, any](struct{}{})
					}
					continue
				}
				appMsg = SkyCall(onKeyFn, tuiKeyToSky(onKeyFn, ev))
			}
			if appMsg == nil {
				continue
			}
		default:
			var ok bool
			if appMsg, ok = loop.resolve(raw); !ok {
				continue
			}
		}
		model = loop.apply(appMsg, model)
		subMgr.update(subsFn, model)
		feedSize()
		render()
	}
}

// tuiLineEdit applies one key to the runtime-owned input line. It
// returns handled=true when the key belongs to the line editor, and
// submitted=true (with the text) when Enter completes the line.
func tuiLineEdit(line *[]rune, ev keyEvent) (handled, submitted bool, text string) {
	switch ev.kind {
	case "char":
		if ev.alt {
			return false, false, ""
		}
		*line = append(*line, []rune(ev.value)...)
		return true, false, ""
	case "space":
		*line = append(*line, ' ')
		return true, false, ""
	case "paste":
		body := strings.NewReplacer("\n", " ", "\t", " ").Replace(sanitiseString(ev.value))
		*line = append(*line, []rune(body)...)
		return true, false, ""
	case "backspace":
		if n := len(*line); n > 0 {
			*line = (*line)[:n-1]
		}
		return true, false, ""
	case "enter":
		text = string(*line)
		*line = (*line)[:0]
		return true, true, text
	}
	return false, false, ""
}

// tuiWatchResize pushes a tuiResizeMsg into msgCh on every SIGWINCH until
// quitCh closes.
func tuiWatchResize(msgCh chan<- any, quitCh <-chan struct{}) {
	StackGuard()
	winchCh := make(chan os.Signal, 1)
	notifyWindowResize(winchCh) // SIGWINCH; no-op where there is none
	safeGo("SIGWINCH watcher", func() {
		defer signal.Stop(winchCh)
		for {
			select {
			case <-quitCh:
				return
			case <-winchCh:
				select {
				case msgCh <- tuiResizeMsg{}:
				case <-quitCh:
					return
				}
			}
		}
	})
}

// tuiCRLF converts a view's line breaks to CR LF. Raw mode turns off the
// terminal's output post-processing (OPOST), so a bare "\n" moves down
// WITHOUT returning to column 0 and a multi-line String view staircases
// across the screen.
func tuiCRLF(s string) string {
	s = strings.ReplaceAll(s, "\r\n", "\n")
	return strings.ReplaceAll(s, "\n", "\r\n")
}

// tuiStringPainter draws a String view (App.tui) on the alt-screen. The
// first frame, and the first after a resize (reset), is a full repaint:
// clear the screen and write the view from the top-left. Every later frame
// writes only the rows that changed since the frame before, each at its own
// row (`CSI row;1 H`), starting from the colour (SGR state) the full view
// would have at that row and erasing the rest of the row; rows the new view
// no longer has are erased. An unchanged frame writes nothing. Each frame is
// wrapped in synchronized output (DEC mode 2026), so a terminal that knows
// it shows the frame at once; a terminal that does not ignores the mode.
//
// A row-by-row paint needs the row of each line on the screen. When a line
// is wider than the terminal (it wraps) or the view has more lines than the
// terminal has rows (it scrolls), that row is not known, and the frame is a
// full repaint instead, as before.
type tuiStringPainter struct {
	w io.Writer
	// prev holds each row of the last frame painted (its starting SGR state
	// and its text); nil means the next frame is a full repaint.
	prev   []string
	prompt string // the last prompt row written ("" when none)
}

const (
	tuiSyncBegin = "\x1b[?2026h"
	tuiSyncEnd   = "\x1b[?2026l"
)

// reset makes the next frame a full repaint (after a resize).
func (p *tuiStringPainter) reset() { p.prev, p.prompt = nil, "" }

// tuiViewRows splits a view into rows, and gives each row the SGR sequences
// in effect where it starts (everything since the last reset), so a row
// painted alone starts in the colour a full repaint gives it.
func tuiViewRows(view string) (rows []string, states []string) {
	lines := strings.Split(strings.ReplaceAll(view, "\r\n", "\n"), "\n")
	var state strings.Builder
	for _, ln := range lines {
		rows = append(rows, ln)
		states = append(states, state.String())
		for i := 0; i < len(ln); i++ {
			if ln[i] != 0x1b || i+1 >= len(ln) || ln[i+1] != '[' {
				continue
			}
			j := i + 2
			for j < len(ln) && (ln[j] >= '0' && ln[j] <= '9' || ln[j] == ';' || ln[j] == ':') {
				j++
			}
			if j < len(ln) && ln[j] == 'm' {
				seq := ln[i : j+1]
				if seq == "\x1b[m" || seq == "\x1b[0m" {
					state.Reset()
				} else {
					state.WriteString(seq)
				}
				i = j
			}
		}
	}
	return rows, states
}

// tuiVisibleWidth is the display width of a row with its escape sequences
// left out (a tab counts as the 8 columns it can take at most).
func tuiVisibleWidth(s string) int {
	var plain strings.Builder
	for i := 0; i < len(s); i++ {
		c := s[i]
		if c == 0x1b && i+1 < len(s) {
			switch s[i+1] {
			case '[':
				j := i + 2
				for j < len(s) && (s[j] < 0x40 || s[j] > 0x7e) {
					j++
				}
				i = j
				continue
			case ']':
				j := i + 2
				for j < len(s) && s[j] != 0x07 && !(s[j] == 0x1b && j+1 < len(s) && s[j+1] == '\\') {
					j++
				}
				if j < len(s) && s[j] == 0x1b {
					j++
				}
				i = j
				continue
			}
		}
		if c == '\t' {
			plain.WriteString("        ")
			continue
		}
		plain.WriteByte(c)
	}
	return displayWidth(plain.String())
}

// tuiClampCursor keeps a 1-based cursor on the screen: rows 1..rows,
// columns 1..cols+1 (one past the last column, where a full row leaves it).
// A named function, not a closure, so the stack-guard lint sees no call
// through a function value.
func tuiClampCursor(r, c, cols, rows int) (int, int) {
	return max(1, min(r, rows)), max(1, min(c, cols+1))
}

// tuiCsiArg is CSI parameter k, with a missing or zero parameter read as 1.
func tuiCsiArg(ns []int, k int) int {
	if k < len(ns) && ns[k] > 0 {
		return ns[k]
	}
	return 1
}

// tuiFinalCursor is the 1-based cursor position a full repaint of rows
// leaves (the rows fit the screen, so none wraps): each row's text moves
// the cursor right by its width, each line break to column 1 of the next
// row, and the view's own cursor sequences (CUP, HVP, CUU, CUD, CUF, CUB,
// CNL, CPL, CHA, VPA, CR) move it as a terminal does.
func tuiFinalCursor(lines []string, cols, rows int) (int, int) {
	r, c := 1, 1
	for k, ln := range lines {
		if k > 0 {
			r, c = r+1, 1
			r, c = tuiClampCursor(r, c, cols, rows)
		}
		for i := 0; i < len(ln); {
			ch := ln[i]
			if ch == 0x1b && i+1 < len(ln) && ln[i+1] == '[' {
				j := i + 2
				private := j < len(ln) && (ln[j] == '?' || ln[j] == '>' || ln[j] == '=' || ln[j] == '<')
				for j < len(ln) && (ln[j] < 0x40 || ln[j] > 0x7e) {
					j++
				}
				if j >= len(ln) {
					break
				}
				params := ln[i+2 : j]
				if !private && !strings.ContainsAny(params, " !\"#$%&'()*+,-./") {
					var ns []int
					for _, f := range strings.Split(params, ";") {
						n, _ := strconv.Atoi(f)
						ns = append(ns, n)
					}
					switch ln[j] {
					case 'H', 'f':
						r, c = tuiCsiArg(ns, 0), tuiCsiArg(ns, 1)
					case 'A':
						r -= tuiCsiArg(ns, 0)
					case 'B':
						r += tuiCsiArg(ns, 0)
					case 'C':
						c += tuiCsiArg(ns, 0)
					case 'D':
						c -= tuiCsiArg(ns, 0)
					case 'E':
						r, c = r+tuiCsiArg(ns, 0), 1
					case 'F':
						r, c = r-tuiCsiArg(ns, 0), 1
					case 'G', '`':
						c = tuiCsiArg(ns, 0)
					case 'd':
						r = tuiCsiArg(ns, 0)
					}
					r, c = tuiClampCursor(r, c, cols, rows)
				}
				i = j + 1
				continue
			}
			if ch == 0x1b && i+1 < len(ln) && ln[i+1] == ']' {
				j := i + 2
				for j < len(ln) && ln[j] != 0x07 && !(ln[j] == 0x1b && j+1 < len(ln) && ln[j+1] == '\\') {
					j++
				}
				if j < len(ln) && ln[j] == 0x1b {
					j++
				}
				i = j + 1
				continue
			}
			if ch == '\r' {
				c = 1
				i++
				continue
			}
			ru, size := utf8.DecodeRuneInString(ln[i:])
			if ru == '\t' {
				c = min(((c-1)/8+1)*8+1, cols)
			} else if ch >= 0x20 && ch != 0x7f {
				c += displayWidthRune(ru)
			}
			r, c = tuiClampCursor(r, c, cols, rows)
			i += size
		}
	}
	// A cursor past the last column (the pending wrap) shows on it.
	if c > cols {
		c = cols
	}
	return r, c
}

// paint draws one frame: the view, and with prompt the line prompt
// "> <line>" on the bottom row.
func (p *tuiStringPainter) paint(view string, cols, rows int, prompt bool, line []rune) {
	cur, states := tuiViewRows(view)
	keys := make([]string, len(cur))
	avail := rows
	if prompt {
		avail-- // the prompt owns the bottom row
	}
	fits := len(cur) <= avail
	for i := range cur {
		keys[i] = states[i] + "\x00" + cur[i]
		if fits && tuiVisibleWidth(cur[i]) > cols {
			fits = false
		}
	}
	promptRow := ""
	if prompt {
		promptRow = fmt.Sprintf("\x1b[%d;1H\x1b[2K> %s", rows, sanitiseString(string(line)))
	}
	var b strings.Builder
	if p.prev == nil || !fits {
		b.WriteString(tuiCursorHome)
		b.WriteString(tuiClearScreen)
		b.WriteString(tuiCursorHome)
		b.WriteString(tuiCRLF(view))
		b.WriteString(promptRow)
		if fits {
			p.prev = keys
		} else {
			p.prev = nil
		}
		p.prompt = promptRow
		p.write(b.String())
		return
	}
	// Each changed row is erased first (EL 2 erases the whole row wherever
	// the cursor is) and then written. Erasing after the text (EL 0) would
	// run at the cursor, and a row that ends with a cursor sequence (a view
	// that places the terminal cursor itself) moves it first (#475).
	for i := range cur {
		if i < len(p.prev) && p.prev[i] == keys[i] {
			continue
		}
		fmt.Fprintf(&b, "\x1b[%d;1H\x1b[0m\x1b[2K%s%s\x1b[0m", i+1, states[i], cur[i])
	}
	for i := len(cur); i < len(p.prev); i++ {
		fmt.Fprintf(&b, "\x1b[%d;1H\x1b[0m\x1b[2K", i+1)
	}
	if promptRow != p.prompt {
		b.WriteString(promptRow)
	}
	if b.Len() > 0 {
		// Leave the cursor where a full repaint of this frame leaves it, so
		// a cursor the view placed stays put when other rows change.
		r, c := tuiFinalCursor(cur, cols, rows)
		if promptRow != "" {
			r, c = rows, 3+displayWidth(sanitiseString(string(line)))
			if c > cols {
				c = cols
			}
		}
		fmt.Fprintf(&b, "\x1b[%d;%dH", r, c)
	}
	p.prev = keys
	p.prompt = promptRow
	if b.Len() > 0 {
		p.write(b.String())
	}
}

func (p *tuiStringPainter) write(frame string) {
	io.WriteString(p.w, tuiSyncBegin+frame+tuiSyncEnd)
}

// tuiRenderProgram renders view(model) through the painter.
func tuiRenderProgram(p *tuiStringPainter, viewFn, model any, prompt bool, line []rune, cols, rows int) {
	out := SkyCall(viewFn, model)
	s := ""
	switch v := out.(type) {
	case string:
		s = v
	default:
		s = fmt.Sprintf("%v", stackShallow(out))
	}
	p.paint(s, cols, rows, prompt, line)
}

// tuiDecodeKey reads one keypress from buf. Returns the keyEvent and
// the number of bytes consumed. Recognises:
//
//   - Plain UTF-8 char        (KeyChar)
//   - 0x0d / 0x0a             (KeyEnter)
//   - 0x1b                    (KeyEscape — when alone)
//   - 0x7f / 0x08             (KeyBackspace)
//   - 0x09                    (KeyTab)
//   - 0x20                    (KeySpace)
//   - 0x01..0x1a (except 9/10/13/27)  (KeyCtrl <letter>)
//   - ESC [ A/B/C/D           (Up / Down / Right / Left)
//   - ESC O P/Q/R/S           (F1..F4)         — emitted as KeyOther for now
//   - ESC [ <num> ~           (Home/End/Insert/Delete) — KeyOther for now
//
// Anything else: KeyOther of the raw bytes.
func tuiDecodeKey(buf []byte) (keyEvent, int) {
	StackGuard()
	if len(buf) == 0 {
		return keyEvent{kind: "other", value: ""}, 0
	}
	b := buf[0]
	switch {
	case b == 0x0d || b == 0x0a:
		return keyEvent{kind: "enter"}, 1
	case b == 0x09:
		return keyEvent{kind: "tab"}, 1
	case b == 0x20:
		return keyEvent{kind: "space"}, 1
	case b == 0x7f || b == 0x08:
		return keyEvent{kind: "backspace"}, 1
	case b == 0x1b:
		// Escape sequence or solo Esc.
		if len(buf) == 1 {
			return keyEvent{kind: "escape"}, 1
		}
		// CSI: ESC [
		if buf[1] == '[' && len(buf) >= 3 {
			// SGR mouse: ESC [ < button ; col ; row M (press) or m (release)
			// Encoded as kind="mouse" value="<button>:<col>:<row>:<M|m>".
			if buf[2] == '<' {
				end := 3
				for end < len(buf) {
					c := buf[end]
					end++
					if c == 'M' || c == 'm' {
						body := string(buf[3 : end-1]) // "button;col;row"
						kind := byte('M')
						if c == 'm' {
							kind = 'm'
						}
						return keyEvent{kind: "mouse", value: body + ":" + string(kind)}, end
					}
				}
				return keyEvent{kind: "other", value: string(buf[:end])}, end
			}
			// CSI 1;<mod><letter> form: modifier-prefixed arrow / Home /
			// End / F-keys. e.g. `\x1b[1;5C` = Ctrl-Right (used for
			// word-jump in input editors), `\x1b[1;2H` = Shift-Home.
			// The modifier byte's bits encode: 1=base, +1=Shift,
			// +2=Alt, +4=Ctrl, +8=Meta. We map the common cases.
			if buf[2] == '1' && len(buf) >= 6 && buf[3] == ';' {
				mod := buf[4]
				final := buf[5]
				ev := keyEvent{}
				switch final {
				case 'A':
					ev.kind = "up"
				case 'B':
					ev.kind = "down"
				case 'C':
					ev.kind = "right"
				case 'D':
					ev.kind = "left"
				case 'H':
					ev.kind = "home"
				case 'F':
					ev.kind = "end"
				case 'P':
					ev.kind = "fn"
					ev.value = "1"
				case 'Q':
					ev.kind = "fn"
					ev.value = "2"
				case 'R':
					ev.kind = "fn"
					ev.value = "3"
				case 'S':
					ev.kind = "fn"
					ev.value = "4"
				}
				if ev.kind != "" {
					switch mod {
					case '2':
						ev.shift = true
					case '3':
						ev.alt = true
					case '4':
						ev.shift = true
						ev.alt = true
					case '5':
						ev.ctrl = true
					case '6':
						ev.shift = true
						ev.ctrl = true
					case '7':
						ev.alt = true
						ev.ctrl = true
					case '8':
						ev.shift = true
						ev.alt = true
						ev.ctrl = true
					}
					return ev, 6
				}
			}
			// CSI ~ form: ESC [ <num> ~ → Home/End/Insert/Delete/PageUp/PageDown/F-keys.
			if buf[2] >= '0' && buf[2] <= '9' {
				end := 3
				for end < len(buf) {
					c := buf[end]
					end++
					if c == '~' {
						num := string(buf[2 : end-1])
						switch num {
						case "1", "7":
							return keyEvent{kind: "home"}, end
						case "4", "8":
							return keyEvent{kind: "end"}, end
						case "3":
							return keyEvent{kind: "delete"}, end
						case "5":
							return keyEvent{kind: "pageup"}, end
						case "6":
							return keyEvent{kind: "pagedown"}, end
						case "11", "12", "13", "14", "15":
							return keyEvent{kind: "fn", value: num}, end
						case "17", "18", "19", "20", "21", "23", "24":
							return keyEvent{kind: "fn", value: num}, end
						case "200":
							// Bracketed paste START. The reader-goroutine
							// state-machine in tui_ui.go aggregates bytes
							// until the matching 201~ end marker. We
							// emit a marker event here so the goroutine
							// can switch into paste-aggregation mode.
							return keyEvent{kind: "paste-start"}, end
						case "201":
							return keyEvent{kind: "paste-end"}, end
						}
						return keyEvent{kind: "other", value: string(buf[:end])}, end
					}
					if c >= 0x40 && c <= 0x7e {
						break
					}
				}
				return keyEvent{kind: "other", value: string(buf[:end])}, end
			}
			switch buf[2] {
			case 'A':
				return keyEvent{kind: "up"}, 3
			case 'B':
				return keyEvent{kind: "down"}, 3
			case 'C':
				return keyEvent{kind: "right"}, 3
			case 'D':
				return keyEvent{kind: "left"}, 3
			case 'H':
				return keyEvent{kind: "home"}, 3
			case 'F':
				return keyEvent{kind: "end"}, 3
			}
			// Unrecognised CSI — consume up to the final byte (in
			// 0x40..0x7e) so we don't leave dangling bytes for the
			// next read to mistake as separate keys.
			end := 2
			for end < len(buf) {
				c := buf[end]
				end++
				if c >= 0x40 && c <= 0x7e {
					break
				}
			}
			return keyEvent{kind: "other", value: string(buf[:end])}, end
		}
		// SS3: ESC O — F-keys on some terminals (xterm-style F1-F4).
		// Maps the 4 main function keys; everything else stays
		// "other" for the user's onKey to pattern-match if needed.
		if buf[1] == 'O' && len(buf) >= 3 {
			switch buf[2] {
			case 'P':
				return keyEvent{kind: "fn", value: "1"}, 3
			case 'Q':
				return keyEvent{kind: "fn", value: "2"}, 3
			case 'R':
				return keyEvent{kind: "fn", value: "3"}, 3
			case 'S':
				return keyEvent{kind: "fn", value: "4"}, 3
			}
			return keyEvent{kind: "other", value: string(buf[:3])}, 3
		}
		// ESC followed by a plain key is how terminals send Alt+<key>
		// (Meta sends ESC prefix). Decode the key after the ESC and set
		// the alt flag. ESC ESC stays a lone Escape (the second ESC
		// starts the next key).
		if buf[1] != 0x1b {
			inner, n := tuiDecodeKey(buf[1:])
			if n > 0 {
				inner.alt = true
				return inner, 1 + n
			}
		}
		return keyEvent{kind: "escape"}, 1
	case b >= 0x01 && b <= 0x1a:
		// Ctrl-A .. Ctrl-Z (excluding Tab, LF, CR which we handled
		// above as named keys, and ESC which is 0x1b).
		letter := string(rune('a' + b - 1))
		return keyEvent{kind: "ctrl", value: letter}, 1
	}
	// Plain UTF-8 char.
	r, size := utf8.DecodeRune(buf)
	if r == utf8.RuneError && size == 1 {
		return keyEvent{kind: "other", value: string(buf[:1])}, 1
	}
	return keyEvent{kind: "char", value: string(r)}, size
}

// tuiKeyToSky converts a keyEvent into the type onKey expects as its
// first parameter. Sky's typed codegen emits a real Go struct
// (e.g. `Main_KeyEvent_R{Kind: ..., Value: ...}`) for record type
// aliases, so we can't pass a generic `map[string]any` — SkyCall's
// reflect.Call would reject it.
//
// Mirrors live.go's decodeMsgArg trick: marshal the keyEvent as JSON,
// then json.Unmarshal into a freshly-allocated instance of the
// function's expected parameter type. Go's json.Unmarshal is case-
// insensitive for struct field matching, so Sky-side `{kind,value}`
// lands correctly in the codegen's `Kind`/`Value` fields without us
// needing to know the exact type name.
//
// Fallback: if onKey's first param is `interface{}` (untyped curried
// lambda — happens when the user inlines `\\k -> ...` without a type
// alias), we pass a `map[string]any` with both casings.
func tuiKeyToSky(onKeyFn any, ev keyEvent) any {
	payload, _ := json.Marshal(stackShallow(map[string]any{
		"kind":  ev.kind,
		"value": ev.value,
		"shift": ev.shift,
		"alt":   ev.alt,
		"ctrl":  ev.ctrl,
	}))

	rv := reflect.ValueOf(onKeyFn)
	if rv.Kind() == reflect.Func && rv.Type().NumIn() > 0 {
		paramT := rv.Type().In(0)
		if paramT.Kind() != reflect.Interface {
			ptr := reflect.New(paramT)
			if err := json.Unmarshal(payload, ptr.Interface()); err == nil {
				return ptr.Elem().Interface()
			}
		}
	}
	return map[string]any{
		"Kind":  ev.kind,
		"Value": ev.value,
		"Shift": ev.shift,
		"Alt":   ev.alt,
		"Ctrl":  ev.ctrl,
		"kind":  ev.kind,
		"value": ev.value,
		"shift": ev.shift,
		"alt":   ev.alt,
		"ctrl":  ev.ctrl,
	}
}
