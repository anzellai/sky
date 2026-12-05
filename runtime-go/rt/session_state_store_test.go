//go:build !js

package rt

// Gates for the per-session state store (session_state_store.go, #374 P1).
//
// One conformance body runs against every backend: memory, sqlite, redis
// (miniredis, in process) and postgres (a real cluster through the
// pg_embed_live_test.go harness; it fails without PostgreSQL unless
// SKY_LIVE_TESTS=skip). The body proves the store contract the Session
// kernels rely on: no record until a write, an atomic versioned compare and
// swap, a delete that checks the version, a signed-out (ended) session id
// that cannot read or write a record, and a record that ends at its expiry.

import (
	"bytes"
	"errors"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/alicebob/miniredis/v2"
)

func asStateStore(t *testing.T, st SessionStore) sessionStateStore {
	t.Helper()
	ss, ok := st.(sessionStateStore)
	if !ok {
		t.Fatalf("%T does not implement sessionStateStore", st)
	}
	return ss
}

// exerciseSessionStateStore is the backend-independent contract.
func exerciseSessionStateStore(t *testing.T, st SessionStore, expire func(sid string)) {
	t.Helper()
	ss := asStateStore(t, st)
	exp := time.Now().Add(time.Hour)
	sid := "state-" + generateSkySessionID()

	if _, found, err := ss.loadState(sid); err != nil || found {
		t.Fatalf("a session with no write must have no record: found=%v err=%v", found, err)
	}
	// Delete of an absent record at version 0 is a no-op that succeeds.
	if ok, err := ss.casState(sid, 0, nil, exp); err != nil || !ok {
		t.Fatalf("delete of an absent record: ok=%v err=%v", ok, err)
	}
	if _, found, _ := ss.loadState(sid); found {
		t.Fatal("a no-op delete must not create a record")
	}
	if ok, err := ss.casState(sid, 0, []byte("one"), exp); err != nil || !ok {
		t.Fatalf("first write: ok=%v err=%v", ok, err)
	}
	row, found, err := ss.loadState(sid)
	if err != nil || !found || row.version != 1 || !bytes.Equal(row.body, []byte("one")) {
		t.Fatalf("after the first write: row=%+v found=%v err=%v", row, found, err)
	}
	// A second first-write loses: the record exists.
	if ok, err := ss.casState(sid, 0, []byte("lost"), exp); err != nil || ok {
		t.Fatalf("a second insert must lose the race: ok=%v err=%v", ok, err)
	}
	if ok, err := ss.casState(sid, 1, []byte("two"), exp); err != nil || !ok {
		t.Fatalf("versioned update: ok=%v err=%v", ok, err)
	}
	// A stale version loses.
	if ok, err := ss.casState(sid, 1, []byte("stale"), exp); err != nil || ok {
		t.Fatalf("a stale version must lose: ok=%v err=%v", ok, err)
	}
	row, _, _ = ss.loadState(sid)
	if row.version != 2 || string(row.body) != "two" {
		t.Fatalf("after the update: %+v", row)
	}
	// A delete at a stale version loses, at the current version it removes.
	if ok, _ := ss.casState(sid, 1, nil, exp); ok {
		t.Fatal("a delete at a stale version must lose")
	}
	if ok, err := ss.casState(sid, 2, nil, exp); err != nil || !ok {
		t.Fatalf("versioned delete: ok=%v err=%v", ok, err)
	}
	if _, found, _ := ss.loadState(sid); found {
		t.Fatal("the record must be gone after the delete")
	}

	// deleteState removes unconditionally.
	if ok, _ := ss.casState(sid, 0, []byte("again"), exp); !ok {
		t.Fatal("write after delete")
	}
	if err := ss.deleteState(sid); err != nil {
		t.Fatalf("deleteState: %v", err)
	}
	if _, found, _ := ss.loadState(sid); found {
		t.Fatal("deleteState must remove the record")
	}

	// A signed-out session id: the ended alias hides an existing record and
	// refuses a new one and an update.
	ended := "ended-" + generateSkySessionID()
	if ok, _ := ss.casState(ended, 0, []byte("before sign-out"), exp); !ok {
		t.Fatal("write before sign-out")
	}
	if err := st.putAliasUntil(spaRevocationKeyPrefix+ended, sessionAlias{}, exp); err != nil {
		t.Fatalf("putAliasUntil: %v", err)
	}
	if _, found, err := ss.loadState(ended); err != nil || found {
		t.Fatalf("an ended session must read no record: found=%v err=%v", found, err)
	}
	if ok, err := ss.casState(ended, 1, []byte("after"), exp); ok || !errors.Is(err, errSessionStateEnded) {
		t.Fatalf("an update of an ended session must be refused as ended: ok=%v err=%v", ok, err)
	}
	ended2 := "ended2-" + generateSkySessionID()
	if err := st.putAliasUntil(spaRevocationKeyPrefix+ended2, sessionAlias{}, exp); err != nil {
		t.Fatalf("putAliasUntil: %v", err)
	}
	if ok, err := ss.casState(ended2, 0, []byte("recreate"), exp); ok || !errors.Is(err, errSessionStateEnded) {
		t.Fatalf("an old cookie must not recreate a record after sign-out: ok=%v err=%v", ok, err)
	}

	// Expiry: a record past its expiry reads as absent, and a new first
	// write replaces it.
	short := "short-" + generateSkySessionID()
	if ok, _ := ss.casState(short, 0, []byte("old"), exp); !ok {
		t.Fatal("write of the short record")
	}
	expire(short)
	if _, found, _ := ss.loadState(short); found {
		t.Fatal("an expired record must read as absent")
	}
	if ok, err := ss.casState(short, 0, []byte("new"), exp); err != nil || !ok {
		t.Fatalf("a first write over an expired record: ok=%v err=%v", ok, err)
	}
	row, found, _ = ss.loadState(short)
	if !found || string(row.body) != "new" {
		t.Fatalf("after a write over an expired record: %+v found=%v", row, found)
	}
}

// exerciseSessionStateConcurrency proves the compare and swap loses no write:
// n concurrent increments of one record end at n.
func exerciseSessionStateConcurrency(t *testing.T, st SessionStore, n int) {
	t.Helper()
	ss := asStateStore(t, st)
	sid := "conc-" + generateSkySessionID()
	exp := time.Now().Add(time.Hour)
	var wg sync.WaitGroup
	errs := make(chan error, n)
	for i := 0; i < n; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for attempt := 0; attempt < 10000; attempt++ {
				row, found, err := ss.loadState(sid)
				if err != nil {
					errs <- err
					return
				}
				count := 0
				var prev int64
				if found {
					count = int(row.body[0])
					prev = row.version
				}
				ok, err := ss.casState(sid, prev, []byte{byte(count + 1)}, exp)
				if err != nil {
					errs <- err
					return
				}
				if ok {
					return
				}
			}
			errs <- errors.New("no progress")
		}()
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		t.Fatal(err)
	}
	row, found, err := ss.loadState(sid)
	if err != nil || !found || int(row.body[0]) != n || row.version != int64(n) {
		t.Fatalf("%d concurrent increments: row=%+v found=%v err=%v", n, row, found, err)
	}
}

func TestSessionStateStore_Memory(t *testing.T) {
	st := newMemoryStore(time.Hour)
	t.Cleanup(func() { _ = st.Close() })
	exerciseSessionStateStore(t, st, func(sid string) {
		st.mu.Lock()
		e := st.states[sid]
		e.exp = time.Now().Add(-time.Second)
		st.states[sid] = e
		st.mu.Unlock()
	})
	exerciseSessionStateConcurrency(t, st, 100)
}

func TestSessionStateStore_SQLite(t *testing.T) {
	st, err := newSQLiteStore(filepath.Join(t.TempDir(), "s.db"), time.Hour, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	exerciseSessionStateStore(t, st, func(sid string) {
		if _, err := st.db.Exec(`UPDATE sky_session_state SET expires_at = ? WHERE sid = ?`,
			time.Now().Add(-2*time.Second).Unix(), sid); err != nil {
			t.Fatal(err)
		}
	})
	exerciseSessionStateConcurrency(t, st, 50)
}

func TestSessionStateStore_Redis(t *testing.T) {
	mr, err := miniredis.Run()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(mr.Close)
	st, err := newRedisStore(mr.Addr(), time.Hour, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	exerciseSessionStateStore(t, st, func(sid string) {
		mr.Del(redisStateKey(sid))
	})
	exerciseSessionStateConcurrency(t, st, 50)
	// The record carries the token's expiry as a native key expiry.
	sid := "ttl-" + generateSkySessionID()
	if ok, _ := st.casState(sid, 0, []byte("x"), time.Now().Add(10*time.Minute)); !ok {
		t.Fatal("write")
	}
	if ttl := mr.TTL(redisStateKey(sid)); ttl <= 0 || ttl > 10*time.Minute {
		t.Fatalf("the record must expire with the token: ttl=%v", ttl)
	}
}

func TestSessionStateStore_Postgres(t *testing.T) {
	dsn := liveAnalyticsCluster(t, "session-state")
	st, err := newPostgresStore(dsn, time.Hour, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	exerciseSessionStateStore(t, st, func(sid string) {
		if _, err := st.db.Exec(`UPDATE sky_session_state SET expires_at = $1 WHERE sid = $2`,
			time.Now().Add(-2*time.Second).Unix(), sid); err != nil {
			t.Fatal(err)
		}
	})
	exerciseSessionStateConcurrency(t, st, 50)
	// A second store on the same database (a second replica) reads the record.
	other, err := newPostgresStore(dsn, time.Hour, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = other.Close() })
	sid := "replica-" + generateSkySessionID()
	if ok, _ := st.casState(sid, 0, []byte("shared"), time.Now().Add(time.Hour)); !ok {
		t.Fatal("write")
	}
	row, found, err := other.loadState(sid)
	if err != nil || !found || string(row.body) != "shared" {
		t.Fatalf("a second replica must read the record: %+v %v %v", row, found, err)
	}
	// The reap removes expired records.
	if _, err := st.db.Exec(`UPDATE sky_session_state SET expires_at = $1 WHERE sid = $2`,
		time.Now().Add(-time.Hour).Unix(), sid); err != nil {
		t.Fatal(err)
	}
	if err := st.cleanupOnce(st.db, time.Now()); err != nil {
		t.Fatal(err)
	}
	var n int
	if err := st.db.QueryRow(`SELECT count(*) FROM sky_session_state WHERE sid = $1`, sid).Scan(&n); err != nil || n != 0 {
		t.Fatalf("the reap must remove an expired record: n=%d err=%v", n, err)
	}
}

// The sqlite reap removes expired records, and a store that never used
// session state creates no table and runs no state statement.
func TestSessionStateStore_SQLiteReapAndNoTableUntilUsed(t *testing.T) {
	st, err := newSQLiteStore(filepath.Join(t.TempDir(), "s.db"), time.Hour, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	var name string
	if err := st.db.QueryRow(`SELECT name FROM sqlite_master WHERE name = 'sky_session_state'`).Scan(&name); err == nil {
		t.Fatal("a store that never used session state must not create its table")
	}
	if err := st.cleanupOnce(st.db, time.Now()); err != nil {
		t.Fatalf("the reap of a store with no state table: %v", err)
	}
	sid := "reap-" + generateSkySessionID()
	if ok, _ := st.casState(sid, 0, []byte("x"), time.Now().Add(time.Hour)); !ok {
		t.Fatal("write")
	}
	if _, err := st.db.Exec(`UPDATE sky_session_state SET expires_at = ? WHERE sid = ?`,
		time.Now().Add(-time.Hour).Unix(), sid); err != nil {
		t.Fatal(err)
	}
	if err := st.cleanupOnce(st.db, time.Now()); err != nil {
		t.Fatal(err)
	}
	var n int
	if err := st.db.QueryRow(`SELECT count(*) FROM sky_session_state`).Scan(&n); err != nil || n != 0 {
		t.Fatalf("the reap must remove an expired record: n=%d err=%v", n, err)
	}
}

func TestSessionStateStore_MemoryReap(t *testing.T) {
	st := newMemoryStore(time.Hour)
	t.Cleanup(func() { _ = st.Close() })
	sid := "reap-" + generateSkySessionID()
	if ok, _ := st.casState(sid, 0, []byte("x"), time.Now().Add(time.Hour)); !ok {
		t.Fatal("write")
	}
	st.mu.Lock()
	e := st.states[sid]
	e.exp = time.Now().Add(-time.Second)
	st.states[sid] = e
	st.reapStatesLocked(time.Now())
	_, held := st.states[sid]
	st.mu.Unlock()
	if held {
		t.Fatal("the memory reap must remove an expired record")
	}
}
