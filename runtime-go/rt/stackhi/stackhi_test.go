package stackhi

import (
	"testing"
	"time"
	"unsafe"
)

//go:noinline
func used() uintptr {
	var x byte
	return Hi() - uintptr(unsafe.Pointer(&x))
}

//go:noinline
func deep(k int) uintptr {
	var pad [1024]byte
	if k == 0 {
		return used()
	}
	return deep(k-1) + uintptr(pad[k%1024])
}

// The measurement grows with the stack, survives the stack copies a deep
// recursion forces, and returns to its start afterwards.
func TestHiMeasuresTheGoroutineStack(t *testing.T) {
	if !Supported {
		if Hi() != 0 {
			t.Fatal("an unsupported target must report 0")
		}
		t.Skip("no implementation on this target: the runtime uses depth counters")
	}
	top := used()
	if top == 0 || top > 1<<20 {
		t.Fatalf("used at the top of a test goroutine: %d bytes", top)
	}
	d := deep(2000)
	if d < top+2000*1024 || d > top+2000*4096 {
		t.Fatalf("2000 frames of 1 KiB: used %d, top %d", d, top)
	}
	if after := used(); after != top {
		t.Fatalf("after the recursion returned: used %d, want %d", after, top)
	}
	done := make(chan uintptr)
	go func() { done <- used() }()
	if g := <-done; g == 0 || g > 1<<16 {
		t.Fatalf("a new goroutine starts with %d bytes used", g)
	}
}

func BenchmarkHi(b *testing.B) {
	var s uintptr
	for i := 0; i < b.N; i++ {
		s += used()
	}
	_ = s
}

type node struct{ next any }

func TestShallowBoundsTheDepthAndAcceptsCycles(t *testing.T) {
	var deep any = 1
	for i := 0; i < ShallowMaxDepth+5; i++ {
		deep = node{deep}
	}
	func() {
		defer func() {
			if r := recover(); r != DepthPanic {
				t.Fatalf("a value past the bound: got %v", r)
			}
		}()
		Shallow(deep)
	}()
	var ok any = 1
	for i := 0; i < 100; i++ {
		ok = []any{map[string]any{"k": ok}}
	}
	if Shallow(ok) == nil {
		t.Fatal("Shallow must return its argument")
	}
	type cyc struct{ self *cyc }
	c := &cyc{}
	c.self = c
	Shallow(c) // a pointer cycle ends the walk
}

//go:noinline
func guardedDepth(n int) int {
	Guard()
	var pad [256]byte
	pad[n%256] = byte(n)
	if n == 0 {
		return 0
	}
	return guardedDepth(n-1) + int(pad[(n+1)%256])
}

// Guard raises LimitPanic past the budget on this target (js/wasm included:
// the rt test package does not build there, so this is its check).
func TestGuardRaisesPastTheBudgetOnThisTarget(t *testing.T) {
	if !Supported {
		t.Skip("no implementation on this target")
	}
	prev := Budget.Load()
	Budget.Store(8 << 20)
	defer Budget.Store(prev)
	done := make(chan any)
	go func() {
		defer func() { done <- recover() }()
		guardedDepth(10_000_000)
	}()
	if r := <-done; r != LimitPanic {
		t.Fatalf("a recursion past an 8 MiB budget: got %v", r)
	}
	go func() {
		defer func() { done <- recover() }()
		guardedDepth(1000)
	}()
	if r := <-done; r != nil {
		t.Fatalf("a recursion under the budget: got %v", r)
	}
}

func TestShallowEndsAtAMapOrSliceCycle(t *testing.T) {
	m := map[string]any{}
	m["self"] = m
	Shallow(m)
	s := []any{nil}
	s[0] = s
	Shallow(s)
}

//go:noinline
func thinDepth(n int) int {
	Guard()
	if n == 0 {
		return 0
	}
	return thinDepth(n-1) + 1
}

// The refusal of a deep recursion costs time linear in nothing but a bounded
// window of frames. Over asks whether a panic is unwinding; that look used to
// walk the WHOLE stack in 512-frame chunks, each chunk re-unwinding every
// frame above it, so a refusal at a 128 MiB budget of small frames took
// minutes (recursion_depth_guard_flow `let` / `record`: 300-400 s on CI).
// A deferred handler running after the refusal still gets its headroom.
func TestARefusalOfManySmallFramesIsQuickAndHandlersKeepHeadroom(t *testing.T) {
	if !Supported {
		t.Skip("no implementation on this target")
	}
	prev := Budget.Load()
	Budget.Store(24 << 20)
	defer Budget.Store(prev)
	type outcome struct {
		r       any
		handler any
	}
	done := make(chan outcome, 1)
	start := time.Now()
	go func() {
		var o outcome
		defer func() { done <- o }()
		defer func() {
			o.r = recover()
		}()
		defer func() {
			// A deferred handler of the panic in progress runs past the
			// budget: it may use the headroom, so this small recursion is
			// not refused.
			defer func() { o.handler = recover() }()
			thinDepth(100)
		}()
		thinDepth(100_000_000)
	}()
	o := <-done
	elapsed := time.Since(start)
	if o.r != LimitPanic {
		t.Fatalf("a recursion past a 24 MiB budget: got %v", o.r)
	}
	if o.handler != nil {
		t.Fatalf("a deferred handler of the refusal was refused itself: %v", o.handler)
	}
	if elapsed > 10*time.Second {
		t.Fatalf("refusing a 24 MiB recursion of small frames took %s; the unwinding check must look at a bounded window, not re-walk the stack", elapsed)
	}
}
