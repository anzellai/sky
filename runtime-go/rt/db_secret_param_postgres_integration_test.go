//go:build integration
// +build integration

package rt

// #535, the real-PostgreSQL arm: pgx bound a `Secret` parameter as the
// redacted text from String(), so `Db.exec db sql [ secret ]` matched no row
// and returned Ok. Secret.Value refuses it on both of the pool's protocols.
//
//	SKY_TEST_POSTGRES_DSN=postgres://… go test -tags integration ./rt/ -run PgSecretParameter

import (
	"testing"
)

func TestPgSecretParameterIsRefused(t *testing.T) {
	for _, simple := range []bool{false, true} {
		conn, d := openPgListParamDb(t, simple)
		secret := Secret{v: "Ada"}
		wantSecretRefusal(t, "Db.exec", AnyTaskRun(Db_exec(d, "UPDATE pglist_items SET n = 0 WHERE t = ?", []any{secret})))
		wantSecretRefusal(t, "Db.query", AnyTaskRun(Db_query(d, "SELECT id FROM pglist_items WHERE t = ?", []any{secret})))
		var n int
		if err := conn.QueryRow(`SELECT n FROM pglist_items WHERE id = 'a'`).Scan(&n); err != nil || n != 1 {
			t.Fatalf("simple=%v: a refused statement wrote: n=%d err=%v", simple, n, err)
		}
		r := AnyTaskRun(Db_exec(d, "UPDATE pglist_items SET n = 5 WHERE t = ?", []any{secretReveal(secret)})).(SkyResult[any, any])
		if r.Tag != 0 || r.OkValue != 1 {
			t.Fatalf("simple=%v: Secret.reveal at the call: got %+v, want Ok 1", simple, r)
		}
	}
}
