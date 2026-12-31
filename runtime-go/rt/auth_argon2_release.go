//go:build !js

package rt

// auth_argon2_release.go — give an Argon2id burst's memory back (#558).
//
// One Std.Auth hash at the defaults allocates 19 MiB on the Go heap
// (golang.org/x/crypto/argon2), and argon2Gate lets at most one default hash
// per CPU (within 128 MiB) run at once. While they run, that memory is live
// heap, so the next GC goal is it times (1 + GOGC/100). Once the burst is
// over the heap is mostly garbage, but an idle process does not reach that
// goal, so it never collects and the RSS stays at the burst's peak.
//
// When the last running hash finishes, the runtime waits argon2SettleDelay
// for the next one; if none starts, it runs one GC and returns the freed
// memory to the OS (debug.FreeOSMemory), at most once per argon2ReleaseEvery.
// A steady stream of sign-ins never pays it (the gate is never empty for
// argon2SettleDelay). The Argon2id parameters are unchanged.

import (
	"runtime/debug"
	"sync"
	"time"
)

var (
	// argon2SettleDelay is how long the gate must stay empty after a hash.
	argon2SettleDelay = 500 * time.Millisecond
	// argon2ReleaseEvery is the shortest time between two releases.
	argon2ReleaseEvery = 2 * time.Second

	argon2ReleaseMu    sync.Mutex
	argon2ReleaseTimer *time.Timer
	argon2ReleasedAt   time.Time
	argon2ReleaseGen   uint64
	// argon2Releases counts releases (a test reads it).
	argon2Releases int
	// argon2ReleaseFn is the release itself (a test may count it).
	argon2ReleaseFn = debug.FreeOSMemory
)

// argon2ReleaseForTest sets the release timing and function under the lock,
// stops a release a hash of an earlier test armed, and returns the restore.
func argon2ReleaseForTest(settle, every time.Duration, fn func()) func() {
	argon2ReleaseMu.Lock()
	defer argon2ReleaseMu.Unlock()
	prevSettle, prevEvery, prevFn := argon2SettleDelay, argon2ReleaseEvery, argon2ReleaseFn
	if argon2ReleaseTimer != nil {
		argon2ReleaseTimer.Stop()
	}
	argon2ReleaseGen++
	argon2SettleDelay, argon2ReleaseEvery = settle, every
	if fn != nil {
		argon2ReleaseFn = fn
	}
	return func() {
		argon2ReleaseMu.Lock()
		defer argon2ReleaseMu.Unlock()
		if argon2ReleaseTimer != nil {
			argon2ReleaseTimer.Stop()
		}
		argon2ReleaseGen++
		argon2SettleDelay, argon2ReleaseEvery, argon2ReleaseFn = prevSettle, prevEvery, prevFn
	}
}

// argon2GateEmptied is called when the gate's last hash finishes.
func argon2GateEmptied(g *kibGate) {
	StackGuard()

	argon2ReleaseMu.Lock()
	defer argon2ReleaseMu.Unlock()
	argon2ReleaseGen++
	gen := argon2ReleaseGen
	if argon2ReleaseTimer != nil {
		argon2ReleaseTimer.Stop()
	}
	wait := argon2SettleDelay
	if next := time.Until(argon2ReleasedAt.Add(argon2ReleaseEvery)); next > wait {
		wait = next
	}
	argon2ReleaseTimer = time.AfterFunc(wait, func() { argon2ReleaseIfIdle(g, gen) })
}

func argon2ReleaseIfIdle(g *kibGate, gen uint64) {
	StackGuard()

	argon2ReleaseMu.Lock()
	if gen != argon2ReleaseGen || g.inUse() != 0 {
		argon2ReleaseMu.Unlock()
		return
	}
	argon2ReleasedAt = time.Now()
	argon2Releases++
	fn := argon2ReleaseFn
	argon2ReleaseMu.Unlock()
	// FreeOSMemory runs a GC first, then returns the free pages.
	fn()
}
