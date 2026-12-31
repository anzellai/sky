//go:build !js

package rt

import (
	"testing"
	"time"
)

// Cycle 4 PT — Task-shaped Std.PubSub.publish.
//
// Pins the contract that publish from any goroutine (i.e. NOT from a
// Sky.Live update return) reaches every subscriber on the process's
// active broker, with the same `int` delivery count that runCmd's
// publish arm sees inside the update loop.

// Test_PubSubPublishTask_NoLiveApp — with no Live.app and no TEA loop in
// the process (a Task program), a publish reaches nobody: Ok 0, as for a
// topic nobody subscribes to (#555; it was Err Unavailable).
func Test_PubSubPublishTask_NoLiveApp(t *testing.T) {
	unregisterProcessBroker()
	t.Cleanup(unregisterProcessBroker)
	t.Setenv("SKY_LIVE_BROKER_URL", "")

	for _, task := range []any{PubSub_publish("any-topic", "payload"), PubSub_publishNoEcho("any-topic", "payload")} {
		result := task.(func() any)()
		if !isResultOk(result) || resultOkValue(result).(int) != 0 {
			t.Fatalf("expected Ok 0 with no subscriber in the process, got: %v", result)
		}
	}
}

// With a cross-instance broker configured and no Live.app to publish
// through, the event would never reach the other instances: that stays an
// Err that names the cause, never a silent 0.
func Test_PubSubPublishTask_BrokerUrlWithNoLiveApp(t *testing.T) {
	unregisterProcessBroker()
	t.Cleanup(unregisterProcessBroker)
	t.Setenv("SKY_LIVE_BROKER_URL", "redis://127.0.0.1:1")

	result := PubSub_publish("any-topic", "payload").(func() any)()
	if !isResultErr(result) {
		t.Fatalf("expected Err with a broker URL and no Live.app, got: %v", result)
	}
	// SKY_LIVE_BROKER=inprocess forces in-process delivery: no Err.
	t.Setenv("SKY_LIVE_BROKER", "inprocess")
	if r := PubSub_publish("any-topic", "payload").(func() any)(); !isResultOk(r) {
		t.Fatalf("expected Ok with SKY_LIVE_BROKER=inprocess, got: %v", r)
	}
	t.Setenv("SKY_LIVE_BROKER", "")
	// The Err delivers nothing, so a retry cannot deliver twice.
	msgCh := make(chan any, 4)
	loop := newTeaLoop(msgCh, nil, nil, nil)
	loop.subs.update(func(_ any) any { return Sub_subscribeTopic("any-topic", func(p any) any { return p }) }, nil)
	defer loop.attach()()
	if r := PubSub_publish("any-topic", "payload").(func() any)(); !isResultErr(r) {
		t.Fatalf("expected Err, got: %v", r)
	}
	select {
	case m := <-msgCh:
		t.Fatalf("an Err publish must deliver nothing, the loop got %v", m)
	case <-time.After(200 * time.Millisecond):
	}
}

// #555: a Task-shaped publish reaches a terminal / desktop TEA loop's
// Sub.subscribeTopic subscriber (Sky.Tui, Sky.Cli, Sky.Webview), and a
// detached loop gets nothing more.
func Test_PubSubPublishTask_ReachesTeaLoopSubscriber(t *testing.T) {
	unregisterProcessBroker()
	t.Cleanup(unregisterProcessBroker)
	t.Setenv("SKY_LIVE_BROKER_URL", "")

	msgCh := make(chan any, 4)
	loop := newTeaLoop(msgCh, nil, nil, nil)
	loop.subs.update(func(_ any) any {
		return Sub_subscribeTopic("board", func(p any) any { return "Got:" + AsString(p) })
	}, nil)
	detach := loop.attach()

	result := PubSub_publish("board", "task-1").(func() any)()
	if !isResultOk(result) || resultOkValue(result).(int) != 1 {
		t.Fatalf("expected Ok 1, got: %v", result)
	}
	select {
	case queued := <-msgCh:
		msg, ok := loop.resolve(queued)
		if !ok || msg != "Got:task-1" {
			t.Fatalf("the loop must resolve the payload to its Msg, got %v %v", msg, ok)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("the publish never reached the loop")
	}
	if r := PubSub_publish("other", "x").(func() any)(); resultOkValue(r).(int) != 0 {
		t.Fatalf("a topic the loop does not subscribe to reaches nobody: %v", r)
	}

	detach()
	if r := PubSub_publish("board", "task-2").(func() any)(); resultOkValue(r).(int) != 0 {
		t.Fatalf("a detached loop gets nothing: %v", r)
	}
}

// Test_PubSubPublishTask_NilTopicsField — Live.app registered but its
// topics field is nil (test apps that skip the store.Broker() wiring).
// PubSub_publish returns Ok(0) without panicking — no subscribers
// means zero delivery, which is success, not error.
func Test_PubSubPublishTask_NilTopicsField(t *testing.T) {
	unregisterProcessBroker()
	t.Cleanup(unregisterProcessBroker)

	app := &liveApp{} // .topics intentionally nil
	registerProcessBroker(app)

	taskFn := PubSub_publish("any-topic", "payload").(func() any)
	result := taskFn()

	if !isResultOk(result) {
		t.Fatalf("expected Ok(0), got: %v", result)
	}
	delivered := resultOkValue(result).(int)
	if delivered != 0 {
		t.Fatalf("expected delivery count 0, got %d", delivered)
	}
}

// Test_PubSubPublishTask_DeliversToSubscriber — the happy path. A
// real topicRegistry with one subscriber sees the publish; the
// returned Ok carries delivery count 1.
func Test_PubSubPublishTask_DeliversToSubscriber(t *testing.T) {
	unregisterProcessBroker()
	t.Cleanup(unregisterProcessBroker)

	app := &liveApp{topics: newTopicRegistry(16)}
	registerProcessBroker(app)

	// Subscribe before publishing; otherwise the delivery count
	// is naturally zero (matches in-process broker semantics —
	// publishes to an empty topic are not buffered).
	ch, cancel := app.topics.Subscribe("metrics:request")
	defer cancel()

	taskFn := PubSub_publish("metrics:request", map[string]any{"path": "/healthz"}).(func() any)
	result := taskFn()

	if !isResultOk(result) {
		t.Fatalf("expected Ok, got: %v", result)
	}
	delivered := resultOkValue(result).(int)
	if delivered != 1 {
		t.Fatalf("expected delivery count 1, got %d", delivered)
	}

	// Confirm the subscriber actually received the payload.
	select {
	case ev := <-ch:
		payload, ok := ev.Payload.(map[string]any)
		if !ok {
			t.Fatalf("expected map[string]any payload, got %T (%v)", ev.Payload, ev.Payload)
		}
		if payload["path"] != "/healthz" {
			t.Fatalf("expected path /healthz, got %v", payload["path"])
		}
		if ev.Origin != "" {
			t.Fatalf("expected empty Origin (server-side publish), got %q", ev.Origin)
		}
	default:
		t.Fatal("subscriber did not receive the broadcast")
	}
}

// Test_PubSubPublishTask_ReachesEveryHostApp — a process running two host
// Live apps (two Live.serve starts, v0.27) sees PubSub_publish reach the
// subscribers of BOTH. A topic is a process-wide name; before v0.27 the
// first app took every publish and the second never saw one. A stopped app
// (unregisterProcessBrokerApp, Live.stop) receives nothing more.
//
// Sub-apps (the inline console) never register, so the v0.16.1 PR10-F
// guarantee holds: a sub-app's broker never receives the host's publishes.
func Test_PubSubPublishTask_ReachesEveryHostApp(t *testing.T) {
	unregisterProcessBroker()
	t.Cleanup(unregisterProcessBroker)

	first := &liveApp{topics: newTopicRegistry(16)}
	second := &liveApp{topics: newTopicRegistry(16)}

	registerProcessBroker(first)
	registerProcessBroker(second)
	registerProcessBroker(second) // a second registration is a no-op

	firstCh, firstCancel := first.topics.Subscribe("topic")
	defer firstCancel()
	secondCh, secondCancel := second.topics.Subscribe("topic")
	defer secondCancel()

	result := PubSub_publish("topic", "p").(func() any)()
	if got := resultOkValue(result).(int); got != 2 {
		t.Fatalf("delivery count: got %d, want 2 (one per app)", got)
	}
	for name, ch := range map[string]<-chan SessionEvent{"first": firstCh, "second": secondCh} {
		select {
		case ev := <-ch:
			if ev.Payload != "p" {
				t.Fatalf("%s app: expected payload \"p\", got %v", name, ev.Payload)
			}
		default:
			t.Fatalf("%s app's subscriber did not receive the broadcast", name)
		}
	}

	// The first app stops: only the second one is reached from now on.
	unregisterProcessBrokerApp(first)
	result = PubSub_publish("topic", "q").(func() any)()
	if got := resultOkValue(result).(int); got != 1 {
		t.Fatalf("after stop: delivery count %d, want 1", got)
	}
	select {
	case ev := <-firstCh:
		t.Fatalf("stopped app's subscriber received %v", ev.Payload)
	default:
	}
	select {
	case <-secondCh:
	default:
		t.Fatal("the running app's subscriber did not receive the broadcast")
	}
}

// ────────────────────────────────────────────────────────────────
// Result-shape helpers — SkyResult uses {Tag: int, OkValue, ErrValue}
// with Tag 0=Ok, 1=Err.

func isResultOk(v any) bool {
	r, ok := v.(SkyResult[any, any])
	if !ok {
		return false
	}
	return r.Tag == 0
}

func isResultErr(v any) bool {
	r, ok := v.(SkyResult[any, any])
	if !ok {
		return false
	}
	return r.Tag == 1
}

func resultOkValue(v any) any {
	r := v.(SkyResult[any, any])
	return r.OkValue
}

// #555: on a Sky.Spa backend (`--target web:app`) there is no Live.app; a
// Task-shaped publish (an App.api handler, a server arm's Task) must reach
// the clients its broker streams to, not fail and not vanish.
func Test_PubSubPublishTask_ReachesSpaBackendBroker(t *testing.T) {
	unregisterProcessBroker()
	t.Cleanup(unregisterProcessBroker)
	t.Setenv("SKY_LIVE_BROKER_URL", "")

	b := Spa_newBroker("").(Broker)
	ch, cancel := b.Subscribe("board")
	defer cancel()
	result := PubSub_publish("board", `{"id":1}`).(func() any)()
	if !isResultOk(result) || resultOkValue(result).(int) != 1 {
		t.Fatalf("expected Ok 1 through the Spa broker, got: %v", result)
	}
	select {
	case ev := <-ch:
		if ev.Payload != `{"id":1}` {
			t.Fatalf("payload: %v", ev.Payload)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("the Spa broker's subscriber never got the publish")
	}
}
