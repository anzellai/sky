//go:build darwin || linux

package rt

import (
	"os"
	"os/exec"
	"path/filepath"
	"syscall"
	"testing"
	"time"
)

// #460: Sub.onQuitSignal. A terminal app that subscribes gets SIGHUP and
// SIGTERM as a Msg ("hangup" / "terminate") so `update` can save its work;
// after a bounded grace the runtime still restores the terminal and exits
// 128 + signal. Without the Sub the old behaviour stays: an immediate exit.
//
// The app runs in a helper process (this test binary, re-run) on a real
// pseudo-terminal, so raw mode, the signal handler and the exit code are the
// real ones.

const tuiQuitHelperEnv = "SKY_TEST_TUI_QUIT_HELPER"

func TestTuiQuitSignalHelper(t *testing.T) {
	role := os.Getenv(tuiQuitHelperEnv)
	if role == "" {
		return // only meaningful when re-run as the helper
	}
	dir := os.Getenv(tuiQuitHelperEnv + "_DIR")
	master, slave, err := procOpenPTY(80, 24)
	if err != nil {
		os.WriteFile(filepath.Join(dir, "error"), []byte(err.Error()), 0o600)
		os.Exit(3)
	}
	_ = master
	os.Stdin, os.Stdout = slave, slave
	tuiQuitGrace = 400 * time.Millisecond
	mark := func(name, body string) { _ = os.WriteFile(filepath.Join(dir, name), []byte(body), 0o600) }
	cfg := map[string]any{
		"Init": func(any) any { return SkyTuple2{V0: "start", V1: nil} },
		"Update": func(msg any) any {
			return func(model any) any {
				mark("got", AsString(msg))
				return SkyTuple2{V0: "saved", V1: nil}
			}
		},
		"View": func(m any) any { mark("ready", "1"); return AsString(m) },
		"Subscriptions": func(any) any {
			if role == "sub" {
				return Sub_onQuitSignal(func(name any) any { return "quit:" + AsString(name) })
			}
			return Sub_none()
		},
		"OnKey": func(any) any { return nil },
	}
	tuiProgramRun(cfg)
	os.Exit(0)
}

func runTuiQuitHelper(t *testing.T, role string, sig syscall.Signal) (exitCode int, got string, elapsed time.Duration) {
	t.Helper()
	dir := t.TempDir()
	cmd := exec.Command(os.Args[0], "-test.run=^TestTuiQuitSignalHelper$", "-test.timeout=60s")
	cmd.Env = append(os.Environ(), tuiQuitHelperEnv+"="+role, tuiQuitHelperEnv+"_DIR="+dir)
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if cmd.ProcessState == nil {
			_ = cmd.Process.Kill()
			_ = cmd.Wait()
		}
	})
	deadline := time.Now().Add(20 * time.Second)
	for {
		if _, err := os.Stat(filepath.Join(dir, "ready")); err == nil {
			break
		}
		if b, err := os.ReadFile(filepath.Join(dir, "error")); err == nil {
			t.Fatalf("helper could not open a pty: %s", b)
		}
		if time.Now().After(deadline) {
			t.Fatal("helper never rendered")
		}
		time.Sleep(20 * time.Millisecond)
	}
	time.Sleep(100 * time.Millisecond) // the subscription is set up after the first render
	start := time.Now()
	if err := cmd.Process.Signal(sig); err != nil {
		t.Fatal(err)
	}
	done := make(chan struct{})
	go func() { _ = cmd.Wait(); close(done) }()
	select {
	case <-done:
	case <-time.After(15 * time.Second):
		t.Fatal("helper did not exit after the signal")
	}
	elapsed = time.Since(start)
	b, _ := os.ReadFile(filepath.Join(dir, "got"))
	return cmd.ProcessState.ExitCode(), string(b), elapsed
}

func TestTuiQuitSignalReachesUpdateThenTheGraceEnds(t *testing.T) {
	for _, c := range []struct {
		sig  syscall.Signal
		name string
		code int
	}{{syscall.SIGHUP, "hangup", 129}, {syscall.SIGTERM, "terminate", 143}, {syscall.SIGINT, "interrupt", 130}} {
		code, got, elapsed := runTuiQuitHelper(t, "sub", c.sig)
		if got != "quit:"+c.name {
			t.Fatalf("%v: update got %q, want quit:%s", c.sig, got, c.name)
		}
		if code != c.code {
			t.Fatalf("%v: exit %d, want %d after the grace", c.sig, code, c.code)
		}
		if elapsed < 300*time.Millisecond {
			t.Fatalf("%v: exited after %v, before the grace", c.sig, elapsed)
		}
	}
}

func TestTuiQuitSignalWithoutTheSubExitsAtOnce(t *testing.T) {
	for _, c := range []struct {
		sig  syscall.Signal
		code int
	}{{syscall.SIGHUP, 129}, {syscall.SIGTERM, 143}, {syscall.SIGINT, 130}} {
		code, got, _ := runTuiQuitHelper(t, "nosub", c.sig)
		if got != "" {
			t.Fatalf("%v: update must not run without the Sub, got %q", c.sig, got)
		}
		if code != c.code {
			t.Fatalf("%v: exit %d, want %d", c.sig, code, c.code)
		}
	}
}
