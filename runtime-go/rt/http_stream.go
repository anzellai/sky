//go:build !js

// http_stream.go — Sky.Core.Http.Stream streaming HTTP response runtime
// (Cycle 4 HS).
//
// Lets Sky code read an HTTP response body incrementally as bytes
// arrive — each chunk surfacing as a Msg via a `Sub` subscription
// (mirrors the shape of `Time.every` / `Sub.subscribeTopic`).
//
// Architecture parallel: Cycle 3 P46-P48 pub/sub. The shape is:
//
//   Sky side:               Runtime side:
//   ─────────               ─────────────
//   Http.Stream.open req → HttpStream_open: kick off http.Request,
//                          create per-session *streamHandle, spool
//                          goroutine on body.Read → ch.
//
//   Http.Stream.chunks sid → Sub.subscribeStream sid toMsg leaf.
//                          setupSubscriptions opens a drain goroutine
//                          that reads ch + dispatches msgs through
//                          app.dispatch (same path Cmd.perform takes).
//
//   Http.Stream.close sid → HttpStream_close: close body, set closed
//                          flag, unregister from session map. Idempotent.
//
// Concurrency contract:
//
//   - Per-session registry. *streamHandle lives on liveSession.streams
//     (a map[int64]*streamHandle), guarded by liveSession.streamsMu.
//     Cleanup is local to the session — markDone walks every stream
//     and closes it (matching the pub/sub markDone pattern).
//
//   - Bounded channel (cap 16) per stream; spool goroutine drops via
//     default: if the consumer can't keep up. A 30s consumer-timeout
//     abandons the stream if the dispatch loop is wedged.
//
//   - 4096-byte read buffer; chunks emit as SkyString (UTF-8 text).
//     Bytes overload deferred to a future kernel signature.
//
//   - Header timeout (30s, mirrors Http.request). NO body timeout —
//     LLM streams may legitimately run for minutes; the per-stream
//     consumer-stall timeout is the upper bound, not the request
//     duration.
//
// Locked defaults (from the proposal, all five preserved):
//
//   1. String chunks (UTF-8 text).
//   2. Per-session registry (NOT global).
//   3. Drain rate: up to 8 events per drain pass per stream — enforced
//      in the subscriber loop; not env-tunable in v0.15.x.
//   4. Header timeout 30s; no body timeout.
//   5. StreamId is `type StreamId = StreamId Int` (single-constructor ADT).

package rt

import (
	"context"
	"fmt"
	"io"
	"net/http"
	"os"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

// ═════════════════════════════════════════════════════════════════════
// Per-stream constants (locked defaults — NOT env-tunable in v0.15.x)
// ═════════════════════════════════════════════════════════════════════

const (
	// streamChanBuffer — bounded channel capacity per stream. The
	// spool goroutine drops via `default:` if the drain consumer
	// falls this far behind. Chosen to match SKY_LIVE_SSE_BUFFER's
	// default so the broadcast + stream paths have symmetric
	// backpressure semantics.
	streamChanBuffer = 16

	// streamReadBuffer — bytes per body.Read call. 4 KiB matches
	// the kernel's default page size; SSE chunks from typical
	// upstream LLM APIs run smaller (one delta token = ~30-100 B).
	streamReadBuffer = 4096

	// streamConsumerTimeout — if the spool goroutine cannot push an
	// event onto the channel within this window (channel full +
	// consumer wedged), it logs + abandons the stream. Bounds the
	// runaway-goroutine class — a session whose subscriber loop has
	// crashed must not pin its body connection forever.
	streamConsumerTimeout = 30 * time.Second

	// streamDrainBatchMax — locked default #3. Up to N events per
	// drain pass per stream. Caps the dispatch + render burst per
	// subscriber iteration so one fast stream can't starve the
	// session's other Subs.
	streamDrainBatchMax = 8
)

// streamHeaderTimeout — the default first-header wait of Http.Stream.open
// (DNS + connect + TLS + response headers) for a request record with no
// `timeout` field. A request built with Http.defaultRequest carries its own
// (`timeout`, 30000 ms; Http.withTimeout), which is used instead
// (streamHeaderWait). The body is never timed by it: long-lived streams are
// the use case. A var so a test can scale it down.
var streamHeaderTimeout = 30 * time.Second

// ═════════════════════════════════════════════════════════════════════
// streamEvent — the value that flows from the spool goroutine to the
// drain goroutine (which dispatches it through the user's toMsg
// decoder as a ChunkEvent ADT value).
// ═════════════════════════════════════════════════════════════════════

type streamEventKind int

const (
	streamChunkEv streamEventKind = iota
	streamDoneEv
	streamErrEv
)

type streamEvent struct {
	kind streamEventKind
	data string // streamChunkEv only — UTF-8 chunk text
	err  any    // streamErrEv only — Sky-shaped Error ADT (from ErrNetwork/etc.)
}

// ═════════════════════════════════════════════════════════════════════
// streamHandle — one live HTTP-streaming response.
// ═════════════════════════════════════════════════════════════════════

// streamHandle owns one open HTTP body + its spool goroutine. The
// drain side reads `ch` via the session's subscriber loop. closed
// is a one-way flag — Close marks it true under closeOnce so a
// concurrent body-EOF and an explicit Http.Stream.close don't both
// race to close ch / body.
type streamHandle struct {
	id   int64
	body io.ReadCloser
	// cancel ends the request's context (HttpStream_open); Close calls it.
	// nil for a handle built without a request (tests).
	cancel context.CancelFunc
	ch     chan streamEvent

	// closed — set true the first time Close fires (idempotent via
	// closeOnce). Read by the spool goroutine on a non-blocking-send
	// timeout so it can decide whether to drop or abandon.
	closed atomic.Bool

	// done — closed by Close exactly once; the spool goroutine
	// selects on it as a teardown signal so a sleeper inside the
	// channel-push timeout exits promptly.
	done chan struct{}

	// lastActivityNano — unix-nano of the last sign of life (registration
	// or a delivered chunk/done/err event). Read ONLY by the sessionless
	// reaper (sessionless_reaper.go) to decide whether an OPEN sessionless
	// handle has gone silent past the idle TTL. atomic because the spool
	// goroutine writes it while the reaper goroutine reads it.
	lastActivityNano atomic.Int64

	closeOnce sync.Once
}

func (sh *streamHandle) touch()                      { sh.lastActivityNano.Store(time.Now().UnixNano()) }
func (sh *streamHandle) lastActivityUnixNano() int64 { return sh.lastActivityNano.Load() }

// ═════════════════════════════════════════════════════════════════════
// Per-session registry helpers
// ═════════════════════════════════════════════════════════════════════

// sessionlessStreams — fallback registry for streams opened OUTSIDE
// a live session (plain Sky.Http.Server handlers, direct-Task
// callers, tests). Without this, `Http.Stream.close` /
// `Http.Stream.forEachChunk` can't recover the handle from the
// returned StreamId (the per-session map is unreachable).
//
// Driving use case: the synchronous-relay shape (#373) — an HTTP
// handler opens an upstream stream + forEachChunk-drains it
// chunk-for-chunk back to its own client. The handler goroutine
// has NO live session, so the open path needs a global home for
// the handle.
//
// Lifetime: entries are removed on explicit Close / forEachChunk
// exit. A handler that drops the StreamId without closing leaks
// one entry forever (mirrors the Sky-side promise that close is
// the caller's responsibility outside session-managed flows).
var sessionlessStreams sync.Map // map[int64]*streamHandle

// nextStreamID — assigns a fresh non-zero stream id. We skip 0 so a
// zero-valued StreamId (uninitialised model field) can't accidentally
// resolve to a real stream.
func nextStreamID() int64 {
	// A random 62-bit id (process_handle_id.go): an id from an earlier
	// boot, another replica or a guess names nothing.
	return newHandleID()
}

// registerStream attaches a handle to the session map under
// sess.streamsMu. Called from HttpStream_open under the current-session
// resolution path. Pulled out into a helper so the lock discipline
// stays in one place.
//
// sess MAY be nil (HttpStream_open invoked outside a live session
// — direct-Task callers, Sky.Http.Server handler goroutines, tests).
// In that case the handle goes into the process-global
// sessionlessStreams map so close / forEachChunk can still find it
// by id. markDone never reaches it; the caller owns the lifecycle.
func registerStream(sess *liveSession, sh *streamHandle) {
	if sess == nil {
		sh.touch()
		sessionlessStreams.Store(sh.id, sh)
		// A sessionless handle has no markDone to reclaim it; the reaper is
		// its only backstop against an abandoned open stream (hung upstream,
		// handler goroutine that never drains). Start it on first use.
		ensureSessionlessReaper()
		return
	}
	sess.streamsMu.Lock()
	if sess.streams == nil {
		sess.streams = map[int64]*streamHandle{}
	}
	sess.streams[sh.id] = sh
	sess.streamsMu.Unlock()
}

// unregisterStream removes the handle from the session map. Safe to
// call with sess==nil OR with an id that's no longer present (the
// idempotent close path on a session whose markDone already swept).
func unregisterStream(sess *liveSession, id int64) {
	if sess == nil {
		sessionlessStreams.Delete(id)
		return
	}
	sess.streamsMu.Lock()
	delete(sess.streams, id)
	sess.streamsMu.Unlock()
}

// lookupStream resolves an id back to its *streamHandle. Returns
// nil if the id was never registered OR the stream was already
// closed + unregistered. Called by:
//
//   - HttpStream_close to find the handle to close.
//   - HttpStream_forEachChunk to find the handle to drain.
//   - setupSubscriptions / drainStreamSub to find the handle whose
//     channel a subscriber should read from.
//
// Resolution order: session-scoped map first (covers Sky.Live);
// falls back to the process-global sessionlessStreams map for
// handler-goroutine / direct-Task callers (covers
// Sky.Http.Server + tests).
func lookupStream(sess *liveSession, id int64) *streamHandle {
	if sess != nil {
		sess.streamsMu.Lock()
		sh := sess.streams[id]
		sess.streamsMu.Unlock()
		// No sessionless fallback inside a session: a session reaches only
		// its own handles (process_handle_owner.go).
		return sh
	}
	if v, ok := sessionlessStreams.Load(id); ok {
		return v.(*streamHandle)
	}
	return nil
}

// closeAllStreams walks every active stream on the session, closes
// it, and clears the map. Called from markDone (session terminal
// teardown — TTL eviction / Delete). Returns the count of streams
// it closed so markDone can log a summary line. Idempotent — a
// session whose streams are already swept returns 0.
func closeAllStreams(sess *liveSession) int {
	if sess == nil {
		return 0
	}
	sess.streamsMu.Lock()
	handles := make([]*streamHandle, 0, len(sess.streams))
	for _, sh := range sess.streams {
		if sh != nil {
			handles = append(handles, sh)
		}
	}
	sess.streams = nil
	sess.streamsMu.Unlock()

	for _, sh := range handles {
		sh.Close()
	}
	return len(handles)
}

// ═════════════════════════════════════════════════════════════════════
// streamHandle methods
// ═════════════════════════════════════════════════════════════════════

// Close marks the handle closed, closes the response body, and
// signals the spool goroutine to exit. Idempotent — both
// HttpStream_close from Sky code AND the spool goroutine's
// body-EOF path call it.
//
// We deliberately DO NOT close ch — the drain goroutine selects on
// the handle's `done` channel for teardown; closing ch would race
// with an in-flight spool push and panic (send-on-closed-channel
// is a Go runtime panic, NOT a recoverable). Leaving ch alive +
// signalling teardown via `done` mirrors the pub/sub Broker pattern.
func (sh *streamHandle) Close() {
	StackGuard()
	sh.closeOnce.Do(func() {
		StackGuard()
		sh.closed.Store(true)
		if sh.body != nil {
			_ = sh.body.Close()
		}
		if sh.cancel != nil {
			sh.cancel()
		}
		close(sh.done)
	})
}

// IsClosed reports whether Close has fired. Used by:
//
//   - The spool goroutine to short-circuit a partial-read after
//     explicit close.
//   - The drain goroutine to drop straggler events whose stream
//     was already torn down.
func (sh *streamHandle) IsClosed() bool {
	return sh.closed.Load()
}

// streamDebugEnabled — true when SKY_STREAM_DEBUG=1, printing per-event
// timing on the spool + drain paths. Useful for diagnosing latency when the
// dispatch loop falls behind the upstream's chunk cadence. Off by default —
// adds two stderr lines per chunk when on.
//
// READS ON EVERY CALL, deliberately. This was a package-level
// `var streamDebug = os.Getenv("SKY_STREAM_DEBUG") == "1"`, which Go evaluates
// before any `init()` in the package — including `dotenv.go`'s, which is what
// loads `.env`. So `SKY_STREAM_DEBUG=1` in a `.env` did nothing, permanently
// and silently, and being a `bool` rather than a lookup it could not even be
// re-read later.
//
// The `onEnvPrefixChange` hook that rescues `logThreshold` / `logJSON`
// (rt.go:1215) would have worked here too, and is the established local
// pattern — but it fires only from `SetEnvPrefix` / `SetSkyDefault`, i.e. only
// because generated `init()` code happens to always call one of them. Reading
// on demand needs no such coincidence, cannot go stale, and is race-free
// without an atomic (this is read from the spool and drain goroutines).
//
// The cost is one `os.Getenv` per chunk on a path that is doing a 4 KiB
// network read either side of it, which is not a cost.
func streamDebugEnabled() bool { return os.Getenv("SKY_STREAM_DEBUG") == "1" }

// runSpool reads from body in streamReadBuffer-sized chunks and
// pushes streamEvents onto ch. Exits on:
//
//   - body.Read EOF — push streamDoneEv (best-effort; dropped if
//     the channel is full + consumer wedged AND streamConsumerTimeout
//     elapses).
//   - body.Read error — push streamErrEv with the Sky-shaped error
//     wrapped as ErrNetwork.
//   - explicit Close() (sh.done fires) — exit silently; the
//     consumer-facing Done event isn't sent because the caller asked
//     to stop.
//
// Lifecycle: started by HttpStream_open after the response headers
// arrive. One goroutine per active stream.
func (sh *streamHandle) runSpool() {
	defer func() {
		// Defensive recover: a malformed http.Response.Body could
		// panic during Close inside a deferred call; we don't want
		// a spool panic to take down the whole runtime. The error
		// goes to stderr (mirrors the pub/sub decoder-panic path)
		// and the stream is marked closed.
		if r := recover(); r != nil {
			fmt.Printf("[sky.stream] spool panic on stream %d: %v\n", sh.id, stackShallow(r))
			sh.Close()
		}
	}()

	buf := make([]byte, streamReadBuffer)
	startNs := time.Now()
	for {
		if sh.IsClosed() {
			return
		}
		n, err := sh.body.Read(buf)
		if streamDebugEnabled() {
			fmt.Fprintf(os.Stderr, "[sky.stream/%d] %dms Read n=%d err=%v\n",
				sh.id, time.Since(startNs).Milliseconds(), n, err)
		}
		if n > 0 {
			chunk := string(buf[:n])
			deliveredAt := time.Now()
			if !sh.deliver(streamEvent{kind: streamChunkEv, data: chunk}) {
				// Consumer-stall timeout fired; abandon the stream.
				sh.Close()
				return
			}
			if streamDebugEnabled() {
				fmt.Fprintf(os.Stderr, "[sky.stream/%d] %dms delivered chunk (took %dms)\n",
					sh.id, time.Since(startNs).Milliseconds(), time.Since(deliveredAt).Milliseconds())
			}
		}
		if err == io.EOF {
			doneAt := time.Now()
			sh.deliver(streamEvent{kind: streamDoneEv})
			if streamDebugEnabled() {
				fmt.Fprintf(os.Stderr, "[sky.stream/%d] %dms delivered Done (took %dms)\n",
					sh.id, time.Since(startNs).Milliseconds(), time.Since(doneAt).Milliseconds())
			}
			// Close on clean EOF. The doc on Close (above) says the spool's
			// body-EOF path calls it, and the error path below does — but this
			// common EOF path used to return WITHOUT closing, leaving the
			// response body open and its net/http transport goroutine + socket
			// alive until session teardown (or forever for a sessionless
			// stream whose consumer never drains). Close is idempotent, so a
			// later HttpStream_close / forEachChunk defer is a safe no-op.
			sh.Close()
			return
		}
		if err != nil {
			// Network read error. Surface to Sky as ErrNetwork; the
			// consumer dispatches Errored Error and decides what to do.
			sh.deliver(streamEvent{kind: streamErrEv, err: ErrNetwork("http.stream read: " + redactURLError(err, ""))})
			sh.Close()
			return
		}
	}
}

// deliver pushes one event onto sh.ch with the consumer-stall
// timeout. Returns true if the event landed (or sh was closed
// mid-push — at which point the caller should exit too); false if
// the consumer stalled past streamConsumerTimeout. False is the
// signal to the spool goroutine to abandon.
func (sh *streamHandle) deliver(ev streamEvent) bool {
	// A delivered event is a sign of life — reset the idle clock the
	// sessionless reaper watches.
	sh.touch()
	// Fast path: channel has capacity — non-blocking send.
	select {
	case sh.ch <- ev:
		return true
	default:
	}
	// Slow path: channel full. Wait up to streamConsumerTimeout for
	// the consumer to drain, OR for an explicit Close.
	t := time.NewTimer(streamConsumerTimeout)
	defer t.Stop()
	select {
	case sh.ch <- ev:
		return true
	case <-sh.done:
		// Close fired mid-push; treat as delivered so the caller
		// exits cleanly without flagging a stall.
		return true
	case <-t.C:
		fmt.Printf("[sky.stream] consumer stall on stream %d (event kind=%d dropped after %s)\n",
			sh.id, ev.kind, streamConsumerTimeout)
		return false
	}
}

// ═════════════════════════════════════════════════════════════════════
// HTTP client for streaming (deliberately NOT skyHttpClient)
// ═════════════════════════════════════════════════════════════════════

// streamHttpClient — purpose-built client for streaming. Distinguished
// from skyHttpClient by `Timeout: 0` — the whole-request deadline
// would cap a long-lived stream (LLM completions routinely run 30s+).
// The header-stage timeout is per request (streamHeaderWait, armed in
// HttpStream_open), not on this shared Transport. Built ONCE on first use.
var streamHTTPClientOnce = sync.OnceValue(newStreamHttpClient)

// streamTimer is the part of *time.Timer the first-header wait uses.
type streamTimer interface{ Stop() bool }

// streamHeaderAfterFunc starts the first-header timer. A test replaces it to
// make Stop return false while the callback is still pending, the window in
// which the timer has fired but has not yet cancelled the request.
var streamHeaderAfterFunc = func(d time.Duration, f func()) streamTimer { StackGuard(); return time.AfterFunc(d, f) }

func streamHTTPClient() *http.Client { StackGuard(); return streamHTTPClientOnce() }

func newStreamHttpClient() *http.Client {
	// Connections from skyDialer, redirects through skyCheckRedirect
	// (http_egress.go), as every outbound client.
	tr := newSkyEgressTransport(func(t *http.Transport) {
		t.Proxy = http.ProxyFromEnvironment
		// No ResponseHeaderTimeout here: the first-header wait is the
		// request's own (streamHeaderWait), armed per open.
		// DisableKeepAlives: prevents the chunked-transfer EOF
		// from being deferred to keep-alive idle timeout. Without
		// this, Go's http.Transport may hold the body Reader
		// open after the upstream closes the chunked stream
		// because the underlying TCP conn is being recycled into
		// the keep-alive pool — body.Read blocks for the conn's
		// idle timeout (~30 s with default settings) instead of
		// returning io.EOF immediately on server close.
		//
		// Streaming responses are one-shot by definition; reusing
		// the conn buys us nothing and costs us EOF latency.
		t.DisableKeepAlives = true
	})
	return newSkyClient(skyClientOptions{
		Timeout:   0, // NO whole-request timeout — body may stream for minutes
		Transport: tr,
	})
}

// ═════════════════════════════════════════════════════════════════════
// Sky-facing kernel entries
// ═════════════════════════════════════════════════════════════════════

// HttpStream_open implements:
//
//	Sky.Core.Http.Stream.open : HttpRequest -> Task Error Int
//
// The Sky-side wrapper wraps the returned Int in `StreamId Int`.
//
// Builds the *http.Request from the Sky record (method / url / body /
// headers — same shape Http_request reads), kicks off the request
// (header-stage only), registers the *streamHandle on the current
// session, starts the spool goroutine, and returns the stream id.
//
// Returns a Task — Sky's effect boundary requires Task for every
// observable side-effect. The Task is the standard `func() any`
// shape; on success returns Ok[any, any](int64), on failure
// Err[any, any](ErrNetwork(...)).
func HttpStream_open(reqArg any) any {
	method := strings.ToUpper(fmt.Sprintf("%v", stackShallow(recordField(reqArg, "Method", "method"))))
	if method == "" {
		method = "GET"
	}
	url := fmt.Sprintf("%v", stackShallow(recordField(reqArg, "Url", "url")))
	body := fmt.Sprintf("%v", stackShallow(recordField(reqArg, "Body", "body")))
	headers := recordField(reqArg, "Headers", "headers")
	minRemainingMs := 0 // Http.withMinRemaining
	if m := recordField(reqArg, "MinRemaining", "minRemaining"); m != nil {
		minRemainingMs = AsInt(m)
	}
	egress := httpEgressFromRecord(reqArg) // Http.allowMetadata / publicOnly / allowPrivate
	timeoutMs := -1                        // Http.withTimeout; -1 = the field is absent
	if v := recordField(reqArg, "Timeout", "timeout"); v != nil {
		timeoutMs = AsInt(v)
	}

	return func() any {
		StackGuard()
		// A Task.timeout deadline refuses the open before it is sent, as
		// Http.request does (task_deadline_outbound.go).
		if r := httpDeadlineRefusal("Http.Stream.open", minRemainingMs); r != nil {
			return r
		}
		// An Http.atOrigin request: refused when its URL does not have its origin.
		if err := egressOriginRefusalOf(egress, url); err != nil {
			return egressRefusalErr("Http.Stream.open", err)
		}
		// Strict mode (App.withOriginsOnly): a plain URL is refused.
		if err := egressStrictRefusalOf(egress, url); err != nil {
			return egressRefusalErr("Http.Stream.open", err)
		}
		var bodyReader io.Reader
		if body != "" {
			bodyReader = strings.NewReader(body)
		}
		// The request carries the calling goroutine's trace context (spans
		// nest under the originating session) WITHOUT its cancellation: the
		// stream outlives the Task that opened it. Before v0.30.0 it was
		// sent with the trace context itself, so a stream opened inside a
		// Task.timeout was cut the moment the open returned. The deadline
		// bounds only the open (the wait for the response headers); each
		// read stops at its reader's deadline (forEachChunk). Close cancels
		// the request.
		ctx, cancel := context.WithCancel(withEgressPolicy(context.WithoutCancel(CurrentTraceContext()), egress))
		req, err := http.NewRequestWithContext(ctx, method, url, bodyReader)
		if err != nil {
			cancel()
			return Err[any, any](ErrNetwork("http.stream.open: " + redactURLError(err, url)))
		}
		applyHttpHeaders(req, headers)
		if err := egressOriginHeaderRefusal(egress, req.URL, req.Header); err != nil {
			cancel()
			return egressRefusalErr("Http.Stream.open", err)
		}
		InjectTraceHeaders(req)

		disarm := skyCancelAtDeadline(cancel)
		// The first-header wait: cancels the request if the response
		// headers have not arrived in time, and is stopped once they have,
		// so the body is never cut by it.
		wait := streamHeaderWait(timeoutMs)
		var headerTimedOut atomic.Bool
		var headerTimer streamTimer
		if wait > 0 {
			headerTimer = streamHeaderAfterFunc(wait, func() {
				StackGuard()

				headerTimedOut.Store(true)
				cancel()
			})
		}
		resp, err := streamHTTPClient().Do(req)
		// Stop returns false when the callback has already run OR is about
		// to run in its own goroutine. In both cases it cancels the request,
		// so the open must report the timeout: returning Ok here would hand
		// back a stream the late callback then cuts.
		if headerTimer != nil && !headerTimer.Stop() {
			headerTimedOut.Store(true)
		}
		disarm()
		if headerTimedOut.Load() {
			if err == nil {
				resp.Body.Close()
			}
			cancel()
			return Err[any, any](makeError(4, "Timeout", fmt.Sprintf(
				"http.stream.open: no response headers within %s (Http.withTimeout sets the wait; "+
					"SKY_HTTP_STREAM_HEADER_TIMEOUT may only shorten it)", wait)))
		}
		if err != nil {
			cancel()
			if r := httpDeadlinePassed("Http.Stream.open"); r != nil {
				return r
			}
			if r := egressRefusalErr("Http.Stream.open", err); r != nil {
				return r
			}
			return Err[any, any](ErrNetwork("http.stream.open do: " + redactURLError(err, url)))
		}
		if ctx.Err() != nil {
			// The deadline fired as the headers arrived: the body is gone.
			resp.Body.Close()
			return Err[any, any](deadlineExceededError("Http.Stream.open", -1))
		}
		// HTTP error statuses (4xx/5xx) still surface as a stream —
		// the body might carry the error JSON the user wants to
		// dispatch. The consumer can guard on `Done` and inspect
		// accumulated text; an upstream that returns a body-less
		// 4xx will see one `Done` immediately.
		// (Equivalent to Http.get returning Ok with Status=4xx.)

		sh := &streamHandle{
			id:     nextStreamID(),
			body:   resp.Body,
			cancel: cancel,
			ch:     make(chan streamEvent, streamChanBuffer),
			done:   make(chan struct{}),
		}

		sess := currentLiveSession()
		registerStream(sess, sh)

		go sh.runSpool()
		return Ok[any, any](sh.id)
	}
}

// streamHeaderWait is the first-header wait of one Http.Stream.open: the
// request's `timeout` (Http.withTimeout, in ms; 30000 from
// Http.defaultRequest), else streamHeaderTimeout when the record has none.
// `withTimeout 0` is no bound, as for Http.request. The operator's
// SKY_HTTP_STREAM_HEADER_TIMEOUT may only shorten it (and may set one under
// `withTimeout 0`); 0, a negative and an unparsable value are refused
// (httpEnvTimeout). 0 means no wait is armed.
func streamHeaderWait(timeoutMs int) time.Duration {
	code := streamHeaderTimeout
	switch {
	case timeoutMs == 0:
		code = 0
	case timeoutMs > 0:
		code = time.Duration(timeoutMs) * time.Millisecond
	}
	return httpEnvTimeout("SKY_HTTP_STREAM_HEADER_TIMEOUT", code)
}

// HttpStream_forEachChunk implements:
//
//	Sky.Core.Http.Stream.forEachChunk : Int -> (String -> Task Error ()) -> Task Error ()
//
// Synchronous-iterator counterpart to the Sub-based `chunks` driver.
// Drains the spool channel for the stream id from the calling
// goroutine, calling the user-supplied `body` Task per chunk.
//
// Bridges Sky.Core.Http.Stream (consumer) to Sky.Http.Server.Stream
// (producer) inside the same Sky.Http.Server handler goroutine —
// `Sub.*` only fires inside Sky.Live update loops, so plain HTTP
// handlers had no way to relay an upstream chunked response
// chunk-for-chunk before this primitive.
//
// Semantics:
//
//   - Clean Done from upstream → return Ok unit.
//   - Upstream Errored e        → return Err e.
//   - body returns Err e        → abort, close the stream, return Err e.
//   - On any exit path the underlying handle is closed (idempotent
//     — safe if the caller also calls close).
//
// Backpressure: body runs synchronously per chunk; if it blocks
// (e.g. on Server.Stream.emit waiting for a slow downstream
// consumer's write buffer), the spool goroutine's bounded
// streamChanBuffer fills + the upstream HTTP client naturally
// throttles. The existing streamConsumerTimeout (30s) is the
// runaway-stall safety net.
func HttpStream_forEachChunk(sidArg any, bodyArg any) any {
	id := asInt64(sidArg)
	return func() any {
		StackGuard()
		sess := currentLiveSession()
		sh := lookupStream(sess, id)
		if sh == nil {
			// Unknown / already-closed stream id — nothing to drain.
			// Match HttpStream_close's idempotent-no-op contract.
			return Ok[any, any](skyUnit())
		}
		// Always close + unregister on exit. Idempotent — the spool
		// goroutine's own close is also safe. unregisterStream covers
		// BOTH the per-session map AND the sessionless global map
		// (lookupStream may have found the handle in either).
		defer func() {
			sh.Close()
			unregisterStream(sess, id)
			// Defense-in-depth: if the handle was opened outside a
			// session but later a session emerged (rare — Sky.Live
			// state-restore path), still scrub the global map.
			sessionlessStreams.Delete(id)
		}()
		// The reader's Task.timeout deadline stops the drain; the deferred
		// Close then releases the connection.
		if r := skyDeadlineRefusal("Http.Stream.forEachChunk"); r != nil {
			return r
		}
		expired, stop := skyDeadlineTimer()
		defer stop()
		// handle runs one queued event; a non-nil result ends the drain.
		handle := func(ev streamEvent) any {
			switch ev.kind {
			case streamChunkEv:
				// Call user's `body chunk` Task synchronously.
				// SkyCall returns the body's Task value
				// (typically func() any); anyTaskInvoke drives
				// it to a SkyResult.
				res := anyTaskInvoke(SkyCall(bodyArg, ev.data))
				if res.Tag != 0 {
					// body errored — fail-fast: abort iteration
					// and propagate the body's Err upward.
					return Err[any, any](res.ErrValue)
				}
				return nil
			case streamDoneEv:
				return Ok[any, any](skyUnit())
			case streamErrEv:
				return Err[any, any](ev.err)
			}
			return nil
		}
		for {
			select {
			case <-expired:
				return Err[any, any](deadlineExceededError("Http.Stream.forEachChunk", -1))
			case ev, open := <-sh.ch:
				if !open {
					// Channel closed without a Done/Errored sentinel —
					// treat as clean EOF (shouldn't happen with the
					// current spool, but be defensive).
					return Ok[any, any](skyUnit())
				}
				if r := handle(ev); r != nil {
					return r
				}
			case <-sh.done:
				// The handle is closed. The spool closes it itself at EOF
				// and on a read error, AFTER it has queued every chunk and
				// the Done / Errored event, so hand out what is queued
				// first, as WebSocket.receive does (websocket_task.go). A
				// reader that starts after the spool finished (a stream
				// opened under a Task.timeout and drained later) otherwise
				// lost the rest of the stream to Go's random select
				// choice. An empty queue means an out-of-band close
				// (session teardown, an explicit Http.Stream.close): the
				// caller asked to stop.
				for {
					select {
					case ev, open := <-sh.ch:
						if !open {
							return Ok[any, any](skyUnit())
						}
						if r := handle(ev); r != nil {
							return r
						}
					default:
						return Ok[any, any](skyUnit())
					}
				}
			}
		}
	}
}

// HttpStream_close implements:
//
//	Sky.Core.Http.Stream.close : Int -> Task Error ()
//
// (The Sky-side wrapper passes the inner Int from StreamId.)
//
// Idempotent — calling on an already-closed / unknown id is a no-op
// that returns Ok[(){}]. Safe from update handlers that receive a
// Done event AND from a teardown branch that always closes regardless
// of the prior message — both paths land cleanly.
func HttpStream_close(sidArg any) any {
	id := asInt64(sidArg)
	return func() any {
		sess := currentLiveSession()
		sh := lookupStream(sess, id)
		if sh != nil {
			sh.Close()
			unregisterStream(sess, id)
		}
		return Ok[any, any](skyUnit())
	}
}

// skyUnit returns the Sky `()` (empty tuple) value. The Go runtime
// uses an empty struct as the canonical representation.
func skyUnit() any { return struct{}{} }

// ═════════════════════════════════════════════════════════════════════
// Subscriber-side wiring — drains streamHandle.ch + dispatches msgs
// ═════════════════════════════════════════════════════════════════════

// streamSubReg is one live `Http.Stream.chunks` subscription on a
// session. Mirrors subRegistration's shape — toMsg is the user's
// `ChunkEvent -> msg` decoder; cancel is the idempotent teardown
// closure that stops the drain goroutine.
type streamSubReg struct {
	streamID int64
	toMsg    any
	cancel   func()
}

// diffStreamSubs computes the (added, removed) stream-id sets between
// the CURRENT live registrations (`old`) and the DESIRED set
// (`desired`). Pure function — no I/O. Symmetric counterpart to
// diffSubscriptions (live_topics.go).
func diffStreamSubs(old map[int64]*streamSubReg, desired map[int64]any) (added, removed []int64) {
	for id := range desired {
		if _, ok := old[id]; !ok {
			added = append(added, id)
		}
	}
	for id := range old {
		if _, ok := desired[id]; !ok {
			removed = append(removed, id)
		}
	}
	return added, removed
}

// ─── ChunkEvent ADT construction ──────────────────────────────────────

// The Sky-side type is:
//
//	type ChunkEvent
//	    = Chunk String
//	    | Done
//	    | Errored Error
//
// The runtime constructs ADT values via SkyADT (rt.go's
// canonical constructor used by every other Sky ADT). Tag indices
// follow declaration order in the Sky source.

const (
	chunkEventChunkTag   = 0
	chunkEventDoneTag    = 1
	chunkEventErroredTag = 2
)

// buildChunkEventValue constructs a ChunkEvent ADT value from a
// streamEvent. The result is the `any` value the user's toMsg
// decoder receives.
func buildChunkEventValue(ev streamEvent) any {
	switch ev.kind {
	case streamChunkEv:
		return SkyADT{
			Tag:     chunkEventChunkTag,
			SkyName: "Chunk",
			Fields:  []any{ev.data},
		}
	case streamDoneEv:
		return SkyADT{
			Tag:     chunkEventDoneTag,
			SkyName: "Done",
			Fields:  nil,
		}
	case streamErrEv:
		return SkyADT{
			Tag:     chunkEventErroredTag,
			SkyName: "Errored",
			Fields:  []any{ev.err},
		}
	}
	return nil
}
