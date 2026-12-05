//go:build !js

package rt

// recoverGoroutineExit is recoverGoroutine for the termination path: a
// signal handler's goroutine. A panic there is logged, then the process
// exits with `code` through ExitProcess (children and the embedded database
// are stopped first). Recovering and returning would leave a process that
// ignored its SIGTERM.
func recoverGoroutineExit(context string, code int) {
	if r := recover(); r != nil {
		logClassifiedPanic("sky.goroutine", context, r)
		ExitProcess(code)
	}
}
