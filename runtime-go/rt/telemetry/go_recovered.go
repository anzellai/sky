package telemetry

import "log"

// recoverGoroutine is a deferred recover for a goroutine this package starts:
// `defer recoverGoroutine("x")` as the goroutine's FIRST statement (v0.33.0
// P15a2, gate: rt/gate_goroutine_test.go). A panic that reached the top of
// the goroutine would end the whole process. It is logged here (no stack:
// this package cannot reach rt's production stack policy) and the goroutine
// ends.
func recoverGoroutine(context string) {
	if r := recover(); r != nil {
		log.Printf("[sky.telemetry] %s: goroutine panicked: %v (recovered; the process continues)", context, r)
	}
}
