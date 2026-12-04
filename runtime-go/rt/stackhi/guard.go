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
func Guard() {
	var here byte
	if used := Hi() - uintptr(unsafe.Pointer(&here)); used > Budget.Load() {
		Over(used)
	}
}

// UnwindHeadroom is the stack, past the budget, that the code running while a
// panic unwinds may use: a deferred handler (the panic net's log line, a 500
// answer, a child-process cleanup) runs on top of the frames the panic has
// not left yet, which are already past the budget.
const UnwindHeadroom = 32 << 20

// Over is the slow path of a guard whose stack is past the budget. It raises
// LimitPanic, except inside a deferred call of a panicking goroutine (the
// handler that recovers a RecursionLimit runs right at the budget): there it
// allows UnwindHeadroom more, so the handler can log and answer. The cap
// (rt: 512 MiB, 64 MiB over the largest budget) is still never reached.
//
//go:noinline
func Over(used uintptr) {
	if used <= Budget.Load()+UnwindHeadroom && unwinding() {
		return
	}
	panic(LimitPanic)
}

// unwinding reports whether a panic is in progress below the caller: a
// deferred call is running from runtime.gopanic. It walks the whole stack
// when there is none, which happens once, just before Over panics.
func unwinding() bool {
	var pcs [512]uintptr
	for skip := 2; ; skip += len(pcs) {
		n := runtime.Callers(skip, pcs[:])
		for _, pc := range pcs[:n] {
			if isPanicPC(pc) {
				return true
			}
		}
		if n < len(pcs) {
			return false
		}
	}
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
