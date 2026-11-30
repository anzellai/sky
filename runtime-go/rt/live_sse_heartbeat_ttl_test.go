package rt

// An open SSE stream keeps its session alive whatever the session TTL. The
// heartbeat (every sseHeartbeatInterval, 15 s) is what slides the session's
// lastSeen while a tab is open and idle. Under a TTL shorter than the
// heartbeat, the reap expired an open, connected tab between two heartbeats.
// Before v0.32.4 a Sub.every tick also slid the TTL and hid this; a tick is a
// quiet write now (persistSessionQuiet), so the heartbeat must beat within the
// TTL on its own (sseHeartbeatFor).

import (
	"context"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"
)

func TestSSEHeartbeatBeatsWithinTheSessionTTL(t *testing.T) {
	cases := []struct {
		ttl, want time.Duration
	}{
		{0, sseHeartbeatInterval},
		{time.Hour, sseHeartbeatInterval},
		{45 * time.Second, sseHeartbeatInterval},
		{30 * time.Second, 10 * time.Second},
		{10 * time.Second, 10 * time.Second / 3},
		{150 * time.Millisecond, minSSEHeartbeat},
	}
	for _, c := range cases {
		if got := sseHeartbeatFor(c.ttl); got != c.want {
			t.Errorf("sseHeartbeatFor(%v) = %v, want %v", c.ttl, got, c.want)
		}
	}
}

// The default heartbeat (not lowered by the test) under a TTL far shorter than
// it: the connected session survives the real reap loop for several TTLs, and
// an unconnected session in the same store is reaped.
func TestAnOpenSSEStreamOutlivesAShortTTL(t *testing.T) {
	const ttl = 1500 * time.Millisecond // the reap runs every second
	if sseHeartbeatInterval <= 2*ttl {
		t.Fatalf("this test needs the default heartbeat (%v) to be longer than the TTL", sseHeartbeatInterval)
	}
	app := &liveApp{
		store:      newMemoryStore(ttl),
		locker:     newSessionLocker(),
		sessionTTL: ttl,
	}
	defer app.store.Close()
	connected := &liveSession{
		sseCh:     make(chan sseFrame, 4),
		cancelSub: make(chan struct{}),
		done:      make(chan struct{}),
	}
	idle := &liveSession{
		sseCh:     make(chan sseFrame, 4),
		cancelSub: make(chan struct{}),
		done:      make(chan struct{}),
	}
	app.store.Set("sid-open-tab", connected)
	app.store.Set("sid-closed-tab", idle)

	srv := httptest.NewServer(http.HandlerFunc(app.handleSSE))
	defer srv.Close()
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	opened := make(chan struct{})
	go func() {
		req, _ := http.NewRequestWithContext(ctx, http.MethodGet, srv.URL, nil)
		req.AddCookie(&http.Cookie{Name: "sky_sid", Value: "sid-open-tab"})
		r, err := http.DefaultClient.Do(req)
		if err != nil {
			return
		}
		defer r.Body.Close()
		close(opened)
		<-ctx.Done()
	}()
	select {
	case <-opened:
	case <-time.After(3 * time.Second):
		t.Fatal("SSE never connected")
	}

	time.Sleep(3 * ttl)

	mem := app.store.(*memoryStore)
	mem.mu.Lock()
	_, idleAlive := mem.sessions["sid-closed-tab"]
	_, openAlive := mem.sessions["sid-open-tab"]
	mem.mu.Unlock()
	if idleAlive {
		t.Fatal("control: a session with no stream outlived its TTL, so the reap did not run")
	}
	if !openAlive {
		t.Fatalf("the reap expired a session with an open SSE stream under a %v TTL: "+
			"the heartbeat (%v) did not beat within the TTL", ttl, sseHeartbeatInterval)
	}
	select {
	case <-connected.done:
		t.Fatal("the open tab's session was marked done")
	default:
	}
}
