//go:build !js

package rt

import (
	"database/sql"
	"sync"
	"testing"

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
