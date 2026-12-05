//go:build !js

package rt

// Gates for the Std.Session kernels and the Sky.Spa request scope
// (session_state.go, #374 P2). The store contract itself is proven per
// backend in session_state_store_test.go.

import (
	"errors"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"
)

// An Int session state: the codec is decimal text.
var (
	stDecode = func(s any) any {
		n, err := strconv.Atoi(AsString(s))
		if err != nil {
			return Err[any, any](ErrDecode("not an int"))
		}
		return Ok[any, any](n)
	}
	stEncode = func(v any) any { return strconv.Itoa(AsInt(v)) }
	stFresh  = 0
	stInc    = func(v any) any { return AsInt(v) + 1 }
)

func stGet() any { return Session_get(stDecode, stFresh) }
func stUpdate(f func(any) any) any {
	return Session_update(stDecode, stEncode, stFresh, sessionStateDefaultMaxBytes, f)
}

func stRun(t *testing.T, task any) SkyResult[any, any] {
	t.Helper()
	return forceTask(task)
}

func stCounters() (int64, int64) { return sessionStateLoads.Load(), sessionStateWrites.Load() }

// stRequest runs a handler task in a session state scope with the given
// cookie and returns the response.
func stRequest(t *testing.T, mintPage bool, cookie string, handler any) SkyResponse {
	t.Helper()
	cookies := map[string]string{}
	if cookie != "" {
		cookies[spaSessionCookieName] = cookie
	}
	thunk := Spa_sessionStateScope(mintPage, spaTestSecret, SkyRequest{Cookies: cookies}, handler).(func() any)
	r, ok := thunk().(SkyResult[any, any])
	if !ok || r.Tag != 0 {
		t.Fatalf("the scoped handler failed: %#v", r)
	}
	resp, ok := asSkyResponse(r.OkValue)
	if !ok {
		t.Fatalf("not a response: %#v", r.OkValue)
	}
	return resp
}

// stHandler runs a Session task inside a handler and records its result.
func stHandler(task any, out *SkyResult[any, any]) any {
	return func() any {
		*out = forceTask(task)
		return Ok[any, any](SkyResponse{Status: 200})
	}
}

func mintedCookie(resp SkyResponse) string {
	for _, c := range resp.Cookies {
		if strings.HasPrefix(c, spaSessionCookieName+"=") {
			v := strings.TrimPrefix(c, spaSessionCookieName+"=")
			return v[:strings.Index(v, ";")]
		}
	}
	return ""
}

func withSessionStateOn(t *testing.T) *memoryStore {
	t.Helper()
	st := withMemoryRevocations(t)
	prev := sessionStateOn.Load()
	sessionStateOn.Store(true)
	t.Cleanup(func() { sessionStateOn.Store(prev) })
	return st
}

func errCode(r SkyResult[any, any]) string {
	if r.Tag == 0 {
		return ""
	}
	f, ok := DomainOf(r.ErrValue)
	if !ok || f.Domain != sessionStateDomain {
		return "?"
	}
	return f.Code
}

func TestSessionState_NoSessionOutsideAScope(t *testing.T) {
	if r := stRun(t, stGet()); errCode(r) != sessionErrNoSession {
		t.Fatalf("get outside a web request must be NoSession: %#v", r)
	}
	if r := stRun(t, stUpdate(stInc)); errCode(r) != sessionErrNoSession {
		t.Fatalf("update outside a web request must be NoSession: %#v", r)
	}
}

// An arm that makes no Session call does no store call and sets no cookie.
func TestSessionState_ArmWithoutSessionCallsDoesNoStoreCall(t *testing.T) {
	withSessionStateOn(t)
	l0, w0 := stCounters()
	tok := spaSign(t, "", spaSignedIn())
	resp := stRequest(t, false, tok, func() any { return Ok[any, any](SkyResponse{Status: 200}) })
	resp2 := stRequest(t, false, "", func() any { return Ok[any, any](SkyResponse{Status: 200}) })
	l1, w1 := stCounters()
	if l1 != l0 || w1 != w0 {
		t.Fatalf("PERF: an arm without Session calls made %d reads and %d writes", l1-l0, w1-w0)
	}
	if mintedCookie(resp) != "" || mintedCookie(resp2) != "" {
		t.Fatal("an arm without Session calls must not set a cookie")
	}
}

func TestSessionState_GetWithNoCookieIsFreshWithNoStoreCall(t *testing.T) {
	withSessionStateOn(t)
	l0, w0 := stCounters()
	var got SkyResult[any, any]
	resp := stRequest(t, false, "", stHandler(stGet(), &got))
	if got.Tag != 0 || AsInt(got.OkValue) != 0 {
		t.Fatalf("get with no cookie must be the fresh value: %#v", got)
	}
	if l, w := stCounters(); l != l0 || w != w0 {
		t.Fatal("PERF: get with no cookie must make no store call")
	}
	if mintedCookie(resp) != "" {
		t.Fatal("get alone must not mint a cookie")
	}
}

func TestSessionState_UpdateWithNoCookieMintsAndPersists(t *testing.T) {
	st := withSessionStateOn(t)
	var got SkyResult[any, any]
	resp := stRequest(t, false, "", stHandler(stUpdate(stInc), &got))
	if got.Tag != 0 || AsInt(got.OkValue) != 1 {
		t.Fatalf("update: %#v", got)
	}
	tok := mintedCookie(resp)
	if tok == "" {
		t.Fatal("update with no cookie must mint a sky_spa cookie")
	}
	if cc := canonicalHeaders(resp.Headers)["Cache-Control"]; !strings.Contains(cc, "private") {
		t.Fatalf("a response that mints a cookie must be private, Cache-Control=%q", cc)
	}
	claims, ok := okClaims(Auth_verifyToken(spaTestSecret, tok))
	if !ok || claimString(claims, "sid") == "" || len(claims) != 3 {
		t.Fatalf("the minted token must carry only sid, iat and exp: %#v", claims)
	}
	row, found, _ := st.loadState(claimString(claims, "sid"))
	if !found || string(row.body) != "1" {
		t.Fatalf("the state must be stored under the minted id: %+v %v", row, found)
	}
	// The next request with that cookie reads it.
	var again SkyResult[any, any]
	stRequest(t, false, tok, stHandler(stGet(), &again))
	if AsInt(again.OkValue) != 1 {
		t.Fatalf("a later request must read the state: %#v", again)
	}
}

func TestSessionState_PageResponseMintsUpFront(t *testing.T) {
	withSessionStateOn(t)
	l0, w0 := stCounters()
	resp := stRequest(t, true, "", func() any { return Ok[any, any](SkyResponse{Status: 200}) })
	if mintedCookie(resp) == "" {
		t.Fatal("a page response with no valid cookie must mint one")
	}
	if l, w := stCounters(); l != l0 || w != w0 {
		t.Fatal("minting a cookie must write no record")
	}
	// A page with a valid cookie keeps it.
	tok := spaSign(t, "", spaSignedIn())
	if c := mintedCookie(stRequest(t, true, tok, func() any { return Ok[any, any](SkyResponse{Status: 200}) })); c != "" {
		t.Fatal("a page with a valid cookie must not mint another")
	}
}

// get then update in one request is one read and one write; a second get is
// memoised.
func TestSessionState_GetThenUpdateIsOneReadOneWrite(t *testing.T) {
	withSessionStateOn(t)
	tok := spaSign(t, "", spaSignedIn())
	var seed SkyResult[any, any]
	stRequest(t, false, tok, stHandler(stUpdate(stInc), &seed))
	l0, w0 := stCounters()
	var a, b, c SkyResult[any, any]
	stRequest(t, false, tok, func() any {
		a = forceTask(stGet())
		b = forceTask(stGet())
		c = forceTask(stUpdate(stInc))
		return Ok[any, any](SkyResponse{Status: 200})
	})
	l1, w1 := stCounters()
	if l1-l0 != 1 || w1-w0 != 1 {
		t.Fatalf("PERF: get, get, update must be 1 read and 1 write, got %d and %d", l1-l0, w1-w0)
	}
	if AsInt(a.OkValue) != 1 || AsInt(b.OkValue) != 1 || AsInt(c.OkValue) != 2 {
		t.Fatalf("values: %v %v %v", a.OkValue, b.OkValue, c.OkValue)
	}
}

// The scope travels into Task.parallel branches.
func TestSessionState_ScopeReachesParallelBranches(t *testing.T) {
	withSessionStateOn(t)
	tok := spaSign(t, "", spaSignedIn())
	var r SkyResult[any, any]
	stRequest(t, false, tok, stHandler(Task_parallel([]any{stUpdate(stInc), stUpdate(stInc), stUpdate(stInc)}), &r))
	if r.Tag != 0 {
		t.Fatalf("Session calls in Task.parallel branches must find the request: %#v", r)
	}
	var got SkyResult[any, any]
	stRequest(t, false, tok, stHandler(stGet(), &got))
	if AsInt(got.OkValue) != 3 {
		t.Fatalf("three parallel updates must all land: %#v", got)
	}
}

// Concurrent requests on one session lose no write: every update that
// succeeds is counted, the others fail with Contended.
func TestSessionState_ConcurrentRequestsLoseNoWrite(t *testing.T) {
	withSessionStateOn(t)
	tok := spaSign(t, "", spaSignedIn())
	const n = 40
	var wg sync.WaitGroup
	var mu sync.Mutex
	ok, contended := 0, 0
	for i := 0; i < n; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			var r SkyResult[any, any]
			stRequest(t, false, tok, stHandler(stUpdate(stInc), &r))
			mu.Lock()
			defer mu.Unlock()
			switch {
			case r.Tag == 0:
				ok++
			case errCode(r) == sessionErrContended:
				contended++
			default:
				t.Errorf("unexpected result: %#v", r)
			}
		}()
	}
	wg.Wait()
	var got SkyResult[any, any]
	stRequest(t, false, tok, stHandler(stGet(), &got))
	if AsInt(got.OkValue) != ok || ok+contended != n {
		t.Fatalf("lost write: %d succeeded, %d contended, the state is %v", ok, contended, got.OkValue)
	}
}

func TestSessionState_TooLargeWritesNothing(t *testing.T) {
	withSessionStateOn(t)
	tok := spaSign(t, "", spaSignedIn())
	big := func(any) any { return 1234567 }
	var r SkyResult[any, any]
	stRequest(t, false, tok, stHandler(Session_update(stDecode, stEncode, stFresh, 4, big), &r))
	if errCode(r) != sessionErrTooLarge {
		t.Fatalf("a value over the limit must be TooLarge: %#v", r)
	}
	var got SkyResult[any, any]
	stRequest(t, false, tok, stHandler(stGet(), &got))
	if AsInt(got.OkValue) != 0 {
		t.Fatal("TooLarge must write nothing")
	}
	if f, _ := DomainOf(r.ErrValue); f.Retryable {
		t.Fatal("TooLarge is not retryable")
	}
}

// SKY_SESSION_STATE_MAX_BYTES may only lower the code's limit.
func TestSessionState_EnvMayOnlyLowerTheLimit(t *testing.T) {
	name := skyEnvName("SESSION_STATE_MAX_BYTES")
	t.Setenv(name, "100")
	if got := sessionStateLimit(sessionStateDefaultMaxBytes); got != 100 {
		t.Fatalf("the operator may lower the limit: %d", got)
	}
	t.Setenv(name, "999999")
	if got := sessionStateLimit(sessionStateDefaultMaxBytes); got != sessionStateDefaultMaxBytes {
		t.Fatalf("SECURITY: the operator must not raise the limit: %d", got)
	}
	if got := sessionStateLimit(64); got != 64 {
		t.Fatalf("withMaxBytes 64 with a larger operator value stays 64: %d", got)
	}
}

// The limit is an int64 end to end: a code limit past 2 GiB is kept exactly,
// never narrowed (CodeQL go/incorrect-integer-conversion), and the body
// length compares against it without a conversion of the limit.
func TestSessionState_LimitIsNeverNarrowed(t *testing.T) {
	t.Setenv(skyEnvName("SESSION_STATE_MAX_BYTES"), "")
	big := int64(1<<31 + 5)
	if strconv.IntSize == 64 {
		if got := sessionStateLimit(int(big)); got != big {
			t.Fatalf("a code limit past 2 GiB: got %d, want %d", got, big)
		}
	}
	var _ int64 = sessionStateLimit(64)
}

func TestSessionState_StoreDownFailsClosed(t *testing.T) {
	prev := sessionStateOn.Load()
	sessionStateOn.Store(true)
	t.Cleanup(func() { sessionStateOn.Store(prev) })
	restore := setSpaRevocationStoreForTest(nil, errors.New("store down"))
	t.Cleanup(restore)
	tok := spaSign(t, "", map[string]any{})
	var g, u SkyResult[any, any]
	stRequest(t, false, tok, stHandler(stGet(), &g))
	stRequest(t, false, tok, stHandler(stUpdate(stInc), &u))
	if errCode(g) != sessionErrStoreUnavailable || errCode(u) != sessionErrStoreUnavailable {
		t.Fatalf("a store that cannot answer must fail closed: get=%#v update=%#v", g, u)
	}
	if f, _ := DomainOf(u.ErrValue); !f.Retryable {
		t.Fatal("StoreUnavailable is retryable")
	}
}

func TestSessionState_UndecodableValueResetsToFresh(t *testing.T) {
	st := withSessionStateOn(t)
	tok := spaSign(t, "", spaSignedIn())
	sid, _ := tokenIdentity(spaTestSecret, tok)
	if ok, _ := st.casState(sid, 0, []byte(`{"old":"shape"}`), time.Now().Add(time.Hour)); !ok {
		t.Fatal("seed")
	}
	var g, u SkyResult[any, any]
	stRequest(t, false, tok, stHandler(stGet(), &g))
	stRequest(t, false, tok, stHandler(stUpdate(stInc), &u))
	if g.Tag != 0 || AsInt(g.OkValue) != 0 || u.Tag != 0 || AsInt(u.OkValue) != 1 {
		t.Fatalf("an undecodable value must read as fresh and be replaced: %#v %#v", g, u)
	}
}

func TestSessionState_FreshValueDeletesTheRecord(t *testing.T) {
	st := withSessionStateOn(t)
	tok := spaSign(t, "", spaSignedIn())
	sid, _ := tokenIdentity(spaTestSecret, tok)
	var r SkyResult[any, any]
	stRequest(t, false, tok, stHandler(stUpdate(stInc), &r))
	stRequest(t, false, tok, stHandler(stUpdate(func(any) any { return 0 }), &r))
	if _, found, _ := st.loadState(sid); found {
		t.Fatal("writing the fresh value must delete the record")
	}
}

// Sign-out deletes the record, and the pre-sign-out cookie cannot recreate it.
func TestSessionState_SignOutDeletesAndOldCookieCannotRecreate(t *testing.T) {
	st := withSessionStateOn(t)
	tok := spaSign(t, "", spaSignedIn())
	sid, _ := tokenIdentity(spaTestSecret, tok)
	var r SkyResult[any, any]
	stRequest(t, false, tok, stHandler(stUpdate(stInc), &r))
	if res := spaEnd(t, tok); res.Tag != 0 {
		t.Fatalf("sign-out: %#v", res)
	}
	st.mu.RLock()
	_, held := st.states[sid]
	st.mu.RUnlock()
	if held {
		t.Fatal("sign-out must delete the session state")
	}
	var g SkyResult[any, any]
	resp := stRequest(t, false, tok, stHandler(stUpdate(stInc), &g))
	if _, found, _ := st.loadState(sid); found {
		t.Fatal("SECURITY: a cookie copied before sign-out must not recreate the record")
	}
	if g.Tag != 0 || AsInt(g.OkValue) != 1 || mintedCookie(resp) == "" {
		t.Fatalf("the old cookie starts a new anonymous session: %#v", g)
	}
}

// A change of signed identity starts a fresh record.
func TestSessionState_IdentityChangeDeletesTheOldRecord(t *testing.T) {
	st := withSessionStateOn(t)
	tok := spaSign(t, "", spaSignedIn())
	sid, _ := tokenIdentity(spaTestSecret, tok)
	var r SkyResult[any, any]
	stRequest(t, false, tok, stHandler(stUpdate(stInc), &r))
	other := spaSign(t, tok, map[string]any{"p0": `{"userId":"u2"}`})
	if sid2, _ := tokenIdentity(spaTestSecret, other); sid2 == sid {
		t.Fatal("a new identity must get a new id")
	}
	st.mu.RLock()
	_, held := st.states[sid]
	st.mu.RUnlock()
	if held {
		t.Fatal("a change of identity must delete the old record")
	}
	var g SkyResult[any, any]
	stRequest(t, false, other, stHandler(stGet(), &g))
	if AsInt(g.OkValue) != 0 {
		t.Fatal("the new identity starts from the fresh value")
	}
}

// Without the builder, sign-out and identity change make no state call.
func TestSessionState_NoBuilderNoStateCallOnSignOut(t *testing.T) {
	withMemoryRevocations(t)
	prev := sessionStateOn.Load()
	sessionStateOn.Store(false)
	t.Cleanup(func() { sessionStateOn.Store(prev) })
	_, w0 := stCounters()
	tok := spaSign(t, "", spaSignedIn())
	spaSign(t, tok, map[string]any{"p0": "other"})
	spaEnd(t, tok)
	if _, w := stCounters(); w != w0 {
		t.Fatal("PERF: an app without App.withSessionState must make no state call")
	}
}

func TestSessionState_SsrSettleSuppressesUpdate(t *testing.T) {
	withSessionStateOn(t)
	tok := spaSign(t, "", spaSignedIn())
	var g, u SkyResult[any, any]
	stRequest(t, false, tok, func() any {
		enterSsrSettle()
		defer exitSsrSettle()
		g = forceTask(stGet())
		u = forceTask(stUpdate(stInc))
		return Ok[any, any](SkyResponse{Status: 200})
	})
	if g.Tag != 0 || u.Tag == 0 {
		t.Fatalf("an SSR settle reads and never writes: get=%#v update=%#v", g, u)
	}
}

func TestSessionState_ProductionRefusesExplicitMemoryWithSharedSecret(t *testing.T) {
	// Resolve the process's signing secret first (a development key in a
	// temporary data dir, when no earlier test resolved it), then mark it as
	// the operator's shared secret.
	t.Setenv("SKY_DATA_DIR", t.TempDir())
	_ = Spa_sessionSecret(nil)
	prevShared := spaSessionSecretShared
	prevOn := sessionStateOn.Load()
	t.Cleanup(func() { spaSessionSecretShared = prevShared; sessionStateOn.Store(prevOn) })
	spaSessionSecretShared = true
	t.Setenv("ENV", "production")
	t.Setenv(skyEnvName("LIVE_STORE"), "memory")
	r := forceTask(Spa_sessionStateBoot(struct{}{}))
	if r.Tag == 0 {
		t.Fatal("production with a shared secret and a memory store must refuse to start")
	}
}

// ── Sky.Live slot ──────────────────────────────────────────────────

func TestSessionState_LiveSlot(t *testing.T) {
	prev := sessionStateOn.Load()
	sessionStateOn.Store(true)
	t.Cleanup(func() { sessionStateOn.Store(prev) })
	sess := &liveSession{model: map[string]any{"x": 1}}
	var g, u SkyResult[any, any]
	runWithLiveSession(sess, func() {
		u = forceTask(stUpdate(stInc))
		u = forceTask(stUpdate(stInc))
		g = forceTask(stGet())
	})
	if u.Tag != 0 || AsInt(g.OkValue) != 2 {
		t.Fatalf("Live slot: %#v %#v", u, g)
	}
	// The state is saved with the session blob and restored with it.
	blob, err := encodeSession(sess)
	if err != nil {
		t.Fatal(err)
	}
	back, err := decodeSession(blob)
	if err != nil {
		t.Fatal(err)
	}
	runWithLiveSession(back, func() { g = forceTask(stGet()) })
	if AsInt(g.OkValue) != 2 {
		t.Fatalf("the Live state must round-trip through the session store: %#v", g)
	}
	// Without the builder there is no session state on Live.
	sessionStateOn.Store(false)
	runWithLiveSession(back, func() { g = forceTask(stGet()) })
	if errCode(g) != sessionErrNoSession {
		t.Fatalf("a Live app without the builder has no session state: %#v", g)
	}
	sessionStateOn.Store(true)
	// TooLarge on Live too.
	runWithLiveSession(back, func() {
		u = forceTask(Session_update(stDecode, stEncode, stFresh, 2, func(any) any { return 12345 }))
	})
	if errCode(u) != sessionErrTooLarge {
		t.Fatalf("Live TooLarge: %#v", u)
	}
	// A rotation (change of user) or end clears it.
	back.stateSlot.clear()
	runWithLiveSession(back, func() { g = forceTask(stGet()) })
	if AsInt(g.OkValue) != 0 {
		t.Fatal("a cleared slot reads fresh")
	}
}

func TestSessionState_SecuritySettingParses(t *testing.T) {
	s, err := parseAppSecurity([]securityPair{{"sessionState", "on"}})
	if err != nil || !s.SessionState {
		t.Fatalf("sessionState: %v %+v", err, s)
	}
	if _, err := parseAppSecurity([]securityPair{{"sessionState", "yes"}}); err == nil {
		t.Fatal("a bad value must be refused")
	}
}

// A typed app's codec decoder answers a SkyResult of the state's own Go type,
// not SkyResult[any, any]. Found by the #374 P5 end-to-end run: every stored
// record read as undecodable, so each update started from the fresh value.
func TestSessionState_TypedDecoderResultIsRead(t *testing.T) {
	withSessionStateOn(t)
	type basket struct{ N int }
	dec := func(s any) any {
		n, err := strconv.Atoi(AsString(s))
		if err != nil {
			return Err[any, basket](ErrInvalidInput("bad"))
		}
		return Ok[any, basket](basket{N: n})
	}
	enc := func(v any) any { return strconv.Itoa(v.(basket).N) }
	inc := func(v any) any { return basket{N: v.(basket).N + 1} }
	tok := spaSign(t, "", spaSignedIn())
	var r SkyResult[any, any]
	for i := 0; i < 2; i++ {
		stRequest(t, false, tok, stHandler(
			Session_update(dec, enc, basket{}, sessionStateDefaultMaxBytes, inc), &r))
	}
	if r.Tag != 0 || r.OkValue.(basket).N != 2 {
		t.Fatalf("the second update must start from the stored value: %#v", r)
	}
	var g SkyResult[any, any]
	stRequest(t, false, tok, stHandler(Session_get(dec, basket{}), &g))
	if g.Tag != 0 || g.OkValue.(basket).N != 2 {
		t.Fatalf("get must read the stored value: %#v", g)
	}
}
