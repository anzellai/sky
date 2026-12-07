package rt

import (
	"database/sql"
	"path/filepath"
	"testing"
)

// TestRevocationGateRunsItsDDLOncePerHandle: the revocation gate reads on
// every request. Its CREATE TABLE / ALTER TABLE must run once per database
// handle, not once per read. After the first read the table is dropped behind
// the runtime's back; a gate that re-ran its DDL on each read would bring it
// back.
func TestRevocationGateRunsItsDDLOncePerHandle(t *testing.T) {
	d := openMemAuthDb(t)
	d.conn.SetMaxOpenConns(1) // one :memory: database
	if _, err := d.conn.Exec(`CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT)`); err != nil {
		t.Fatal(err)
	}
	if _, _, err := authRevokedAt(d, "u1"); err != nil {
		t.Fatalf("first read: %v", err)
	}
	if _, err := authIsDisabled(d, "u1"); err != nil {
		t.Fatalf("first disabled read: %v", err)
	}
	if _, err := d.conn.Exec(`DROP TABLE sky_revocations`); err != nil {
		t.Fatal(err)
	}
	for i := 0; i < 50; i++ {
		if _, _, err := authRevokedAt(d, "u1"); err != nil {
			t.Fatalf("read %d: %v", i, err)
		}
	}
	var n int
	if err := d.conn.QueryRow(`SELECT count(*) FROM sqlite_master WHERE name = 'sky_revocations'`).Scan(&n); err != nil {
		t.Fatal(err)
	}
	if n != 0 {
		t.Fatalf("the revocation gate ran its CREATE TABLE again on a later read (once per request, not once per handle)")
	}
}

// TestRevocationGateReadsWhenTheRoleMayNotChangeTheSchema: a role with no
// DDL right (here a read-only SQLite file) still gets an answer, and the
// refused DDL is kept, not retried per request.
func TestRevocationGateReadsWhenTheRoleMayNotChangeTheSchema(t *testing.T) {
	path := filepath.Join(t.TempDir(), "ro.db")
	w, err := sql.Open("sqlite", path)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := w.Exec(`CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT)`); err != nil {
		t.Fatal(err)
	}
	w.Close()
	ro, err := sql.Open("sqlite", "file:"+path+"?mode=ro")
	if err != nil {
		t.Fatal(err)
	}
	defer ro.Close()
	d := &SkyDb{conn: ro, driver: "sqlite"}
	for i := 0; i < 3; i++ {
		revoked, err := authIsRevoked(d, "u1", 1)
		if err != nil || revoked {
			t.Fatalf("read-only role, read %d: revoked=%v err=%v", i, revoked, err)
		}
		disabled, err := authIsDisabled(d, "u1")
		if err != nil || disabled {
			t.Fatalf("read-only role, disabled read %d: disabled=%v err=%v", i, disabled, err)
		}
	}
	if err := ensureRevocationsTable(d); !isDDLDenied(err) {
		t.Fatalf("the refused DDL was not kept as denied: %v", err)
	}
}
