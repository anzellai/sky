//go:build !js

package rt

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// The forge counter records the server effect spans and nothing else, and
// records nothing when it is off (P15b).
func TestSpaForgeEffectCountsServerEffectSpans(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "effects.log")
	f, err := os.OpenFile(path, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o600)
	if err != nil {
		t.Fatal(err)
	}
	prevFile, prevOn := forgeFile, forgeOn.Load()
	forgeFile = f
	defer func() {
		forgeFile = prevFile
		forgeOn.Store(prevOn)
		_ = f.Close()
	}()

	forgeOn.Store(false)
	WithDbSpan("sqlite", "exec", "insert", func() any { return nil })

	forgeOn.Store(true)
	WithDbSpan("sqlite", "query", "select", func() any { return nil })
	WithAuthSpan("signToken", func() any { return nil })
	WithHTTPClientSpan("GET", "https://example.test/x", func() any { return nil })
	WithFileSpan("write", "data/out.txt", func() any { return nil })
	WithSessionSpan("load", "memory", func() any { return nil })
	WithMsgSpan("Save", func() any { return nil })

	got, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	// A database span is not recorded here: the driver records the
	// statement (spa_forge.go), and a span would count it twice.
	want := "auth.signToken\nhttp GET\nfile.write\n"
	if strings.TrimSpace(string(got)) != strings.TrimSpace(want) {
		t.Fatalf("effect log = %q, want %q", got, want)
	}
}

// With the counter on, every statement on the app database is recorded,
// through whichever kernel sends it (P15b).
func TestSpaForgeCountsEveryDatabaseStatement(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "effects.log")
	f, err := os.OpenFile(path, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o600)
	if err != nil {
		t.Fatal(err)
	}
	prevFile, prevOn := forgeFile, forgeOn.Load()
	forgeFile = f
	forgeOn.Store(true)
	defer func() {
		forgeFile = prevFile
		forgeOn.Store(prevOn)
		_ = f.Close()
	}()
	db, err := forgeSQLOpen("sqlite", filepath.Join(dir, "x.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	for _, q := range []string{
		"CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)",
		"INSERT INTO t (v) VALUES ('a')",
	} {
		if _, err := db.Exec(q); err != nil {
			t.Fatal(err)
		}
	}
	var n int
	if err := db.QueryRow("SELECT count(*) FROM t").Scan(&n); err != nil || n != 1 {
		t.Fatalf("count = %d, %v", n, err)
	}
	got, _ := os.ReadFile(path)
	if c := strings.Count(string(got), "db.statement\n"); c != 3 {
		t.Fatalf("recorded %d statements, want 3: %q", c, got)
	}
}
