package rt

import (
	"testing"
	"time"
)

// A store with a short TTL reaps an expired session within about one TTL,
// not one fixed minute later. Before cleanupIntervalFor, the reap period was a
// fixed 60 s, so a session with a 2 s TTL (and its Model, its Sub tickers and
// its topic subscriptions) stayed in memory for up to a minute after it
// expired. The leak gate saw it as heap and goroutines that did not return to
// baseline after load stopped (docs/tooling/leak-gate.md).

func TestCleanupIntervalFollowsAShortTTL(t *testing.T) {
	cases := []struct {
		ttl  time.Duration
		want time.Duration
	}{
		{0, liveStoreCleanupInterval},
		{30 * time.Minute, liveStoreCleanupInterval},
		{2 * time.Minute, liveStoreCleanupInterval},
		{90 * time.Second, 45 * time.Second},
		{4 * time.Second, 2 * time.Second},
		{1 * time.Second, time.Second},
		{10 * time.Millisecond, time.Second},
	}
	for _, c := range cases {
		if got := cleanupIntervalFor(c.ttl); got != c.want {
			t.Errorf("cleanupIntervalFor(%v) = %v, want %v", c.ttl, got, c.want)
		}
	}
}

func TestMemoryStoreReapsAShortTTLSessionPromptly(t *testing.T) {
	s := newMemoryStore(1500 * time.Millisecond)
	defer s.Close()
	sess := &liveSession{}
	sess.touchLastSeen()
	s.Set("reap-me", sess)
	deadline := time.Now().Add(6 * time.Second)
	for time.Now().Before(deadline) {
		s.mu.Lock()
		_, alive := s.sessions["reap-me"]
		s.mu.Unlock()
		if !alive {
			return
		}
		time.Sleep(100 * time.Millisecond)
	}
	t.Fatalf("a session with a 1.5 s TTL was still in the memory store 6 s later")
}
