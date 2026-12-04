package rt

// rec_depth.go — the recursion depth guard (v0.32.6 P6b).
//
// Go has no tail calls and its goroutine stacks are capped (1 GB on a 64-bit
// target). A Sky function that recurses in a NON-tail position (`x + sum rest`,
// `"(" ++ render c ++ ")"`) uses one Go frame per level, and past the cap the Go
// runtime stops the WHOLE PROCESS with `fatal error: stack overflow`. That is
// not a panic: no `recover` sees it, so a server loses every request and every
// session, not only the one that recursed too deep.
//
// The compiler (rust/crates/lower/src/lower/rec_depth.rs) gives every function
// of a recursive group a twin with a hidden depth argument. A call inside the
// group passes depth+1, a call from outside the group starts at 0, and each
// twin calls RecGuard first. Past the limit RecGuard raises the classified
// RecursionLimit panic, which the panic net turns into a 500 (server) or an
// exit 1 with a structured log (CLI), like DivisionByZero. The process lives.
//
// Only a direct, saturated call made in the function's own frame is counted. A
// call through a function value (a lambda, a let-bound function's closure
// boundary, a partial application, a callback such as `List.map render`) starts
// a new count at 0: such a call may run later at a shallow stack (a
// `Task.andThen` continuation runs on the Task trampoline, which is stack-safe),
// and counting it would refuse a loop that cannot overflow.
//
// The limit
//
//	limit = goMaxStackBytes / (recursionFrameBytes * 3/2)
//
// recursionFrameBytes is the largest stack cost of one recursion level the
// frame measurement found (rust/crates/sky/tests/recursion_depth_guard_flow.rs,
// `every_measured_recursion_frame_fits_the_limit`, which fails when a measured
// shape grows past it). Measured on go1.26 darwin/arm64, bytes per level:
// list sum, numeric sum, mutual isEven/isOdd, a let-bound recursion and a
// Task.map chain 64; a tree render that builds an element record per level
// 320; a six-field record rebuilt per level 528 (darwin/amd64: the same or
// smaller, 488 for the last). The factor 3/2 leaves a third of the stack for
// frames the measurement did not see; a function whose frame is above about 790
// bytes per level can still reach Go's cap before the limit
// (docs/KNOWN_LIMITATIONS.md). The default is 1,262,626 levels: a 1,000,000-
// deep non-tail list sum answers.
//
// App.withRecursionLimit may RAISE the limit (code only); SKY_RECURSION_LIMIT
// may only LOWER it. A raise above the stack the process has is the author's
// decision: the Go stack cap still applies past it.

import (
	"fmt"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
)

const (
	// goMaxStackBytes is Go's default goroutine stack cap on a 64-bit target
	// (runtime/proc.go: maxstacksize = 1000000000). The runtime never changes it.
	goMaxStackBytes = 1_000_000_000
	// recursionFrameBytes is the largest measured stack cost of one level of a
	// guarded Sky recursion (see the file comment).
	recursionFrameBytes = 528
	// The safety factor is recursionSafetyNum / recursionSafetyDen (3/2).
	recursionSafetyNum = 3
	recursionSafetyDen = 2
	// DefaultRecursionLimit is the guarded depth accepted without a builder.
	DefaultRecursionLimit = goMaxStackBytes * recursionSafetyDen / (recursionFrameBytes * recursionSafetyNum)
)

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
// enough for the Go inliner, so the common case is one load and one compare.
func RecGuard(depth int) {
	if int64(depth) >= recursionCheckAt.Load() {
		recursionSlow(depth)
	}
}

// recursionSlow resolves the limit, and raises RecursionLimit when depth has
// reached it. It runs once per process on the first guarded call, and again
// only at the limit, where it reads the builder once more: App.run installs
// the builders after `main` starts, so a raise made in code is seen even when
// a recursion ran before it.
//
//go:noinline
func recursionSlow(depth int) {
	limit := effectiveRecursionLimit()
	recursionCheckAt.Store(int64(limit))
	if depth >= limit {
		panic(fmt.Sprintf("rt.RecursionLimit: a recursive Sky function went %d calls deep, the limit is %d", depth, limit))
	}
}

// effectiveRecursionLimit is the default, raised by App.withRecursionLimit
// (code only), then lowered by SKY_RECURSION_LIMIT (env may only lower).
func effectiveRecursionLimit() int {
	limit := DefaultRecursionLimit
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
