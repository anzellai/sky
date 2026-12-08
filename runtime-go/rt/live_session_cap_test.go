//go:build !js

package rt

// live_session_cap_test.go — the Sky.Live session cap (conn_caps.go,
// App.withMaxSessions). A flood of page loads with no cookie used to make one
// session each without bound. Now a new session takes a slot: at the cap the
// idlest session is evicted, and with none idle the visitor gets 503.

import (
	"net/http"
	"net/http/httptest"
	"sync"
	"testing"
	"time"
)

func sessionCapApp() *liveApp {
	return &liveApp{
		init: func(req any) any {
			return SkyTuple2{V0: "m", V1: cmdT{kind: "none"}}
		},
		update: func(msg, model any) any {
			return SkyTuple2{V0: model, V1: cmdT{kind: "none"}}
		},
		view: func(model any) any {
			return velement("div", nil, []any{vtext("hi")})
		},
		subscriptions: func(model any) any { return nil },
		store:         newMemoryStore(30 * time.Minute),
		locker:        newSessionLocker(),
		msgTags:       map[string]int{},
	}
}

func withMaxSessions(t *testing.T, n int) {
	t.Helper()
	prev := AppSecurityConfig()
	setAppSecurity(AppSecurity{MaxSessions: n, MaxSessionsSet: true})
	t.Cleanup(func() { setAppSecurity(prev) })
}

func memSessions(app *liveApp) int {
	m := app.store.(*memoryStore)
	m.mu.RLock()
	defer m.mu.RUnlock()
	return len(m.sessions)
}

func TestLiveSessionCapGetFlood(t *testing.T) {
	withMaxSessions(t, 3)
	app := sessionCapApp()
	var wg sync.WaitGroup
	codes := make([]int, 20)
	for i := range codes {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			rr := httptest.NewRecorder()
			app.handleInitial(rr, httptest.NewRequest(http.MethodGet, "/", nil))
			codes[i] = rr.Code
			if rr.Code == http.StatusServiceUnavailable && rr.Header().Get("Retry-After") == "" {
				t.Errorf("a refused session has no Retry-After")
			}
		}(i)
	}
	wg.Wait()
	ok, refused := 0, 0
	for _, c := range codes {
		switch c {
		case http.StatusOK:
			ok++
		case http.StatusServiceUnavailable:
			refused++
		default:
			t.Fatalf("unexpected status %d", c)
		}
	}
	if ok != 3 || refused != 17 {
		t.Fatalf("flood of 20 under a cap of 3: %d admitted, %d refused; want 3 and 17", ok, refused)
	}
	if n := memSessions(app); n != 3 {
		t.Fatalf("store holds %d sessions, cap is 3", n)
	}
}

func TestLiveSessionCapEvictsIdleFirst(t *testing.T) {
	withMaxSessions(t, 2)
	app := sessionCapApp()
	for i := 0; i < 2; i++ {
		rr := httptest.NewRecorder()
		app.handleInitial(rr, httptest.NewRequest(http.MethodGet, "/", nil))
		if rr.Code != http.StatusOK {
			t.Fatalf("session %d refused under the cap: %d", i, rr.Code)
		}
	}
	m := app.store.(*memoryStore)
	m.mu.RLock()
	var oldest, streaming *liveSession
	var oldestID string
	for id, s := range m.sessions {
		if oldest == nil {
			oldest, oldestID = s, id
		} else {
			streaming = s
		}
	}
	m.mu.RUnlock()
	// One session is idle; the other is idle longer but holds an SSE stream.
	oldest.setLastSeenTime(time.Now().Add(-2 * time.Minute))
	streaming.setLastSeenTime(time.Now().Add(-10 * time.Minute))
	streaming.sseConnMu.Lock()
	if streaming.sseConns == nil {
		streaming.sseConns = map[uint64]*sseConn{}
	}
	streaming.sseConns[1] = &sseConn{}
	streaming.sseConnMu.Unlock()

	rr := httptest.NewRecorder()
	app.handleInitial(rr, httptest.NewRequest(http.MethodGet, "/", nil))
	if rr.Code != http.StatusOK {
		t.Fatalf("a new session at the cap with an idle one to evict got %d", rr.Code)
	}
	if _, held := app.store.Get(oldestID); held {
		t.Fatalf("the idle session was not evicted")
	}
	if n := memSessions(app); n != 2 {
		t.Fatalf("store holds %d sessions, cap is 2", n)
	}
	// Now none is idle (the new one is fresh, the other streams): 503.
	rr = httptest.NewRecorder()
	app.handleInitial(rr, httptest.NewRequest(http.MethodGet, "/", nil))
	if rr.Code != http.StatusServiceUnavailable || rr.Header().Get("Retry-After") == "" {
		t.Fatalf("at the cap with nothing idle: status %d, Retry-After %q; want 503 with Retry-After",
			rr.Code, rr.Header().Get("Retry-After"))
	}
}

// A visitor with a session is never refused by the cap.
func TestLiveSessionCapKeepsExistingSessions(t *testing.T) {
	withMaxSessions(t, 1)
	app := sessionCapApp()
	rr := httptest.NewRecorder()
	app.handleInitial(rr, httptest.NewRequest(http.MethodGet, "/", nil))
	if rr.Code != http.StatusOK {
		t.Fatalf("first session refused: %d", rr.Code)
	}
	req := httptest.NewRequest(http.MethodGet, "/", nil)
	for _, c := range rr.Result().Cookies() {
		req.AddCookie(c)
	}
	rr2 := httptest.NewRecorder()
	app.handleInitial(rr2, req)
	if rr2.Code != http.StatusOK {
		t.Fatalf("a returning visitor at the cap got %d", rr2.Code)
	}
}

func TestLiveSessionCapDefault(t *testing.T) {
	prev := AppSecurityConfig()
	setAppSecurity(AppSecurity{})
	defer setAppSecurity(prev)
	if got := sessionCap(); got != sessionCapDefault || got < 1 {
		t.Fatalf("default session cap = %d, want %d", got, sessionCapDefault)
	}
}

// A new session's slot is given back in the same store write that holds the
// session. The handler released the slot only when it returned, so between
// the write and the return one visitor counted twice (a session and a
// reservation), and a flood saw the store full with a slot free: 2 admitted
// under a cap of 3 (integration-postgres, run 48155673773).
func TestLiveSessionCapStoredSessionFreesItsSlot(t *testing.T) {
	s := newMemoryStore(30 * time.Minute)
	defer s.Close()
	slot, ok := s.reserveSession(2, sessionIdleMin, time.Now())
	if !ok {
		t.Fatal("first slot refused under a cap of 2")
	}
	sess := &liveSession{done: make(chan struct{})}
	sess.capSlot.Store(slot)
	s.Set("first", sess)
	// The first handler has not returned yet. The store holds one session
	// and no reservation, so a second visitor fits under a cap of 2.
	slot2, ok := s.reserveSession(2, sessionIdleMin, time.Now())
	if !ok {
		t.Fatal("a stored session still held its reservation: second visitor refused under a cap of 2")
	}
	slot.release()
	slot2.release()
	s.mu.Lock()
	reserved := s.reserved
	s.mu.Unlock()
	if reserved != 0 {
		t.Fatalf("reserved = %d after both releases, want 0 (a consumed slot was given back twice)", reserved)
	}
}
