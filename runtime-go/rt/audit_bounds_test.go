//go:build !js

package rt

// audit_bounds_test.go — the v0.34.1 bounds on the runtime's audit events:
// no file and no table by default (stdout), a rotated file, a pruned table
// with a checkpoint, and merged floods of refused sign-ins and console reads.

import (
	"bytes"
	"encoding/json"
	"fmt"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"
)

// syncBuf is a goroutine-safe buffer standing in for stdout.
type syncBuf struct {
	mu sync.Mutex
	b  bytes.Buffer
}

func (s *syncBuf) Write(p []byte) (int, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.b.Write(p)
}

func (s *syncBuf) lines() []map[string]any {
	s.mu.Lock()
	defer s.mu.Unlock()
	var out []map[string]any
	for _, l := range strings.Split(strings.TrimSpace(s.b.String()), "\n") {
		if l == "" {
			continue
		}
		var m map[string]any
		if err := json.Unmarshal([]byte(l), &m); err == nil && m["event"] == "audit" {
			out = append(out, m)
		}
	}
	return out
}

// auditStdoutForTest resets the process default and captures its stdout.
func auditStdoutForTest(t *testing.T) *syncBuf {
	t.Helper()
	buf := &syncBuf{}
	auditInstalled.Store(nil)
	auditResetDefaultLog()
	prev := auditStdout
	auditStdout = buf
	t.Setenv("SKY_AUDIT_PATH", "")
	t.Cleanup(func() {
		auditStdout = prev
		auditResetDefaultLog()
		auditResetCoalescers()
	})
	auditResetCoalescers()
	return buf
}

// With no Audit.install and no SKY_AUDIT_PATH, the runtime's own events
// (the console and Std.Auth) go to stdout as JSON lines, and no file and no
// table is created: an audit trail that grows without bound is opt-in.
func TestAuditDefaultIsStdoutWithNoFileAndNoTable(t *testing.T) {
	buf := auditStdoutForTest(t)
	dir := t.TempDir()
	wd, _ := os.Getwd()
	if err := os.Chdir(dir); err != nil {
		t.Fatal(err)
	}
	defer os.Chdir(wd)

	d := auditOpenSqliteFile(t)
	pw := Secret{v: "correct horse battery"}
	mustOk(t, runTaskRes(t, Auth_register(d, "ada@example.com", pw)), "register")
	r := httptest.NewRequest("GET", "/_sky/console", nil)
	if !consoleAudit(r, "console.signOut", "token-auth", "success", nil) {
		t.Fatal("the console event must be written to stdout")
	}

	if _, err := os.Stat(filepath.Join(dir, ".sky", "audit")); !os.IsNotExist(err) {
		t.Fatalf("no audit file may be created by default (stat: %v)", err)
	}
	var n int
	if err := d.conn.QueryRow(`SELECT count(*) FROM sqlite_master WHERE name = 'sky_audit_events'`).Scan(&n); err != nil {
		t.Fatal(err)
	}
	if n != 0 {
		t.Fatal("no sky_audit_events table may be created by default")
	}
	got := buf.lines()
	if len(got) != 2 {
		t.Fatalf("want 2 audit lines on stdout, got %d: %v", len(got), got)
	}
	for i, m := range got {
		for _, k := range []string{"seq", "prev", "hash", "actor", "action", "target", "outcome", "source", "requestId", "detail", "time"} {
			if _, ok := m[k]; !ok {
				t.Fatalf("line %d lacks %q: %v", i, k, m)
			}
		}
	}
	if got[0]["action"] != "auth.register" || got[1]["action"] != "console.signOut" {
		t.Fatalf("actions: %v / %v", got[0]["action"], got[1]["action"])
	}
	// One chain across both: seq 1, 2, and the second links the first.
	if got[1]["prev"] != got[0]["hash"] || got[0]["seq"].(float64) != 1 || got[1]["seq"].(float64) != 2 {
		t.Fatalf("the stdout events must form one chain: %v", got)
	}
	if strings.Contains(buf.b.String(), "correct horse") {
		t.Fatal("a password reached stdout")
	}
}

// A run of refused console sign-ins from one address writes one event per
// window, with the count, so a client cannot fill a disk or a log with them.
func TestAuditRefusedSignInFloodIsMergedPerAddress(t *testing.T) {
	buf := auditStdoutForTest(t)
	auditFloodWindow = 2 * time.Second
	defer func() { auditFloodWindow = time.Minute }()

	for i := 0; i < 500; i++ {
		r := httptest.NewRequest("POST", "/_sky/console/login", nil)
		r.RemoteAddr = "203.0.113.9:4000"
		consoleAudit(r, "console.signIn", "", "denied", [][2]string{{"method", "token"}})
	}
	r2 := httptest.NewRequest("POST", "/_sky/console/login", nil)
	r2.RemoteAddr = "198.51.100.4:4000"
	consoleAudit(r2, "console.signIn", "", "denied", [][2]string{{"method", "token"}})
	if got := len(buf.lines()); got != 2 {
		t.Fatalf("500 refusals from one address and 1 from another: want 2 events now, got %d", got)
	}
	// After the window, the merged rest is written once, with its count.
	deadline := time.Now().Add(8 * time.Second)
	for time.Now().Before(deadline) && len(buf.lines()) < 3 {
		time.Sleep(50 * time.Millisecond)
	}
	got := buf.lines()
	if len(got) != 3 {
		t.Fatalf("want one merged event after the window, got %d events", len(got))
	}
	total := 0
	for _, m := range got {
		if m["source"] != "203.0.113.9" {
			continue
		}
		total += auditCountOf(t, m)
	}
	if total != 500 {
		t.Fatalf("the merged events must account for all 500 refusals, got %d", total)
	}
}

// Std.Auth refusals (a wrong password, with the client address) are merged
// the same way, whatever the sink.
func TestAuthRefusedSignInFloodIsMerged(t *testing.T) {
	buf := auditStdoutForTest(t)
	d := auditOpenSqliteFile(t)
	pw := Secret{v: "correct horse battery"}
	mustOk(t, runTaskRes(t, Auth_register(d, "ada@example.com", pw)), "register")
	for i := 0; i < 40; i++ {
		_ = runTaskRes(t, AuthK_loginWith(d, "ada@example.com", Secret{v: "wrong password!"}, "192.0.2.50", 0, 0))
	}
	n := 0
	for _, m := range buf.lines() {
		if m["action"] == "auth.signIn" {
			n++
		}
	}
	if n != 1 {
		t.Fatalf("40 refused sign-ins from one address in one window: want 1 event, got %d", n)
	}
}

// The merging map is bounded: many addresses never grow it past its cap.
func TestAuditFloodMapIsBounded(t *testing.T) {
	_ = auditStdoutForTest(t)
	c := newAuditCoalescer(time.Minute, 8)
	for i := 0; i < 1000; i++ {
		c.admit(fmt.Sprintf("ip-%d", i), func(int) {})
	}
	if n := c.size(); n > 8 {
		t.Fatalf("the merge map holds %d entries, the cap is 8", n)
	}
}

// Console page views and the console's own polling are merged per session.
func TestConsoleReadsAreMergedPerSession(t *testing.T) {
	buf := auditStdoutForTest(t)
	for i := 0; i < 50; i++ {
		r := httptest.NewRequest("GET", "/_sky/console", nil)
		r.RemoteAddr = "192.0.2.10:1"
		consoleAudit(r, "console.view", "token-auth", "success", nil)
		consoleAudit(r, "console.Tick", "token-auth", "success", nil)
		consoleAudit(r, "console.api.read", "token-auth", "success", nil)
	}
	if got := len(buf.lines()); got != 3 {
		t.Fatalf("50 reads of 3 kinds by one session: want 3 events, got %d", got)
	}
}

func auditCountOf(t *testing.T, m map[string]any) int {
	t.Helper()
	ds, _ := m["detail"].([]any)
	for _, d := range ds {
		kv, _ := d.([]any)
		if len(kv) == 2 && kv[0] == "count" {
			var n int
			fmt.Sscan(kv[1].(string), &n)
			return n
		}
	}
	return 1
}

// An opted-in file is rotated at its cap and keeps a fixed number of old
// files, so its disk use is bounded with no setup; the chain runs across the
// files and verify walks the set.
func TestAuditFileRotatesAndTheChainVerifiesAcrossFiles(t *testing.T) {
	auditResetFiles()
	defer auditResetFiles()
	dir := t.TempDir()
	path := filepath.Join(dir, "audit.jsonl")
	const max = 4096
	s, err := openAuditFileWith(path, nil, max, 2)
	if err != nil {
		t.Fatal(err)
	}
	for i := 0; i < 400; i++ {
		ev, e := newAuditEvent("u", "x.write", fmt.Sprintf("t:%d", i), "success", "", "", nil)
		if e != nil {
			t.Fatal(e)
		}
		if err := s.write([]auditEvent{ev}); err != nil {
			t.Fatal(err)
		}
	}
	matches, _ := filepath.Glob(path + "*")
	if len(matches) != 3 {
		t.Fatalf("want the file and 2 rotated files, got %v", matches)
	}
	var total int64
	for _, m := range matches {
		st, _ := os.Stat(m)
		total += st.Size()
	}
	if total > 3*max {
		t.Fatalf("the files hold %d bytes, the bound is %d", total, 3*max)
	}
	v, err := verifyAuditFile(path, nil)
	if err != nil || !v.ok {
		t.Fatalf("the chain must verify across the rotated files: %+v %v", v, err)
	}
	if v.head != s.prev {
		t.Fatalf("verify must end at the writer's head")
	}
	// A reopened writer (a restart right after a rotation) continues the chain.
	auditResetFiles()
	s2, err := openAuditFileWith(path, nil, max, 2)
	if err != nil {
		t.Fatal(err)
	}
	if s2.seq != 400 || s2.prev != v.head {
		t.Fatalf("a reopened writer must continue at seq 400, got %d", s2.seq)
	}
	// A changed line in a rotated file is found.
	old := path + ".1"
	raw, _ := os.ReadFile(old)
	if err := os.WriteFile(old, bytes.Replace(raw, []byte(`"x.write"`), []byte(`"x.wrote"`), 1), 0o600); err != nil {
		t.Fatal(err)
	}
	if v, _ := verifyAuditFile(path, nil); v.ok {
		t.Fatal("a changed event in a rotated file must break the chain")
	}
}

// The table of an installed store log keeps 400 days by default; older rows
// are deleted in batches and a checkpoint keeps the rest verifiable.
func TestAuditStorePrunesInBatchesAndStillVerifies(t *testing.T) {
	d := auditOpenSqliteFile(t)
	key := []byte(strings.Repeat("k", 32))
	s := &auditStoreSink{db: &SkyDb{conn: d.conn, name: d.name, driver: d.driver}, key: key}
	old := time.Now().Add(-500 * 24 * time.Hour).UnixMilli()
	for i := 0; i < 95; i++ {
		ev, _ := newAuditEvent("u", "x.old", fmt.Sprintf("t:%d", i), "success", "", "", nil)
		ev.Time = old
		if err := s.write([]auditEvent{ev}); err != nil {
			t.Fatal(err)
		}
	}
	for i := 0; i < 5; i++ {
		ev, _ := newAuditEvent("u", "x.new", fmt.Sprintf("t:%d", i), "success", "", "", nil)
		if err := s.write([]auditEvent{ev}); err != nil {
			t.Fatal(err)
		}
	}
	cutoff := time.Now().Add(-400 * 24 * time.Hour).UnixMilli()
	batches := 0
	for {
		n, err := pruneAuditStore(s.db, key, cutoff, 10)
		if err != nil {
			t.Fatal(err)
		}
		if n == 0 {
			break
		}
		batches++
		if n > 10 {
			t.Fatalf("a batch deleted %d rows, the batch size is 10", n)
		}
	}
	if batches != 10 {
		t.Fatalf("95 old rows in batches of 10: want 10 batches, got %d", batches)
	}
	var left int
	_ = d.conn.QueryRow(`SELECT count(*) FROM sky_audit_events`).Scan(&left)
	if left != 5 {
		t.Fatalf("want the 5 recent rows, got %d", left)
	}
	v, err := verifyAuditStore(d, key)
	if err != nil || !v.ok || v.events != 100 {
		t.Fatalf("the pruned table must verify from its checkpoint: %+v %v", v, err)
	}
	// A new event after the prune links on.
	ev, _ := newAuditEvent("u", "x.after", "t", "success", "", "", nil)
	if err := s.write([]auditEvent{ev}); err != nil {
		t.Fatal(err)
	}
	if v, _ := verifyAuditStore(d, key); !v.ok || v.events != 101 {
		t.Fatalf("after a prune the chain continues: %+v", v)
	}
	// A changed row after the prune is found.
	if _, err := d.conn.Exec(`UPDATE sky_audit_events SET target = 'x' WHERE seq = 98`); err != nil {
		t.Fatal(err)
	}
	if v, _ := verifyAuditStore(d, key); v.ok {
		t.Fatal("a changed row must break the chain after a prune")
	}
	if _, err := d.conn.Exec(`UPDATE sky_audit_events SET target = 't:2' WHERE seq = 98`); err != nil {
		t.Fatal(err)
	}
	// Removing the oldest kept row is found too (the checkpoint pins it).
	if _, err := d.conn.Exec(`DELETE FROM sky_audit_events WHERE seq = 96`); err != nil {
		t.Fatal(err)
	}
	if v, _ := verifyAuditStore(d, key); v.ok {
		t.Fatal("a row cut after the checkpoint must break the chain")
	}
	// A forged checkpoint (without the key) is found.
	if _, err := d.conn.Exec(`UPDATE sky_audit_checkpoint SET seq = 96`); err != nil {
		t.Fatal(err)
	}
	if v, _ := verifyAuditStore(d, key); v.ok {
		t.Fatal("a checkpoint changed without the key must not verify")
	}
}

// The retention setting: a store sink keeps 400 days unless the code says
// otherwise (withRetention days, keepForever), then SKY_AUDIT_RETENTION_DAYS.
func TestAuditStoreRetentionSetting(t *testing.T) {
	t.Setenv("SKY_AUDIT_RETENTION_DAYS", "")
	if got := auditRetention(0); got != 400*24*time.Hour {
		t.Fatalf("default: %v", got)
	}
	if got := auditRetention(30); got != 30*24*time.Hour {
		t.Fatalf("code: %v", got)
	}
	if got := auditRetention(-1); got != 0 {
		t.Fatalf("keepForever: %v", got)
	}
	t.Setenv("SKY_AUDIT_RETENTION_DAYS", "90")
	if got := auditRetention(0); got != 90*24*time.Hour {
		t.Fatalf("env when the code sets none: %v", got)
	}
	if got := auditRetention(30); got != 30*24*time.Hour {
		t.Fatalf("the code wins over the env: %v", got)
	}
}

// auditInstallStoreForTest installs a log with a store sink on d, with
// merging off, for the tests that read exact event lists from the table.
func auditInstallStoreForTest(t *testing.T, d *SkyDb) {
	t.Helper()
	l := newAuditLog(0)
	l.sinks = []auditSink{&auditStoreSink{db: &SkyDb{conn: d.conn, name: d.name, driver: d.driver}}}
	auditInstalled.Store(l)
	window := auditFloodWindow
	auditFloodWindow = 0
	auditResetCoalescers()
	t.Cleanup(func() {
		auditInstalled.Store(nil)
		auditFloodWindow = window
		auditResetCoalescers()
	})
}
