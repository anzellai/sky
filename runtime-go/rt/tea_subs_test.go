//go:build !js

package rt

import (
	"testing"
	"time"
)

// A slow Sub.every must still fire while a fast one keeps updating the
// model. Pre-fix, subManager.update stopped and respawned EVERY ticker on
// each update, so the 150 ms ticker restarted its countdown every 20 ms
// and never fired (T10 / SA-4).
//
// The test waits for the counts, not for a fixed window: a 700 ms window
// failed on a loaded macOS runner with the slow ticker at 1 (main run
// 47114093417). Pre-fix the slow count stays 0 for as long as the fast
// updates go on, so the 5 s bound still fails that bug.
func TestSubManager_SlowTimerSurvivesFrequentUpdates(t *testing.T) {
	msgCh := make(chan any, 256)
	m := newSubManager(msgCh)
	defer m.stopAll()
	subs := func(_ any) any {
		return Sub_batch([]any{Sub_every(20, "fast"), Sub_every(150, "slow")})
	}
	m.update(subs, nil)
	deadline := time.After(5 * time.Second)
	slow, fast := 0, 0
	for slow < 2 || fast < 5 {
		select {
		case raw := <-msgCh:
			switch everyPayload(raw) {
			case "fast":
				fast++
			case "slow":
				slow++
			}
			// Every delivered Msg is an update in a real loop — reconcile.
			m.update(subs, nil)
		case <-deadline:
			t.Fatalf("after 5 s: slow ticker fired %d times (want >= 2), fast %d (want >= 5); a slow count of 0 means the timer restarts on every update", slow, fast)
		}
	}
	// The slow ticker fired while the fast one was still updating: the
	// fast count must exceed what 2 slow periods alone allow without it.
	if fast <= slow {
		t.Fatalf("fast ticker fired %d times, slow %d; the fast updates did not run", fast, slow)
	}
}

// Two Sub.every on the SAME interval are both honoured, and an interval
// dropped from the subscriptions stops.
func TestSubManager_SameIntervalBothDispatchAndRemovalStops(t *testing.T) {
	msgCh := make(chan any, 256)
	m := newSubManager(msgCh)
	defer m.stopAll()
	m.update(func(_ any) any {
		return Sub_batch([]any{Sub_every(30, "a"), Sub_every(30, "b")})
	}, nil)
	seen := map[any]int{}
	timeout := time.After(400 * time.Millisecond)
collect:
	for {
		select {
		case raw := <-msgCh:
			seen[everyPayload(raw)]++
			if seen["a"] >= 2 && seen["b"] >= 2 {
				break collect
			}
		case <-timeout:
			t.Fatalf("same-interval subscriptions not both honoured: %v", seen)
		}
	}
	m.update(func(_ any) any { return Sub_none() }, nil)
	if m.hasTimers() {
		t.Fatalf("timer still registered after Sub.none")
	}
	// Drain anything in flight, then assert silence.
	time.Sleep(50 * time.Millisecond)
	for len(msgCh) > 0 {
		<-msgCh
	}
	select {
	case msg := <-msgCh:
		t.Fatalf("stopped ticker still dispatched %v", msg)
	case <-time.After(120 * time.Millisecond):
	}
}

// everyPayload unwraps a queued Sub.every tick to its Msg.
func everyPayload(raw any) any {
	if em, ok := raw.(teaEveryMsg); ok {
		return em.msg
	}
	return raw
}

// A tick queued behind the update that removes its Sub.every never reaches
// update: the loop resolves it against its timer's cancel when it dequeues
// it. Before, the ticker sent the bare Msg, and a Tick sitting in the
// channel behind a Stop was applied after the Stop.
func TestTeaLoop_TickQueuedBehindStopIsDropped(t *testing.T) {
	msgCh := make(chan any, 8)
	loop := newTeaLoop(msgCh, nil, nil, nil)
	defer loop.subs.stopAll()
	cancel := make(chan struct{})
	queued := teaEveryMsg{msg: "tick", cancel: cancel}
	if got, ok := loop.resolve(queued); !ok || got != "tick" {
		t.Fatalf("a tick of a running timer must resolve to its Msg, got %v %v", got, ok)
	}
	close(cancel) // the update ahead of it in the queue stopped the timer
	if got, ok := loop.resolve(queued); ok {
		t.Fatalf("a tick of a stopped timer reached update: %v", got)
	}
}

// subscribeTopic registers a handler the loop resolves published payloads
// against (T11 / SA-7).
func TestSubManager_TopicHandlerRegistered(t *testing.T) {
	msgCh := make(chan any, 4)
	m := newSubManager(msgCh)
	toMsg := func(p any) any { return p }
	m.update(func(_ any) any {
		return Sub_batch([]any{Sub_subscribeTopic("chat", toMsg), Sub_none()})
	}, nil)
	if m.topicHandler("chat") == nil {
		t.Fatalf("topic handler for chat not registered")
	}
	if m.topicHandler("other") != nil {
		t.Fatalf("unexpected handler for an unsubscribed topic")
	}
	m.update(func(_ any) any { return Sub_none() }, nil)
	if m.topicHandler("chat") != nil {
		t.Fatalf("topic handler survived Sub.none")
	}
}
