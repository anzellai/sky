//go:build darwin || linux

package rt

import (
	"bytes"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"
)

// App.suspend / Sub.onResume, App.withPaste / App.withMouse, and the mode
// reset on every exit path. The app runs in a helper process (this test
// binary, re-run) on a real pseudo-terminal the test holds the master of,
// in a process group of its own, so raw mode, the stop, the echo of a
// cooked terminal and the exit are the real ones.

const tuiJobHelperEnv = "SKY_TEST_TUI_JOB_HELPER"

func TestTuiJobControlHelper(t *testing.T) {
	role := os.Getenv(tuiJobHelperEnv)
	if role == "" {
		return // only meaningful when re-run as the helper
	}
	dir := os.Getenv(tuiJobHelperEnv + "_DIR")
	has := func(flag string) bool { return strings.Contains(role, flag) }
	tuiQuitGrace = 300 * time.Millisecond
	logMu := sync.Mutex{}
	logMsg := func(s string) {
		logMu.Lock()
		defer logMu.Unlock()
		f, err := os.OpenFile(filepath.Join(dir, "log"), os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o600)
		if err == nil {
			f.WriteString(s + "\n")
			f.Close()
		}
	}
	frames := 0
	cfg := map[string]any{
		"Init": func(any) any { return SkyTuple2{V0: "start", V1: nil} },
		"Update": func(msg any) any {
			return func(model any) any {
				m := AsString(msg)
				logMsg(m)
				switch m {
				case "key:ctrl:z":
					return SkyTuple2{V0: model, V1: Tui_suspend()}
				case "key:char:p":
					panic("helper panic in update")
				case "key:char:x":
					System_exit(0)
				}
				return SkyTuple2{V0: model, V1: nil}
			}
		},
		"View": func(m any) any {
			frames++
			_ = os.WriteFile(filepath.Join(dir, "ready"), []byte("1"), 0o600)
			v := "frame"
			if has("selfmodes") {
				// The app turns the modes on itself, with no builder.
				v += "\x1b[?1000h\x1b[?1002h\x1b[?1006h\x1b[?2004h"
			}
			return v
		},
		"Subscriptions": func(any) any {
			subs := []any{Sub_onResume("resumed")}
			if has("quitsub") {
				subs = append(subs, Sub_onQuitSignal(func(n any) any { return "quit:" + AsString(n) }))
			}
			return Sub_batch(subs)
		},
		"OnKey": func(k any) any {
			return "key:" + AsString(Field(k, "kind")) + ":" + AsString(Field(k, "value"))
		},
	}
	if has("modes") {
		cfg = Tui_withOnPaste(func(s any) any { return "paste:" + AsString(s) }, cfg).(map[string]any)
		cfg = Tui_withOnMouse(func(r any) any {
			return "mouse:" + AsString(Field(r, "action")) + ":" + itoa(AsInt(Field(r, "button"))) + ":" +
				itoa(AsInt(Field(r, "col"))) + ":" + itoa(AsInt(Field(r, "row"))) + ":" +
				map[bool]string{true: "ctrl", false: "-"}[Field(r, "ctrl") == true]
		}, cfg).(map[string]any)
	}
	tuiProgramRun(cfg)
	os.Exit(0)
}

// tuiJobHelper is one running helper app on a pty.
type tuiJobHelper struct {
	t      *testing.T
	pid    int
	dir    string
	master *os.File
	mu     sync.Mutex
	out    bytes.Buffer
	reaped bool
}

func startTuiJobHelper(t *testing.T, role string) *tuiJobHelper {
	t.Helper()
	master, slave, err := procOpenPTY(80, 24)
	if err != nil {
		t.Fatalf("cannot open a pty: %v", err)
	}
	h := &tuiJobHelper{t: t, dir: t.TempDir(), master: master}
	cmd := exec.Command(os.Args[0], "-test.run=^TestTuiJobControlHelper$", "-test.timeout=60s")
	// GOTRACEBACK=single: the cases assert Go's exit status 2 for a panic
	// that ends the program. A CI job that runs the tests with
	// GOTRACEBACK=crash (for crash evidence) would otherwise hand the
	// helper SIGABRT (exit 134). The last value of a name in Env wins.
	cmd.Env = append(os.Environ(), tuiJobHelperEnv+"="+role, tuiJobHelperEnv+"_DIR="+h.dir, "GOTRACEBACK=single")
	cmd.Stdin, cmd.Stdout = slave, slave
	cmd.Stderr, _ = os.Create(filepath.Join(h.dir, "stderr"))
	// A group of its own in this session: not orphaned, so it can stop.
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	slave.Close()
	h.pid = cmd.Process.Pid
	go func() {
		buf := make([]byte, 4096)
		for {
			n, err := master.Read(buf)
			if n > 0 {
				h.mu.Lock()
				h.out.Write(buf[:n])
				h.mu.Unlock()
			}
			if err != nil {
				return
			}
		}
	}()
	t.Cleanup(func() {
		if !h.reaped {
			_ = syscall.Kill(h.pid, syscall.SIGKILL)
			_ = syscall.Kill(h.pid, syscall.SIGCONT)
			var ws syscall.WaitStatus
			_, _ = syscall.Wait4(h.pid, &ws, 0, nil)
		}
		master.Close()
	})
	h.waitFile("ready")
	time.Sleep(150 * time.Millisecond) // subscriptions are set after the first frame
	return h
}

func (h *tuiJobHelper) output() string {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.out.String()
}

func (h *tuiJobHelper) log() string {
	b, _ := os.ReadFile(filepath.Join(h.dir, "log"))
	return string(b)
}

func (h *tuiJobHelper) waitFile(name string) {
	h.t.Helper()
	deadline := time.Now().Add(20 * time.Second)
	for {
		if _, err := os.Stat(filepath.Join(h.dir, name)); err == nil {
			return
		}
		if time.Now().After(deadline) {
			b, _ := os.ReadFile(filepath.Join(h.dir, "stderr"))
			h.t.Fatalf("helper never wrote %s; stderr: %s", name, b)
		}
		time.Sleep(20 * time.Millisecond)
	}
}

// waitFor waits until cond holds of the output written since mark.
func (h *tuiJobHelper) waitFor(what string, mark int, cond func(string) bool) {
	h.t.Helper()
	deadline := time.Now().Add(10 * time.Second)
	for {
		if out := h.output(); cond(out[mark:]) {
			return
		}
		if time.Now().After(deadline) {
			h.t.Fatalf("timed out waiting for %s; output since mark: %q; log: %q", what, h.output()[mark:], h.log())
		}
		time.Sleep(20 * time.Millisecond)
	}
}

func (h *tuiJobHelper) waitLog(line string) {
	h.t.Helper()
	deadline := time.Now().Add(10 * time.Second)
	for !strings.Contains(h.log(), line+"\n") {
		if time.Now().After(deadline) {
			h.t.Fatalf("update never got %q; log: %q", line, h.log())
		}
		time.Sleep(20 * time.Millisecond)
	}
}

func (h *tuiJobHelper) write(s string) {
	h.t.Helper()
	if _, err := h.master.WriteString(s); err != nil {
		h.t.Fatal(err)
	}
}

// waitStopped waits for the helper to stop and returns the stop signal.
func (h *tuiJobHelper) waitStopped() syscall.Signal {
	h.t.Helper()
	type res struct {
		ws  syscall.WaitStatus
		err error
	}
	ch := make(chan res, 1)
	go func() {
		var ws syscall.WaitStatus
		_, err := syscall.Wait4(h.pid, &ws, syscall.WUNTRACED, nil)
		ch <- res{ws, err}
	}()
	select {
	case r := <-ch:
		if r.err != nil {
			h.t.Fatal(r.err)
		}
		// WaitStatus.Stopped() is false for SIGSTOP on BSD; read the raw bits.
		if uint32(r.ws)&0xff != 0x7f {
			h.reaped = true
			h.t.Fatalf("helper did not stop: status %#x; log: %q", uint32(r.ws), h.log())
		}
		return syscall.Signal((uint32(r.ws) >> 8) & 0xff)
	case <-time.After(10 * time.Second):
		h.t.Fatalf("helper did not stop; output: %q", h.output())
	}
	return 0
}

// waitExit waits for the helper to end and returns its exit code (128 +
// signal for a signal death).
func (h *tuiJobHelper) waitExit() int {
	h.t.Helper()
	ch := make(chan syscall.WaitStatus, 1)
	go func() {
		var ws syscall.WaitStatus
		_, _ = syscall.Wait4(h.pid, &ws, 0, nil)
		ch <- ws
	}()
	select {
	case ws := <-ch:
		h.reaped = true
		if ws.Signaled() {
			return 128 + int(ws.Signal())
		}
		return ws.ExitStatus()
	case <-time.After(15 * time.Second):
		h.t.Fatalf("helper did not exit; output: %q", h.output())
	}
	return -1
}

// tuiModesOff checks that every input mode turned on in out is turned off
// after its last turn-on, and that the terminal is given back (main screen,
// cursor shown in the default shape).
func tuiModesOff(t *testing.T, what, out string) {
	t.Helper()
	for _, mode := range []string{"1000", "1002", "1006", "2004"} {
		on, off := "\x1b[?"+mode+"h", "\x1b[?"+mode+"l"
		last := strings.LastIndex(out, on)
		if strings.LastIndex(out, off) < last || !strings.Contains(out, off) {
			t.Fatalf("%s: mode %s is not turned off after it was turned on; output: %q", what, mode, out)
		}
	}
	for _, want := range []string{tuiAltScreenExit, "\x1b[?25h", "\x1b[0 q"} {
		if !strings.Contains(out, want) {
			t.Fatalf("%s: the terminal is not given back (%q missing); output: %q", what, want, out)
		}
	}
}

func TestTuiSuspendGivesTheTerminalBackAndResumes(t *testing.T) {
	h := startTuiJobHelper(t, "modes")
	h.waitFor("the modes turned on", 0, func(o string) bool {
		return strings.Contains(o, "\x1b[?2004h") && strings.Contains(o, "\x1b[?1006h") && strings.Contains(o, "frame")
	})
	mark := len(h.output())
	h.write("\x1a") // Ctrl-Z: the app's onKey asks for App.suspend
	if sig := h.waitStopped(); sig != syscall.SIGSTOP {
		t.Fatalf("stopped by %v, want SIGSTOP (after SIGTSTP to the group)", sig)
	}
	h.waitLog("key:ctrl:z")
	time.Sleep(100 * time.Millisecond)
	tuiModesOff(t, "suspend", h.output()[mark:])
	// Cooked mode: the terminal echoes what is typed.
	mark = len(h.output())
	h.write("Z")
	h.waitFor("the cooked terminal to echo", mark, func(o string) bool { return strings.Contains(o, "Z") })

	mark = len(h.output())
	if err := syscall.Kill(h.pid, syscall.SIGCONT); err != nil {
		t.Fatal(err)
	}
	h.waitFor("the terminal taken again and repainted", mark, func(o string) bool {
		return strings.Contains(o, tuiAltScreenEnter) && strings.Contains(o, "\x1b[?2004h") &&
			strings.Contains(o, "\x1b[?1006h") && strings.Contains(o, "frame")
	})
	h.waitLog("resumed")
	// The key typed while stopped arrives once the program runs again.
	h.waitLog("key:char:Z")
	if n := strings.Count(h.log(), "resumed\n"); n != 1 {
		t.Fatalf("Sub.onResume fired %d times for one stop; log: %q", n, h.log())
	}
	// Raw mode again: a key is not echoed, it reaches the app.
	mark = len(h.output())
	h.write("Y")
	h.waitLog("key:char:Y")
	time.Sleep(100 * time.Millisecond)
	if strings.Contains(h.output()[mark:], "Y") {
		t.Fatalf("the terminal echoed a key after resume (not raw); output: %q", h.output()[mark:])
	}
	mark = len(h.output())
	h.write("\x03")
	if code := h.waitExit(); code != 0 {
		t.Fatalf("Ctrl-C after resume: exit %d, want 0", code)
	}
	tuiModesOff(t, "quit after resume", h.output()[mark:])
}

func TestTuiSigtstpFromOutsideSuspends(t *testing.T) {
	h := startTuiJobHelper(t, "modes")
	mark := len(h.output())
	if err := syscall.Kill(h.pid, syscall.SIGTSTP); err != nil {
		t.Fatal(err)
	}
	h.waitStopped()
	time.Sleep(100 * time.Millisecond)
	tuiModesOff(t, "kill -TSTP", h.output()[mark:])
	mark = len(h.output())
	if err := syscall.Kill(h.pid, syscall.SIGCONT); err != nil {
		t.Fatal(err)
	}
	h.waitFor("the terminal taken again", mark, func(o string) bool {
		return strings.Contains(o, tuiAltScreenEnter) && strings.Contains(o, "frame")
	})
	h.waitLog("resumed")
	// A SIGSTOP from outside (no restore is possible), then SIGCONT: the
	// runtime takes the terminal again and repaints.
	if err := syscall.Kill(h.pid, syscall.SIGSTOP); err != nil {
		t.Fatal(err)
	}
	h.waitStopped()
	mark = len(h.output())
	if err := syscall.Kill(h.pid, syscall.SIGCONT); err != nil {
		t.Fatal(err)
	}
	h.waitFor("a repaint after an outside SIGSTOP", mark, func(o string) bool {
		return strings.Contains(o, tuiAltScreenEnter) && strings.Contains(o, "frame")
	})
	deadline := time.Now().Add(5 * time.Second)
	for strings.Count(h.log(), "resumed\n") < 2 {
		if time.Now().After(deadline) {
			t.Fatalf("Sub.onResume did not fire after the outside stop; log: %q", h.log())
		}
		time.Sleep(20 * time.Millisecond)
	}
	h.write("\x03")
	h.waitExit()
}

func TestTuiPasteAndMouseReachTheirHandlers(t *testing.T) {
	h := startTuiJobHelper(t, "modes")
	h.write("\x1b[200~hello\r\nworld\x1b[31m\x1b[201~")
	h.waitLog("paste:hello\nworld·[31m")
	for _, c := range []struct{ in, want string }{
		{"\x1b[<0;5;3M", "mouse:press:1:4:2:-"},
		{"\x1b[<32;6;3M", "mouse:drag:1:5:2:-"},
		{"\x1b[<0;6;3m", "mouse:release:1:5:2:-"},
		{"\x1b[<18;1;1M", "mouse:press:3:0:0:ctrl"},
		{"\x1b[<65;2;9M", "mouse:scrollDown:0:1:8:-"},
	} {
		h.write(c.in)
		h.waitLog(c.want)
	}
	if strings.Contains(h.log(), "key:paste") || strings.Contains(h.log(), "key:mouse") {
		t.Fatalf("with a handler, paste and mouse must not reach onKey; log: %q", h.log())
	}
	h.write("\x03")
	h.waitExit()
}

// Every exit path turns every input mode off: modes the runtime turned on
// (App.withPaste / App.withMouse) and modes the app turned on itself.
func TestTuiInputModesOffOnEveryExit(t *testing.T) {
	for _, flags := range []string{"modes", "selfmodes"} {
		for _, c := range []struct {
			name string
			role string
			do   func(h *tuiJobHelper)
			code int
		}{
			{"Ctrl-C", "", func(h *tuiJobHelper) { h.write("\x03") }, 0},
			{"System.exit", "", func(h *tuiJobHelper) { h.write("x") }, 0},
			{"panic in update", "", func(h *tuiJobHelper) { h.write("p") }, 2},
			{"SIGTERM", "", func(h *tuiJobHelper) { syscall.Kill(h.pid, syscall.SIGTERM) }, 143},
			{"SIGHUP", "", func(h *tuiJobHelper) { syscall.Kill(h.pid, syscall.SIGHUP) }, 129},
			{"SIGHUP after Sub.onQuitSignal", "quitsub", func(h *tuiJobHelper) { syscall.Kill(h.pid, syscall.SIGHUP) }, 129},
		} {
			what := flags + " / " + c.name
			h := startTuiJobHelper(t, flags+","+c.role)
			h.waitFor("the modes turned on", 0, func(o string) bool { return strings.Contains(o, "\x1b[?2004h") })
			c.do(h)
			code := h.waitExit()
			if code != c.code {
				t.Fatalf("%s: exit %d, want %d", what, code, c.code)
			}
			time.Sleep(50 * time.Millisecond)
			tuiModesOff(t, what, h.output())
		}
	}
}
