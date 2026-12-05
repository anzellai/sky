package rt

import (
	"reflect"
	"testing"
)

// newTestIdleQueue is a spaIdleQueue whose runner is recorded, not started, so
// a test chooses when it runs (a goroutine on wasm runs at the next yield).
func newTestIdleQueue() (*spaIdleQueue, *[]func()) {
	var runners []func()
	q := &spaIdleQueue{}
	q.spawn = func(f func()) { runners = append(runners, f) }
	return q, &runners
}

// The v0.33.0 nav-e2e regression: a Std.Nav command queued inside a step, whose
// runner gets the thread at a guard's yield before the step ends, must not run
// inside the step. It runs once the step leaves, in order.
func TestSpaAfterIdleWorkWaitsForTheStepItWasQueuedIn(t *testing.T) {
	q, runners := newTestIdleQueue()
	var got []string
	q.enter() // step
	q.after(func() { got = append(got, "nav1") })
	q.after(func() { got = append(got, "nav2") })
	if len(*runners) != 0 {
		t.Fatalf("a runner started while the step runs: %d", len(*runners))
	}
	// A runner started earlier gets the thread at a yield inside the step.
	q.scheduled = true
	q.run()
	if len(got) != 0 {
		t.Fatalf("work ran inside the step: %v", got)
	}
	q.leave()
	if len(*runners) != 1 {
		t.Fatalf("leaving the step started %d runners, want 1", len(*runners))
	}
	(*runners)[0]()
	if want := []string{"nav1", "nav2"}; !reflect.DeepEqual(got, want) {
		t.Fatalf("got %v, want %v", got, want)
	}
}

// Nested entries (drain -> step -> a navigation render) start the work only
// when the outermost one leaves.
func TestSpaAfterIdleNestedEntriesStartWorkOnce(t *testing.T) {
	q, runners := newTestIdleQueue()
	ran := 0
	q.enter()
	q.enter()
	q.after(func() { ran++ })
	q.leave()
	if len(*runners) != 0 {
		t.Fatalf("an inner leave started a runner")
	}
	q.leave()
	if len(*runners) != 1 {
		t.Fatalf("got %d runners, want 1", len(*runners))
	}
	(*runners)[0]()
	if ran != 1 {
		t.Fatalf("ran %d times, want 1", ran)
	}
}

// Work that steps (a navigation runs the TEA step) and queues more work: the
// new work runs after it, in the same run, and no second runner can overtake
// it at a yield inside it.
func TestSpaAfterIdleWorkQueuedByWorkRunsAfterIt(t *testing.T) {
	q, runners := newTestIdleQueue()
	var got []string
	q.after(func() {
		got = append(got, "a")
		q.enter() // the navigation's step
		q.after(func() { got = append(got, "c") })
		q.leave()
		// A yield here: a runner started now must find the loop busy.
		if len(*runners) != 1 {
			t.Errorf("a step inside the work started a runner")
		}
		q.run() // a stray runner at a yield
		got = append(got, "b")
	})
	if len(*runners) != 1 {
		t.Fatalf("got %d runners, want 1", len(*runners))
	}
	(*runners)[0]()
	if want := []string{"a", "b", "c"}; !reflect.DeepEqual(got, want) {
		t.Fatalf("got %v, want %v", got, want)
	}
	if len(q.pending) != 0 || q.depth != 0 {
		t.Fatalf("left pending=%d depth=%d", len(q.pending), q.depth)
	}
}

// A panic in one piece of work is logged; the work after it still runs and
// the loop is idle again.
func TestSpaAfterIdlePanicKeepsTheRest(t *testing.T) {
	q, runners := newTestIdleQueue()
	ran := false
	q.enter()
	q.after(func() { panic("boom") })
	q.after(func() { ran = true })
	q.leave()
	(*runners)[0]()
	if !ran || q.depth != 0 {
		t.Fatalf("ran=%v depth=%d", ran, q.depth)
	}
}
