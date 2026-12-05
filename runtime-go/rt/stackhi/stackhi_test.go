package stackhi

import (
	"bytes"
	"encoding/gob"
	"encoding/json"
	"encoding/xml"
	"fmt"
	"reflect"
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

var wideIn [64]int64
var wideF64 [64]float64
var wideF32 [64]float32

// wideDepth keeps every wasm register live across its self-call: on wasm its
// engine frame is the largest measured (339 bytes under V8, host_wasm.go).
// With guard false it has no guard, so nothing unwinds the engine's stack.
//
//go:noinline
func wideDepth(n int, guard bool, bottom func()) float64 {
	if guard {
		Guard()
	}
	if n == 0 {
		bottom()
		return 0
	}
	i0, i1, i2, i3, i4, i5, i6, i7 := wideIn[n%64], wideIn[(n+1)%64], wideIn[(n+2)%64], wideIn[(n+3)%64], wideIn[(n+4)%64], wideIn[(n+5)%64], wideIn[(n+6)%64], wideIn[(n+7)%64]
	i8, i9, i10, i11, i12, i13, i14 := wideIn[(n+8)%64]*i0, wideIn[(n+9)%64]*i1, wideIn[(n+10)%64]*i2, wideIn[(n+11)%64]*i3, wideIn[(n+12)%64]*i4, wideIn[(n+13)%64]*i5, wideIn[(n+14)%64]*i6
	f0, f1, f2, f3, f4, f5, f6, f7 := wideF64[n%64], wideF64[(n+1)%64], wideF64[(n+2)%64], wideF64[(n+3)%64], wideF64[(n+4)%64], wideF64[(n+5)%64], wideF64[(n+6)%64], wideF64[(n+7)%64]
	f8, f9, f10, f11, f12, f13, f14, f15 := f0*f1, f1*f2, f2*f3, f3*f4, f4*f5, f5*f6, f6*f7, f7*f0
	s0, s1, s2, s3, s4, s5, s6, s7 := wideF32[n%64], wideF32[(n+1)%64], wideF32[(n+2)%64], wideF32[(n+3)%64], wideF32[(n+4)%64], wideF32[(n+5)%64], wideF32[(n+6)%64], wideF32[(n+7)%64]
	s8, s9, s10, s11, s12, s13, s14, s15 := s0*s1, s1*s2, s2*s3, s3*s4, s4*s5, s5*s6, s6*s7, s7*s0
	r := wideDepth(n-1, guard, bottom)
	a := float64(i0+i1+i2+i3+i4+i5+i6+i7) + float64(i8+i9+i10+i11+i12+i13+i14)
	b := f0 + f1 + f2 + f3 + f4 + f5 + f6 + f7 + f8 + f9 + f10 + f11 + f12 + f13 + f14 + f15
	c := s0 + s1 + s2 + s3 + s4 + s5 + s6 + s7 + s8 + s9 + s10 + s11 + s12 + s13 + s14 + s15
	return r + a + b + float64(c)
}

// A deep recursion of the widest engine frames is refused at the byte budget,
// with the classified LimitPanic. On wasm, without Host, a JS engine with a
// browser's stack (984 KiB) ends it with an unclassified RangeError after
// about 3,000 frames; CI runs this file under Node with --stack-size=984.
func TestADeepRecursionOfWideFramesIsRefusedNotAnEngineOverflow(t *testing.T) {
	if !Supported {
		t.Skip("no implementation on this target")
	}
	prev := Budget.Load()
	Budget.Store(16 << 20)
	defer Budget.Store(prev)
	done := make(chan any)
	go func() {
		defer func() { done <- recover() }()
		wideDepth(10_000_000, true, func() {})
	}()
	if r := <-done; r != LimitPanic {
		t.Fatalf("a recursion of wide frames past a 16 MiB budget: got %v", r)
	}
}

type chain struct {
	V    int
	Next *chain
}

// nested builds a value whose Shallow depth is exactly units.
func nested(shape string, units int) any {
	switch shape {
	case "map": // []any{map{"k": v}}: 4 levels a step
		var v any = 1
		for i := 0; i < units/4; i++ {
			v = []any{map[string]any{"k": v}}
		}
		return v
	case "ptr": // *chain: 2 levels a step
		var p *chain
		for i := 0; i < units/2; i++ {
			p = &chain{V: i, Next: p}
		}
		return p
	default: // []any{v}: 2 levels a step
		var v any = 1
		for i := 0; i < units/2; i++ {
			v = []any{v}
		}
		return v
	}
}

// A value Shallow accepts can be walked by every standard-library walk the
// runtime hands one to, even on wasm under a browser's engine stack and with
// the most engine frames a guard lets pile up before it unwinds (256 of the
// widest, host_wasm.go) already below the walk. One level past the bound is
// refused. CI runs this under Node with --stack-size=984.
func TestAValueAtTheShallowBoundWalksUnderABrowserStack(t *testing.T) {
	walks := map[string]func(v any) error{
		"json": func(v any) error { _, err := json.Marshal(v); return err },
		"fmt":  func(v any) error { _ = fmt.Sprintf("%+v", v); return nil },
		"gob":  func(v any) error { return gob.NewEncoder(&bytes.Buffer{}).Encode(v) },
		"xml":  func(v any) error { _, err := xml.Marshal(v); return err },
	}
	for _, shape := range []string{"map", "ptr", "slice"} {
		v := Shallow(nested(shape, ShallowMaxDepth))
		twin := nested(shape, ShallowMaxDepth)
		for name, walk := range walks {
			if (name == "gob" || name == "xml") && shape != "ptr" {
				continue // gob refuses an unregistered `any`, xml a map, before any descent
			}
			var err error
			wideDepth(256, false, func() { err = walk(v) })
			if err != nil {
				t.Fatalf("%s of a %s value at the bound: %v", name, shape, err)
			}
		}
		var equal bool
		wideDepth(256, false, func() { equal = reflect.DeepEqual(v, twin) })
		if !equal {
			t.Fatalf("reflect.DeepEqual of two equal %s values at the bound", shape)
		}
		func() {
			defer func() {
				if r := recover(); r != DepthPanic {
					t.Fatalf("a %s value past the bound: got %v", shape, r)
				}
			}()
			Shallow(nested(shape, ShallowMaxDepth+4))
		}()
	}
}
