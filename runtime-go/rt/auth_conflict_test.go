//go:build !js

package rt

// #554: a Std.Auth write that hits a unique key (an email that is taken) is
// a Conflict with no SQL text, on SQLite and on PostgreSQL. Any other
// database fault stays an Ffi error.

import (
	"database/sql"
	"errors"
	"fmt"
	"os"
	"strings"
	"testing"
	"time"

	_ "github.com/jackc/pgx/v5/stdlib"
)

func assertRegisterConflict(t *testing.T, d *SkyDb, email string) {
	t.Helper()
	p3MustRegister(t, d, email, "correct horse battery")
	r := p3Run(t, Auth_register(d, email, "another good password"))
	if r.Tag == 0 {
		t.Fatalf("a second register of %s must fail", email)
	}
	rendered, _ := renderSkyError(r.ErrValue)
	if k := errKindOf(r.ErrValue); !strings.EqualFold(k, "Conflict") {
		t.Fatalf("a taken email must be Conflict, got %q (%s)", k, rendered)
	}
	low := strings.ToLower(rendered)
	for _, sqlText := range []string{"unique", "constraint", "users.email", "2067", "23505", "insert", "duplicate key"} {
		if strings.Contains(low, sqlText) {
			t.Fatalf("the Conflict message must carry no SQL text (%q): %s", sqlText, rendered)
		}
	}
}

func TestAuthRegisterTakenEmailIsConflictSqlite(t *testing.T) {
	assertRegisterConflict(t, openFileAuthDbP3(t), "taken@example.com")
}

func TestAuthRegisterTakenEmailIsConflictPostgres(t *testing.T) {
	dsn := requirePostgresDSN(t)
	admin, err := sql.Open("pgx", dsn)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { admin.Close() })
	if err := admin.Ping(); err != nil {
		t.Fatalf("postgres unreachable at SKY_TEST_POSTGRES_DSN: %v", err)
	}
	// A schema of its own, so a `users` table of another test on the same
	// database is never touched.
	schema := fmt.Sprintf("sky_t554_%d_%d", os.Getpid(), time.Now().UnixNano())
	if _, err := admin.Exec(`CREATE SCHEMA ` + schema); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _, _ = admin.Exec(`DROP SCHEMA ` + schema + ` CASCADE`) })
	sep := "?"
	if strings.Contains(dsn, "?") {
		sep = "&"
	}
	conn, err := sql.Open("pgx", dsn+sep+"search_path="+schema)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { conn.Close() })
	assertRegisterConflict(t, &SkyDb{conn: conn, driver: "pgx"}, "taken@example.com")
}

// A fault that is not a unique key (the table is gone) stays Ffi: the
// classifier must not turn every write error into a Conflict.
func TestAuthWriteErrorKeepsOtherFaultsFfi(t *testing.T) {
	if k := errKindOf(authWriteError("auth.register", errors.New("disk I/O error"), "taken")); !strings.EqualFold(k, "Ffi") {
		t.Fatalf("a non-unique fault must stay Ffi, got %q", k)
	}
	d := openFileAuthDbP3(t)
	if _, err := d.conn.Exec(`CREATE TABLE t (k TEXT UNIQUE)`); err != nil {
		t.Fatal(err)
	}
	if _, err := d.conn.Exec(`INSERT INTO t VALUES ('a')`); err != nil {
		t.Fatal(err)
	}
	_, err := d.conn.Exec(`INSERT INTO t VALUES ('a')`)
	if !dbIsUniqueViolation(err) {
		t.Fatalf("SQLite unique violation not classified: %v", err)
	}
	_, err = d.conn.Exec(`INSERT INTO missing VALUES ('a')`)
	if dbIsUniqueViolation(err) {
		t.Fatalf("a missing table is not a unique violation: %v", err)
	}
}

// The mapping every Std.Auth write uses (register, Totp.enrol, the recovery
// codes, Passkey.finishRegistration): a real unique-key violation is a
// Conflict that carries only the caller's message.
func TestAuthWriteErrorMapsAUniqueViolationToConflict(t *testing.T) {
	d := openFileAuthDbP3(t)
	if _, err := d.conn.Exec(`CREATE TABLE t (k TEXT PRIMARY KEY)`); err != nil {
		t.Fatal(err)
	}
	if _, err := d.conn.Exec(`INSERT INTO t VALUES ('a')`); err != nil {
		t.Fatal(err)
	}
	_, err := d.conn.Exec(`INSERT INTO t VALUES ('a')`)
	e := authWriteError("Passkey.finishRegistration", err, "the credential is already registered")
	msg, _ := renderSkyError(e)
	if k := errKindOf(e); !strings.EqualFold(k, "Conflict") {
		t.Fatalf("a primary-key violation must be Conflict, got %q (%s)", k, msg)
	}
	if !strings.Contains(msg, "the credential is already registered") || strings.Contains(strings.ToLower(msg), "constraint") {
		t.Fatalf("the Conflict must carry the caller's message and no SQL: %s", msg)
	}
}
