package rt

// #535: a `Secret` passed as a SQL parameter (`Db.exec db sql [ secret ]`).
// It used to reach the driver as its redacted text, so the statement matched
// no row and returned no error: a silent wrong answer. The compiler refuses
// the direct call ([E2022]); this is the runtime half, for a call the
// compiler cannot see (a generic helper, a value built at run time). Every
// statement with a `Secret` argument is an Err that names the fix, on every
// path a statement takes (Db.exec, Db.query, Db.queryDecode, QueryRow, a
// Std.Db.Table lookup), and nothing is written.

import (
	"strings"
	"testing"
)

func openSecretParamSqlite(t *testing.T) *SkyDb {
	t.Helper()
	_, d := openListParamSqlite(t)
	for _, stmt := range []string{
		`CREATE TABLE tokens (tok TEXT, used INTEGER)`,
		`INSERT INTO tokens VALUES ('abc', 0)`,
	} {
		if _, err := d.conn.Exec(stmt); err != nil {
			t.Fatalf("setup %q: %v", stmt, err)
		}
	}
	return d
}

func wantSecretRefusal(t *testing.T, what string, res any) {
	t.Helper()
	r, ok := res.(SkyResult[any, any])
	if !ok {
		t.Fatalf("%s: got %T, want a Result", what, res)
	}
	if r.Tag == 0 {
		t.Fatalf("%s: got Ok %v, want an Err for a Secret parameter", what, r.OkValue)
	}
	msg := skyErrorMessage(r.ErrValue)
	for _, want := range []string{"Secret", "Secret.reveal"} {
		if !strings.Contains(msg, want) {
			t.Fatalf("%s: error %q does not name %q", what, msg, want)
		}
	}
	if strings.Contains(msg, "abc") {
		t.Fatalf("%s: error %q shows the secret", what, msg)
	}
}

func TestDbSecretParameterIsRefused(t *testing.T) {
	d := openSecretParamSqlite(t)
	secret := Secret{v: "abc"}

	wantSecretRefusal(t, "Db.exec", AnyTaskRun(Db_exec(d, "UPDATE tokens SET used = 1 WHERE tok = ?", []any{secret})))
	wantSecretRefusal(t, "Db.query", AnyTaskRun(Db_query(d, "SELECT used FROM tokens WHERE tok = ?", []any{secret})))
	// A Maybe Secret (`Just secret`) is refused the same way.
	wantSecretRefusal(t, "Db.exec (Just)", AnyTaskRun(Db_exec(d, "UPDATE tokens SET used = 1 WHERE tok = ?", []any{Just[any](secret)})))

	// Nothing was written.
	var used int
	if err := d.conn.QueryRow(`SELECT used FROM tokens WHERE tok = 'abc'`).Scan(&used); err != nil || used != 0 {
		t.Fatalf("a refused statement wrote: used=%d err=%v", used, err)
	}

	// The revealed text, at the call that needs it, matches the row.
	r := AnyTaskRun(Db_exec(d, "UPDATE tokens SET used = 1 WHERE tok = ?", []any{secretReveal(secret)})).(SkyResult[any, any])
	if r.Tag != 0 || r.OkValue != 1 {
		t.Fatalf("Secret.reveal at the call: got %+v, want Ok 1", r)
	}
}

// The executor every data operation uses refuses the Secret itself, so a
// path that does not go through Db.exec (QueryRow, a Store or Table write)
// is refused too.
func TestDbExecutorRefusesASecretArgument(t *testing.T) {
	d := openSecretParamSqlite(t)
	secret := Secret{v: "abc"}
	if _, err := d.executor().Exec(`UPDATE tokens SET used = 1 WHERE tok = ?`, secret); err == nil {
		t.Fatal("executor Exec accepted a Secret argument")
	}
	if _, err := d.executor().Query(`SELECT used FROM tokens WHERE tok = ?`, secret); err == nil {
		t.Fatal("executor Query accepted a Secret argument")
	}
	var used int
	err := d.executor().QueryRow(`SELECT used FROM tokens WHERE tok = ?`, secret).Scan(&used)
	if err == nil || !strings.Contains(err.Error(), "Secret.reveal") {
		t.Fatalf("executor QueryRow: got %v, want the Secret refusal", err)
	}
}

// The Std.Crypto secret keys and protocol states are refused the same way.
func TestDbSecretKeyParameterIsRefused(t *testing.T) {
	d := openSecretParamSqlite(t)
	for name, v := range map[string]any{
		"Sign.SecretKey":   SignSecretKey{},
		"Kx.SecretKey":     KxSecretKey{},
		"Hybrid.SecretKey": KxHybridSecretKey{},
		"Noise.Handshake":  NoiseHandshake{},
		"Noise.Transport":  NoiseTransport{},
		"Cpace.Pending":    CpaceState{},
	} {
		r := AnyTaskRun(Db_exec(d, "UPDATE tokens SET used = 1 WHERE tok = ?", []any{v})).(SkyResult[any, any])
		if r.Tag == 0 {
			t.Fatalf("%s: got Ok, want an Err for a key parameter", name)
		}
		if msg := skyErrorMessage(r.ErrValue); !strings.Contains(msg, "xchachaSeal") || strings.Contains(msg, "Secret.reveal") {
			t.Fatalf("%s: error %q must ask to seal the key, not to reveal it", name, msg)
		}
	}
}
