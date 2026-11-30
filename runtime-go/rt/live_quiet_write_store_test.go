package rt

// The quiet session write (persistSessionQuiet) on every durable session
// store. live_quiet_write_test.go covers the memory store. These tests cover
// the stores that keep the session on disk or in Redis, where the TTL lives in
// a column (sky_sessions.last_seen, SQLite and PostgreSQL) or in the key's own
// expiry (Redis). A session whose only activity is server ticks must expire:
// a quiet write keeps the last_seen of the last client request, and on Redis
// keeps what is left of the key's TTL.
//
// Each test fails if Set stamps time.Now() into last_seen on a quiet write
// (the reap then never sees the row as expired), or if a Redis quiet write
// sets the key's full TTL again.

import (
	"database/sql"
	"path/filepath"
	"testing"
	"time"
)

// quietTicked puts a session in store through a client write, moves its last
// client activity back by age, then writes it quietly n times, as a Sub.every
// ticker does.
func quietTicked(t *testing.T, store SessionStore, sid string, age time.Duration, n int) *liveSession {
	t.Helper()
	app := &liveApp{store: store}
	sess := &liveSession{sid: sid, done: make(chan struct{}), model: map[string]any{"ticks": 0}}
	store.Set(sid, sess)
	sess.setLastSeenTime(time.Now().Add(-age))
	for i := 1; i <= n; i++ {
		sess.model = map[string]any{"ticks": i}
		app.persistSessionQuiet(sess)
	}
	return sess
}

// lastSeenOnDisk is the session row's last_seen, and whether the row exists.
func lastSeenOnDisk(t *testing.T, db *sql.DB, query, sid string) (int64, bool) {
	t.Helper()
	var v int64
	switch err := db.QueryRow(query, sid).Scan(&v); err {
	case nil:
		return v, true
	case sql.ErrNoRows:
		return 0, false
	default:
		t.Fatalf("read last_seen: %v", err)
		return 0, false
	}
}

// assertReapedByLastSeen checks a quietly ticked session after one cleanup
// cycle of its store: the row kept the old last_seen, the reap deleted it,
// and the live pointer was evicted and marked done.
func assertReapedByLastSeen(t *testing.T, db *sql.DB, query string, sess *liveSession,
	age time.Duration, cleanup func(time.Time) error, inCache func() bool) {
	t.Helper()
	seen, ok := lastSeenOnDisk(t, db, query, sess.sid)
	if !ok {
		t.Fatalf("the quiet writes did not save the session row")
	}
	if want := time.Now().Add(-age).Unix(); seen > want+1 {
		t.Fatalf("a quiet write moved last_seen on disk to %d (the last client request was at %d): "+
			"server ticks keep the session alive", seen, want)
	}
	if err := cleanup(time.Now()); err != nil {
		t.Fatalf("cleanup cycle: %v", err)
	}
	if _, ok := lastSeenOnDisk(t, db, query, sess.sid); ok {
		t.Fatalf("the reap kept a session whose only activity is server ticks")
	}
	if inCache() {
		t.Fatalf("the reap left the live pointer of an expired session in memory")
	}
	select {
	case <-sess.done:
	default:
		t.Fatalf("the reaped session was not marked done, so its ticker and relay stay")
	}
}

func TestQuietWritesDoNotKeepASQLiteSessionAlive(t *testing.T) {
	store, err := newSQLiteStore(filepath.Join(t.TempDir(), "sessions.db"), time.Hour, 0)
	if err != nil {
		t.Fatalf("newSQLiteStore: %v", err)
	}
	defer store.Close()
	const age = 2 * time.Hour
	sess := quietTicked(t, store, "sqlite-ticking", age, 5)
	assertReapedByLastSeen(t, store.db, `SELECT last_seen FROM sky_sessions WHERE sid = ?`,
		sess, age,
		func(now time.Time) error { return store.cleanupOnce(store.db, now) },
		func() bool {
			store.memMu.RLock()
			defer store.memMu.RUnlock()
			_, ok := store.memCache[sess.sid]
			return ok
		})
}

func TestQuietWritesDoNotKeepAPostgresSessionAlive(t *testing.T) {
	// The same database as the other PostgreSQL store tests
	// (SKY_TEST_POSTGRES_DSN), so this test runs wherever they run.
	dsn := requirePostgresDSN(t)
	store, err := newPostgresStore(dsn, time.Hour, 0)
	if err != nil {
		t.Fatalf("newPostgresStore: %v", err)
	}
	defer store.Close()
	const sid = "sky-test-pg-quiet-ticking"
	store.Delete(sid)
	defer store.Delete(sid)
	const age = 2 * time.Hour
	sess := quietTicked(t, store, sid, age, 5)
	assertReapedByLastSeen(t, store.db, `SELECT last_seen FROM sky_sessions WHERE sid = $1`,
		sess, age,
		func(now time.Time) error { return store.cleanupOnce(store.db, now) },
		func() bool {
			store.memMu.RLock()
			defer store.memMu.RUnlock()
			_, ok := store.memCache[sess.sid]
			return ok
		})
}

// A client write still slides the TTL on disk: the control for the two tests
// above, so they cannot pass because no write reaches the row at all.
func TestAClientWriteStillSlidesTheSQLiteLastSeen(t *testing.T) {
	store, err := newSQLiteStore(filepath.Join(t.TempDir(), "sessions.db"), time.Hour, 0)
	if err != nil {
		t.Fatalf("newSQLiteStore: %v", err)
	}
	defer store.Close()
	sess := quietTicked(t, store, "sqlite-client", 2*time.Hour, 1)
	(&liveApp{store: store}).persistSession(sess)
	seen, ok := lastSeenOnDisk(t, store.db, `SELECT last_seen FROM sky_sessions WHERE sid = ?`, sess.sid)
	if !ok || seen < time.Now().Add(-time.Minute).Unix() {
		t.Fatalf("a client write must move last_seen on disk to now, got %d (row %v)", seen, ok)
	}
	if err := store.cleanupOnce(store.db, time.Now()); err != nil {
		t.Fatalf("cleanup cycle: %v", err)
	}
	if _, ok := lastSeenOnDisk(t, store.db, `SELECT last_seen FROM sky_sessions WHERE sid = ?`, sess.sid); !ok {
		t.Fatalf("the reap deleted a session the client used a moment ago")
	}
}

// On Redis the TTL is the key's own expiry. A quiet write keeps what is left
// of it, so the key expires when the last client request's TTL ends, however
// many ticks the server writes.
func TestARedisQuietWriteDoesNotExtendTheKeyTTL(t *testing.T) {
	store, mr := withRedis(t) // a 30 minute TTL
	sess := quietTicked(t, store, "redis-ticking", 0, 0)
	key := redisKey(sess.sid)
	if got := mr.TTL(key); got < 29*time.Minute {
		t.Fatalf("a client write sets the full TTL, got %v", got)
	}

	// The last client request was 20 minutes ago: 10 minutes are left.
	sess.setLastSeenTime(time.Now().Add(-20 * time.Minute))
	mr.SetTTL(key, 10*time.Minute)
	app := &liveApp{store: store}
	for i := 1; i <= 5; i++ {
		sess.model = map[string]any{"ticks": i}
		app.persistSessionQuiet(sess)
		if got := mr.TTL(key); got > 10*time.Minute+time.Second {
			t.Fatalf("quiet write %d extended the key's TTL to %v (10 min were left)", i, got)
		}
	}
	if !mr.Exists(key) {
		t.Fatalf("the quiet writes removed the key")
	}

	// When what is left of the TTL ends, the key is gone, ticks or not.
	mr.FastForward(10*time.Minute + 2*time.Second)
	if mr.Exists(key) {
		t.Fatalf("the key of a session whose only activity is server ticks outlived its TTL")
	}

	// The control: a client write sets the full TTL again.
	sess.setLastSeenTime(time.Now())
	app.persistSession(sess)
	if got := mr.TTL(key); got < 29*time.Minute {
		t.Fatalf("a client write must set the full TTL, got %v", got)
	}
}
