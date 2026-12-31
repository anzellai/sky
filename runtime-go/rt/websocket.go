//go:build !js

// websocket.go — Sky.Core.WebSocket client-side runtime (v0.15.46).
//
// Outbound WebSocket connections from a Sky program: open a socket,
// send text / binary frames, receive incoming frames as a Sub-driven
// stream of Msgs in Sky.Live update loops. Mirror of http_stream.go
// in shape; underlying transport is `github.com/coder/websocket` (modern,
// context-aware, simpler API than gorilla/websocket).
//
// Architecture parallel: Cycle 4 HS (Sky.Core.Http.Stream).
//
//   Sky side:                          Runtime side:
//   ─────────                          ─────────────
//   WebSocket.connect url            → WebSocket_connect: dial, register
//                                      *wsHandle on session (OR on the
//                                      sessionless global map for plain
//                                      Sky.Http.Server / Cli callers),
//                                      start read goroutine.
//
//   WebSocket.send sock msg          → WebSocket_send: write a text
//                                      frame; blocks up to
//                                      wsConsumerTimeout if the write
//                                      buffer is full.
//
//   WebSocket.onMessage sock toMsg   → Sub.subscribeWebSocket sock toMsg.
//                                      The drain goroutine reads incoming
//                                      frames + dispatches via app.dispatch.
//
//   WebSocket.close sock             → WebSocket_close: send a Normal
//                                      close frame + tear down the
//                                      socket. Idempotent.
//
// Concurrency contract:
//
//   - Per-session registry. *wsHandle lives on liveSession.sockets
//     (a map[int64]*wsHandle), guarded by liveSession.socketsMu.
//     Cleanup is local to the session — markDone walks every socket
//     and closes it (mirrors http_stream.go).
//
//   - Bounded channel (cap 64) per socket for incoming frames. The
//     socket has ONE reader, claimed by the first consumer: a Sub
//     (onOpen/onMessage/onClose/onError) or a Task (receive /
//     receiveWithin / forEachMessage, websocket_task.go). For a Sub (or
//     no reader yet) the reader goroutine gives up with a consumer-stall
//     timeout (30s) if the drain consumer wedges. For a Task reader it
//     waits instead: TCP backpressure slows the peer, and the parked
//     reader counts as alive for the heartbeat and the reaper.
//
//   - Heartbeat: nhooyr/websocket sends pings every `pingInterval`
//     (default 30s) via `Ping()` inside a separate goroutine. Server
//     -side reads tolerate idle indefinitely (LLM bidirectional chat
//     may have multi-minute pauses).
//
//   - Whole-connection timeout: NONE. WebSockets are long-lived by
//     design.

package rt

import (
	"context"
	"crypto/tls"
	"fmt"

	"sky-app/rt/periodic"

	"io"
	"net/http"
	neturl "net/url"
	"reflect"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/coder/websocket"
)

// ═════════════════════════════════════════════════════════════════════
// Per-socket constants
// ═════════════════════════════════════════════════════════════════════

// Tunables. Variables, not constants, so a test can shrink them; nothing in
// the runtime writes them. A socket copies the two timeouts when it opens
// (doWebSocketConnect), so its reader and heartbeat goroutines never read
// these variables: a test that restores them in its cleanup cannot race a
// socket that is still shutting down.
var (
	// wsReadChanCap — bounded channel capacity per socket. 64 matches
	// typical bursty WebSocket traffic (collab editor ops, multiplayer
	// game state, financial ticks) without over-allocating idle sockets.
	wsReadChanCap = 64

	// wsConsumerStallTimeout — if the reader goroutine cannot push an
	// event onto the channel within this window, and no Task owns the
	// socket, it logs + abandons the socket. Bounds the runaway-goroutine
	// class for a Sub that stopped draining.
	wsConsumerStallTimeout = defaultWsConsumerStallTimeout

	// wsPingTimeout — how long a heartbeat ping waits for its pong.
	wsPingTimeout = defaultWsPingTimeout
)

const (
	defaultWsConsumerStallTimeout = 30 * time.Second
	defaultWsPingTimeout          = 10 * time.Second
)

const (
	// wsConsumerTimeout — the write timeout for send / sendBinary (and the
	// server-side send kernels).
	wsConsumerTimeout = 30 * time.Second

	// wsDefaultPingInterval — nhooyr/websocket's Ping cadence by
	// default. Tunable via WebSocketCfg.pingInterval. Matches the
	// SSE heartbeat cadence used by Sky.Live so reverse proxies
	// see consistent traffic shape.
	wsDefaultPingInterval = 30 * time.Second

	// wsDefaultDialTimeout — header / handshake timeout. The same 30 s as
	// the default first-header wait of Sky.Core.Http.Stream
	// (streamHeaderTimeout; a stream open uses its request's own
	// Http.withTimeout instead).
	wsDefaultDialTimeout = 30 * time.Second

	// wsDefaultMaxMessageBytes — server-side default upper bound on
	// a single incoming message. Bounds memory amplification from
	// a buggy / hostile peer. 1 MiB matches the SSE maxBodyBytes
	// default.
	wsDefaultMaxMessageBytes = 1 << 20 // 1 MiB
)

// ═════════════════════════════════════════════════════════════════════
// wsHandle — one live WebSocket connection
// ═════════════════════════════════════════════════════════════════════

type wsHandle struct {
	id   int64
	conn *websocket.Conn
	ch   chan wsEvent

	// ctx + cancel — bound to the connection lifecycle. cancel fires
	// from Close OR from the read goroutine on a fatal read error.
	ctx    context.Context
	cancel context.CancelFunc

	closed atomic.Bool
	done   chan struct{}

	// writeMu serialises concurrent writes from user code. nhooyr
	// requires one writer at a time; without this a concurrent
	// send-from-Cmd.perform plus a send-from-update-handler would
	// race the underlying conn.Write.
	writeMu sync.Mutex

	// lastActivityNano — unix-nano of the last sign of life. See the
	// identically-named field on streamHandle: read only by the sessionless
	// reaper to reap an OPEN sessionless socket that has gone silent. A
	// delivered frame and an answered ping both refresh it.
	lastActivityNano atomic.Int64

	// owner — which consumer reads sh.ch: wsOwnerNone until the first Sub
	// or Task claims it, then fixed for the socket's life. A socket has one
	// reader, so a second kind of consumer is refused instead of racing
	// the first for frames (websocket_task.go).
	owner atomic.Int32

	// parked — the reader goroutine is blocked because sh.ch is full.
	// While parked it does not call conn.Read, so a pong cannot be read;
	// the heartbeat must not read a missing pong as a dead peer.
	// parkEpoch counts parks so a ping that overlapped one is recognised.
	parked    atomic.Bool
	parkEpoch atomic.Int64

	// pingOK — the most recent heartbeat ping was answered. The reaper
	// keeps such a socket: the peer is demonstrably there.
	pingOK atomic.Bool

	// stallTimeout / pingTimeout — wsConsumerStallTimeout and wsPingTimeout
	// as they were when the socket opened. Zero means the default.
	stallTimeout time.Duration
	pingTimeout  time.Duration

	closeOnce sync.Once
}

// consumerStallTimeout is the socket's consumer-stall bound.
func (sh *wsHandle) consumerStallTimeout() time.Duration {
	if sh.stallTimeout > 0 {
		return sh.stallTimeout
	}
	return defaultWsConsumerStallTimeout
}

// pongTimeout is how long the socket's heartbeat waits for a pong.
func (sh *wsHandle) pongTimeout() time.Duration {
	if sh.pingTimeout > 0 {
		return sh.pingTimeout
	}
	return defaultWsPingTimeout
}

// claim makes `want` the socket's reader if it has none yet. It reports
// whether `want` is (now) the owner.
func (sh *wsHandle) claim(want int32) bool {
	if sh.owner.CompareAndSwap(wsOwnerNone, want) {
		return true
	}
	return sh.owner.Load() == want
}

// reaperKeepAlive tells the sessionless reaper that an idle-looking socket
// is alive: its last ping was answered, or a Task owns it and its reader is
// parked on a full queue (the backlog is itself proof of a live peer).
func (sh *wsHandle) reaperKeepAlive() bool {
	if sh.pingOK.Load() {
		return true
	}
	return sh.parked.Load() && sh.owner.Load() == wsOwnerTask
}

func (sh *wsHandle) touch()                      { sh.lastActivityNano.Store(time.Now().UnixNano()) }
func (sh *wsHandle) lastActivityUnixNano() int64 { return sh.lastActivityNano.Load() }

// Close marks the handle closed, sends a Normal close frame, releases
// the conn, and cancels the context (terminating the reader). Idempotent.
func (sh *wsHandle) Close() {
	StackGuard()
	sh.closeOnce.Do(func() {
		StackGuard()
		sh.closed.Store(true)
		if sh.conn != nil {
			// Best-effort close; ignore errors (peer may have gone
			// away already, in which case the close write fails).
			_ = sh.conn.Close(websocket.StatusNormalClosure, "client closed")
		}
		sh.cancel()
		close(sh.done)
	})
}

func (sh *wsHandle) IsClosed() bool { return sh.closed.Load() }

// deliver pushes one event onto sh.ch. Returns true if the event landed
// (or the socket closed meanwhile); false if the consumer stalled past
// wsConsumerStallTimeout (signal to abandon the connection).
//
// A Task-owned socket never stalls out: the reader waits for the Task to
// receive, which stops conn.Read and so lets TCP backpressure slow the
// peer. A Task reads when it is ready, not on a schedule, so a 30 s stall
// rule would close a healthy socket under a consumer that is merely busy.
func (sh *wsHandle) deliver(ev wsEvent) bool {
	sh.touch()
	select {
	case sh.ch <- ev:
		return true
	default:
	}
	sh.parkEpoch.Add(1)
	sh.parked.Store(true)
	// Leaving the park refreshes the activity time BEFORE it clears the
	// flag. The reaper keeps a parked Task socket, and otherwise judges it
	// by its activity time; a reader that waited longer than the idle bound
	// and then cleared the flag first left a window, until its next frame,
	// in which the reaper saw an unparked socket "silent" for the whole
	// wait and closed it under the Task that was draining its backlog.
	defer func() {
		sh.touch()
		sh.parked.Store(false)
	}()
	stall := sh.consumerStallTimeout()
	for {
		if sh.owner.Load() == wsOwnerTask {
			select {
			case sh.ch <- ev:
				return true
			case <-sh.done:
				return true
			}
		}
		t := time.NewTimer(stall)
		select {
		case sh.ch <- ev:
			t.Stop()
			return true
		case <-sh.done:
			t.Stop()
			return true
		case <-t.C:
			if sh.owner.Load() == wsOwnerTask {
				// A Task claimed the socket while we waited: wait for it.
				continue
			}
			fmt.Printf("[sky.websocket] consumer stall on socket %d (event kind=%d dropped after %s)\n",
				sh.id, ev.kind, stall)
			return false
		}
	}
}

// ═════════════════════════════════════════════════════════════════════
// Per-session + sessionless registries
// ═════════════════════════════════════════════════════════════════════

// sessionlessSockets — fallback registry for sockets opened OUTSIDE a
// live session (plain Sky.Http.Server handlers, direct-Task callers,
// tests). Same pattern as sessionlessStreams.
var sessionlessSockets sync.Map // map[int64]*wsHandle

func nextWsID() int64 {
	// A random 62-bit id (process_handle_id.go): an id from an earlier
	// boot, another replica or a guess names nothing.
	return newHandleID()
}

func registerWs(sess *liveSession, sh *wsHandle) {
	if sess == nil {
		sh.touch()
		sessionlessSockets.Store(sh.id, sh)
		// No markDone reclaims a sessionless socket; the reaper is the only
		// backstop against an abandoned open connection. Start it on first use.
		ensureSessionlessReaper()
		return
	}
	sess.socketsMu.Lock()
	if sess.sockets == nil {
		sess.sockets = map[int64]*wsHandle{}
	}
	sess.sockets[sh.id] = sh
	sess.socketsMu.Unlock()
}

func unregisterWs(sess *liveSession, id int64) {
	if sess == nil {
		sessionlessSockets.Delete(id)
		return
	}
	sess.socketsMu.Lock()
	delete(sess.sockets, id)
	sess.socketsMu.Unlock()
}

func lookupWs(sess *liveSession, id int64) *wsHandle {
	if sess != nil {
		sess.socketsMu.Lock()
		sh := sess.sockets[id]
		sess.socketsMu.Unlock()
		// No sessionless fallback inside a session: a session reaches only
		// its own handles (process_handle_owner.go).
		return sh
	}
	if v, ok := sessionlessSockets.Load(id); ok {
		return v.(*wsHandle)
	}
	return nil
}

// closeAllSockets walks every active socket on the session, closes it,
// clears the map. Called from markDone (session terminal teardown).
// Returns count for logging.
func closeAllSockets(sess *liveSession) int {
	if sess == nil {
		return 0
	}
	sess.socketsMu.Lock()
	handles := make([]*wsHandle, 0, len(sess.sockets))
	for _, sh := range sess.sockets {
		if sh != nil {
			handles = append(handles, sh)
		}
	}
	sess.sockets = nil
	sess.socketsMu.Unlock()
	for _, sh := range handles {
		sh.Close()
	}
	return len(handles)
}

// ═════════════════════════════════════════════════════════════════════
// Reader goroutine — pulls frames from conn.Read + pushes wsEvents
// ═════════════════════════════════════════════════════════════════════

func (sh *wsHandle) runReader() {
	defer func() {
		if r := recover(); r != nil {
			fmt.Printf("[sky.websocket] reader panic on socket %d: %v\n", sh.id, stackShallow(r))
			sh.Close()
		}
	}()
	// Emit Open event first so the user's Sub sees the connection
	// is live.
	if !sh.deliver(wsEvent{kind: wsOpenEv}) {
		return
	}
	for {
		if sh.IsClosed() {
			return
		}
		typ, data, err := sh.conn.Read(sh.ctx)
		if err != nil {
			// Peer closed cleanly: surface a Close event with the
			// status code. Other errors → Error event.
			closeStatus := websocket.CloseStatus(err)
			if closeStatus != -1 {
				sh.deliver(wsEvent{
					kind:        wsCloseEv,
					closeCode:   int(closeStatus),
					closeReason: err.Error(),
				})
			} else if err == io.EOF || sh.ctx.Err() != nil {
				// Context cancelled (we asked to close) — exit silently.
				sh.deliver(wsEvent{
					kind:        wsCloseEv,
					closeCode:   int(websocket.StatusNormalClosure),
					closeReason: "",
				})
			} else {
				sh.deliver(wsEvent{
					kind: wsErrorEv,
					err:  ErrNetwork("websocket read: " + err.Error()),
				})
			}
			sh.Close()
			return
		}
		ev := wsEvent{kind: wsMessageEv}
		if typ == websocket.MessageBinary {
			ev.isBinary = true
			ev.binary = string(data)
		} else {
			ev.text = string(data)
		}
		if !sh.deliver(ev) {
			sh.Close()
			return
		}
	}
}

// ═════════════════════════════════════════════════════════════════════
// Sky-facing kernel entries — client side
// ═════════════════════════════════════════════════════════════════════

// WebSocket_connect implements:
//
//	Sky.Core.WebSocket.connect : String -> Task Error Int
//
// The Sky wrapper wraps the returned Int in `WebSocket Int`.
func WebSocket_connect(urlArg any) any {
	url := fmt.Sprintf("%v", stackShallow(urlArg))
	return func() any {
		return wsConnectChecked(url, nil, egressPolicy{}, wsDefaultDialTimeout, wsDefaultPingInterval)
	}
}

// WebSocket_connectWith implements:
//
//	Sky.Core.WebSocket.connectWith
//	    : { url : String, headers : List (String, String)
//	      , timeout : Int, pingInterval : Int }
//	    -> Task Error Int
func WebSocket_connectWith(cfgArg any) any {
	urlV := recordField(cfgArg, "Url", "url")
	headersV := recordField(cfgArg, "Headers", "headers")
	timeoutV := recordField(cfgArg, "Timeout", "timeout")
	pingIntervalV := recordField(cfgArg, "PingInterval", "pingInterval")
	url := fmt.Sprintf("%v", stackShallow(urlV))
	timeout := wsDefaultDialTimeout
	if t := AsInt(timeoutV); t > 0 {
		timeout = time.Duration(t) * time.Millisecond
	}
	ping := wsDefaultPingInterval
	if p := AsInt(pingIntervalV); p > 0 {
		ping = time.Duration(p) * time.Millisecond
	}
	headers := wsHeaderListToHttp(headersV)
	return func() any {
		return wsConnectChecked(url, headers, egressPolicy{}, timeout, ping)
	}
}

// WebSocket_connectAtOrigin implements (v0.35.8, #552):
//
//	Sky.Core.WebSocket.connectAtOrigin : Origin -> List String -> Task Error Int
//
// The socket's URL is the origin and the path segments, each percent-encoded,
// as Http.atOrigin builds it. An https origin dials wss, an http origin ws.
// The origin is checked as for an Http.atOrigin request (no "." or ".."
// segment, no redirect to another origin), and strict mode
// (App.withOriginsOnly) lets it through.
func WebSocket_connectAtOrigin(originArg, segmentsArg any) any {
	o := asOrigin(originArg)
	url := AsString(Origin_url(o, segmentsArg))
	return func() any {
		return wsConnectChecked(url, nil, egressPolicy{origin: &o}, wsDefaultDialTimeout, wsDefaultPingInterval)
	}
}

// WebSocket_connectAtOriginWith is connectAtOrigin with the headers, timeout
// and ping interval of a WebSocketCfg; the cfg's url is not used.
func WebSocket_connectAtOriginWith(originArg, segmentsArg, cfgArg any) any {
	o := asOrigin(originArg)
	url := AsString(Origin_url(o, segmentsArg))
	timeout := wsDefaultDialTimeout
	if t := AsInt(recordField(cfgArg, "Timeout", "timeout")); t > 0 {
		timeout = time.Duration(t) * time.Millisecond
	}
	ping := wsDefaultPingInterval
	if p := AsInt(recordField(cfgArg, "PingInterval", "pingInterval")); p > 0 {
		ping = time.Duration(p) * time.Millisecond
	}
	headers := wsHeaderListToHttp(recordField(cfgArg, "Headers", "headers"))
	return func() any {
		return wsConnectChecked(url, headers, egressPolicy{origin: &o}, timeout, ping)
	}
}

// wsConnectChecked applies the origin check of a WebSocket.connectAtOrigin
// socket and the strict-mode check (App.withOriginsOnly) before the dial.
// An invalid origin builds an empty URL; the origin check names the reason.
func wsConnectChecked(url string, headers http.Header, p egressPolicy, dialTimeout, ping time.Duration) any {
	StackGuard()
	if err := egressOriginRefusalOf(p, url); err != nil {
		return egressRefusalErr("WebSocket.connect", err)
	}
	if err := egressStrictRefusalOf(p, url); err != nil {
		return egressRefusalErr("WebSocket.connect", err)
	}
	if p.origin != nil {
		if u, err := neturl.Parse(url); err == nil {
			if err := egressOriginHeaderRefusal(p, u, headers); err != nil {
				return egressRefusalErr("WebSocket.connect", err)
			}
		}
	}
	return doWebSocketConnectPolicy(url, headers, nil, dialTimeout, ping, p)
}

// wsEgressClient is the shared WebSocket handshake client.
var wsEgressClient = sync.OnceValue(func() *http.Client {
	return newSkyClient(skyClientOptions{})
})

// doWebSocketConnect runs the actual dial + handle registration.
// Shared by both connect and connectWith. Returns Ok[int64] / Err Error.
//
// A Task.timeout deadline refuses the dial once it has passed and bounds the
// dial and the handshake (task_deadline_outbound.go). The open socket
// outlives the deadline: each Task read stops at its own reader's deadline
// (websocket_task.go).
func doWebSocketConnect(url string, headers http.Header, tlsCfg *tls.Config, dialTimeout, pingInterval time.Duration) any {
	return doWebSocketConnectPolicy(url, headers, tlsCfg, dialTimeout, pingInterval, egressPolicy{})
}

// doWebSocketConnectPolicy is doWebSocketConnect with the request's egress
// policy in the dial context: the transport and the redirect check read it
// (an Http.atOrigin-style origin, strict mode).
func doWebSocketConnectPolicy(url string, headers http.Header, tlsCfg *tls.Config, dialTimeout, pingInterval time.Duration, pol egressPolicy) any {
	StackGuard()
	if r := skyDeadlineRefusal("WebSocket.connect"); r != nil {
		return r
	}
	dialCtx, cancelDial := skyCallContext(dialTimeout)
	defer cancelDial()
	dialCtx = withEgressPolicy(dialCtx, pol)
	// The handshake dials through skyDialer and follows redirects through
	// skyCheckRedirect (http_egress.go): a metadata address is refused, and
	// SKY_HTTP_EGRESS=public applies, as for Http. coder/websocket needs a
	// client with no whole-request timeout; the dial context bounds it.
	client := wsEgressClient()
	if tlsCfg != nil {
		client = newSkyClient(skyClientOptions{Transport: newSkyEgressTransport(func(t *http.Transport) {
			t.TLSClientConfig = tlsCfg
		})})
	}
	opts := &websocket.DialOptions{
		HTTPHeader: headers,
		HTTPClient: client,
	}
	conn, _, err := websocket.Dial(dialCtx, url, opts)
	if err != nil {
		if r := skyDeadlinePassed("WebSocket.connect"); r != nil {
			return r
		}
		if r := egressRefusalErr("WebSocket.connect", err); r != nil {
			return r
		}
		return Err[any, any](ErrNetwork("websocket.connect: " + err.Error()))
	}
	conn.SetReadLimit(int64(wsDefaultMaxMessageBytes))

	connCtx, connCancel := context.WithCancel(context.Background())
	sh := &wsHandle{
		id:     nextWsID(),
		conn:   conn,
		ch:     make(chan wsEvent, wsReadChanCap),
		ctx:    connCtx,
		cancel: connCancel,
		done:   make(chan struct{}),

		stallTimeout: wsConsumerStallTimeout,
		pingTimeout:  wsPingTimeout,
	}
	sess := currentLiveSession()
	registerWs(sess, sh)

	// Start the reader goroutine.
	go sh.runReader()
	// Heartbeat: emit application-level pings on the interval.
	if pingInterval > 0 {
		go wsHeartbeat(sh, pingInterval)
	}
	return Ok[any, any](sh.id)
}

// wsHeaderListToHttp converts a Sky `List (String, String)` into an
// http.Header. Accepts nil / empty list / nested SkyList shape.
func wsHeaderListToHttp(headers any) http.Header {
	if headers == nil {
		return nil
	}
	items := AsList(headers)
	if len(items) == 0 {
		return nil
	}
	h := http.Header{}
	for _, item := range items {
		// Each item is a Sky tuple (String, String). Tuples lower
		// to a SkyTuple struct OR a 2-element slice.
		k, v := wsExtractStringPair(item)
		if k != "" {
			h.Add(k, v)
		}
	}
	if len(h) == 0 {
		return nil
	}
	return h
}

// wsExtractStringPair pulls (k, v) from a 2-tuple-like value.
func wsExtractStringPair(v any) (string, string) {
	if v == nil {
		return "", ""
	}
	if pair, ok := v.(SkyTuple2); ok {
		return fmt.Sprintf("%v", stackShallow(pair.V0)), fmt.Sprintf("%v", stackShallow(pair.V1))
	}
	rv := reflect.ValueOf(v)
	if !rv.IsValid() {
		return "", ""
	}
	switch rv.Kind() {
	case reflect.Slice, reflect.Array:
		if rv.Len() >= 2 {
			return fmt.Sprintf("%v", stackShallow(rv.Index(0).Interface())),
				fmt.Sprintf("%v", stackShallow(rv.Index(1).Interface()))
		}
	case reflect.Struct:
		// SkyTuple2-shaped struct (Tag/SkyName/Fields) OR plain {A,B}.
		fieldsF := rv.FieldByName("Fields")
		if fieldsF.IsValid() && fieldsF.Kind() == reflect.Slice && fieldsF.Len() >= 2 {
			return fmt.Sprintf("%v", stackShallow(fieldsF.Index(0).Interface())),
				fmt.Sprintf("%v", stackShallow(fieldsF.Index(1).Interface()))
		}
		aF := rv.FieldByName("V0")
		bF := rv.FieldByName("V1")
		if aF.IsValid() && bF.IsValid() {
			return fmt.Sprintf("%v", stackShallow(aF.Interface())), fmt.Sprintf("%v", stackShallow(bF.Interface()))
		}
	}
	return "", ""
}

// wsHeartbeat fires Ping at the given interval. Exits on socket close.
// wsHeartbeat pings the peer on a ticker until the connection is done.
//
// The recover is per cycle (periodic.Every → periodic.Guard). A panic out of
// the Ping used to end the heartbeat silently, and a connection that is never
// pinged again is one whose death is never detected: it sits open, holding its
// buffers, until something else notices. The `stopped` flag is how a failed
// ping still ends the loop — periodic.Every owns the loop now, so "return"
// from the work has to be spelled as a stop signal rather than a `return`.
func wsHeartbeat(sh *wsHandle, interval time.Duration) {
	defer recoverGoroutine("WebSocket heartbeat")
	stopped := make(chan struct{})
	periodic.Every(periodic.Config{
		Name:     "ws.client-heartbeat",
		Interval: interval,
		Stop:     sh.done,
		AlsoStop: stopped,
		Report:   periodicReport,
		Work: func(time.Time) error {
			StackGuard()
			// A parked reader (queue full, consumer busy) is not calling
			// conn.Read, so the pong could not be read: a ping now would
			// time out and close a healthy socket. The unread backlog is
			// proof enough that the peer is alive.
			if sh.parked.Load() {
				sh.touch()
				return nil
			}
			epoch := sh.parkEpoch.Load()
			pingCtx, cancel := context.WithTimeout(sh.ctx, sh.pongTimeout())
			err := sh.conn.Ping(pingCtx)
			cancel()
			if err != nil {
				if sh.parked.Load() || sh.parkEpoch.Load() != epoch {
					// The reader parked during the ping: the pong is
					// queued behind frames nobody has read yet.
					return nil
				}
				// Peer dead — close the connection so the reader
				// surfaces the error.
				sh.pingOK.Store(false)
				sh.Close()
				close(stopped)
				return nil
			}
			// An answered ping is a sign of life: the sessionless reaper
			// must not close a quiet socket whose peer is still there.
			sh.pingOK.Store(true)
			sh.touch()
			return nil
		},
	})
}

// WebSocket_send implements:
//
//	Sky.Core.WebSocket.send : Int -> String -> Task Error ()
//
// Sends a text frame. Blocks up to wsConsumerTimeout if the underlying
// write buffer is full (slow client). The Sky wrapper unwraps
// `WebSocket Int` to the inner int before calling.
func WebSocket_send(sidArg any, msgArg any) any {
	id := asInt64(sidArg)
	msg := fmt.Sprintf("%v", stackShallow(msgArg))
	return func() any {
		StackGuard()
		sess := currentLiveSession()
		sh := lookupWs(sess, id)
		if sh == nil {
			return Err[any, any](handleNotLive("websocket.send", id))
		}
		if sh.IsClosed() {
			return Err[any, any](ErrUnavailable("websocket.send: socket closed"))
		}
		// Refused once a Task.timeout deadline has passed. A write in
		// progress is not cut at the deadline: cutting a frame closes the
		// socket.
		if r := skyDeadlineRefusal("WebSocket.send"); r != nil {
			return r
		}
		sh.writeMu.Lock()
		defer sh.writeMu.Unlock()
		writeCtx, cancel := context.WithTimeout(sh.ctx, wsConsumerTimeout)
		defer cancel()
		if err := sh.conn.Write(writeCtx, websocket.MessageText, []byte(msg)); err != nil {
			return Err[any, any](ErrNetwork("websocket.send: " + err.Error()))
		}
		return Ok[any, any](skyUnit())
	}
}

// WebSocket_sendBinary implements:
//
//	Sky.Core.WebSocket.sendBinary : Int -> String -> Task Error ()
//
// Sends a binary frame. The String carries raw bytes (Sky.Core.Bytes
// alias = String for v0.15.x).
func WebSocket_sendBinary(sidArg any, msgArg any) any {
	id := asInt64(sidArg)
	msg := fmt.Sprintf("%v", stackShallow(msgArg))
	return func() any {
		StackGuard()
		sess := currentLiveSession()
		sh := lookupWs(sess, id)
		if sh == nil {
			return Err[any, any](handleNotLive("websocket.sendBinary", id))
		}
		if sh.IsClosed() {
			return Err[any, any](ErrUnavailable("websocket.sendBinary: socket closed"))
		}
		if r := skyDeadlineRefusal("WebSocket.sendBinary"); r != nil {
			return r
		}
		sh.writeMu.Lock()
		defer sh.writeMu.Unlock()
		writeCtx, cancel := context.WithTimeout(sh.ctx, wsConsumerTimeout)
		defer cancel()
		if err := sh.conn.Write(writeCtx, websocket.MessageBinary, []byte(msg)); err != nil {
			return Err[any, any](ErrNetwork("websocket.sendBinary: " + err.Error()))
		}
		return Ok[any, any](skyUnit())
	}
}

// WebSocket_close implements:
//
//	Sky.Core.WebSocket.close : Int -> Task Error ()
//
// Idempotent.
func WebSocket_close(sidArg any) any {
	id := asInt64(sidArg)
	return func() any {
		sess := currentLiveSession()
		sh := lookupWs(sess, id)
		if sh != nil {
			sh.Close()
			unregisterWs(sess, id)
		}
		return Ok[any, any](skyUnit())
	}
}

// WebSocket_closeWithCode implements:
//
//	Sky.Core.WebSocket.closeWithCode : Int -> String -> Int -> Task Error ()
//
// (Sky-side: `CloseCode -> String -> WebSocket -> Task Error ()`. The
// wrapper extracts the close code int from the CloseCode ADT and the
// inner Int from the WebSocket handle.)
func WebSocket_closeWithCode(codeArg, reasonArg, sidArg any) any {
	code := websocket.StatusNormalClosure
	if c := AsInt(codeArg); c > 0 {
		code = websocket.StatusCode(c)
	}
	reason := fmt.Sprintf("%v", stackShallow(reasonArg))
	id := asInt64(sidArg)
	return func() any {
		StackGuard()
		sess := currentLiveSession()
		sh := lookupWs(sess, id)
		if sh == nil {
			return Ok[any, any](skyUnit())
		}
		// Bespoke close path — DON'T reuse Close() because that sends
		// StatusNormalClosure. We want the user's chosen code.
		sh.closeOnce.Do(func() {
			StackGuard()
			sh.closed.Store(true)
			if sh.conn != nil {
				_ = sh.conn.Close(code, reason)
			}
			sh.cancel()
			close(sh.done)
		})
		unregisterWs(sess, id)
		return Ok[any, any](skyUnit())
	}
}

// ═════════════════════════════════════════════════════════════════════
// Sub wiring — drain wsHandle.ch, dispatch via the user's toMsg
// decoder.
// ═════════════════════════════════════════════════════════════════════

// wsSubReg is one live `WebSocket.onMessage` (or onOpen/onClose/onError)
// subscription on a session. Mirrors streamSubReg.
type wsSubReg struct {
	socketID int64
	kind     string // "message" | "open" | "close" | "error"
	toMsg    any
	cancel   func()
}

// ═════════════════════════════════════════════════════════════════════
// Subscription diff + drain goroutine wiring
// ═════════════════════════════════════════════════════════════════════

// applyWsSubsDiff is the WebSocket counterpart of applyStreamSubsDiff.
// Diff-mode: open drain goroutines for newly-added (socketID, kind)
// pairs, cancel removed ones, leave the intersection untouched.
//
// Multiple subs (onMessage + onClose + onError, say) on the SAME
// socket share ONE underlying read goroutine — `runReader`. Each
// registered sub gets its own dispatch goroutine that fans events
// from a per-sub channel. The shared model is the socket; the per-
// sub channel decouples a slow decoder from siblings.
//
// Implementation simplification: each sub gets its own drain
// goroutine that pulls from the SHARED sh.ch using a non-destructive
// peek pattern via a small router goroutine. To keep the model
// simple, we use ONE drain goroutine per socket that's started the
// first time ANY sub is registered for the socket and exits when
// the LAST sub for the socket is removed (OR the socket closes).
// The drain goroutine consults activeWsSubs at dispatch time.
func (app *liveApp) applyWsSubsDiff(sess *liveSession, desired map[string]subT) {
	StackGuard()
	sess.activeWsSubsMu.Lock()
	if sess.activeWsSubs == nil && len(desired) > 0 {
		sess.activeWsSubs = make(map[string]*wsSubReg, len(desired))
	}
	old := sess.activeWsSubs

	// Compute added / removed by key.
	added := make([]string, 0)
	removed := make([]string, 0)
	for k := range desired {
		if _, ok := old[k]; !ok {
			added = append(added, k)
		}
	}
	for k := range old {
		if _, ok := desired[k]; !ok {
			removed = append(removed, k)
		}
	}

	removedRegs := make([]*wsSubReg, 0, len(removed))
	for _, k := range removed {
		if reg := old[k]; reg != nil {
			removedRegs = append(removedRegs, reg)
			delete(sess.activeWsSubs, k)
		}
	}

	// Track which socket IDs need a fresh drain goroutine spawned.
	// We only spawn one drain per socket — even if 4 subs land in
	// the same dispatch. The check: was there ANY reg for this
	// socketID in `old` BEFORE this diff? If not, spawn now.
	socketsThatNeedDrain := make(map[int64]bool)

	// First, snapshot which sockets already had a drain (any reg in
	// old AFTER we removed the removed ones).
	socketsAlreadyDraining := make(map[int64]bool)
	for _, reg := range sess.activeWsSubs {
		if reg != nil {
			socketsAlreadyDraining[reg.socketID] = true
		}
	}

	for _, k := range added {
		leaf := desired[k]
		// Sanity-check the socket exists.
		sh := lookupWs(sess, leaf.socketID)
		if sh == nil {
			continue
		}
		// One reader per socket. A Task that already reads this socket
		// (WebSocket.receive / forEachMessage) keeps it: registering the
		// Sub would start a drain goroutine that steals its frames.
		if !sh.claim(wsOwnerSub) {
			id := leaf.socketID
			logOnce(fmt.Sprintf("ws-sub-refused-%d", id), func() {
				fmt.Printf("[sky.websocket] Sub on socket %d ignored: a Task reads this socket "+
					"(WebSocket.receive / forEachMessage). A socket has one reader.\n", id)
			})
			continue
		}
		reg := &wsSubReg{
			socketID: leaf.socketID,
			kind:     leaf.wsKind,
			toMsg:    leaf.toMsg,
			cancel:   func() {}, // populated below if this triggers a drain spawn
		}
		sess.activeWsSubs[k] = reg
		if !socketsAlreadyDraining[leaf.socketID] {
			socketsThatNeedDrain[leaf.socketID] = true
			socketsAlreadyDraining[leaf.socketID] = true
		}
	}
	sess.activeWsSubsMu.Unlock()

	for _, reg := range removedRegs {
		if reg.cancel != nil {
			reg.cancel()
		}
	}

	// Spawn drain goroutines AFTER releasing the registry lock.
	for socketID := range socketsThatNeedDrain {
		sh := lookupWs(sess, socketID)
		if sh == nil {
			continue
		}
		parentCtx := CurrentTraceContext()
		go app.runWsSubscriberLoop(sess, sh, parentCtx)
	}
}

// runWsSubscriberLoop drains one socket's ch + fans events to every
// currently-registered sub for that socket. Exits when (a) the socket
// closes OR (b) no subs remain for the socket.
func (app *liveApp) runWsSubscriberLoop(sess *liveSession, sh *wsHandle, parentCtx context.Context) {
	defer recoverGoroutine("WebSocket subscriber")
	StackGuard()

	sessDone := sess.done
	RunWithTraceContext(parentCtx, func() {
		StackGuard()
		runWithLiveSession(sess, func() {
			for {
				select {
				case <-sessDone:
					return
				case <-sh.done:
					// Drain any remaining events queued on sh.ch before exit.
					for {
						select {
						case ev := <-sh.ch:
							app.dispatchWsEvent(sess, sh.id, ev)
						default:
							return
						}
					}
				case ev, open := <-sh.ch:
					if !open {
						return
					}
					app.dispatchWsEvent(sess, sh.id, ev)
				}
				// After each event, check whether any subs remain
				// for this socket. If not, retire — a subsequent
				// applyWsSubsDiff will respawn us if needed.
				if !app.socketHasAnyWsSub(sess, sh.id) {
					return
				}
			}
		})
	})
}

// socketHasAnyWsSub reports whether the session still has any active
// WebSocket sub for the given socket id.
func (app *liveApp) socketHasAnyWsSub(sess *liveSession, socketID int64) bool {
	sess.activeWsSubsMu.Lock()
	defer sess.activeWsSubsMu.Unlock()
	for _, reg := range sess.activeWsSubs {
		if reg != nil && reg.socketID == socketID {
			return true
		}
	}
	return false
}

// dispatchWsEvent fans one wsEvent to every matching sub on the session.
// Matching: open → "open"; message → "message"; close → "close";
// error → "error". A sub whose toMsg lambda panics is logged + skipped
// (event still delivered to siblings).
func (app *liveApp) dispatchWsEvent(sess *liveSession, socketID int64, ev wsEvent) {
	wantKind := wsEventKindToSubKind(ev.kind)
	// Snapshot the relevant regs under lock; invoke decoders outside.
	sess.activeWsSubsMu.Lock()
	regs := make([]*wsSubReg, 0)
	for _, reg := range sess.activeWsSubs {
		if reg != nil && reg.socketID == socketID && reg.kind == wantKind {
			regs = append(regs, reg)
		}
	}
	sess.activeWsSubsMu.Unlock()
	for _, reg := range regs {
		app.dispatchOneWsSub(sess, reg, ev)
	}
}

// dispatchOneWsSub decodes one event for one sub and routes through
// app.dispatch (the same path Cmd.perform completions take).
func (app *liveApp) dispatchOneWsSub(sess *liveSession, reg *wsSubReg, ev wsEvent) {
	var arg any
	switch ev.kind {
	case wsOpenEv:
		// onOpen's toMsg is a plain Msg value (not a function — Sky-side
		// surface: `onOpen sock msg`). We pass through as-is and let
		// sky_call's isFunc check route it.
		arg = nil
	case wsMessageEv:
		arg = buildWebSocketMessageValue(ev)
	case wsCloseEv:
		arg = buildCloseCodeValue(ev.closeCode)
	case wsErrorEv:
		arg = ev.err
	}
	var msg any
	func() {
		defer func() {
			if r := recover(); r != nil {
				LogRecoveredPanic("sky.websocket",
					fmt.Sprintf("decoder, dropping event kind=%d", ev.kind), r)
				msg = nil
			}
		}()
		if !isFunc(reg.toMsg) {
			// onOpen — the toMsg IS the Msg.
			msg = reg.toMsg
		} else {
			msg = sky_call(reg.toMsg, arg)
		}
	}()
	if msg == nil {
		return
	}

	// Shared dispatch + frame path (live_owned.go): an ingress drop marks
	// every connection out of sync.
	app.deliverSubMsg(sess, msg)
}

// reservedToAvoidUnusedImport — silence the linter for io+strings if
// they end up unreferenced after refactors.
var _ = io.EOF
var _ = strings.Builder{}
