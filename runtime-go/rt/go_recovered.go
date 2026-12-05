// go_recovered.go — the recover every runtime goroutine opens with
// (v0.33.0 P15a2).
//
// A panic that reaches the top of a goroutine ends the whole process: Go has
// no recover across goroutines. So every `go` statement in runtime-go starts
// a goroutine that recovers before it runs anything else. The gate is
// gate_goroutine_test.go.
//
// Three ways to start one, by what the goroutine runs:
//
//   - Sky code (a Task, a Cmd, an update): goSky / goSkyWith (task_go.go),
//     which carry the caller's session, trace and settle context and hand a
//     panic to the goroutine that waits.
//   - Runtime work (a loop, a reader, a reaper): `go f(…)` where f's first
//     statement is `defer recoverGoroutine("<what>")`, or goRecovered.
//   - The termination path (a signal handler): `defer
//     recoverGoroutineExit("<what>", 2)` (go_recovered_exit.go), because a
//     signal handler that recovered and returned would leave the process
//     running after SIGTERM.

package rt

// recoverGoroutine is a deferred recover: `defer recoverGoroutine("x")` as
// the FIRST statement of a goroutine's function. It calls recover() itself,
// which Go requires (a recover in a function the deferred function calls
// returns nil). A panic is logged classified under `context`; the goroutine
// ends and the process keeps running.
func recoverGoroutine(context string) {
	if r := recover(); r != nil {
		logClassifiedPanic("sky.goroutine", context, r)
	}
}

// goRecovered starts fn on a new goroutine that recovers a panic (logged
// classified under `context`). It carries no goroutine-local context: use
// goSky for Sky code.
func goRecovered(context string, fn func()) {
	go func() {
		defer recoverGoroutine(context)
		fn()
	}()
}
