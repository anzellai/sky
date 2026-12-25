//go:build !unix && !js

package rt

// tui_jobctl_other.go — an OS with no job control (Windows): there is no
// SIGTSTP to stop with and no shell to return to, so App.suspend is a no-op
// and Sub.onResume never fires (tuiSuspendProcess returns false).

const tuiCanSuspend = false

func tuiWatchJobControl(msgCh chan<- any, quitCh <-chan struct{}) {}

func tuiStopSelf() bool { return false }
