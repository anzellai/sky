//go:build !js

package rt

import "sync"

// processBrokers — the host Sky.Live apps running in this process, in start
// order. Each registers itself in liveAppRun / Live.serve after its broker is
// wired, and a stopped app (Live.stop) removes itself.
//
// Std.PubSub.publish has no update-tuple context, so it cannot name an app:
// it publishes to EVERY registered app. A topic is a process-wide name, so a
// job that publishes "orders" reaches the subscribers of every Live app in
// the process that subscribed to it (v0.27: two apps started with Live.serve;
// before, the first app to start took every publish and a second one never
// saw any).
//
// Sub-apps mounted in-process (the inline console at /_sky/console) never
// register: they have their own private broker for their own pub/sub, and
// must not receive the host's publishes (v0.16.1 PR10-F).
var (
	processBrokersMu sync.Mutex
	processBrokers   []*liveApp
)

// registerProcessBroker adds app to the process's publish targets. A second
// call for the same app is a no-op.
func registerProcessBroker(app *liveApp) {
	if app == nil {
		return
	}
	processBrokersMu.Lock()
	defer processBrokersMu.Unlock()
	for _, a := range processBrokers {
		if a == app {
			return
		}
	}
	processBrokers = append(processBrokers, app)
}

// unregisterProcessBrokerApp removes app (Live.stop). Idempotent.
func unregisterProcessBrokerApp(app *liveApp) {
	processBrokersMu.Lock()
	defer processBrokersMu.Unlock()
	for i, a := range processBrokers {
		if a == app {
			processBrokers = append(processBrokers[:i:i], processBrokers[i+1:]...)
			return
		}
	}
}

// unregisterProcessBroker clears every registration. Test helper.
func unregisterProcessBroker() {
	processBrokersMu.Lock()
	processBrokers = nil
	processBrokersMu.Unlock()
	processTopicBrokersMu.Lock()
	processTopicBrokers = nil
	processTopicBrokersMu.Unlock()
}

// processBrokerApps snapshots the registered apps.
func processBrokerApps() []*liveApp {
	processBrokersMu.Lock()
	defer processBrokersMu.Unlock()
	return append([]*liveApp(nil), processBrokers...)
}

// processTopicBrokers — the brokers of Sky.Spa backends in this process
// (Spa_newBroker). A Task-shaped publish reaches the clients each streams
// to, as it reaches a Sky.Live app's sessions (#555).
var (
	processTopicBrokersMu sync.Mutex
	processTopicBrokers   []Broker
)

func registerProcessTopicBroker(b Broker) {
	if b == nil {
		return
	}
	processTopicBrokersMu.Lock()
	defer processTopicBrokersMu.Unlock()
	for _, x := range processTopicBrokers {
		if x == b {
			return
		}
	}
	processTopicBrokers = append(processTopicBrokers, b)
}

func processTopicBrokerList() []Broker {
	processTopicBrokersMu.Lock()
	defer processTopicBrokersMu.Unlock()
	return append([]Broker(nil), processTopicBrokers...)
}

// processLoops — the terminal and desktop TEA loops (Sky.Tui, Sky.Cli,
// Sky.Webview) running in this process (#555). A Task-shaped publish
// reaches each loop's own Sub.subscribeTopic / Sub.subscribeTo subscriber,
// as it reaches a Sky.Live session, so one source behaves the same on
// `--target web` and `--target terminal:tui`.
var (
	processLoopsMu sync.Mutex
	processLoops   []*teaLoop
)

// attach adds the loop to the process's publish targets; the returned
// function removes it (deferred by the loop's run).
func (l *teaLoop) attach() func() {
	processLoopsMu.Lock()
	processLoops = append(processLoops, l)
	processLoopsMu.Unlock()
	return func() {
		processLoopsMu.Lock()
		defer processLoopsMu.Unlock()
		for i, x := range processLoops {
			if x == l {
				processLoops = append(processLoops[:i:i], processLoops[i+1:]...)
				return
			}
		}
	}
}

// publishToLoops queues ev's payload on every attached loop that subscribes
// to topic now, and returns how many it reached. The loop resolves the
// payload against its subscriptions when it dequeues it, as Cmd.publish.
func publishToLoops(topic string, ev SessionEvent) int {
	StackGuard()

	processLoopsMu.Lock()
	loops := append([]*teaLoop(nil), processLoops...)
	processLoopsMu.Unlock()
	n := 0
	for _, l := range loops {
		if l.subs.topicHandler(topic) == nil {
			continue
		}
		n++
		l.inflight.Add(1)
		m := teaTopicMsg{topic: topic, payload: ev.Payload}
		lp := l
		safeGo("PubSub.publish", func() {
			defer lp.effectDone()
			lp.send(m)
		})
	}
	return n
}

// publishToProcessApps publishes ev on every registered app's broker and on
// every attached TEA loop, and returns the total delivery count. ok is false
// only when a cross-instance broker is configured and no Sky.Live app or
// Sky.Spa backend runs here to publish through it: the other instances would
// never see the event. With no app and no loop the count is 0, as for a topic nobody
// subscribes to.
func publishToProcessApps(topic string, ev SessionEvent) (int, bool) {
	apps := processBrokerApps()
	brokers := processTopicBrokerList()
	// Refuse before delivering anything, so a caller that retries the Err
	// does not deliver twice to this process's own subscribers.
	if len(apps) == 0 && len(brokers) == 0 && effectiveBrokerUrl("") != "" && !brokerForcedInProcess() {
		return 0, false
	}
	delivered := publishToLoops(topic, ev)
	seen := map[Broker]bool{}
	for _, b := range brokers {
		if seen[b] {
			continue
		}
		seen[b] = true
		delivered += b.Publish(topic, ev)
	}
	for _, app := range apps {
		if app.topics == nil || seen[app.topics] {
			continue
		}
		seen[app.topics] = true
		delivered += app.Publish(topic, ev)
	}
	return delivered, true
}

// PubSub_publish — Task-shaped publish callable from ANY goroutine.
//
// Sky surface:
//
//	Std.PubSub.publish : String -> any -> Task Error Int
//
// Returns the count of subscribers that received the broadcast: Sky.Live
// sessions and the subscribers of terminal / desktop TEA loops (Sky.Tui,
// Sky.Cli, Sky.Webview) in this process. With none it is 0 (#555).
// Returns Err(Unavailable) only when a cross-instance broker is configured
// and no Live.app or Sky.Spa backend runs in this process to publish
// through it.
//
// Unlike Std.Cmd.publish — which requires an update-return tuple
// and therefore only fires from Sky.Live `update` — PubSub_publish
// works from raw Sky.Http.Server `api` handlers, post-init
// goroutines, scheduled jobs, and any other "I need to broadcast
// state without an update Cmd" context.
//
// Origin is the empty string: server-side publishes are not tied to
// any originating session and therefore have no echo-suppression
// target. (Subscribers' Origin checks against their own sid will
// naturally not match "".)
func PubSub_publish(topicArg, payloadArg any) any {
	spaForgeKernel("PubSub_publish")
	topic := AsString(topicArg)
	return func() any {
		delivered, ok := publishToProcessApps(topic, SessionEvent{
			Payload: payloadArg,
			Origin:  "",
		})
		if !ok {
			return Err[any, any](ErrUnavailable(
				"PubSub.publish: SKY_LIVE_BROKER_URL names a cross-instance broker, and this process runs no Sky.Live app or Sky.Spa backend to publish through it: the other instances would not see the event. Start the app (App.run) in this process, or unset the broker URL for an in-process publish",
			))
		}
		return Ok[any, any](delivered)
	}
}

// PubSub_publishNoEcho — Task-shaped no-echo publish. Sky surface:
//
//	Std.PubSub.publishNoEcho : String -> any -> Task Error Int
//
// Cycle 4 NE / issue #359 — broker sets SkipOrigin = true on the
// outgoing event. For the server-side path the Origin is always ""
// (this function is called outside any Live session's update loop),
// so SkipOrigin is effectively a no-op for the common case — no
// subscriber's ownerSid will match an empty Origin.
//
// The Sky-side surface is still useful for forward-compat with v0.16+
// cross-process broker tiers: a Redis/NATS/Cloud Pub/Sub backend may
// need to advertise the "no-echo" bit on its own protocol level (so
// the receiving node's broker can self-suppress without re-checking
// the local registry). Shipping the surface now means user code that
// migrates from PubSub.publish to PubSub.publishNoEcho doesn't need
// a re-deploy at the v0.15 → v0.16 transition.
func PubSub_publishNoEcho(topicArg, payloadArg any) any {
	spaForgeKernel("PubSub_publishNoEcho")
	topic := AsString(topicArg)
	return func() any {
		delivered, ok := publishToProcessApps(topic, SessionEvent{
			Payload:    payloadArg,
			Origin:     "",
			SkipOrigin: true,
		})
		if !ok {
			return Err[any, any](ErrUnavailable(
				"PubSub.publishNoEcho: SKY_LIVE_BROKER_URL names a cross-instance broker, and this process runs no Sky.Live app or Sky.Spa backend to publish through it: the other instances would not see the event. Start the app (App.run) in this process, or unset the broker URL for an in-process publish",
			))
		}
		return Ok[any, any](delivered)
	}
}
