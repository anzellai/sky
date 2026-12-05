package rt

// spa_after_idle.go — work the Sky.Spa client runs once its TEA loop is idle
// (portable, no build tag, so it is unit-tested on the host; live_wasm.go
// marks the loop busy and queues the work).
//
// A Std.Nav command (Nav.pushUrl / replaceUrl / clearFragment) runs the TEA
// step again (a route change renders, a fragment change dispatches to
// Sub.onFragment), so it must run after the step that returned it, never
// inside it. The client once started it on a goroutine (`go spaNavApply(nc)`)
// and relied on that goroutine running only after the step: the step never
// yielded, so on wasm's one thread the goroutine ran when the event handler
// returned. Since v0.32.6 the stack guard yields on wasm (stackhi.Host calls
// runtime.Gosched each time the stack grows by 2 KiB, so a deep recursion is
// a RecursionLimit and never a JS RangeError). A yield inside the step let the
// navigation goroutine run in the middle of it: in reconcileSubs, after
// spaFragmentToMsg was cleared and before it was set again, so the fragment
// was dropped (Sub.onFragment never received "#sec"), or in the middle of a
// render, where a nested step's model was then overwritten by the outer one.
//
// spaIdleQueue makes the order explicit instead of a property of the
// scheduler: every TEA entry point (step, the Msg queue's drain, a navigation
// render, the boot) is bracketed by enter / leave, work queued with after runs
// only at depth 0, in the order it was queued, on a goroutine started when the
// loop goes idle. A goroutine that finds the loop busy (it ran at a yield of a
// later step) leaves the work queued, and that step's leave starts it again.
type spaIdleQueue struct {
	depth     int
	pending   []func()
	scheduled bool
	// spawn starts the runner. The client uses a goroutine; tests run it
	// where they choose.
	spawn func(func())
}

var spaAfterIdle = &spaIdleQueue{spawn: func(f func()) { StackGuard(); goRecovered("Sky.Spa after-step work", f) }}

// enter marks the TEA loop busy (nested entries count).
func (q *spaIdleQueue) enter() { q.depth++ }

// leave ends one busy entry; the last one starts the queued work.
func (q *spaIdleQueue) leave() {
	if q.depth > 0 {
		q.depth--
	}
	if q.depth == 0 && len(q.pending) > 0 {
		q.schedule()
	}
}

// after queues fn to run once the loop is idle, after the work queued before it.
func (q *spaIdleQueue) after(fn func()) {
	q.pending = append(q.pending, fn)
	if q.depth == 0 {
		q.schedule()
	}
}

func (q *spaIdleQueue) schedule() {
	StackGuard()
	if q.scheduled {
		return
	}
	q.scheduled = true
	q.spawn(q.run)
}

// run is the runner: it takes queued work in order while the loop is idle.
// Each piece runs as a TEA entry of its own, so a runner that a yield inside
// it starts finds the loop busy and cannot overtake it, and work it queues
// runs after it, in this run. A panic in one piece is logged and the rest
// still run.
func (q *spaIdleQueue) run() {
	StackGuard()
	q.scheduled = false
	for q.depth == 0 && len(q.pending) > 0 {
		fn := q.pending[0]
		q.pending[0] = nil
		q.pending = q.pending[1:]
		func() {
			q.depth++
			defer func() { q.depth-- }()
			defer recoverGoroutine("Sky.Spa after-step work")
			fn()
		}()
	}
}

// entry is the ONE way control enters the client's TEA loop from outside it:
// a JS callback (a DOM event, a timer, an EventSource frame, a websocket
// event, a page lifecycle event), a goroutine (a Cmd.perform answer, an RPC
// answer, a retry, the retry coordinator) and the Msg funnel (spaDispatch).
// When no entry runs and no work waits, fn runs at once, inside the caller,
// as an entry of its own (an event at rest behaves as it always did). When
// an entry runs (a goroutine got the thread at a guard's yield inside it, or
// a callback that the entry fired synchronously) or work already waits, fn
// is queued behind that work and runs once the loop is idle, in arrival
// order. So at most one entry runs at a time, and none runs inside another.
//
// Code that an entry calls directly (step from the Msg queue's drain, the
// navigation render's onNavigate step) is part of that entry, not a new one,
// and does not go through here: only a callback or a goroutine does
// (spa_serializer_gate_test.go checks it).
func (q *spaIdleQueue) entry(fn func()) {
	if q.depth > 0 || len(q.pending) > 0 {
		q.after(fn)
		return
	}
	q.enter()
	defer q.leave()
	fn()
}

// spaDispatchThrough is the client's Msg funnel (spaDispatch, live_wasm.go).
// When the loop is idle the Msg joins the scheduler's queue (spa_rpcqueue.go)
// and the queue runs, as one entry. When an entry runs (a Cmd.perform answer
// got the thread at a yield inside it, a DOM event the render fired, a
// callback that waited for the loop) the Msg joins the queue at once, so Msgs
// keep their arrival order and the render sees a control's waiting Msg
// (typingSources), and the queue runs once the loop is idle. So a Msg never
// steps in the middle of another step, a navigation render or the boot. src
// is the form control the Msg came from (dispatchFrom), taken by the caller.
func spaDispatchThrough(q *spaIdleQueue, s *spaSched, msg, src any, run func(any)) {
	StackGuard()
	if q.depth > 0 || len(q.pending) > 0 {
		s.enqueue(msg, src)
		if !s.drainWaits {
			s.drainWaits = true
			q.after(func() {
				s.drainWaits = false
				s.drain(run)
			})
		}
		return
	}
	q.entry(func() {
		if src != nil {
			s.dispatchFrom(msg, src, run)
			return
		}
		s.dispatch(msg, run)
	})
}
