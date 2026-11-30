package rt

import (
	"testing"
	"time"
)

// A model change the server makes on its own (a Sub.every tick, a topic
// message, a Cmd.perform result) must not slide the session's TTL. Before
// persistSessionQuiet, every tick wrote the session through store.Set, which
// touched lastSeen, so a session with a `Sub.every` never expired: the leak
// gate (docs/tooling/leak-gate.md) measured two goroutines (the ticker and the
// SSE relay) and the Model left behind by every closed tab, for the life of
// the process, and 10% of a core spent ticking for tabs nobody had open.

func TestServerTicksDoNotKeepASessionAlive(t *testing.T) {
	store := newMemoryStore(1500 * time.Millisecond)
	defer store.Close()
	app := &liveApp{store: store}
	sess := &liveSession{sid: "ticking", done: make(chan struct{})}
	store.Set("ticking", sess)

	stop := make(chan struct{})
	defer close(stop)
	go func() {
		// A Sub.every 100 ticker's persist, for ever.
		for {
			select {
			case <-stop:
				return
			case <-time.After(100 * time.Millisecond):
				app.persistSessionQuiet(sess)
			}
		}
	}()

	deadline := time.Now().Add(6 * time.Second)
	for time.Now().Before(deadline) {
		store.mu.Lock()
		_, alive := store.sessions["ticking"]
		store.mu.Unlock()
		if !alive {
			select {
			case <-sess.done:
			default:
				t.Fatalf("the reaped session was not marked done, so its goroutines stay")
			}
			return
		}
		time.Sleep(100 * time.Millisecond)
	}
	t.Fatalf("a session whose only activity is server ticks was still alive 6 s after a 1.5 s TTL")
}

// The reaper deletes an expired session and then marks it done. A tick that
// runs between the two must not write it back: before the fix the session
// was in the map again at once, so a ticking session stayed alive.
func TestAQuietWriteDoesNotBringBackAReapedSession(t *testing.T) {
	store := newMemoryStore(time.Hour)
	defer store.Close()
	app := &liveApp{store: store}
	sess := &liveSession{sid: "reaped", done: make(chan struct{})}
	store.Set("reaped", sess)

	// The reap's delete, before its markDone.
	store.mu.Lock()
	delete(store.sessions, "reaped")
	store.mu.Unlock()
	app.persistSessionQuiet(sess)
	if _, ok := store.Get("reaped"); ok {
		t.Fatalf("a quiet write put a reaped session back into the store")
	}

	// After markDone, too.
	sess.markDone()
	app.persistSessionQuiet(sess)
	if _, ok := store.Get("reaped"); ok {
		t.Fatalf("a quiet write put a done session back into the store")
	}

	// A client write still creates the session (a new sign-in, a reload).
	fresh := &liveSession{sid: "fresh"}
	app.persistSession(fresh)
	if _, ok := store.Get("fresh"); !ok {
		t.Fatalf("a client write must still store a new session")
	}
}

func TestAClientWriteStillSlidesTheTTL(t *testing.T) {
	store := newMemoryStore(time.Hour)
	defer store.Close()
	app := &liveApp{store: store}
	sess := &liveSession{sid: "client"}
	old := time.Now().Add(-10 * time.Minute)
	sess.setLastSeenTime(old)
	store.mu.Lock()
	store.sessions["client"] = sess
	store.mu.Unlock()

	app.persistSessionQuiet(sess)
	if got := sess.lastSeenTime(); !got.Equal(old) {
		t.Fatalf("a quiet write moved lastSeen from %v to %v", old, got)
	}
	if sess.quietWrite.Load() {
		t.Fatalf("persistSessionQuiet must clear the flag after its write")
	}
	app.persistSession(sess)
	if got := sess.lastSeenTime(); !got.After(old.Add(9 * time.Minute)) {
		t.Fatalf("a client write must slide the TTL: lastSeen still %v", got)
	}
}

func TestQuietExpiryNeverExtendsARedisKey(t *testing.T) {
	sess := &liveSession{}
	sess.setLastSeenTime(time.Now().Add(-40 * time.Second))
	if got := quietExpiry(sess, time.Minute); got != time.Minute {
		t.Fatalf("a client write keeps the full TTL, got %v", got)
	}
	sess.quietWrite.Store(true)
	if got := quietExpiry(sess, time.Minute); got > 21*time.Second || got < 19*time.Second {
		t.Fatalf("a quiet write keeps what is left of the TTL (about 20 s), got %v", got)
	}
	sess.setLastSeenTime(time.Now().Add(-2 * time.Minute))
	if got := quietExpiry(sess, time.Minute); got != time.Second {
		t.Fatalf("an expired session gets the floor of 1 s, got %v", got)
	}
}
