package rt

import (
	"sync/atomic"
	"testing"
	"time"

	"sky-app/rt/telemetry"
)

// #485: a Time.every ticker that is still dispatching writes the default
// telemetry store (ObserveMsgLog -> telemetry.Default()) while another
// goroutine calls telemetry.ResetDefault. ResetDefault used to overwrite the
// store's sync.Once and pointer with plain writes, a data race `go test
// -race` reports. A test's cleanup calls ResetDefault, and a ticker that an
// earlier test left running is that other goroutine.
//
// The test starts a real Sub.every registration (setupSubscriptions, the
// production path), waits for one tick to dispatch, and then resets the
// store while the ticker keeps running. Under -race it failed before the fix.
// It also checks the other half of the fix: stopTimeEveryForTest stops the
// ticker and waits for its goroutine, so no tick runs after it returns.
func TestTimeEveryTickRacesNoTelemetryReset(t *testing.T) {
	var ticks atomic.Int64
	app := &liveApp{
		update: func(msg, model any) any {
			ticks.Add(1)
			return SkyTuple2{V0: model, V1: cmdT{kind: "none"}}
		},
		view:          func(model any) any { return velement("div", nil, nil) },
		subscriptions: func(model any) any { return Sub_every(1, "Tick") },
	}
	sess := &liveSession{
		sid: "every-telemetry-reset", model: 0, handlers: map[string]any{},
		sseCh: make(chan sseFrame, 64), cancelSub: make(chan struct{}), done: make(chan struct{}),
	}
	go func() {
		for range sess.sseCh {
		}
	}()
	sess.mu.Lock()
	app.setupSubscriptions(sess)
	sess.mu.Unlock()
	stopped := false
	t.Cleanup(func() {
		if !stopped {
			stopTimeEveryForTest(t, app, sess)
		}
	})

	deadline := time.Now().Add(5 * time.Second)
	for ticks.Load() < 1 && time.Now().Before(deadline) {
		time.Sleep(time.Millisecond)
	}
	if ticks.Load() < 1 {
		t.Fatal("the Sub.every tick never dispatched")
	}

	// Reset while the ticker keeps writing the store.
	start := ticks.Load()
	for i := 0; i < 50 || ticks.Load() < start+3; i++ {
		telemetry.ResetDefault()
		time.Sleep(time.Millisecond)
		if time.Now().After(deadline) {
			break
		}
	}
	if ticks.Load() < start+3 {
		t.Fatalf("the ticker stopped dispatching during the resets (%d ticks)", ticks.Load())
	}

	stopTimeEveryForTest(t, app, sess)
	stopped = true
	after := ticks.Load()
	time.Sleep(20 * time.Millisecond)
	if got := ticks.Load(); got != after {
		t.Fatalf("a tick dispatched after stopTimeEveryForTest returned (%d -> %d)", after, got)
	}
	telemetry.ResetDefault()
}

// stopTimeEveryForTest ends the session (markDone closes `done`, which every
// Sub.every timer of it selects on) and waits until every Sub.every
// goroutine of the app has returned, so no tick of this test dispatches
// after it (#485). A test that starts a ticker calls it from t.Cleanup.
func stopTimeEveryForTest(t *testing.T, app *liveApp, sess *liveSession) {
	t.Helper()
	sess.markDone()
	exited := make(chan struct{})
	go func() {
		app.everyWG.Wait()
		close(exited)
	}()
	select {
	case <-exited:
	case <-time.After(5 * time.Second):
		t.Fatal("a Sub.every goroutine did not return within 5s of markDone")
	}
}

// stopEveryOnCleanup stops, at the end of the test, the Sub.every timers of
// the session `sid` that a request of the test created in app.store, and
// waits for their goroutines (#485).
func stopEveryOnCleanup(t *testing.T, app *liveApp, sid string) {
	t.Helper()
	t.Cleanup(func() {
		if sess, ok := app.store.Get(sid); ok && sess != nil {
			stopTimeEveryForTest(t, app, sess)
		}
	})
}
