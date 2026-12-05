package rt

// rec_depth.go — the recursion depth counters (v0.32.6 P6b), the companion
// of the stack byte guard (stack_guard.go, v0.32.6 C4).
//
// Go has no tail calls. A Sky function that recurses in a NON-tail position
// (`x + sum rest`, `"(" ++ render c ++ ")"`) uses one Go frame per level, and
// past the goroutine stack cap the Go runtime stops the WHOLE PROCESS with
// `fatal error: stack overflow`. That is not a panic: no `recover` sees it, so
// a server loses every request and every session, not only the one that
// recursed too deep.
//
// The compiler (rust/crates/lower/src/lower/rec_depth.rs) gives every function
// of a recursive group a twin with a hidden depth argument. A call inside the
// group passes depth+1, a call from outside the group starts at 0, and each
// twin calls RecGuard first. RecGuard measures the stack in BYTES every 64
// levels (StackGuard, stack_guard.go), which is what bounds the recursion on
// amd64, arm64 and wasm: the frame size of a level does not matter. Past the
// budget it raises the classified RecursionLimit panic, which the panic net
// turns into a 500 (server) or an exit 1 with a structured log (CLI), like
// DivisionByZero. The process lives. A recursion through a function value, a
// runtime kernel or a walk of a deep value is bounded by StackGuard at the
// entry of the functions on its path (stack_guard.go).
//
// On wasm (js and wasip1) a Go call is also a call of the host engine, whose
// own stack (about 1 MiB in a browser, 984 KiB by default in Node) is far
// smaller than the byte budget, and which ends a deep recursion with an
// unclassified RangeError. StackGuard therefore also unwinds the engine's
// stack (a runtime.Gosched) each time the Go stack has grown by 2 KiB since
// the last unwind, so the byte budget still decides, and a value handed to a
// Go standard-library walk may nest only 2000 levels there
// (stackhi/host_wasm.go, stackhi/shallow_limit_wasm.go). Between two checks
// a counted recursion runs at most 64 levels, which the engine's stack holds.
//
// The depth limit
//
// With the stack measured, the depth limit is only an operator bound:
// SKY_RECURSION_LIMIT may lower it from its ceiling (the byte budget over 16
// bytes, the smallest frame of any target). On a target with no stack
// measurement (32-bit, riscv64, ppc64, s390x, loong64, mips, or a failed
// self-test) the depth limit is the bound:
//
//	limit = fallbackStackBytes / (recursionFrameBytes * 3/2)
//
// with fallbackStackBytes 512 MiB (128 MiB on 32-bit). recursionFrameBytes is
// the largest stack cost of one recursion level the frame measurement found
// (rust/crates/sky/tests/recursion_depth_guard_flow.rs,
// `every_measured_recursion_frame_fits_the_limit`, which fails when a measured
// shape grows past it). Measured on go1.26 darwin/arm64, bytes per level:
// list sum, numeric sum, mutual isEven/isOdd, a let-bound recursion and a
// Task.map chain 64; a tree render that builds an element record per level
// 320; a six-field record rebuilt per level 528. The factor 3/2 leaves a third
// of the stack for frames the measurement did not see. On such a target a
// function whose frame is above about 790 bytes per level can still reach Go's
// cap before the limit, and so can a recursion through a function value or a
// runtime walk of a deep value (docs/KNOWN_LIMITATIONS.md). The 64-bit
// fallback is 677,867 levels, the 32-bit one 169,466.
//
// App.withRecursionLimit may RAISE the limit (code only): the depth limit,
// and the byte budget to n levels of the largest measured frame (up to 7/8 of
// the 512 MiB cap). SKY_RECURSION_LIMIT may only LOWER the depth limit.

import (
	"fmt"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
)

const (
	// fallbackStackBytes is the stack the depth limit is derived from on a
	// target with no stack measurement: the 512 MiB cap of a 64-bit target,
	// 128 MiB on a 32-bit one (Go's own cap there is 250 MB).
	fallbackStackBytes = int(128<<20) << (2 * (^uint(0) >> 63))
	// recursionFrameBytes is the largest measured stack cost of one level of a
	// guarded Sky recursion (see the file comment).
	recursionFrameBytes = 528
	// The safety factor is recursionSafetyNum / recursionSafetyDen (3/2).
	recursionSafetyNum = 3
	recursionSafetyDen = 2
	// FallbackRecursionLimit is the depth limit on a target with no stack
	// measurement.
	FallbackRecursionLimit = fallbackStackBytes * recursionSafetyDen / (recursionFrameBytes * recursionSafetyNum)
	// MeasuredRecursionLimit is the depth ceiling when the stack is measured:
	// the byte budget decides, and the operator may lower this bound.
	MeasuredRecursionLimit = stackHardBudgetBytes / 16
)

// DefaultRecursionLimit is the depth limit accepted without a builder on this
// process: MeasuredRecursionLimit when the stack is measured, else
// FallbackRecursionLimit.
func DefaultRecursionLimit() int {
	if stackMeasured {
		return MeasuredRecursionLimit
	}
	return FallbackRecursionLimit
}

// recursionCheckAt is the depth at which RecGuard leaves its fast path. It
// starts at 0, so the first guarded call resolves the limit (the env prefix
// and `.env` are applied by then: both run in init, before any Sky code), and
// it is then the effective limit.
var recursionCheckAt atomic.Int64

func init() {
	// A changed `[env] prefix` names another variable: resolve again.
	onEnvPrefixChange(func() { recursionCheckAt.Store(0) })
}

// RecGuard is the first statement of every guarded function. It is small
// enough for the Go inliner, so the common case is one load, one compare and
// one bit test; every 64 levels it measures the stack (StackGuard).
func RecGuard(depth int) {
	if int64(depth) >= recursionCheckAt.Load() || depth&63 == 0 {
		recursionSlow(depth)
	}
}

// recursionSlow measures the stack (every 64 levels), resolves the limit, and
// raises RecursionLimit when depth has reached it. It runs once per process on the first guarded call, and again
// only at the limit, where it reads the builder once more: App.run installs
// the builders after `main` starts, so a raise made in code is seen even when
// a recursion ran before it.
//
//go:noinline
func recursionSlow(depth int) {
	StackGuard()
	if int64(depth) < recursionCheckAt.Load() {
		return
	}
	limit := effectiveRecursionLimit()
	recursionCheckAt.Store(int64(limit))
	if depth >= limit {
		panic(fmt.Sprintf("rt.RecursionLimit: a recursive Sky function went %d calls deep, the limit is %d", depth, limit))
	}
}

// effectiveRecursionLimit is the default, raised by App.withRecursionLimit
// (code only), then lowered by SKY_RECURSION_LIMIT (env may only lower).
func effectiveRecursionLimit() int {
	limit := DefaultRecursionLimit()
	if s := AppSecurityConfig(); s.RecursionLimitSet && s.RecursionLimit > limit {
		limit = s.RecursionLimit
	}
	return recursionEnvLimit(limit, skyGetenv("RECURSION_LIMIT"), skyEnvName("RECURSION_LIMIT"))
}

// recursionEnvLimit applies the operator variable: a whole number of 1 or
// more LOWERS the limit; a higher value, 0, a negative or a non-number is
// logged once and ignored, so an operator can never raise or remove it.
func recursionEnvLimit(code int, v, name string) int {
	v = strings.TrimSpace(v)
	if v == "" {
		return code
	}
	n, err := strconv.Atoi(v)
	switch {
	case err != nil || n < 1:
		recursionWarnOnce(name+"-bad", fmt.Sprintf("[sky.recursion] WARNING: %s=%q is ignored: it must be a whole number of 1 or more. "+
			"An operator variable may only lower the recursion limit.", name, v))
		return code
	case n > code:
		recursionWarnOnce(name+"-raise", fmt.Sprintf("[sky.recursion] WARNING: %s=%d would raise the limit of %d; it is ignored "+
			"(an operator variable may only lower it). Raise it in code with App.withRecursionLimit.", name, n, code))
		return code
	}
	return n
}

var recursionWarned sync.Map

func recursionWarnOnce(key, msg string) {
	if _, dup := recursionWarned.LoadOrStore(key, true); !dup {
		fmt.Println(msg)
	}
}
