//go:build !js

package rt

import (
	"database/sql"
	"strings"
	"sync"
	"testing"
	"time"

	_ "github.com/jackc/pgx/v5/stdlib"
)

// Two pools on one PostgreSQL database (two replicas) write one chain: the
// advisory lock orders them. A changed row breaks the chain at that row.
func TestAuditStoreChainOnPostgres(t *testing.T) {
	dsn := requirePostgresDSN(t)
	open := func() *SkyDb {
		conn, err := sql.Open("pgx", dsn)
		if err != nil {
			t.Fatal(err)
		}
		if err := conn.Ping(); err != nil {
			t.Fatalf("postgres unreachable at SKY_TEST_POSTGRES_DSN: %v", err)
		}
		t.Cleanup(func() { conn.Close() })
		return &SkyDb{conn: conn, driver: "pgx"}
	}
	a, b := open(), open()
	if _, err := a.conn.Exec(`DROP TABLE IF EXISTS sky_audit_events`); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { a.conn.Exec(`DROP TABLE IF EXISTS sky_audit_events`) })
	la, lb := auditTestLog(16, &auditStoreSink{db: a}), auditTestLog(16, &auditStoreSink{db: b})
	var wg sync.WaitGroup
	for _, l := range []*auditLog{la, lb} {
		for w := 0; w < 4; w++ {
			wg.Add(1)
			go func(l *auditLog) {
				defer wg.Done()
				for i := 0; i < 25; i++ {
					ev, _ := newAuditEvent("r", "replica.write", "t", "success", "", "", [][2]string{{"k", "v"}})
					if e := l.record(ev); e != nil {
						t.Errorf("record: %v", e)
						return
					}
				}
			}(l)
		}
	}
	wg.Wait()
	if v, err := verifyAuditStore(b, nil); err != nil || !v.ok || v.events != 200 {
		t.Fatalf("two pools must keep one chain of 200: %+v %v", v, err)
	}
	if _, err := a.conn.Exec(`UPDATE sky_audit_events SET target = 'x' WHERE seq = 77`); err != nil {
		t.Fatal(err)
	}
	if v, _ := verifyAuditStore(a, nil); v.ok || v.atSeq != 77 {
		t.Fatalf("a changed row 77 must break the chain at 77: %+v", v)
	}
}

// On PostgreSQL a write into an empty events table, with no checkpoint table
// (an owner made the events table, the app's role may not CREATE), must not
// abort its transaction; a prune keeps a checkpoint the verify starts from,
// in one REPEATABLE READ snapshot.
func TestAuditStorePruneAndCheckpointOnPostgres(t *testing.T) {
	dsn := requirePostgresDSN(t)
	conn, err := sql.Open("pgx", dsn)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { conn.Close() })
	d := &SkyDb{conn: conn, driver: "pgx"}
	drop := func() {
		conn.Exec(`DROP TABLE IF EXISTS sky_audit_events`)
		conn.Exec(`DROP TABLE IF EXISTS sky_audit_checkpoint`)
	}
	drop()
	t.Cleanup(drop)
	key := []byte(strings.Repeat("p", 32))
	s := &auditStoreSink{db: d, key: key}
	old := time.Now().Add(-500 * 24 * time.Hour).UnixMilli()
	for i := 0; i < 30; i++ {
		ev, _ := newAuditEvent("u", "x.old", "t", "success", "", "", nil)
		ev.Time = old
		if err := s.write([]auditEvent{ev}); err != nil {
			t.Fatalf("a write with no checkpoint table must succeed on PostgreSQL: %v", err)
		}
	}
	ev, _ := newAuditEvent("u", "x.new", "t", "success", "", "", nil)
	if err := s.write([]auditEvent{ev}); err != nil {
		t.Fatal(err)
	}
	cutoff := time.Now().Add(-400 * 24 * time.Hour).UnixMilli()
	for {
		n, err := pruneAuditStore(d, key, cutoff, 7)
		if err != nil {
			t.Fatal(err)
		}
		if n == 0 {
			break
		}
	}
	if v, err := verifyAuditStore(d, key); err != nil || !v.ok || v.events != 31 {
		t.Fatalf("the pruned table must verify from its checkpoint: %+v %v", v, err)
	}
	if _, err := conn.Exec(`UPDATE sky_audit_checkpoint SET seq = 29`); err != nil {
		t.Fatal(err)
	}
	if v, _ := verifyAuditStore(d, key); v.ok {
		t.Fatal("a changed checkpoint must not verify")
	}
}
