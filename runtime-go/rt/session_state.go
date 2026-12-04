//go:build !js

// session_state.go — the Std.Session kernels: explicit per-session server
// state (#374).
//
// An app that declares `App.withSessionState (Session.state codec fresh)`
// keeps one typed record per session on the server. Server code reads it
// with `Session.get` and changes it with `Session.update f`. The record never
// goes to the browser: it is not part of the model.
//
// WHERE THE RECORD LIVES
//
//   - Sky.Spa (the auto-split backend): in the session store, keyed by the
//     session id of the signed `sky_spa` token (session_state_store.go). The
//     generated backend runs each RPC, SSR page, init RPC, sign-out and
//     App.api handler inside Spa_sessionStateScope, and ONLY when the app has
//     the builder, so an app without it is unchanged.
//   - Sky.Live: in a slot on the live session (liveStateSlot), saved with the
//     session blob (storableSession).
//
// THE REQUEST SCOPE (Sky.Spa). Spa_sessionStateScope puts a *spaStateScope
// into the goroutine's trace context. The trace context travels into
// Task.parallel, Task.spawn and Task.timeout branches (goSky, task_go.go), so
// a Session call in a branch finds the request it belongs to. The scope:
//
//   - verifies the token lazily, on the first Session call only (an arm that
//     makes no Session call costs nothing);
//   - memoises the record: `get` reads the store once per request, and
//     `get` then `update` is one read and one write;
//   - lets the updates of one session id in this process take turns (two
//     tabs on one replica never race), and between replicas retries a lost
//     compare and swap at most sessionStateMaxAttempts times, with a
//     bounded full-jitter wait, then fails with Contended (no write is
//     lost in silence);
//   - with no valid token, `get` answers the fresh value with no store call,
//     and `update` mints a new anonymous token (an id, no claims, HMAC only)
//     and sends it as `Set-Cookie` on the response. A page response
//     (mintPage) mints one up front, so the first RPCs of a new visitor in
//     several tabs share one id. A response sets the cookie only when the
//     scope minted one.
//
// ERRORS. Domain "session", fixed texts that never carry a value:
// StoreUnavailable (Unavailable, retryable: the store did not answer; the
// call fails closed), TooLarge (InvalidInput: the new value is over the
// limit; nothing was written), Contended (Unavailable, retryable), NoSession
// (InvalidInput: no web session in scope, such as a CLI or a background job).
//
// A stored value that does not decode with the app's codec (the type changed
// in a deploy) reads as the fresh value; the log line names the class only.
// A value equal to the fresh value is not stored (the record is deleted).

package rt

import (
	"bytes"
	"context"
	"math"
	"math/rand/v2"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

// sessionStateDefaultMaxBytes is the default limit of one encoded record.
// `Session.withMaxBytes` sets it in code; SKY_SESSION_STATE_MAX_BYTES may
// only lower it.
const sessionStateDefaultMaxBytes = 16 * 1024

// sessionStateMaxAttempts bounds the compare and swap retries of one update.
const sessionStateMaxAttempts = 8

// Between two compare and swap attempts an update waits a full-jitter time:
// uniform in [0, min(sessionStateBackoffMax, sessionStateBackoffBase << attempt)).
// Without it, writers that lost a race read and write again in lockstep and
// can spend the whole retry budget together. The worst case wait of one
// update stays a few milliseconds per retry.
const (
	sessionStateBackoffBase = 500 * time.Microsecond
	sessionStateBackoffMax  = 8 * time.Millisecond
)

func sessionStateBackoffCeiling(attempt int) time.Duration {
	if d := sessionStateBackoffBase << attempt; attempt < 5 && d < sessionStateBackoffMax {
		return d
	}
	return sessionStateBackoffMax
}

func sessionStateBackoff(attempt int) time.Duration {
	return time.Duration(rand.Int64N(int64(sessionStateBackoffCeiling(attempt)))) // #nosec G404 -- jitter for a retry wait, not a secret or a token
}

// Store call counters, for the perf gates: an arm without a Session call
// makes no store call, and get then update is one read and one write.
var (
	sessionStateLoads  atomic.Int64
	sessionStateWrites atomic.Int64
)

// ── errors ──────────────────────────────────────────────────────────

const sessionStateDomain = "session"

const (
	sessionErrStoreUnavailable = "StoreUnavailable"
	sessionErrTooLarge         = "TooLarge"
	sessionErrContended        = "Contended"
	sessionErrNoSession        = "NoSession"
)

// sessionStateError builds the Sky Error of one code. The texts are fixed:
// an error never carries a stored value, a session id or a token.
func sessionStateError(code string) any {
	f := DomainFailure{Domain: sessionStateDomain, Code: code, RetryAfterMs: -1}
	switch code {
	case sessionErrStoreUnavailable:
		f.Retryable = true
		return ErrDomain(errKindUnavailable, "Session: the session store is unavailable", f)
	case sessionErrTooLarge:
		return ErrDomain(errKindInvalidInput, "Session: the new session state is larger than its limit; nothing was written", f)
	case sessionErrContended:
		f.Retryable = true
		return ErrDomain(errKindUnavailable, "Session: too many concurrent changes to this session's state; try again", f)
	default:
		return ErrDomain(errKindInvalidInput, "Session: no web session is in scope (Session.get and Session.update run in a server request of an app with App.withSessionState)", f)
	}
}

func sessionStateErr(code string) any { return Err[any, any](sessionStateError(code)) }

// sessionStateLimit is the limit in force for a State whose code value is
// maxBytes.
func sessionStateLimit(maxBytes int) int {
	n := resolveLowerOnlyLimitFor(skyEnvName("SESSION_STATE_MAX_BYTES"),
		strconv.Itoa(maxBytes), sessionStateDefaultMaxBytes, "Session.withMaxBytes")
	// The limit is held in an int, which is 32 bits on some targets: a limit
	// past math.MaxInt32 (a 2 GiB record, never meant) is lowered to it so
	// the conversion is exact everywhere and never wraps to a negative limit.
	if n > math.MaxInt32 {
		n = math.MaxInt32
	}
	return int(n)
}

// sessionStateDecode runs the codec's decoder over a stored body. ok false:
// the body does not decode (logged once, class only).
func sessionStateDecode(decode any, body []byte) (any, bool) {
	StackGuard()
	// The codec's decoder is typed code: its Result is a SkyResult of the
	// state's own Go type (SkyResult[any, Main_Basket]), not always
	// SkyResult[any, any], so the fields are read by reflection when the
	// plain assertion misses.
	res := SkyCall(decode, string(body))
	var value any
	ok := false
	if r, plain := res.(SkyResult[any, any]); plain {
		value, ok = r.OkValue, r.Tag == 0
	} else if tag, okField, _, found := reflectResultFields(res); found && tag == 0 {
		value, ok = okField.Interface(), true
	}
	if !ok {
		logOnce("session-state-undecodable", func() {
			logStructured("warn", "session.state-undecodable",
				"detail", "a stored session state does not decode with the app's codec "+
					"(did its type change in a deploy?); the session starts from the fresh value")
		})
		return nil, false
	}
	return value, true
}

func sessionStateEncode(encode, v any) []byte {
	return []byte(AsString(SkyCall(encode, v)))
}

// ── the Sky.Spa request scope ───────────────────────────────────────

type spaStateScopeKey struct{}

// spaStateScope is one request's session state scope. mu serialises the
// Session calls of the request's parallel branches.
type spaStateScope struct {
	mu     sync.Mutex
	secret any
	token  string

	idDone bool
	sid    string
	exp    time.Time

	minted string // the token this scope minted ("" none)
	newSid bool   // sid was minted here: it has no record yet

	loaded bool
	found  bool
	row    sessionStateRow
	value  any // the decoded value; valid when loaded
	fresh  bool
}

func currentSpaStateScope() *spaStateScope {
	sc, _ := CurrentTraceContext().Value(spaStateScopeKey{}).(*spaStateScope)
	return sc
}

// tokenIdentity reads the session id and expiry of a token, checking only
// its signature and expiry (no store call). The ended check is part of the
// store's own read and write (the ended-alias anti-join).
func tokenIdentity(secret any, token string) (string, time.Time) {
	if token == "" {
		return "", time.Time{}
	}
	claims, ok := okClaims(Auth_verifyToken(secret, token))
	if !ok {
		return "", time.Time{}
	}
	sid := claimString(claims, "sid")
	if sid == "" {
		return "", time.Time{}
	}
	return sid, claimExp(claims)
}

// identityLocked resolves the session id once. Caller holds sc.mu.
func (sc *spaStateScope) identityLocked() {
	if sc.idDone {
		return
	}
	sc.idDone = true
	sc.sid, sc.exp = tokenIdentity(sc.secret, sc.token)
}

// mintLocked signs a new anonymous token (an id and its lifetime, no
// claims) and makes it the scope's identity. Caller holds sc.mu.
func (sc *spaStateScope) mintLocked() bool {
	keyBytes, errRes := coerceAuthSecret(sc.secret, "sessionState")
	if errRes != nil {
		return false
	}
	sid := generateSkySessionID()
	now := time.Now()
	exp := now.Add(spaSessionLifetime())
	tok, ok := okString(signHS256Claims(keyBytes, map[string]any{
		"sid": sid, "iat": now.Unix(), "exp": exp.Unix(),
	}, "sessionState"))
	if !ok {
		return false
	}
	sc.minted, sc.token, sc.newSid = tok, tok, true
	sc.idDone, sc.sid, sc.exp = true, sid, time.Unix(exp.Unix(), 0)
	return true
}

// loadLocked reads the record once per scope. Caller holds sc.mu.
func (sc *spaStateScope) loadLocked(ss sessionStateStore, decode, fresh any) error {
	if sc.loaded {
		return nil
	}
	sc.identityLocked()
	if sc.sid == "" || sc.newSid {
		// No session, or one minted in this request: no record exists.
		sc.loaded, sc.found, sc.row, sc.value, sc.fresh = true, false, sessionStateRow{}, fresh, true
		return nil
	}
	sessionStateLoads.Add(1)
	spaForgeEffect("session.state-read")
	row, found, err := ss.loadState(sc.sid)
	if err != nil {
		return err
	}
	sc.loaded, sc.found, sc.row = true, found, row
	sc.value, sc.fresh = fresh, true
	if found {
		if v, ok := sessionStateDecode(decode, row.body); ok {
			sc.value, sc.fresh = v, false
		}
	}
	return nil
}

// spaStateStore is the session store's state interface, or an error when
// the store cannot answer.
func spaStateStore() (sessionStateStore, error) {
	st, err := spaRevocationStore()
	if err != nil {
		return nil, err
	}
	ss, ok := st.(sessionStateStore)
	if !ok {
		return nil, errSessionStateUnsupported
	}
	return ss, nil
}

var errSessionStateUnsupported = &sessionStateStoreError{"the session store keeps no session state"}

type sessionStateStoreError struct{ s string }

func (e *sessionStateStoreError) Error() string { return e.s }

func reportSessionStateStoreError(op string, err error) {
	logStructured("error", "session.state-store.failed",
		"detail", "the session store could not answer a Session."+op+"; the call fails closed",
		"error", err.Error())
}

func (sc *spaStateScope) get(decode, fresh any) any {
	sc.mu.Lock()
	defer sc.mu.Unlock()
	if sc.loaded {
		return Ok[any, any](sc.value)
	}
	sc.identityLocked()
	if sc.sid == "" || sc.newSid {
		// No session yet: the fresh value, with no store call.
		return Ok[any, any](fresh)
	}
	ss, err := spaStateStore()
	if err != nil {
		reportSessionStateStoreError("get", err)
		return sessionStateErr(sessionErrStoreUnavailable)
	}
	if err := sc.loadLocked(ss, decode, fresh); err != nil {
		reportSessionStateStoreError("get", err)
		return sessionStateErr(sessionErrStoreUnavailable)
	}
	return Ok[any, any](sc.value)
}

func (sc *spaStateScope) update(decode, encode, fresh any, limit int, f any) any {
	StackGuard()
	sc.mu.Lock()
	defer sc.mu.Unlock()
	ss, err := spaStateStore()
	if err != nil {
		reportSessionStateStoreError("update", err)
		return sessionStateErr(sessionErrStoreUnavailable)
	}
	// Updates of one session id in this process take turns, so two tabs on
	// one replica never race each other; the compare and swap below decides
	// between replicas.
	sc.identityLocked()
	if sc.sid != "" && !sc.newSid {
		unlock, ok := lockSessionState(sc.sid)
		if !ok {
			return sessionStateErr(sessionErrContended)
		}
		defer unlock()
	}
	freshBody := sessionStateEncode(encode, fresh)
	for attempt := 0; attempt < sessionStateMaxAttempts; attempt++ {
		if err := sc.loadLocked(ss, decode, fresh); err != nil {
			reportSessionStateStoreError("update", err)
			return sessionStateErr(sessionErrStoreUnavailable)
		}
		nv := SkyCall(f, sc.value)
		body := sessionStateEncode(encode, nv)
		if len(body) > limit {
			return sessionStateErr(sessionErrTooLarge)
		}
		var write []byte
		if !bytes.Equal(body, freshBody) {
			write = body
		}
		if !sc.found && write == nil {
			sc.value, sc.fresh = nv, true
			return Ok[any, any](nv) // the fresh value: nothing to store
		}
		if sc.found && write != nil && bytes.Equal(write, sc.row.body) {
			sc.value = nv
			return Ok[any, any](nv) // unchanged: no write
		}
		if sc.sid == "" && !sc.mintLocked() {
			return sessionStateErr(sessionErrNoSession)
		}
		var prev int64
		if sc.found {
			prev = sc.row.version
		}
		sessionStateWrites.Add(1)
		spaForgeEffect("session.state-write")
		ok, err := ss.casState(sc.sid, prev, write, sc.exp)
		switch {
		case err == errSessionStateEnded:
			// The cookie was signed out: it may not write again. A new
			// anonymous session starts (the next attempt mints one).
			sc.sid, sc.token, sc.loaded, sc.newSid = "", "", false, false
			continue
		case err != nil:
			reportSessionStateStoreError("update", err)
			return sessionStateErr(sessionErrStoreUnavailable)
		case ok:
			if write == nil {
				sc.found, sc.row = false, sessionStateRow{}
			} else {
				sc.found, sc.row = true, sessionStateRow{version: prev + 1, body: write}
			}
			sc.value, sc.fresh = nv, write == nil
			return Ok[any, any](nv)
		default:
			// Another write won: wait a full-jitter time, then read it and
			// apply f again.
			sc.loaded = false
			if attempt+1 < sessionStateMaxAttempts {
				time.Sleep(sessionStateBackoff(attempt))
			}
		}
	}
	return sessionStateErr(sessionErrContended)
}

// ── the Sky.Live slot ───────────────────────────────────────────────

// liveStateSlot is a live session's Std.Session state: the codec's JSON
// (nil: the fresh value) and its version.
type liveStateSlot struct {
	mu      sync.Mutex
	body    []byte
	version int64
}

func (s *liveStateSlot) snapshot() ([]byte, int64) {
	s.mu.Lock()
	defer s.mu.Unlock()
	return append([]byte(nil), s.body...), s.version
}

func (s *liveStateSlot) restore(body []byte, version int64) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if len(body) == 0 {
		body = nil
	}
	s.body, s.version = body, version
}

func (s *liveStateSlot) clear() {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.body = nil
	s.version++
}

func (s *liveStateSlot) get(decode, fresh any) any {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.body == nil {
		return Ok[any, any](fresh)
	}
	if v, ok := sessionStateDecode(decode, s.body); ok {
		return Ok[any, any](v)
	}
	return Ok[any, any](fresh)
}

func (s *liveStateSlot) update(decode, encode, fresh any, limit int, f any) any {
	s.mu.Lock()
	defer s.mu.Unlock()
	cur := fresh
	if s.body != nil {
		if v, ok := sessionStateDecode(decode, s.body); ok {
			cur = v
		}
	}
	nv := SkyCall(f, cur)
	body := sessionStateEncode(encode, nv)
	if len(body) > limit {
		return sessionStateErr(sessionErrTooLarge)
	}
	if bytes.Equal(body, sessionStateEncode(encode, fresh)) {
		body = nil
	}
	if !bytes.Equal(body, s.body) || (body == nil) != (s.body == nil) {
		s.body = body
		s.version++
	}
	return Ok[any, any](nv)
}

// ── kernels ─────────────────────────────────────────────────────────

// Session_get : (String -> Result Error s) -> s -> Task Error s
//
// (the codec's decoder, the fresh value) The session's state, or the fresh
// value when the session has none.
func Session_get(decode, fresh any) any {
	return func() any {
		if sc := currentSpaStateScope(); sc != nil {
			return sc.get(decode, fresh)
		}
		if sess := currentLiveSession(); sess != nil && sessionStateOn.Load() {
			return sess.stateSlot.get(decode, fresh)
		}
		return sessionStateErr(sessionErrNoSession)
	}
}

// Session_update : (String -> Result Error s) -> (s -> String) -> s -> Int -> (s -> s) -> Task Error s
//
// (decoder, encoder, fresh value, the code's byte limit, f) Applies f to the
// state atomically and returns the new state.
func Session_update(decode, encode, fresh, maxBytes, f any) any {
	return func() any {
		if r := ssrSuppressedWrite("session.update"); r != nil {
			return r
		}
		limit := sessionStateLimit(AsInt(maxBytes))
		if sc := currentSpaStateScope(); sc != nil {
			return sc.update(decode, encode, fresh, limit, f)
		}
		if sess := currentLiveSession(); sess != nil && sessionStateOn.Load() {
			return sess.stateSlot.update(decode, encode, fresh, limit, f)
		}
		return sessionStateErr(sessionErrNoSession)
	}
}

// Spa_sessionStateScope : Bool -> Secret -> Request -> Task Error Response -> Task Error Response
//
// (mintPage, secret, request, handler) Runs the handler with the request's
// session state scope in its context. mintPage (a page response): a visitor
// with no valid token gets one now. The response sets `sky_spa` only when
// the scope minted a token, and is then marked `Cache-Control: private`.
func Spa_sessionStateScope(mintPage, secret, req, inner any) any {
	return func() any {
		StackGuard()
		sessionStateOn.Store(true)
		r, _ := asSkyRequest(req)
		token, _ := spaEffectiveToken(secret, r.Cookies)
		sc := &spaStateScope{secret: secret, token: token}
		if b, _ := mintPage.(bool); b {
			if sid, _ := tokenIdentity(secret, token); sid == "" {
				sc.mu.Lock()
				sc.mintLocked()
				sc.mu.Unlock()
			}
		}
		res := runInSpaStateScope(sc, inner)
		sc.mu.Lock()
		minted := sc.minted
		sc.mu.Unlock()
		if minted == "" || res.Tag != 0 {
			return res
		}
		resp, ok := asSkyResponse(res.OkValue)
		if !ok {
			return res
		}
		return Ok[any, any](withMintedSessionCookie(resp, minted))
	}
}

// runInSpaStateScope forces the handler's task with the scope in the
// goroutine's trace context, and restores the previous context after it,
// panic or not.
func runInSpaStateScope(sc *spaStateScope, inner any) SkyResult[any, any] {
	prev := CurrentTraceContext()
	SetGoroutineTraceContext(context.WithValue(prev, spaStateScopeKey{}, sc))
	defer SetGoroutineTraceContext(prev)
	return forceTask(inner)
}

// withMintedSessionCookie adds the minted token as `sky_spa` (unless the
// handler already set `sky_spa`, a sign-in) and marks the response private.
func withMintedSessionCookie(resp SkyResponse, tok string) SkyResponse {
	for _, c := range resp.Cookies {
		if strings.HasPrefix(c, spaSessionCookieName+"=") {
			return resp
		}
	}
	resp = addSetCookie(resp, spaSessionCookieName+"="+tok+"; "+securifyCookieAttrs(spaSessionCookieSetAttrs()))
	cc := canonicalHeaders(resp.Headers)["Cache-Control"]
	switch {
	case cc == "":
		cc = "private, no-store"
	case !strings.Contains(cc, "private") && !strings.Contains(cc, "no-store"):
		cc = "private, " + strings.ReplaceAll(cc, "public", "no-store")
	}
	return withResponseHeader(resp, "Cache-Control", cc)
}

// Spa_sessionStateBoot : () -> Task Error ()
//
// The boot step of a Sky.Spa backend whose app has App.withSessionState. It
// opens the session store. In production it refuses an explicit memory
// store when SKY_SPA_SESSION_SECRET is set (several replicas): each replica
// would keep its own state, and a visitor's state would change with the
// replica that answers.
func Spa_sessionStateBoot(_ any) any {
	return func() any {
		sessionStateOn.Store(true)
		_ = Spa_sessionSecret(nil)
		if productionFromEnv() && spaSessionSecretShared && resolveStoreKind("") == "memory" {
			return Err[any, any](ErrUnavailable("Sky.Spa did not start: App.withSessionState keeps session state in the " +
				"session store, the store is `memory` and SKY_SPA_SESSION_SECRET is set (several replicas?), so each " +
				"replica would keep its own state. Set [live] store / SKY_LIVE_STORE to postgres or redis " +
				"(docs/skyspa/auto-split.md §25)."))
		}
		_, err := spaRevocationStore()
		if err != nil && productionFromEnv() && resolveStoreKind("") == "" {
			return Err[any, any](ErrUnavailable("Sky.Spa did not start: session state cannot be stored: " + err.Error()))
		}
		return Ok[any, any](struct{}{})
	}
}

// spaDeleteSessionState deletes the state of a session id that ended (sign-out)
// or was replaced (a change of identity). The ended alias is written first,
// so the record is already unreadable; this removes it. Only with the
// builder: an app without it makes no store call here.
func spaDeleteSessionState(sid string) {
	if sid == "" || !sessionStateOn.Load() {
		return
	}
	ss, err := spaStateStore()
	if err == nil {
		sessionStateWrites.Add(1)
		err = ss.deleteState(sid)
	}
	if err != nil {
		logStructured("error", "session.state-delete.failed",
			"detail", "the session state of an ended session id could not be deleted; it is unreadable and is reaped at its expiry",
			"error", err.Error())
	}
}

// ── per-process turn taking ─────────────────────────────────────────

// sessionStateLockWait bounds how long an update waits for its turn behind
// the other updates of the same session id in this process. Past it the
// update fails with the retryable Contended error.
const sessionStateLockWait = 5 * time.Second

// sessionStateTurn is the turn of one session id: a one-slot semaphore and
// the number of updates holding or waiting for it. The entry is removed when
// the count falls to zero, so the map holds only ids being updated now.
type sessionStateTurn struct {
	slot chan struct{}
	refs int
}

var sessionStateTurns = struct {
	mu sync.Mutex
	m  map[string]*sessionStateTurn
}{m: map[string]*sessionStateTurn{}}

// lockSessionState waits for the turn of sid. It returns the release
// function, or false when the wait ran past sessionStateLockWait.
func lockSessionState(sid string) (func(), bool) {
	StackGuard()
	sessionStateTurns.mu.Lock()
	t := sessionStateTurns.m[sid]
	if t == nil {
		t = &sessionStateTurn{slot: make(chan struct{}, 1)}
		sessionStateTurns.m[sid] = t
	}
	t.refs++
	sessionStateTurns.mu.Unlock()
	leave := func() {
		sessionStateTurns.mu.Lock()
		t.refs--
		if t.refs == 0 {
			delete(sessionStateTurns.m, sid)
		}
		sessionStateTurns.mu.Unlock()
	}
	timer := time.NewTimer(sessionStateLockWait)
	defer timer.Stop()
	select {
	case t.slot <- struct{}{}:
		return func() { StackGuard(); <-t.slot; leave() }, true
	case <-timer.C:
		leave()
		return nil, false
	}
}
