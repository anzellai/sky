package rt

// stack_guard.go — the stack byte guard (v0.32.6 C4).
//
// Go stops the whole process with `fatal error: stack overflow` when a
// goroutine's stack passes its cap, and no `recover` sees it. A depth count
// alone cannot prevent that: one level of a recursion can cost 64 bytes or
// several kilobytes, and a recursion can pass through a function value, a
// runtime kernel (List.map, a view render, Json.encode, ==) or a walk of a
// deep value that no Sky function recursed to build.
//
// So the guard measures BYTES. stackhi.Hi() is the high bound of the running
// goroutine's stack; Hi() minus the address of a local is the stack in use.
// StackGuard compares it with the budget and raises the classified
// RecursionLimit panic past it, which the panic net turns into a 500 (server)
// or exit 1 with a structured log (CLI). The process lives.
//
// The budget is min(7/8 of 512 MiB, GOMEMLIMIT / 4): a deep recursion is a
// classified error before the stack can make the process an OOM kill on a
// small host. The Go stack cap is lowered to 512 MiB at start
// (debug.SetMaxStack), so 1/8 of it is left for the frames between two checks
// (every emitted and runtime frame is at most 64 KiB, `xtask frame-size`).
// App.withRecursionLimit n raises the budget in code to what n levels of the
// largest measured frame need, up to the 448 MiB cap (112 MiB on wasm, stack_cap_wasm.go). No variable raises it.
//
// Where it is called: the compiler puts StackGuard at the entry of every
// emitted function that may take part in a recursion it cannot count
// (rust/crates/lower/src/lower/rec_depth.rs): a function in a recursive
// group, a function that calls a function value or calls into the runtime
// with a function argument, and every closure that is not called at once.
// The runtime calls it in every function in a recursive group of its own
// call graph and every function that makes an indirect call (the gate
// TestEveryRuntimeRecursionIsStackGuarded). RecGuard (rec_depth.go) calls it
// every 64 levels of a counted recursion.
//
// Every GOARCH Go supports has a stackhi implementation (64-bit, 32-bit and
// wasm). The cap is 512 MiB on a 64-bit target and 128 MiB on wasm and a
// 32-bit one (stack_cap_*.go). A target whose start-up self-test fails (or a
// future GOARCH with no implementation) keeps the depth counters of
// rec_depth.go with a limit derived from 512 MiB (128 MiB on 32-bit), and it
// says so loudly on stderr.

import (
	"fmt"
	"math"
	"os"
	"runtime/debug"
	"sync/atomic"
	"unsafe"

	"sky-app/rt/stackhi"
)

const (
	// stackHardBudgetBytes is the largest budget: 7/8 of the cap.
	stackHardBudgetBytes = stackCapBytes / 8 * 7
	// stackMemLimitShare: the budget is at most GOMEMLIMIT / stackMemLimitShare.
	stackMemLimitShare = 4
	// stackMaxFrameBytes is the largest stack frame the frame-size gate
	// accepts in emitted code and in the runtime (`xtask frame-size`).
	stackMaxFrameBytes = 64 << 10
)

// stackBudgetFixed, when not 0, is the budget whatever the memory limit and
// the builder say. Only tests set it, to reach the budget at a small depth.
var stackBudgetFixed atomic.Uintptr

// stackMeasured is true when the stack is measured in bytes on this target:
// stackhi has an implementation and the start-up self-test passed.
var stackMeasured bool

// stackSelfTestFailure is why the self-test failed, "" when it passed or the
// target has no implementation.
var stackSelfTestFailure string

func init() {
	StackGuard()

	stackMeasured, stackSelfTestFailure = stackSelfTest()
	if stackSelfTestFailure != "" {
		fmt.Fprintf(os.Stderr, "[sky.recursion] ERROR: the stack measurement self-test failed (%s). "+
			"Recursion is bounded by depth counters only on this host, and a deep recursion with large "+
			"frames can still stop the process. Report this with the output of `go version` and `go env GOOS GOARCH`.\n",
			stackSelfTestFailure)
	}
	if !stackMeasured {
		return
	}
	debug.SetMaxStack(stackCapBytes)
	stackhi.Headroom.Store(stackCapBytes / 16)
	refreshStackBudget()
}

// StackGuard raises the classified RecursionLimit panic when the running
// goroutine's stack holds more than the budget. Its body is stackhi.Guard's:
// one assembly call, one load and one compare; past the budget,
// stackhi.Over (which lets a deferred handler of a panic in progress finish).
// On wasm, stackhi.Host also keeps the host engine's stack short (a JS
// engine's stack is about 1 MiB, see stackhi/host_wasm.go); elsewhere it is
// empty and inlined away.
func StackGuard() {
	var here byte
	hi := stackhi.Hi()
	used := hi - uintptr(unsafe.Pointer(&here)) // #nosec G103 -- the address of a local measures the stack in use, it is never dereferenced
	if used > stackhi.Budget.Load() {
		stackhi.Over(used)
	}
	stackhi.Host(hi, used)
}

// refreshStackBudget resolves the budget and installs it. It runs at start
// and whenever the app's builders are installed (setAppSecurity), so a raise
// made in code with App.withRecursionLimit is in force from then on.
func refreshStackBudget() {
	if !stackMeasured {
		return
	}
	stackhi.Budget.Store(resolveStackBudget())
}

// resolveStackBudget is min(7/8 of the cap, GOMEMLIMIT / 4), raised by
// App.withRecursionLimit (code only) up to 7/8 of the cap. Never 0.
func resolveStackBudget() uintptr {
	if f := stackBudgetFixed.Load(); f != 0 {
		return f
	}
	return uintptr(stackBudgetFor(currentMemoryLimit(), stackRecursionLimitBuilder()))
}

// stackBudgetFor is the arithmetic, pure: memLimit is the GOMEMLIMIT in force
// (math.MaxInt64 when none), builder the App.withRecursionLimit value (0 when
// none).
func stackBudgetFor(memLimit int64, builder int) int64 {
	b := int64(stackHardBudgetBytes)
	if memLimit > 0 && memLimit != math.MaxInt64 && memLimit/stackMemLimitShare < b {
		b = memLimit / stackMemLimitShare
	}
	if builder > 0 {
		perLevel := int64(recursionFrameBytes) * recursionSafetyNum / recursionSafetyDen
		want := int64(stackHardBudgetBytes)
		if int64(builder) <= want/perLevel {
			want = int64(builder) * perLevel
		}
		if want > b {
			b = want
		}
	}
	// Never below 1 MiB: a goroutine's own start-up needs that much.
	if b < 1<<20 {
		b = 1 << 20
	}
	return b
}

// currentMemoryLimit is the GOMEMLIMIT in force: the one gc_tuning.go derived
// at start, the operator's, or math.MaxInt64. With none and a known machine
// size, the machine size is the limit.
func currentMemoryLimit() int64 {
	lim := debug.SetMemoryLimit(-1)
	if lim == math.MaxInt64 {
		if ram := stackMachineRAM(); ram > 0 && ram < math.MaxInt64 {
			return int64(ram)
		}
	}
	return lim
}

func stackRecursionLimitBuilder() int {
	if s := AppSecurityConfig(); s.RecursionLimitSet && s.RecursionLimit > 0 {
		return s.RecursionLimit
	}
	return 0
}

// stackUsed is the stack in use by the caller's goroutine, in bytes.
//
//go:noinline
func stackUsed() uintptr {
	var here byte
	return stackhi.Hi() - uintptr(unsafe.Pointer(&here)) // #nosec G103 -- the address of a local measures the stack in use, it is never dereferenced
}

// stackProbe holds an 8 KiB array in its frame and measures in a callee.
//
//go:noinline
func stackProbe() uintptr {
	var pad [8 << 10]byte
	return stackProbeTouch(&pad)
}

//go:noinline
func stackProbeTouch(pad *[8 << 10]byte) uintptr {
	pad[len(pad)-1] = 1
	return stackUsed()
}

// stackSelfTest checks the measurement before the runtime relies on it: the
// stack in use is small at start, grows by at least the probe's frame inside
// the probe, and comes back after it. It reports (measured, failure).
func stackSelfTest() (bool, string) {
	if !stackhi.Supported {
		return false, ""
	}
	top := stackUsed()
	if top == 0 || top > 8<<20 {
		return false, fmt.Sprintf("%d bytes in use at start", top)
	}
	in := stackProbe()
	if in < top+8<<10 || in > top+stackMaxFrameBytes {
		return false, fmt.Sprintf("an 8 KiB frame measured %d bytes over a %d-byte start", in-top, top)
	}
	if after := stackUsed(); after != top {
		return false, fmt.Sprintf("%d bytes in use after the probe returned, %d before", after, top)
	}
	return true, ""
}

// StackGuardMode names how this process bounds recursion: "bytes" (the stack
// is measured) or "depth" (the depth counters only). The startup report and
// the cross-target test read it.
func StackGuardMode() string {
	if stackMeasured {
		return "bytes"
	}
	return "depth"
}

// stackShallow returns v after checking it nests at most
// stackhi.ShallowMaxDepth levels (else RecursionLimit). Every argument of a
// recursive standard-library walk (fmt, encoding/json, gob, xml,
// reflect.DeepEqual, templates) whose type can nest without a bound goes
// through it: those walks have no stack guard of their own.
func stackShallow(v any) any { return stackhi.Shallow(v) }

// stackShallowAll is stackShallow for a spread argument list.
func stackShallowAll(vs []any) []any { return stackhi.ShallowAll(vs) }
