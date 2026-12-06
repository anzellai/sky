//go:build !js

package rt

// Gates for the Sky.Spa signed-value version record (spa_version_record.go).
// One contract body runs on every backend: memory, sqlite, redis (miniredis,
// in process) and postgres (a real cluster; it fails without PostgreSQL
// unless SKY_LIVE_TESTS=skip). The contract: no record until a write; the
// load answers the record AND the sign-out check in one call; an atomic
// compare and swap; a record past its expiry reads as absent and a first
// write replaces it; n concurrent bumps lose none.

import (
	"errors"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/alicebob/miniredis/v2"
)

func asPageStore(t *testing.T, st SessionStore) spaPageVersionStore {
	t.Helper()
	pv, ok := st.(spaPageVersionStore)
	if !ok {
		t.Fatalf("%T does not implement spaPageVersionStore", st)
	}
	return pv
}

func exercisePageVersionStore(t *testing.T, st SessionStore, expire func(key string)) {
	t.Helper()
	pv := asPageStore(t, st)
	exp := time.Now().Add(time.Hour)
	sid := "pv-" + generateSkySessionID()
	page := newSpaPageID()
	key := spaPageRecordKey(sid, page)
	ended := spaRevocationKeyPrefix + sid

	if _, found, isEnded, err := pv.loadPageVersion(key, ended); err != nil || found || isEnded {
		t.Fatalf("no record before a write: found=%v ended=%v err=%v", found, isEnded, err)
	}
	rec := spaPageRecord{v: 1, sources: map[uint16]spaSourceVersion{3: {version: 1, root: [16]byte{9}}}}
	if ok, err := pv.casPageVersion(key, 0, rec.encode(), exp); err != nil || !ok {
		t.Fatalf("first write: ok=%v err=%v", ok, err)
	}
	row, found, _, err := pv.loadPageVersion(key, ended)
	if err != nil || !found || row.version != 1 {
		t.Fatalf("after the first write: %+v %v %v", row, found, err)
	}
	got, err := decodeSpaPageRecord(row.version, row.body)
	if err != nil || got.v != 1 || got.sources[3].version != 1 || got.sources[3].root[0] != 9 {
		t.Fatalf("the record must round-trip: %+v %v", got, err)
	}
	if ok, _ := pv.casPageVersion(key, 0, rec.encode(), exp); ok {
		t.Fatal("a second first write must lose")
	}
	rec.v = 2
	if ok, err := pv.casPageVersion(key, 1, rec.encode(), exp); err != nil || !ok {
		t.Fatalf("an update at the current counter: ok=%v err=%v", ok, err)
	}
	if ok, _ := pv.casPageVersion(key, 1, rec.encode(), exp); ok {
		t.Fatal("an update at a stale counter must lose")
	}
	// Another page of the same session is another record.
	other := spaPageRecordKey(sid, newSpaPageID())
	if _, found, _, _ := pv.loadPageVersion(other, ended); found {
		t.Fatal("two pages must not share a record")
	}
	// The sign-out check is in the same load.
	if err := st.putAliasUntil(ended, sessionAlias{}, exp); err != nil {
		t.Fatal(err)
	}
	if _, _, isEnded, err := pv.loadPageVersion(key, ended); err != nil || !isEnded {
		t.Fatalf("the load must report the signed-out session: ended=%v err=%v", isEnded, err)
	}
	if _, _, isEnded, _ := pv.loadPageVersion(key, ""); isEnded {
		t.Fatal("no ended key: never ended")
	}
	// An anonymous record.
	anon := spaPageRecordKey("", page)
	if ok, err := pv.casPageVersion(anon, 0, rec.encode(), exp); err != nil || !ok {
		t.Fatalf("anon write: %v %v", ok, err)
	}
	if _, found, _, _ := pv.loadPageVersion(anon, ""); !found {
		t.Fatal("anon record must read back")
	}
	// Expiry.
	expire(anon)
	if _, found, _, _ := pv.loadPageVersion(anon, ""); found {
		t.Fatal("an expired record must read as absent")
	}
	if ok, err := pv.casPageVersion(anon, 0, rec.encode(), exp); err != nil || !ok {
		t.Fatalf("a first write over an expired record: %v %v", ok, err)
	}
}

func exercisePageVersionConcurrency(t *testing.T, st SessionStore, n int) {
	t.Helper()
	pv := asPageStore(t, st)
	key := spaPageRecordKey("", newSpaPageID())
	exp := time.Now().Add(time.Hour)
	var wg sync.WaitGroup
	errs := make(chan error, n)
	for i := 0; i < n; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			for attempt := 0; attempt < 10000; attempt++ {
				row, found, _, err := pv.loadPageVersion(key, "")
				if err != nil {
					errs <- err
					return
				}
				rec := spaPageRecord{sources: map[uint16]spaSourceVersion{}}
				if found {
					if rec, err = decodeSpaPageRecord(row.version, row.body); err != nil {
						errs <- err
						return
					}
				}
				next, _ := spaBump(rec, []spaIssueEntry{{id: uint16(i % 5), root: [32]byte{byte(i), byte(attempt)}}})
				ok, err := pv.casPageVersion(key, rec.cas, next.encode(), exp)
				if err != nil {
					errs <- err
					return
				}
				if ok {
					return
				}
			}
			errs <- errors.New("no progress")
		}(i)
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		t.Fatal(err)
	}
	row, _, _, _ := pv.loadPageVersion(key, "")
	rec, err := decodeSpaPageRecord(row.version, row.body)
	if err != nil || rec.v != uint64(n) || row.version != int64(n) {
		t.Fatalf("%d concurrent bumps: V=%d counter=%d err=%v", n, rec.v, row.version, err)
	}
}

func TestSpaPageVersions_Memory(t *testing.T) {
	st := newMemoryStore(time.Hour)
	t.Cleanup(func() { _ = st.Close() })
	exercisePageVersionStore(t, st, func(key string) {
		st.mu.Lock()
		e := st.pageVersions[key]
		e.exp = time.Now().Add(-time.Second)
		st.pageVersions[key] = e
		st.mu.Unlock()
	})
	exercisePageVersionConcurrency(t, st, 100)
	// The reap removes an expired record.
	key := spaPageRecordKey("", newSpaPageID())
	_, _ = st.casPageVersion(key, 0, spaPageRecord{}.encode(), time.Now().Add(-time.Second))
	st.mu.Lock()
	st.reapPageVersionsLocked(time.Now())
	_, held := st.pageVersions[key]
	st.mu.Unlock()
	if held {
		t.Fatal("the memory reap must remove an expired record")
	}
}

func TestSpaPageVersions_SQLite(t *testing.T) {
	st, err := newSQLiteStore(filepath.Join(t.TempDir(), "s.db"), time.Hour, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	var name string
	if err := st.db.QueryRow(`SELECT name FROM sqlite_master WHERE name = 'sky_spa_page_versions'`).Scan(&name); err == nil {
		t.Fatal("no table before the first use")
	}
	exercisePageVersionStore(t, st, func(key string) {
		if _, err := st.db.Exec(`UPDATE sky_spa_page_versions SET expires_at = ? WHERE key = ?`,
			time.Now().Add(-2*time.Second).Unix(), key); err != nil {
			t.Fatal(err)
		}
	})
	exercisePageVersionConcurrency(t, st, 50)
	if _, err := st.db.Exec(`UPDATE sky_spa_page_versions SET expires_at = ?`, time.Now().Add(-time.Hour).Unix()); err != nil {
		t.Fatal(err)
	}
	if err := st.cleanupOnce(st.db, time.Now()); err != nil {
		t.Fatal(err)
	}
	var n int
	if err := st.db.QueryRow(`SELECT count(*) FROM sky_spa_page_versions`).Scan(&n); err != nil || n != 0 {
		t.Fatalf("the reap must remove expired records: n=%d err=%v", n, err)
	}
}

func TestSpaPageVersions_Redis(t *testing.T) {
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
	exercisePageVersionStore(t, st, func(key string) { mr.Del(redisPageVersionPrefix + key) })
	exercisePageVersionConcurrency(t, st, 50)
	key := spaPageRecordKey("", newSpaPageID())
	if ok, _ := st.casPageVersion(key, 0, spaPageRecord{}.encode(), time.Now().Add(10*time.Minute)); !ok {
		t.Fatal("write")
	}
	if ttl := mr.TTL(redisPageVersionPrefix + key); ttl <= 0 || ttl > 10*time.Minute {
		t.Fatalf("the record must carry its expiry: %v", ttl)
	}
}

func TestSpaPageVersions_Postgres(t *testing.T) {
	dsn := liveAnalyticsCluster(t, "spa-page-versions")
	st, err := newPostgresStore(dsn, time.Hour, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	exercisePageVersionStore(t, st, func(key string) {
		if _, err := st.db.Exec(`UPDATE sky_spa_page_versions SET expires_at = $1 WHERE key = $2`,
			time.Now().Add(-2*time.Second).Unix(), key); err != nil {
			t.Fatal(err)
		}
	})
	exercisePageVersionConcurrency(t, st, 50)
	// A second replica on the same database reads the record.
	other, err := newPostgresStore(dsn, time.Hour, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = other.Close() })
	key := spaPageRecordKey("replica", newSpaPageID())
	if ok, _ := st.casPageVersion(key, 0, spaPageRecord{v: 4}.encode(), time.Now().Add(time.Hour)); !ok {
		t.Fatal("write")
	}
	if row, found, _, err := other.loadPageVersion(key, ""); err != nil || !found || row.version != 1 {
		t.Fatalf("a second replica must read the record: %v %v", found, err)
	}
	if _, err := st.db.Exec(`UPDATE sky_spa_page_versions SET expires_at = $1`, time.Now().Add(-time.Hour).Unix()); err != nil {
		t.Fatal(err)
	}
	if err := st.cleanupOnce(st.db, time.Now()); err != nil {
		t.Fatal(err)
	}
	var n int
	if err := st.db.QueryRow(`SELECT count(*) FROM sky_spa_page_versions`).Scan(&n); err != nil || n != 0 {
		t.Fatalf("the reap must remove expired records: n=%d err=%v", n, err)
	}
}

func TestSpaPageRecordBody(t *testing.T) {
	rec := spaPageRecord{v: 9, sources: map[uint16]spaSourceVersion{
		7: {version: 9, root: [16]byte{1, 2}}, 1: {version: 3, root: [16]byte{5}},
	}}
	b := rec.encode()
	if len(b) != 11+2*26+1 {
		t.Fatalf("body size %d", len(b))
	}
	got, err := decodeSpaPageRecord(4, b)
	if err != nil || got.cas != 4 || got.v != 9 || got.sources[7].root[1] != 2 || got.sources[1].version != 3 {
		t.Fatalf("round trip: %+v %v", got, err)
	}
	for _, bad := range [][]byte{nil, {2}, b[:20]} {
		if _, err := decodeSpaPageRecord(1, bad); err == nil {
			t.Fatalf("a bad body must not decode: %v", bad)
		}
	}
}
