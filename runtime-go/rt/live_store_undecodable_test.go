//go:build !js

package rt

import (
	"path/filepath"
	"testing"
	"time"
)

// A stored session that the running version cannot decode (it was written by
// an older Sky, or the bytes are damaged) is dropped: Get reports no session,
// so the request is served as a new session (init), with no panic and no
// half-read model. docs/security/soundness.md lists this surface and names
// this test as its gate (#419).
func TestUndecodableStoredSessionStartsFresh(t *testing.T) {
	s, err := newSQLiteStore(filepath.Join(t.TempDir(), "sessions.db"), time.Minute, 0)
	if err != nil {
		t.Fatalf("newSQLiteStore: %v", err)
	}
	defer s.Close()
	if _, err := s.db.Exec(
		`INSERT INTO sky_sessions (sid, blob, last_seen) VALUES (?, ?, ?)`,
		"old-sid", []byte("not a session written by this version"), time.Now().Unix(),
	); err != nil {
		t.Fatalf("insert: %v", err)
	}
	defer func() {
		if r := recover(); r != nil {
			t.Fatalf("Get panicked on an undecodable session: %v", r)
		}
	}()
	if sess, ok := s.Get("old-sid"); ok || sess != nil {
		t.Fatalf("Get returned a session for an undecodable blob: %v", sess)
	}
}
