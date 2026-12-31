//go:build !js

// Sky terminal runtime safety net — guarantees the user's shell is
// returned to a usable state regardless of how the program ends.
//
// Why this exists:
//
// Sky.Tui modifies global terminal state (raw mode, alt-screen, hidden
// cursor, mouse tracking, bracketed paste). Without coordination,
// any of the following bypasses the deferred restore in tuiAppRun:
//
//   - panic in a goroutine spawned by Cmd.perform, Sub.every, the
//     SIGWINCH watcher, or the key reader (Go runtime tears down the
//     whole process without running other goroutines' defers)
//   - external SIGTERM / SIGHUP / SIGQUIT (defers DO run on these,
//     but only if the receiving goroutine is the one calling defer)
//   - external SIGINT (raw mode swallows local Ctrl-C as 0x03, but
//     a SIGINT delivered by another shell still terminates us)
//
// All of these used to leave the user's shell stuck in raw mode +
// alt-screen, requiring `reset` typed blind. Confidence-killer.
//
// The fix is two parts:
//
//   1. tuiTeardown() — idempotent restore-everything function. Tracks
//      what we've enabled so it disables them in the right order
//      (mouse tracking off → raw mode restored → cursor shown →
//      alt-screen exited). Safe to call from any goroutine, signal
//      handler, or recover().
//
//   2. safeGo() — wraps `go func()` with defer-recover that runs
//      tuiTeardown before printing the panic + stack and exiting.
//      Replaces every bare `go func() { ... }()` in the runtime so
//      a panic anywhere always lands the user back on a usable shell.
//
// Plus: a single signal-handler goroutine that catches SIGTERM /
// SIGHUP / SIGQUIT / SIGINT and runs tuiTeardown before re-raising
// (via os.Exit with the conventional 128+signum code).
//
// Sky.Cli (line-oriented, no raw mode) registers a no-op tuiState so
// safeGo + signal handler still give it panic recovery + clean
// shutdown, without any TTY modifications to undo.

package rt

import (
	"fmt"
	"os"
	"os/signal"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"golang.org/x/term"
)

// tuiState tracks every terminal modification the runtime has applied
// so tuiTeardown can undo them in the correct order. Fields are set
// when the corresponding ANSI sequence is emitted; tuiTeardown reads
// them all under tuiStateMu.
type tuiState struct {
	fd             int
	raw            bool        // term.MakeRaw was called
	oldState       *term.State // for term.Restore
	altScreen      bool
	cursorHidden   bool
	mouseEnabled   bool
	bracketedPaste bool
	// modes is the escape text that turned on the input modes the runtime
	// enabled (mouse tracking, bracketed paste), written again on resume
	// after a suspend (tuiSuspendProcess). Teardown does not read it: it
	// turns every mode off whether or not the runtime turned it on.
	modes string
}

// tuiModeEscapes is the text that turns on the input modes of a loop.
// mouse: SGR mouse with press, release, wheel and button drag (1000, 1002,
// 1006). paste: bracketed paste (2004). Both off at teardown, always.
func tuiModeEscapes(mouse, drag, paste bool) string {
	s := ""
	if mouse {
		s += "\x1b[?1000h"
		if drag {
			s += "\x1b[?1002h"
		}
		s += "\x1b[?1006h"
	}
	if paste {
		s += "\x1b[?2004h"
	}
	return s
}

var (
	tuiStateMu  sync.Mutex
	tuiActive   *tuiState
	tuiTearMu   sync.Mutex
	tuiTornDown bool
)

// tuiInstallState publishes the runtime's terminal-modification state
// so the central teardown + signal handler can find it. Called once,
// at the top of tuiAppRun / tuiProgramRun / cliProgramRun, before any
// goroutines spawn.
func tuiInstallState(s *tuiState) {
	tuiStateMu.Lock()
	tuiActive = s
	tuiTornDown = false // re-arm for sequential test runs
	tuiStateMu.Unlock()
}

// tuiUninstallState clears the published state — called from the
// program's deferred teardown after tuiTeardown has run, so a
// subsequent invocation in the same process (mostly tests) starts
// from a clean slate.
func tuiUninstallState() {
	tuiStateMu.Lock()
	tuiActive = nil
	tuiStateMu.Unlock()
	// The screen is the shell's again: say where the runtime's own audit
	// events went while the loop ran (#556).
	if line := auditTerminalReport(); line != "" {
		fmt.Fprintln(os.Stderr, line)
	}
}

// tuiTeardown is idempotent. It restores the terminal to a usable
// state regardless of whether it's called from the main goroutine's
// deferred cleanup, a goroutine's recover() block, or the signal
// handler.
//
// Order matters — and the ordering here is the result of debugging
// "readline messed up after exiting a Sky.Tui app on mosh":
//
//  1. (raw mode, alt-screen)  Disable mouse + bracketed paste —
//     the codes need raw mode so the terminal driver consumes
//     them rather than echoing them to the user.
//  2. (raw mode, alt-screen)  SGR reset (\x1b[m) so any sticky
//     colour / bold / underline doesn't carry across the screen
//     transition.
//  3. (raw mode, alt-screen)  Show cursor — must be before alt-
//     screen exit so the cursor is visible the moment the user's
//     primary screen comes back.
//  4. (raw mode, alt-screen)  Exit alt-screen → user's primary
//     screen content + cursor position are restored.
//  5. (raw mode, PRIMARY screen)  NOW send DECSTR + charset reset
//     + DECCKM/DECPAM resets. These reset state the user's actual
//     shell will inherit. Sending them in step 1-3 instead would
//     affect the alt-screen (which we're about to discard) AND
//     the alt-screen exit on some terminals (notably mosh) does
//     not propagate the resets to the primary screen.
//  6. Restore TTY → cooked mode.
//
// The codes in step 5:
//
//	\x1b[m       — reset SGR (belt-and-braces)
//	\x0f         — Shift-In: select G0 character set (cancels any
//	               prior \x0e Shift-Out that left G1 active — DEC
//	               special graphics for box drawing)
//	\x1b(B       — Designate G0 = ASCII
//	\x1b[?1l     — DECCKM normal (cursor keys send CSI A/B/C/D, not
//	               SS3 OA/OB/OC/OD which break shell history recall)
//	\x1b>        — DECPAM normal (numeric keypad mode — application
//	               keypad mode breaks number-row in some shells)
//	\x1b[!p      — DECSTR soft reset (insert mode, origin mode,
//	               scroll region, ~12 other modes. Does NOT clear
//	               screen, so user's primary screen content stays.)
//	\x1b[r       — Reset scroll region to full screen (belt-and-
//	               braces — DECSTR should cover this)
//	\x1b[0 q     — DECSCUSR 0, the default cursor shape. DECSTR keeps the
//	               shape, so a bar or underline cursor an app set (a
//	               modal editor's insert mode) stayed in the shell (#451)
//
// Writes go to os.Stdout via WriteString (not fmt.Print which routes
// through a Println-aware buffered formatter that may not flush
// reliably during signal teardown). Errors on write are ignored —
// best-effort, never panic from teardown itself.
func tuiTeardown() {
	tuiTearMu.Lock()
	defer tuiTearMu.Unlock()
	if tuiTornDown {
		return
	}
	tuiStateMu.Lock()
	s := tuiActive
	tuiStateMu.Unlock()
	if s == nil {
		tuiTornDown = true
		return
	}
	tuiRestoreTerminal(s)
	tuiTornDown = true
}

// tuiRestoreTerminal gives the terminal back in the order tuiTeardown
// documents. The caller holds tuiTearMu. tuiTeardown runs it once at exit;
// a suspend (tuiSuspendProcess) runs it before the process stops, and
// tuiReenterTerminal undoes it on resume.
func tuiRestoreTerminal(s *tuiState) {
	// Step 1: disable every input-tracking mode while still in raw +
	// alt-screen. We deliberately disable ALL mouse-tracking modes
	// (1000/1002/1003/1004/1005/1006/1015) regardless of which we
	// enabled — some terminals remember earlier modes that other
	// software set. Same for paste mode.
	_, _ = os.Stdout.WriteString(
		"\x1b[?1006l" + // SGR mouse off
			"\x1b[?1015l" + // urxvt mouse off
			"\x1b[?1005l" + // UTF-8 mouse off
			"\x1b[?1003l" + // any-event mouse off
			"\x1b[?1002l" + // button-event mouse off
			"\x1b[?1001l" + // hilite-tracking off
			"\x1b[?1000l" + // normal mouse off
			"\x1b[?1004l" + // focus events off
			"\x1b[?2004l" + // bracketed paste off
			"\x1b[m" + // SGR reset
			"\x1b[?25h") // show cursor
	// Step 2: exit alt-screen. User's primary shell screen returns,
	// with whatever modes that screen had before alt-screen entry.
	_, _ = os.Stdout.WriteString(tuiAltScreenExit)
	// Step 3: reset terminal modes that the alt-screen exit doesn't
	// propagate. mosh in particular keeps a synthetic emulator state
	// that needs each mode reset emitted explicitly on the primary
	// screen. Order matters here too — DECSTR last so prior mode-
	// resets aren't overwritten by anything DECSTR's own state
	// machine does.
	_, _ = os.Stdout.WriteString(
		"\x1b[m" + // SGR reset (primary screen)
			"\x0f" + // SI — back to G0 charset
			"\x1b(B" + // G0 = ASCII
			"\x1b)B" + // G1 = ASCII (in case it was switched)
			"\x1b[?1l" + // DECCKM normal: arrow keys send CSI A/B/C/D
			"\x1b[?7h" + // DECAWM autowrap on (default)
			"\x1b>" + // DECPAM normal: keypad sends digits
			"\x1b[!p" + // DECSTR soft reset
			"\x1b[r" + // reset scroll region (full screen)
			"\x1b[0 q" + // DECSCUSR 0: the terminal's default cursor shape (DECSTR keeps it)
			"\x1b[?25h") // show cursor again (DECSTR may toggle)
	// Step 4: force-flush stdout. macOS terminal drivers buffer
	// stdout in line-discipline mode (and even in raw mode some
	// terminals batch). Without an explicit flush, a fast process
	// exit can race the shell's prompt redraw and the resets land
	// AFTER the new prompt is rendered — defeating the whole reset.
	_ = os.Stdout.Sync()
	// Step 5: restore TTY to cooked mode.
	if s.raw && s.oldState != nil {
		_ = term.Restore(s.fd, s.oldState)
	}
	// Step 6: one more SGR reset + newline AFTER cooked-mode
	// restore. This pushes any buffered prediction state in mosh
	// past the stale-mode boundary so the next prompt renders
	// cleanly. The newline ensures the shell's prompt starts on a
	// fresh row even if the alt-screen exit landed mid-line.
	_, _ = os.Stdout.WriteString("\x1b[m\r\n")
	_ = os.Stdout.Sync()
}

// tuiReenterTerminal takes the terminal again after a suspend: raw mode,
// the alternate screen, the hidden cursor and the input modes the loop had
// turned on. The caller holds tuiTearMu and repaints the whole frame after.
// The state the shell gave back becomes the state restored at exit.
func tuiReenterTerminal(s *tuiState) {
	if s.raw {
		if st, err := term.MakeRaw(s.fd); err == nil {
			s.oldState = st
		}
	}
	out := ""
	if s.altScreen {
		out += tuiAltScreenEnter
	}
	if s.cursorHidden {
		out += tuiHideCursor
	}
	out += tuiClearScreen + tuiCursorHome + s.modes
	_, _ = os.Stdout.WriteString(out)
	_ = os.Stdout.Sync()
}

// tuiSuspendProcess suspends the program to the shell (App.suspend, or a
// SIGTSTP from outside): it gives the terminal back as at exit (cooked mode,
// the main screen, the cursor shown in its default shape, every mouse and
// paste mode off), stops (tuiStopSelf), and once continued (SIGCONT, `fg`)
// takes the terminal again. retaken: the terminal was given back and taken
// again, so the loop repaints the whole frame. stopped: the process really
// stopped and was continued (Sub.onResume fires).
//
// Nothing happens (both false) when no terminal loop is running, the
// program is already ending, or the OS has no job control (Windows). In an
// orphaned process group (no job control shell started it) the terminal is
// given back and taken again with no stop (retaken, not stopped). Continued
// in the background (`bg`), re-entering raw mode stops the process with
// SIGTTOU until `fg`, the default action.
func tuiSuspendProcess() (retaken, stopped bool) {
	StackGuard()
	if !tuiCanSuspend {
		return false, false
	}
	tuiTearMu.Lock()
	defer tuiTearMu.Unlock()
	tuiStateMu.Lock()
	s := tuiActive
	tuiStateMu.Unlock()
	if s == nil || tuiTornDown {
		return false, false
	}
	tuiRestoreTerminal(s)
	stopped = tuiStopSelf()
	tuiReenterTerminal(s)
	return true, stopped
}

// tuiRetakeTerminal takes the terminal again after a SIGCONT the runtime did
// not cause (a `kill -STOP` from outside, then `fg`): the shell may have put
// the terminal back in cooked mode while the program was stopped.
func tuiRetakeTerminal() bool {
	tuiTearMu.Lock()
	defer tuiTearMu.Unlock()
	tuiStateMu.Lock()
	s := tuiActive
	tuiStateMu.Unlock()
	if s == nil || tuiTornDown {
		return false
	}
	tuiReenterTerminal(s)
	return true
}

// tuiSuspendMsg asks the loop to suspend (App.suspend, or SIGTSTP from
// outside). tuiContMsg is a SIGCONT. Both are runtime Msgs, never seen by
// `update`.
type tuiSuspendMsg struct{}
type tuiContMsg struct{}

// tuiJobControl is a loop's view of suspend and resume: after its own stop
// the SIGCONT that ended it also arrives as a tuiContMsg, which must not
// repaint or fire Sub.onResume a second time.
type tuiJobControl struct {
	ownStop time.Time
}

// suspend runs a tuiSuspendMsg: it returns whether to repaint, and whether
// Sub.onResume fires.
func (j *tuiJobControl) suspend() (repaint, resumed bool) {
	retaken, stopped := tuiSuspendProcess()
	if stopped {
		j.ownStop = time.Now()
	}
	return retaken, stopped
}

// cont runs a tuiContMsg: the SIGCONT of the runtime's own stop (within a
// moment of it) is already handled; any other retakes the terminal.
func (j *tuiJobControl) cont() (repaint, resumed bool) {
	if !j.ownStop.IsZero() && time.Since(j.ownStop) < 2*time.Second {
		j.ownStop = time.Time{}
		return false, false
	}
	if !tuiRetakeTerminal() {
		return false, false
	}
	return true, true
}

// safeGo spawns fn in a goroutine guarded by defer-recover. On panic:
//  1. Run tuiTeardown so the terminal is usable.
//  2. Print the panic + stack to stderr (now safe — terminal restored).
//  3. Exit with code 2 (Go's conventional unhandled-panic code).
//
// `name` identifies the goroutine in the panic message (e.g.
// "Cmd.perform task", "key reader", "SIGWINCH watcher") so a user
// reporting a bug can tell us where it died.
//
// Use this instead of `go func() { ... }()` for every long-lived
// goroutine in the terminal runtime. Cmd.perform tasks, key readers,
// signal watchers, sub-tickers — all funnel through here.
func safeGo(name string, fn func()) {
	go func() {
		defer func() {
			if r := recover(); r != nil {
				tuiTeardown()
				// Terminal is restored, so it is safe to write. The
				// stack still obeys the production policy: a TUI-shaped
				// job on a server ships its stderr to the same
				// aggregator as any other app.
				LogRecoveredPanic("sky.tui", name, r)
				// ExitProcess, not os.Exit: a goroutine ending the process
				// skips main's `defer rt.StopEmbeddedPostgres()`.
				ExitProcess(2)
			}
		}()
		fn()
	}()
}

// installCleanShutdown registers a signal handler that catches SIGTERM,
// SIGHUP, SIGQUIT, and SIGINT, runs tuiTeardown, and exits with the
// conventional 128+signum code. Returns a `done` channel the caller
// closes on normal exit so the goroutine doesn't leak.
//
// Why we trap SIGINT here: in raw mode the Ctrl-C keystroke arrives
// as 0x03 byte and is handled by the runtime's own key dispatch. But
// a SIGINT delivered from OUTSIDE the program (e.g. another shell
// running `kill -INT $pid`) still gets through and would otherwise
// terminate without running our defers.
//
// Why we trap SIGHUP: terminals send SIGHUP to all child processes
// when the window closes. Without trapping it, the process dies with
// raw mode still set on the (now-orphaned) tty — leaks into the
// next session that opens that tty.
func installCleanShutdown() chan struct{} {
	StackGuard()
	done := make(chan struct{})
	// ExitProcess below ends the children, so this handler owns the
	// termination sequence while it is installed (child_signal.go).
	releaseSignals := acquireSignalOwner()
	sigCh := make(chan os.Signal, 1)
	signal.Notify(sigCh, syscall.SIGTERM, syscall.SIGHUP, syscall.SIGQUIT, syscall.SIGINT)
	go func() {
		// Even the signal handler can panic (rare — but reflect calls
		// happen here in some paths). Recover so a panic during
		// teardown doesn't compound into "raw mode + Go stacktrace".
		defer func() {
			if r := recover(); r != nil {
				tuiTeardown()
				fmt.Fprintf(os.Stderr, "\nSky signal handler panic: %v\n", stackShallow(r))
				ExitProcess(2)
			}
		}()
		exitFor := func(sig os.Signal) {
			tuiTeardown()
			num := 1
			if s, ok := sig.(syscall.Signal); ok {
				num = int(s)
			}
			// 128 + signal-number is the POSIX convention. Lets the
			// parent shell see "killed by SIGTERM" via $?.
			ExitProcess(128 + num)
		}
		select {
		case sig := <-sigCh:
			// Sub.onQuitSignal (#460): SIGHUP / SIGTERM / SIGINT go to the
			// app's update first, and the exit waits tuiQuitGrace (a
			// second signal, or SIGQUIT, ends it at once).
			if name := tuiQuitSignalName(sig); name != "" && tuiDeliverQuitSignal(name) {
				timer := time.NewTimer(tuiQuitGrace)
				defer timer.Stop()
				select {
				case <-timer.C:
					exitFor(sig)
				case <-sigCh:
					exitFor(sig)
				case <-done:
					signal.Stop(sigCh)
					releaseSignals()
				}
				return
			}
			exitFor(sig)
		case <-done:
			signal.Stop(sigCh)
			releaseSignals()
		}
	}()
	return done
}

// tuiQuitGrace is how long the runtime waits, after it has sent SIGHUP or
// SIGTERM to an app's Sub.onQuitSignal, before it restores the terminal and
// exits as it would have (#460). Long enough to write a file; bounded, so an
// app that never quits still ends.
var tuiQuitGrace = 5 * time.Second

// tuiQuitHook is set by a running terminal loop: it sends the signal to the
// app's Sub.onQuitSignal and reports whether the app has one.
var tuiQuitHook atomic.Pointer[func(name string) bool]

// tuiSetQuitHook installs (or, with nil, removes) the running loop's hook.
func tuiSetQuitHook(h func(name string) bool) {
	if h == nil {
		tuiQuitHook.Store(nil)
		return
	}
	tuiQuitHook.Store(&h)
}

// tuiDeliverQuitSignal hands a quit signal to the app, if it subscribed.
func tuiDeliverQuitSignal(name string) bool {
	StackGuard()
	h := tuiQuitHook.Load()
	return h != nil && (*h)(name)
}

// tuiQuitSignalName is the Sub.onQuitSignal name of a signal, or "" for one
// that always ends the program at once.
func tuiQuitSignalName(sig os.Signal) string {
	switch sig {
	case syscall.SIGHUP:
		return "hangup"
	case syscall.SIGTERM:
		return "terminate"
	case syscall.SIGINT:
		// An interrupt from outside the terminal (kill -INT): in raw mode
		// Ctrl-C is a key, not this signal.
		return "interrupt"
	}
	return ""
}

// tuiQuitSignalMsg carries a quit signal into a terminal loop.
type tuiQuitSignalMsg struct{ name string }

// tuiQuitHookFor is the hook a loop installs: when the app subscribes, the
// signal is queued on msgCh (from a goroutine, so the signal handler never
// blocks on a full queue) and true is reported.
func tuiQuitHookFor(subs *subManager, msgCh chan<- any, quitCh <-chan struct{}) func(string) bool {
	return func(name string) bool {
		StackGuard()
		if subs.quitSignalToMsg() == nil {
			return false
		}
		safeGo("Sub.onQuitSignal delivery", func() {
			StackGuard()
			select {
			case msgCh <- tuiQuitSignalMsg{name: name}:
			case <-quitCh:
			}
		})
		return true
	}
}
