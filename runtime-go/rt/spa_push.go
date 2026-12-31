//go:build !js

// spa_push.go — Sky.Spa server→client PUSH (SSE) runtime for the auto-split
// backend (docs/skyspa/auto-split.md §16).
//
// The `sky spa-split` generator emits a NATIVE Sky.Http.Server backend that
// runs each effectful `update` branch behind a generated `POST /_rpc/<Msg>`
// endpoint. When the app also uses `Sub.subscribeTopic` / `Cmd.publish`, the
// backend gains a server→client push channel:
//
//   * one process-shared broker (`Spa_newBroker`) — a standalone
//     *topicRegistry (the SAME in-process Broker Sky.Live uses, live_topics.go),
//     constructed directly rather than via the Live.app-registered process
//     broker (PubSub_publish needs a Live.app; a plain backend registers none);
//   * `Spa_interpretPublish(broker, cmd)` — after an RPC handler runs the real
//     effect via the app's own `update`, its returned `Cmd` is fed here; a
//     `Cmd.publish` / `Cmd.publishNoEcho` (including inside a `Cmd.batch`) fans
//     out through the broker. Non-publish Cmds are ignored (the stateless
//     backend has no client to `perform` toward — that is the frontend's job);
//   * `Spa_streamTopic(broker, topic)` — the SSE handler body: subscribe to the
//     topic on the broker and `emit` each published payload as an SSE
//     `data: <json>\n\n` frame over `Sky.Http.Server.Stream`, until the client
//     disconnects. Reuses the server_stream.go writer + serveStreamingResponse
//     head-flush (which now sets SSE-friendly proxy headers for
//     `text/event-stream`).
//
// All three are referenced ONLY from generated backend code (native), so there
// is no `//go:build js` counterpart — a wasm frontend never links them.
//
// Multi-replica: the broker defaults to in-process, exactly like Sky.Live's
// default — a publish on replica A reaches only subscribers connected to A.
// Cross-replica fan-out is the same seam as Sky.Live: a Redis broker
// implementing the Broker interface, selected by SKY_LIVE_BROKER_URL or the URL
// baked in by `sky spa-split --broker <url>` (env overrides the baked arg),
// reconciled by effectiveBrokerUrl in live_redis_broker.go. See
// docs/skyspa/auto-split.md §16.

package rt

import (
	"bytes"
	"encoding/json"
	"strings"
	"time"
)

// spaSSEHeartbeat is how often an idle SSE connection is pinged with a comment
// frame. The ping's purpose is disconnect detection: with no traffic the
// handler would block on the broker channel forever and never notice a gone
// client, leaking one goroutine + one broker subscription per dead connection.
// A failed heartbeat write flips the stream closed and unwinds the loop.
const spaSSEHeartbeat = 15 * time.Second

// spaSSEPad primes proxy buffers that ignore X-Accel-Buffering — the same
// ≥2 KB comment padding Sky.Live's SSE endpoint writes before its hello frame
// (live.go). Sent as the first bytes so an intermediary flushes past its buffer
// threshold before the first real event.
var spaSSEPad = func() string {
	b := make([]byte, 0, 2050)
	b = append(b, ':', ' ')
	for i := 0; i < 2048; i++ {
		b = append(b, '.')
	}
	b = append(b, '\n', '\n')
	return string(b)
}()

// Spa_newBroker constructs the pub/sub broker for the auto-split backend. Sky
// surface (generated backend):
//
//	spaNewBroker : String -> any
//	spaNewBroker = Ffi.kernel "Spa_newBroker"
//	spaBroker = spaNewBroker "<url>"   -- memoised CAF: one broker for the process
//
// Returns a Broker as an opaque `any`. The generated backend holds it as a
// top-level binding, so every RPC handler + the SSE endpoint share the ONE
// broker. `urlArg` is the URL baked in by `sky spa-split --broker <url>` (empty
// string when the flag is absent). It defaults to an in-process *topicRegistry
// (single replica); when a URL resolves through effectiveBrokerUrl — the env
// SKY_LIVE_BROKER_URL if set, else the baked arg — `maybeOverrideBroker`
// upgrades it to the SAME cross-instance Redis broker Sky.Live uses, so a
// publish on replica A reaches an SSE subscriber on replica B, with no session
// store required (the broker is app-scoped, not store-scoped). The env still
// OVERRIDES the baked arg. An undialable URL degrades to in-process (logged),
// and SKY_LIVE_BROKER=inprocess forces local.
func Spa_newBroker(urlArg any) any {
	b := maybeOverrideBroker(newTopicRegistry(0), spaBrokerArgURL(urlArg))
	// A Task-shaped PubSub.publish (a server arm's Task, an App.api
	// handler, a job) reaches the clients this broker streams to, as a
	// Cmd.publish does (#555).
	registerProcessTopicBroker(b)
	return b
}

// spaBrokerArgURL extracts the baked broker URL from the kernel arg. Only a
// real string counts; anything else (e.g. the legacy `()` unit, or a nil) is
// treated as "no baked URL" so the resolver falls back to the env / in-process.
func spaBrokerArgURL(v any) string {
	if s, ok := v.(string); ok {
		return s
	}
	return ""
}

// Spa_interpretPublish interprets an `update`-returned Cmd against the broker,
// firing any publish it carries. Sky surface (generated backend):
//
//	spaInterpretPublish : any -> Cmd msg -> Task Error ()
//	spaInterpretPublish = Ffi.kernel "Spa_interpretPublish"
//
// Returns a `Task Error ()` so the handler forces it (via `Task.andThen`) before
// answering the RPC — the publish is on the wire before the caller's response.
// A nil/foreign broker or a non-Cmd value is a no-op (Ok unit), never a panic.
func Spa_interpretPublish(brokerArg, cmdArg any) any {
	return func() any {
		if broker, ok := brokerArg.(Broker); ok {
			spaInterpretCmd(broker, cmdArg)
		}
		return Ok[any, any](skyUnit())
	}
}

// spaInterpretCmd walks a Cmd value (the `cmdT` the runtime builds) and fans
// each publish through the broker. Handles `Cmd.batch` by recursing. Fields of
// `cmdT` are unexported, which is why this interpreter lives in package rt.
func spaInterpretCmd(broker Broker, cmdArg any) {
	StackGuard()
	cmd, ok := cmdArg.(cmdT)
	if !ok {
		return
	}
	switch cmd.kind {
	case "batch":
		for _, c := range cmd.batch {
			spaInterpretCmd(broker, c)
		}
	case "publish":
		broker.Publish(cmd.topic, SessionEvent{Payload: cmd.payload, Origin: ""})
	case "publishNoEcho":
		// No originating session on a stateless backend (Origin ""), so
		// SkipOrigin has no self to suppress; it rides through for forward-compat
		// with a cross-process broker tier that advertises the bit.
		broker.Publish(cmd.topic, SessionEvent{Payload: cmd.payload, Origin: "", SkipOrigin: true})
	}
	// Any other kind (none / perform / …) is intentionally ignored — a stateless
	// push backend delivers publishes, not client-side effects.
}

// Spa_streamTopic is the SSE handler body for `GET /_sky/sub?topic=<topic>`.
// Sky surface (generated backend):
//
//	spaStreamTopic : any -> String -> (StreamWriter -> Task Error ())
//	spaStreamTopic = Ffi.kernel "Spa_streamTopic"
//	subHandler req =
//	    Stream.stream "text/event-stream"
//	        (spaStreamTopic spaBroker (Maybe.withDefault "" (Server.queryParam "topic" req)))
//
// Called with (broker, topic) it returns the `StreamWriter -> Task Error ()`
// closure `Sky.Http.Server.Stream.stream` invokes: subscribe to `topic`, prime
// the proxy pad, then loop emitting each published payload as an SSE
// `data: <json>\n\n` frame until the client disconnects (a failed write) — then
// cancel the subscription and finish.
func Spa_streamTopic(brokerArg, topicArg any) any {
	return spaStreamTopicWith(brokerArg, topicArg, nil)
}

// Spa_streamTopicSigned — `Spa_streamTopicSigned : any -> String -> Sub msg ->
// (List msg -> List String) -> Request -> (StreamWriter -> Task Error ())`
// (v0.33.0 P3, docs/skyspa/auto-split.md §30). Spa_streamTopic, plus the tags
// of the signed values the client's arms store from each pushed Msg: the
// backend builds the Msg the client will build (the app's own
// `subscriptions` leaf for the topic, on the payload as the browser decodes
// it), asks the generated tag function for its entries, and sends the tags
// in the frame's `id:` line. A pushed tag is bound to the signed session (or
// to no session), never to a page (the stream has no page token), and
// carries the push version: the check accepts it as "the server sent this
// value to this session", with no version check.
func Spa_streamTopicSigned(brokerArg, topicArg, subArg, tagFn, req any) any {
	topic := AsString(topicArg)
	sub, _ := subArg.(subT)
	toMsg, ok := subTopicToMsg(sub, topic)
	keys := currentSpaTrustKeys()
	r, rok := asSkyRequest(req)
	if !ok || keys == nil || !rok {
		return spaStreamTopicWith(brokerArg, topicArg, nil)
	}
	sid, _ := spaRequestSid(r.Cookies)
	return spaStreamTopicWith(brokerArg, topicArg, func(data []byte) string {
		return spaPushTags(keys, sid, topic, toMsg, tagFn, data)
	})
}

// subTopicToMsg is the decoder of the Sub leaf that subscribes to topic, as
// the client picks it (collectTopics in live_wasm.go: the last leaf wins, the
// decoder keeps its payload-kind tag).
func subTopicToMsg(s subT, topic string) (any, bool) {
	StackGuard()
	var found any
	var walk func(s subT)
	walk = func(s subT) {
		StackGuard()
		switch s.kind {
		case "subscribeTopic":
			if s.topic == topic && topic != "" {
				found = TypedTopicDecoder(s.payloadKind, s.toMsg)
			}
		case "batch":
			for _, c := range s.batch {
				if cs, ok := c.(subT); ok {
					walk(cs)
				}
			}
		}
	}
	walk(s)
	return found, found != nil
}

// spaPushTags is the `id:` value of one pushed frame: the tags of what the
// client's arms store from the Msg the payload makes, "" when none.
func spaPushTags(keys *spaTrustKeys, sid, topic string, leaf any, tagFn any, data []byte) (out string) {
	defer func() {
		if r := recover(); r != nil {
			out = ""
		}
	}()
	msg, derr := decodeTopicPayload(topic, leaf, spaPushPayload(data))
	if derr != nil {
		return ""
	}
	entries := parseSpaIssueEntries(sky_call(tagFn, []any{msg}))
	tags := make([]string, 0, len(entries))
	for _, e := range entries {
		mac := keys.tag(sid, [16]byte{}, e.id, spaPushVersion, e.root)
		tags = append(tags, spaTagEntry{id: e.id, version: spaPushVersion, mac: mac}.String())
	}
	return strings.Join(tags, ",")
}

// spaPushPayload decodes a frame's JSON the way the browser does
// (spaDecodeSSEData in live_wasm.go): an integral number is an Int, an
// object a map, an array a list, null nothing.
func spaPushPayload(data []byte) any {
	dec := json.NewDecoder(bytes.NewReader(data))
	dec.UseNumber()
	var v any
	if err := dec.Decode(&v); err != nil {
		return string(data)
	}
	return spaPushValue(v)
}

func spaPushValue(v any) any {
	StackGuard()
	switch x := v.(type) {
	case json.Number:
		f, err := x.Float64()
		if err != nil {
			return x.String()
		}
		if f == float64(int(f)) {
			return int(f)
		}
		return f
	case []any:
		for i := range x {
			x[i] = spaPushValue(x[i])
		}
		return x
	case map[string]any:
		for k := range x {
			x[k] = spaPushValue(x[k])
		}
		return x
	}
	return v
}

func spaStreamTopicWith(brokerArg, topicArg any, tagger func(data []byte) string) any {
	return func(writerArg any) any {
		return func() any {
			StackGuard()
			broker, ok := brokerArg.(Broker)
			if !ok {
				return Err[any, any](ErrUnavailable("Sky.Spa topic stream: no pub/sub broker is configured for the SSE endpoint"))
			}
			topic := AsString(topicArg)
			sh := lookupServerStream(spaStreamWriterID(writerArg))
			if sh == nil {
				// The stream head was never registered (writer resolved to no
				// live handle) — nothing to write to.
				return Ok[any, any](skyUnit())
			}
			ch, cancel := broker.Subscribe(topic)
			defer cancel()

			// Prime proxy buffers before the first event.
			if !spaSSEWrite(sh, spaSSEPad) {
				return Ok[any, any](skyUnit())
			}

			ping := time.NewTicker(spaSSEHeartbeat)
			defer ping.Stop()
			for {
				select {
				case ev, open := <-ch:
					if !open {
						return Ok[any, any](skyUnit())
					}
					data, err := json.Marshal(stackShallow(ev.Payload))
					if err != nil {
						// A payload that will not marshal is skipped rather than
						// killing the stream — the next publish supersedes it.
						continue
					}
					frame := "data: " + string(data) + "\n\n"
					if tagger != nil {
						// Always an `id:` line, so a frame with no tags
						// clears the last one the browser holds.
						frame = "id: " + tagger(data) + "\n" + frame
					}
					if !spaSSEWrite(sh, frame) {
						return Ok[any, any](skyUnit()) // client gone
					}
				case <-ping.C:
					if !spaSSEWrite(sh, ": ping\n\n") {
						return Ok[any, any](skyUnit()) // client gone
					}
				}
			}
		}
	}
}

// spaStreamWriterID extracts the runtime stream id from the StreamWriter value
// serveStreamingResponse hands the handler. It arrives as the single-field
// SkyADT `StreamWriter Int` (server_stream.go), but tolerate a bare int too.
func spaStreamWriterID(writerArg any) int64 {
	if adt, ok := writerArg.(SkyADT); ok && len(adt.Fields) > 0 {
		return asInt64(adt.Fields[0])
	}
	return asInt64(writerArg)
}

// spaSSEWrite writes one frame to the stream handle + flushes, mirroring
// ServerStream_emit's write path (server_stream.go) but callable directly from
// the subscribe loop. Returns false once the client is gone (write error) or
// the stream is closed, so the caller unwinds and cancels its subscription.
func spaSSEWrite(sh *serverStreamHandle, frame string) bool {
	sh.mu.Lock()
	defer sh.mu.Unlock()
	if sh.closed.Load() {
		return false
	}
	sh.headerSent.Store(true)
	if _, err := sh.w.Write([]byte(frame)); err != nil {
		sh.closed.Store(true)
		return false
	}
	sh.flusher.Flush()
	return true
}

// Spa_subAllowsTopic reports whether a Sub value subscribes to `topic`. Sky
// surface (generated backend):
//
//	spaSubAllowsTopic_ : any -> String -> Bool
//	spaSubAllowsTopic_ = Ffi.kernel "Spa_subAllowsTopic"
//
// It is the authorisation check of `GET /_sky/sub?topic=<t>`. The generated
// handler rebuilds the model the app would hold for this visitor (its `init`,
// the `withRequest` seed, and every session field from the VERIFIED `sky_sid`
// cookie — never from the query string or a body), runs the app's own
// `subscriptions` on it, and streams `topic` only when this returns True.
// Anything else answers 403. So a per-user topic ("user:42") streams only to
// the visitor whose verified session makes `subscriptions` name it.
//
// Fail closed: an empty topic, a non-Sub value and Sub.none authorise
// nothing. Topics are compared exactly, as the broker matches them.
func Spa_subAllowsTopic(subArg, topicArg any) bool {
	topic, ok := topicArg.(string)
	if !ok || topic == "" {
		return false
	}
	sub, ok := subArg.(subT)
	if !ok {
		return false
	}
	return subNamesTopic(sub, topic)
}

func subNamesTopic(s subT, topic string) bool {
	StackGuard()
	switch s.kind {
	case "subscribeTopic":
		return s.topic == topic
	case "batch":
		for _, c := range s.batch {
			if cs, ok := c.(subT); ok && subNamesTopic(cs, topic) {
				return true
			}
		}
	}
	return false
}
