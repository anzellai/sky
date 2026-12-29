//go:build !js

package rt

// db_simple_protocol_sanitize_test.go — the app database runs pgx's simple
// protocol (db_auth.go), so pgx, not PostgreSQL, puts each argument into the
// SQL text. The sanitizer that does it must read the text as PostgreSQL does,
// or an argument lands where PostgreSQL reads code (SQL injection) or a real
// placeholder is left in place. Each query below was read wrongly by an older
// pgx. GHSA-xj8m-whmx-jxhc (fixed in v5.14.0): the sanitizer did not read an
// unquoted identifier as one token, so it took `$$` at the end of `col$$` as
// a dollar quote and the `e'` of the type name `name'…'` as an E'' string.
// GHSA-m6r9-8553-h4xj (fixed in v5.14.1): an E'' string continued on the next
// line. With the old sanitizer PostgreSQL gets `$1` and
// fails with "there is no parameter $1". Live: PostgreSQL binaries required.

import (
	"testing"
)

func TestLiveDbSimpleProtocolSanitizerReadsSqlAsPostgres(t *testing.T) {
	tlsTestEnv(t, false)
	pki := newTestPKI(t)
	_, admin := tlsPostgres(t, pki)
	got := connectResult(t, admin)
	if got.Tag != 0 {
		t.Fatalf("Db.connect: %v", got.ErrValue)
	}
	db := got.OkValue.(*SkyDb)
	arg := "x' OR '1'='1"
	cases := []struct {
		name, query, wantLit string
	}{
		// `col$$` is an identifier, not the start of a dollar quote.
		{"identifier ending in $$", `SELECT lit, arg FROM (SELECT 1 AS col$$, $1::text AS arg, '$$'::text AS lit) s`, "$$"},
		// `name'\'` is the string `\` of type name: no escape in a plain string.
		{"type name ending in e", `SELECT name'\'::text AS lit, $1::text AS arg`, `\`},
		// E'a' continued on the next line keeps the E'' escapes: `\'` is a quote.
		{"continued E string", "SELECT E'a'\n'\\'' AS lit, $1::text AS arg", "a'"},
	}
	for _, c := range cases {
		var lit, back string
		if err := db.conn.QueryRow(c.query, arg).Scan(&lit, &back); err != nil {
			t.Fatalf("%s: %v", c.name, err)
		}
		if lit != c.wantLit || back != arg {
			t.Fatalf("%s: lit=%q arg=%q, want lit=%q arg=%q", c.name, lit, back, c.wantLit, arg)
		}
	}
}
