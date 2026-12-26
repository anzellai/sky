//go:build !js

// live.go — Sky.Live runtime (session store, VDom, SSE, routing).
//
// Audit P3-4: every `fmt.Sprintf("%v", x)` in this file is bound
// to VNode rendering or error-message composition. None of them
// flow secret material, session IDs, cookie values, or auth
// tokens: the session-id path passes string directly to
// http.SetCookie (see Server_setCookie), and CSRF/rate-limit
// tokens use the constant-time compare helpers in rt.go. Callers
// at the Sky layer pass String values; the %v sites tolerate any
// stringifiable input for codegen-uniformity. All text / attribute
// values emitted into HTML route through html.EscapeString in
// renderVNode — never raw string interpolation. The justification
// therefore applies file-wide.
package rt

import (
	"context"
	"crypto/subtle"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"reflect"
	"runtime"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"sky-app/rt/periodic"
	"sky-app/rt/telemetry"
)

// ═══════════════════════════════════════════════════════════
// VNode — virtual DOM
// ═══════════════════════════════════════════════════════════

// ─── Sky-source Std.Html → VNode converter (v0.13 Layer 3) ──────
//
// Std.Html / Std.Html.Attributes / Std.Html.Events are Sky-source
// stdlib modules: their builders produce a typed `Html` ADT (an
// rt.SkyADT) rather than calling Go kernels.  HtmlToVNode is the
// single FFI boundary that lowers that ADT into the runtime VNode
// the renderer + diff layer consume — those layers are unchanged.

// ═══════════════════════════════════════════════════════════
// VNode rendering
// ═══════════════════════════════════════════════════════════

// renderBody renders the session's current tree into its handler table,
// sized by what this session's view measured last time.
func (s *liveSession) renderBody(vn VNode) string {
	return renderVNodeSized(vn, s.handlers, s.lastBodyLen)
}

// The struct carried no `recurse func(*VNode)` field after the specs became
// package-level values. It had held each pass's own entry point, which for
// all four was exactly `injectStyleMarker(n, thatSameSpec)` -- so recursing
// through `injectStyleMarker` directly walks the identical tree in the
// identical order, and removes the reason the spec had to be rebuilt per
// node.

// ═══════════════════════════════════════════════════════════
// Std.Cmd / Std.Sub
// ═══════════════════════════════════════════════════════════

// ─── Pub/sub stubs (Cycle 3 P46) ───────────────────────────────────
//
// These kernels MINT the typed Cmd/Sub envelope but don't yet
// dispatch through the registry — P48 wires runCmd's "publish" arm
// + setupSubscriptions' "subscribeTopic" arm. P46's job is to land
// the runtime registry + interface seam; the Sky-side surface
// (Std.Cmd.publish / Std.Sub.subscribeTopic) lands in P48 alongside
// the dispatch wiring.
//
// Kept here (next to the existing Cmd_/Sub_ family) so the codegen
// kernel table — once P48 adds them — has the symbols pre-existing
// at the runtime layer. Calling these from hand-written Go code
// today builds a well-formed value; runCmd / setupSubscriptions
// currently no-op on the new kinds (no behaviour leak).

// ═══════════════════════════════════════════════════════════
// Std.Live — HTTP-first server-driven UI with TEA architecture
// ═══════════════════════════════════════════════════════════

// sessionLocker serialises concurrent event handlers for the SAME session
// while allowing different sessions to proceed in parallel. Ref-counted so
// idle sessions don't leak mutex entries.
type sessionLocker struct {
	mu    sync.Mutex
	locks map[string]*sessionLockEntry
}

type sessionLockEntry struct {
	mu   sync.Mutex
	refs int
}

func newSessionLocker() *sessionLocker {
	return &sessionLocker{locks: map[string]*sessionLockEntry{}}
}

func (s *sessionLocker) Lock(sid string) {
	s.mu.Lock()
	e, ok := s.locks[sid]
	if !ok {
		e = &sessionLockEntry{}
		s.locks[sid] = e
	}
	e.refs++
	s.mu.Unlock()
	e.mu.Lock()
}

func (s *sessionLocker) Unlock(sid string) {
	s.mu.Lock()
	e, ok := s.locks[sid]
	if !ok {
		s.mu.Unlock()
		return
	}
	e.refs--
	if e.refs <= 0 {
		delete(s.locks, sid)
	}
	s.mu.Unlock()
	e.mu.Unlock()
}

type liveSession struct {
	// sid: the session id this session belongs to. Stored here so
	// the dispatch path can include it in observability logs
	// without having to thread sid through every helper signature.
	// Populated when the session is loaded/created via getOrInit.
	// Read it through currentSID(): a rotation (live_session_rotation.go)
	// records the new id in rotSid, because the session is already shared
	// between goroutines by then.
	sid    string
	rotSid atomic.Pointer[string]
	// capSlot is the session cap's slot of a new session until the memory
	// store's write that holds it gives the slot back (conn_caps.go).
	capSlot atomic.Pointer[sessionCapSlot]
	// storeMu serialises every store write of this session against a
	// rotation's re-key, so no write lands under the retired id. Lock order:
	// sess.mu (when held) before storeMu before the store's own locks.
	storeMu sync.Mutex
	// key — the stable per-session key (Live.sessionKey, init's
	// `sessionKey`). Survives rotation; persisted in storableSession.
	key atomic.Pointer[string]
	// identity / identityValid — v0.16.5 #493 session-identity bridge.
	// At mint time dispatchRoot reads IdentityFromContext(r.Context())
	// and, if a gate populated it, stashes the result here.  Kernels
	// downstream (notably the hub's Hub_currentIdentity) read it back
	// via SessionIdentity(sess) and use the claims to filter queries.
	//
	// `identityValid` is a separate bool because the zero
	// ConsoleIdentity is ambiguous — "no gate ran" and "gate allowed
	// an anonymous identity with empty claims" look the same on the
	// wire. The bool disambiguates without forcing every Sky.Live app
	// to know about Identity types.
	//
	// Persistence: both fields are included in storableSession so
	// DB-backed session stores round-trip identity across restarts
	// and replicas (sqlite / postgres / redis / firestore).
	identity      ConsoleIdentity
	identityValid bool
	// Sub.onBreakpoint / Sub.onQuery (sub_viewport.go). viewportWidths is the
	// widths of the app's breakpoint leaf after the last subscriptions
	// evaluation (nil: no leaf); viewportBucket / viewportSent the last
	// breakpoint delivered, so a report in the same bucket dispatches
	// nothing. lastQuery is the raw query last delivered to the query leaf.
	// Sub.viewport: viewportWants says the app has the leaf (so the client
	// reports widths); viewportWidth / viewportWidthSent the width last
	// delivered. All are read and written under mu.
	viewportWidths    []int
	viewportBucket    int
	viewportSent      bool
	viewportWants     bool
	viewportWidth     int
	viewportWidthSent bool
	lastQuery         string
	// userID / boundAt — PULL-model revocation binding (auth_revocation.go).
	// The APPLICATION user this session is authenticated as, set once at auth
	// time by Live.bindSessionUser (session apps) or auto-stamped from a
	// verified sliding-auth token's `sub` (token apps). userID is the
	// canonicalSub string; boundAt is the immutable bind epoch that plays the
	// `iat` role in the revocation check (revoke != ban: a bind AFTER a revoke
	// has boundAt >= revoked_at and survives). Both persist through
	// storableSession so a resumed/replica-reshuffled session keeps its binding.
	// The revocation STATE (revoked_at / disabled_at) is deliberately NEVER on
	// the blob — the gate reads it fresh from the shared Db so replica B cannot
	// serve a stale verdict.
	userID  string
	boundAt int64
	// app — back-pointer to the owning liveApp, stamped on every dispatch +
	// initial render so a session-scoped kernel (Live.bindSessionUser) can
	// reach app.store to persist a binding. Never persisted (a runtime pointer);
	// re-stamped whenever the session is dispatched, so a decoded-from-blob
	// session acquires it on first use. atomic.Pointer because it is written by
	// the dispatch goroutine (under sess.mu) AND read by a Cmd.perform task
	// goroutine (which binds without holding sess.mu) — same value every time,
	// but the write/read must be synchronised for the race detector.
	app atomic.Pointer[liveApp]
	// analytics — per-session Std.Analytics state (random anon id, consent
	// posture, identified user). Session-scoped so one user's identity never
	// leaks into another's events. In-memory only (re-established per session
	// by the app's identify/setConsent calls); nil until the first analytics
	// call. See analytics_kernel.go.
	analytics *analyticsSessionState
	// stateSlot — Std.Session state of this session (session_state.go). It
	// has its own lock: a Session call runs inside a dispatch that already
	// holds mu. Lock order: mu, then stateSlot.mu.
	stateSlot liveStateSlot
	model     any
	handlers  map[string]any
	prevTree  *VNode // Last rendered tree; used by the diff protocol.
	// viewID — content id of the last committed body (liveViewID).
	// handlerGens — the handler maps of the last liveHandlerHistory
	// distinct bodies, newest first, so an event is resolved against the
	// render the user clicked on (live_view_version.go). dispatchBase —
	// viewID at the start of the current dispatch: the `base` a delta
	// frame of this dispatch was diffed against. All under sess.mu.
	viewID      string
	handlerGens []handlerGen
	// rotEpoch counts the session's id rotations. Each handlerGen carries the
	// epoch of its render; one made before the last rotation resolves only for
	// a request bound by the current cookie (resolveHandlerFor).
	rotEpoch        uint64
	dispatchBase    string
	dispatchScrolls []liveScrollDelivery // transient, current dispatch only; under mu
	// docAttrs — the <html> attributes of the last render (Live.withDocument,
	// live_document.go); docKnown — the app has a document function and the
	// set was computed; docDirty — the set changed and no dispatch frame has
	// carried it yet. Derived from the model, never persisted. Under mu.
	docAttrs []docAttr
	docKnown bool
	docDirty bool
	// lastDispatchErr — ref of the last classified dispatch panic, read
	// (and cleared) by handleEvent so the acting tab shows a banner.
	lastDispatchErr string
	// everyRegs — the running Sub.every timers keyed by interval
	// (applyEverySubsDiff). Guarded by everyMu, not sess.mu.
	everyRegs map[string]*everyReg
	everyMu   sync.Mutex
	// View-body bookkeeping for the SSE no-op suppression contract
	// (Cycle 3 P39 / Gap C2 — split out from the historical single
	// `prevBody` field whose dual meaning had bitten v0.15.14).
	//
	// Two distinct invariants are tracked:
	//
	//   * lastComputedBody — every dispatch / renderView / initial-
	//     mount writes this with the just-rendered HTML. Mirrors the
	//     `prevTree` field. dispatch's contract is to ALWAYS update
	//     it (rolled back on a render panic so a partial render
	//     doesn't poison the next dispatch's diff baseline).
	//
	//   * lastShippedBody — only the SSE-producing call sites
	//     (dispatchBatched, runPerformBody, the Time.every tick
	//     subscription, handleInitial's HTTP-response push, the SSE
	//     reconnect-resync push) write this — and ONLY when they
	//     actually emit a frame to the client (sseCh enqueue or
	//     direct write to the SSE/HTTP response writer).
	//
	// Suppression checks ("a tick whose view byte-equals the last
	// thing the client saw is a wasted frame — drop it") compare
	// against `lastShippedBody`. Comparing against `lastComputedBody`
	// would be a tautology: dispatch wrote it post-render.
	//
	// Why the split matters: a future cleanup that made dispatch
	// skip the write (e.g. "only update on actual ship") would
	// silently break suppression of every byte-identical view —
	// because every check would see the SAME value before and
	// after. Splitting names the two invariants so the contract is
	// resilient to that refactor class.
	lastComputedBody string
	lastShippedBody  string
	// lastBodyLen — the length of the last body this session computed,
	// used only as the capacity hint for the next render's builder (see
	// renderVNodeSized). It is a PERFORMANCE hint and nothing reads it for
	// correctness: a wrong value costs a growth or an oversized buffer, not
	// a wrong byte. Kept beside lastComputedBody because commitRender is
	// the one place that knows a body was just produced.
	lastBodyLen int
	// lastSeen — UnixNano timestamp of the most recent store touch
	// (Get / Set / decodeSession seed). Stored as atomic.Int64 so the
	// store-level RWMutex (memoryStore.mu et al.) can keep using RLock
	// in the read path without the touch-update racing with a sibling
	// Get on the SAME session. Read via lastSeenTime(), written via
	// touchLastSeen() / setLastSeenTime().
	//
	// Race history (v0.15.x hardening task #326): `memoryStore.Get`
	// holds s.mu.RLock and writes `sess.lastSeen = time.Now()` — two
	// concurrent /_sky/event requests for the same session both pass
	// the RLock-only gate and race on the struct field. Equivalent
	// pattern present in sqliteStore / postgresStore / redisStore Set
	// + decodeSession. atomic.Int64 fixes the lot uniformly.
	lastSeen atomic.Int64
	// quietWrite is set while the runtime persists a model change the SERVER
	// made on its own (a Sub.every tick, a topic or source message, the
	// result of a Cmd.perform). The stores' Set then keeps lastSeen as it is:
	// only a request from the client (and the SSE heartbeat of an open tab)
	// slides the TTL. Before it, every tick touched lastSeen, so a session
	// with a `Sub.every` never expired: each abandoned tab kept its Model, its
	// ticker and its SSE relay goroutine for the life of the process, and the
	// tickers kept the CPU busy. Set and cleared under storeMu by
	// persistSessionQuiet (live_view_version.go).
	quietWrite atomic.Bool
	mu         sync.Mutex
	// SSE outbound channel: any writer goroutine may push a frame.
	// Frame contents are typed envelopes — `event` names the SSE event
	// type ("patch" for the legacy full-body shape; "patches" for the
	// Cycle 3 P50 structural-diff shape) and `data` is the JSON
	// payload the writer in handleSSE escapes + emits verbatim.
	//
	// Cycle 3 P50a / Gap C11: the channel previously carried `chan
	// string` and the writer always emitted `event: patch`. Switching
	// to a typed envelope lets the SSE producer choose patches-vs-body
	// per render without changing the channel/buffer plumbing.
	sseCh chan sseFrame

	// Phase 1 multi-tab fan-out (v0.18). `sseCh` above stays the
	// session's single INGRESS channel every producer (runPerformBody,
	// the Time.every tick, pub/sub delivery, dispatchBatched, the
	// WebSocket bridge) still writes to. A relay goroutine — started
	// once per session by the first handleSSE via ensureSSERelay, exits
	// when `done` closes — drains sseCh and fans each frame out to EVERY
	// live SSE connection registered below. Before this, a single shared
	// sseCh handed each frame to ONE random connection, so a second tab
	// of the same session never saw server-pushed frames; now all tabs
	// of one session render in lockstep.
	//
	// sseConns maps a per-connection id → that connection's private
	// outbound buffer (capacity sseChanBuffer) + its client-generated
	// tab id (the `tab` query param on /_sky/sse). The tab id lets the
	// dispatch path exclude the ORIGINATING tab from its own broadcast —
	// that tab already applied the patch via its HTTP response, and the
	// client seq guard would drop the duplicate regardless.
	//
	// sseConnMu is a LEAF lock: never held while acquiring sess.mu.
	// registration / fan-out snapshot / count take it briefly; the
	// actual per-connection channel sends happen OUTSIDE it so one slow
	// consumer can't block the relay, the registry, or the other tabs.
	sseConns   map[uint64]*sseConn
	sseConnMu  sync.Mutex
	sseConnSeq uint64
	sseRelay   sync.Once
	// islandPending holds Cmd.toIsland frames pushed while the session had
	// NO live SSE connection (guarded by sseConnMu). A patch frame lost that
	// way is harmless, because a connecting tab gets a full-body resync; a
	// widget command is not in the body, so it was lost for good. The
	// common case is a page load or reload: the widget mounts and sends an
	// event before the page's SSE connection is up, and the reply command
	// (a Std.Ui.Terminal replay) went to nobody. The next connection to
	// register receives them, in order (bounded by islandPendingMax).
	islandPending []sseFrame
	// navPending holds Std.Nav frames for a tab that had no live SSE
	// connection when the command ran (guarded by sseConnMu), keyed by the
	// tab id: an `init` or `onNavigate` command runs before the page's SSE
	// connection is up. The tab's connection receives its frame when it
	// registers (live_nav_delivery.go).
	navPending map[string]sseFrame
	// islands: Cmd.toIsland sequence numbers and delivery marks
	// (live_island_delivery.go).
	islands islandState
	// Cancel function for any active subscription ticker. Re-created
	// by setupSubscriptions on every dispatch (the old one is closed
	// first); see also the session-wide `done` field which signals
	// TERMINAL teardown (TTL eviction / Delete) regardless of how
	// many setupSubscriptions cycles have run.
	//
	// Bug #339: the close-then-reassign pair MUST be serialised so
	// concurrent setupSubscriptions callers (test fixtures that don't
	// hold sess.mu, or any future code path that fires from a
	// non-dispatch goroutine) can't double-close the channel. In
	// production all setupSubscriptions paths fan through
	// dispatch-under-sess.mu, but enforcing the invariant on the
	// field itself with a dedicated mutex makes the contract
	// crash-safe regardless of caller discipline. The mutex is also
	// taken by markDone before closing `done`, so a terminal
	// teardown can't race with an in-flight setupSubscriptions
	// midway through the (close, reassign) pair.
	cancelSub   chan struct{}
	cancelSubMu sync.Mutex

	// Terminal teardown signal — closed exactly once when the session
	// is evicted from its Store (Delete or TTL cleanup). Any goroutine
	// holding a reference to this session (Time.every Tick loop,
	// in-flight runPerformBody, future broadcast handlers) MUST select
	// on `done` so they exit promptly when the session is dead. Closing
	// is gated by `doneOnce` so concurrent Delete calls (or test
	// teardown that fires both Delete + Close on the store) are safe.
	//
	// Cycle 3 P36 / Gap C4: the previous implementation only signalled
	// the per-subscription `cancelSub`, which is replaced on every
	// dispatch — so a session deleted between dispatches kept its
	// Time.every goroutine alive forever, pushing to `sseCh` with no
	// reader. The leak persisted for the lifetime of the process.
	done     chan struct{}
	doneOnce sync.Once

	// Per-session Cmd.perform concurrency permit (goroutine-audit B5
	// follow-up — the bound the comment at runCmd's "perform" arm
	// deferred). A buffered channel sized clampInt(GOMAXPROCS,4,16); a
	// perform acquires one permit for the duration of runPerformBody so a
	// single session cannot occupy every GLOBAL permit (performSemGlobal)
	// and starve other tenants — one 64-element Cmd.batch of slow Http.get
	// would otherwise freeze the whole box. Lazily made via performSemOnce
	// (zero-value-ready) so it works no matter which construction path —
	// fresh init() vs resume-from-store decode — built this session; call
	// perfSem(), never touch the field directly.
	performSemOnce sync.Once
	performSem     chan struct{}

	// evicted — set true (under the store's memMu.Lock, before release)
	// when the tiered-session-cache idle-evict pass removes this session's
	// live pointer from the store's memCache while KEEPING its blob on disk
	// (see docs/skylive/tiered-session-cache.md). It is the generation flag
	// that makes eviction race-safe:
	//
	//   * Set() checks it under memMu and SKIPS re-inserting an evicted
	//     (corpse) pointer — an abandoned session's late async result
	//     (runPerformBody / Time.every tick / subscriber dispatch) must not
	//     resurrect the markDone'd pointer into memCache (split-brain /
	//     lost updates).
	//
	// A resurrected session is a FRESH pointer decoded from the blob (new
	// done channel, evicted=false), never the evicted corpse — so the flag
	// is monotonic per pointer (false→true, exactly once, at evict) and the
	// atomic read in Set() is a leaf operation taking no other lock.
	evicted atomic.Bool

	// Single session-wide monotonic counter for EVERY outgoing frame
	// (event reply OR SSE patch). Bumped under sess.mu so the value
	// reflects this session's true mutation order. The client keys its
	// stale-drop / cross-channel ordering off this number.
	//
	// Cycle 3 P47 (Phase 3g pub/sub prereq 2 — see
	// docs/skylive/pubsub-design.md §3.2): renamed from outSeq → localSeq
	// to disambiguate from the new app-wide `liveApp.globalSeq` that
	// tags broadcast-induced frames. Per-session dispatch + SSE replies
	// still bump localSeq; broadcast Publish bumps app.globalSeq once
	// before fan-out so every subscriber sees the same globalSeq for
	// one publish. Both seqs travel together in the SSE envelope; the
	// client guards on each independently. Single counter would have
	// forced every per-session dispatch to contend with broadcasts on
	// one atomic — the split keeps per-session dispatch lock-free.
	localSeq int64
	// Per input sky-id → largest req.InputState[id].Seq observed. Used
	// to populate response.ackInputs so the client can retire "dirty"
	// flags once the server has caught up. Stale ids (not present in
	// prevTree) are evicted on each ack build; see ackInputsForPrevTree.
	inputSeqs map[string]int64

	// activeSubs — pub/sub subscriptions currently bound to this
	// session, keyed by topic. Cycle 3 P46 / P48. Populated by
	// setupSubscriptions (diff-mode): on every dispatch, the runtime
	// builds the DESIRED topic set from the model, computes
	// (added, removed) vs activeSubs, opens NEW subscriptions for
	// `added`, cancels REMOVED, and leaves the intersection untouched
	// (the existing channel + goroutine carry over with no broadcast
	// loss). markDone walks activeSubs and calls each cancel so a
	// Deleted / TTL-evicted session releases its broker refcounts.
	//
	// Cycle 3 P48: protected by activeSubsMu — NOT by sess.mu. The
	// subscriber goroutine takes sess.mu around its dispatch call,
	// and dispatch internally calls setupSubscriptions; if activeSubs
	// were under sess.mu the inner setupSubscriptions would recurse
	// on it. A dedicated mutex decouples the registration map from
	// the view-state lock and keeps both deadlock-free.
	activeSubs   map[string]*subRegistration
	activeSubsMu sync.Mutex

	// streams — Sky.Core.Http.Stream open handles owned by this
	// session, keyed by stream id (Cycle 4 HS). HttpStream_open
	// registers each new handle here; HttpStream_close deletes;
	// markDone walks the map and closes every entry so a
	// session disconnect can't leak a body connection.
	//
	// Protected by streamsMu — dedicated mutex (NOT sess.mu) so
	// the subscriber loop's drainStreamSub can take sess.mu around
	// its dispatch call without recursing on the registry lock.
	// Mirrors the activeSubs / activeSubsMu split rationale.
	streams   map[int64]*streamHandle
	streamsMu sync.Mutex

	// activeStreamSubs — Http.Stream.chunks subscriptions currently
	// bound to this session, keyed by stream id (Cycle 4 HS). The
	// shape mirrors activeSubs (pub/sub) — diff-mode update on every
	// setupSubscriptions call: open new drain goroutines for added
	// stream ids, cancel removed ones, keep the intersection's
	// goroutines untouched (so no chunk falls in the gap when
	// `subscriptions` re-evaluates while a stream is mid-flight).
	//
	// Protected by activeStreamSubsMu (NOT sess.mu — same recursion
	// concern as activeSubsMu).
	activeStreamSubs   map[int64]*streamSubReg
	activeStreamSubsMu sync.Mutex

	// sockets — Sky.Core.WebSocket open handles owned by this session
	// (v0.15.46). WebSocket_connect registers; WebSocket_close
	// deletes; markDone walks the map and closes every entry so a
	// session disconnect can't leak an open WebSocket.
	//
	// Protected by socketsMu — dedicated mutex (mirrors streamsMu's
	// rationale).
	sockets   map[int64]*wsHandle
	socketsMu sync.Mutex

	// activeWsSubs — Sub.subscribeWebSocket entries currently bound
	// to this session, keyed by `<socketID>:<kind>` so onMessage +
	// onOpen + onClose + onError can coexist per socket.
	//
	// Protected by activeWsSubsMu (mirrors activeStreamSubsMu).
	activeWsSubs   map[string]*wsSubReg
	activeWsSubsMu sync.Mutex

	// activeSourceSubs — "subscribeSource" leaves (Process.events,
	// Watch.changes) currently running for this session, keyed by the
	// leaf's sourceKey. Protected by activeSourceSubsMu (live_owned.go).
	activeSourceSubs   map[string]*sourceRunner
	activeSourceSubsMu sync.Mutex

	// owned — runtime resources this session started (a child process, a
	// file watcher), each with the func that releases it. markDone runs them
	// all, so an evicted session or a stopped app leaves no child process
	// or watcher behind. Protected by ownedMu (live_owned.go).
	owned   map[string]func()
	ownedMu sync.Mutex
}

// touchLastSeen — stamp the lastSeen counter with the current wall
// clock. Race-free under concurrent readers holding the store's
// RLock (the field is atomic.Int64, not a struct copy).
func (s *liveSession) touchLastSeen() {
	s.lastSeen.Store(time.Now().UnixNano())
}

// setLastSeenTime — write a specific time (used by decodeSession to
// restore a persisted timestamp, and by tests that need to backdate
// for TTL eviction). A zero `time.Time` lands as `Store(0)`, which
// lastSeenTime() reads back as a zero time.Time (`now.Sub(0)` is a
// huge positive duration → looks expired, matching the prior
// semantics of an uninitialised `time.Time{}` field).
func (s *liveSession) setLastSeenTime(t time.Time) {
	if t.IsZero() {
		s.lastSeen.Store(0)
		return
	}
	s.lastSeen.Store(t.UnixNano())
}

// lastSeenTime — read the lastSeen counter as a time.Time. A stored
// value of 0 returns the zero time (`time.Time{}`) so existing
// `time.Time.IsZero()` / `now.Sub(t)` callers keep working.
func (s *liveSession) lastSeenTime() time.Time {
	ns := s.lastSeen.Load()
	if ns == 0 {
		return time.Time{}
	}
	return time.Unix(0, ns)
}

// markDone signals terminal teardown for this session. Idempotent;
// safe to call from multiple stores or from concurrent Delete calls.
// Goroutines that hold a reference to the session (Time.every Tick,
// runPerformBody, future broadcast handlers) MUST select on
// `sess.done` so they exit promptly once this fires.
//
// Sessions constructed by tests that never enter a Store keep
// `done == nil`; that's intentional — those sessions are never
// Deleted, so no signal is required. A `nil` channel in a select
// blocks forever, which is the desired semantics (Time.every keeps
// running until the test cancels its own context).
func (s *liveSession) markDone() {
	StackGuard()
	s.doneOnce.Do(func() {
		StackGuard()
		if s.done == nil {
			// Lazily provision the channel so a session that was
			// constructed without one (test fixtures, decoded-from-blob
			// sessions whose store-write path didn't initialise it) can
			// still receive a terminal signal once it lands in a Store.
			s.done = make(chan struct{})
		}
		close(s.done)
		// Sub.every timers also select on `done`; stopping them here
		// releases their registry entries at once.
		s.stopAllEvery()
		// Cycle 3 P46 + P48: release every pub/sub subscription
		// bound to this session so its refcount on the broker
		// drops to zero. Each cancel is idempotent (sync.Once on
		// the broker side) so a setupSubscriptions cancel racing
		// with markDone is safe.
		//
		// Take activeSubsMu (NOT sess.mu — markDone can be invoked
		// from any goroutine that's evicting the session; sess.mu
		// is owned by the per-session dispatch path). Snapshot the
		// registration list under the lock, then call cancel funcs
		// AFTER releasing — keeps the critical section small in
		// case the broker's cancel briefly contends.
		s.activeSubsMu.Lock()
		regs := make([]*subRegistration, 0, len(s.activeSubs))
		for _, r := range s.activeSubs {
			if r != nil {
				regs = append(regs, r)
			}
		}
		s.activeSubs = nil
		s.activeSubsMu.Unlock()
		for _, reg := range regs {
			if reg.cancel != nil {
				reg.cancel()
			}
		}

		// Cycle 4 HS: close every open Http.Stream owned by this
		// session so the spool goroutines exit + the body
		// connections release. Mirrors the activeSubs sweep above.
		// closeAllStreams is idempotent + safe under markDone's
		// sync.Once gate.
		if n := closeAllStreams(s); n > 0 {
			fmt.Fprintf(os.Stderr,
				"[sky.stream] cleaned %d orphaned streams on session close (sid=%q)\n",
				n, s.currentSID())
		}
		// v0.15.46: same sweep for Sky.Core.WebSocket open sockets.
		// closeAllSockets is idempotent.
		if n := closeAllSockets(s); n > 0 {
			fmt.Fprintf(os.Stderr,
				"[sky.websocket] cleaned %d orphaned sockets on session close (sid=%q)\n",
				n, s.currentSID())
		}
		// Release ws subscription registrations (drain goroutines)
		// so they don't linger pushing to dead sessions.
		s.activeWsSubsMu.Lock()
		wsRegs := make([]*wsSubReg, 0, len(s.activeWsSubs))
		for _, r := range s.activeWsSubs {
			if r != nil {
				wsRegs = append(wsRegs, r)
			}
		}
		s.activeWsSubs = nil
		s.activeWsSubsMu.Unlock()
		for _, reg := range wsRegs {
			if reg.cancel != nil {
				reg.cancel()
			}
		}
		// Source subscriptions stop reading first, then the resources the
		// session owns (child processes, file watchers) are released.
		s.stopAllSourceSubs()
		s.releaseOwned()
	})
}

// nextLocalSeq advances and returns the session-wide outgoing seq.
// MUST be called with sess.mu held.
//
// Cycle 3 P47: renamed from nextOutSeq. See the `localSeq` field comment
// on liveSession for the global+local seq split rationale.
func (s *liveSession) nextLocalSeq() int64 {
	s.localSeq++
	return s.localSeq
}

// commitRender writes both `prevTree` and `lastComputedBody` as a single
// atomic step. Caller MUST hold sess.mu so the two fields are observed
// in lockstep by any concurrent reader holding the same mutex.
//
// Cycle 3 P40 / Gap C7: prior to extraction, this 2-field invariant was
// fanned out across FIVE call sites (handleInitial, dispatch's late
// write at the end of the success path, dispatch's handler-rebuild
// branch in handleEvent, the same rebuild in dispatchBatched, the SSE
// reconnect-resync in handleSSE, and renderView's guard-rejected path).
// Each site re-implemented "render → set prevTree → maybe set body"
// with subtle variations:
//
//   - dispatch wrote prevTree EARLY (pre-runCmd) and lastComputedBody
//     LATE (post-setupSubscriptions), with a panic-rollback snapshot
//     bracketing both writes.
//   - renderView wrote ONLY prevTree, leaving lastComputedBody stale
//     against the freshly-rendered tree — a silent contract break that
//     the audit (Cycle 3 C7) called out specifically.
//   - The handler-rebuild branches in handleEvent + dispatchBatched
//     discarded the rebuilt body entirely, leaving lastComputedBody
//     pointing at whatever the prior dispatch (potentially in a prior
//     process, decoded from sqlite/redis/postgres) had written. After
//     P40 these write the rebuilt body too, strengthening the invariant.
//
// `lastShippedBody` is INTENTIONALLY NOT touched here — it tracks "last
// body the client actually received" (post-P39 / Gap C2), an invariant
// owned by the SSE-producing call sites (dispatchBatched, runPerformBody,
// the Time.every tick goroutine, handleInitial's HTTP-response write,
// handleSSE's reconnect-resync push). Those sites still write
// `lastShippedBody` explicitly after commitRender so the "computed vs
// shipped" split stays explicit at every callsite that ships.
//
// vn MUST NOT be nil; passing nil would corrupt the diff baseline used
// by every subsequent dispatch.
func (s *liveSession) commitRender(vn *VNode, body string) {
	s.prevTree = vn
	s.lastComputedBody = body
	// Register this render's handler map under the body's content id,
	// so an event stamped with that id resolves here even after newer
	// renders (live_view_version.go).
	s.viewID = liveViewID(body)
	s.recordRenderGeneration(s.viewID)
	// Only ever grow the hint. A dispatch that renders an empty or error
	// body (the panic-rollback path commits the PREVIOUS body back) would
	// otherwise shrink the hint to nothing and hand the next full render
	// the doubling series again.
	if len(body) > s.lastBodyLen {
		s.lastBodyLen = len(body)
	}
	// The <html> attributes are computed once per render, beside the body
	// (live_document.go).
	s.refreshDoc()
}

// ingestInputState absorbs the client's dirty-input snapshot into
// sess.inputSeqs, retaining the larger seq per id. No state is lost
// on concurrent events because every caller holds sess.mu.
func (s *liveSession) ingestInputState(state map[string]inputStateEntry) {
	if len(state) == 0 {
		return
	}
	if s.inputSeqs == nil {
		s.inputSeqs = make(map[string]int64, len(state))
	}
	for id, e := range state {
		if e.Seq > s.inputSeqs[id] {
			s.inputSeqs[id] = e.Seq
		}
	}
}

// clientStateFromRequest projects inputStateEntry.Value only, for
// feeding into diffNodes (Step 3 consumer). Step 2 only builds this
// projection for forward compatibility — no caller uses it yet.
func clientStateFromRequest(state map[string]inputStateEntry) map[string]string {
	if len(state) == 0 {
		return nil
	}
	out := make(map[string]string, len(state))
	for id, e := range state {
		out[id] = e.Value
	}
	return out
}

// ackInputsForPrevTree returns the subset of sess.inputSeqs whose ids
// still appear in prevTree. Entries whose element has unmounted are
// evicted as a side effect so the map doesn't accumulate dead ids.
// Returns nil if nothing to ack (client's __skyInputs map reads nil as
// "no updates"). MUST be called with sess.mu held.
//
// The question this answers is membership for the ids the user currently
// has dirty — one or two of them, the fields being typed into. It used to
// answer that by building a set of EVERY sky-id in the tree first: a map
// of ~390 entries, 27 kB and 15 allocations on a reference page, to look
// up two keys. It now searches for the wanted ids directly and stops as
// soon as it has them all, so the common case (the dirty field is on the
// page, which is why the user is typing into it) does not even finish the
// walk.
//
// It still needs a tree pass in the worst case — an id that has unmounted
// can only be shown absent by looking everywhere — and that case is the
// one that matters least, because it happens once per unmount rather than
// once per keystroke.
func ackInputsForPrevTree(s *liveSession) map[string]int64 {
	if len(s.inputSeqs) == 0 {
		return nil
	}
	var out map[string]int64
	if s.prevTree != nil {
		out = make(map[string]int64, len(s.inputSeqs))
		findAckInputs(s.prevTree, s.inputSeqs, out)
	}
	// Evict ids the walk did not find: their element has unmounted, and
	// keeping them would let the map grow without bound over a session.
	for id := range s.inputSeqs {
		if _, still := out[id]; !still {
			delete(s.inputSeqs, id)
		}
	}
	if len(out) == 0 {
		return nil
	}
	return out
}

// findAckInputs records every id of `want` it finds in the subtree, and
// reports true once it has found all of them so the callers above it can
// unwind without visiting the rest of the tree.
func findAckInputs(n *VNode, want map[string]int64, out map[string]int64) bool {
	StackGuard()
	if n.Kind == "element" && n.SkyID != "" {
		if seq, ok := want[n.SkyID]; ok {
			out[n.SkyID] = seq
			if len(out) == len(want) {
				return true
			}
		}
	}
	for i := range n.Children {
		if findAckInputs(&n.Children[i], want, out) {
			return true
		}
	}
	return false
}

// frameSnapshot captures every piece of session state encodeSSEFrame
// reads — bumped seq, body, ackInputs — so the JSON marshal can run
// AFTER sess.mu has been released. Cycle 3 P41 / Gap C6: prior to
// this, encodeSSEFrame was called under sess.mu at four call sites
// (dispatchBatched, runPerformBody, the Time.every Tick goroutine,
// the SSE reconnect-resync in handleSSE). Marshalling a ~14 KB body
// while holding the session mutex blocked every other dispatch on
// the same session for the duration of the encode (~200µs for 50 KB
// on M1). The snapshot makes that block strictly the bump+ack-build
// + map-copy cost; the marshal moves outside.
//
// Cycle 3 P47 (pub/sub prereq 2 — docs/skylive/pubsub-design.md §3.2):
// `seq` is the session-local monotonic counter (renamed from outSeq).
// `globalSeq` is the new app-wide counter populated by broadcast-
// derived frames so subscribers can detect dropped broadcasts via gap-
// check. Non-broadcast frames leave it 0; the JSON envelope omits it
// (omitempty) so old clients ignore it; new clients treat 0 as
// "no global ordering constraint" and never block on it.
type frameSnapshot struct {
	seq       int64
	globalSeq int64
	body      string
	ackInputs map[string]int64
	// view — content id of `body` (the render this frame brings the DOM
	// to). base — content id of the render a `patches` frame was diffed
	// against; the client applies the delta only on top of that render
	// and buffers it otherwise (live_view_version.go).
	view    string
	base    string
	scrolls []liveScrollDelivery
	// doc — the session's <html> attributes when docKnown (the app has a
	// document function); docChanged — this dispatch changed them. A
	// full-body frame carries doc whenever it is known; a delta frame only
	// when it changed (live_document.go).
	doc        []docAttr
	docKnown   bool
	docChanged bool
}

// prepareFrameSnapshot captures (seq, body, ackInputs) under sess.mu so
// the JSON marshal can run after the caller releases the lock. Caller
// MUST already hold sess.mu — both nextLocalSeq and ackInputsForPrevTree
// mutate session state (localSeq counter; inputSeqs eviction of unmounted
// ids). After this returns, the caller is free to Unlock and then call
// encodeSSEFrameFromSnapshot on the returned value without re-locking;
// the snapshot is pure data with no aliasing back to sess.
//
// seq monotonicity across concurrent producers is preserved by the
// existing sess.mu serialisation of nextLocalSeq: two dispatch paths
// that race for the lock take the seq in the order they acquire the
// lock, regardless of how their post-unlock marshal interleaves. The
// SSE channel reader writes frames to the wire in arrival order; the
// client's __skyHandleResponse applies frames in seq order (already
// the contract — see live_adversarial_test.go for the lock-out test).
//
// Cycle 3 P47: prepareFrameSnapshot returns globalSeq=0 by default; the
// broadcast fan-out path uses prepareFrameSnapshotWithGlobalSeq to
// stamp the captured globalSeq so subscriber-derived frames carry it.
func (s *liveSession) prepareFrameSnapshot(body string) frameSnapshot {
	return frameSnapshot{
		seq:       s.nextLocalSeq(),
		body:      body,
		ackInputs: ackInputsForPrevTree(s),
		view:      s.viewID,
		base:      s.dispatchBase,
		doc:       s.docAttrs,
		docKnown:  s.docKnown,
	}
}

// prepareFrameSnapshotWithGlobalSeq is the broadcast variant of
// prepareFrameSnapshot — same contract for localSeq + body + ackInputs,
// plus stamps the supplied globalSeq from the publish event. The caller
// (broadcast-driven dispatch path, P48's job to wire up) captures the
// globalSeq from SessionEvent.GlobalSeq BEFORE acquiring sess.mu, then
// passes it through here so the SSE envelope shipped to the client
// carries both the per-session localSeq AND the app-wide globalSeq.
// MUST be called with sess.mu held (same as prepareFrameSnapshot).
//
// Why a separate function rather than an optional parameter: the
// snapshot is the cheap-to-call hot path (every SSE producer hits it),
// and a single zero-globalSeq sentinel-arm in the common case is
// strictly cheaper than a closure or option-struct allocation.
func (s *liveSession) prepareFrameSnapshotWithGlobalSeq(body string, globalSeq int64) frameSnapshot {
	return frameSnapshot{
		seq:       s.nextLocalSeq(),
		globalSeq: globalSeq,
		body:      body,
		ackInputs: ackInputsForPrevTree(s),
		view:      s.viewID,
		base:      s.dispatchBase,
		doc:       s.docAttrs,
		docKnown:  s.docKnown,
	}
}

// encodeSSEFrameFromSnapshot serialises a snapshot to the SSE wire
// envelope. Pure function — safe to call without holding sess.mu.
// The fallback branch uses snap.seq (not sess.localSeq) so a marshal
// failure post-unlock still names the frame's true seq.
//
// Cycle 3 P47: globalSeq rides as an OPTIONAL field on the envelope.
// Zero → omitted (legacy client + non-broadcast frames stay byte-
// identical to pre-P47). Non-zero → "globalSeq":N attached so the
// client can dedupe replayed broadcasts via __skyLastGlobalSeq.
func encodeSSEFrameFromSnapshot(snap frameSnapshot) string {
	frame := map[string]any{
		"seq":  snap.seq,
		"body": snap.body,
	}
	if snap.globalSeq > 0 {
		frame["globalSeq"] = snap.globalSeq
	}
	if snap.ackInputs != nil {
		frame["ackInputs"] = snap.ackInputs
	}
	if snap.view != "" {
		frame["view"] = snap.view
	}
	if len(snap.scrolls) != 0 {
		frame["scrolls"] = snap.scrolls
	}
	if snap.docKnown {
		frame["doc"] = docWire(snap.doc)
	}
	b, err := json.Marshal(stackShallow(frame))
	if err != nil {
		// Marshalling a map of primitives can't fail in practice, but
		// fall back to a bare seq+body frame just in case so the
		// channel never carries a garbage string.
		return fmt.Sprintf(`{"seq":%d,"body":%q}`, snap.seq, snap.body)
	}
	return string(b)
}

// encodeSSEFrame is the legacy lock-held shape kept for callers that
// still need the synchronous "snapshot + marshal under one lock"
// behaviour. Internally it now defers to prepareFrameSnapshot +
// encodeSSEFrameFromSnapshot so the wire envelope is bit-identical to
// the unlocked path. New call sites SHOULD use the snapshot-then-
// marshal-outside-lock pattern instead (see runPerformBody / Tick /
// dispatchBatched for the canonical shape post-P41); this wrapper
// stays for handleSSE's reconnect-resync, which writes directly to
// the HTTP response writer rather than enqueueing onto sess.sseCh,
// and benefits from a single synchronous call shape.
//
// MUST be called with sess.mu held.
func encodeSSEFrame(sess *liveSession, body string) string {
	return encodeSSEFrameFromSnapshot(sess.prepareFrameSnapshot(body))
}

// sseFrame names the SSE event type alongside the serialised data.
// Cycle 3 P50a / Gap C11: SSE producers now choose between two
// transports per render:
//
//   - event="patch"  — legacy full-HTML-body envelope produced by
//     encodeSSEFrameFromSnapshot. Used when there is no previous
//     tree to diff against (first render, post-reconnect resync) and
//     as a fallback when the structural diff degenerates to a full
//     root-replace (patchesAreFullReplace).
//   - event="patches" — structural diff envelope produced by
//     encodePatchesEventFromSnapshot. Wire shape mirrors the HTTP
//     /_sky/event reply (writeEventJSON): {seq, ackInputs, patches}.
//     The client reuses __skyApplyPatches to apply.
//
// The channel writer in handleSSE emits `event: <event>\n` + the
// escaped data line; the SSE protocol on the client picks the event
// up via addEventListener for the matching name. Old clients with
// no `patches` listener silently ignore them — P50b adds the
// listener so they take effect on the wire.
type sseFrame struct {
	event string
	data  string
	// island / g: a Cmd.toIsland frame's island id and its per-island
	// sequence number (live_island_delivery.go); "" / 0 for other frames.
	island string
	g      int64
}

// sseConn is one live SSE connection of a session (Phase 1 fan-out).
// `ch` is the connection's private outbound buffer (capacity
// sseChanBuffer); `tab` is the client-generated per-tab id (the `tab`
// query param on /_sky/sse) used to exclude the originating tab from
// its own dispatch broadcast. `tab` is "" for pre-Phase-1 clients that
// don't send one — those fall back to the client-side seq guard, which
// drops the duplicate frame the acting tab would otherwise re-apply.
type sseConn struct {
	ch  chan sseFrame
	tab string
	// outOfSync (#9): set when a frame this connection should have received was
	// DROPPED by a full server-side buffer (fanOutFrame egress-full, or an
	// ingress-full producer). The client's DOM has then silently diverged from
	// the server; the handleSSE loop ships an inline full-body resync to correct
	// it. atomic so fanOutFrame can set it after releasing sseConnMu (the drop is
	// detected outside the lock, during the non-blocking send loop).
	outOfSync atomic.Bool
	// resync (#9): cap-1 wake signal; a non-blocking send coalesces a burst of
	// drops into one resync. handleSSE selects on it.
	resync chan struct{}
	// kick is closed when a session-id rotation drops this connection
	// (live_session_rotation.go rotateSSEConns); handleSSE then ends the
	// stream. kickOnce guards the close.
	kick     chan struct{}
	kickOnce sync.Once
	// islands: the Cmd.toIsland marks of this connection
	// (live_island_delivery.go).
	islands connIslands
}

// patchesEventEnvelope mirrors writeEventJSON's body so the wire
// shape is identical between the HTTP /_sky/event reply path and the
// SSE event:patches push path. Reusing the shape means
// __skyApplyPatches consumes both routes uniformly.
//
// Cycle 3 P47: GlobalSeq rides as an optional field on the envelope —
// zero → omitted (legacy clients + non-broadcast frames stay byte-
// identical to pre-P47); non-zero → consumed by the client's
// __skyLastGlobalSeq guard so a replayed broadcast event drops at the
// boundary rather than mutating state twice.
type patchesEventEnvelope struct {
	Seq       int64                `json:"seq"`
	GlobalSeq int64                `json:"globalSeq,omitempty"`
	AckInputs map[string]int64     `json:"ackInputs,omitempty"`
	Patches   []Patch              `json:"patches"`
	View      string               `json:"view,omitempty"`
	Base      string               `json:"base,omitempty"`
	Scrolls   []liveScrollDelivery `json:"scrolls,omitempty"`
	// Doc is the "doc" operation: the whole new set of <html> attributes,
	// present only when this render changed it (live_document.go).
	Doc *[]docAttr `json:"doc,omitempty"`
}

// encodePatchesEventFromSnapshot serialises a frameSnapshot + patches
// list into the JSON envelope shipped as `event: patches`. Pure
// function — safe to call without holding sess.mu.
//
// Patches MUST be the diff between the snapshot's logical prev tree
// and the just-computed new tree; the caller decides via diffTrees
// and patchesAreFullReplace whether this route or the legacy
// full-body route applies. The snapshot's `body` field is unused here
// (the structural diff has already captured the change); we keep the
// shared snapshot shape so seq + ackInputs allocate once per render.
//
// Empty-patches case: the slice is encoded as `"patches":[]` (not
// omitted), matching writeEventJSON's contract.
//
// Cycle 3 P47: snap.globalSeq travels in the envelope when non-zero
// (broadcast-derived frame); zero leaves the field omitted.
func encodePatchesEventFromSnapshot(snap frameSnapshot, patches []Patch) string {
	if patches == nil {
		patches = []Patch{}
	}
	env := patchesEventEnvelope{
		Seq:       snap.seq,
		GlobalSeq: snap.globalSeq,
		AckInputs: snap.ackInputs,
		Patches:   patches,
		View:      snap.view,
		Base:      snap.base,
		Scrolls:   snap.scrolls,
	}
	if snap.docKnown && snap.docChanged {
		d := docWire(snap.doc)
		env.Doc = &d
	}
	b, err := json.Marshal(env)
	if err != nil {
		// Marshal of a slice of typed structs + a map of primitives
		// can't fail in practice; degrade to the bare seq frame so
		// the channel never carries a truncated envelope.
		return fmt.Sprintf(`{"seq":%d,"patches":[]}`, snap.seq)
	}
	return string(b)
}

// chooseSSEFrame picks the SSE transport for a given render. Cycle 3
// P50a / Gap C11: when a structural diff exists and isn't a full
// root-replace, ship the small patch envelope (typically 200-1000 B);
// otherwise fall back to the legacy full-body envelope (~14 KB
// typical).
//
// The fall-back triggers in three cases:
//   - prevTreeBeforeDispatch == nil — first render after session
//     creation; the client has nothing to diff against client-side.
//   - patches == nil — diffTrees was not run (caller couldn't capture
//     prev/new trees safely; treat as "no diff available" rather
//     than "empty patch list"). nil here is a distinct signal from
//     len(patches)==0 (which would mean the diff ran and produced
//     no changes — but the caller already gated body != "" so that
//     path doesn't reach here).
//   - patchesAreFullReplace(patches) — the diff degenerated to a
//     single root-level innerHTML replace; the patches envelope is
//     no smaller than the full body, so the legacy event is the
//     simpler shape.
func chooseSSEFrame(snap frameSnapshot, prevTreeBeforeDispatch *VNode, patches []Patch) sseFrame {
	if prevTreeBeforeDispatch != nil && patches != nil && !patchesAreFullReplace(patches) {
		return sseFrame{event: "patches", data: encodePatchesEventFromSnapshot(snap, patches)}
	}
	return sseFrame{event: "patch", data: encodeSSEFrameFromSnapshot(snap)}
}

type liveApp struct {
	// everyWG counts the running Sub.every goroutines (applyEverySubsDiff
	// adds one per timer it starts), so a caller that stops a session's
	// timers can wait until no tick of them is still dispatching (#485).
	everyWG sync.WaitGroup

	// userMsgHook, when set, sees every Msg a request dispatches (an event
	// POST, a batched beacon entry), with that request, before update runs.
	// The Sky Console sets it to write an audit event per action (#412).
	// When it answers false the Msg does not run (503): an action whose
	// audit event cannot be written does not go ahead.
	userMsgHook func(r *http.Request, msg any) bool

	// quietTelemetry: this app's own Msg dispatches, Cmd.perform tasks and
	// the spans they open are not recorded (no msg_dispatch log line, no
	// sky_live_msg_* metric, no span). Set for the Sky Console sub-app
	// (cfg "QuietTelemetry"): the console reads the telemetry store every
	// 1.5–5 s, and recording its own reads filled the host app's log ring
	// with "msg_dispatch GotLogs" lines — about one a second per open
	// console tab, evicting the app's real history from the 10k ring within
	// hours — and its Traces and Metrics tabs with the console's own work.
	quietTelemetry bool

	init          any // req -> (Model, Cmd Msg)
	update        any // Msg -> Model -> (Model, Cmd Msg)
	view          any // Model -> VNode
	subscriptions any // Model -> Sub Msg
	routes        []liveRoute
	notFound      any
	guard         any // Maybe (Msg -> Model -> Result String ()) — nil = no guard
	// persistExclude are the model fields a full page load of an existing
	// session refreshes from init (App.withPersistExclude, v0.29.0).
	persistExclude []string
	// directSend is the set of Msg constructor names a direct-send event
	// (no handler id, `__sky_send("Name", args)`) may name
	// (App.withDirectSend). nil accepts none. live_direct_send.go.
	directSend map[string]struct{}
	// directSendRefused holds the names whose refusal was already logged.
	directSendRefused sync.Map
	// unknownMsgLog bounds the "unknown Msg constructor" log lines: the
	// name is client input (live_direct_send.go, logUnknownMsg).
	unknownMsgLog unknownMsgLogState
	// head : Model -> List (Html msg) — optional. When set, the
	// returned list is rendered to HTML and spliced into <head> on
	// the initial full-page response, after the baseline meta tags
	// and the base-reset <style>. Use for per-page <title>, SEO meta tags,
	// canonical URLs, Open Graph, Twitter Card, JSON-LD structured
	// data, theme-color, RSS, favicons, etc. nil → no extra head
	// content (default). Helpers live in Std.Live.Head.
	//
	// Only the initial GET (`handleInitial`) honours this — SSE
	// patches scope to <body>, so a head change does NOT re-emit
	// until a full reload. That matches the typical case (head is
	// derived from page identity, which changes via in-app
	// navigation that already triggers a sky-nav fetch +
	// full-body patch + history push).
	head any
	// document : model -> List Document.Attribute — optional
	// (Live.withDocument). The attributes of the root <html> element,
	// computed on each render and sent when they change (live_document.go).
	document any
	// consoleAuth : Request -> Task Error (Maybe Identity) — optional.
	// When the embedded console mounts in `app`-mode (env
	// SKY_CONSOLE_AUTH=app), the framework calls this callback BEFORE
	// every /_sky/console request. `Nothing` → 403 + structured
	// `console.auth.denied` audit log. `Just identity` → the request
	// proceeds; the identity is attached to a __Host-sky_console
	// session cookie for the duration of consoleAuthSessionTTL.
	//
	// nil → no callback; mode falls back to token-mode (or off in
	// production when SKY_CONSOLE_AUTH is unset, per the production
	// gate in evaluateConsoleAuth). Same row-poly pattern as v0.15.58
	// `head` field — apps that omit `consoleAuth` build byte-identical.
	consoleAuth any
	// v0.16.7 #418 — onNavigate : Page -> msg — optional callback.
	// When set, the framework dispatches the resulting Msg through
	// `update` AFTER every URL-driven `applyRoute` call (initial
	// mount, sky-nav click, popstate Back/Forward).  The Msg lets
	// the app react to a route change uniformly — typically to fire
	// a Cmd that fetches data for the new page — without having to
	// duplicate the logic between `init` (first-load) and an
	// explicit `Navigate` Msg arm (client-driven).
	//
	// nil → no Msg dispatched after route updates (the pre-v0.16.7
	// behaviour).  Same row-poly extension pattern as `head` /
	// `consoleAuth` — apps that omit `onNavigate` build
	// byte-identical.
	onNavigate any
	// analyticsPageViews — opt-in Std.Analytics auto page-view capture. Set
	// from the optional `analytics = { pageViews = True }` field on the
	// Live.app cfg (row-open, like `head`); false → no auto-tracking, so apps
	// that omit it build byte-identical. When true, handleInitial emits a
	// consent-gated `page_view` event on every full page render (initial mount,
	// sky-nav fetch, popstate) — see analytics_kernel.go.
	analyticsPageViews bool
	// analyticsIdentify — optional `identify : model -> Maybe String` resolver
	// from the `analytics = { pageViews = True, identify = … }` cfg field. When
	// set, handleInitial resolves it against the current model before each auto
	// page-view and stamps the session's analytics user id — so an authenticated
	// session's page-views (incl. the first render) carry the user with no manual
	// `identify` call. nil → no auto-identity (byte-identical to before).
	analyticsIdentify any
	// durable — optional zero-annotation durability wiring (Std.App.withDurable).
	// nil when the app is not durable (byte-identical to before). When set, the
	// live loop restores the session model on first mount (keyed by the session
	// id) and snapshots it after each update. See durable_tea.go.
	durable    *durableCtx
	api        []apiRoute    // REST-style custom handlers alongside Live pages
	staticDir  string        // Serves files from this directory under /static/…
	staticURL  string        // URL mount prefix (default "/static")
	store      SessionStore  // sessionID -> *liveSession (memory, sqlite, or postgres)
	sessionTTL time.Duration // session cookie MaxAge — kept in lock-step with the store TTL
	// maxBodyBytes — upper bound on a single TEA event request body, resolved
	// once at startup through `configLayers` (operator env > Live.withMaxBodyBytes
	// > seeded [live] maxBodyBytes > 5 MiB). handleEvent reads this instead of
	// consulting the environment per request.
	maxBodyBytes int64
	// inputMode — "debounce" | "blur", resolved once at startup through
	// `configLayers` (operator env > Live.withInput > seeded [live] input >
	// "debounce"). handleConfig reports it to the JS driver.
	inputMode string
	locker    *sessionLocker
	msgTags   map[string]int // SkyName → Tag cache for direct-send events
	msgTagsMu sync.Mutex

	// msgAdt is the Go type name of THIS app's Msg ADT (e.g. "Main_Msg").
	// It scopes every wire-string → constructor resolution, so a
	// client-supplied Msg name can only ever name a constructor of the
	// app's own Msg type. Derived once, lazily, by expectedMsgAdt().
	msgAdt     string
	msgAdtOnce sync.Once
	// declaredMsgAdt is the Msg ADT the compiler named for this app at
	// config time (cfg "MsgType", std_app_live_msg.go), "" when none. Used
	// when update's signature names no type (Std.App, Live.config).
	declaredMsgAdt string
	// learnedMsgAdt is the Msg ADT read from a Msg value of the app's own
	// (string, "" until known): the fallback when update's signature does
	// not name it (live_direct_send.go, msgAdtFor).
	learnedMsgAdt atomic.Value
	// learnedCheckOnce runs the withDirectSend name check once the
	// learned ADT is known.
	learnedCheckOnce sync.Once

	bannerCfg liveBannerConfig // resolved env-vars + cfg.status overrides
	// basePath: URL prefix this app is mounted under when running as
	// a sub-app (e.g. "/_sky/console" when reverse-proxied behind a
	// parent Sky.Live runtime). Empty for root-mount (the common
	// case). Read from SKY_LIVE_BASE_PATH at startup. Surfaced to
	// the browser via a <meta name="sky-base"> tag in the page wrap
	// so the inlined JS prefixes its fetch/EventSource URLs
	// correctly — without this, a sub-app's wire calls would hit
	// the PARENT mux instead of the sub-app's.
	basePath string
	// cookieName: the session cookie name. Defaults to "sky_sid" for
	// root-mounted apps. Sub-apps mounted via MountLiveSubAppInProcess
	// MUST use a distinct name (e.g. "sky_console_sid") so the
	// parent's session cookie and the sub-app's session cookie don't
	// collide on the same browser origin. v0.16.1 PR10.
	cookieName string
	// ns: the session namespace of a served app (live_namespace.go). Empty
	// for the process-owning app, whose ids stay 32 hex characters.
	ns string
	// skyIDPrefix: the prefix prepended to every assignSkyIDs walk.
	// Defaults to "r" for root-mounted apps. Sub-apps use a distinct
	// prefix (e.g. "sky-console") so logs / diffs / handler lookups
	// stay unambiguous when both parent + sub-app render into the
	// same browser tab. v0.16.1 PR10.
	skyIDPrefix string
	// topics — pub/sub registry (Cycle 3 P46). Same pointer the
	// app.store.Broker() returns; cached here so subscribe / publish
	// call sites don't have to indirect through the store on every
	// hot-path call. v0.15.x: in-process *topicRegistry. v0.16+
	// cross-process backends (Redis Pub/Sub, Cloud Pub/Sub, NATS,
	// Postgres LISTEN/NOTIFY — see docs/skylive/pubsub-design.md
	// §11.2.5) implement the same Broker interface.
	topics Broker

	// globalSeq — app-wide monotonic counter (Cycle 3 P47 / pub/sub
	// prereq 2; see docs/skylive/pubsub-design.md §3.2). Bumped ONCE
	// per Publish, BEFORE fan-out, so every subscriber sees the SAME
	// globalSeq value for one logical publish. The captured value
	// rides on SessionEvent.GlobalSeq, the subscriber goroutine in
	// P48 will thread it through prepareFrameSnapshotWithGlobalSeq,
	// and the SSE envelope's `globalSeq` field carries it to the
	// client. Per-session dispatch (the non-broadcast common case)
	// leaves globalSeq at zero — `localSeq` alone suffices for the
	// stale-drop guard, and the JSON envelope omits the zero field
	// (byte-identical to pre-P47 frames). Atomic so a flood of
	// concurrent Publish calls across goroutines remains lock-free.
	//
	// Why a SEPARATE counter from per-session localSeq:
	// docs/skylive/pubsub-design.md §3.2 — a single counter would
	// force every per-session dispatch to contend with broadcasts on
	// one atomic; the split keeps per-session dispatch lock-free
	// (no cross-session contention) and pays the atomic cost only on
	// broadcast.
	//
	// v0.16+ cross-process pub/sub will prepend a `ProcessId` field
	// to (origin, globalSeq) tuples; the v0.15.x design does NOT
	// preclude that — SessionEvent.GlobalSeq is already process-
	// scoped (the cross-process layer prepends its own id at the
	// backbone). §5.4 of the design doc.
	globalSeq atomic.Int64

	// stopCh is closed by Live.stop (live_serve.go): every open SSE stream
	// of this app returns, so the graceful HTTP shutdown can finish. nil for
	// an app that is never stopped (a nil channel never selects).
	stopCh chan struct{}
	// released is set when the app releases its sessions because it is going
	// away (releaseSessionsAndStore: Live.stop, or the server that mounted a
	// console sub-app stopping). A stream whose session ends for that reason
	// ends plainly: the session did not end, the server did. Telling the
	// client "session lost" made it reload into a server that was no longer
	// there, and the page stayed on the browser's error page.
	released atomic.Bool
	// storeRelease removes this app's session store from the process
	// release phase (the store is closed by Live.stop instead). nil when
	// nothing was registered.
	storeRelease func()
	// revocation is this app's own revocation gate (Live.withRevocation).
	// Per app since v0.27, so two apps in one process can gate against
	// different databases; see liveApp.revocationGate.
	revocation *revocationGateConfig
	// sliding is this app's sliding-auth config (Live.withAuthSliding), read
	// by the app's own listener chain. nil = the feature is off.
	sliding *authSlidingConfig
	// headerSessions: the session id travels in the X-Sky-Session header,
	// never in a cookie (Live.withSessionTransport "header",
	// live_session_header.go). Resolved once at start.
	headerSessions bool
	// sseTickets holds the one-time SSE tickets of header mode (the
	// EventSource fallback). Lazily created (ticketBook).
	sseTickets     *sseTicketBook
	sseTicketsOnce sync.Once
}

// nextGlobalSeq advances the app-wide broadcast counter and returns
// the new value. Lock-free (atomic.Int64.Add). Used by the broadcast
// fan-out path (P48 wires this end-to-end) — Publish bumps globalSeq
// ONCE, then stamps the same value into every subscriber's
// SessionEvent so all subscribers observe one publish as one
// globalSeq.
//
// Cycle 3 P47 / pub/sub prereq 2 — docs/skylive/pubsub-design.md §3.2.
func (a *liveApp) nextGlobalSeq() int64 {
	return a.globalSeq.Add(1)
}

// skyIDPrefixOrDefault returns the per-app sky-id namespace prefix,
// falling back to "r" for app instances that pre-date the v0.16.1
// PR10 field. Centralising the default here keeps the historic
// behaviour for any *liveApp constructed outside liveAppRun (e.g.
// test fixtures that field-init the struct directly).
func (a *liveApp) skyIDPrefixOrDefault() string {
	if a == nil || a.skyIDPrefix == "" {
		return "r"
	}
	return a.skyIDPrefix
}

// cookieNameOrDefault returns the per-app session cookie name,
// falling back to "sky_sid" for app instances that pre-date the
// v0.16.1 PR10 field. Used by sessionIDNamed-aware call sites that
// otherwise would have hard-coded the legacy name.
func (a *liveApp) cookieNameOrDefault() string {
	if a == nil || a.cookieName == "" {
		return "sky_sid"
	}
	return a.cookieName
}

// consoleModelFor is the signed-in model the app-mode console check sees
// for a console request (Std.App.withConsoleAuth): the model of the live
// session the request's session cookie names, else init's model (signed
// out). It never creates or stores a session.
//
// Every cookie with the session name is tried: the console is itself a
// Sky.Live sub-app under /_sky/console and may set its own session cookie
// there, which the browser sends alongside the app's.
func (a *liveApp) consoleModelFor(r *http.Request) any {
	name := a.cookieNameOrDefault()
	for _, c := range r.Cookies() {
		if !isSessionCookieName(c.Name, name) || c.Value == "" || !a.presentedMayBeOwn(c.Value) {
			continue
		}
		a.locker.Lock(c.Value)
		sess, ok := a.store.Get(c.Value)
		var model any
		if ok && sess != nil {
			model = sess.model
		}
		a.locker.Unlock(c.Value)
		if model != nil {
			return model
		}
	}
	req := map[string]any{
		"path":    r.URL.Path,
		"query":   r.URL.RawQuery,
		"params":  Dict_empty(),
		"method":  r.Method,
		"host":    r.Host,
		"headers": requestHeadersToDict(r),
		"cookies": cookiesToDict(r.Cookies()),
	}
	return tupleFirst(sky_call(a.init, req))
}

// Publish is the app-level fan-out entry point that all broadcast
// call sites use. It performs the two locked-in invariants of the
// pub/sub seq split (Cycle 3 P47 / docs/skylive/pubsub-design.md §3.2):
//
//  1. Bump `app.globalSeq` ONCE per publish, BEFORE fan-out.
//  2. Stamp the captured globalSeq into the outgoing event so EVERY
//     subscriber sees the SAME globalSeq for one logical publish.
//
// Returns the number of subscribers the event reached (passed through
// from topicRegistry.Publish — see Broker.Publish doc for the
// drop-vs-deliver contract).
//
// Why the helper rather than open-coding the bump at every call site:
// the "one bump per publish" contract is load-bearing for the client-
// side __skyLastGlobalSeq dedupe — if two call sites raced and the
// stamp happened AFTER fan-out, two subscribers could see different
// globalSeq for the same publish. Routing every Publish through this
// helper makes the invariant a function-boundary guarantee.
//
// P48 will wire this in via `Std.Cmd.publish` → runtime; for now the
// helper exists so the seq-split tests can drive a publish end-to-end
// without P48's Sky-side surface.
func (a *liveApp) Publish(topic string, event SessionEvent) int {
	event.GlobalSeq = a.nextGlobalSeq()
	return a.topics.Publish(topic, event)
}

// apiRoute represents a custom handler mounted outside the TEA cycle.
// Created from Sky code via `Live.api "GET /webhook/stripe" handleStripe`.
// The Sky-side handler has signature `Request -> Task String Response`
// (the same shape Sky.Http.Server uses). The runtime constructs the
// request map and serialises the response.
type apiRoute struct {
	method  string // "GET", "POST", ...  or "" for any
	pattern string // /path with :param placeholders
	handler any    // Sky function Request -> Task String Response
	// crossSitePost: App.crossSitePost (Std_App_liveCrossSitePost) lets
	// this route take a cross-site cookie POST (apiCookieOriginGuard).
	crossSitePost bool
}

type liveRoute struct {
	path string
	page any
}

// Route constructor
func Live_route(path any, page any) any {
	return liveRoute{path: fmt.Sprintf("%v", stackShallow(path)), page: page}
}

// Live_api registers a custom HTTP handler outside the TEA cycle. Used
// for OAuth callbacks, webhooks, REST endpoints that coexist with a
// Live app. The Sky-side handler has signature
//
//	Request -> Task String Response
//
// mirroring Sky.Http.Server.
//
// `spec` is a pattern string like "GET /webhook/stripe" or
// "POST /api/upload". No method prefix = match any method.
func Live_api(spec any, handler any) any {
	s := fmt.Sprintf("%v", stackShallow(spec))
	method, pattern := "", s
	if idx := strings.Index(s, " "); idx > 0 {
		method = s[:idx]
		pattern = strings.TrimSpace(s[idx+1:])
	}
	// `api` routes are raw developer HTTP endpoints — OAuth
	// callbacks, webhooks, REST, server-to-server callbacks. They
	// carry their own auth (Bearer / HMAC) and are NOT framework-
	// cookie-authenticated, so the double-submit CSRF guard (a
	// browser-form-forgery defence for the cookie-authed TEA event
	// path) does not apply. Without this, a server-to-server POST
	// to an api route — e.g. a build-job status callback — is
	// 403'd for lacking a CSRF token it could never have. The
	// exemption is keyed by METHOD + path: "GET /feed" does not exempt
	// POST /feed. A method-less spec exempts every method.
	WithoutCsrfMethod(method, pattern)
	return apiRoute{method: method, pattern: pattern, handler: handler}
}

// dispatchRoot routes a request to:
//  1. a matching apiRoute (REST handler), OR
//  2. handleInitial (Live page render).
//
// Framework namespace guard: /_sky/* is reserved for the Sky runtime
// (event POST, SSE, console, metrics, healthz, readyz, buildinfo, etc).
// Specific /_sky/* endpoints are registered EXACT-match on the mux and
// never reach dispatchRoot. Anything that DOES reach here under /_sky/*
// is an unmounted framework path — we must return a plain 404 rather
// than fall through to the user's notFound page (which would leak the
// app's UI for typoed/probed framework URLs like /_sky/conslole).
//
// v0.16.1 PR10-F: when this *liveApp is itself a sub-app mounted under
// `/_sky/*` (e.g. the inline console at `/_sky/console`), the guard
// must NOT 404 on requests whose path matches the sub-app's own
// basePath — that prefix IS the sub-app's home. We only reject paths
// that fall under /_sky/ AND OUTSIDE the sub-app's basePath; or for
// root-mounted apps (basePath == "") any /_sky/ path.
func (app *liveApp) dispatchRoot(w http.ResponseWriter, r *http.Request) {
	if strings.HasPrefix(r.URL.Path, "/_sky/") {
		if app.basePath == "" || !pathInBasePath(r.URL.Path, app.basePath) {
			http.NotFound(w, r)
			return
		}
	}
	for _, ar := range app.api {
		if ar.method != "" && !strings.EqualFold(ar.method, r.Method) {
			continue
		}
		if params, ok := matchRoute(ar.pattern, r.URL.Path); ok {
			// Telemetry records the route template, never the raw path
			// (telemetry_url.go). An api pattern is matched against the
			// full path, so it already carries any base path.
			noteTelemetryRoute(r, ar.pattern)
			app.serveAPI(ar, params, w, r)
			return
		}
	}
	if r.Method == http.MethodGet || r.Method == http.MethodHead {
		noteTelemetryRoute(r, app.telemetryPageTemplate(r.URL.Path))
		app.handleInitial(w, r)
		return
	}
	if r.Method == http.MethodPost {
		// A form submitted before the client script runs (or with no
		// JavaScript) is a native POST to the page's own URL. No page takes a
		// POST, so it answers 303 to the same URL and the browser GETs the
		// page again; the body is not read (pagePostRedirect).
		pagePostRedirect(w, r)
		return
	}
	http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
}

// isNativePagePost reports whether r reaches this app's page dispatcher
// (dispatchRoot, mounted at "/" on mux) as a POST that no api route takes.
// The app's CSRF middleware (liveListenerHandlerFor) answers such a native
// form POST that fails the check with the same 303 dispatchRoot gives, not
// with the JSON 403. A path the mux gives to another handler (a mounted
// sub-app, the static files, a /_sky/ endpoint) is not a page.
func (app *liveApp) isNativePagePost(mux *http.ServeMux, r *http.Request) bool {
	if _, pattern := mux.Handler(r); pattern != "/" {
		return false
	}
	if strings.HasPrefix(r.URL.Path, "/_sky/") {
		return false
	}
	for _, ar := range app.api {
		if ar.method != "" && !strings.EqualFold(ar.method, http.MethodPost) {
			continue
		}
		if _, ok := matchRoute(ar.pattern, r.URL.Path); ok {
			return false
		}
	}
	return true
}

// collectLiveRoutes splits a `Live.app` cfg's routes into page routes and api
// routes. `route` and `api` BOTH return a `Route`, so both kinds arrive in the
// single `routes` list — that is the documented `Std.Live.api` shape
// (`api : String -> Handler -> Route`). Splitting them by concrete type is
// load-bearing: page routes drive the TEA render, api routes mount as raw REST
// handlers that `dispatchRoot` matches BEFORE the page fallthrough. Dropping
// the apiRoute arm here (as an older revision did) silently swallowed every api
// route placed in `routes` — GET fell through to the notFound page, POST 405'd.
// A separate `api = [...]` cfg field is also honoured for back-compat (the
// documented surface puts api routes in `routes`, so it is normally absent).
func collectLiveRoutes(cfg any) ([]liveRoute, []apiRoute) {
	var pages []liveRoute
	var apis []apiRoute
	for _, r := range asList(fieldOrNil(cfg, "Routes")) {
		switch rr := r.(type) {
		case liveRoute:
			pages = append(pages, rr)
		case apiRoute:
			apis = append(apis, rr)
		}
	}
	for _, r := range asList(fieldOrNil(cfg, "Api")) {
		if ar, ok := r.(apiRoute); ok {
			apis = append(apis, ar)
		}
	}
	return pages, apis
}

// serveAPI calls the Sky handler with a Request-like map and renders
// the returned Response.
func (app *liveApp) serveAPI(ar apiRoute, params []string, w http.ResponseWriter, r *http.Request) {
	StackGuard()
	// The admission gate's Api class (admission_http.go): over the limit,
	// 503 before the body is read; the slot is released when this returns.
	// A mutating browser request with a cookie and no Authorization header
	// must come from the app's own origin (rpc_guard.go).
	if !ar.crossSitePost {
		held, ok := apiCookieOriginGuard(w, r, ar.method, ar.pattern)
		if !ok {
			return
		}
		r = held
		defer corsHoldOf(r).release()
	}
	ticket, admitted := admissionEnter(w, admissionApi, ar.pattern)
	if !admitted {
		return
	}
	defer ticket.release()
	// The App.api body limit (body_limits.go): 1 MiB by default, raised by
	// App.withMaxBody, lowered by <PREFIX>_MAX_BODY_BYTES. Refused before
	// the body is read when the declared length passes it.
	plan := planBody(routeRef{method: ar.method, pattern: ar.pattern, kind: kindApi}, isMultipartRequest(r))
	reservation, admittedBody := admitBody(w, r, plan)
	if !admittedBody {
		return
	}
	defer reservation.release()
	body, bodyOK := readWholeBody(w, r, plan)
	if !bodyOK {
		return
	}
	// Build the SAME canonical SkyRequest the Sky.Http.Server listener passes
	// to handlers (rt.go), so every Server.* accessor works identically on the
	// Live api path — `header`, `getCookie`, `queryParam`, `param` — plus form
	// parsing and RemoteAddr. The earlier ad-hoc `map[string]any` with
	// lowercase keys was REJECTED by `asSkyRequest` (which requires a struct),
	// so `Server.header` returned Nothing for every header: a Stripe-Signature
	// webhook mounted via `Std.Live.api` could never verify its HMAC.
	skyReq := SkyRequest{
		Method:     r.Method,
		Path:       r.URL.Path,
		Body:       string(body),
		Headers:    make(map[string]any),
		Params:     make(map[string]any),
		Query:      make(map[string]any),
		Cookies:    make(map[string]string),
		Form:       make(map[string]string),
		RemoteAddr: requestPeerAddr(r),
		Host:       r.Host,
	}
	skyReq.Headers = canonicalRequestHeaders(r.Header, r.Host)
	skyReq.Cookies = requestCookieMap(r)
	for k, v := range r.URL.Query() {
		if len(v) > 0 {
			skyReq.Query[k] = v[0]
		}
	}
	// Pair each `:name` in the route pattern with its captured value.
	pi := 0
	for _, seg := range splitPath(ar.pattern) {
		if strings.HasPrefix(seg, ":") {
			if pi < len(params) {
				skyReq.Params[strings.TrimPrefix(seg, ":")] = params[pi]
			}
			pi++
		}
	}
	// Parse urlencoded form bodies so Server.formValue works.
	if r.Method == http.MethodPost || r.Method == http.MethodPut || r.Method == http.MethodPatch {
		if ct := r.Header.Get("Content-Type"); strings.HasPrefix(ct, "application/x-www-form-urlencoded") {
			if vals, err := url.ParseQuery(skyReq.Body); err == nil {
				for k, v := range vals {
					if len(v) > 0 {
						skyReq.Form[k] = v[0]
					}
				}
			}
		}
	}
	if !admissionAdmit(w, ticket, skyReq, func() string { return app.liveAdmissionSession(r) }) {
		return
	}
	// The handler is `Request -> Task Error Response`. Invoke via `SkyCall`
	// (NOT `sky_call`): `SkyCall` maps the `SkyRequest` onto the handler's
	// typed record parameter field-by-field — the same call the Sky.Http.Server
	// listener uses. `sky_call`'s stricter reflect-convert panics converting
	// `SkyRequest.Headers` (map[string]any) to a `map[string]string` field.
	// Then FORCE the task and unwrap the Result: Ok → render the Response;
	// Err → 500 with the error message. (An older serveAPI passed the un-run
	// Task straight to the renderer, which reflected the thunk and wrote a raw
	// pointer address to the wire.)
	task := SkyCall(ar.handler, skyReq)
	// A request the API origin check held runs only when a withCors on this
	// route listed its origin while the Task was built (rpc_guard.go).
	if refuseUnconfirmedCorsHold(w, r) {
		return
	}
	res := any(anyTaskInvoke(task))
	sr, isResult := res.(SkyResult[any, any])
	if isResult && sr.Tag != 0 {
		msg, ok := renderSkyError(sr.ErrValue)
		if !ok || msg == "" {
			msg = "internal server error"
		}
		w.Header().Set("Content-Type", "text/plain; charset=utf-8")
		w.WriteHeader(http.StatusInternalServerError)
		w.Write([]byte(msg))
		return
	}
	payload := res
	if isResult {
		payload = sr.OkValue
	}
	if resp, ok := asSkyResponse(payload); ok {
		// WebSocket upgrade returned from a Sky.Live `api` route. asSkyResponse
		// has already drained the pending cfg into WSUpgrade; without this
		// branch the cfg leaked forever AND the literal `__sky_ws:N` sentinel
		// was written to the client as the body. This dispatcher owns w+r, so
		// it can hijack exactly like the Sky.Http.Server dispatcher does.
		if resp.WSUpgrade != nil {
			serveWebSocketUpgrade(w, r, *resp.WSUpgrade)
			return
		}
		status := resp.Status
		if status == 0 {
			status = 200
		}
		applySkyResponseHeaders(w.Header(), r, resp)
		if resp.ContentType != "" && w.Header().Get("Content-Type") == "" {
			w.Header().Set("Content-Type", resp.ContentType)
		}
		if w.Header().Get("Content-Type") == "" {
			w.Header().Set("Content-Type", "text/plain; charset=utf-8")
		}
		w.WriteHeader(status)
		w.Write([]byte(resp.Body))
		return
	}
	// Bare / non-Response Ok value → best-effort render (defaults 200 text).
	status, headers, respBody := unpackResponse(payload)
	for k, v := range headers {
		w.Header().Set(k, v)
	}
	if w.Header().Get("Content-Type") == "" {
		w.Header().Set("Content-Type", "text/plain; charset=utf-8")
	}
	w.WriteHeader(status)
	w.Write([]byte(respBody))
}

func unpackResponse(v any) (int, map[string]string, string) {
	StackGuard()
	// Sky.Http.Server Response shape:
	//   record { status : Int, headers : Dict String String, body : String }
	rv := reflect.ValueOf(v)
	if rv.Kind() == reflect.Struct {
		status := 200
		headers := map[string]string{}
		body := ""
		if f := rv.FieldByName("Status"); f.IsValid() {
			status = AsInt(f.Interface())
		}
		if f := rv.FieldByName("Body"); f.IsValid() {
			body = fmt.Sprintf("%v", stackShallow(f.Interface()))
		}
		if f := rv.FieldByName("Headers"); f.IsValid() {
			switch m := f.Interface().(type) {
			case map[string]string:
				for k, val := range m {
					headers[k] = val
				}
			case map[string]any:
				for k, val := range m {
					headers[k] = fmt.Sprintf("%v", stackShallow(val))
				}
			case skyDictAny:
				m.dictRangeAny(func(k string, val any) bool {
					headers[k] = fmt.Sprintf("%v", stackShallow(val))
					return true
				})
			default:
				// Reflect fallback for other map types
				if f.Kind() == reflect.Map {
					for _, key := range f.MapKeys() {
						headers[fmt.Sprintf("%v", stackShallow(key.Interface()))] = fmt.Sprintf("%v", stackShallow(f.MapIndex(key).Interface()))
					}
				}
			}
		}
		// Fall back to ContentType field when Headers doesn't set it.
		// SkyResponse uses ContentType as a convenience field set by
		// Server.html / Server.json / Server.text.
		hasCT := false
		for k := range headers {
			if strings.EqualFold(k, "Content-Type") {
				hasCT = true
			}
		}
		if !hasCT {
			if f := rv.FieldByName("ContentType"); f.IsValid() {
				if s, ok := f.Interface().(string); ok && s != "" {
					headers["Content-Type"] = s
				}
			}
		}
		return status, headers, body
	}
	// Fallback: treat as raw body.
	return 200, nil, fmt.Sprintf("%v", stackShallow(v))
}

// applyRoute matches `urlPath` against app.routes and returns a new
// model with its Page field set to the matching route's page (or
// app.notFound when no route matches).
//
// Route patterns support `:name` segments (e.g. `/product/:id`). When
// a pattern has any path params, the matched page value is an ADT
// constructor function; we reflect-call it with the captured values
// in declaration order. Static routes just take the page as-is.
// matchAnyRoute reports whether `urlPath` matches a declared route.
// Used by handleInitial to distinguish real navigations from browser
// noise (favicons, devtools prefetch). Doesn't run the route — just
// answers "is this a known page?".
//
// Single-page apps (`routes = []`) treat "/" as the implicit root.
// Without this, an existing-session refresh on "/" hits the
// not-routed-AND-existing 404 guard in handleInitial — every refresh
// returns 404 even though "/" is the only page the app has. Other
// paths still 404 (browser noise like /favicon.ico shouldn't render
// the SPA), so handler-state protection survives.
func matchAnyRoute(app *liveApp, urlPath string) ([]string, bool) {
	// v0.16.1 PR10-F — sub-apps see urlPath that still includes the
	// basePath prefix (because the parent's mux dispatches the full
	// path through). For route matching we compare against the
	// "logical" path INSIDE the sub-app, which is whatever sits after
	// basePath. So /_sky/console/about routes against /about inside
	// the sub-app; /_sky/console (bare) and /_sky/console/ both route
	// against /.
	urlPath = trimBasePathPrefix(urlPath, app.basePath)
	for _, rt := range app.routes {
		if params, ok := matchRoute(rt.path, urlPath); ok {
			return params, true
		}
	}
	if len(app.routes) == 0 && urlPath == "/" {
		return nil, true
	}
	return nil, false
}

func applyRoute(app *liveApp, model any, urlPath string) any {
	model, _ = applyRouteWithParams(app, model, urlPath)
	return model
}

// v0.16.7 #417 — applyRouteWithParams is the params-returning variant
// used by dispatchRoot to extend the init `req` map with a Sky-shaped
// `params : Dict String String` keyed by the route pattern's `:name`
// segments.  The legacy `applyRoute` thin-wrapper keeps the pre-v0.16.7
// call-sites byte-identical for tests + sub-app re-entry paths.
//
// Returns the new model + the param Dict (Sky_Dict) that matched the
// route, or `nil` when no route matched.
func applyRouteWithParams(app *liveApp, model any, urlPath string) (any, any) {
	urlPath = trimBasePathPrefix(urlPath, app.basePath)
	for _, rt := range app.routes {
		if params, ok := matchRoute(rt.path, urlPath); ok {
			page := fillRoutePage(rt.page, params)
			model := writeRoutedPage(model, page)
			return model, buildRouteParamsDict(rt.path, params)
		}
	}
	// The page field belongs to the router only when the app has routes:
	// then `page` is the routes' page type and the NotFound page has it. A
	// route-less app owns no page type, so its model's `page` field (if any)
	// is the user's own field, of any type, and the runtime never writes it
	// (v0.30.0). An unknown path on such an app still answers 404
	// (matchAnyRoute), with the app's own view.
	if app.notFound != nil && len(app.routes) > 0 {
		return writeRoutedPage(model, app.notFound),
			buildRouteParamsDict("", nil)
	}
	return model, buildRouteParamsDict("", nil)
}

// buildRouteParamsDict pairs each `:name` segment in the pattern with
// the captured value at the same position.  Returns an empty Dict when
// the pattern has no `:name` segments (notFound routing, exact-match
// routes).  The Dict is the runtime representation of `Dict String
// String` — same shape as `init`'s pre-existing `req.query` field.
func buildRouteParamsDict(pattern string, values []string) any {
	d := Dict_empty()
	if pattern == "" || len(values) == 0 {
		return d
	}
	names := []string{}
	for _, seg := range splitPath(pattern) {
		if strings.HasPrefix(seg, ":") {
			names = append(names, strings.TrimPrefix(seg, ":"))
		}
	}
	for i := range names {
		if i >= len(values) {
			break
		}
		d = Dict_insert(names[i], values[i], d)
	}
	return d
}

// requestHeadersToDict folds a request's headers (the first value of each)
// into a Sky `Dict String String`, plus its Host, which net/http keeps in
// r.Host rather than r.Header. Without it `Dict.get "Host" req.headers` was
// always Nothing in an init / withRequest seed.
//
// The keys are canonical (`X-Sky-Api-Key`) whatever case the client sent, the
// same rule as every other request (canonicalRequestHeaders).
func requestHeadersToDict(r *http.Request) any {
	d := Dict_empty()
	for k, v := range canonicalRequestHeaders(r.Header, r.Host) {
		d = Dict_insert(k, v, d)
	}
	return d
}

// v0.16.8 #423 — cookiesToDict folds a request's parsed cookies into a
// Sky `Dict String String`.  Duplicate names take the last value to
// match Go's net/http.Request.Cookie() lookup order.
func cookiesToDict(cs []*http.Cookie) any {
	d := Dict_empty()
	for _, c := range cs {
		if c == nil {
			continue
		}
		d = Dict_insert(c.Name, c.Value, d)
	}
	return d
}

// v0.16.7 #418 — dispatchOnNavigate fires the optional `onNavigate :
// Page -> msg` callback after every URL-driven `applyRoute` call.
// Returns the new model + any cmd the resulting Msg's update produces;
// caller batches that cmd with whatever else it has in hand.  When
// `app.onNavigate` is nil (the default), this is a no-op pass-through.
func dispatchOnNavigate(app *liveApp, model any) (any, any) {
	if app.onNavigate == nil || app.update == nil {
		return model, nil
	}
	page := fieldOrNil(model, "Page")
	if page == nil {
		return model, nil
	}
	msg := sky_call(app.onNavigate, page)
	if msg == nil {
		return model, nil
	}
	// Sky.Live invokes update as a 2-arg function (Msg -> Model ->
	// (Model, Cmd)).  sky_call2 mirrors the normal Msg dispatch
	// site at line ~4322 — sky_call(sky_call(...)) panics here
	// because the typed-codegen path packs both params into a
	// single reflect.Call.
	res := sky_call2(app.update, msg, model)
	return tupleFirst(res), tupleSecond(res)
}

// dispatchQuery delivers a page request's query string to the app's
// Sub.onQuery leaf (sub_viewport.go): on the session's first page when the
// query is not empty, and on every page request whose query differs from the
// last one delivered. The query is client data: it is only parsed, never
// interpreted. Runs under sess.mu, like dispatchOnNavigate.
func dispatchQuery(app *liveApp, sess *liveSession, model any, rawQuery string) (any, any) {
	if app.subscriptions == nil || app.update == nil || sess == nil {
		return model, nil
	}
	if rawQuery == sess.lastQuery {
		return model, nil
	}
	toMsg := queryToMsg(sky_call(app.subscriptions, model))
	if toMsg == nil {
		return model, nil
	}
	sess.lastQuery = rawQuery
	msg := sky_call(toMsg, queryDict(rawQuery))
	if msg == nil {
		return model, nil
	}
	res := sky_call2(app.update, msg, model)
	return tupleFirst(res), tupleSecond(res)
}

// matchRoute compares a pattern like `/product/:id` against an incoming
// path. Returns the ordered list of captured segment values on success.
func matchRoute(pattern, path string) ([]string, bool) {
	patSegs := splitPath(pattern)
	pathSegs := splitPath(path)
	if len(patSegs) != len(pathSegs) {
		return nil, false
	}
	var params []string
	for i, ps := range patSegs {
		if strings.HasPrefix(ps, ":") {
			params = append(params, pathSegs[i])
		} else if ps != pathSegs[i] {
			return nil, false
		}
	}
	return params, true
}

func splitPath(p string) []string {
	// Trim leading/trailing `/` so `/a/b/` and `/a/b` match the same.
	p = strings.Trim(p, "/")
	if p == "" {
		return nil
	}
	return strings.Split(p, "/")
}

// If a route page is a function (ADT constructor expecting URL params),
// apply the captured params via sky_call; otherwise pass through.
func fillRoutePage(page any, params []string) (result any) {
	if len(params) == 0 || !isFunc(page) {
		return page
	}
	// L7: route params are captured as strings, but a Page ctor may take a typed
	// param (`AppDetailPage Int`). Coerce each string to the ctor's expected
	// param type so a typed route no longer panics deep in reflect ("using
	// string as type int"). A final recover keeps ANY residual mismatch from
	// crashing the request — it degrades to the raw page ctor, which the
	// request-level recover renders as an error rather than a hard crash.
	defer func() {
		if r := recover(); r != nil {
			logEmit(logLevelWarn, "warn",
				"Sky.Live route page fill failed; check the route's Page constructor param types",
				map[string]any{"panic": fmt.Sprintf("%v", stackShallow(r)), "params": strings.Join(params, ",")})
			result = page
		}
	}()
	curr := page
	for _, p := range params {
		if !isFunc(curr) {
			break
		}
		arg, err := coerceRouteParam(curr, p)
		if err != nil {
			// The pattern matched but this value can't be the ctor's typed param
			// (e.g. /product/abc for `ProductPage Int`). Stop filling and warn;
			// the caller falls back rather than the request crashing.
			logEmit(logLevelWarn, "warn",
				"Sky.Live route param does not match the page constructor's type; ignoring",
				map[string]any{"param": p, "error": err.Error()})
			break
		}
		curr = sky_call(curr, arg)
	}
	return curr
}

// coerceRouteParam converts a captured route-param string to the FIRST
// parameter type of the Page constructor `fn`. String / interface pass through;
// int / float / bool are parsed. Returns an error for an unconvertible value.
func coerceRouteParam(fn any, p string) (any, error) {
	ft := reflect.TypeOf(fn)
	if ft == nil || ft.Kind() != reflect.Func || ft.NumIn() == 0 {
		return p, nil
	}
	switch ft.In(0).Kind() {
	case reflect.String, reflect.Interface:
		return p, nil
	case reflect.Int, reflect.Int64, reflect.Int32:
		n, err := strconv.ParseInt(strings.TrimSpace(p), 10, 64)
		if err != nil {
			return nil, fmt.Errorf("expected an integer, got %q", p)
		}
		i, ok := intFromInt64(n)
		if !ok {
			return nil, fmt.Errorf("the integer %q is out of range", p)
		}
		return i, nil
	case reflect.Float64, reflect.Float32:
		f, err := strconv.ParseFloat(strings.TrimSpace(p), 64)
		if err != nil {
			return nil, fmt.Errorf("expected a number, got %q", p)
		}
		return f, nil
	case reflect.Bool:
		b, err := strconv.ParseBool(strings.TrimSpace(p))
		if err != nil {
			return nil, fmt.Errorf("expected a bool, got %q", p)
		}
		return b, nil
	default:
		return p, nil // let sky_call try; the recover in fillRoutePage backstops it
	}
}

// resolveLivePort decides the listen port, in strict precedence order:
//
//  1. <PREFIX>_LIVE_PORT set by the OPERATOR (shell or .env)
//  2. an explicit `Live.withPort` on the config
//  3. <PREFIX>_LIVE_PORT seeded by generated init() from sky.toml
//  4. 8080
//
// Steps 1 and 3 are the same environment variable, which is why this used to
// be wrong. Every emitted init() calls `rt.SetPortDefault(<sky.toml port>)`,
// and sky.toml's port always has a value (8000 when unset), so the variable is
// effectively ALWAYS set by the time this runs. The old code took cfg.Port and
// then let any non-empty value of that variable overwrite it, so the
// compiler-injected default beat the user's explicit `withPort` every time —
// `Live.withPort` was dead, and the behaviour inverted the precedence the
// comment right here used to claim ("cfg.Port wins over env").
//
// `SetEnvDefault` now records what it seeded, so "the operator chose this port"
// and "the compiler filled in a default" are distinguishable. Both documented
// contracts hold: sky.toml's port stays a DEFAULT that shell and .env override
// (dotenv.go), and an explicit builder call beats that default.
//
// An unparseable or non-positive env value is ignored rather than collapsing
// the port to 0, which would bind an arbitrary ephemeral port that nothing can
// discover.
func resolveLivePort(cfg any) int {
	// The three layers, ordered by the rule every Sky.Live setting now shares
	// (configLayers, live_config_precedence.go). This function used to spell
	// that order out by hand and was the ONLY one that got it right; the order
	// is now the shared one, so `withPort` cannot silently drift back out of
	// step with `withTtl` the way `withStorePath` had drifted out of step
	// with both.
	//
	// An unset optional is ABSENT from the config map (see live_config.go), so
	// a non-nil `Port` field means `withPort` was actually called.
	builder := ""
	if p := fieldOrNil(cfg, "Port"); p != nil {
		if n := AsInt(p); n >= 0 {
			// 0 asks the kernel for a free port (v0.27, for Live.serve /
			// App.serve: App.address reports the port that was bound).
			builder = strconv.Itoa(n)
		}
	}
	for _, raw := range configLayers("LIVE_PORT", builder) {
		n, err := strconv.Atoi(strings.TrimSpace(raw))
		if err != nil {
			continue
		}
		if n > 0 {
			return n
		}
		// 0 is honoured from the builder layer only: an operator or a
		// seeded default of 0 is a mistake, and falls through as before.
		if n == 0 && raw == builder {
			return 0
		}
	}
	// The floor, when nothing supplied a usable port.
	return 8080
}

// resolveBindHost decides which interface the HTTP listener binds to. It is
// SHARED by Sky.Live (Live_app, live.go) and Sky.Http.Server (Server_listen,
// rt.go) so the two listeners can never drift apart — exactly the way
// resolveLivePort is shared.
//
// Precedence (highest first):
//
//  1. <PREFIX>_HOST set by the OPERATOR (SKY_HOST by default, read through
//     skyGetenv so a custom [env] prefix routes correctly). Wins in EVERY mode
//     — an operator who names an interface means it, dev or prod.
//  2. productionFromEnv() → "" (empty host). fmt.Sprintf("%s:%d", "", port)
//     yields ":port", i.e. bind ALL interfaces (0.0.0.0 + ::) — the historical
//     behaviour of both listeners. Containers, fly.io, k8s and cloud VMs need
//     this, so preserving it byte-for-byte is the zero-risk prod choice.
//  3. otherwise (dev — ENV/SKY_ENV unset or a dev marker) → "127.0.0.1":
//     LOOPBACK only. In dev /_sky/console and /_sky/metrics are unauthenticated
//     (console_auth_v2.go, observability.go); binding them to every interface
//     exposed those surfaces to the whole LAN. Loopback is what the console's
//     own "localhost" trust assumption already claimed — this makes it true.
//
// The returned string is the host portion of the "host:port" Addr; empty means
// all interfaces, exactly as ":port" did before this function existed. The
// bindSource says which rule chose it, for the start-up bind line
// (startup_report.go).
func resolveBindHost() (string, bindSource) {
	if h := strings.TrimSpace(skyGetenv("HOST")); h != "" {
		return h, bindFromSkyHost
	}
	// A desktop window's server is for its own window only: loopback in
	// every mode (std_app_desktop.go).
	if desktopWindowActive() {
		return "127.0.0.1", bindDevDefault
	}
	if productionFromEnv() {
		return "", bindProductionDefault
	}
	return "127.0.0.1", bindDevDefault
}

// bindSource names the rule resolveBindHost applied.
type bindSource int

const (
	// bindDevDefault — ENV unset or a dev marker: loopback only.
	bindDevDefault bindSource = iota
	// bindProductionDefault — the production gate: all interfaces.
	bindProductionDefault
	// bindFromSkyHost — the operator named the interface in <PREFIX>_HOST.
	bindFromSkyHost
)

// bindAddr formats the listener Addr ("host:port") from resolveBindHost. An
// empty host yields ":port" — all interfaces — identical to the old
// fmt.Sprintf(":%d", port). An IPv6 SKY_HOST ("::1" or "[::1]") is bracketed,
// because "::1:8000" is not an address net.Listen can parse.
func bindAddr(port int) string {
	host, _ := resolveBindHost()
	return joinBindAddr(host, port)
}

// joinBindAddr is bindAddr's formatting, shared with the start-up bind line.
func joinBindAddr(host string, port int) string {
	host = strings.TrimSuffix(strings.TrimPrefix(host, "["), "]")
	if host == "" {
		return fmt.Sprintf(":%d", port)
	}
	return net.JoinHostPort(host, strconv.Itoa(port))
}

// liveListenerHandler builds the handler the Sky.Live listener serves, from
// the outside in: the loopback Host guard (host_guard.go — anti DNS
// rebinding, applied only when bindHost is loopback), panic recovery,
// observability, sliding auth, CSRF, and the mux. The Host guard is
// outermost, so a request with a foreign Host reaches no route at all — the
// dev console included.
func liveListenerHandler(mux *http.ServeMux, bindHost string) http.Handler {
	return liveListenerHandlerFor(nil, mux, bindHost)
}

// liveListenerHandlerFor is liveListenerHandler for one app: the app's own
// sliding-auth config and session transport choose the middleware. app nil
// reads the process-wide sliding config (the pre-v0.27 behaviour, kept for
// callers that build a handler without an app).
func liveListenerHandlerFor(app *liveApp, mux *http.ServeMux, bindHost string) http.Handler {
	var csrfed http.Handler
	if app != nil && app.headerSessions {
		// Header session transport: the X-Sky-Session header is the CSRF
		// defence (live_session_header.go). No double-submit cookie.
		csrfed = headerSessionCSRFWithPages(skyAssetGuard(mux, nil), func(r *http.Request) bool {
			return app.isNativePagePost(mux, r)
		})
	} else if app != nil {
		// A failed native form POST to one of the app's pages answers 303,
		// as dispatchRoot does for one that passes (isNativePagePost).
		csrfed = csrfMiddlewareWithPages(skyAssetGuard(mux, nil), func(r *http.Request) bool {
			return app.isNativePagePost(mux, r)
		})
	} else {
		csrfed = CSRFMiddleware(skyAssetGuard(mux, nil))
	}
	// Sliding-auth re-issue — mounted ONLY when Live.withAuthSliding registered a
	// config. Sits inside observability (like CSRF) so a re-issue still meters as
	// a request, and inside the auth-cookie flow it re-signs on activity. See
	// auth_sliding.go.
	authSlid := csrfed
	if app != nil {
		if app.sliding != nil {
			authSlid = authSlidingMiddlewareWith(app.sliding, csrfed)
		}
	} else if getAuthSlidingConfig() != nil {
		authSlid = AuthSlidingMiddleware(csrfed)
	}
	observed := ObservabilityMiddleware(authSlid)
	wrapped := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		// The telemetry route slot goes on here, outside the panic
		// recovery, so a panic report names the route template the app
		// found (telemetry_url.go). ObservabilityMiddleware reuses it.
		r = withTelemetryRouteSlot(r)
		defer func() {
			rec := recover()
			if rec == nil {
				return
			}
			// http.ErrAbortHandler is Go's sentinel panic value
			// that handlers use to abort cleanly without logging
			// (httputil.ReverseProxy panics with it when the
			// client disconnects mid-stream — typical for SSE).
			// Re-panic so net/http's own handler-recover (which
			// special-cases this value) finishes the abort
			// cleanly, instead of us logging it as a 500.
			if rec == http.ErrAbortHandler {
				panic(rec)
			}
			// Real panic — log to stderr so `go run` / tailing the
			// server surfaces the cause. Client still gets a
			// generic 500.
			LogRecoveredPanic("sky.live", r.Method+" "+telemetryPath(r), rec)
			w.WriteHeader(500)
			fmt.Fprint(w, "Internal Server Error")
		}()
		observed.ServeHTTP(w, r)
	})
	return hostGuardMiddleware(bindHost, securityHeadersMiddleware(wrapped))
}

// Live.app — reads a record-shaped config and starts the HTTP server.
// Blocks until the server exits.
// Live_app: Task-shaped per Task-everywhere (2026-04-24+). The
// whole "set up routes + handlers + sessions + bind port" sequence
// is wrapped in a thunk so the server start defers to the entry-
// point Task.run boundary. Calling `Live_app(cfg)` returns the
// thunk; Task.run forces it and then http.Server.ListenAndServe
// blocks (or returns Err on bind failure).
func Live_app(cfg any) any {
	return func() any {
		return liveAppRun(cfg)
	}
}

// expectedMsgAdt returns the Go type name of this app's Msg ADT, or ""
// when it cannot be determined.
//
// The source is the app's OWN `update` function signature — codegen
// emits it strongly typed, e.g.
//
//	func Main_update(v_0 Main_Msg, v_1 Main_Model_R) rt.T2[Main_Model_R, any]
//
// so `reflect.TypeOf(update).In(0)` is literally "the type the handler
// asked for". That is exactly the scope a client-supplied wire string
// must be resolved within, and taking it from the handler itself means
// there is no second declaration of the app's Msg type to drift from.
//
// Returns "" — meaning "unknown", which callers must treat as "consult
// no global registry" rather than "allow anything" — when:
//
//   - update is nil or not a function;
//   - its first parameter is `any`/an unnamed type (an un-pinned or
//     reflect.MakeFunc-adapted update);
//   - its first parameter is `rt.SkyADT`. A non-sealed ADT lowers to
//     `type Main_Msg = rt.SkyADT`, a Go ALIAS, which reflect erases —
//     the name would be "rt.SkyADT", naming the runtime's untyped bag
//     rather than any app's ADT, and would collide across every app.
//     User Msg types are sealed unless a variant field type is
//     ambiguous cross-module (rust/crates/lower/src/lower.rs
//     `should_seal_prefix` excludes only Sky_Core_/Std_/Sky_Http_),
//     so this is the rare fallback shape.
//
// The name is PACKAGE-QUALIFIED (`main.State_Msg`), because the bare Go
// type name is not unique across the process either: `rt/console_app` is
// a second Go package in every binary and its Msg is also `State_Msg`
// (it is compiled from sky-bundled/console/src/State.sky). A user app
// whose own module is `State.sky` — examples 12/13/16 — collides on the
// unqualified name. `reflect.Type.String()` is precisely that qualified
// form, and codegen emits the matching `"main."` prefix.
//
// When the signature names no type (Std.App and Live.config hand the runtime
// an `any`-typed adapter of update), the second source is declaredMsgAdt: the
// compiler's witness of the `msg` type parameter, handed over at config time
// (std_app_live_msg.go). It names the same registry key.
func (a *liveApp) expectedMsgAdt() string {
	StackGuard()
	a.msgAdtOnce.Do(func() {
		a.msgAdt = msgAdtFromUpdate(a.update)
		if a.msgAdt == "" {
			a.msgAdt = a.declaredMsgAdt
		}
	})
	return a.msgAdt
}

var skyADTReflectType = reflect.TypeOf(SkyADT{})

func msgAdtFromUpdate(update any) string {
	if update == nil {
		return ""
	}
	t := reflect.TypeOf(update)
	if t == nil || t.Kind() != reflect.Func || t.NumIn() < 1 {
		return ""
	}
	in := t.In(0)
	if in == skyADTReflectType || in.Name() == "" {
		return ""
	}
	return in.String()
}

// liveSignalShutdown is the shutdown sequence of a Sky.Live app that owns its
// process (every mode except embedded): the first SIGINT/SIGTERM/SIGHUP
// drains and releases, a second one forces the exit.
func liveSignalShutdown(sigCh chan os.Signal, srv *http.Server) {
	defer recoverGoroutineExit("Sky.Live signal shutdown", 2)
	StackGuard()

	<-sigCh
	fmt.Println("\nSky.Live shutting down…")
	// Flip readyz to 503 immediately so orchestrators (k8s /
	// fly.io / ECS) stop routing new traffic while in-flight
	// requests drain. healthz stays 200 — the process IS still
	// alive, just refusing new work.
	SetReady(false)
	// Flush pending OTel spans BEFORE killing the server so
	// in-flight requests' spans reach the collector. Bounded
	// timeout (2s VM, 500ms serverless) so we don't hang past
	// the orchestrator grace window.
	ShutdownTracing()
	// Stop the Std.Jobs worker (if started) so in-flight jobs
	// finish + the goroutine exits cleanly. Idempotent —
	// safe to call when no worker was ever spawned.
	JobsShutdown()
	// v0.16.1: drain the in-process HubExporter (and any other
	// registered shutdown hook) BEFORE srv.Close. 8 s budget
	// leaves 2 s safety within Cloud Run's 10 s grace window.
	// LIFO order — HubExporter (registered last, during boot)
	// runs first; future v0.17+ hooks fan out from here. No-op
	// when no exporter / no hooks are registered.
	//
	// v0.16.0: the inline console runs in-process, so there's
	// no child to tear down. Pre-v0.16.0 this section closed
	// srv.Close() FIRST (to drain in-flight reverse-proxy
	// requests) then ShutdownSubApps() to signal the console
	// child. Now the console handler runs on the same mux, so
	// closing the server is sufficient.
	//
	// The release phase then closes the session store — which
	// until v0.20.4 NOTHING did, so its cleanup goroutine and
	// its backing handle were left to process exit. It runs
	// after the drain deliberately: a store closed while the
	// hook chain is still flushing telemetry is a store taken
	// away from a writer. See drainAndRelease.
	drainAndRelease(8*time.Second, func() { _ = srv.Close() })
	// If srv.Close completes the listener teardown, ListenAndServe
	// returns and the function exits naturally. If something hangs,
	// a second Ctrl-C escapes via os.Exit. Without this watchdog,
	// a wedged goroutine could leave the user stuck.
	go func() {
		defer recoverGoroutineExit("Sky.Live second-signal watchdog", 130)
		<-sigCh
		fmt.Fprintln(os.Stderr, "Sky.Live: forcing exit (second SIGINT)")
		// ExitProcess, not os.Exit: this runs from a goroutine, so main's
		// `defer rt.StopEmbeddedPostgres()` never fires. Forcing past a
		// wedged HTTP shutdown must not also force past the database.
		ExitProcess(130) // 128 + SIGINT(2)
	}()
}

// isAddrInUse reports whether a listen error is a port-already-bound failure.
func isAddrInUse(err error) bool {
	return errors.Is(err, syscall.EADDRINUSE) ||
		strings.Contains(err.Error(), "address already in use")
}

// reportPortInUse prints a clear, actionable message for a bind failure so a
// server doesn't appear to "silently quit" when the port is taken. changeHint
// tells the user how to change the port for this app shape.
func reportPortInUse(port int, changeHint string) {
	fmt.Fprintf(os.Stderr,
		"\n[sky] Cannot start: port %d is already in use.\n"+
			"      Another instance is probably running, or another program holds the port.\n"+
			"      • Free it:      lsof -ti :%d | xargs kill\n"+
			"      • Or change it: %s\n\n",
		port, port, changeHint)
}

// setSecurityHeaders applies safe-by-default security headers
// (security_headers.go). A header already set is never overwritten.
func setSecurityHeaders(h http.Header) {
	securityHeaders(h)
}

// isBrowserNoisePath reports whether `p` is a path a browser or crawler
// requests automatically (favicon, service-worker probe, source-map
// fetch, .well-known discovery, static asset by extension). These must
// never trigger app.init — otherwise a fresh page load races the real
// GET / against /favicon.ico before the sky_sid cookie is set, and both
// requests run init, double-firing user-visible "initialised" logging.
func isBrowserNoisePath(p string) bool {
	switch p {
	case "/favicon.ico", "/robots.txt", "/sitemap.xml",
		"/apple-touch-icon.png", "/apple-touch-icon-precomposed.png",
		"/service-worker.js", "/sw.js", "/manifest.json":
		return true
	}
	if strings.HasPrefix(p, "/.well-known/") {
		return true
	}
	// Requests for assets by well-known extension are browser noise —
	// real page routes never end in these suffixes.
	for _, ext := range []string{".ico", ".png", ".jpg", ".jpeg", ".gif",
		".svg", ".webp", ".css", ".js", ".map", ".woff", ".woff2", ".ttf"} {
		if strings.HasSuffix(p, ext) {
			return true
		}
	}
	return false
}

func (app *liveApp) handleInitial(w http.ResponseWriter, r *http.Request) {
	StackGuard()
	// Browser-noise paths (favicons, devtools prefetch, static asset
	// probes, .well-known) 404 BEFORE session creation. Without this
	// guard, a cold page load races the real GET / against /favicon.ico:
	// both arrive before Set-Cookie is processed, both see "no session",
	// both run init — the user sees [APP] initialised twice.
	_, routed := matchAnyRoute(app, r.URL.Path)
	if !routed && isBrowserNoisePath(r.URL.Path) {
		// If staticDir is configured and the requested file exists at the
		// root of it (favicon.ico, robots.txt, apple-touch-icon.png, …),
		// serve it before 404'ing. Browsers always request /favicon.ico
		// from root, never from /static/, so without this serve-from-root
		// shortcut the user has no way to suppress the 404 short of adding
		// a `<link rel="icon">` to every page's head AND ensuring the
		// browser honours it instead of also probing the root.
		// The static mount's rules apply (static_precompressed.go): the file
		// must be inside the directory once symlinks are followed, and a
		// dotfile is not served.
		if app.staticDir != "" && serveStaticFileSafe(w, r, app.staticDir, r.URL.Path) {
			return
		}
		http.NotFound(w, r)
		return
	}

	// Reuse the existing session when the cookie maps to one. Calling
	// init() on every GET (devtools previews, prefetch, second tabs)
	// would otherwise wipe sess.handlers and break the very next event
	// POST with "handler not found". Per-session lock prevents
	// concurrent re-renders racing each other's handlers.
	//
	// pageSessionID (live_session_rotation.go) never adopts a malformed or
	// rotated-away id, and answers an old cookie inside a rotation's grace
	// window with a retry page (ok == false).
	// Header session transport: pageToken is the token the page hands the
	// client (live_session_header.go); "" in cookie mode.
	sid, pageToken, ok := app.pageSessionID(w, r)
	if !ok {
		return
	}
	// The page's tab id. A sky-nav / popstate fetch names its tab in
	// X-Sky-Tab; a full page load gets a fresh id, handed to the client in
	// the boot config. It is stamped as the ORIGIN TAB of this request, so a
	// session-id rotation started by init's or onNavigate's Cmds reaches
	// this tab only.
	pageTab := r.Header.Get("X-Sky-Tab")
	if pageTab == "" {
		pageTab = newLiveSessionID()
	}
	restoreTab := stampLiveOriginTab(pageTab)
	defer restoreTab()
	// The page's session token rides the same way, so a rotation started by
	// this request can derive the next token.
	restoreTok := stampLiveSessionToken(pageToken)
	defer restoreTok()
	app.locker.Lock(sid)
	defer app.locker.Unlock(sid)

	sess, existing := app.store.Get(sid)

	// If the URL doesn't match any registered route AND we already have
	// a live session, 404 without touching it — prevents an unknown
	// path wiping sess.handlers and breaking the next event POST.
	//
	// L10: an app that declared `withNotFound` renders its not-found
	// page on EVERY request, not only on the first request of a
	// session (a bare Go 404 replaced the whole tab and dropped the
	// runtime). Rendering it is safe for the session's other tabs: their
	// events resolve against the render they clicked on, which the
	// handler history keeps (live_view_version.go).
	if !routed && existing && sess != nil && sess.model != nil && app.notFound == nil {
		http.NotFound(w, r)
		return
	}

	var model any
	var cmd any
	var newSlot *sessionCapSlot // the session cap's slot of a new session
	fromSession := existing && sess != nil && sess.model != nil
	if fromSession {
		model = sess.model
		// App.withPersistExclude: the fields the server owns come from init
		// on every full page load, never from the session's earlier copy.
		model = app.refreshPersistExcluded(model, r, sess.stableKey())
	} else {
		// The session cap (App.withMaxSessions, conn_caps.go): a new
		// session takes a slot first. At the cap an idle session is evicted;
		// with none to evict the visitor gets 503 before init runs.
		if !existing {
			slot, admitted := app.reserveSessionSlot(w)
			if !admitted {
				return
			}
			newSlot = slot
			defer slot.release()
		}
		// v0.16.7 #417 — extend init's `req` with `params : Dict
		// String String`, keyed by the route pattern's `:name`
		// segments.  No-arg page constructors can now read URL
		// params directly from `req.params`; function-typed page
		// constructors continue to receive them positionally via
		// fillRoutePage.  Routes with no `:name` segments get an
		// empty Dict (same shape as pre-v0.16.7's missing field
		// when accessed via `Dict.get` — Maybe-typed read path).
		_, initParams := applyRouteWithParams(app, model, r.URL.Path)
		// v0.16.9 — keys lowercase for backward-compat with apps
		// doing `Dict.get "path" req` (case-sensitive Dict_get
		// kernel).  rt.Field's case-insensitive map fallback keeps
		// typed `req.path` access working.
		//
		// v0.16.8 #423 — init's `req` carries `Method` + `Headers` +
		// `Cookies` alongside #417's `Params`.
		//
		// v0.27 — and `sessionKey`: a key for this session that stays
		// the same for its whole life, including across the session-id
		// rotation at sign-in (live_session_rotation.go). Key per-session
		// data by it (or by `Live.sessionKey` from a Cmd.perform), NOT by
		// the session cookie: the cookie changes at every sign-in.
		sessKey := newLiveSessionID()
		req := map[string]any{
			"sessionKey": sessKey,
			"path":       r.URL.Path,
			"query":      r.URL.RawQuery,
			"params":     initParams,
			"method":     r.Method,
			"host":       r.Host,
			"headers":    requestHeadersToDict(r),
			"cookies":    cookiesToDict(r.Cookies()),
		}
		res := sky_call(app.init, req)
		model = tupleFirst(res)
		cmd = tupleSecond(res)
		// Zero-annotation durability (Std.App.withDurable): this is a FRESH
		// session (the session store had no live model for this sid). Restore the
		// last snapshot for this session id, so a model survives a process
		// restart / memory-store eviction whenever the sid cookie survives. A
		// no-op (returns init's model) when the app is not durable or no snapshot
		// exists. Runs before applyRoute so the current URL's page still wins.
		// The request goes along so a restore keeps the fields App.withRequest
		// derives from THIS request (not the snapshot's stale copy).
		model = app.durable.bootRequest(sid, req, model)
		// Register model types for gob encoding so DB-backed
		// session stores can decode them on future Get calls.
		gobRegisterAll(model)
		sess = &liveSession{
			sseCh:     make(chan sseFrame, sseBufferSize()),
			cancelSub: make(chan struct{}),
			done:      make(chan struct{}),
		}
		sess.sid = sid
		sess.setStableKey(sessKey)
		// The store write that holds this session gives the slot back.
		sess.capSlot.Store(newSlot)
		// A restored snapshot carries no user binding. When the revocation
		// gate is on, re-bind from the gate's own table, so the gate below
		// checks the user (and evicts a revoked one) instead of letting the
		// restored signed-in model through as an unbound session.
		if app.durable != nil {
			if uid, boundAt, ok := lookupSessionBinding(app, sid); ok {
				sess.userID = uid
				sess.boundAt = boundAt
			}
		}
		// v0.16.5 #493 — session-identity bridge. If the gate that
		// preceded this handler (MountLiveSubAppInProcessWithGate's
		// `gate` callback, e.g. hub.consoleGateApp) wrote an Identity
		// to r.Context(), stash it on the fresh session so downstream
		// kernels can read it via SessionIdentity / currentLiveSession.
		// Survives encode/decode round-trips for DB-backed stores —
		// see storableSession in live_store.go.
		if id, ok := IdentityFromContext(r.Context()); ok {
			sess.identity = id
			sess.identityValid = true
		}
	}
	// Set sid on resumes from persistent stores (which load `sess` without
	// the sid field populated). The session may already be shared, so a
	// changed id goes through setSID (an atomic), never a plain write.
	if sess.currentSID() != sid {
		sess.setSID(sid)
	}
	// PULL-model revocation: stamp the owning app (so Live.bindSessionUser can
	// persist) and auto-bind from a verified sliding-auth token `sub` on the
	// request context. sess.mu is not yet held here; bindSessionUserTo takes it.
	sess.app.Store(app)
	if sub := autoBindSubFromContext(r.Context()); sub != "" {
		app.bindSessionUserTo(sess, canonicalSub(sub), time.Now().Unix())
		// A first bind (or an account switch) moved the session to a new
		// id; this response carries the new cookie and the page the new id.
		if cur := sess.currentSID(); cur != sid {
			if app.headerSessions {
				if nt, derived := app.tokenAfterRotation(pageToken, sid); derived {
					pageToken = nt
					writeSessionToken(w, nt)
				}
			} else {
				writeSessionCookie(r, w, app.cookieNameOrDefault(), cur, app.sessionTTL)
			}
			app.tellSID(w, cur)
			sid = cur
		}
	}

	// Cycle 4 HS: stamp the session on the handler goroutine for the
	// init + view + runCmd + setupSubscriptions block so synchronous
	// kernel calls (notably Http.Stream.open invoked directly from
	// init) can resolve `currentLiveSession()`. The cleared-on-exit
	// discipline mirrors RunWithTraceContext.
	setGoroutineLiveSession(sess)
	defer clearGoroutineLiveSession()

	// Route dispatch: pick the page ADT value for this URL path and
	// splice it into model.Page via RecordUpdate. Always run so the
	// returning visitor lands on the URL they requested.
	//
	// It runs under sess.mu (below), on the model the session holds at that
	// moment. It used to run here, outside the lock, on the model read at the
	// top of this handler, and the result was then written back under the
	// lock: an update another goroutine committed in between (a Cmd.perform
	// result, a Time.every tick, a published message) was overwritten. A
	// server arm returning `Cmd.batch [ Cmd.perform … Saved, Nav.pushUrl … ]`
	// lost its Saved that way, for good (nav-e2e, release run 40381185989).
	routeAndNavigate := func(model any) any {
		model = applyRoute(app, model, r.URL.Path)
		// Opt-in Std.Analytics auto page-view. handleInitial is the single funnel
		// for every full page render (initial mount, sky-nav fetch, popstate), and
		// the session is stamped above, so this one call captures all navigations,
		// consent-gated + session-scoped. Referer gives the previous page.
		if app.analyticsPageViews {
			analyticsSetContextFor(r)
			// Attribute an already-authenticated session BEFORE the page-view, so even
			// the first render carries the user (the returning-visitor case a manual
			// `identify` in an update handler can't reach).
			analyticsApplyIdentity(app.analyticsIdentify, model)
			analyticsTrackPageViewFor(r)
		}
		// v0.16.7 #418 — onNavigate Msg dispatch after every URL-driven
		// route update.  No-op when cfg.onNavigate is nil (the default).
		// Fires on initial mount, sky-nav fetches, and popstate
		// Back/Forward — every code path that calls applyRoute reaches
		// here, so the app sees a uniform Msg on every route change.
		model, navCmd := dispatchOnNavigate(app, model)
		if navCmd != nil {
			if cmd == nil {
				cmd = navCmd
			} else {
				cmd = Cmd_batch([]any{cmd, navCmd})
			}
		}
		// Sub.onQuery (sub_viewport.go): every page request carries the
		// query, so it reaches update in the same step as the route, and
		// the page this request renders already shows it.
		model, queryCmd := dispatchQuery(app, sess, model, r.URL.RawQuery)
		if queryCmd != nil {
			if cmd == nil {
				cmd = queryCmd
			} else {
				cmd = Cmd_batch([]any{cmd, queryCmd})
			}
		}
		return model
	}
	// Hold sess.mu across the model mutation + Cmd/subscription spawn +
	// initial render so the render's write to sess.handlers cannot race
	// a Cmd.perform / Time.every goroutine's own dispatch render.
	//
	// The trap: init returns a Cmd (typically a Cmd.batch containing a
	// Cmd.perform whose Task resolves near-instantly — e.g.
	// `Cmd.perform (Time.unixMillis ()) GotNowMs`). runCmd spawns that
	// as `go app.runPerform(...)`; the goroutine acquires sess.mu and
	// calls dispatch → renderVNode(sess.handlers), REPLACING and
	// writing the same map this handler renders into at mount time.
	// This handler holds app.locker(sid) but NOT sess.mu, so the two
	// writers are guarded by different locks → fatal "concurrent map
	// writes" in renderVNode on the very first request.
	//
	// runCmd + setupSubscriptions only acquire sess.mu LAZILY inside
	// the goroutines they spawn (runPerformBody, the Time.every tick,
	// topic/stream/ws delivery) — never synchronously on this path — so
	// holding sess.mu here simply defers those goroutines' first
	// dispatch until the initial render has committed. This matches the
	// locking discipline every other render path already follows
	// (handleEvent, dispatchBatched, the SSE reconnect-resync all hold
	// sess.mu around their renderVNode call).
	sess.mu.Lock()
	// PULL-model revocation gate on the initial authed GET: a revoked/disabled
	// user's GET gets session-lost and does NOT run init Cmds or render. Placed
	// under sess.mu (the gate's precondition) but before init Cmds spawn.
	if app.accessGateBlocks(sess) {
		sess.mu.Unlock()
		writeSessionLost(w)
		return
	}
	// An existing session's model is read again here, under the lock, so
	// nothing committed since the read at the top of this handler is lost.
	if fromSession && sess.model != nil {
		model = sess.model
	}
	sess.dispatchScrolls = nil
	model = routeAndNavigate(model)
	sess.model = model
	sess.handlers = map[string]any{}

	// Subscriptions first (L8): an init Cmd.publish must reach the topic
	// this session subscribes to.
	app.setupSubscriptions(sess)
	if cmd != nil {
		app.runCmd(sess, cmd)
	}

	vn, _ := app.safeViewCall(model)
	assignSkyIDs(&vn, app.skyIDPrefixOrDefault())
	applyStyleInjections(&vn)
	body := sess.renderBody(vn)
	// Initial mount writes the full HTML directly into the HTTP
	// response below — the client receives this body as the page,
	// so it counts as BOTH "last computed" and "last shipped".
	sess.commitRender(&vn, body)
	sess.lastShippedBody = body
	// Phase 1 mirror (v0.18): a session's tabs mirror ONE shared view,
	// so a navigation (sky-nav / popstate / a new tab landing on a URL)
	// must reach the session's OTHER tabs too — otherwise they drift onto
	// a different page than the shared Model, and a later action's diff
	// (computed against the shared page) would target sky-ids that don't
	// exist in the stale tab's DOM. We fan a FULL-BODY frame (not a
	// diff): navigation is a structural change, and a full swap converges
	// any tab regardless of the page it was showing, with no diff-baseline
	// dependency. The requesting tab is excluded via X-Sky-Tab — its own
	// response already carries the new page (a bare browser load has no
	// header + no SSE yet, so it is naturally excluded). Gated on a
	// sibling tab being connected so a lone tab / first load pays nothing.
	navTab := r.Header.Get("X-Sky-Tab")
	var mirrorFrame sseFrame
	mirror := false
	if sess.hasSSEConnOtherThan(navTab) {
		mirrorFrame = sseFrame{event: "patch", data: encodeSSEFrame(sess, body)}
		mirror = true
	}
	initialView := sess.viewID
	initialSeq := sess.nextLocalSeq()
	initialScrolls := sess.takeDispatchScrolls()
	// The page carries the <html> attributes (start tag + config block), so
	// no later frame needs to send this set again (live_document.go).
	sess.takeDocChange()
	pageDocAttrs := sess.docStartTag()
	pageDoc := sess.docCfg()
	pageWidths := sess.viewportWidths
	pageWantsWidth := sess.viewportWants
	app.persistSession(sess)
	sess.mu.Unlock()
	if mirror {
		sess.fanOutFrame(mirrorFrame, navTab)
	}
	// The render id of this body: a sky-nav / popstate fetch adopts it
	// from the header, a full page load from the inline script below.
	w.Header().Set("X-Sky-View", initialView)
	w.Header().Set("X-Sky-Seq", strconv.FormatInt(initialSeq, 10))
	if len(pageWidths) > 0 {
		w.Header().Set("X-Sky-Breakpoints", breakpointsHeader(pageWidths))
	}
	if pageWantsWidth {
		w.Header().Set("X-Sky-Viewport", "1")
	}

	// The Sky Console's pages may be framed by App.withConsoleEmbedOrigin.
	securityHeadersFor(w.Header(), r.URL.Path)
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	// No third-party font is loaded and no font-family is forced.
	// Apps choose their own typography via their own stylesheet (e.g.
	// styleNode in their view, or static-served self-hosted webfonts).
	// Privacy: no Google Fonts request. Accessibility: no !important
	// override fighting app-level type choices.
	//
	// Minimal CSS reset (`liveBaseCSS`, live_core.go) zeroes out the
	// worst browser-default offenders that interact badly with Std.Ui's
	// flex-based layout: <p>/<h1>-<h6>/<button>/<input>/<a> default
	// margins + font sizes that would push everything out of position
	// otherwise. It sets a system font stack and line-height on <html>
	// only as a default, and no colour scheme. The whole visual reset
	// sits in the lowest cascade layer (`sky-reset`), so any app CSS,
	// layered or not, overrides it (issue #328).
	// Per-app CSRF token: a sub-app (basePath != "") must embed its OWN
	// token, which lives under a per-app cookie name (__sky_csrf_<basePath>),
	// not the host's __sky_csrf — otherwise the sub-app page would echo the
	// host's token and every sub-app POST would 403. The name is resolved from
	// the request path, the same rule CSRFMiddleware uses, so a standalone app
	// behind a prefix-stripping proxy (SKY_LIVE_BASE_PATH) reads the name the
	// middleware set.
	csrfToken := CurrentCsrfTokenForRequest(r)
	if csrfToken != "" {
		// The page carries this visitor's token (the inline config) and the
		// response sets the matching cookie: no shared cache may keep it.
		markPerVisitorPage(w.Header())
	}
	// devBanner is "" in production; injected as a sibling of sky-root
	// so it survives every diff/patch cycle (root replacement won't
	// blow it away) and stays pinned bottom-right via position:fixed.
	// It goes AFTER the runtime scripts, never between `</div>` and the
	// sky-live-cfg block: the client's __skyPatch strips a full-page sky-nav
	// response with /<div id="sky-root">(…)<\/div><script type="application\/json"
	// id="sky-live-cfg">/ (live_client_asset.go), and a badge
	// in that gap made the match fail, so the WHOLE document (a second
	// badge, the runtime as an inline <script>) was spliced into
	// #sky-root. See live_nav_envelope_test.go.
	// Also suppressed when this app IS itself running as a sub-app
	// (basePath != "") — the bundled Sky Console is the canonical
	// case: rendering a "🔍 Console" link inside the console itself
	// would be recursive and confusing.
	var devBanner string
	if app.basePath == "" {
		devBanner = devBannerHTML()
	}
	// When this app is mounted as a sub-app under a URL prefix
	// (e.g. /_sky/console), the inlined JS needs to know to prefix
	// its /_sky/event / /_sky/sse / /_sky/config URLs with that
	// base. We surface the prefix via a <meta> tag rather than a JS
	// variable so it's also visible to non-JS clients (e.g. SSR
	// debugging) and survives any future templating layer. Empty
	// content for root-mounted apps — the JS treats "" as "no
	// prefix" (the historical default).
	baseMeta := fmt.Sprintf(`<meta name="sky-base" content=%q>`, app.basePath)
	// App-supplied head content (Live.app cfg.head : Model -> List
	// (Html msg)). Sits AFTER the runtime's charset / viewport tags,
	// the base-reset <style> and baseMeta, so app overrides (custom
	// favicon, canonical URL, JSON-LD, per-page title, stylesheets)
	// win against the defaults. The reset comes first so its
	// `sky-reset` cascade layer is declared first and ranks lowest:
	// app CSS here wins over it at any specificity (issue #328).
	headExtra := renderAppHead(app.head, model)
	// An unknown path renders the app's NotFound page with 404, not 200 (a
	// "soft 404" is indexed as a real page and reads as healthy to a probe).
	// The body is the full page: it boots the client and its session like any
	// page, so the user can navigate away, and a sky-nav fetch patches it in
	// (the client accepts a 404 that carries X-Sky-View). Declared routes, and
	// the implicit "/" of a route-less app, stay 200.
	if !routed && app.notFound != nil {
		w.WriteHeader(http.StatusNotFound)
	}
	// pageDocAttrs is "" for an app with no Live.withDocument, so the page is
	// byte-identical to the page before the feature (live_document.go).
	fmt.Fprintf(w, "<!DOCTYPE html><html%s><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">%s%s%s</head><body><div id=\"sky-root\">%s</div>%s%s</body></html>", pageDocAttrs, liveBaseStyleTag, baseMeta, headExtra, body, livePageScriptsWithDoc(sid, app.bannerCfg, csrfToken, app.basePath, initialView, pageTab, pageToken, initialScrolls, pageWidths, pageWantsWidth, pageDoc), devBanner)
}

// renderAppHead invokes the optional `head : Model -> List (Html
// msg)` callback and serialises the returned list to a single HTML
// string ready to splice into <head>. Returns "" when `head` is
// nil (the optional-field default), when the callback returns
// nil, when the result isn't a list, or when the list is empty —
// matching the pre-feature output byte-for-byte.
//
// Each element is rendered via the same renderVNode pipeline the
// body uses, with a discarded handlers map (head nodes never have
// event bindings — `onClick`-style attrs on a <title>/<meta>/
// <link>/<script> would be a user bug, but we don't enforce it
// here; the renderer emits the sky-event attr and the JS driver
// simply never finds the element in the body).
func renderAppHead(head any, model any) string {
	if head == nil {
		return ""
	}
	result := sky_call(head, model)
	if result == nil {
		return ""
	}
	nodes := asList(result)
	if len(nodes) == 0 {
		return ""
	}
	var sb strings.Builder
	// Discardable handlers map — head elements should not produce
	// wire-event bindings (no JS driver to listen on them), and
	// each <head> serialisation is one-shot per full GET.
	handlers := map[string]any{}
	for _, n := range nodes {
		vn := HtmlToVNode(n)
		sb.WriteString(renderVNode(vn, handlers))
	}
	return sb.String()
}

// liveBaseCSS is the minimal reset injected into every Sky.Live page.
// Goals:
//  1. Zero out browser-default margins on <p>, <h1>-<h6>, <ul>, <ol>,
//     <li>, <body>, <html> so flex layout from Std.Ui isn't fighting
//     legacy editorial CSS that wants 1em vertical spacing.
//  2. Inherit font on form controls — <button> / <input> / <select>
//     / <textarea> default to a smaller browser font, which makes
//     Std.Ui buttons look out of place next to surrounding text.
//  3. box-sizing: border-box so padding adds to the slot's content
//     area rather than expanding the box. Std.Ui generates explicit
//     width/height in cells; border-box keeps that math correct.
//  4. min-height: 100vh on body so a dark-themed view fills the
//     viewport instead of leaving a white strip below the content.
//  5. Sensible default font-family (system stack, no web fetch) on
//     <html> so apps that don't set their own typography don't get
//     Times New Roman, and a design's own <html> font still inherits.
//
// NO !important is used. The visual part sits in the `sky-reset`
// cascade layer, written first in <head>, so every app style wins
// (issue #328).
// liveBaseCSS moved to live_core.go (shared, no build tag) so the Sky.Spa wasm
// client (live_wasm.go, //go:build js) injects the SAME base reset the server
// splices into <head> here — box-sizing, the flex-fill root, form/heading
// resets. Server + client share one source; see live_core.go.

// handleConfig exposes client-facing runtime config (no secrets) so the
// JS driver can adjust behaviour without recompilation. Served at
// /_sky/config.
func (app *liveApp) handleConfig(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "application/json")
	json.NewEncoder(w).Encode(stackShallow(map[string]any{
		"inputMode":    app.inputMode,
		"pollInterval": 0, // 0 = SSE only
	}))
}

// resolveInputMode resolves the input-report mode across all precedence layers
// (operator env > `Live.withInput` builder > seeded `[live] input` > default),
// with validation: the WINNING (highest-precedence non-empty) layer decides,
// and an unrecognised winner falls back to "debounce" with a warning rather
// than serving a mode the client cannot honour.
//
// Previously this read `skyGetenv("LIVE_INPUT_MODE")` directly, so a seeded
// `[live] input` default was indistinguishable from an operator override and NO
// builder could win — the same dead-builder shape `Live.withTtl` had before
// stage 3. Routing through `configLayers` gives `Live.withInput` a live layer.
func resolveInputMode(builderVal string) string {
	for _, mode := range configLayers("LIVE_INPUT_MODE", builderVal) {
		switch mode {
		case "":
			continue
		case "debounce", "blur":
			return mode
		default:
			fmt.Printf("[sky.live] WARNING: input mode %q is not recognised "+
				"(valid: debounce, blur) — using \"debounce\". "+
				"Set sky.toml [live] input, SKY_LIVE_INPUT_MODE, or Live.withInput.\n", mode)
			return "debounce"
		}
	}
	return "debounce"
}

// resolveMaxBodyBytes resolves the TEA event-body cap: the code's value
// (`Live.withMaxBodyBytes` builder > seeded legacy `[live] maxBodyBytes` >
// `def`), which the operator's <PREFIX>_LIVE_MAX_BODY_BYTES may only lower
// (v0.33.0; live_event_limits.go).
func resolveMaxBodyBytes(builderVal string, def int64) int64 {
	return resolveLowerOnlyLimit(skyEnvName("LIVE_MAX_BODY_BYTES"), builderVal, def)
}

func (app *liveApp) handleEvent(w http.ResponseWriter, r *http.Request) {
	StackGuard()
	// TEA wire format — see docs/skylive/input-authority-protocol.md
	// §Wire format. Fields added in the v0.9.3+ protocol upgrade are
	// all optional: old clients keep working, new clients opt into
	// sequenced authority by populating seq + inputState + batch.
	var req struct {
		SessionID  string                     `json:"sessionId"`
		Msg        string                     `json:"msg"`
		Args       []json.RawMessage          `json:"args"`
		HandlerID  string                     `json:"handlerId"`
		Value      string                     `json:"value"` // legacy fallback
		Seq        int64                      `json:"seq,omitempty"`
		InputState map[string]inputStateEntry `json:"inputState,omitempty"`
		Batch      []batchedEvent             `json:"batch,omitempty"`
		// Tab — client-generated per-page id (Phase 1 fan-out). Echoes
		// the SSE `?tab=` value so the dispatch broadcast can exclude the
		// originating tab (it already applied the patch on this HTTP
		// response). Empty for pre-Phase-1 clients — seq-dedup covers it.
		Tab string `json:"tab,omitempty"`
		// View — content id of the render the client's DOM showed when
		// the user acted (live_view_version.go). HandlerID resolves
		// against THAT render's handlers, never a newer one. Empty for
		// clients that predate view ids: the current render answers.
		View string `json:"view,omitempty"`
	}
	// Bound event payload. Default 5 MiB (was 1 MiB hardcoded) —
	// tiny JSON envelopes need almost nothing, but `Event.onFile` /
	// `Event.onImage` ship the file as a base64 data URL through
	// this same channel, so a 4 MiB image (~5.4 MiB base64) needs
	// the bigger headroom. Override via <PREFIX>_LIVE_MAX_BODY_BYTES
	// (or sky.toml [live] maxBodyBytes) — the fileMaxSize attr on
	// the input is the client-side guard but isn't load-bearing for
	// the server cap. Server-side validation in `update` is the
	// authoritative check; this is the upper bound on what reaches
	// the runtime at all.
	maxBody := app.maxBodyBytes
	if maxBody <= 0 {
		maxBody = 5 << 20
	}
	// v0.33.0: a declared length over the limit, or a body the memory
	// budget cannot hold, is refused before it is read; the body must
	// arrive at the minimum throughput (body_limits.go). X-Sky-Live: the
	// client drops a refused event instead of retrying it.
	w.Header().Set("X-Sky-Live", "1")
	plan := bodyPlan{route: routeRef{method: http.MethodPost, pattern: r.URL.Path, kind: kindEvent},
		limit: maxBody, builder: "Live.withMaxBodyBytes (WebConfig maxBodyBytes)"}
	reservation, admittedBody := admitBody(w, r, plan)
	if !admittedBody {
		return
	}
	defer reservation.release()
	body, bodyOK := readWholeBody(w, r, plan)
	if !bodyOK {
		return
	}
	w.Header().Del("X-Sky-Live")
	if err := json.Unmarshal(body, &req); err != nil {
		w.Header().Set("X-Sky-Live", "1")
		http.Error(w, err.Error(), 400)
		return
	}
	// SECURITY — session binding (see boundSessionID). The session COOKIE
	// is the sole authority for which session this event dispatches into;
	// req.SessionID is advisory and may only ever AGREE with it. Reading
	// the session from the body alone let anyone who learned another
	// user's sid drive that session: dispatch Msgs, mutate its Model, fire
	// its handlers, and read back the rendered view. handleSSE has always
	// required the cookie, so every functioning client already sends it.
	//
	// Session-id rotation (live_session_rotation.go): a cookie that names a
	// rotated-away id never dispatches. From the tab that rotated it is
	// exchanged for the new id on this response; from any other request it
	// gets "session-rotating" (retry) inside the grace window, then
	// session-lost.
	bs := app.resolveBoundSession(r, req.SessionID, req.Tab)
	switch bs.verdict {
	case sessionRotating:
		writeSessionRotating(w)
		return
	case sessionLost:
		writeSessionLost(w)
		return
	}
	sid := bs.sid
	// The session's event rate (App.withEventRate; live_event_limits.go).
	// A batch counts each event it carries.
	if allowed, wait := allowEvents(sid, len(req.Batch), time.Now()); !allowed {
		refuseEventRate(w, wait)
		return
	}
	sess, ok := app.store.Get(sid)
	if !ok {
		// Mark this 404 as a real Sky.Live response so the client's
		// probe (in __skyForceReopenSSE) can distinguish "session gone,
		// reload to recover" from a generic proxy-rewritten 404.
		// X-Sky-Status: session-lost is the deterministic hard-reload signal
		// (the client no longer has to sniff the response body string).
		writeSessionLost(w)
		return
	}
	// Slide the browser's cookie lifetime on every dispatch, the way
	// sessionIDNamed does on every page load ("L2"). Now that the cookie
	// gates the event channel, a long-lived page that never navigates must
	// not let the cookie lapse while the server session keeps sliding on
	// activity via touchLastSeen — that would 404 every subsequent click on
	// a session that is demonstrably alive.
	app.issueSession(w, r, sid)
	if bs.tellSid {
		app.tellSID(w, sid)
	}
	// Header mode: the token this request presented. When it names an id
	// that rotated (bs.setCookie: the rotating tab, inside the grace window)
	// the tab is handed the derived token now.
	evTok := presentedSessionToken(r)
	if app.headerSessions && bs.setCookie {
		if nt, derived := tokenThroughHopsFrom(app, evTok); derived {
			evTok = nt
			writeSessionToken(w, nt)
		}
	}
	// This tab is the ORIGIN TAB of everything this event starts: a
	// Cmd.perform that binds a user rotates the session id towards this tab
	// only.
	restoreTab := stampLiveOriginTab(req.Tab)
	defer restoreTab()
	restoreTok := stampLiveSessionToken(evTok)
	defer restoreTok()
	// PULL-model revocation: auto-bind from a verified sliding-auth token `sub`
	// (stamped on the request context by AuthSlidingMiddleware) so token apps
	// never forget to bind. No-op for session apps (they call
	// Live.bindSessionUser) and anonymous requests. bindSessionUserTo acquires
	// sess.mu, so concurrent event handlers for one session serialise on it.
	// (sess.app is set by handleInitial + dispatch under their own locks — not
	// re-set here, to avoid an unsynchronised write racing a concurrent event.)
	if sub := autoBindSubFromContext(r.Context()); sub != "" {
		app.bindSessionUserTo(sess, canonicalSub(sub), time.Now().Unix())
		if cur := sess.currentSID(); cur != sid {
			if app.headerSessions {
				if nt, derived := app.tokenAfterRotation(evTok, sid); derived {
					evTok = nt
					writeSessionToken(w, nt)
				}
			} else {
				writeSessionCookie(r, w, app.cookieNameOrDefault(), cur, app.sessionTTL)
			}
			app.tellSID(w, cur)
			sid = cur
		}
	}
	// Per-session serial mutex: prevents two concurrent event handlers
	// for the SAME session from racing each other's model updates.
	// Different sessions proceed in parallel.
	app.locker.Lock(sid)
	defer app.locker.Unlock(sid)

	// Batch path — sendBeacon flushes a sequence of pending-debounce
	// events on tab unload. Each entry is processed as if it had
	// arrived on its own, under the single sess.mu held by each
	// dispatch. The outer InputState is ingested once before the
	// batch runs so all dispatches see the final DOM values.
	if len(req.Batch) > 0 {
		sess.mu.Lock()
		sess.ingestInputState(req.InputState)
		sess.mu.Unlock()
		for _, ev := range req.Batch {
			ev.currentCookie = !bs.setCookie
			ev.req = r
			app.dispatchBatched(sess, ev)
		}
		// L7: the beacon batch mutates the model like any event; persist
		// it so a persistent store keeps the final keystrokes.
		app.persistSession(sess)
		// sendBeacon can't read the response — 204 just signals OK.
		// X-Sky-Live header is harmless here (sendBeacon ignores it) but
		// keeps the response signature consistent across all _sky/event
		// success paths.
		w.Header().Set("X-Sky-Live", "1")
		w.WriteHeader(http.StatusNoContent)
		return
	}

	sess.mu.Lock()
	// Handler maps aren't persisted across encode/decode (closures don't
	// round-trip via gob). When we get here with an empty map — a fresh
	// decode from SQLite/Postgres, or a server restart — we rebuild it
	// deterministically by re-running view() over the current model.
	// Handler IDs are <sky-id>.<event>, stable per model state.
	if len(sess.handlers) == 0 && sess.model != nil {
		sess.handlers = map[string]any{}
		vn, _ := app.safeViewCall(sess.model)
		assignSkyIDs(&vn, app.skyIDPrefixOrDefault())
		applyStyleInjections(&vn)
		body := sess.renderBody(vn)
		// Route through commitRender (Cycle 3 P40 / Gap C7) so
		// the rebuilt-handlers branch keeps prevTree +
		// lastComputedBody coherent. Previously the body was
		// discarded, so lastComputedBody pointed at whatever the
		// prior process (or prior dispatch) had written.
		sess.commitRender(&vn, body)
	}
	// Resync request: the client holds delta frames it cannot place (a
	// gap it waited out). Answer with the current view as a full body;
	// no Msg is dispatched.
	if req.Msg == "__skyResync" && req.HandlerID == "" {
		body := sess.lastComputedBody
		if body == "" || sess.prevTree == nil {
			vn, _ := app.safeViewCall(sess.model)
			assignSkyIDs(&vn, app.skyIDPrefixOrDefault())
			applyStyleInjections(&vn)
			sess.handlers = map[string]any{}
			body = sess.renderBody(vn)
			sess.commitRender(&vn, body)
		}
		sess.lastShippedBody = body
		respSeq := sess.nextLocalSeq()
		respAck := ackInputsForPrevTree(sess)
		view := sess.viewID
		body = appendLiveDocMetadata(body, sess.docKnown, sess.docAttrs)
		sess.mu.Unlock()
		writeEventHTML(w, respSeq, respAck, body, view)
		return
	}
	msg, ok := sess.resolveHandlerFor(req.View, req.HandlerID, !bs.setCookie)
	// Sub.onFragment (sub_fragment.go): the browser reports the URL fragment
	// at load and on every hashchange. It reaches `update` only through the
	// app's own `Sub.onFragment toMsg` leaf; without one it is a no-op.
	if req.Msg == "__skyFragment" && req.HandlerID == "" {
		var toMsg any
		if app.subscriptions != nil {
			toMsg = fragmentToMsg(sky_call(app.subscriptions, sess.model))
		}
		var frag string
		if len(req.Args) > 0 {
			_ = json.Unmarshal(req.Args[0], &frag)
		}
		// 204: a no-op the client never patches. An empty 200 was
		// patched in as the new view and blanked the page.
		if toMsg == nil {
			sess.mu.Unlock()
			w.Header().Set("X-Sky-Live", "1")
			w.WriteHeader(http.StatusNoContent)
			return
		}
		msg, ok = sky_call(toMsg, fragmentOf(frag)), true
	}
	// Sub.onBreakpoint / Sub.viewport (sub_viewport.go): the browser reports
	// its width when it crosses one of the widths it was given, and after a
	// resize settles when the app wants the width. The server takes the width
	// only (the client is untrusted, viewportWidthOf clamps it), computes the
	// breakpoint from the app's own leaf, and dispatches only a changed
	// breakpoint and a changed width. Both changed: the breakpoint Msg runs
	// first (preMsg), then the width Msg.
	var preMsg any
	if req.Msg == "__skyViewport" && req.HandlerID == "" {
		var reported float64
		if len(req.Args) > 0 {
			_ = json.Unmarshal(req.Args[0], &reported)
		}
		width := viewportWidthOf(reported)
		var bpToMsg, vpToMsg any
		var widths []int
		if app.subscriptions != nil {
			subs := sky_call(app.subscriptions, sess.model)
			bpToMsg, widths, _ = breakpointLeaf(subs)
			vpToMsg = viewportToMsg(subs)
		}
		sess.viewportWidths = widths
		sess.viewportWants = vpToMsg != nil
		var bpMsg, vpMsg any
		bucket := breakpointOf(width, widths)
		if bpToMsg != nil && !(sess.viewportSent && sess.viewportBucket == bucket) {
			sess.viewportSent, sess.viewportBucket = true, bucket
			bpMsg = sky_call(bpToMsg, bucket)
		}
		if vpToMsg != nil && !(sess.viewportWidthSent && sess.viewportWidth == width) {
			sess.viewportWidthSent, sess.viewportWidth = true, width
			vpMsg = sky_call(vpToMsg, width)
		}
		switch {
		case bpMsg == nil && vpMsg == nil:
			sess.mu.Unlock()
			w.Header().Set("X-Sky-Live", "1")
			w.Header().Set("X-Sky-Breakpoints", breakpointsHeader(widths))
			w.Header().Set("X-Sky-Viewport", viewportFlag(vpToMsg != nil))
			w.WriteHeader(http.StatusNoContent)
			return
		case bpMsg != nil && vpMsg != nil:
			preMsg = bpMsg
			msg, ok = vpMsg, true
		case bpMsg != nil:
			msg, ok = bpMsg, true
		default:
			msg, ok = vpMsg, true
		}
	}
	if !ok && req.Msg != "" && req.HandlerID == "" {
		// Direct-send path: the frontend called __sky_send("MsgName", args)
		// without a handler ID (e.g. an auth callback or an external JS
		// widget). Construct the ADT value directly from the constructor
		// name and arguments instead of looking up a render-time handler
		// closure. Only the constructors the app declares with
		// App.withDirectSend are accepted (live_direct_send.go).
		//
		// v0.17 sealed-iface dispatch: BuildAdtFromWire tries the
		// variant factory registry first (typed payload via
		// RegisterAdtVariant), then falls back to the legacy SkyADT
		// path (LookupAdtTag + Fields:[]any).
		//
		// req.Msg is CLIENT-SUPPLIED. It is resolved only within this
		// app's own Msg ADT, so it cannot name a constructor of any
		// other ADT linked into the binary.
		localTag := -1
		app.msgTagsMu.Lock()
		if t2, ok2 := app.msgTags[req.Msg]; ok2 {
			localTag = t2
		}
		app.msgTagsMu.Unlock()
		built, found := BuildAdtFromWire(app.msgAdtFor(sess), req.Msg, req.Args, localTag)
		// Unknown Msg name: refuse to dispatch instead of building a
		// SkyADT with Tag=-1 and letting the user's `case` fall
		// through to the exhaustiveness `Unreachable`. Caller gets a
		// clear error; the user's update never sees a malformed Msg.
		// Internal `__sky*` sentinels (e.g. `__skySessionPing` —
		// liveness probe sent by the client) are silently accepted as
		// no-ops so they don't pollute the log; the client only cares
		// about session-existence (404 vs anything else).
		if !found {
			sess.mu.Unlock()
			w.Header().Set("X-Sky-Live", "1")
			if strings.HasPrefix(req.Msg, "__sky") {
				w.WriteHeader(http.StatusNoContent) // a no-op: nothing to patch
				return
			}
			app.logUnknownMsg(req.Msg, "direct-send")
			// The name is client input: cut it like the log line.
			http.Error(w, "unknown Msg constructor: "+truncateLogName(req.Msg, unknownMsgNameMax), 400)
			return
		}
		// A real constructor the app did not declare for direct-send
		// (App.withDirectSend): refuse it before guard and update run.
		// The client cannot make a server-only Msg (a Task result) or
		// forge the payload of a view-bound action. live_direct_send.go.
		if !app.directSendAllowed(req.Msg) {
			sess.mu.Unlock()
			app.logDirectSendRefused(req.Msg, "direct-send")
			w.Header().Set("X-Sky-Live", "1")
			http.Error(w, directSendRefusedBody(req.Msg), http.StatusForbidden)
			return
		}
		msg = built
		ok = true
	}
	if !ok {
		// Session is VALID but the client's DOM references a handler ID this
		// render no longer has — a client/server VIEW DESYNC: a deploy changed
		// the view between the client's render and now (handler IDs are
		// <sky-id>.<event>, position-derived, so any view change invalidates an
		// open client's IDs), or the DOM went stale after an SSE drop. A bare
		// 404 here strands the client — __skyPostEvent can't tell it apart from
		// a proxy wedge, retries the same dead ID, and shows "disconnected"
		// until a MANUAL REFRESH.
		//
		// Instead: re-render the CURRENT view and return it. The reply refreshes
		// the client's DOM + data-sky-hid so its NEXT click matches, and
		// X-Sky-Status: desync tells the client to DROP this (un-dispatchable)
		// action rather than retry the dead handler ID. The offending action is
		// unrecoverable — its captured payload lived only in the old server-side
		// closure — which is acceptable (documented) and far better than
		// stranding the whole client. Heals in one round-trip, no SSE churn, no
		// reconnecting banner. Mirrors the empty-handlers rebuild above.
		vn, _ := app.safeViewCall(sess.model)
		assignSkyIDs(&vn, app.skyIDPrefixOrDefault())
		applyStyleInjections(&vn)
		sess.handlers = map[string]any{}
		body := sess.renderBody(vn)
		sess.commitRender(&vn, body)
		sess.lastShippedBody = body
		respSeq := sess.nextLocalSeq()
		respAck := ackInputsForPrevTree(sess)
		view := sess.viewID
		body = appendLiveDocMetadata(body, sess.docKnown, sess.docAttrs)
		sess.mu.Unlock()
		w.Header().Set("X-Sky-Status", "desync")
		writeEventHTML(w, respSeq, respAck, body, view) // also sets X-Sky-Live: 1
		return
	}
	// TEA application: if msg is a curried constructor (for onInput /
	// onSubmit / onKeyDown etc.) apply each incoming arg in order to
	// produce a concrete Msg ADT value. Falls through to the legacy
	// single-value form when only `value` was sent.
	if !IsFinalisedAdt(msg) {
		msg = applyMsgArgs(msg, req.Args, req.Value)
	}
	// Reconcile the client's view of dirty inputs into sess.inputSeqs
	// before dispatch. Step 3 activates the diff-level client-value
	// alignment that uses this state; Step 2 only records it so the
	// ackInputs response field reflects what the server has observed.
	sess.ingestInputState(req.InputState)
	// Keep a reference to the previous tree BEFORE dispatch mutates it.
	prev := sess.prevTree
	baseView := sess.viewID
	var body2 string
	if app.userMsgHook != nil {
		if (preMsg != nil && !app.userMsgHook(r, preMsg)) || !app.userMsgHook(r, msg) {
			sess.mu.Unlock()
			w.Header().Set("X-Sky-Live", "1")
			http.Error(w, "the audit event for this action could not be written, so it did not run", http.StatusServiceUnavailable)
			return
		}
	}
	if preMsg != nil {
		// One viewport report changed both the breakpoint and the width:
		// run both Msgs, keep the scrolls of both, and answer with the
		// view after both (the second dispatch returns "" when its view
		// equals the first's, which still differs from the client's).
		body1 := app.dispatch(sess, preMsg)
		scrolls1 := sess.dispatchScrolls
		body2 = app.dispatch(sess, msg)
		sess.dispatchScrolls = append(scrolls1, sess.dispatchScrolls...)
		if body2 == "" {
			body2 = body1
		}
	} else {
		body2 = app.dispatch(sess, msg)
	}
	newTree := sess.prevTree
	newView := sess.viewID
	dispatchErr := sess.takeDispatchError()
	// /_sky/event ships its reply directly down the POST response
	// (writeEventJSON / writeEventHTML below), so for the suppression
	// contract this counts as "the client received the new body".
	// Advance lastShippedBody under sess.mu so any concurrent SSE
	// producer (tick subscription, runPerformBody) reading
	// lastShippedBody picks up the post-click value and correctly
	// suppresses a redundant frame on its next tick. Skip the empty-
	// body case (no-op dispatch — body2 == "") so the field continues
	// to reflect whatever the client genuinely last received.
	if body2 != "" {
		sess.lastShippedBody = body2
	}
	// Capture outgoing protocol metadata before releasing the lock so
	// the seq reflects this session's true mutation order. Bumped once
	// per reply (including no-op replies) so the client's cross-channel
	// ordering works uniformly.
	respSeq := sess.nextLocalSeq()
	respAck := ackInputsForPrevTree(sess)
	respScrolls := sess.takeDispatchScrolls()
	// The <html> attributes after this update (live_document.go): sent to
	// the acting tab in this reply and to the other tabs in the broadcast.
	respDocChanged := sess.takeDocChange()
	respDoc, respDocKnown := sess.docAttrs, sess.docKnown
	// The breakpoint widths after this update, so a client learns a
	// Sub.onBreakpoint leaf that appeared (or changed) with this event.
	if len(sess.viewportWidths) > 0 {
		w.Header().Set("X-Sky-Breakpoints", breakpointsHeader(sess.viewportWidths))
	}
	if sess.viewportWants {
		w.Header().Set("X-Sky-Viewport", "1")
	}
	sess.mu.Unlock()
	// PULL-model revocation: the dispatch gate evicted this session (revoked /
	// disabled user). Reply session-lost so the browser clears + re-inits, and
	// DO NOT persist — a Set here would race the eviction's store.Delete and
	// (for the memory store) resurrect the corpse. The evicted flag makes
	// store.Set a no-op anyway, but returning first is unambiguous.
	if sess.evicted.Load() {
		writeSessionLost(w)
		return
	}
	// Persist the mutated session so DB-backed stores see the new
	// state. Memory store is a no-op on Set for an already-tracked sid.
	app.persistSession(sess)
	// A Cmd.perform this event started may already have bound a user and
	// rotated the session id. When this tab is the one that rotated, give it
	// the new cookie on this response rather than waiting for the SSE ticket.
	if cur := sess.currentSID(); cur != sid && req.Tab != "" {
		if a, has := app.store.getAlias(sid); has && a.inGrace(time.Now()) &&
			subtle.ConstantTimeCompare([]byte(a.Tab), []byte(req.Tab)) == 1 {
			if app.headerSessions {
				if nt, derived := app.tokenAfterRotation(evTok, sid); derived {
					writeSessionToken(w, nt)
				}
			} else {
				writeSessionCookie(r, w, app.cookieNameOrDefault(), cur, app.sessionTTL)
			}
			app.tellSID(w, cur)
		}
	}

	// Phase 1 fan-out: mirror this dispatch to the OTHER live tabs of
	// the session (same shared model) so they reflect the change without
	// waiting for their own interaction. The acting tab already applied
	// the patch via its HTTP response below — the broadcast carries the
	// SAME respSeq (client seq guard drops a duplicate) and req.Tab is
	// excluded, so the acting tab pays nothing. clientState is nil so
	// each observer tab's own __skyIsDirty authority preserves its
	// in-flight typing (identical to a Cmd.perform / tick push). Gated
	// on a sibling tab actually being connected, so the common single-
	// tab dispatch runs no extra diff/marshal. ackInputs is left nil:
	// this frame is not a response to any observer tab's input, so it
	// must not retire their dirty flags.
	if (body2 != "" || respDocChanged) && sess.hasSSEConnOtherThan(req.Tab) {
		var bpatches []Patch
		if prev != nil && newTree != nil {
			bpatches = liveDiff(prev, newTree, nil)
		}
		bbody := body2
		if bbody == "" {
			bbody = sess.lastComputedBody
		}
		bsnap := frameSnapshot{seq: respSeq, body: bbody, view: newView, base: baseView,
			doc: respDoc, docKnown: respDocKnown, docChanged: respDocChanged}
		sess.fanOutFrame(chooseSSEFrame(bsnap, prev, bpatches), req.Tab)
	}

	// dispatch returns "" when the event produced a byte-identical
	// view (no-op update). Reply with an empty patch list so the
	// client acknowledges the event without the server shipping a
	// redundant HTML frame.
	var replyDoc *[]docAttr
	if respDocKnown && respDocChanged {
		d := docWire(respDoc)
		replyDoc = &d
	}
	if body2 == "" {
		writeEventJSONDoc(w, respSeq, req.Seq, respAck, nil, newView, baseView, dispatchErr, respScrolls, replyDoc)
		return
	}
	// When we have a prior tree we can reply with a minimal patch set
	// (preserving unrelated DOM state client-side). On first interaction
	// (prev == nil) or when the tree shape changed so drastically that
	// every patch is a full-HTML replace anyway, fall back to the full
	// innerHTML body.
	//
	// IMPORTANT: an empty patch list is a valid + correct outcome of
	// input-authority alignment — the model advanced (e.g. controlled
	// `value` attr now matches what the user already has), the server's
	// view differs from the client's last DOM, but `clientStateFromRequest`
	// (the I5 alignment) recognises every diff as already-known and drops
	// it. We MUST NOT treat empty patches as "diff failed, send full
	// HTML" — doing so would replace the entire sky-root, recreating
	// every input and blanking uncontrolled fields like password. Empty
	// patches → empty JSON ack with up-to-date seq/ackInputs metadata,
	// same shape as the byte-identical (body2 == "") branch above.
	// `patchesAreFullReplace([])` returns false (length-1 check), so
	// empty patches pass through to writeEventJSON.
	if prev != nil && newTree != nil {
		patches := liveDiff(prev, newTree, clientStateFromRequest(req.InputState))
		if !patchesAreFullReplace(patches) {
			writeEventJSONDoc(w, respSeq, req.Seq, respAck, patches, newView, baseView, dispatchErr, respScrolls, replyDoc)
			return
		}
	}
	writeEventHTML(w, respSeq, respAck, appendLiveDocMetadata(body2, respDocKnown, respDoc), newView, respScrolls)
}

// writeEventJSON emits the structured /_sky/event response envelope:
// {seq, respondingTo, ackInputs, patches}. patches may be nil/empty.
// The three protocol fields survive alongside the legacy `patches` key
// so pre-upgrade clients continue to deserialise cleanly.
func writeEventJSON(w http.ResponseWriter, seq, respondingTo int64, ackInputs map[string]int64, patches []Patch) {
	writeEventJSONView(w, seq, respondingTo, ackInputs, patches, "", "", "")
}

// writeEventJSONView is writeEventJSON plus the view identity of the
// reply: `view` is the content id of the render the patches bring the
// DOM to, `base` the id they were diffed against (the client applies
// them only on top of that render). errRef, when set, is the ref of a
// classified dispatch panic the client shows as a banner (L12).
func writeEventJSONView(w http.ResponseWriter, seq, respondingTo int64, ackInputs map[string]int64, patches []Patch, view, base, errRef string, scrolls ...[]liveScrollDelivery) {
	var s []liveScrollDelivery
	if len(scrolls) != 0 {
		s = scrolls[0]
	}
	writeEventJSONDoc(w, seq, respondingTo, ackInputs, patches, view, base, errRef, s, nil)
}

// writeEventJSONDoc is writeEventJSONView plus the "doc" operation: the new
// set of <html> attributes when this event changed it (live_document.go).
func writeEventJSONDoc(w http.ResponseWriter, seq, respondingTo int64, ackInputs map[string]int64, patches []Patch, view, base, errRef string, scrolls []liveScrollDelivery, doc *[]docAttr) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("X-Sky-Live", "1")
	payload := map[string]any{
		"seq":     seq,
		"patches": patches,
	}
	if patches == nil {
		payload["patches"] = []any{}
	}
	if respondingTo > 0 {
		payload["respondingTo"] = respondingTo
	}
	if ackInputs != nil {
		payload["ackInputs"] = ackInputs
	}
	if view != "" {
		payload["view"] = view
	}
	if base != "" {
		payload["base"] = base
	}
	if errRef != "" {
		payload["error"] = errRef
	}
	if len(scrolls) != 0 {
		payload["scrolls"] = scrolls
	}
	if doc != nil {
		payload["doc"] = *doc
	}
	_ = json.NewEncoder(w).Encode(stackShallow(payload))
}

// writeEventHTML emits the full-body fallback. Protocol metadata rides
// in headers so the client can update its seq bookkeeping without
// parsing the HTML — X-Sky-Seq (single counter) and X-Sky-Ack-Inputs
// (JSON-encoded map, absent when empty).
func writeEventHTML(w http.ResponseWriter, seq int64, ackInputs map[string]int64, body string, view string, scrolls ...[]liveScrollDelivery) {
	h := w.Header()
	if view != "" {
		h.Set("X-Sky-View", view)
	}
	h.Set("Content-Type", "text/html")
	h.Set("X-Sky-Live", "1")
	h.Set("X-Sky-Seq", strconv.FormatInt(seq, 10))
	if ackInputs != nil {
		if b, err := json.Marshal(ackInputs); err == nil {
			h.Set("X-Sky-Ack-Inputs", string(b))
		}
	}
	if len(scrolls) != 0 {
		body = appendLiveScrollMetadata(body, scrolls[0])
	}
	_, _ = w.Write([]byte(body))
}

// dispatchBatched processes one entry from eventRequest.Batch. The
// locking discipline and handler-lookup rules mirror the single-event
// path; the only difference is no response is produced (sendBeacon
// discards it), and any SSE side effects flow through sess.sseCh.
// Failures are swallowed — a batch arrives on tab-unload so there's
// no user-visible place to surface them.
func (app *liveApp) dispatchBatched(sess *liveSession, ev batchedEvent) {
	StackGuard()

	sess.mu.Lock()
	if len(sess.handlers) == 0 && sess.model != nil {
		sess.handlers = map[string]any{}
		vn, _ := app.safeViewCall(sess.model)
		assignSkyIDs(&vn, app.skyIDPrefixOrDefault())
		applyStyleInjections(&vn)
		body := sess.renderBody(vn)
		// Route through commitRender (Cycle 3 P40 / Gap C7) so
		// the rebuilt-handlers branch keeps prevTree +
		// lastComputedBody coherent — same shape as the
		// handleEvent rebuild above.
		sess.commitRender(&vn, body)
	}
	msg, ok := sess.resolveHandlerFor(ev.View, ev.HandlerID, ev.currentCookie)
	if !ok && ev.Msg != "" && ev.HandlerID == "" {
		// v0.17 sealed-iface dispatch (mirrors handleEvent above).
		localTag := -1
		app.msgTagsMu.Lock()
		if t2, ok2 := app.msgTags[ev.Msg]; ok2 {
			localTag = t2
		}
		app.msgTagsMu.Unlock()
		built, found := BuildAdtFromWire(app.msgAdtFor(sess), ev.Msg, ev.Args, localTag)
		// Unknown Msg name — same defence as the single-event path
		// above. Silently drop (this is the batched/tab-unload path
		// so there's no response channel to surface the error).
		// `__sky*` sentinels are silently accepted as no-ops too.
		if !found {
			sess.mu.Unlock()
			if !strings.HasPrefix(ev.Msg, "__sky") {
				app.logUnknownMsg(ev.Msg, "batched")
			}
			return
		}
		// Same allowlist as the single-event path (App.withDirectSend).
		if !app.directSendAllowed(ev.Msg) {
			sess.mu.Unlock()
			app.logDirectSendRefused(ev.Msg, "batched")
			return
		}
		msg = built
		ok = true
	}
	if !ok {
		sess.mu.Unlock()
		return
	}
	if !IsFinalisedAdt(msg) {
		msg = applyMsgArgs(msg, ev.Args, ev.Value)
	}
	// Capture lastShippedBody BEFORE dispatch so we can suppress a
	// byte-identical view (symmetric with runPerformBody + the
	// Time.every SSE producer — v0.15.14 / v0.15.17). Comparing
	// against lastShippedBody (not lastComputedBody) means the
	// suppression contract is about the wire, not about dispatch's
	// internal post-render write. Without this gate a beacon-driven
	// tab-unload dispatch that produces no view change still ships
	// a redundant SSE frame to other observers of the session.
	prevShipped := sess.lastShippedBody
	// Cycle 3 P50a / Gap C11: capture prevTree BEFORE dispatch so the
	// SSE producer can diff against the tree the client last saw.
	prevTreeBeforeDispatch := sess.prevTree
	if app.userMsgHook != nil && ev.req != nil && !app.userMsgHook(ev.req, msg) {
		sess.mu.Unlock()
		return
	}
	body2 := app.dispatch(sess, msg)
	newTreeAfterDispatch := sess.prevTree
	// Bump localSeq once per batched entry so any SSE frame pushed as a
	// side effect carries a unique seq. Each dispatch that mutates the
	// view is its own observable event.
	//
	// Cycle 3 P41 / Gap C6: snapshot the wire metadata (seq +
	// ackInputs + body) under sess.mu, then release the lock BEFORE
	// the JSON marshal. The marshal is CPU-bound and was previously
	// blocking every other dispatcher on this session for the entire
	// encode. Advancing lastShippedBody stays under the lock so the
	// suppression decision is atomic with the seq bump — two
	// concurrent dispatches can never both decide "ship" on the same
	// prior-shipped body.
	var snap frameSnapshot
	var patches []Patch
	var haveFrame bool
	if (body2 != "" && body2 != prevShipped) || sess.hasDispatchScrolls() || sess.docDirty {
		snap = sess.prepareDispatchFrameSnapshot(body2)
		sess.lastShippedBody = body2
		if prevTreeBeforeDispatch != nil && newTreeAfterDispatch != nil {
			// Cycle 3 P50a / Gap C11: structural diff for SSE
			// transport. clientState is nil here — batched tab-
			// unload dispatch happens without fresh inputState
			// from the now-unloading tab; observers in OTHER tabs
			// rely on __skyApplyPatches' dirty-input authority
			// filter to preserve their own in-flight typing.
			patches = liveDiff(prevTreeBeforeDispatch, newTreeAfterDispatch, nil)
		}
		haveFrame = true
	}
	sess.mu.Unlock()
	// Push to other subscribers (other tabs, SSE listeners). The
	// originating tab has already unloaded so the frame is for anyone
	// else observing the session. Marshal happens here, outside the
	// lock — see frameSnapshot doc above for the rationale.
	if haveFrame {
		// Cycle 3 P50a / Gap C11: ship event:patches when the diff
		// is small, falling back to event:patch for first-render or
		// full-replace shapes.
		frame := chooseSSEFrame(snap, prevTreeBeforeDispatch, patches)
		select {
		case sess.sseCh <- frame:
		default:
			// Cycle 3 P42 / Gap C14: buffer full; drop + count.
			// Buffer capacity is SKY_LIVE_SSE_BUFFER (default 16).
			recordSseDrop(sess.currentSID())
			sess.markAllConnsOutOfSync() // #9: ingress drop — every connection missed this frame
		}
	}
}

// patchesAreFullReplace: a single Patch targeting the root that just
// replaces HTML is no better than returning the body directly — keep the
// HTML fast-path for those cases.
func patchesAreFullReplace(patches []Patch) bool {
	return len(patches) == 1 && (patches[0].HTML != nil || patches[0].Replace != nil) && patches[0].ID == "r"
}

// dispatch: run update with msg, process cmd, reset subs, re-render view.
// MUST be called with sess.mu held.
//
// When the Live.app config includes a `guard : Msg -> Model -> Result String ()`
// function, we run it BEFORE update. An `Err reason` short-circuits the
// update and surfaces `reason` on model.Notification so the user sees
// why their action was rejected. `Ok ()` proceeds normally.
//
// A msgDecodeError value arriving here (from applyMsgArgs rejecting a
// wire-level type mismatch, e.g. a radio's onInput sending a boolean
// into a String -> Msg constructor) drops the event: no update runs,
// no model mutation, no re-render. The error has already been logged
// with useful context at the dispatch boundary.
//
// update/view/guard panics are recovered here as a last-line defence
// so one malformed handler can't crash the session; the view simply
// falls back to its last rendered body.
func (app *liveApp) dispatch(sess *liveSession, msg any) (body string) {
	StackGuard()
	sess.dispatchScrolls = nil
	if _, bad := msg.(msgDecodeError); bad {
		// applyMsgArgs already logged the specific mismatch. Return "" so
		// the client sees an empty patch list (no visible change) and
		// session state stays consistent.
		return ""
	}
	// Cycle 4 HS: stamp the session pointer onto the calling
	// goroutine so kernels invoked from `update` / `view` /
	// `runCmd` (notably Http.Stream.open / close) can resolve the
	// CURRENT session for streams registry lookup. Cleared on exit
	// — symmetric with RunWithTraceContext's discipline.
	setGoroutineLiveSession(sess)
	defer clearGoroutineLiveSession()
	// Stamp the owning app so a session-scoped kernel (Live.bindSessionUser)
	// invoked from this dispatch can reach app.store to persist its binding.
	sess.app.Store(app)
	// PULL-model revocation gate. This is the ONE chokepoint every mutation
	// path funnels through (handleEvent, Cmd.perform completion, Time.every
	// ticks, pub/sub + stream subscribers), so gating here covers all of them:
	// a Revoked/Disabled verdict evicts the session and BLOCKS the update, so a
	// revoked session mutates nothing and fires no effect. Returns "" (an empty
	// patch) so callers ship no frame; handleEvent additionally detects the
	// eviction (sess.evicted) and replies session-lost.
	if app.accessGateBlocks(sess) {
		return ""
	}
	// Step 5 — diff-based Msg logging. Snapshot the pre-update
	// model + start time so ObserveMsgLog (called near the end of
	// dispatch) can decide whether to emit a log line. Lifecycle
	// marker (Step 6) detected here too.
	msgLogCtx := BeginMsgLogForSession(msg, sess.model, sess.currentSID())
	if app.quietTelemetry {
		// The update and the spans it opens run under a trace context
		// that is not sampled, so nothing of this dispatch is recorded.
		defer app.quiet()()
	}

	var dispatchErr error
	var finalCmd any
	// Snapshot the pre-dispatch view invariants so a panic anywhere in
	// the body (update, view-render, runCmd, setupSubscriptions) can
	// roll them back. Without this, a panic AFTER `sess.prevTree = &vn`
	// (line ~2594) but BEFORE `sess.lastComputedBody = body` (line
	// ~2618) leaves the two fields desynced: prevTree pointing at the
	// new (possibly partial) render and lastComputedBody still on the
	// prior-good body. The next dispatch's diff baseline would then
	// use a stale tree — typically harmless, but the asymmetry is
	// fragile and the audit (Cycle 3 P35 residual c) flagged it as
	// obscuring the intent of the recovery path. We restore both
	// fields so the failed dispatch is observably a no-op for the
	// suppression + diff layers.
	//
	// lastShippedBody is NOT snapshotted here because dispatch never
	// writes it — its contract is "last thing sent to the wire",
	// owned by the SSE producer callers (dispatchBatched,
	// runPerformBody, the tick goroutine). A panic mid-dispatch has
	// definitionally not shipped anything, so lastShippedBody stays
	// at whatever the last successful SSE emission set it to.
	prevTreeOnEntry := sess.prevTree
	prevComputedOnEntry := sess.lastComputedBody
	handlersOnEntry := sess.handlers
	gensOnEntry := sess.handlerGens
	// The render this dispatch's delta frames are diffed against.
	sess.dispatchBase = sess.viewID
	sess.lastDispatchErr = ""
	defer func() {
		if r := recover(); r != nil {
			sess.dispatchScrolls = nil // a rolled-back render owns no commands
			// L8: a recovered dispatch panic used to write ONLY to stderr — an
			// operator would never grep it, and a DETERMINISTIC panic for a
			// given Msg turned that control into a permanently silent no-op
			// ("dead button"). Emit a structured Error log (visible in Std.Log +
			// the console + metrics) with a correlation errId, and surface a
			// user-visible notification so the click isn't silently swallowed.
			errId := newErrId()
			rawMsg := fmt.Sprintf("%v", stackShallow(r))
			kind, hint := classifyPanic(rawMsg)
			logEmit(logLevelError, "error",
				"Sky.Live dispatch panic: "+kind+" (ref "+errId+") — "+hint,
				map[string]any{
					"errId":     errId,
					"panicKind": kind,
					"panicMsg":  rawMsg,
					"hint":      hint,
					"stackFrame": panicStackForLog("sky.live.dispatch",
						"Msg dispatch", r, capturePanicStack(), 8),
				})
			// The update() that panicked never assigned a new model (Sky models
			// are immutable), so sess.model is the valid pre-dispatch value — a
			// pure RecordUpdate to set the notification is safe. Guard with a
			// nested recover so a struct model without a Notification field can
			// never turn this recovery into a crash. Surfaces on the next render
			// (this dispatch is dropped).
			func() {
				defer func() { _ = recover() }()
				sess.model = RecordUpdate(sess.model, map[string]any{
					"Notification":     "Something went wrong (ref " + errId + ")",
					"NotificationType": "error",
				})
			}()
			// L12: the Notification field above only exists when the app
			// declared one. Tell every tab of the session directly, so the
			// user always sees that the action failed.
			sess.pushDispatchError(errId)
			body = ""
			dispatchErr = fmt.Errorf("dispatch panic (ref %s): %v", errId, stackShallow(r))
			// Roll back the view invariants. The current dispatch has
			// failed; the prior valid prevTree / lastComputedBody must
			// remain the source of truth for the next dispatch's
			// suppression and diff baseline. Route through commitRender
			// (Cycle 3 P40 / Gap C7) so the rollback path follows the
			// same atomic-pair contract as every other write site.
			sess.handlers = handlersOnEntry
			sess.handlerGens = gensOnEntry
			sess.commitRender(prevTreeOnEntry, prevComputedOnEntry)
		}
		if !app.quietTelemetry {
			ObserveMsgLog(msgLogCtx, sess.model, finalCmd, dispatchErr)
		}
	}()

	if app.guard != nil && isFunc(app.guard) {
		g := sky_call2(app.guard, msg, sess.model)
		// guard returns Result: Ok _ (allow) or Err "reason" (reject).
		if isErrResult(g) {
			reason := extractErrResultValue(g)
			sess.model = RecordUpdate(sess.model, map[string]any{
				"Notification":     reason,
				"NotificationType": "error",
			})
			// Mark as error outcome for the Msg log so guard
			// rejections surface as warnings (caller-visible
			// auth/permission failures).
			dispatchErr = fmt.Errorf("guard rejected: %v", stackShallow(reason))
			return app.renderView(sess)
		}
	}
	// Cache the SkyName→Tag mapping from every dispatched message so
	// direct-send events (__sky_send) can construct correctly-tagged
	// ADTs at runtime. Normal handler-dispatched events always carry
	// the codegen-assigned tag; direct-send events arrive with Tag -1.
	// v0.17 sealed-iface ADT: variant structs carry tag + name via
	// methods, NOT fields — `unwrapADTShape` returns the right pair
	// for either the SkyVariant interface or the legacy SkyADT struct.
	if name, tag, _, ok := unwrapADTShape(msg); ok && tag >= 0 {
		app.msgTagsMu.Lock()
		app.msgTags[name] = tag
		app.msgTagsMu.Unlock()
	}
	// A Msg that reaches update names the app's Msg ADT (direct-send
	// scoping when update's signature does not; live_direct_send.go).
	app.learnMsgAdt(msg)
	// Tier 1 auto-trace: wrap the TEA update in a Msg span. This is
	// the causal middle layer — DB / Http / Auth child spans opened
	// by the update body nest under "msg <Name>", so a trace shows
	// which Msg triggered which queries. The span's trace id is
	// stamped onto the Msg log entry (msgLogCtx.TraceID) so the log
	// line and its trace share one correlation id.
	result, msgTraceID := WithMsgSpanTraced(msgDisplayName(msg),
		func() any { return sky_call2(app.update, msg, sess.model) })
	msgLogCtx.TraceID = msgTraceID
	sess.model = tupleFirst(result)
	// Zero-annotation durability: snapshot the new model for this session id
	// after each update (fire-and-forget; write-if-newer, so a lost race cannot
	// regress the stored state). A no-op when the app is not durable.
	app.durable.persist(sess.currentSID(), sess.model)
	cmd := tupleSecond(result)
	finalCmd = cmd
	sess.handlers = map[string]any{}
	vn, _ := app.safeViewCall(sess.model)
	assignSkyIDs(&vn, app.skyIDPrefixOrDefault())
	applyStyleInjections(&vn)
	body = sess.renderBody(vn)
	// Commit prevTree + lastComputedBody as one atomic step (Cycle 3
	// P40 / Gap C7). Previously this was two separate writes — prevTree
	// here, lastComputedBody after runCmd + setupSubscriptions — which
	// left a window where the two fields could be observed desynced
	// (handled by the panic-rollback snapshot above, but fragile).
	//
	// runCmd + setupSubscriptions don't read prevTree or
	// lastComputedBody synchronously (they spawn goroutines that
	// acquire sess.mu later), so consolidating the write here is
	// behaviourally equivalent to the prior split and tightens the
	// invariant window.
	//
	// No-op suppression: previously we short-circuited on
	// `body == sess.prevBody` (byte-equality) so a Time.every tick
	// without view-reachable state changes wouldn't push a redundant
	// HTML frame. That was load-bearing on map iteration order being
	// random — once renderVNode's attr/event loops were sorted
	// (v0.15.x deterministic-HTML fix) the byte-check started firing
	// for cases where the diff path's input-authority alignment
	// expected to see a patch flow, freezing live keypress dispatch.
	//
	// The HTTP /_sky/event path uses the diff result (diffTrees, with
	// I5 client-state alignment) to decide whether to ship patches at
	// all — a true no-op produces an empty patch list, which already
	// routes through writeEventJSON without an SSE frame. The Time.every
	// SSE producer at setupSubscriptions checks `body != ""` to skip
	// pushing a frame, so we keep that contract: returning the body
	// unconditionally here means the SSE callsite continues to ship
	// frames per tick, but the client's __skyHandleResponse uses the
	// seq guard + focus-preserving splice so a redundant frame is a
	// bandwidth cost (~150 bytes/tick), not a correctness break.
	//
	// lastShippedBody is intentionally NOT written here — that's the
	// SSE producer's job (post-P39 / Gap C2). Suppression callers
	// compare against the last value the client actually received,
	// not against this just-computed value.
	sess.commitRender(&vn, body)
	// Re-evaluate subscriptions based on the new model BEFORE running
	// the Cmds (L8): a Cmd.publish in this update must reach a topic
	// subscription this same update opened (the sender's own echo).
	app.setupSubscriptions(sess)
	// Process Cmds (may spawn goroutines)
	app.runCmd(sess, cmd)
	return body
}

// renderView: re-render from current session model without updating
// the model (used by dispatch when guard short-circuits).
//
// Routes through commitRender (Cycle 3 P40 / Gap C7) so the guard-
// rejected path keeps prevTree + lastComputedBody coherent.
// Previously this wrote ONLY prevTree, leaving lastComputedBody
// pointing at the prior dispatch's body even though the just-
// rendered tree had just replaced prevTree — a silent contract
// break the audit explicitly flagged.
func (app *liveApp) renderView(sess *liveSession) string {
	sess.handlers = map[string]any{}
	vn, _ := app.safeViewCall(sess.model)
	assignSkyIDs(&vn, app.skyIDPrefixOrDefault())
	applyStyleInjections(&vn)
	body := sess.renderBody(vn)
	sess.commitRender(&vn, body)
	return body
}

// safeViewCall wraps the user's `view` function with a defer/recover
// so a single panic (e.g. rt.Coerce mismatch on a record-update
// result, missing field on a polymorphic any, divide-by-zero in a
// view-time computation) doesn't drop the whole Sky.Live session.
//
// Hardens the navigation/view path: panics in user code are caught,
// logged structurally, and the session continues with a degraded
// "render error" notice. The user's next dispatch (re-click, browser
// reload) runs view again from a clean state.
//
// Before this defer/recover, a single bad Coerce in a typed-record
// codegen site (e.g. RecordUpdate-then-Coerce[T]) would crash the
// dispatch goroutine — Sky.Live's session was effectively destroyed
// until full page reload AND the user had no diagnostic. With this
// wrapper the panic becomes a structured log + a visible-but-
// recoverable error notice on the page.
//
// Returns the rendered VNode and `panicked=true` when the wrapper
// caught a panic. Callers don't need to special-case the panicked
// path — the fallback VNode renders cleanly through the same
// assignSkyIDs / applyStyleInjections / renderVNode pipeline.
//
// See memory/sky_navigation_panic_class.md for the structural
// root cause (Sky's reflect-based Coerce sites grow per-render +
// any one panicking takes down the whole session).
func (app *liveApp) safeViewCall(model any) (VNode, bool) {
	StackGuard()
	var vn VNode
	var panicked bool
	func() {
		defer func() {
			if r := recover(); r != nil {
				panicked = true
				reason := fmt.Sprintf("%v", stackShallow(r))
				// Structured log for ops dashboards (Sky Console, OTel).
				// In dev the stack is included so the panic site is
				// grep-able from the journalctl / Cloud Logging stream;
				// in production it goes to .skylog/panic.log instead of
				// into the aggregated stream. logEmit fires immediately
				// (no Task wrap) since we're already inside the
				// deferred recover.
				logEmit(logLevelError, "error", "sky.live.view.panic",
					map[string]any{
						"reason": reason,
						"stack_head": panicStackForLog("sky.live.view",
							"view(model)", r, capturePanicStack(), 20),
					},
				)
				vn = renderViewPanicFallback(reason)
			}
		}()
		vn = HtmlToVNode(sky_call(app.view, model))
	}()
	// L10c: view(model) MUST be deterministic — the same model must produce the
	// same tree, because handler IDs (assignSkyIDs) and the SSE diff both key off
	// tree structure. A view that reads Time.now/Random/Uuid.v4, or iterates a
	// raw Go map (instead of Dict.toList, which sorts), reshapes the tree across
	// renders → handler drift + diff churn. In dev, render once more and warn if
	// the shape differs. Dev-only, env-gated, logOnce.
	if !panicked && viewDeterminismCheckEnabled() {
		func() {
			defer func() { recover() }() // a 2nd-render panic must not break serving
			vn2 := HtmlToVNode(sky_call(app.view, model))
			var a, b strings.Builder
			vnodeShapeSig(vn, &a)
			vnodeShapeSig(vn2, &b)
			if a.String() != b.String() {
				logOnce("view-nondeterministic", func() {
					logEmit(logLevelWarn, "warn",
						"Sky.Live view(model) is NON-DETERMINISTIC — the same model produced "+
							"different trees. Handler IDs and SSE diffs will drift (stale clicks, "+
							"lost patches). Likely cause: Time.now / Random / Uuid.v4 called inside "+
							"view, or iterating a raw Go map instead of Dict.toList. Move nondeterminism "+
							"into update (Cmd) and keep view a pure function of the model.",
						nil)
				})
			}
		}()
	}
	return vn, panicked
}

// viewDeterminismCheckEnabled — the L10c check is OPT-IN (default OFF), enabled
// with SKY_LIVE_VIEW_DETERMINISM_CHECK=1/on/true, and never in production. It's
// opt-in rather than default-on-in-dev because it renders view(model) a SECOND
// time to compare — which doubles the side effects of any IMPURE view (the exact
// thing it detects). A developer debugging drift turns it on deliberately; it
// must never perturb normal dev/test runs.
func viewDeterminismCheckEnabled() bool {
	if productionFromEnv() {
		return false
	}
	switch strings.ToLower(strings.TrimSpace(skyGetenv("LIVE_VIEW_DETERMINISM_CHECK"))) {
	case "1", "on", "true", "yes":
		return true
	default:
		return false
	}
}

// vnodeShapeSig writes a deterministic structural signature of a VNode tree:
// kind, tag, text, sorted attr key=value pairs, and event NAMES (handler
// presence, NOT the closure values — those are per-render pointers and would
// false-positive), recursively. SkyID is intentionally excluded (not yet
// assigned at view-call time).
func vnodeShapeSig(vn VNode, b *strings.Builder) {
	StackGuard()
	b.WriteString(vn.Kind)
	b.WriteByte('|')
	b.WriteString(vn.Tag)
	b.WriteByte('|')
	b.WriteString(vn.Text)
	b.WriteByte('|')
	if len(vn.Attrs) > 0 {
		keys := make([]string, 0, len(vn.Attrs))
		for k := range vn.Attrs {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		for _, k := range keys {
			b.WriteString(k)
			b.WriteByte('=')
			b.WriteString(vn.Attrs[k])
			b.WriteByte(',')
		}
	}
	b.WriteByte('|')
	if len(vn.Events) > 0 {
		evk := make([]string, 0, len(vn.Events))
		for k := range vn.Events {
			evk = append(evk, k)
		}
		sort.Strings(evk)
		for _, k := range evk {
			b.WriteString(k)
			b.WriteByte(',')
		}
	}
	b.WriteByte('{')
	for i := range vn.Children {
		vnodeShapeSig(vn.Children[i], b)
	}
	b.WriteByte('}')
}

// renderViewPanicFallback produces a self-contained VNode that
// renders a small "Render error" banner inline with the page chrome.
// The fallback CANNOT call any user code — it only emits literal
// VNode values built from Go strings. The recovery is local to ONE
// dispatch; the next dispatch re-runs view normally.
//
// Visible to the user as a dark-mode-aware error notice with the
// panic reason embedded (truncated to 200 chars to keep the UI
// readable when the reason is a long stack frame).
func renderViewPanicFallback(reason string) VNode {
	short := reason
	if len(short) > 200 {
		short = short[:200] + "…"
	}
	style := "background:#3a1f24;color:#ffb3b3;" +
		"border:1px solid #6b3438;border-radius:6px;" +
		"padding:14px 18px;margin:16px;" +
		"font:13px/1.5 ui-monospace,Menlo,monospace;"
	return VNode{
		Kind: "element",
		Tag:  "div",
		Attrs: map[string]string{
			"style": style,
			"role":  "alert",
		},
		Children: []VNode{
			{
				Kind: "element",
				Tag:  "strong",
				Attrs: map[string]string{
					"style": "color:#ff7a7a;",
				},
				Children: []VNode{vtext("Render error")},
			},
			vtext("  "),
			vtext(short),
			{
				Kind: "element",
				Tag:  "div",
				Attrs: map[string]string{
					"style": "margin-top:8px;color:#a0a0aa;font-size:11px;",
				},
				Children: []VNode{
					vtext("This dispatch's view panicked — the session " +
						"survived. Refresh the page or trigger a new " +
						"action to retry."),
				},
			},
		},
	}
}

// firstLines returns the first N lines of s — used to keep log
// stack-head fields compact in the structured log.
func firstLines(s string, n int) string {
	count := 0
	for i, c := range s {
		if c == '\n' {
			count++
			if count >= n {
				return s[:i]
			}
		}
	}
	return s
}

// runCmd processes a Cmd value, spawning goroutines for Cmd.perform.
// Goroutines dispatch their result back through dispatch via SSE.
func (app *liveApp) runCmd(sess *liveSession, cmd any) {
	StackGuard()
	c, ok := cmd.(cmdT)
	if !ok {
		return
	}
	switch c.kind {
	case "none":
		return
	case "batch":
		for _, sub := range c.batch {
			app.runCmd(sess, sub)
		}
	case "perform":
		// Capture the triggering request's FULL trace context from
		// the CURRENT goroutine (the dispatch path about to spawn
		// the Task goroutine). The ctx carries both the OTEL span
		// (so the Task's spans nest under the request) and the Sky
		// request-id (so logs correlate). Without this the spawned
		// goroutine is untracked.
		parentCtx := CurrentTraceContext()
		// Concurrency note (goroutine-audit B5 — bound shipped 2026-08-18).
		// This spawn stays fire-and-forget (`go`), so it never blocks the
		// caller — which may be holding sess.mu (dispatch → runCmd at the
		// `runCmd(sess, cmd)` call inside dispatch). The CONCURRENCY BOUND
		// lives inside runPerform (a per-session + global permit acquired
		// before the trace/session wrappers), NOT here: acquiring at the
		// submit site would block a held sess.mu.
		//
		// The bound is deadlock-free precisely because THIS spawn is
		// fire-and-forget. An earlier version of this comment claimed a
		// per-session semaphore "would DEADLOCK" because a perform's
		// toMsg → update can emit more Cmd.perform — but the parent never
		// JOINS the child it spawns here, so it never holds a permit while
		// blocked on a descendant acquiring one. The dependent-perform
		// chain queues against the caps; it does not cycle. (Task.parallel
		// fans out below the perform layer and consumes no permit, so
		// parallel-fetch is not serialised.) See runPerform for the full
		// argument.
		// goSky: a panic net for everything outside performMsg's own
		// recover (the permits, the stamps, the dispatch of the Msg).
		// runPerform re-stamps the parent's trace context and the session.
		task, toMsg := c.task, c.toMsg
		goSky("Cmd.perform", func() { app.runPerform(sess, task, toMsg, parentCtx) })
	case "publish":
		// Cycle 3 P48: Std.Cmd.publish dispatch. Route every publish
		// through app.Publish so the "one bump per publish, BEFORE
		// fan-out" invariant (design doc §3.2) is a function-boundary
		// guarantee — never open-coded at the call site.
		//
		// app.topics may be nil for tests that build a bare liveApp
		// (no store), in which case publish is a no-op. Production
		// apps always have a store + cached broker (see liveApp wiring
		// in newLiveApp / Live_app).
		if app.topics == nil {
			return
		}
		app.Publish(c.topic, SessionEvent{
			Payload: c.payload,
			Origin:  sess.currentSID(),
		})
	case "publishNoEcho":
		// Cycle 4 NE / issue #359 — same dispatch as "publish" but
		// the broker SKIPS delivery to subscribers whose ownerSid
		// matches sess.sid (i.e. the publisher's own session). Pair
		// with a direct model update for the "instant feedback for
		// publisher" pattern without paying the broker round-trip.
		if app.topics == nil {
			return
		}
		app.Publish(c.topic, SessionEvent{
			Payload:    c.payload,
			Origin:     sess.currentSID(),
			SkipOrigin: true,
		})
	case "island":
		// Cmd.toIsland: push the command to every tab of the session as the
		// SSE event "island" (island_core.go). The client queues it until the
		// island with that id is mounted, so a command sent in the same update
		// that first renders the island still arrives. Non-blocking like
		// every producer; a command a full buffer drops is never lost
		// silently: it is numbered, and the tab resyncs the island
		// (live_island_delivery.go).
		ic, ok := islandCmdOf(c)
		if !ok {
			return
		}
		sess.pushIslandCmd(ic)
	case "scroll":
		if command, ok := scrollCmdOf(c); ok {
			sess.recordScroll(command)
		}
	case "nav":
		// Std.Nav.pushUrl / replaceUrl: the tab that caused this update moves
		// its address bar (live_nav_delivery.go). A URL off this site is
		// refused here, with a classified error, and never sent.
		nc, ok := navCmdOf(c)
		if !ok {
			return
		}
		if why := navTargetError(nc.URL); why != "" {
			logNavRejected(nc, why)
			return
		}
		sess.pushNav(nc, currentLiveOriginTab())
	}
}

// performSemGlobal bounds the TOTAL number of Cmd.perform effects running
// concurrently across every session on this process. Sized
// clampInt(GOMAXPROCS*8,64,512): generous enough that normal multi-tenant
// load never queues, so the cap only bites under a storm — where queuing is
// the correct backpressure against OOM / DB-pool exhaustion, not a latency
// regression on healthy traffic. Paired with the per-session performSem so
// the global permits can't all be captured by one busy session.
var performSemGlobal = make(chan struct{}, clampInt(runtime.GOMAXPROCS(0)*8, 64, 512))

// perfSem lazily makes and returns the per-session perform permit channel.
// sync.Once is zero-value-ready, so this is correct on ANY liveSession
// regardless of whether it came from the init() constructor or a
// resume-from-store decode — no construction-site has to remember to wire it.
func (sess *liveSession) perfSem() chan struct{} {
	StackGuard()
	sess.performSemOnce.Do(func() {
		sess.performSem = make(chan struct{}, clampInt(runtime.GOMAXPROCS(0), 4, 16))
	})
	return sess.performSem
}

func (app *liveApp) runPerform(sess *liveSession, task any, toMsg any, parentCtx context.Context) {
	StackGuard()
	// Concurrency bound (goroutine-audit B5 follow-up). Acquire a
	// per-session permit, then a global one, BEFORE stamping any
	// goroutine-local trace/session state below — so a perform that parks
	// on a full permit (or bails because its session was evicted) carries
	// no sync.Map stamps while it waits.
	//
	// Deadlock-free by construction: a perform's toMsg → update can emit
	// MORE Cmd.perform, but that spawn is fire-and-forget (`go runPerform`
	// in runCmd's "perform" arm) — the parent never JOINS the child, so it
	// never holds a permit while blocked on a descendant acquiring one. The
	// dependent-perform chain QUEUES against the caps; it does not cycle.
	// Task.parallel fans out below this layer (its goroutines call SkyCall
	// directly, not runPerform) so parallel-fetch consumes no permit and is
	// never serialised by these caps.
	//
	// Session-FIRST then global: a single session can hold at most its
	// sub-cap (perfSem) of goroutines waiting on the global permit, so a
	// backlogged session can't pin global permits idle behind its own
	// throttle. Releases are deferred (LIFO → global first, then session).
	//
	// This bounds concurrent effect WORK (the expensive resource: DB conns,
	// effect memory, CPU) — the plan-sanctioned "release-on-done" option. A
	// hard bound on the raw PARKED-submitter goroutine count would need a
	// worker pool that submits Cmds out from under sess.mu; that is a larger
	// refactor, deliberately not folded in here.
	sessDone := sess.done // snapshot once (race-clean; matches the :6524 idiom)
	ssem := sess.perfSem()
	select {
	case ssem <- struct{}{}:
	case <-sessDone:
		return
	}
	defer func() { <-ssem }()
	select {
	case performSemGlobal <- struct{}{}:
	case <-sessDone:
		return
	}
	defer func() { <-performSemGlobal }()

	// Stamp the parent request's trace context on this goroutine so
	// kernels running inside the Task (Db.query, Http.get, Log.info,
	// …) emit spans + logs correlated to the user's request. Cleared
	// on exit so the sync.Map entry doesn't leak past goroutine
	// recycling.
	//
	// Cycle 4 HS: also stamp the live session so Http.Stream.open
	// invoked INSIDE the Task (the canonical pattern — open in the
	// Task that Cmd.perform spawns, dispatch returned StreamId via
	// the result Msg) registers the stream handle on the OWNING
	// session. Without this stamp the stream becomes orphaned and
	// markDone can't sweep it.
	RunWithTraceContext(parentCtx, func() {
		StackGuard()
		runWithLiveSession(sess, func() {
			app.runPerformBody(sess, task, toMsg)
		})
	})
}

// performMsg runs a Cmd.perform's Task and its toMsg on this goroutine and
// returns the Msg. C-1b: this goroutine is spawned by `go app.runPerform`,
// so a panic here (a classified DivisionByZero or CoerceFailure in the Task,
// or one re-raised from a Task.parallel branch) used to end the whole server
// process. It is recovered here: the classified panic is logged with an
// errId, the session's tabs get the skyerror banner, and the Msg is dropped
// (ok false). No Msg can be built instead: the Task's error type is the
// app's own, and a panic is not a value of it.
func (app *liveApp) performMsg(sess *liveSession, task any, toMsg any) (msg any, ok bool) {
	defer func() {
		r := recover()
		if r == nil {
			return
		}
		errId := newErrId()
		rawMsg := fmt.Sprintf("%v", stackShallow(r))
		kind, hint := classifyPanic(rawMsg)
		logEmit(logLevelError, "error",
			"Sky.Live Cmd.perform panic: "+kind+" (ref "+errId+") — "+hint,
			map[string]any{
				"errId":     errId,
				"panicKind": kind,
				"panicMsg":  rawMsg,
				"hint":      hint,
				"stackFrame": panicStackForLog("sky.live.perform",
					"Cmd.perform", r, capturePanicStack(), 8),
			})
		sess.mu.Lock()
		sess.pushDispatchError(errId)
		sess.mu.Unlock()
		msg, ok = nil, false
	}()
	StackGuard()

	// task is a Sky Task — a zero-arg func() any returning SkyResult.
	// Wrap its execution in a cmd.perform span (Tier 1 auto-trace).
	if app.quietTelemetry {
		defer app.quiet()()
	}
	result := WithCmdSpan("perform", func() any { return sky_call(task, nil) })
	// toMsg : Result err a -> Msg — convert result to Msg
	return sky_call(toMsg, result), true
}

func (app *liveApp) runPerformBody(sess *liveSession, task any, toMsg any) {
	msg, ok := app.performMsg(sess, task, toMsg)
	if !ok {
		return
	}
	// Push update through locked dispatch, then emit an SSE frame
	// carrying the session-wide seq. Keeping frame construction under
	// the same lock as dispatch means the seq reflects the actual
	// mutation order even when other goroutines dispatch concurrently.
	sess.mu.Lock()
	// Compare against lastShippedBody — the last body the client
	// actually received — so a perform whose dispatch byte-equals
	// what the client already has doesn't push a redundant frame.
	prevShipped := sess.lastShippedBody
	// Capture prevTree BEFORE dispatch so the structural diff can run
	// against the tree the client last saw, not the post-dispatch one.
	// Cycle 3 P50a / Gap C11: the SSE channel now ships either a full
	// HTML body OR a structural patch envelope depending on what
	// diffTrees produces (see chooseSSEFrame below).
	prevTreeBeforeDispatch := sess.prevTree
	body := app.dispatch(sess, msg)
	newTreeAfterDispatch := sess.prevTree
	// Cycle 3 P41 / Gap C6: capture (seq, body, ackInputs) under
	// sess.mu via prepareFrameSnapshot, then release the lock and
	// run JSON marshal outside. The previous shape held the mutex
	// across encodeSSEFrame's marshal (~200µs for a 50 KB body on
	// M1), stalling every other dispatcher on the session for the
	// full encode. lastShippedBody is advanced under the lock so
	// concurrent producers (Tick goroutine, dispatchBatched) see a
	// coherent prior-shipped value when they take their snapshot.
	var snap frameSnapshot
	var patches []Patch
	var haveFrame bool
	if (body != "" && body != prevShipped) || sess.hasDispatchScrolls() || sess.docDirty {
		snap = sess.prepareDispatchFrameSnapshot(body)
		sess.lastShippedBody = body
		if prevTreeBeforeDispatch != nil && newTreeAfterDispatch != nil {
			// Cycle 3 P50a / Gap C11: compute the structural diff
			// against the tree the client last saw. clientState is
			// nil here — SSE-pushed renders are server-initiated
			// (Cmd.perform completion / Time.every tick), no fresh
			// inputState arrives from the client. The client-side
			// authority filter in __skyApplyPatches still drops
			// value/checked/selected attrs on dirty inputs, so
			// in-flight typing is preserved without server-side
			// clientState alignment.
			patches = liveDiff(prevTreeBeforeDispatch, newTreeAfterDispatch, nil)
		}
		haveFrame = true
	}
	sess.mu.Unlock()
	// L7: a Cmd.perform completion mutates the model; persist it.
	app.persistSessionQuiet(sess)
	if !haveFrame {
		return
	}
	// Marshal outside the lock. chooseSSEFrame picks event:patches
	// (structural diff) vs event:patch (legacy full body) based on
	// the diff result. Both paths run JSON marshalling outside the
	// lock — wire-format equivalence with the pre-P50a shape is
	// preserved for the fallback (legacy) path.
	frame := chooseSSEFrame(snap, prevTreeBeforeDispatch, patches)
	select {
	case sess.sseCh <- frame:
	default:
		// Cycle 3 P42 / Gap C14: channel full; drop + count.
		// Buffer capacity is SKY_LIVE_SSE_BUFFER (default 16).
		recordSseDrop(sess.currentSID())
		sess.markAllConnsOutOfSync() // #9: ingress drop — every connection missed this frame
	}
}

// rotateCancelSub closes the current per-dispatch cancel channel and installs
// a fresh one, under cancelSubMu.
//
// The unlock is DEFERRED, and that is the point of the helper rather than an
// incidental style choice. `close` on an already-closed channel panics — which
// is the exact race Bug #339 introduced this mutex to prevent, so it is the
// one operation here most likely to. Written inline with a manual
// `cancelSubMu.Unlock()`, that panic escaped the unlock and left cancelSubMu
// held for the lifetime of the process: every later dispatch on the session
// blocks here forever on a mutex nobody will release, the tab freezes, and the
// recover in `dispatch` reports the panic while the session it happened on is
// already unrecoverable.
//
// Found while fixing the Time.every ticker below, which carried the same fault
// in the same shape — a lock taken across an operation that can panic, with
// the unlock on the happy path only. It is the same defect class as the
// periodic-goroutine one and is fixed here for the same reason.
func (sess *liveSession) rotateCancelSub() {
	sess.cancelSubMu.Lock()
	defer sess.cancelSubMu.Unlock()
	close(sess.cancelSub)
	sess.cancelSub = make(chan struct{})
}

// flattenSubs walks a Sub value, recursing into "batch", and appends
// every non-batch leaf (kind = "every", "subscribeTopic", "none", …)
// to `out`. Pure walk — no I/O, no registry touch. Used by
// setupSubscriptions to demux multi-shape Sub.batch results into the
// per-kind dispatch arms.
//
// Cycle 3 P48 / docs/skylive/pubsub-design.md §3.3 + §4.1: pub/sub
// subscriptions arrive co-mingled with Time.every via Sub.batch, so
// the runtime now walks the batch list instead of insisting on a
// single Sub.every. Pre-P48 behaviour pinned by
// live_store_delete_test.go continues to work because a bare
// Sub.every (the existing common case) lands in flatSubs verbatim.
func flattenSubs(s any, out []subT) []subT {
	StackGuard()
	sub, ok := s.(subT)
	if !ok {
		return out
	}
	if sub.kind == "batch" {
		for _, child := range sub.batch {
			out = flattenSubs(child, out)
		}
		return out
	}
	out = append(out, sub)
	return out
}

// setupSubscriptions: re-evaluate subscriptions for the new model.
//
// Two subscription kinds (post-P48):
//
//   - "every" — Time.every interval Msg. Cancel-and-replace each
//     dispatch via sess.cancelSub (the goroutine selects on it).
//     A bare Sub.every (the existing common case) keeps its pre-P48
//     shape.
//
//   - "subscribeTopic" — Std.Sub.subscribeTopic topic toMsg. Diff-mode:
//     compute (added, removed) vs sess.activeSubs; cancel only
//     `removed`, subscribe only `added`. Topics in the intersection
//     keep their existing channel + goroutine so no broadcast falls
//     in the gap (design doc §4.1).
//
// Sub.batch composes them — `subscriptions = \model -> Sub.batch [
// Sub.every 1000 Tick, Sub.subscribeTopic "chat" ChatMsg ]` is the
// canonical multi-source shape.
func (app *liveApp) setupSubscriptions(sess *liveSession) {
	// Cancel existing ticker (Time.every always rebuilds; pub/sub
	// uses its own per-topic cancels stored in sess.activeSubs).
	//
	// Bug #339: serialise the close-then-reassign under
	// cancelSubMu so two concurrent callers can't both observe the
	// same `sess.cancelSub` pointer and double-close it. In
	// production the outer dispatch sites hold sess.mu so they
	// already serialise, but test fixtures and any future
	// non-dispatch caller need the contract enforced on the field
	// itself. The crit-section is tiny (one close, one make) so
	// contention is negligible even under tight Time.every ticks.
	sess.rotateCancelSub()

	if app.subscriptions == nil {
		sess.viewportWidths = nil
		sess.viewportWants = false
		// No subscriptions at all → tear down anything that was
		// previously active (e.g. user returned Sub.subscribeTopic
		// last dispatch, returns Sub.none / no subscriptions fn now).
		app.applyTopicSubsDiff(sess, nil)
		app.applyEverySubsDiff(sess, nil)
		app.applySourceSubsDiff(sess, nil)
		return
	}
	subResult := sky_call(app.subscriptions, sess.model)
	leaves := flattenSubs(subResult, nil)
	_, sess.viewportWidths, _ = breakpointLeaf(subResult)
	sess.viewportWants = viewportToMsg(subResult) != nil

	// Partition leaves by kind: every Sub.every (SA-4 — all of them, not
	// only the first), any number of Sub.subscribeTopic entries, any
	// number of Sub.subscribeStream entries (one per active Http.Stream).
	desired := map[string]subT{}
	desiredStreams := map[int64]subT{}
	// v0.15.46: WebSocket subs keyed by `<socketID>:<wsKind>` so the
	// four onMessage/onOpen/onClose/onError variants coexist per
	// socket.
	desiredWs := map[string]subT{}
	// Source leaves (Process.events, Watch.changes) keyed by sourceKey.
	desiredSources := map[string]subT{}
	for i := range leaves {
		leaf := leaves[i]
		switch leaf.kind {
		case "subscribeTopic":
			// Last-write-wins per topic — a user binding two decoders
			// to the same topic in one dispatch is a misuse; we take
			// the last entry deterministically rather than panicking.
			desired[leaf.topic] = leaf
		case "subscribeStream":
			// Last-write-wins per streamID — same rationale as topics.
			desiredStreams[leaf.streamID] = leaf
		case "subscribeWebSocket":
			key := fmt.Sprintf("%d:%s", leaf.socketID, leaf.wsKind)
			desiredWs[key] = leaf
		case "subscribeSource":
			// Last-write-wins per source, like topics.
			if leaf.sourceKey != "" {
				desiredSources[leaf.sourceKey] = leaf
			}
		}
	}

	// Apply pub/sub diff BEFORE the Time.every reconcile so a single
	// dispatch's worth of work touches the registry once + lands on a
	// coherent activeSubs map.
	app.applyTopicSubsDiff(sess, desired)
	app.applyStreamSubsDiff(sess, desiredStreams)
	app.applyWsSubsDiff(sess, desiredWs)
	app.applySourceSubsDiff(sess, desiredSources)

	// Time.every — reconciled by interval (K4): a timer still requested
	// keeps running with its phase across dispatches, instead of being
	// cancelled and restarted by every update (which starved a slow
	// timer whenever a faster event arrived more often than it fired).
	app.applyEverySubsDiff(sess, leaves)
}

// runTimeEvery is the Time.every ticker loop. Split out of
// setupSubscriptions so the regression gate drives the REAL loop —
// the same periodic.Config production builds — rather than a copy of it
// that could drift.
//
// The loop is periodic.Every, so the recover is scoped to ONE TICK. This
// goroutine used to carry no recover at all: a panic out of `dispatch` —
// which runs generated Sky code, so a compiler defect or a kernel edge case
// reaches it — killed the ticker permanently AND, because the cycle held
// sess.mu across a manual Unlock, left the session mutex locked forever. The
// tab froze for the process lifetime on Sky's pinned default app shape, with
// nothing in the logs. See timeEveryTick for the lock discipline that makes a
// recovered tick safe.
func (app *liveApp) runTimeEvery(sess *liveSession, toMsg any, interval time.Duration, cancel, done <-chan struct{}) {
	reg := &everyReg{}
	reg.toMsg.Store(everyToMsg{fn: toMsg})
	app.runTimeEveryReg(sess, reg, interval, cancel, done)
}

// runTimeEveryReg is runTimeEvery for a reconciled timer: each tick
// reads the Msg constructor the LATEST `subscriptions` result supplied.
func (app *liveApp) runTimeEveryReg(sess *liveSession, reg *everyReg, interval time.Duration, cancel, done <-chan struct{}) {
	defer recoverGoroutine("Sub.every timer")
	periodic.Every(periodic.Config{
		Name:     "live.time-every",
		Interval: interval,
		Stop:     cancel,
		AlsoStop: done,
		Report:   periodicReport,
		Work: func(t time.Time) error {
			app.timeEveryTick(sess, reg.currentToMsg(), t, cancel, done)
			return nil
		},
	})
}

// timeEveryTick runs ONE Time.every tick: dispatch under the session lock,
// then ship the frame outside it.
//
// # The lock discipline, and why it is the point of this split
//
// The dispatch half holds sess.mu. It used to be written inline in the ticker
// goroutine with a manual `sess.mu.Unlock()` after the dispatch, and no
// recover anywhere. Adding a per-cycle recover WITHOUT fixing that would have
// converted a permanent wedge into a different permanent wedge: the tick would
// survive, and every later tick — and every user interaction, and every SSE
// resync — would block forever on a mutex the panicking tick never released.
//
// timeEveryDispatch therefore takes the lock with `defer sess.mu.Unlock()`, so
// the unlock happens on the panicking path as well as the normal one. That is
// what `TestTimeEveryPanicLeavesTheSessionMutexAcquirable` asserts, and it is
// the assertion that matters most in this file.
//
// `stopped` are the timer's own stop signals (its cancel and the session's
// done). A tick that woke before an `update` stopped its timer waits on
// sess.mu while that update runs; once it holds the lock it checks them and
// dispatches nothing if the timer was stopped meanwhile. Without the check a
// `Tick` reached `update` after the `Stop` that removed its `Sub.every`, so
// the model moved on after the app said it would not (the islands e2e saw
// `ticks` advance once past its last value).
func (app *liveApp) timeEveryTick(sess *liveSession, toMsg any, t time.Time, stopped ...<-chan struct{}) {
	snap, patches, prevTree, haveFrame, ran := app.timeEveryDispatch(sess, toMsg, t, stopped)
	if !ran {
		return
	}
	// L7: a tick mutates the model; a persistent store must see it.
	app.persistSessionQuiet(sess)
	// Suppress SSE write when the tick didn't change the view — prevents
	// Time.every from pushing an identical HTML frame every interval.
	if !haveFrame {
		return
	}
	// Cycle 3 P50a / Gap C11: chooseSSEFrame picks event:patches vs
	// event:patch per render.
	frame := chooseSSEFrame(snap, prevTree, patches)
	select {
	case sess.sseCh <- frame:
	default:
		// Cycle 3 P42 / Gap C14: Time.every tick fired but the SSE consumer
		// is wedged or slow; drop + count. Next tick's view-equality check
		// (or the next user dispatch) supersedes anyway.
		recordSseDrop(sess.currentSID())
		sess.markAllConnsOutOfSync() // #9: ingress drop — every connection missed this frame
	}
}

// timeEveryDispatch is the locked half of one tick. `defer sess.mu.Unlock()`
// is load-bearing — see timeEveryTick.
func (app *liveApp) timeEveryDispatch(sess *liveSession, toMsg any, t time.Time, stopped []<-chan struct{}) (
	snap frameSnapshot, patches []Patch, prevTreeBeforeDispatch *VNode, haveFrame bool, ran bool) {
	sess.mu.Lock()
	defer sess.mu.Unlock()
	// The timer is stopped under sess.mu (applyEverySubsDiff runs inside
	// dispatch), so this read is ordered after any update that stopped it.
	for _, c := range stopped {
		if c == nil {
			continue
		}
		select {
		case <-c:
			return snap, patches, nil, false, false
		default:
		}
	}
	ran = true
	msg := toMsg
	// If toMsg is a function, call it with current time millis
	if isFunc(msg) {
		msg = sky_call(toMsg, t.UnixMilli())
	}
	// Capture lastShippedBody BEFORE dispatch so we can detect a tick whose
	// update produced a view that byte-equals what the client already has (the
	// typical Time.every shape — heartbeat polling, once-per-second refresh,
	// etc.). Suppression lives at the SSE callsite (not inside dispatch)
	// because the HTTP /_sky/event response path needs the body to compute
	// structural patches; only the SSE tick can safely silence-drop when the
	// view didn't move.
	prevShipped := sess.lastShippedBody
	// Cycle 3 P50a / Gap C11: capture prevTree BEFORE dispatch so the
	// structural diff can run against the tree the client last saw.
	prevTreeBeforeDispatch = sess.prevTree
	body := app.dispatch(sess, msg)
	newTreeAfterDispatch := sess.prevTree
	// Cycle 3 P41 / Gap C6: snapshot under the lock, then release before the
	// JSON marshal. Time.every ticks on every session that subscribes — the
	// lock-held marshal previously serialised through sess.mu at every
	// interval, amplifying contention on busy sessions. Advancing
	// lastShippedBody stays under the lock so the next tick's prevShipped read
	// sees the up-to-date value.
	if (body != "" && body != prevShipped) || sess.hasDispatchScrolls() || sess.docDirty {
		snap = sess.prepareDispatchFrameSnapshot(body)
		sess.lastShippedBody = body
		if prevTreeBeforeDispatch != nil && newTreeAfterDispatch != nil {
			// Cycle 3 P50a / Gap C11: structural diff for Time.every ticks —
			// the largest win, because ticks fire periodically without user
			// interaction so server-driven body shipping previously hit every
			// connected session at every interval. clientState nil: the SSE
			// tick has no fresh inputState from the client.
			patches = liveDiff(prevTreeBeforeDispatch, newTreeAfterDispatch, nil)
		}
		haveFrame = true
	}
	return snap, patches, prevTreeBeforeDispatch, haveFrame, ran
}

// applyTopicSubsDiff computes the diff between the session's current
// pub/sub subscription set and the desired set from this dispatch's
// `subscriptions model` evaluation, then:
//
//   - cancels every "removed" topic — releases its broker refcount,
//     signals the subscriber goroutine to exit.
//   - opens new broker subscriptions for "added" topics — spawns a
//     subscriber goroutine for each.
//   - leaves the intersection (topics in both old and desired)
//     untouched — the existing channel + goroutine keep running so
//     no broadcast falls in the cancel/re-subscribe gap (design
//     doc §4.1 diff-mode requirement).
//
// Mutates sess.activeSubs in place — protected by sess.activeSubsMu
// (NOT sess.mu, so a concurrent subscriber dispatch holding sess.mu
// + calling setupSubscriptions doesn't recurse on the registration
// lock).
//
// `desired` is nil-safe — a nil map signals "no subscriptions" and
// the diff cancels every existing entry, which is exactly what
// setupSubscriptions needs when app.subscriptions is nil OR returns
// Sub.none.
//
// Cycle 3 P48 / docs/skylive/pubsub-design.md §4.1.
func (app *liveApp) applyTopicSubsDiff(sess *liveSession, desired map[string]subT) {
	StackGuard()
	// Snapshot old + compute the diff under the lock; release before
	// invoking cancel funcs OR Subscribe / spawning goroutines so a
	// slow Subscribe path doesn't stall every other dispatcher on
	// the same session's activeSubs.
	sess.activeSubsMu.Lock()
	desiredAny := make(map[string]any, len(desired))
	for k := range desired {
		desiredAny[k] = struct{}{}
	}
	old := sess.activeSubs
	added, removed := diffSubscriptions(old, desiredAny)

	// Mutate the registration map in place under the lock — every
	// reader (markDone, the next applyTopicSubsDiff) sees a coherent
	// post-diff snapshot.
	removedRegs := make([]*subRegistration, 0, len(removed))
	for _, topic := range removed {
		reg := old[topic]
		if reg == nil {
			continue
		}
		removedRegs = append(removedRegs, reg)
		delete(sess.activeSubs, topic)
	}

	// Open new subscriptions — broker handle + per-topic goroutine.
	// We seed the activeSubs entries BEFORE releasing the lock so a
	// concurrent markDone snapshot sees the new registrations and
	// cancels them; without that ordering an added topic could
	// linger after markDone fires.
	type spawnEntry struct {
		reg   *subRegistration
		gDone <-chan struct{}
	}
	var spawn []spawnEntry
	if app.topics != nil {
		if sess.activeSubs == nil && len(added) > 0 {
			sess.activeSubs = make(map[string]*subRegistration, len(added))
		}
		for _, topic := range added {
			leaf := desired[topic]
			// Register with the session sid as ownerSid so the broker
			// can self-suppress on `Cmd.publishNoEcho` /
			// `PubSub.publishNoEcho` (issue #359). Legacy callers
			// who route through the bare Subscribe path are
			// unaffected — empty ownerSid never matches a non-empty
			// Origin.
			ch, brokerCancel := app.topics.SubscribeWithOwner(topic, sess.currentSID())
			// Wire the per-goroutine done channel HERE — before
			// releasing the lock + spawning — so the cancel func
			// stored in subRegistration is final + race-free
			// once the goroutine starts. A diff-mode cancel +
			// the loop's exit are both driven by the same closure.
			gDone := make(chan struct{})
			var gDoneOnce sync.Once
			wrappedCancel := func() {
				StackGuard()
				brokerCancel()
				gDoneOnce.Do(func() { close(gDone) })
			}
			reg := &subRegistration{
				topic:       topic,
				ch:          ch,
				cancel:      wrappedCancel,
				toMsg:       leaf.toMsg,
				payloadKind: leaf.payloadKind,
			}
			sess.activeSubs[topic] = reg
			spawn = append(spawn, spawnEntry{reg: reg, gDone: gDone})
		}
	}
	sess.activeSubsMu.Unlock()

	// Cancel removed AFTER releasing the lock — the broker's cancel
	// can briefly contend on its own mutex; doing it under our lock
	// would stall a concurrent markDone.
	for _, reg := range removedRegs {
		if reg.cancel != nil {
			reg.cancel()
		}
	}

	// Spawn subscriber goroutines AFTER releasing the lock — go's
	// runtime can occasionally schedule a worker thread eagerly, so
	// keeping the registration lock during goroutine creation would
	// extend the critical section unnecessarily.
	for _, s := range spawn {
		parentCtx := CurrentTraceContext()
		go app.runSubscriberLoop(sess, s.reg, s.gDone, parentCtx)
	}
}

// runSubscriberLoop is the subscriber goroutine for one pub/sub
// topic registration. Cycle 3 P48 / docs/skylive/pubsub-design.md
// §3.3 + §4.3.
//
// Receives SessionEvents from the broker, decodes each via the
// user-supplied `toMsg : any -> Msg`, dispatches the Msg through
// app.dispatch (the same path Cmd.perform completions take), and
// ships an SSE frame stamped with the broadcast event's globalSeq
// so subscribers and the publisher see a consistent broadcast
// ordering at the wire layer.
//
// Exit conditions:
//
//   - `gDone` is closed by the reg.cancel func (which the caller
//     stores on the registration in applyTopicSubsDiff so both
//     diff-mode cancel + markDone trigger goroutine exit through
//     the same channel).
//   - `sess.done` fires — terminal session teardown (markDone). A
//     nil sess.done (test-constructed sessions) parks forever on
//     that arm; cancellation via gDone is the only signal.
//   - `reg.ch` closes — reserved for v0.16+ cross-process brokers
//     that close on backbone teardown; the in-process default
//     never closes (design doc §3.1).
func (app *liveApp) runSubscriberLoop(sess *liveSession, reg *subRegistration, gDone <-chan struct{}, parentCtx context.Context) {
	defer recoverGoroutine("pub/sub subscriber")
	StackGuard()

	sessDone := sess.done

	RunWithTraceContext(parentCtx, func() {
		for {
			select {
			case <-gDone:
				return
			case <-sessDone:
				// Defensive — sessDone is nil for test-constructed
				// sessions; select on a nil channel blocks forever
				// so this arm is dormant in that case.
				return
			case ev, open := <-reg.ch:
				if !open {
					return
				}
				app.runSubscriberDispatch(sess, TypedTopicDecoder(reg.payloadKind, reg.toMsg), ev)
			}
		}
	})
}

// runSubscriberDispatch decodes one SessionEvent into a Msg via the
// user-supplied `toMsg` decoder and routes the dispatch + SSE frame
// production. Pulled out of runSubscriberLoop so the per-event work
// has its own scope for the panic-recover discipline.
//
// The decoder is wrapped in a defer-recover so a panicking decoder
// consumes the event without crashing the session (design doc §4.3
// "Open: what happens if the decoder panics?" — log + swallow).
func (app *liveApp) runSubscriberDispatch(sess *liveSession, toMsg any, ev SessionEvent) {
	var msg any
	func() {
		defer func() {
			if r := recover(); r != nil {
				LogRecoveredPanic("sky.live",
					fmt.Sprintf("pub/sub decoder, dropping event topic=%q", ev.Topic), r)
				msg = nil
			}
		}()
		var derr *TopicDecodeError
		msg, derr = decodeTopicPayload(ev.Topic, toMsg, ev.Payload)
		if derr != nil {
			// A payload the subscriber's decoder cannot take: classified,
			// logged once, event dropped, model untouched.
			fmt.Fprintf(os.Stderr,
				"[sky.live] pub/sub decode error (TopicDecode): %s. The event is dropped.\n",
				derr.Error())
			msg = nil
		}
	}()
	if msg == nil {
		return
	}

	sess.mu.Lock()
	prevShipped := sess.lastShippedBody
	prevTreeBeforeDispatch := sess.prevTree
	body := app.dispatch(sess, msg)
	newTreeAfterDispatch := sess.prevTree
	var snap frameSnapshot
	var patches []Patch
	var haveFrame bool
	if (body != "" && body != prevShipped) || sess.hasDispatchScrolls() || sess.docDirty {
		// Stamp the broadcast event's globalSeq onto the snapshot so
		// the SSE envelope carries it. The client guards on
		// __skyLastAppliedGlobalSeq independently of the per-session
		// localSeq — see live.go's frame snapshot path + the wire
		// envelope (Cycle 3 P47).
		snap = sess.prepareDispatchFrameSnapshotWithGlobalSeq(body, ev.GlobalSeq)
		sess.lastShippedBody = body
		if prevTreeBeforeDispatch != nil && newTreeAfterDispatch != nil {
			patches = liveDiff(prevTreeBeforeDispatch, newTreeAfterDispatch, nil)
		}
		haveFrame = true
	}
	sess.mu.Unlock()
	// L7: persist the model this delivery changed.
	app.persistSessionQuiet(sess)
	if !haveFrame {
		return
	}
	frame := chooseSSEFrame(snap, prevTreeBeforeDispatch, patches)
	select {
	case sess.sseCh <- frame:
	default:
		// Channel full — broadcast frame drops are surfaced through
		// the same sky_live_sse_drops_total counter; the next user
		// dispatch supersedes anyway (design doc §6.1).
		recordSseDrop(sess.currentSID())
		sess.markAllConnsOutOfSync() // #9: ingress drop — every connection missed this frame
	}
}

// ═════════════════════════════════════════════════════════════════════
// Http.Stream.chunks subscriber wiring (Cycle 4 HS)
// ═════════════════════════════════════════════════════════════════════

// applyStreamSubsDiff opens drain goroutines for newly-added stream
// subscriptions, cancels removed ones, and leaves the intersection
// untouched. Mirrors applyTopicSubsDiff structurally — diff-mode +
// dedicated mutex (activeStreamSubsMu, NOT sess.mu) so the drain
// goroutine's dispatch path can take sess.mu without recursing.
func (app *liveApp) applyStreamSubsDiff(sess *liveSession, desired map[int64]subT) {
	StackGuard()
	sess.activeStreamSubsMu.Lock()
	desiredAny := make(map[int64]any, len(desired))
	for k := range desired {
		desiredAny[k] = struct{}{}
	}
	old := sess.activeStreamSubs
	added, removed := diffStreamSubs(old, desiredAny)

	removedRegs := make([]*streamSubReg, 0, len(removed))
	for _, id := range removed {
		reg := old[id]
		if reg == nil {
			continue
		}
		removedRegs = append(removedRegs, reg)
		delete(sess.activeStreamSubs, id)
	}

	type spawnEntry struct {
		reg   *streamSubReg
		sh    *streamHandle
		gDone <-chan struct{}
	}
	var spawn []spawnEntry
	if sess.activeStreamSubs == nil && len(added) > 0 {
		sess.activeStreamSubs = make(map[int64]*streamSubReg, len(added))
	}
	for _, id := range added {
		leaf := desired[id]
		// Look up the handle the user already opened via
		// Http.Stream.open. If the lookup fails the user passed an
		// unknown / stale id — silently skip (no drain goroutine,
		// no registration) so the next dispatch can pick up a
		// freshly-opened stream without an orphan reg.
		sh := lookupStream(sess, id)
		if sh == nil {
			continue
		}
		gDone := make(chan struct{})
		var gDoneOnce sync.Once
		wrappedCancel := func() {
			StackGuard()
			gDoneOnce.Do(func() { close(gDone) })
		}
		reg := &streamSubReg{
			streamID: id,
			toMsg:    leaf.toMsg,
			cancel:   wrappedCancel,
		}
		sess.activeStreamSubs[id] = reg
		spawn = append(spawn, spawnEntry{reg: reg, sh: sh, gDone: gDone})
	}
	sess.activeStreamSubsMu.Unlock()

	for _, reg := range removedRegs {
		if reg.cancel != nil {
			reg.cancel()
		}
	}

	for _, s := range spawn {
		parentCtx := CurrentTraceContext()
		go app.runStreamSubscriberLoop(sess, s.reg, s.sh, s.gDone, parentCtx)
	}
}

// runStreamSubscriberLoop is the drain goroutine for one
// Http.Stream.chunks subscription. Reads streamEvents from sh.ch,
// constructs the ChunkEvent ADT, decodes via the user's `toMsg`,
// dispatches the resulting Msg through app.dispatch (the same path
// Cmd.perform completions + topic subscribers take).
//
// Locked default #3: drains up to `streamDrainBatchMax` events per
// pass before yielding via a sleep-zero, so one fast stream can't
// starve other Subs on the same session.
//
// Exit conditions mirror runSubscriberLoop:
//
//   - `gDone` closed — diff-mode cancel OR markDone.
//   - `sess.done` closed — terminal session teardown.
//   - sh.done closed — Http.Stream.close fired (HttpStream_close
//     OR spool body-EOF + error path). We forward any final
//     events queued on sh.ch before exiting (consumer sees Done
//     OR Errored as the last Msg, then the goroutine retires).
func (app *liveApp) runStreamSubscriberLoop(sess *liveSession, reg *streamSubReg, sh *streamHandle, gDone <-chan struct{}, parentCtx context.Context) {
	defer recoverGoroutine("Http.Stream subscriber")
	StackGuard()

	sessDone := sess.done

	// Stamp BOTH the trace context AND the session on this goroutine
	// so toMsg-invoked kernels (Http.Stream.close / Http.Stream.open
	// from inside Chunked handlers) can resolve currentLiveSession()
	// and register / unregister on the owning session. Mirrors the
	// runPerform stamping pattern.
	RunWithTraceContext(parentCtx, func() {
		StackGuard()
		runWithLiveSession(sess, func() {
			for {
				// Locked default #3: drain up to streamDrainBatchMax
				// events per pass. The batch loop reads non-blocking
				// from sh.ch so a partially-full channel doesn't stall
				// a yield. After batchMax iterations OR an empty
				// channel, fall back to the blocking select below.
				drained := 0
				for drained < streamDrainBatchMax {
					select {
					case ev, open := <-sh.ch:
						if !open {
							return
						}
						app.runStreamSubscriberDispatch(sess, reg.toMsg, ev)
						drained++
						if ev.kind != streamChunkEv {
							// Done / Errored is terminal — retire the
							// goroutine; the consumer's handler can
							// call Http.Stream.close to unregister.
							return
						}
					default:
						goto blocking
					}
				}
			blocking:
				select {
				case <-gDone:
					return
				case <-sessDone:
					return
				case ev, open := <-sh.ch:
					if !open {
						return
					}
					app.runStreamSubscriberDispatch(sess, reg.toMsg, ev)
					if ev.kind != streamChunkEv {
						return
					}
				}
			}
		})
	})
}

// runStreamSubscriberDispatch_debugCounter — atomic counter of how
// many chunks we've dispatched, for SKY_STREAM_DEBUG tracing.
var runStreamSubscriberDispatch_debugCounter atomic.Int64

// runStreamSubscriberDispatch decodes one streamEvent into a Msg via
// the user-supplied `toMsg` decoder and routes the dispatch + SSE
// frame production. Mirrors runSubscriberDispatch (pub/sub) — wraps
// the decoder in defer-recover so a panicking decoder consumes the
// event without crashing the session.
func (app *liveApp) runStreamSubscriberDispatch(sess *liveSession, toMsg any, ev streamEvent) {
	if streamDebugEnabled() {
		n := runStreamSubscriberDispatch_debugCounter.Add(1)
		fmt.Fprintf(os.Stderr, "[sky.stream-drain] #%d ev.kind=%d entering dispatch\n", n, ev.kind)
		defer fmt.Fprintf(os.Stderr, "[sky.stream-drain] #%d ev.kind=%d exit dispatch\n", n, ev.kind)
	}
	chunkVal := buildChunkEventValue(ev)
	if chunkVal == nil {
		return
	}
	var msg any
	func() {
		defer func() {
			if r := recover(); r != nil {
				LogRecoveredPanic("sky.stream",
					fmt.Sprintf("chunk decoder, dropping event kind=%d", ev.kind), r)
				msg = nil
			}
		}()
		msg = sky_call(toMsg, chunkVal)
	}()
	if msg == nil {
		return
	}

	// Shared dispatch + frame path (live_owned.go): an ingress drop marks
	// every connection out of sync.
	app.deliverSubMsg(sess, msg)
}

// handleSSE: Server-Sent Events endpoint. Pushes view patches as they arrive.
//
// Reverse-proxy hardening:
//   - X-Sky-Live response header lets the client distinguish a real
//     Sky.Live response from a proxy-rewritten error page (e.g. some
//     edges turn upstream 502 into 200 + HTML body, which without the
//     marker would silently look like a successful but empty SSE).
//   - X-Accel-Buffering: no asks Nginx / Cloudflare / Vercel / fly.io
//     edges to disable response buffering for this stream.
//   - 2 KB padding comment up front defeats residual proxy buffers
//     (some won't honour X-Accel-Buffering; the SSE spec recommends
//     >2 KB initial chunk).
//   - "hello" event with a protocol version + sid lands as a
//     handshake; client treats absence-of-hello within helloTimeoutMs
//     as a wedge and force-reconnects.
//   - Periodic "heartbeat" event every sseHeartbeatInterval keeps the
//     watchdog satisfied and surfaces silently-dropped connections
//     (proxy holds socket open but no data flows) within 2× the
//     interval.
func (app *liveApp) handleSSE(w http.ResponseWriter, r *http.Request) {
	StackGuard()
	// The stream cap (conn_caps.go): over the global or per-client cap the
	// stream is refused 503 before any session work.
	releaseStream, admitted := streamEnter(w, r, streamLiveSSE)
	if !admitted {
		return
	}
	defer releaseStream()
	// Cookie-only session resolution — SSE has always required it. Routed
	// through boundSessionID (claimed == "": there is no body on a GET) so
	// this and handleEvent share ONE derivation of the cookie name; the
	// inline `app.cookieName else "sky_sid"` copy this replaces was a
	// second copy of the same rule that could drift from the one the event
	// channel now depends on for its security boundary.
	//
	// Session-id rotation: the tab that rotated, reconnecting with the old
	// cookie, gets the new cookie on this response's headers (an SSE
	// response can set a cookie before its first byte). Any other old-cookie
	// connection inside the grace window is told to reconnect shortly.
	// Header session transport: an EventSource cannot send X-Sky-Session, so
	// the fallback client presents a one-time ticket (?tk=) instead; it is
	// redeemed (and consumed) here, once.
	r = app.withSSETicket(r)
	bs := app.resolveBoundSession(r, "", r.URL.Query().Get("tab"))
	if bs.verdict == sessionRotating {
		writeSSERotating(w)
		return
	}
	sid := bs.sid
	if bs.verdict == sessionLost || sid == "" {
		reason := sseLostNoCookie
		if app.presentedSID(r) != "" {
			reason = sseLostUnknownSession
		}
		app.writeSSESessionLost(w, r, reason)
		return
	}
	sess, ok := app.store.Get(sid)
	if ok && bs.setCookie {
		if app.headerSessions {
			// The rotating tab reconnects with its old token: hand it the
			// derived one on this response (a fetch-stream client reads it).
			if nt, derived := tokenThroughHopsFrom(app, presentedSessionToken(r)); derived {
				writeSessionToken(w, nt)
			}
		} else {
			writeSessionCookie(r, w, app.cookieNameOrDefault(), sid, app.sessionTTL)
		}
	}
	if !ok {
		// The memory-store-after-restart case (a redeploy, or a request
		// that lands on a replica that never saw this session), and TTL
		// expiry. See live_sse_session_lost.go for the classified answer.
		app.writeSSESessionLost(w, r, sseLostUnknownSession)
		return
	}
	// A stream outlives the per-request deadlines a Server.listen host
	// arms (30 s): lift them for this connection, or the stream is cut
	// mid-body every 30 s. See stream_deadline.go.
	releaseStreamDeadlines(w, "live-sse")

	// Phase 1 fan-out: this connection joins the session's live set.
	// Register a private outbound channel + start the relay (once)
	// BEFORE the reconnect-resync below, so no concurrent dispatch /
	// push slips through a gap between the resync snapshot and the loop
	// starting — the client seq guard drops any pre-resync frame whose
	// seq ≤ the resync's, and every later frame applies in order. The
	// per-tab id (query param `tab`, client-generated once per page)
	// lets the dispatch path exclude this tab from its own broadcast.
	//
	// Register FIRST, then start the relay. A frame pushed before the
	// session's first connection (an `init` command's result, a dispatch
	// error banner) waits in sess.sseCh until the relay starts. Started
	// first, the relay could drain it while no connection was registered
	// yet and fan it out to nobody: the frame was lost on a scheduling
	// race. TestHandleSSE_FrameQueuedBeforeFirstConnectionIsDelivered.
	tab := r.URL.Query().Get("tab")
	connID, sseOut, resyncCh := sess.registerSSEConn(tab)
	sess.ensureSSERelay()
	defer sess.unregisterSSEConn(connID)
	kickCh := sess.sseConnKicked(connID)

	w.Header().Set("Content-Type", "text/event-stream")
	w.Header().Set("Cache-Control", "no-cache, no-transform")
	w.Header().Set("Connection", "keep-alive")
	w.Header().Set("X-Accel-Buffering", "no")
	w.Header().Set("X-Sky-Live", "1")
	flusher, _ := w.(http.Flusher)

	// Padding line (≥2 KB of `:` comment chars + newlines) primes
	// proxy buffers that ignore X-Accel-Buffering. Sent BEFORE the
	// hello event so by the time hello arrives the proxy has already
	// flushed past its threshold.
	pad := make([]byte, 0, 2050)
	pad = append(pad, ':', ' ')
	for i := 0; i < 2048; i++ {
		pad = append(pad, '.')
	}
	pad = append(pad, '\n', '\n')
	if _, err := w.Write(pad); err != nil {
		return
	}
	// Handshake. v=1 lets future protocol versions tighten the
	// handshake (e.g. require an ack from the client) without
	// breaking older browsers. The sid echoes back the cookie so the
	// client can sanity-check it landed on the right session.
	helloPayload, _ := json.Marshal(stackShallow(map[string]any{
		"v":   1,
		"sid": sid,
		"ts":  time.Now().UnixMilli(),
		// pe — this process's epoch. The broadcast counter (globalSeq)
		// restarts at 1 in a new process; a client whose last applied
		// broadcast came from an EARLIER process resets its guard when
		// pe changes, instead of dropping every new broadcast (L7).
		"pe": liveProcessEpoch,
	}))
	if _, err := fmt.Fprintf(w, "event: hello\ndata: %s\n\n", helloPayload); err != nil {
		return
	}
	if flusher != nil {
		flusher.Flush()
	}
	// The widget-command baseline: what this tab should already have, per
	// island (live_island_delivery.go). A reconnecting tab that missed
	// commands resyncs those islands.
	if err := writeSSEEvent(w, flusher, "islandsync", sess.islandSyncData("hello", sess.islandHelloBase(connID))); err != nil {
		return
	}

	// Reconnect-resync: every fresh SSE connection re-renders the current
	// view and pushes it as a full-body frame. Without this, a binary
	// restart (deploy / `sky watch` rebuild) plus a persistent session
	// store (sqlite / redis / postgres / firestore) leaves the browser's
	// DOM stuck on the old view code — nothing ever pushes through
	// sess.sseCh until the user dispatches a Msg, because subscriptions
	// fire from goroutines launched by the OLD process and aren't
	// recreated on session reload. The cost is one HTML body per SSE
	// connect (~10-50 KB typical); the existing input-authority +
	// __skyReplaceHTMLPreservingFocus rules keep the swap UX-neutral
	// (uncontrolled inputs preserved, focused element spliced).
	//
	// Skips when sess.model is nil, which only happens before
	// handleInitial has run for this session (defensive — the cookie
	// path normally pre-creates the session before SSE opens).
	sess.mu.Lock()
	if sess.model != nil {
		// v0.18.4 — reconcile the session's page with THIS connection's
		// URL before the resync render. A full document load (fresh
		// page, reload, or bfcache Back/Forward) reopens the SSE
		// carrying its `location.pathname` in `?path`. Unlike a full
		// GET, a bfcache restore does NOT re-run the route handler, so
		// `sess.model.Page` can be stale relative to the URL the browser
		// is actually showing (the last page navigated TO) — the resync
		// would then push that stale page as a full-body frame over the
		// restored DOM, so hitting Back "refreshes" onto the page you
		// just left. Applying the route here lands the tab on the page
		// its URL names; per the v0.18 shared-page mirror a full-document
		// connection IS a navigation, so that becomes the session's page.
		// Guards: only when the client sent a `path` AND it matches a
		// registered route (an absent param from an older cached client,
		// or an unroutable path, falls through to the pre-v0.18.4
		// behaviour — render the stored page as-is). Idempotent when the
		// tab is already on the page its URL names (the common reconnect
		// / same-page case), so no extra work and no regression there.
		if p := r.URL.Query().Get("path"); p != "" {
			if _, ok := matchAnyRoute(app, p); ok {
				sess.model = applyRoute(app, sess.model, p)
			}
		}
		// Recover from any panic in view() so a bad render doesn't tear
		// down the SSE connection. The recovered SSE just enters its
		// for-select loop with the legacy prevTree / lastComputedBody /
		// lastShippedBody untouched.
		//
		// Cycle 3 P41 / Gap C6: snapshot under sess.mu, then release
		// the lock BEFORE the JSON marshal + HTTP write. The previous
		// shape held the mutex for the full render + marshal + write,
		// blocking every concurrent dispatcher on this session. The
		// for-select loop below runs in this same goroutine so there
		// is no race against sseCh-fed frames during the write; seq
		// ordering is preserved because nextLocalSeq runs inside the
		// lock-held prepareFrameSnapshot.
		var snap frameSnapshot
		var haveSnap bool
		func() {
			// v0.16.21: defer/recover absorbed into safeViewCall.
			// Previously this was a bare `defer func() { _ = recover() }()`
			// that silently swallowed panics with no log — admins couldn't
			// see why frames started looking wrong. safeViewCall emits
			// structured logs + renders a recoverable error notice.
			vn, _ := app.safeViewCall(sess.model)
			assignSkyIDs(&vn, app.skyIDPrefixOrDefault())
			applyStyleInjections(&vn)
			sess.handlers = map[string]any{}
			body := sess.renderBody(vn)
			// Reconnect-resync writes the resync frame DIRECTLY to
			// the SSE response writer below — so this body is both
			// just-computed AND just-shipped, and the next tick's
			// suppression must compare against it.
			sess.commitRender(&vn, body)
			sess.lastShippedBody = body
			snap = sess.prepareFrameSnapshot(body)
			haveSnap = true
		}()
		// L8: a session restored from a store after a restart (or
		// moved from another replica) has no running Sub.every timer
		// and no topic/stream subscription — they lived in the old
		// process. Re-establish them on every connection. The
		// reconciliation is idempotent, so a same-process reconnect
		// keeps the running timers and subscriptions as they are.
		func() {
			defer func() {
				if r := recover(); r != nil {
					LogRecoveredPanic("sky.live", "subscriptions on SSE connect", r)
				}
			}()
			app.setupSubscriptions(sess)
		}()
		sess.mu.Unlock()
		if haveSnap {
			frame := encodeSSEFrameFromSnapshot(snap)
			escaped := strings.ReplaceAll(frame, "\n", "\\n")
			_, _ = fmt.Fprintf(w, "event: patch\ndata: %s\n\n", escaped)
			if flusher != nil {
				flusher.Flush()
			}
		}
		// Persist the rebuilt prevTree + lastComputedBody +
		// lastShippedBody so future events diff against the
		// new-binary view and don't fall back to full-body.
		app.persistSession(sess)
	} else {
		sess.mu.Unlock()
	}

	// NOTE: a server-side "one SSE per session" supersede was tried and
	// REVERTED. EventSource auto-reconnects when the server gracefully ends a
	// 200 stream (readyState → CONNECTING, not CLOSED), so superseding a
	// same-session connection makes two LIVE tabs of one session ping-pong
	// forever (each supersede triggers the other's reconnect ~3s later). Two
	// tabs sharing a session is a supported, common case (see the Cmd.publish
	// cross-tab model), so per-session connection count is NOT bounded here.
	// Per-tab bounding is handled correctly on the client (idempotent
	// __skyOpenSSE + release-on-pagehide); server-side scale is Go's connection
	// handling + prompt r.Context().Done() cleanup + HTTP/2 in production.

	// Heartbeat ticker. Interval is intentionally LESS than the
	// client's heartbeat-timeout (35s) by a factor of 2 so a single
	// dropped frame doesn't trip the wedge detector. 15s is a
	// pragmatic mid-point between battery / data cost on mobile and
	// fast detection of a wedged connection. Test code can override
	// via the package-level sseHeartbeatInterval var. Under a short session
	// TTL it beats at a third of the TTL (sseHeartbeatFor), so an open stream
	// keeps its session alive whatever the TTL.
	heartbeat := time.NewTicker(sseHeartbeatFor(app.sessionTTL))
	defer heartbeat.Stop()

	for {
		select {
		case <-r.Context().Done():
			return
		case <-app.stopCh:
			// Live.stop (live_serve.go): the app is going away. End the
			// stream plainly (no session-lost: the session did not end, the
			// server did), so the graceful shutdown can finish.
			return
		case <-kickCh:
			// A session-id rotation closed this connection (it is not the
			// tab that signed in). Tell the client to reconnect; it then
			// presents whatever cookie its jar holds by then.
			_, _ = io.WriteString(w, "event: rotating\ndata: {}\n\n")
			if flusher != nil {
				flusher.Flush()
			}
			return
		case <-sess.done:
			if app.released.Load() {
				// The app is going away (releaseSessionsAndStore). End the
				// stream plainly, as stopCh does: the client reconnects and
				// learns about its session from the server that answers next.
				return
			}
			// L3: the session was evicted (TTL cleanup called markDone) — tear
			// this connection down instead of heart-beating into a dead session
			// (which kept the client's "connected" banner green while its next
			// click 404'd). A nil `done` channel never selects, so this is safe
			// for sessions that predate the field. Say why before closing, so
			// the client recovers now instead of reconnecting into a 404.
			writeSSESessionLostFrame(w, sseLostEvicted)
			logSSESessionLost(r, sseLostEvicted)
			return
		case <-resyncCh:
			// #9: a frame for THIS connection was dropped by a full buffer (its
			// DOM has silently diverged). Ship the current full view to correct
			// it. Written DIRECTLY to w (not via sseOut) so a full buffer can't
			// block the correction; its fresh seq > any stale buffered frame's,
			// so the client's seq guard orders it. Reuses the reconnect render.
			if snap, ok := app.renderResyncFrame(sess); ok {
				frame := encodeSSEFrameFromSnapshot(snap)
				escaped := strings.ReplaceAll(frame, "\n", "\\n")
				if _, err := fmt.Fprintf(w, "event: patch\ndata: %s\n\n", escaped); err != nil {
					return
				}
				if flusher != nil {
					flusher.Flush()
				}
			}
			// A dropped widget command: the frames still buffered, then the
			// sync map, so the tab resyncs the island at once.
			if err := sess.writeIslandSync(w, flusher, connID, "drop"); err != nil {
				return
			}
			sess.clearConnOutOfSync(connID)
		case fr := <-sseOut:
			// Escape newlines for SSE data lines. Cycle 3 P50a /
			// Gap C11: the event name now travels with the frame —
			// producers choose `event: patches` (structural diff)
			// or `event: patch` (legacy full body) via
			// chooseSSEFrame. Both consumers exist on the client:
			// the legacy `patch` listener is unchanged, and P50b
			// adds the `patches` listener that routes through
			// __skyApplyPatches.
			ev := fr.event
			if ev == "" {
				ev = "patch"
			}
			escaped := strings.ReplaceAll(fr.data, "\n", "\\n")
			if _, err := fmt.Fprintf(w, "event: %s\ndata: %s\n\n", ev, escaped); err != nil {
				return
			}
			if flusher != nil {
				flusher.Flush()
			}
		case t := <-heartbeat.C:
			// L3: an open connection keeps its session alive. Without this, only
			// user EVENTS slid the TTL, so a connected-but-idle session (user
			// reading, an SSE-only dashboard) was evicted under a live SSE — the
			// next click then 404'd. The heartbeat already proves the client is
			// present; treat it as activity.
			sess.touchLastSeen()
			if _, err := fmt.Fprintf(w, "event: heartbeat\ndata: {\"ts\":%d}\n\n", t.UnixMilli()); err != nil {
				return
			}
			if flusher != nil {
				flusher.Flush()
			}
			// The keepalive check of the widget-command stream.
			if err := sess.writeIslandSync(w, flusher, connID, "heartbeat"); err != nil {
				return
			}
		}
	}
}

func sessionID(r *http.Request, w http.ResponseWriter, ttl time.Duration) string {
	return sessionIDNamed(r, w, ttl, "sky_sid")
}

// boundSessionID resolves the session id an inbound request is ALLOWED to
// act on, and is the single security boundary for every session-mutating
// endpoint that also receives a session id in its payload.
//
// The rule: the session COOKIE is the sole authority. A `sessionId` in the
// request body (or query) is advisory — it may agree with the cookie, or be
// omitted entirely, but it can never select a different session.
//
// Why this has to be the cookie and not the body: the sid is not a secret.
// It is HttpOnly on the wire, but the same value is templated into the page
// JS as `var __skySid = %q` and echoed in every request body, so it leaks
// through XSS, browser extensions, screenshots, proxy access logs and
// referrers. The cookie, by contrast, is ambient credential material the
// caller cannot forge for someone else's browser.
//
// Note that "no cookie" MUST fail. A rule that only rejected a MISMATCH,
// and fell back to the body sid when no cookie was present, would be
// defeated by simply not sending one — which is the easiest thing in the
// world for the non-browser attacker this guards against.
//
// The cookie NAME is app.cookieNameOrDefault(), i.e. the same name the
// session was minted with by sessionIDNamed. Sub-apps mounted via
// MountLiveSubAppInProcess use "sky_<name>_sid" (subapp_inprocess.go), so a
// hardcoded "sky_sid" here would both break every sub-app event and let a
// decoy cookie under the default name satisfy the check.
//
// Constant-time comparison: the sids are equal-length hex, and a caller who
// can already read the cookie has nothing to learn, but the comparison is
// cheap and keeps a timing side-channel off the table for stores whose sids
// are not fixed-width.
//
// v0.27: the cookie is read under both names (`__Host-<name>` first, see
// readSessionCookie), and a rotated-away id resolves through
// resolveBoundSession (live_session_rotation.go), which the event and SSE
// handlers call directly. This wrapper answers only "bound or not".
func (a *liveApp) boundSessionID(r *http.Request, claimed string) (string, bool) {
	bs := a.resolveBoundSession(r, claimed, "")
	if bs.verdict != sessionBound || bs.sid == "" {
		return "", false
	}
	return bs.sid, true
}

// writeSessionLost emits the canonical "this request has no session I will
// act on" response. Used for BOTH an unknown sid and a sid the caller is not
// bound to, so the endpoint is not an oracle for which sessions exist: an
// attacker probing sids gets byte-identical status, headers and body whether
// or not the sid is live.
//
// X-Sky-Status: session-lost is the client's deterministic hard-reload
// signal (see __skyPostEvent / __skyProbeSessionLost) — a browser whose
// cookie genuinely lapsed reloads, re-mints, and recovers.
func writeSessionLost(w http.ResponseWriter) {
	w.Header().Set("X-Sky-Live", "1")
	w.Header().Set("X-Sky-Status", "session-lost")
	http.Error(w, "session not found", 404)
}

// sessionIDNamed is the per-app cookie-name-aware session ID resolver.
// Reads / writes the named cookie instead of the hard-coded "sky_sid".
// v0.16.1 PR10: sub-apps mounted via MountLiveSubAppInProcess use a
// distinct name so their cookie doesn't collide with the parent app's
// on the same origin.
func sessionIDNamed(r *http.Request, w http.ResponseWriter, ttl time.Duration, cookieName string) string {
	if cookieName == "" {
		cookieName = "sky_sid"
	}
	// v0.27: read both cookie names, and never adopt a value this runtime
	// did not mint (32 lowercase hex). The page GET itself goes through
	// liveApp.pageSessionID, which also knows about rotated-away ids; this
	// store-less helper is the plain resolver.
	if v, _ := readSessionCookie(r, cookieName); v != "" && validSessionID(v) {
		// L2: re-issue the cookie with a fresh MaxAge on every page load, so an
		// actively-browsed session keeps a young cookie. Note this re-issue can
		// only ever cover ACTIVITY — a GET here, a POST in handleEvent. It does
		// NOT put the browser in lockstep with the server-side TTL, because that
		// TTL also slides on the SSE heartbeat, which cannot write a cookie into
		// an already-open stream. Idle-under-SSE is covered by the Max-Age floor
		// in slidingCookieMaxAgeSeconds, not by this re-issue.
		writeSessionCookie(r, w, cookieName, v, ttl)
		return v
	}
	sid := newLiveSessionID()
	writeSessionCookie(r, w, cookieName, sid, ttl)
	return sid
}

// writeSessionCookie sets the session cookie with a fresh MaxAge. Persistent
// (not a session cookie) so it survives tab-close + browser-restart — a session
// cookie (no MaxAge) would be dropped by browsers that clear session cookies on
// last-tab-close (Chrome without "continue where you left off", some Safari
// configs), forcing `init` on every reopen and wiping the user's Model even
// though the sqlite/redis/postgres store still had it.
//
// The MaxAge is deliberately NOT the store TTL. See slidingCookieMaxAgeSeconds:
// the server session slides without bound on the SSE heartbeat while this
// cookie can only be re-issued by a GET/POST, so a TTL-keyed MaxAge expires the
// cookie out from under a session that is still alive. Server-side reap remains
// the sole authority on when a session ends.
// The `r` parameter is the request being served, and is used solely to
// decide the Secure attribute (see below). It may be nil only if a
// caller genuinely has no request in hand; Secure then falls back to
// the env-derived answer.
func writeSessionCookie(r *http.Request, w http.ResponseWriter, cookieName, sid string, ttl time.Duration) {
	maxAge := slidingCookieMaxAgeSeconds(ttl)
	// SameSite: when App.withFrameAncestors names another origin
	// (crossOriginIframeMode; code only, the SKY_LIVE_FRAME_ANCESTORS env is
	// ignored, security_headers.go) the app is iframed cross-origin (e.g. a
	// control plane's preview pane), and the browser would
	// silently drop a Lax-default cookie on every iframe request — Sky.Live's
	// SSE + POST loop would reconnect-and-reset every few seconds. None+Secure
	// lets the cookie ride along, and the CSRF check still gates state-mutating
	// POSTs. Outside that mode keep Lax (the right floor for top-level nav +
	// form posts on a same-origin app).
	//
	// Secure: this cookie is the session credential, so it must not travel in
	// cleartext once there is any indication the deployment is real. The
	// decision is `cookieSecureFor` (cookie_secure.go) — the SAME helper the
	// CSRF middleware, the console cookies and `Server.withCookie` all call,
	// so no two cookies can drift apart. It says yes when any of:
	//
	//   1. the cookie's name mandates it (`__Host-` / `__Secure-` prefix), or
	//      SameSite=None is being set — including cross-origin iframe mode
	//      below. Both are spec requirements, not policy.
	//   2. the request arrived over TLS, directly or via a terminating proxy
	//      that set X-Forwarded-Proto / X-Forwarded-Ssl. This is the most
	//      accurate signal available and is independent of any env var.
	//   3. the production env flag is set (ENV / <PREFIX>_ENV = anything but
	//      dev/development/local), which is the documented production gate.
	//
	// (3) is what makes a forgotten-to-redirect-to-HTTPS production deploy
	// fail closed rather than leak the session id over plain HTTP. Local dev
	// — no flag, no TLS — keeps Secure off, or the browser would refuse to
	// send the cookie back over http://localhost and every session would be
	// lost on the next request.
	//
	// THE DEFECT this replaces: `secure` was hardcoded false and set true
	// ONLY by (1). Neither `ENV=production` nor even `SKY_ENV=prod` put
	// Secure on the Sky.Live session cookie, because this path never went
	// through securifyCookieAttrs.
	sameSite := http.SameSiteLaxMode
	if crossOriginIframeMode() {
		sameSite = http.SameSiteNoneMode
	}
	// v0.27 — the NAME follows the Secure decision (sessionCookieNameFor):
	// `__Host-<name>` on a Secure cookie, so no sibling subdomain and no
	// plain-HTTP response can set it; `<name>` over plain HTTP, where a
	// `__Host-` cookie would be rejected by the browser.
	base := sessionCookieBase(cookieName)
	name := sessionCookieNameFor(r, base)
	http.SetCookie(w, &http.Cookie{
		Name:     name,
		Value:    sid,
		Path:     "/",
		HttpOnly: true,
		MaxAge:   maxAge,
		SameSite: sameSite,
		Secure:   cookieSecureFor(r, name, sameSite),
	})
	// Moving a browser from the legacy name to `__Host-`: expire the old
	// cookie so one session never rides under two names. Only a value this
	// runtime minted (32 hex) is expired: Sky.Spa signs its own session into
	// a `sky_sid` cookie of a different shape, and that one is not ours.
	if name != base && r != nil {
		if c, err := r.Cookie(base); err == nil && c != nil && looksLikeLiveSID(c.Value) {
			http.SetCookie(w, &http.Cookie{
				Name:     base,
				Value:    "",
				Path:     "/",
				HttpOnly: true,
				MaxAge:   -1,
				SameSite: sameSite,
				Secure:   true,
			})
		}
	}
}

// crossOriginIframeMode reports whether App.withFrameAncestors names
// another origin — i.e. this deploy expects to be embedded by a different origin
// (typically a control plane's app-preview iframe). When true, the
// session + CSRF cookies must be SameSite=None; Secure to survive the
// browser's cross-site cookie policy. The CSP `frame-ancestors`
// directive set in setSecurityHeaders is the orthogonal gate that
// scopes WHICH origins may embed.
func crossOriginIframeMode() bool {
	return frameAncestorsCrossOrigin()
}

// `requestIsHTTPS` lives in cookie_secure.go, next to the rest of the
// Secure-cookie decision it feeds. It was defined here when the session
// cookie was the only caller; it now has five.

// liveBannerConfig collects the <PREFIX>_LIVE_* env vars that
// influence the connection-status banner so they can be templated
// into the init script. Each var has a sensible default; users
// override via shell env or .env.
//
// Reconnecting / Offline are user-facing strings shown in the banner
// when the connection is degraded. Defaults are English; override via
// the `status` field on the Live.app config (see resolveBannerStrings)
// to localise the chrome in the app's language. Strings are templated
// in JSON-quoted form so any character is safe (newlines, quotes,
// non-ASCII, emoji); the DOM uses textContent, not innerHTML, so XSS
// is structurally impossible.
type liveBannerConfig struct {
	Enabled        bool
	BaseMs         int
	MaxMs          int
	MaxAttempts    int
	QueueMax       int
	Reconnecting   string
	Offline        string
	HelloTimeoutMs int
	HeartbeatTtlMs int
}

// sseHeartbeatInterval is the cadence at which handleSSE emits a
// `event: heartbeat\ndata: {"ts":N}\n\n` frame. Exposed as a var so
// tests can dial it down to milliseconds; production code never
// rewrites it.
var sseHeartbeatInterval = 15 * time.Second

// minSSEHeartbeat is the shortest heartbeat sseHeartbeatFor derives from a
// TTL, so a tiny TTL cannot spin the stream.
const minSSEHeartbeat = 100 * time.Millisecond

// sseHeartbeatFor is the heartbeat of an SSE stream whose session lives ttl:
// sseHeartbeatInterval, or a third of the TTL when that is shorter. Each
// heartbeat slides the session's lastSeen, and the reap removes a session
// whose lastSeen is older than the TTL. A heartbeat of 15 s under a TTL of
// 10 s let the reap expire a tab that was open and connected between two
// heartbeats; at a third of the TTL, the open stream's session is never
// older than the TTL when the reap runs. A zero ttl (no store) keeps the
// default.
func sseHeartbeatFor(ttl time.Duration) time.Duration {
	iv := sseHeartbeatInterval
	if ttl > 0 {
		d := ttl / 3
		if d < minSSEHeartbeat {
			d = minSSEHeartbeat
		}
		if d < iv {
			iv = d
		}
	}
	return iv
}

const (
	defaultReconnectingMsg = "Reconnecting…"
	defaultOfflineMsg      = "Connection lost — refresh to retry"
	// Client must see the server's "hello" event within this many ms
	// of EventSource.open or it treats the connection as wedged
	// (proxy-rewritten 200-OK or buffered SSE response). 8s is well
	// past round-trip on slow mobile but tight enough that a stuck
	// proxy is detected before the user notices.
	defaultHelloTimeoutMs = 8000
	// Client treats absence-of-events for this many ms as a wedged
	// connection. Server's heartbeat fires every 15s, so 35s is just
	// over 2× the heartbeat interval — survives one missed heartbeat
	// (network blip, GC pause) but trips quickly on a real wedge.
	defaultHeartbeatTtlMs = 35000
)

func loadLiveBannerConfig() liveBannerConfig {
	cfg := liveBannerConfig{
		Enabled:        true,
		BaseMs:         500,
		MaxMs:          16000,
		MaxAttempts:    10,
		QueueMax:       50,
		Reconnecting:   defaultReconnectingMsg,
		Offline:        defaultOfflineMsg,
		HelloTimeoutMs: defaultHelloTimeoutMs,
		HeartbeatTtlMs: defaultHeartbeatTtlMs,
	}
	// <PREFIX>_LIVE_BANNER=off disables the banner entirely (still
	// queues + retries POSTs — just no chrome). Useful when an app
	// wants to render its own connection UI in the user's view.
	if v := skyGetenv("LIVE_BANNER"); v == "off" || v == "0" || v == "false" {
		cfg.Enabled = false
	}
	if n, ok := parsePositiveInt(skyGetenv("LIVE_RETRY_BASE_MS")); ok {
		cfg.BaseMs = n
	}
	if n, ok := parsePositiveInt(skyGetenv("LIVE_RETRY_MAX_MS")); ok {
		cfg.MaxMs = n
	}
	if n, ok := parsePositiveInt(skyGetenv("LIVE_RETRY_MAX_ATTEMPTS")); ok {
		cfg.MaxAttempts = n
	}
	if n, ok := parsePositiveInt(skyGetenv("LIVE_QUEUE_MAX")); ok {
		cfg.QueueMax = n
	}
	if n, ok := parsePositiveInt(skyGetenv("LIVE_HELLO_TIMEOUT_MS")); ok {
		cfg.HelloTimeoutMs = n
	}
	if n, ok := parsePositiveInt(skyGetenv("LIVE_HEARTBEAT_TTL_MS")); ok {
		cfg.HeartbeatTtlMs = n
	}
	return cfg
}

// resolveBannerStrings overlays the optional `status` record from a
// Live.app config onto the env-defaulted banner config. The kernel
// signature for Live.app is open via the appExt row variable, so adding
// `status = { reconnecting = "...", offline = "..." }` to a user's app
// type-checks without any signature change. Missing fields fall back
// to the defaults already in `cfg` — partial overrides are fine, and
// a typo just silently misses (a closed-record check would force users
// who only want one string in their language to write both, which is
// a worse trade-off than the typo cost).
func resolveBannerStrings(cfg liveBannerConfig, app any) liveBannerConfig {
	status := fieldOrNil(app, "Status")
	if status == nil {
		return cfg
	}
	if s := stringField(status, "Reconnecting"); s != "" {
		cfg.Reconnecting = s
	}
	if s := stringField(status, "Offline"); s != "" {
		cfg.Offline = s
	}
	return cfg
}

func parsePositiveInt(s string) (int, bool) {
	if s == "" {
		return 0, false
	}
	n, err := strconv.Atoi(s)
	if err != nil || n <= 0 {
		return 0, false
	}
	return n, true
}

// ─── SSE outbound channel buffer (Cycle 3 P42 / Gap C14) ───────────
//
// `sess.sseCh` is the buffered chan<-string every SSE-producing site
// pushes frames onto. Its capacity gates how many in-flight frames
// can queue between the producer (dispatchBatched / runPerformBody /
// Time.every tick) and the consumer (handleSSE for-select). When
// the buffer fills, each writer's `select { default: }` arm DROPS
// the frame silently — a correctness loss the client never sees
// (until the next dispatch ships a fresher view that overrides it).
//
// Historical default: hardcoded 16, which is generous for steady
// state but a 5-second burst at 100 ms/tick under a Time.every
// subscription can fill it. The Cycle 3 audit (Gap C14) called for
// two changes: (i) make the capacity tunable via env; (ii) export a
// Prometheus counter so operators can observe drop rate.
//
// Env: `SKY_LIVE_SSE_BUFFER` (subject to the [env] prefix override).
// Default 16; clamp to [1, 1024]. Re-read via the
// `onEnvPrefixChange` hook so a compiler-generated
// `rt.SetEnvPrefix(...)` mid-init() picks up a prefixed value the
// init() block also set.
//
// Metric: `sky_live_sse_drops_total{session=<sid>}` increments at
// each `default:` arm. The per-session label is high-cardinality
// by construction; telemetry/store.go caps total label combinations
// at 10k per metric — past that, new sessions silently miss the
// label. Acceptable: the operator's interest is "are drops
// happening?" (yes/no answered by any non-zero series) and "are
// they concentrated on one session?" (answered by per-session
// labels up to the cap). For deployments expecting >10k sessions
// over the metric horizon, configure the [env] prefix + a
// shorter scrape retention.
const (
	sseChanBufferDefault = 16
	sseChanBufferMin     = 1
	sseChanBufferMax     = 1024
)

// sseChanBuffer is an atomic because the env-prefix refresh hooks rewrite it
// (loadSseChanBuffer) while sessions are being opened: ApplyConfig runs the
// hooks, and `Sky.Config.apply` calls it from a running Task. Read it through
// sseBufferSize.
var sseChanBuffer atomic.Int32

// sseBufferSize is the capacity of a new SSE / topic channel.
func sseBufferSize() int { return int(sseChanBuffer.Load()) }

// loadSseChanBuffer reads SKY_LIVE_SSE_BUFFER + clamp + assign.
// Idempotent; safe to call from init() + onEnvPrefixChange hooks.
func loadSseChanBuffer() {
	sseChanBuffer.Store(int32(parseSseChanBuffer(skyGetenv("LIVE_SSE_BUFFER"))))
}

// parseSseChanBuffer: malformed or non-positive falls back to the default
// rather than refusing to boot (the pattern of parsePositiveInt callers
// throughout live.go); a positive value is clamped to [min, max].
func parseSseChanBuffer(v string) int {
	if v == "" {
		return sseChanBufferDefault
	}
	n, err := strconv.Atoi(v)
	if err != nil || n <= 0 {
		return sseChanBufferDefault
	}
	if n < sseChanBufferMin {
		return sseChanBufferMin
	}
	if n > sseChanBufferMax {
		return sseChanBufferMax
	}
	return n
}

func init() {
	loadSseChanBuffer()
	onEnvPrefixChange(loadSseChanBuffer)
}

// recordSseDrop increments the sky_live_sse_drops_total counter for
// the given session id. Called from the `default:` arm of every
// sseCh writer. `sid` MAY be empty (e.g. test-constructed sessions
// that never enter a Store) — telemetry/store.go handles empty
// label values fine; downstream dashboards group those under a
// single empty-string series.
func recordSseDrop(sid string) {
	telemetry.Default().Inc("sky_live_sse_drops_total", map[string]string{
		"session": sid,
	})
}

// ── Phase 1 multi-tab SSE fan-out ────────────────────────────────
// A session's `sseCh` is a single ingress channel; the relay below
// drains it and fans every frame to all live connections so 2+ tabs
// of one session render identically + live. See the sseConns doc on
// liveSession for the locking contract.

// ensureSSERelay starts the per-session fan-out relay exactly once
// (sync.Once). The relay drains sess.sseCh and broadcasts each frame
// to every registered connection until the session is torn down
// (`done` closed on TTL evict / Delete). Idempotent: every handleSSE
// calls it; only the first launches the goroutine. The goroutine is
// bounded by the session lifetime — the same shape as the Time.every
// tick loop — and exits promptly on `done`.
// The recover is per FRAME. This relay is started under a sync.Once, so
// nothing restarts it: a panic in fanOutFrame ended the session's entire
// server-to-client channel for the process lifetime, and the tab went quiet
// with no error anywhere — the same failure the Time.every ticker had, on the
// path that carries every frame rather than one subscription's.
func (s *liveSession) ensureSSERelay() {
	StackGuard()
	s.sseRelay.Do(func() {
		StackGuard()
		go func() {
			defer recoverGoroutine("Sky.Live SSE relay")
			for {
				select {
				case <-s.done:
					return
				case fr := <-s.sseCh:
					periodic.Guard("live.sse-relay", periodicReport, func() error {
						s.fanOutFrame(fr, "")
						return nil
					})
				}
			}
		}()
	})
}

// registerSSEConn allocates a private outbound buffer for a new SSE
// connection and records its tab id. Returns the id (for
// unregisterSSEConn) + the channel handleSSE's loop reads. Lazy-inits
// the map so decoded / test-constructed sessions work without an
// explicit registry init.
func (s *liveSession) registerSSEConn(tab string) (uint64, chan sseFrame, chan struct{}) {
	s.sseConnMu.Lock()
	defer s.sseConnMu.Unlock()
	if s.sseConns == nil {
		s.sseConns = make(map[uint64]*sseConn)
	}
	s.sseConnSeq++
	id := s.sseConnSeq
	ch := make(chan sseFrame, sseBufferSize())
	resync := make(chan struct{}, 1)
	c := &sseConn{ch: ch, tab: tab, resync: resync, kick: make(chan struct{})}
	s.sseConns[id] = c
	// Widget commands pushed while no tab was connected go to this one; a
	// command that was lost meanwhile, or does not fit, resyncs its island.
	if s.initConnIslandsLocked(c) {
		c.outOfSync.Store(true)
		signalResync(c)
	}
	s.deliverPendingNavLocked(c)
	return id, ch, resync
}

// islandPendingMax bounds the widget commands kept for a session with no
// live connection, the same bound the client keeps per island.
const islandPendingMax = 256

// signalResync wakes a connection's handleSSE loop to ship a full-body resync.
// Non-blocking + cap-1, so a burst of drops coalesces into one resync.
func signalResync(c *sseConn) {
	select {
	case c.resync <- struct{}{}:
	default:
	}
}

// markAllConnsOutOfSync (#9) flags every live connection + signals its resync.
// Called at the INGRESS-drop sites (sess.sseCh full) — an ingress drop means the
// frame never reached the relay, so every connection missed it. Snapshots under
// the leaf lock, then flags/signals outside it (atomic set + non-blocking send).
func (s *liveSession) markAllConnsOutOfSync() {
	s.sseConnMu.Lock()
	conns := make([]*sseConn, 0, len(s.sseConns))
	for _, c := range s.sseConns {
		conns = append(conns, c)
	}
	s.sseConnMu.Unlock()
	for _, c := range conns {
		c.outOfSync.Store(true)
		signalResync(c)
	}
}

// connOutOfSync reports whether the connection was flagged by a drop.
func (s *liveSession) connOutOfSync(id uint64) bool {
	s.sseConnMu.Lock()
	c, ok := s.sseConns[id]
	s.sseConnMu.Unlock()
	return ok && c.outOfSync.Load()
}

// clearConnOutOfSync resets the flag once handleSSE has delivered the resync.
func (s *liveSession) clearConnOutOfSync(id uint64) {
	s.sseConnMu.Lock()
	c, ok := s.sseConns[id]
	s.sseConnMu.Unlock()
	if ok {
		c.outOfSync.Store(false)
	}
}

// unregisterSSEConn removes a connection on disconnect (handleSSE
// defer). Safe on an absent id / nil map.
func (s *liveSession) unregisterSSEConn(id uint64) {
	s.sseConnMu.Lock()
	defer s.sseConnMu.Unlock()
	delete(s.sseConns, id)
}

// fanOutFrame delivers fr to every live connection whose tab id is not
// exceptTab (exceptTab == "" → all connections). Non-blocking per
// connection: a full buffer drops the frame for THAT connection
// (counted via sky_live_sse_drops_total; the connection recovers on
// its next reconnect-resync) without blocking the relay or the other
// connections. Channels are snapshotted under the leaf lock, then sent
// to outside it so no send happens while sseConnMu is held.
func (s *liveSession) fanOutFrame(fr sseFrame, exceptTab string) {
	s.sseConnMu.Lock()
	if fr.island != "" {
		s.islandHandledLocked(fr.island, fr.g)
	}
	if len(s.sseConns) == 0 && fr.event == "island" {
		// No tab is connected: keep the widget command for the next one. The
		// queue is bounded; a command it gives up is recorded, so the next
		// tab resyncs that island.
		if len(s.islandPending) >= islandPendingMax {
			if old := s.islandPending[0]; old.island != "" {
				s.islandNoConnLostLocked(old.island, old.g)
			}
			s.islandPending = s.islandPending[1:]
		}
		s.islandPending = append(s.islandPending, fr)
		s.sseConnMu.Unlock()
		return
	}
	if fr.island != "" {
		// A numbered widget command: delivered or dropped under each
		// connection's island lock, so its sync map is exact.
		var dropped []*sseConn
		for _, c := range s.sseConns {
			if !islandSendLocked(c, fr) {
				dropped = append(dropped, c)
			}
		}
		s.sseConnMu.Unlock()
		for _, c := range dropped {
			recordSseDrop(s.currentSID())
			c.outOfSync.Store(true)
			signalResync(c)
		}
		return
	}
	conns := make([]*sseConn, 0, len(s.sseConns))
	for _, c := range s.sseConns {
		if exceptTab != "" && c.tab == exceptTab {
			continue
		}
		conns = append(conns, c)
	}
	s.sseConnMu.Unlock()
	for _, c := range conns {
		select {
		case c.ch <- fr:
		default:
			// #9: this connection's buffer is full — the frame is dropped and its
			// DOM silently diverges. Flag it + signal an inline resync so its
			// handleSSE loop ships the current full body (correcting the drop)
			// instead of leaving it permanently diverged.
			recordSseDrop(s.currentSID())
			c.outOfSync.Store(true)
			signalResync(c)
		}
	}
}

// hasSSEConnOtherThan reports whether any live connection other than
// exceptTab exists — the dispatch fan-out gate, so a lone tab pays no
// diff/marshal cost mirroring its own click to nobody.
func (s *liveSession) hasSSEConnOtherThan(exceptTab string) bool {
	s.sseConnMu.Lock()
	defer s.sseConnMu.Unlock()
	for _, c := range s.sseConns {
		if exceptTab == "" || c.tab != exceptTab {
			return true
		}
	}
	return false
}

// renderResyncFrame (#9) re-renders sess's CURRENT view into a full-body frame
// snapshot with a fresh seq — the same render the reconnect-resync performs. Used
// by the handleSSE drop-resync case: when a frame was dropped by a full buffer,
// the loop ships this to correct the client's silently-diverged DOM. Acquires
// sess.mu; returns ok=false when sess.model is nil (session not yet initialised).
func (app *liveApp) renderResyncFrame(sess *liveSession) (frameSnapshot, bool) {
	sess.mu.Lock()
	defer sess.mu.Unlock()
	if sess.model == nil {
		return frameSnapshot{}, false
	}
	var snap frameSnapshot
	func() {
		vn, _ := app.safeViewCall(sess.model)
		assignSkyIDs(&vn, app.skyIDPrefixOrDefault())
		applyStyleInjections(&vn)
		sess.handlers = map[string]any{}
		body := sess.renderBody(vn)
		sess.commitRender(&vn, body)
		sess.lastShippedBody = body
		snap = sess.prepareFrameSnapshot(body)
	}()
	return snap, true
}

// normaliseBasePath cleans up a SKY_LIVE_BASE_PATH value so the
// JS / meta-tag / proxy mount agree on a single canonical form.
// Rules: trim whitespace + trailing slashes, ensure a leading slash
// if non-empty. Empty input → empty output (root-mount; no prefix).
func normaliseBasePath(s string) string {
	s = strings.TrimSpace(s)
	if s == "" {
		return ""
	}
	s = strings.TrimRight(s, "/")
	if !strings.HasPrefix(s, "/") {
		s = "/" + s
	}
	return s
}

// pathInBasePath reports whether `path` falls under `basePath`. Both
// inputs already normalised (basePath via normaliseBasePath, path is
// whatever the browser sent). Matches:
//
//   - `path == basePath`                            ← exact (e.g. /_sky/console)
//   - `strings.HasPrefix(path, basePath + "/")`     ← inside subtree
//
// Excluded (so /_sky/consoleX doesn't match /_sky/console):
//
//   - bare-prefix-no-slash like "/_sky/consoleX".
//
// Empty basePath returns false (root-mounted apps don't claim any
// /_sky/ prefix — they're called from the OTHER dispatchRoot branch).
func pathInBasePath(path, basePath string) bool {
	if basePath == "" {
		return false
	}
	if path == basePath {
		return true
	}
	return strings.HasPrefix(path, basePath+"/")
}

// trimBasePathPrefix returns the "logical" path inside a sub-app's
// world by stripping its basePath prefix. Examples (basePath
// `/_sky/console`):
//
//	"/_sky/console"          → "/"
//	"/_sky/console/"         → "/"
//	"/_sky/console/about"    → "/about"
//	"/_sky/console/users/42" → "/users/42"
//	"/other"                 → "/other"   (unchanged when not in subtree)
//
// Empty basePath is the identity. Used by matchAnyRoute + applyRoute
// so sub-app routes stay basePath-agnostic.
func trimBasePathPrefix(path, basePath string) string {
	if basePath == "" {
		return path
	}
	if path == basePath {
		return "/"
	}
	if strings.HasPrefix(path, basePath+"/") {
		out := strings.TrimPrefix(path, basePath)
		if out == "" {
			return "/"
		}
		return out
	}
	return path
}

// ═══════════════════════════════════════════════════════════
// Helpers: tuple access, sky_call dispatch
// ═══════════════════════════════════════════════════════════

// avoid unused-import linter noise for time if not otherwise referenced
var _ = time.Now
