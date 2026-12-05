package stackhi

import (
	"runtime"
	"strings"
	"sync"
	"sync/atomic"
	"unsafe"
)

// Budget is the stack byte budget Guard compares with. The runtime sets it at
// start and again when App.withRecursionLimit is installed (rt/stack_guard.go).
// ^0 (the value before that, and on a target with no Hi) never fires.
var Budget atomic.Uintptr

func init() { Budget.Store(^uintptr(0)) }

// LimitPanic is the panic Guard raises. Its "rt.RecursionLimit: " prefix is
// what the runtime's panic net classifies (rt/panic_loud.go).
const LimitPanic = "rt.RecursionLimit: a recursion used more stack than its budget (see App.withRecursionLimit)"

// Guard raises LimitPanic when the running goroutine's stack holds more than
// Budget bytes. A package under rt that rt itself imports (and so cannot call
// rt.StackGuard) calls Guard.
//
// On wasm it also keeps the host engine's own stack short (Host,
// host_wasm.go); on other targets Host is empty and inlined away.
func Guard() {
	var here byte
	hi := Hi()
	used := hi - uintptr(unsafe.Pointer(&here)) // #nosec G103 -- the address of a local measures the stack in use, it is never dereferenced
	if used > Budget.Load() {
		Over(used)
	}
	Host(hi, used)
}

// Headroom is the stack, past the budget, that the code running while a
// panic unwinds may use: a deferred handler (the panic net's log line, a 500
// answer, a child-process cleanup) runs on top of the frames the panic has
// not left yet, which are already past the budget. The runtime sets it to
// 1/16 of the Go stack cap (32 MiB of 512 MiB, 8 MiB of the 128 MiB cap on
// wasm and 32-bit targets), half of the 1/8 the budget leaves, so a handler
// within it never reaches the cap. Before v0.32.6 it was a fixed 32 MiB, more
// than the 16 MiB a 128 MiB cap leaves over its budget.
var Headroom atomic.Uintptr

func init() { Headroom.Store(32 << 20) }

// Over is the slow path of a guard whose stack is past the budget. It raises
// LimitPanic, except inside a deferred call of a panicking goroutine (the
// handler that recovers a RecursionLimit runs right at the budget): there it
// allows Headroom more, so the handler can log and answer. The cap (rt: 1/8
// over the largest budget, twice the headroom) is still never reached.
//
//go:noinline
func Over(used uintptr) {
	if used <= Budget.Load()+Headroom.Load() && unwinding() {
		return
	}
	panic(LimitPanic)
}

// unwindScanFrames is how many frames below Over unwinding looks at for
// runtime.gopanic. A deferred call of a panicking goroutine runs right on top
// of gopanic, so while a handler unwinds, gopanic is among the newest frames:
// the handler's own calls (a log line, a 500 answer, a cleanup) are tens of
// frames deep, far fewer than this. Go's own traceback shows the newest 50
// frames of a deep stack for the same reason.
const unwindScanFrames = 4096

// unwinding reports whether a panic is in progress below the caller: a
// deferred call is running from runtime.gopanic within the newest
// unwindScanFrames frames. It looks at that bounded window in one
// runtime.Callers call. It once walked the whole stack in 512-frame chunks,
// and each chunk re-unwound every frame above it, so the one look before a
// refusal was quadratic in the depth: minutes for a recursion of small
// frames at a 128 MiB budget (stackhi_test.go
// TestARefusalOfManySmallFramesIsQuickAndHandlersKeepHeadroom).
func unwinding() bool {
	pcs := make([]uintptr, unwindScanFrames)
	n := runtime.Callers(2, pcs)
	for _, pc := range pcs[:n] {
		if isPanicPC(pc) {
			return true
		}
	}
	return false
}

// panicPCs caches, per return address, whether it is in runtime.gopanic.
var panicPCs sync.Map

func isPanicPC(pc uintptr) bool {
	if v, ok := panicPCs.Load(pc); ok {
		return v.(bool)
	}
	f := runtime.FuncForPC(pc - 1)
	is := f != nil && strings.HasPrefix(f.Name(), "runtime.gopanic")
	panicPCs.Store(pc, is)
	return is
}
