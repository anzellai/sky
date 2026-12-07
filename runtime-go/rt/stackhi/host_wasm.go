//go:build wasm

package stackhi

import "runtime"

// The host stack on wasm (v0.33.0).
//
// On wasm every Go call is also a call of the host engine (V8 in Node and
// Chrome, SpiderMonkey, JavaScriptCore, wasmtime), so a Go recursion uses two
// stacks: the goroutine's stack in linear memory, which Guard's byte budget
// bounds, and the engine's native stack, which Go does not see. The engine's
// stack is small (V8's default --stack-size is 984 KiB; Chrome has about
// 1 MiB) and past it the engine throws "RangeError: Maximum call stack size
// exceeded", which ends the wasm module: no recover sees it, so a Sky.Spa
// client would fail with an unclassified error long before the byte budget.
//
// Go's wasm port keeps nothing on the engine's stack that it needs later:
// every goroutine switch and every stack growth unwinds the engine's stack
// to the scheduler loop (wasm_pc_f_loop), and each Go frame then returns
// through that loop. So the engine's stack only holds the frames called
// since the last unwind. Host makes that number small: when the goroutine's
// stack has grown by more than HostUnwindBytes since the last unwind, it
// calls runtime.Gosched, which unwinds the engine's stack. Guard's byte
// budget then bounds the recursion on wasm as on every other target, and a
// too-deep recursion is the classified RecursionLimit, never a RangeError.
//
// Measured on go1.27.3 js/wasm under Node 26.12.1 with --stack-size=984 (a
// browser's stack), goroutine stack grown beforehand so no stack growth
// unwound the engine's stack during the run (scratch probe, not in the tree):
//
//	shape (one Go frame a level)           levels to RangeError  engine B/frame  Go B/frame
//	thin: Guard, int arg and result        15,601                 64              24
//	no arguments, no locals                12,489                 80              16
//	256-byte array in the frame            12,489                 80              280
//	12 arguments, 8 floats live            7,819                  128             184
//	every wasm register live (16+16+16)    2,968                  339             416
//	recursion through a func value         12,489                 80              24
//	thin, with runtime.Gosched every 256   3,000,000 reached      (no RangeError)
//
// The engine's frame grows with the wasm locals of the function (one per Go
// register it uses, at most 48 plus 8 fixed ones), not with the Go frame; a Go
// frame is at least 8 bytes (its return address). So between two unwinds at
// most HostUnwindBytes/8 frames accumulate, plus the frames between two
// guards: at most 64 levels of a counted recursion (RecGuard measures every
// 64 levels) or one non-recursive call chain. With HostUnwindBytes = 2 KiB
// that is 256 frames, about 87 KiB at the measured worst of 339 bytes a
// frame (120 KiB at the 56-local ceiling of about 470 bytes), and at most
// about 150 KiB with the 64-level slack: under a sixth of a 984 KiB browser
// stack. The rest is for the standard-library walks that have no guard of
// their own (ShallowMaxDepth, shallow_wasm.go) and for the host's own frames.
//
// The cost: one compare per guard, and a Gosched (a few microseconds) per
// 2 KiB of stack growth. A goroutine switch at a guard is an ordinary
// scheduling point; on wasm (one thread) it only lets another runnable
// goroutine run first.
const HostUnwindBytes = 2 << 10

// hostHi and hostMark are the stack bound of the goroutine that last passed a
// guard and its stack use at the last unwind (or at the lowest guard since).
// wasm runs one thread, so plain variables suffice; another goroutine passing
// a guard changes hostHi, and a goroutine switch has unwound the engine's
// stack anyway.
var hostHi, hostMark uintptr

// Host unwinds the engine's stack when the running goroutine's stack holds
// more than HostUnwindBytes above the mark. hi is Hi() and used the stack in
// use, as Guard measured them.
func Host(hi, used uintptr) {
	if hi != hostHi || used < hostMark {
		// Another goroutine, a moved stack, or a return below the mark: the
		// frames above `used` were called after the engine's stack last
		// unwound or after this lower point, so the mark moves here.
		hostHi, hostMark = hi, used
		return
	}
	if used-hostMark > HostUnwindBytes {
		hostUnwind(used)
	}
}

//go:noinline
func hostUnwind(used uintptr) {
	// A goroutine switch unwinds the engine's stack to the scheduler loop
	// (runtime/asm_wasm.s gogo); this goroutine is the next one to run when
	// no other is runnable.
	runtime.Gosched()
	hostHi, hostMark = Hi(), used
}
