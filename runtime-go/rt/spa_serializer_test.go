package rt

import (
	"reflect"
	"runtime"
	"sync"
	"testing"
	"time"
)

// spa_serializer_test.go — behaviour of the Sky.Spa client's one serializer
// (spaIdleQueue.entry, spa_after_idle.go) under a real yield.
//
// On wasm the stack guard calls runtime.Gosched each time the stack grows by
// 2 KiB (stackhi/host_wasm.go), so a deep recursion in update or view yields,
// and every runnable goroutine (a Cmd.perform, an RPC answer, a timer) runs
// in the middle of the step. These tests run with one P, so a goroutine runs
// exactly at the yield, as on wasm's one thread. The host guard does not
// yield (stackhi/host_other.go), so deepYield stands for the guarded
// recursion: it recurses and yields every few levels, as the wasm guard does.

// deepYield recurses n levels and yields every 8 levels, the way a guarded
// recursion in update or view yields on wasm.
func deepYield(n int) int {
	if n == 0 {
		return 0
	}
	if n%8 == 0 {
		runtime.Gosched()
	}
	return 1 + deepYield(n-1)
}

// serialRecorder records entry starts and ends, and fails a test when an
// entry starts inside another.
type serialRecorder struct {
	mu     sync.Mutex
	got    []string
	inside int
	nested []string
	done   chan struct{}
	want   int
}

func newSerialRecorder(want int) *serialRecorder {
	return &serialRecorder{done: make(chan struct{}), want: want}
}

func (r *serialRecorder) start(name string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.inside > 0 {
		r.nested = append(r.nested, name)
	}
	r.inside++
	r.got = append(r.got, name)
}

func (r *serialRecorder) end() {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.inside--
	r.want--
	if r.want == 0 {
		close(r.done)
	}
}

func (r *serialRecorder) wait(t *testing.T) []string {
	t.Helper()
	select {
	case <-r.done:
	case <-time.After(5 * time.Second):
		r.mu.Lock()
		defer r.mu.Unlock()
		t.Fatalf("not every entry ran (dropped?): got %v", r.got)
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	if len(r.nested) > 0 {
		t.Fatalf("entries ran inside another entry at a yield: %v (order %v)", r.nested, r.got)
	}
	return append([]string(nil), r.got...)
}

func onePThread(t *testing.T) {
	t.Helper()
	prev := runtime.GOMAXPROCS(1)
	t.Cleanup(func() { runtime.GOMAXPROCS(prev) })
}

func newRealIdleQueue() *spaIdleQueue {
	return &spaIdleQueue{spawn: func(f func()) { go f() }}
}

// A navigation render (spaNavigate, no onNavigate) is an entry that is not a
// scheduler drain. A Cmd.perform goroutine whose task is synchronous gets the
// thread at a yield in the middle of the render and dispatches its Msg. The
// Msg's step must run after the render, never inside it.
func TestSpaSerializerMsgAtAYieldInANavigationRenderRunsAfterIt(t *testing.T) {
	onePThread(t)
	q := newRealIdleQueue()
	s := newSpaSched("t")
	rec := newSerialRecorder(2)
	var run func(any)
	run = func(msg any) {
		rec.start(msg.(string))
		deepYield(64)
		rec.end()
	}
	q.entry(func() {
		rec.start("navigate")
		go spaDispatchThrough(q, s, "Loaded", nil, run)
		deepYield(64) // the view recursion yields: the goroutine runs here
		rec.end()
	})
	if got, want := rec.wait(t), []string{"navigate", "Loaded"}; !reflect.DeepEqual(got, want) {
		t.Fatalf("order %v, want %v", got, want)
	}
}

// Several sources arrive while one step yields: an RPC answer, a timer tick,
// a websocket frame (goroutines at the yield) and a JS callback that the step
// fires synchronously (an entry inside the step). Each runs once, after the
// step, in arrival order, and none runs inside another.
func TestSpaSerializerEventsAtAYieldKeepArrivalOrder(t *testing.T) {
	onePThread(t)
	q := newRealIdleQueue()
	s := newSpaSched("t")
	rec := newSerialRecorder(6)
	var run func(any)
	run = func(msg any) {
		name := msg.(string)
		rec.start(name)
		if name == "A" {
			// Each goroutine gets the thread at the next yield of the
			// update recursion, in the order they arrive.
			for _, m := range []string{"RpcAnswer", "Tick", "WsFrame"} {
				go spaDispatchThrough(q, s, m, nil, run)
				deepYield(64)
			}
			// A blur the render fires synchronously: a JS callback entry.
			q.entry(func() { spaDispatchThrough(q, s, "Blur", nil, run) })
			deepYield(64) // the view recursion yields again
			q.entry(func() { spaDispatchThrough(q, s, "Hashchange", nil, run) })
		}
		rec.end()
	}
	q.entry(func() { spaDispatchThrough(q, s, "A", nil, run) })
	want := []string{"A", "RpcAnswer", "Tick", "WsFrame", "Blur", "Hashchange"}
	if got := rec.wait(t); !reflect.DeepEqual(got, want) {
		t.Fatalf("order %v, want %v", got, want)
	}
}

// A Sub.onFragment delivery that runs a step directly (it once called step,
// not the scheduler) while a Std.Nav command and a perform answer arrive at
// its yield: the fragment's step ends before either starts.
func TestSpaSerializerFragmentStepIsNotEnteredAtAYield(t *testing.T) {
	onePThread(t)
	q := newRealIdleQueue()
	s := newSpaSched("t")
	rec := newSerialRecorder(3)
	var run func(any)
	run = func(msg any) {
		name := msg.(string)
		rec.start(name)
		if name == "Fragment" {
			q.after(func() { rec.start("NavCommand"); rec.end() })
			go spaDispatchThrough(q, s, "PerformAnswer", nil, run)
			deepYield(64) // subscriptions(model) recursion yields
		}
		rec.end()
	}
	q.entry(func() { run("Fragment") }) // the hashchange listener's entry
	want := []string{"Fragment", "NavCommand", "PerformAnswer"}
	if got := rec.wait(t); !reflect.DeepEqual(got, want) {
		t.Fatalf("order %v, want %v", got, want)
	}
}

// A JS callback that needs a synchronous answer (preventDefault) decides
// before it enters the loop. When the loop is idle its entry runs at once,
// inside the callback, so an event at rest behaves as before. When the loop
// is busy the entry waits and the callback returns at once.
func TestSpaSerializerEntryRunsAtOnceWhenIdleAndWaitsWhenBusy(t *testing.T) {
	q, runners := newTestIdleQueue()
	ran := false
	q.entry(func() { ran = true })
	if !ran || q.depth != 0 || len(*runners) != 0 {
		t.Fatalf("an idle entry did not run at once: ran=%v depth=%d runners=%d", ran, q.depth, len(*runners))
	}
	var got []string
	q.entry(func() {
		got = append(got, "outer")
		q.entry(func() { got = append(got, "inner") })
		got = append(got, "outer-end")
	})
	if want := []string{"outer", "outer-end"}; !reflect.DeepEqual(got, want) {
		t.Fatalf("an entry ran inside another: %v", got)
	}
	if len(*runners) != 1 {
		t.Fatalf("leaving started %d runners, want 1", len(*runners))
	}
	(*runners)[0]()
	if want := []string{"outer", "outer-end", "inner"}; !reflect.DeepEqual(got, want) {
		t.Fatalf("got %v, want %v", got, want)
	}
	// Work still waits: a new entry queues behind it, never overtakes it.
	q.after(func() { got = append(got, "queued") })
	q.entry(func() { got = append(got, "late") })
	(*runners)[1]()
	if want := []string{"outer", "outer-end", "inner", "queued", "late"}; !reflect.DeepEqual(got, want) {
		t.Fatalf("got %v, want %v", got, want)
	}
}

// A DOM listener is a TEA entry, so the Msg it dispatches goes through the
// funnel's busy path. A hold-free keystroke (Spa.withHoldFree) must still run
// during the hold it is listed for, in the same JS event, and a keystroke
// that is not listed still waits.
func TestSpaSerializerHoldFreeKeystrokeFromAListenerRunsDuringItsHold(t *testing.T) {
	q, runners := newTestIdleQueue()
	a := newTyApp(t)
	a.sch.setHoldFree([]string{"RunSearch SetQuery"})
	spaDispatchThrough(q, a.sch, tyRunSearch{}, nil, a.step) // a goroutine at rest
	if !a.sch.held() {
		t.Fatal("RunSearch did not hold the queue")
	}
	// The input listener's entry: the keystroke's Msg joins the queue now.
	q.entry(func() {
		a.box.typeKey("a")
		spaDispatchThrough(q, a.sch, tySetQuery{Q: a.box.value}, tyBoxID, a.step)
	})
	for len(*runners) > 0 {
		r := (*runners)[0]
		*runners = (*runners)[1:]
		r()
	}
	if a.model.Query != "a" {
		t.Fatalf("a hold-free keystroke from a listener must run during the hold: model %q", a.model.Query)
	}
	b := newTyApp(t)
	b.sch.setHoldFree([]string{"OtherHold SetQuery"})
	spaDispatchThrough(q, b.sch, tyRunSearch{}, nil, b.step)
	q.entry(func() {
		b.box.typeKey("z")
		spaDispatchThrough(q, b.sch, tySetQuery{Q: b.box.value}, tyBoxID, b.step)
	})
	for len(*runners) > 0 {
		r := (*runners)[0]
		*runners = (*runners)[1:]
		r()
	}
	if b.model.Query != "" {
		t.Fatalf("a keystroke the table does not list ran during the hold: %q", b.model.Query)
	}
}
