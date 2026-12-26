//go:build unix && !js

package rt

// tui_jobctl_unix.go — job control for a terminal loop (App.suspend,
// Sub.onResume). A terminal app in raw mode gets Ctrl-Z as a key, so the
// terminal driver sends no SIGTSTP: the app asks with App.suspend. A SIGTSTP
// from outside (`kill -TSTP`) is caught here and suspends the same way, and a
// SIGCONT after a stop the runtime did not make (`kill -STOP`, then `fg`)
// takes the terminal again and repaints.

import (
	"os"
	"os/signal"
	"sync"
	"syscall"
	"time"

	"golang.org/x/sys/unix"
)

const tuiCanSuspend = true

var (
	tuiJobMu sync.Mutex
	// tuiTstpCh is the running loop's SIGTSTP / SIGCONT channel, or nil.
	tuiTstpCh chan os.Signal
)

// tuiWatchJobControl relays SIGTSTP (as tuiSuspendMsg) and SIGCONT (as
// tuiContMsg) to the loop until quitCh closes.
func tuiWatchJobControl(msgCh chan<- any, quitCh <-chan struct{}) {
	StackGuard()
	ch := make(chan os.Signal, 2)
	tuiJobMu.Lock()
	tuiTstpCh = ch
	signal.Notify(ch, syscall.SIGTSTP, syscall.SIGCONT)
	tuiJobMu.Unlock()
	safeGo("SIGTSTP watcher", func() {
		defer func() {
			tuiJobMu.Lock()
			signal.Stop(ch)
			if tuiTstpCh == ch {
				tuiTstpCh = nil
			}
			tuiJobMu.Unlock()
		}()
		for {
			var sig os.Signal
			select {
			case <-quitCh:
				return
			case sig = <-ch:
			}
			var m any = tuiContMsg{}
			if sig == syscall.SIGTSTP {
				m = tuiSuspendMsg{}
			}
			select {
			case msgCh <- m:
			case <-quitCh:
				return
			}
		}
	})
}

// tuiStopSelf sends SIGTSTP to the process group, as Ctrl-Z in a cooked
// terminal does, stops this process, and returns once it is continued
// (true). It returns false at once, with nothing stopped, when the process
// group is orphaned: no shell with job control is there to continue it.
//
// Go cannot stop itself with SIGTSTP once os/signal has caught it (the
// runtime keeps its handler, which then drops the signal), so this process
// stops with SIGSTOP; the other members of the group stop on the SIGTSTP.
// The kernel discards SIGTSTP for an orphaned group but never SIGSTOP, which
// is why the orphan check comes first: a SIGSTOP there would never end.
//
// Our own SIGTSTP must never reach the watcher (#476). Dropping it with
// signal.Reset was a race: kill(0, SIGTSTP) can leave the signal pending on
// another thread, the SIGSTOP stops the process before that thread runs
// its handler, and after `fg` the handler can run once the watcher's catch
// is back, so the app read its own SIGTSTP as one from outside and stopped
// a second time. Now the SIGTSTP goes to a channel of its own while the
// process stops, and the SIGSTOP waits until that SIGTSTP has arrived
// there: nothing of it is left to arrive after the continue.
func tuiStopSelf() bool {
	tuiJobMu.Lock()
	ch := tuiTstpCh
	tuiJobMu.Unlock()
	if tuiGroupOrphaned() {
		return false
	}
	own := make(chan os.Signal, 1)
	signal.Reset(syscall.SIGTSTP)
	signal.Notify(own, syscall.SIGTSTP)
	defer func() {
		signal.Stop(own)
		if ch != nil {
			signal.Notify(ch, syscall.SIGTSTP)
		}
	}()
	_ = syscall.Kill(0, syscall.SIGTSTP)
	// The handler is installed and SIGTSTP is not blocked, so the signal
	// arrives; the bound only guards against a kernel that drops it.
	select {
	case <-own:
	case <-time.After(tuiOwnTstpWait):
	}
	_ = syscall.Kill(os.Getpid(), syscall.SIGSTOP)
	return true
}

// tuiOwnTstpWait bounds the wait for our own SIGTSTP before the SIGSTOP.
const tuiOwnTstpWait = 2 * time.Second

// tuiGroupOrphaned says whether this process group is orphaned (POSIX): no
// member has a parent in another group of the same session, so no job
// control shell can continue it after a stop. With no process listing on
// this OS only the process's own parent is checked.
func tuiGroupOrphaned() bool {
	StackGuard()
	pgrp := syscall.Getpgrp()
	sid, err := unix.Getsid(0)
	if err != nil {
		return true
	}
	links := func(ppid int) bool {
		if ppid <= 0 {
			return false
		}
		ppg, err := syscall.Getpgid(ppid)
		if err != nil || ppg == pgrp {
			return false
		}
		psid, err := unix.Getsid(ppid)
		return err == nil && psid == sid
	}
	if links(os.Getppid()) {
		return false
	}
	procs, err := procSnapshot()
	if err != nil {
		return true
	}
	for _, p := range procs {
		if p.pgid == pgrp && links(p.ppid) {
			return false
		}
	}
	return true
}
