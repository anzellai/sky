//go:build !js

package rt

// conn_caps.go — caps on long-lived streams (v0.33.0).
//
// A Sky.Live SSE stream, a Sky.Http.Server WebSocket and a streamed
// `text/event-stream` response (the Sky.Spa `/_sky/sub` push endpoint among
// them) each hold a goroutine, a socket and buffers for as long as the client
// keeps them open. Before v0.33.0 nothing bounded how many a server held, so a
// client that opened streams in a loop grew the process until it ran out of
// memory or file descriptors.
//
// Each stream kind has its own pool with two caps:
//
//   - a global cap: the most streams of the kind the process holds at once;
//   - a per-client cap: the most one client address holds at once.
//
// The client address is the one the rate limiters use (rateLimitKeyOf,
// client_ip.go): the address a trusted proxy names, else the peer. Behind a
// proxy the app does not trust, every client has the proxy's address, so a
// per-client cap would let one client lock everyone out: rateLimitKeyOf then
// answers the one global key, and only the global cap applies.
//
// A stream over a cap is answered 503 with Retry-After and a JSON body that
// names the cap, before any session work. The slot is released when the
// stream ends, also when the handler panics (the caller defers release).
//
// The defaults leave headroom for real apps: a browser opens one Sky.Live SSE
// stream per tab (HTTP/1.1 browsers allow about six connections per host, so
// 64 per address covers a household or an office behind one NAT address with
// many tabs), and 10,000 streams per kind fit in a small instance's memory and
// file-descriptor limit. There is no env var: the caps are not a deployment
// fact, and a variable that could raise them would weaken the default.

import (
	"fmt"
	"net/http"
	"strconv"
	"sync"
	"time"

	"sky-app/rt/telemetry"
)

// streamKind names a pool. Its String is the telemetry label and the text the
// 503 names.
type streamKind int

const (
	streamLiveSSE streamKind = iota
	streamWebSocket
	streamServerSSE
	streamKinds
)

func (k streamKind) String() string {
	switch k {
	case streamWebSocket:
		return "websocket"
	case streamServerSSE:
		return "server-sse"
	default:
		return "live-sse"
	}
}

const (
	// streamDefaultGlobal is the default global cap of each kind.
	streamDefaultGlobal = 10000
	// streamDefaultPerClient is the default cap of one client address.
	streamDefaultPerClient = 64
	// streamRetryAfterSeconds is the Retry-After of a refused stream.
	streamRetryAfterSeconds = 5
)

// streamPool counts the open streams of one kind.
type streamPool struct {
	mu        sync.Mutex
	global    int
	perClient int
	total     int
	byClient  map[string]int
}

var streamPools = func() [streamKinds]*streamPool {
	var p [streamKinds]*streamPool
	for i := range p {
		p[i] = &streamPool{global: streamDefaultGlobal, perClient: streamDefaultPerClient, byClient: map[string]int{}}
	}
	return p
}()

// setStreamCaps sets a kind's caps (tests). A value of 0 or less keeps the
// default.
func setStreamCaps(k streamKind, global, perClient int) {
	p := streamPools[k]
	p.mu.Lock()
	defer p.mu.Unlock()
	if global <= 0 {
		global = streamDefaultGlobal
	}
	if perClient <= 0 {
		perClient = streamDefaultPerClient
	}
	p.global, p.perClient = global, perClient
}

// resetStreamPools drops every count and restores the defaults (tests).
func resetStreamPools() {
	for k := streamKind(0); k < streamKinds; k++ {
		p := streamPools[k]
		p.mu.Lock()
		p.global, p.perClient, p.total = streamDefaultGlobal, streamDefaultPerClient, 0
		p.byClient = map[string]int{}
		p.mu.Unlock()
	}
}

// openStreams is the number of open streams of a kind (tests, metrics).
func openStreams(k streamKind) int {
	p := streamPools[k]
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.total
}

// enter takes a slot for client. It returns the cap that refused it ("" when
// admitted). The global key (an unconfigured proxy) counts only globally.
func (p *streamPool) enter(client string) (refusedBy string, limit int) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.total >= p.global {
		return "global", p.global
	}
	perClient := client != "" && client != rateLimitGlobalKey
	if perClient && p.byClient[client] >= p.perClient {
		return "per-client", p.perClient
	}
	p.total++
	if perClient {
		p.byClient[client]++
	}
	return "", 0
}

func (p *streamPool) leave(client string) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.total > 0 {
		p.total--
	}
	if client != "" && client != rateLimitGlobalKey {
		if n := p.byClient[client] - 1; n > 0 {
			p.byClient[client] = n
		} else {
			delete(p.byClient, client)
		}
	}
}

// streamEnter takes a slot of kind k for the request. When ok is false the
// 503 has been written and the caller must return. Otherwise the caller
// defers release (safe to call more than once).
func streamEnter(w http.ResponseWriter, r *http.Request, k streamKind) (release func(), ok bool) {
	p := streamPools[k]
	client := rateLimitKeyOf(r)
	by, limit := p.enter(client)
	if by != "" {
		streamRefuse(w, k, by, limit)
		return func() {}, false
	}
	var once sync.Once
	return func() { StackGuard(); once.Do(func() { p.leave(client) }) }, true
}

// streamRefuse answers a refused stream: 503, Retry-After, and a JSON body
// that names the cap. Counted as sky_stream_refused_total.
func streamRefuse(w http.ResponseWriter, k streamKind, by string, limit int) {
	h := w.Header()
	h.Set("Retry-After", strconv.Itoa(streamRetryAfterSeconds))
	h.Set("Content-Type", "application/json")
	h.Set("Cache-Control", "no-store")
	w.WriteHeader(http.StatusServiceUnavailable)
	reason := fmt.Sprintf("the server holds its limit of %d open %s streams", limit, k)
	if by == "per-client" {
		reason = fmt.Sprintf("this client holds its limit of %d open %s streams", limit, k)
	}
	hint := "Close a stream (another tab or socket) or retry after the Retry-After interval."
	fmt.Fprintf(w, `{"status":"overloaded","cap":%q,"limit":%d,"reason":%q,"hint":%q}`,
		k.String()+" "+by, limit, reason, hint)
	telemetry.Default().Inc("sky_stream_refused_total", map[string]string{
		"kind": k.String(),
		"cap":  by,
	})
}

// ── The session cap ──────────────────────────────────────────────────

// The session cap bounds the sessions a Sky.Live server holds in memory
// (App.withMaxSessions / Live.withMaxSessions). Without it a flood of page
// loads with no cookie made one session each, until the process ran out of
// memory. A new session takes a slot first; at the cap the session idle the
// longest (no SSE stream open, no request for sessionIdleMin) is evicted to
// make room, and with none to evict the new visitor is answered 503 with
// Retry-After. A session that is in use is never evicted.
//
// The cap holds for a store that keeps every session in memory (the memory
// store). A durable store (sqlite, postgres, redis) keeps its sessions in the
// database, and Live.withIdleEvict (the WebConfig idleEvict of App.withConfig) bounds the memory it uses.

const (
	// sessionCapDefault is the cap when the app sets none: room for a large
	// app on one instance, and a bound on what a page-load flood can grow.
	sessionCapDefault = 100000
	// sessionIdleMin is how long a session must be idle before the cap may
	// evict it.
	sessionIdleMin = 60 * time.Second
	// sessionCapRetryAfterSeconds is the Retry-After of a refused session.
	sessionCapRetryAfterSeconds = 30
)

// sessionCapStore is a store that can enforce the session cap.
type sessionCapStore interface {
	// reserveSession takes a slot for a new session when the store holds
	// fewer than max sessions (live and reserved), evicting the idlest
	// session idle for at least minIdle when it is full. The store write
	// of a session that carries the slot (liveSession.capSlot) gives it
	// back under the same lock that inserts the session; release gives it
	// back when the session is not stored. Both together give it back once.
	reserveSession(max int, minIdle time.Duration, now time.Time) (slot *sessionCapSlot, ok bool)
}

// sessionCapSlot is one reserved slot of the memory store's session cap.
// done is guarded by the store's mu.
type sessionCapSlot struct {
	s    *memoryStore
	done bool
}

// release gives the slot back unless the session's store write already did.
// Safe on a nil slot (an uncapped store).
func (c *sessionCapSlot) release() {
	if c == nil {
		return
	}
	c.s.mu.Lock()
	c.consumeLocked()
	c.s.mu.Unlock()
}

// consumeLocked gives the slot back once. Under c.s.mu.
func (c *sessionCapSlot) consumeLocked() {
	if !c.done {
		c.done = true
		c.s.reserved--
	}
}

// sessionCap is the cap in force: the app's App.withMaxSessions, else the
// default.
func sessionCap() int {
	if s := AppSecurityConfig(); s.MaxSessionsSet && s.MaxSessions > 0 {
		return s.MaxSessions
	}
	return sessionCapDefault
}

// reserveSessionSlot takes a slot for a new session. When ok is false the
// 503 has been written. The slot is nil for a store with no cap.
func (app *liveApp) reserveSessionSlot(w http.ResponseWriter) (slot *sessionCapSlot, ok bool) {
	cs, capped := app.store.(sessionCapStore)
	if !capped {
		return nil, true
	}
	limit := sessionCap()
	slot, ok = cs.reserveSession(limit, sessionIdleMin, time.Now())
	if ok {
		return slot, true
	}
	h := w.Header()
	h.Set("Retry-After", strconv.Itoa(sessionCapRetryAfterSeconds))
	h.Set("Content-Type", "application/json")
	h.Set("Cache-Control", "no-store")
	w.WriteHeader(http.StatusServiceUnavailable)
	fmt.Fprintf(w, `{"status":"overloaded","cap":"sessions","limit":%d,"reason":%q,"hint":%q}`,
		limit,
		fmt.Sprintf("the server holds its limit of %d sessions and none is idle", limit),
		"Retry after the Retry-After interval. The operator raises the limit with App.withMaxSessions.")
	telemetry.Default().Inc("sky_session_refused_total", map[string]string{"cap": "sessions"})
	return nil, false
}

// reserveSession implements sessionCapStore for the memory store.
func (s *memoryStore) reserveSession(max int, minIdle time.Duration, now time.Time) (*sessionCapSlot, bool) {
	var evicted []*liveSession
	s.mu.Lock()
	ok := true
	for len(s.sessions)+s.reserved >= max {
		id, victim := s.idlestLocked(minIdle, now)
		if victim == nil {
			ok = false
			break
		}
		delete(s.sessions, id)
		evicted = append(evicted, victim)
	}
	if ok {
		s.reserved++
	}
	s.mu.Unlock()
	// Outside the lock, as Delete does.
	for _, v := range evicted {
		v.markDone()
		telemetry.Default().Inc("sky_session_evicted_total", map[string]string{"reason": "cap"})
	}
	if !ok {
		return nil, false
	}
	return &sessionCapSlot{s: s}, true
}

// idlestLocked is the session idle the longest, idle for at least minIdle and
// with no SSE stream open, or nil. Under s.mu (sseConnMu is a leaf lock).
func (s *memoryStore) idlestLocked(minIdle time.Duration, now time.Time) (string, *liveSession) {
	var bestID string
	var best *liveSession
	var bestSeen time.Time
	for id, sess := range s.sessions {
		seen := sess.lastSeenTime()
		if now.Sub(seen) < minIdle {
			continue
		}
		sess.sseConnMu.Lock()
		streaming := len(sess.sseConns) > 0
		sess.sseConnMu.Unlock()
		if streaming {
			continue
		}
		if best == nil || seen.Before(bestSeen) {
			bestID, best, bestSeen = id, sess, seen
		}
	}
	return bestID, best
}
