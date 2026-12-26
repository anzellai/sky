//go:build unix && !js

package rt

import (
	"fmt"
	"os"
	"os/exec"
	"strconv"
	"syscall"
	"testing"
	"time"
)

// ── #476: one App.suspend gives exactly one stop ──
//
// tuiStopSelf sends SIGTSTP to its process group and stops itself. Its own
// SIGTSTP must never reach the job-control watcher: once the catch is back
// after `fg`, the watcher would read it as a SIGTSTP from outside and
// suspend the app a second time.
//
// The test runs the stop in a child (its own process group, so the stop
// leaves the test alone; the parent is in another group of the same
// session, so the group is not orphaned) many times. The parent continues
// the child after each stop, the child checks that its watcher saw no
// SIGTSTP, and the parent checks that each cycle stopped the child once.

const tuiStopStressEnv = "SKY_TEST_TUI_STOP_STRESS_CYCLES"

func TestTuiStopSelfStressChild(t *testing.T) {
	n, _ := strconv.Atoi(os.Getenv(tuiStopStressEnv))
	if n <= 0 {
		t.Skip("helper: run by TestTuiStopSelfGivesOneStopPerSuspend")
	}
	msgCh := make(chan any, 16)
	quitCh := make(chan struct{})
	tuiWatchJobControl(msgCh, quitCh)
	for i := 0; i < n; i++ {
		if !tuiStopSelf() {
			fmt.Println("ORPHANED")
			os.Exit(4)
		}
		// A late own SIGTSTP reaches the watcher within a few ms.
		deadline := time.After(40 * time.Millisecond)
	drain:
		for {
			select {
			case m := <-msgCh:
				if _, ok := m.(tuiSuspendMsg); ok {
					fmt.Printf("STRAY SIGTSTP after cycle %d\n", i+1)
					os.Exit(3)
				}
			case <-deadline:
				break drain
			}
		}
	}
	close(quitCh)
	fmt.Println("OK")
	os.Exit(0)
}

func TestTuiStopSelfGivesOneStopPerSuspend(t *testing.T) {
	if os.Getenv(tuiStopStressEnv) != "" {
		t.Skip("in the child")
	}
	const cycles = 150
	out, err := os.CreateTemp(t.TempDir(), "child-out")
	if err != nil {
		t.Fatal(err)
	}
	defer out.Close()
	cmd := exec.Command(os.Args[0], "-test.run=^TestTuiStopSelfStressChild$", "-test.count=1")
	cmd.Env = append(os.Environ(), tuiStopStressEnv+"="+strconv.Itoa(cycles))
	cmd.Stdout, cmd.Stderr = out, out
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	pid := cmd.Process.Pid
	done := make(chan struct{})
	defer close(done)
	go func() {
		select {
		case <-done:
		case <-time.After(2 * time.Minute):
			_ = syscall.Kill(-pid, syscall.SIGKILL)
		}
	}()
	stops := 0
	for {
		var ws syscall.WaitStatus
		if _, err := syscall.Wait4(pid, &ws, syscall.WUNTRACED, nil); err != nil {
			t.Fatalf("wait4: %v", err)
		}
		// A stop by SIGSTOP: ws.Stopped() is false for SIGSTOP on Darwin
		// (it keeps that for ptrace), so read the status word itself.
		if uint32(ws)&0xff == 0x7f {
			stops++
			// The child stops with SIGSTOP (Go cannot stop on a caught
			// SIGTSTP); continue the whole group, as `fg` does.
			_ = syscall.Kill(-pid, syscall.SIGCONT)
			continue
		}
		body, _ := os.ReadFile(out.Name())
		if !ws.Exited() || ws.ExitStatus() != 0 {
			t.Fatalf("child ended %v after %d stops:\n%s", ws, stops, body)
		}
		if stops != cycles {
			t.Fatalf("%d suspends stopped the child %d times:\n%s", cycles, stops, body)
		}
		return
	}
}
