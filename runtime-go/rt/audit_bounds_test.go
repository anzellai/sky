//go:build !js

package rt

// audit_bounds_test.go — the v0.34.2 bounds on the runtime's audit events:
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
	// One event for the first refusals (merged by address), one named event
	// once the account passes auditNamedFailures (merged per account).
	if n != 2 {
		t.Fatalf("40 refused sign-ins of one account in one window: want 2 events, got %d", n)
	}
	auditFlushMerged()
	total := 0
	for _, m := range buf.lines() {
		if m["action"] == "auth.signIn" && m["actor"] == "ada@example.com" {
			total += auditCountOf(t, m)
		}
	}
	if total != 40 {
		t.Fatalf("the events must account for all 40 refusals, by name: %d", total)
	}
}

// The merging map is bounded: many addresses never grow it past its cap.
func TestAuditFloodMapIsBounded(t *testing.T) {
	_ = auditStdoutForTest(t)
	c := newAuditCoalescer(time.Minute, 8)
	for i := 0; i < 1000; i++ {
		key := fmt.Sprintf("ip-%d", i)
		c.admit(key, func(int) {})
		c.done(key) // the write was confirmed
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
	if got, _ := auditRetention(-2); got != 400*24*time.Hour {
		t.Fatalf("default: %v", got)
	}
	if got, _ := auditRetention(30); got != 30*24*time.Hour {
		t.Fatalf("code: %v", got)
	}
	if got, _ := auditRetention(-1); got != 0 {
		t.Fatalf("keepForever: %v", got)
	}
	t.Setenv("SKY_AUDIT_RETENTION_DAYS", "90")
	if got, _ := auditRetention(-2); got != 90*24*time.Hour {
		t.Fatalf("env when the code sets none: %v", got)
	}
	if got, _ := auditRetention(30); got != 30*24*time.Hour {
		t.Fatalf("the code wins over the env: %v", got)
	}
	// Out of range or not a number: an error naming the variable, never a
	// silent 400 days or an overflowed duration.
	for _, v := range []string{"0", "-3", "forty", "213504", "36501"} {
		t.Setenv("SKY_AUDIT_RETENTION_DAYS", v)
		if _, err := auditRetention(-2); err == nil || !strings.Contains(err.Error(), "SKY_AUDIT_RETENTION_DAYS") {
			t.Fatalf("SKY_AUDIT_RETENTION_DAYS=%s must be refused, got %v", v, err)
		}
	}
	t.Setenv("SKY_AUDIT_RETENTION_DAYS", "36500")
	if got, err := auditRetention(-2); err != nil || got != 36500*24*time.Hour {
		t.Fatalf("the longest retention is accepted: %v %v", got, err)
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

// toggleSink fails every write while fail is set.
type toggleSink struct {
	mu     sync.Mutex
	fail   bool
	writes int
}

func (s *toggleSink) describe() string { return "toggle" }
func (s *toggleSink) write(evs []auditEvent) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.fail {
		return fmt.Errorf("the disk is full")
	}
	s.writes += len(evs)
	return nil
}

func (s *toggleSink) set(fail bool) {
	s.mu.Lock()
	s.fail = fail
	s.mu.Unlock()
}

// A refusal with no client address (Auth.login takes none) is never merged:
// each user's refusals stay their own events, with their own actor.
func TestAuditRefusalsWithNoAddressAreNotMerged(t *testing.T) {
	buf := auditStdoutForTest(t)
	d := auditOpenSqliteFile(t)
	pw := Secret{v: "correct horse battery"}
	mustOk(t, runTaskRes(t, Auth_register(d, "ada@example.com", pw)), "register ada")
	mustOk(t, runTaskRes(t, Auth_register(d, "bob@example.com", pw)), "register bob")
	for _, who := range []string{"ada@example.com", "bob@example.com", "ada@example.com", "bob@example.com"} {
		_ = runTaskRes(t, Auth_login(d, who, Secret{v: "wrong password!"}))
	}
	var actors []string
	for _, m := range buf.lines() {
		if m["action"] == "auth.signIn" {
			actors = append(actors, m["actor"].(string))
		}
	}
	if strings.Join(actors, ",") != "ada@example.com,bob@example.com,ada@example.com,bob@example.com" {
		t.Fatalf("each refusal with no address is its own event with its own actor: %v", actors)
	}
}

// One actor refused many times from one IPv6 /64 is one key: the address's
// lower 64 bits do not make new keys.
func TestAuditIPv6RefusalsShareTheirPrefix(t *testing.T) {
	buf := auditStdoutForTest(t)
	for i := 0; i < 30; i++ {
		r := httptest.NewRequest("POST", "/_sky/console/login", nil)
		r.RemoteAddr = fmt.Sprintf("[2001:db8:1:2::%x]:4000", i+1)
		consoleAudit(r, "console.signIn", "", "denied", nil)
	}
	if got := len(buf.lines()); got != 1 {
		t.Fatalf("30 refusals from one /64: want 1 event now, got %d", got)
	}
}

// After a failed write nothing counts as written: every console read is
// refused until a write succeeds, and a failed first read rolls its window
// back.
func TestAuditMergedReadIsRefusedWhileTheSinkFails(t *testing.T) {
	_ = auditStdoutForTest(t)
	s := &toggleSink{fail: true}
	l := auditTestLog(16, s)
	auditInstalled.Store(l)
	defer auditInstalled.Store(nil)
	read := func() bool {
		r := httptest.NewRequest("GET", "/_sky/console", nil)
		r.RemoteAddr = "192.0.2.10:1"
		return consoleAudit(r, "console.view", "token-auth", "success", nil)
	}
	for i := 0; i < 5; i++ {
		if read() {
			t.Fatalf("read %d: a read must be refused while the sink fails", i)
		}
	}
	s.set(false)
	if !read() {
		t.Fatal("once the sink writes, the read is allowed")
	}
	if s.writes != 1 {
		t.Fatalf("the first read after the failure is written: %d writes", s.writes)
	}
	if !read() || s.writes != 1 {
		t.Fatalf("a later read in the window is merged: %d writes", s.writes)
	}
}

// Merged counts are written at a graceful shutdown, not lost.
func TestAuditMergedCountsAreFlushedAtShutdown(t *testing.T) {
	resetShutdownHooksForTesting()
	t.Cleanup(resetShutdownHooksForTesting)
	buf := auditStdoutForTest(t)
	for i := 0; i < 4; i++ {
		r := httptest.NewRequest("POST", "/_sky/console/login", nil)
		r.RemoteAddr = "203.0.113.40:1"
		consoleAudit(r, "console.signIn", "", "denied", nil)
	}
	if len(buf.lines()) != 1 {
		t.Fatal("one event before the shutdown")
	}
	shutdownMu.Lock()
	registered := false
	for _, h := range shutdownHooks {
		if h.name == "audit merged events" {
			registered = true
		}
	}
	shutdownMu.Unlock()
	if !registered {
		t.Fatal("the merge maps must register a shutdown hook")
	}
	auditFlushMerged()
	deadline := time.Now().Add(3 * time.Second)
	for time.Now().Before(deadline) && len(buf.lines()) < 2 {
		time.Sleep(20 * time.Millisecond)
	}
	got := buf.lines()
	if len(got) != 2 || auditCountOf(t, got[1]) != 3 {
		t.Fatalf("the shutdown flush writes the 3 merged refusals: %v", got)
	}
}

// An evicted count is written by the merge goroutine, never on the request
// path: admit returns at once while that write is blocked.
func TestAuditEvictionDoesNotRunOnTheRequestPath(t *testing.T) {
	c := newAuditCoalescer(40*time.Millisecond, 1)
	defer c.close()
	release := make(chan struct{})
	flushed := make(chan int, 1)
	blocking := func(n int) {
		<-release
		flushed <- n
	}
	c.admit("a", blocking)
	c.done("a")
	c.admit("a", blocking) // one merged
	done := make(chan struct{})
	go func() {
		c.admit("b", func(int) {}) // evicts "a"
		close(done)
	}()
	select {
	case <-done:
	case <-time.After(500 * time.Millisecond):
		t.Fatal("admit waited for the evicted count's write")
	}
	close(release)
	select {
	case n := <-flushed:
		if n != 1 {
			t.Fatalf("the evicted count is 1, got %d", n)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("the evicted count was never written")
	}
}

// auditFakeClock drives the merge windows in a test (auditClockFn).
type auditFakeClock struct {
	mu sync.Mutex
	t  time.Time
}

func (c *auditFakeClock) now() time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.t
}

func (c *auditFakeClock) add(d time.Duration) {
	c.mu.Lock()
	c.t = c.t.Add(d)
	c.mu.Unlock()
}

func useFakeClock(t *testing.T) *auditFakeClock {
	t.Helper()
	c := &auditFakeClock{t: time.Unix(1_800_000_000, 0)}
	prev := auditClockFn.Load()
	auditClockFn.Store(c.now)
	t.Cleanup(func() { auditClockFn.Store(prev) })
	return c
}

// auditFlushDue writes the merged counts whose window has ended.
func auditFlushDue() {
	signIn, overflow, read, _ := auditMergers()
	signIn.flush(false)
	read.flush(false)
	overflow.flush(false)
}

// consoleRefuse is one refused console sign-in for account from addr (no
// password hashing, so a loop is quick under -race).
func consoleRefuse(account, addr string) {
	r := httptest.NewRequest("POST", "/_sky/console/login", nil)
	r.RemoteAddr = addr + ":4000"
	consoleAudit(r, "console.signIn", account, "denied", nil)
}

func detailOf(m map[string]any, key string) string {
	ds, _ := m["detail"].([]any)
	for _, d := range ds {
		if kv, _ := d.([]any); len(kv) == 2 && kv[0] == key {
			s, _ := kv[1].(string)
			return s
		}
	}
	return ""
}

// One address writes events for a few accounts a window; the refusals for
// further accounts are one event naming how many accounts and refusals, with
// a sample of the accounts.
func TestAuditOneAddressManyActorsIsBounded(t *testing.T) {
	buf := auditStdoutForTest(t)
	clock := useFakeClock(t)
	for i := 0; i < 20; i++ {
		consoleRefuse(fmt.Sprintf("u%d@example.com", i), "192.0.2.77")
	}
	if got := len(buf.lines()); got != auditSignInActorsPerAddress {
		t.Fatalf("20 accounts from one address: want %d events now, got %d", auditSignInActorsPerAddress, got)
	}
	clock.add(61 * time.Second)
	auditFlushDue()
	var multiple map[string]any
	for _, m := range buf.lines() {
		if m["actor"] == "multiple" {
			multiple = m
		}
	}
	if multiple == nil || detailOf(multiple, "count") != "15" || detailOf(multiple, "accounts") != "15" {
		t.Fatalf("the other 15 refusals must be one event with their counts: %v", multiple)
	}
	if n := len(strings.Split(detailOf(multiple, "sample"), ", ")); n != auditOverflowSample {
		t.Fatalf("the sample names %d accounts, want %d", n, auditOverflowSample)
	}
}

// A failed write puts its window and its earlier count back.
func TestAuditUndoPutsTheCountBack(t *testing.T) {
	clock := useFakeClock(t)
	c := newAuditCoalescer(time.Minute, 10)
	defer c.close()
	if w, _ := c.admit("k", func(int) {}); !w {
		t.Fatal("the first event is written")
	}
	c.done("k")
	c.admit("k", func(int) {})
	c.admit("k", func(int) {})
	clock.add(61 * time.Second)
	w, carried := c.admit("k", func(int) {})
	if !w || carried != 2 {
		t.Fatalf("after the window the event carries 2: %v %d", w, carried)
	}
	c.undo("k", carried, func(int) {})
	w, carried = c.admit("k", func(int) {})
	if !w || carried != 2 {
		t.Fatalf("after a failed write the next event carries the 2 again: %v %d", w, carried)
	}
}

// A refusal pushed into the address's merged event brings the count it
// carried: none is lost.
func TestAuditOverflowKeepsTheCarriedCount(t *testing.T) {
	buf := auditStdoutForTest(t)
	clock := useFakeClock(t)
	for i := 0; i < 4; i++ {
		consoleRefuse("a@example.com", "203.0.113.70") // 1 written, 3 merged
	}
	clock.add(61 * time.Second)
	for _, who := range []string{"b", "c", "d", "e", "f"} {
		consoleRefuse(who+"@example.com", "203.0.113.70") // the address's 5 accounts
	}
	consoleRefuse("a@example.com", "203.0.113.70") // carries the 3, over the limit
	clock.add(61 * time.Second)
	auditFlushDue()
	for _, m := range buf.lines() {
		if m["actor"] == "multiple" {
			if detailOf(m, "count") != "4" {
				t.Fatalf("the merged event counts the refusal and the 3 it carried: %v", m)
			}
			return
		}
	}
	t.Fatalf("no merged event: %v", buf.lines())
}

// A key whose last write is not confirmed is not merged: the next event is
// written too.
func TestAuditUnconfirmedWriteIsNotMerged(t *testing.T) {
	_ = useFakeClock(t)
	c := newAuditCoalescer(time.Minute, 10)
	defer c.close()
	c.admit("k", func(int) {})
	if w, _ := c.admit("k", func(int) {}); !w {
		t.Fatal("while the first write is in flight the second is written")
	}
	c.done("k")
	c.done("k")
	if w, _ := c.admit("k", func(int) {}); w {
		t.Fatal("once confirmed, a repeat in the window is merged")
	}
}

// Once shutdown starts, nothing is merged: the shutdown hook writes the
// counts so far, and every later event is written on its own.
func TestAuditNothingIsMergedAfterShutdownStarts(t *testing.T) {
	resetShutdownHooksForTesting()
	t.Cleanup(resetShutdownHooksForTesting)
	buf := auditStdoutForTest(t)
	consoleRefuse("a@example.com", "203.0.113.80")
	consoleRefuse("a@example.com", "203.0.113.80") // merged
	RunShutdownHooks(2 * time.Second)
	for i := 0; i < 3; i++ {
		consoleRefuse("a@example.com", "203.0.113.80")
	}
	got := buf.lines()
	if len(got) != 5 || auditCountOf(t, got[1]) != 1 {
		t.Fatalf("want the first event, the merged one from the hook, then 3 unmerged: %v", got)
	}
	auditFlushMerged() // drainAndRelease's last flush finds nothing left
	if len(buf.lines()) != 5 {
		t.Fatal("the final flush wrote an event twice")
	}
}

// A merged count is written to the log installed when it is written.
func TestAuditMergedCountGoesToTheCurrentLog(t *testing.T) {
	_ = auditStdoutForTest(t)
	clock := useFakeClock(t)
	consoleRefuse("a@example.com", "203.0.113.90")
	consoleRefuse("a@example.com", "203.0.113.90")
	s := &toggleSink{}
	auditInstalled.Store(auditTestLog(16, s))
	defer auditInstalled.Store(nil)
	clock.add(61 * time.Second)
	auditFlushDue()
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.writes != 1 {
		t.Fatalf("the merged count must reach the log installed now: %d writes", s.writes)
	}
}

// A refused Std.Auth sign-in names the account as typed only when it exists;
// any other id is an `unknown:` tag (an HMAC under a key of this process).
func TestAuditRefusedSignInNamesOnlyExistingAccounts(t *testing.T) {
	buf := auditStdoutForTest(t)
	d := auditOpenSqliteFile(t)
	pw := Secret{v: "correct horse battery"}
	mustOk(t, runTaskRes(t, Auth_register(d, "ada@example.com", pw)), "register")
	for _, id := range []string{"ada@example.com", "P@ssw0rd!", "hunter2", "hunter2"} {
		_ = runTaskRes(t, Auth_login(d, id, Secret{v: "wrong password!"}))
	}
	out := buf.b.String()
	for _, secret := range []string{"P@ssw0rd!", "hunter2"} {
		if strings.Contains(out, secret) {
			t.Fatalf("%q reached a written line", secret)
		}
	}
	var actors []string
	for _, m := range buf.lines() {
		if m["action"] == "auth.signIn" {
			actors = append(actors, m["actor"].(string))
		}
	}
	if len(actors) != 4 || actors[0] != "ada@example.com" {
		t.Fatalf("the existing account is named: %v", actors)
	}
	for _, a := range actors[1:] {
		if !strings.HasPrefix(a, "unknown:") || len(a) != len("unknown:")+16 {
			t.Fatalf("an unknown id is a tag: %q", a)
		}
	}
	if actors[2] != actors[3] || actors[1] == actors[2] {
		t.Fatalf("the same id gives the same tag, another id another: %v", actors)
	}
}

// A rotation that fails keeps the file writable: the event is written (over
// the cap), and a later write rotates.
func TestAuditFailedRotationKeepsWriting(t *testing.T) {
	auditResetFiles()
	defer auditResetFiles()
	path := filepath.Join(t.TempDir(), "audit.jsonl")
	s, err := openAuditFileWith(path, nil, 600, 2)
	if err != nil {
		t.Fatal(err)
	}
	prev := auditRename
	auditRename = func(string, string) error { return fmt.Errorf("injected rename failure") }
	write := func(n int) {
		for i := 0; i < n; i++ {
			ev, _ := newAuditEvent("u", "x.write", fmt.Sprintf("t:%d", i), "success", "", "", nil)
			if err := s.write([]auditEvent{ev}); err != nil {
				t.Fatalf("a failed rotation must not refuse the event: %v", err)
			}
		}
	}
	write(10)
	auditRename = prev
	if _, err := os.Stat(path + ".1"); !os.IsNotExist(err) {
		t.Fatal("no rotation happened while renames failed")
	}
	write(1)
	if _, err := os.Stat(path + ".1"); err != nil {
		t.Fatal("a later write rotates")
	}
	if v, err := verifyAuditFile(path, nil); err != nil || !v.ok || v.events != 11 {
		t.Fatalf("the chain verifies: %+v %v", v, err)
	}
}

// Two store logs on one database must agree on retention and key.
func TestAuditStoresOnOneDatabaseMustAgree(t *testing.T) {
	d := auditOpenSqliteFile(t)
	newLog := func() any { return mustOk(t, runTaskRes(t, Audit_newLog(0)), "newLog") }
	mustOk(t, runTaskRes(t, Audit_addStore(newLog(), d, Nothing[any](), 1, 30)), "first store")
	mustOk(t, runTaskRes(t, Audit_addStore(newLog(), d, Nothing[any](), 1, 30)), "same settings")
	for name, task := range map[string]any{
		"another retention": Audit_addStore(newLog(), d, Nothing[any](), 2, 0),
		"another key":       Audit_addStore(newLog(), d, Just[any](Secret{v: strings.Repeat("k", 32)}), 1, 30),
	} {
		_, _, errVal := anyResultView(runTaskRes(t, task))
		if f, ok := DomainOf(errVal); !ok || f.Code != "InvalidSetting" {
			t.Fatalf("%s must be refused with InvalidSetting, got %v", name, errVal)
		}
	}
}

// withRetention and withRotation refuse 0 and negatives: the runtime's own
// "not set" values cannot be passed from Sky.
func TestAuditZeroAndNegativeBoundsAreRefused(t *testing.T) {
	d := auditOpenSqliteFile(t)
	newLog := func() any { return mustOk(t, runTaskRes(t, Audit_newLog(0)), "newLog") }
	dir := t.TempDir()
	cases := map[string]any{
		"withRetention 0":    Audit_addStore(newLog(), d, Nothing[any](), 1, 0),
		"withRetention -1":   Audit_addStore(newLog(), d, Nothing[any](), 1, -1),
		"withRetention -2":   Audit_addStore(newLog(), d, Nothing[any](), 1, -2),
		"withRotation 0 5":   Audit_addFile(newLog(), filepath.Join(dir, "a"), Nothing[any](), true, 0, 5),
		"withRotation -1 5":  Audit_addFile(newLog(), filepath.Join(dir, "b"), Nothing[any](), true, -1, 5),
		"withRotation 64 0":  Audit_addFile(newLog(), filepath.Join(dir, "c"), Nothing[any](), true, 64, 0),
		"withRotation 64 -1": Audit_addFile(newLog(), filepath.Join(dir, "d"), Nothing[any](), true, 64, -1),
	}
	for name, task := range cases {
		tag, _, errVal := anyResultView(runTaskRes(t, task))
		if tag == 0 {
			t.Fatalf("%s must be refused", name)
		}
		if f, ok := DomainOf(errVal); !ok || f.Code != "InvalidSetting" {
			t.Fatalf("%s: want InvalidSetting, got %v", name, errVal)
		}
	}
	if tag, _, _ := anyResultView(runTaskRes(t, Audit_addStore(newLog(), d, Nothing[any](), 0, 0))); tag != 0 {
		t.Fatal("a store with no retention set opens (400 days)")
	}
	if tag, _, _ := anyResultView(runTaskRes(t, Audit_addFile(newLog(), filepath.Join(dir, "e"), Nothing[any](), false, 0, 0))); tag != 0 {
		t.Fatal("a file with no rotation set opens (64 MB, 5 files)")
	}
}

// A SKY_AUDIT_PATH that cannot be opened is one broken log for a while (no
// new log and writer per event), then opening is tried again.
func TestAuditBrokenPathIsCached(t *testing.T) {
	auditInstalled.Store(nil)
	auditResetDefaultLog()
	t.Cleanup(auditResetDefaultLog)
	t.Setenv("SKY_AUDIT_PATH", "/dev/null/not-a-dir/audit.jsonl")
	a, b := auditDefault(), auditDefault()
	if a != b {
		t.Fatal("a broken path must give one cached log")
	}
	r := httptest.NewRequest("GET", "/_sky/console", nil)
	if consoleAudit(r, "console.signOut", "token-auth", "success", nil) {
		t.Fatal("an event that cannot reach the file must fail its action")
	}
}

// An entry with a write in flight is never evicted, and an undo whose entry
// is gone puts its count back in a new one.
func TestAuditInFlightEntriesKeepTheirCount(t *testing.T) {
	clock := useFakeClock(t)
	c := newAuditCoalescer(time.Minute, 1)
	defer c.close()
	c.admit("a", func(int) {}) // in flight
	c.admit("b", func(int) {}) // over the cap: "a" must stay
	if _, ok := c.m["a"]; !ok {
		t.Fatal("an entry with a write in flight was evicted")
	}
	got := make(chan int, 1)
	c.undo("gone", 3, func(n int) { got <- n })
	clock.add(61 * time.Second)
	c.flush(false)
	select {
	case n := <-got:
		if n != 3 {
			t.Fatalf("the undone count is 3, got %d", n)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("an undo with no entry lost its count")
	}
}

// blockingSink holds every write until released.
type blockingSink struct{ release chan struct{} }

func (b blockingSink) describe() string { return "blocking" }
func (b blockingSink) write([]auditEvent) error {
	<-b.release
	return nil
}

// The shutdown flush waits at most its budget for a stalled sink.
func TestAuditShutdownFlushIsBounded(t *testing.T) {
	_ = auditStdoutForTest(t)
	consoleRefuse("a@example.com", "203.0.113.11")
	consoleRefuse("a@example.com", "203.0.113.11") // merged
	release := make(chan struct{})
	defer close(release)
	auditInstalled.Store(auditTestLog(16, blockingSink{release: release}))
	defer auditInstalled.Store(nil)
	start := time.Now()
	if auditFlushMergedWithin(200 * time.Millisecond) {
		t.Fatal("a stalled sink cannot have written the count")
	}
	if d := time.Since(start); d > 2*time.Second {
		t.Fatalf("the shutdown flush waited %v for a stalled sink", d)
	}
}

// A merged event whose write fails is put back and tried again on a later
// tick.
func TestAuditFailedMergedWriteIsRetried(t *testing.T) {
	_ = auditStdoutForTest(t)
	clock := useFakeClock(t)
	consoleRefuse("a@example.com", "203.0.113.12")
	consoleRefuse("a@example.com", "203.0.113.12") // merged
	s := &toggleSink{fail: true}
	auditInstalled.Store(auditTestLog(16, s))
	defer auditInstalled.Store(nil)
	clock.add(61 * time.Second)
	auditFlushDue() // fails, put back
	s.set(false)
	clock.add(61 * time.Second)
	auditFlushDue() // retried
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.writes != 1 {
		t.Fatalf("the merged count must be written on a retry: %d writes", s.writes)
	}
}

// A rename that keeps failing never makes a retry delete another kept file.
func TestAuditRotationRetryDeletesNoKeptFile(t *testing.T) {
	auditResetFiles()
	defer auditResetFiles()
	path := filepath.Join(t.TempDir(), "audit.jsonl")
	s, err := openAuditFileWith(path, nil, 400, 2)
	if err != nil {
		t.Fatal(err)
	}
	write := func(n int) {
		for i := 0; i < n; i++ {
			ev, _ := newAuditEvent("u", "x.write", fmt.Sprintf("t:%d", i), "success", "", "", nil)
			if err := s.write([]auditEvent{ev}); err != nil {
				t.Fatal(err)
			}
		}
	}
	write(12) // path, path.1, path.2 exist
	oldest, err := os.ReadFile(path + ".2")
	if err != nil {
		t.Fatalf("set-up: %v", err)
	}
	prev := auditRename
	defer func() { auditRename = prev }()
	auditRename = func(from, to string) error {
		if strings.HasSuffix(from, ".1") {
			return fmt.Errorf("injected: path.1 cannot move")
		}
		return prev(from, to)
	}
	write(10)
	now, err := os.ReadFile(path + ".2")
	if err != nil || !bytes.Equal(now, oldest) {
		t.Fatal("a failing rotation deleted or changed a kept file")
	}
}

// SKY_AUDIT_MAX_MB and SKY_AUDIT_KEEP have the bounds withRotation has; out
// of range is an InvalidSetting naming the variable.
func TestAuditRotationVariablesAreBounded(t *testing.T) {
	newLog := func() any { return mustOk(t, runTaskRes(t, Audit_newLog(0)), "newLog") }
	for name, v := range map[string]string{"SKY_AUDIT_MAX_MB": "2000000", "SKY_AUDIT_KEEP": "0"} {
		t.Run(name, func(t *testing.T) {
			t.Setenv(name, v)
			res := runTaskRes(t, Audit_addFile(newLog(), filepath.Join(t.TempDir(), "a"), Nothing[any](), false, 0, 0))
			_, _, errVal := anyResultView(res)
			f, ok := DomainOf(errVal)
			if !ok || f.Code != "InvalidSetting" || !strings.Contains(fmt.Sprintf("%v", errVal), name) {
				t.Fatalf("want InvalidSetting naming %s, got %v", name, errVal)
			}
		})
	}
}

// During shutdown a merged write that fails is logged as not written at
// once, never put back for a tick that will not come.
func TestAuditFailedMergedWriteAtShutdownIsLogged(t *testing.T) {
	resetShutdownHooksForTesting()
	t.Cleanup(resetShutdownHooksForTesting)
	_ = auditStdoutForTest(t)
	consoleRefuse("a@example.com", "203.0.113.50")
	consoleRefuse("a@example.com", "203.0.113.50") // merged
	auditInstalled.Store(auditTestLog(16, &toggleSink{fail: true}))
	defer auditInstalled.Store(nil)
	before := auditMergedLostTotal.Load()
	RunShutdownHooks(2 * time.Second)
	if auditMergedLostTotal.Load() != before+1 {
		t.Fatal("the merged count that failed at shutdown must be logged as not written")
	}
	if n := len(auditPendingCounts()); n != 0 {
		t.Fatalf("nothing may be put back during shutdown: %d pending", n)
	}
}

// A merged write that keeps failing reaches the retry limit and is logged,
// even while new refusals replace the key's flush.
func TestAuditPersistentMergedFailureIsLogged(t *testing.T) {
	_ = auditStdoutForTest(t)
	clock := useFakeClock(t)
	consoleRefuse("a@example.com", "203.0.113.51")
	consoleRefuse("a@example.com", "203.0.113.51") // merged
	auditInstalled.Store(auditTestLog(16, &toggleSink{fail: true}))
	defer auditInstalled.Store(nil)
	before := auditMergedLostTotal.Load()
	for i := 0; i < 8 && auditMergedLostTotal.Load() == before; i++ {
		clock.add(61 * time.Second)
		auditFlushDue()
		consoleRefuse("a@example.com", "203.0.113.51") // replaces the flush
	}
	if auditMergedLostTotal.Load() == before {
		t.Fatal("a merged write that keeps failing must reach the retry limit and be logged")
	}
}

// A rotation that failed part way (4->5 and 3->4 done, 2->3 refused) leaves
// a gap; the retry fills it from below and never renames onto a kept file.
func TestAuditRotationFillsAGapFromBelow(t *testing.T) {
	auditResetFiles()
	defer auditResetFiles()
	path := filepath.Join(t.TempDir(), "audit.jsonl")
	s, err := openAuditFileWith(path, nil, 400, 5)
	if err != nil {
		t.Fatal(err)
	}
	write := func(n int) {
		for i := 0; i < n; i++ {
			ev, _ := newAuditEvent("u", "x.write", fmt.Sprintf("t:%d", i), "success", "", "", nil)
			if err := s.write([]auditEvent{ev}); err != nil {
				t.Fatal(err)
			}
		}
	}
	for i := 1; i <= 5; i++ {
		write(3)
		if _, err := os.Stat(fmt.Sprintf("%s.%d", path, 5)); err == nil {
			break
		}
	}
	write(30)
	if _, err := os.Stat(path + ".5"); err != nil {
		t.Fatalf("set-up: five rotated files expected: %v", err)
	}
	old3, _ := os.ReadFile(path + ".3")
	old4, _ := os.ReadFile(path + ".4")
	prev := auditRename
	defer func() { auditRename = prev }()
	auditRename = func(from, to string) error {
		if strings.HasSuffix(from, ".2") {
			return fmt.Errorf("injected: path.2 cannot move")
		}
		return prev(from, to)
	}
	write(3) // 4->5 and 3->4 move, 2->3 fails: path.3 is the gap
	if b, _ := os.ReadFile(path + ".5"); !bytes.Equal(b, old4) {
		t.Fatal("set-up: old4 should now be path.5")
	}
	auditRename = prev
	write(1) // the retry must fill path.3 from below (one event: one rotation)
	if b, _ := os.ReadFile(path + ".5"); !bytes.Equal(b, old4) {
		t.Fatal("the retry renamed onto a kept file: old4 was lost")
	}
	if b, _ := os.ReadFile(path + ".4"); !bytes.Equal(b, old3) {
		t.Fatal("the retry renamed onto a kept file: old3 was lost")
	}
	files := auditRotatedFiles(path)
	if len(files) != 6 {
		t.Fatalf("every kept file is listed, gaps or not: %v", files)
	}
}

// authRefuse is one refused Std.Auth sign-in as auditAround sees it: the
// account (as typed), whether it exists, its failures in the limit window
// (Std.Auth's own count) and the client address. No password hashing.
func authRefuse(account string, exists bool, failures int, source string) {
	auditAround(nil, "auth.signIn", func() any { return authInvalidCredentials() }, func(any) auditFields {
		return auditFields{actor: account, outcome: "denied", source: source, exists: exists, failures: failures}
	})
}

// namedIn reports whether an event names actor, and its total count.
func namedIn(t *testing.T, buf *syncBuf, actor string) (bool, int) {
	t.Helper()
	found, total := false, 0
	for _, m := range buf.lines() {
		if m["actor"] == actor {
			found = true
			total += auditCountOf(t, m)
		}
	}
	return found, total
}

// 256 decoys refused 6 times each from one address, then the targeted
// account: Std.Auth's count names it, with no table or cap to fill.
func TestAuditStdAuthNamesTheTargetPastManyDecoys(t *testing.T) {
	buf := auditStdoutForTest(t)
	clock := useFakeClock(t)
	for d := 0; d < 256; d++ {
		for f := 1; f <= 6; f++ {
			authRefuse(fmt.Sprintf("decoy%d@example.com", d), true, f, "198.51.100.40")
		}
	}
	for f := 1; f <= 6; f++ {
		authRefuse("target@example.com", true, f, "198.51.100.40")
	}
	clock.add(61 * time.Second)
	auditFlushDue()
	if found, _ := namedIn(t, buf, "target@example.com"); !found {
		t.Fatal("the attacked account must be named past 256 decoys")
	}
}

// The targeted account refused from 70 rotating addresses (each also full of
// decoys): its count is per account, not per address, so it is named.
func TestAuditStdAuthNamesTheTargetAcrossManyAddresses(t *testing.T) {
	buf := auditStdoutForTest(t)
	clock := useFakeClock(t)
	for a := 0; a < 70; a++ {
		addr := fmt.Sprintf("2001:db8:%x::1", a+1)
		for d := 0; d < 6; d++ {
			authRefuse(fmt.Sprintf("d%d-%d@example.com", a, d), true, 1, addr)
		}
		authRefuse("target@example.com", true, a+1, addr)
	}
	clock.add(61 * time.Second)
	auditFlushDue()
	found, n := namedIn(t, buf, "target@example.com")
	if !found || n < 70-auditNamedFailures {
		t.Fatalf("the attacked account must be named with its refusals past the threshold: %v %d", found, n)
	}
}

// A named refusal for an id that matches no account is still its tag, never
// the typed text.
func TestAuditNamedUnknownIdIsTagged(t *testing.T) {
	buf := auditStdoutForTest(t)
	for f := 1; f <= 8; f++ {
		auditAround(nil, "auth.signIn", func() any { return authInvalidCredentials() }, func(any) auditFields {
			return auditFields{actor: "P@ssw0rd!", outcome: "denied", source: "192.0.2.9", exists: false, failures: f}
		})
	}
	if strings.Contains(buf.b.String(), "P@ssw0rd!") {
		t.Fatal("the typed text of an unknown id reached a written line")
	}
	if found, _ := namedIn(t, buf, auditLoginActor("P@ssw0rd!", false)); !found {
		t.Fatal("the unknown id is named by its tag")
	}
}

// End to end through Std.Auth: an existing account refused past the
// threshold is named; the count comes from the limit check.
func TestAuditStdAuthCountReachesTheEvent(t *testing.T) {
	buf := auditStdoutForTest(t)
	d := auditOpenSqliteFile(t)
	pw := Secret{v: "correct horse battery"}
	mustOk(t, runTaskRes(t, Auth_register(d, "ada@example.com", pw)), "register")
	for i := 0; i < 7; i++ {
		_ = runTaskRes(t, AuthK_loginWith(d, "ada@example.com", Secret{v: "wrong password!"}, "192.0.2.60", 100, 900))
	}
	auditFlushMerged()
	named := false
	for _, m := range buf.lines() {
		if m["action"] == "auth.signIn" && m["actor"] == "ada@example.com" && m["source"] == "192.0.2.60" {
			named = true
		}
	}
	if !named {
		t.Fatal("the refusals of an existing account must be named")
	}
	if found, _ := namedIn(t, buf, "multiple"); found {
		t.Fatal("an account past the threshold is never part of multiple")
	}
}

// A retry whose new entry the full map drops at once reports false (the
// caller logs the count), never a nil dereference.
func TestAuditRetryOnAFullMapDoesNotPanic(t *testing.T) {
	c := newAuditCoalescer(time.Minute, 1)
	defer c.close()
	c.admit("busy", func(int) {}) // a write in flight: never evicted
	if c.retryFailed("new", 3, func(int) {}) {
		t.Fatal("a retry with no room must report false so the count is logged")
	}
}

// A path with glob characters lists its rotated files.
func TestAuditRotatedFilesWithGlobCharacters(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "a[1]*?")
	if err := os.MkdirAll(dir, 0o700); err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(dir, "audit[x].jsonl")
	for _, p := range []string{path, path + ".1", path + ".2", path + ".tmp"} {
		if err := os.WriteFile(p, []byte{}, 0o600); err != nil {
			t.Fatal(err)
		}
	}
	got := auditRotatedFiles(path)
	want := []string{path + ".2", path + ".1", path}
	if strings.Join(got, "|") != strings.Join(want, "|") {
		t.Fatalf("rotated files: %v, want %v", got, want)
	}
}

// Every spelling of one email (case, spaces) that Std.Auth's limit counts as
// one account is one named key and, when it names no account, one tag.
func TestAuditEmailSpellingsShareOneKeyAndTag(t *testing.T) {
	buf := auditStdoutForTest(t)
	clock := useFakeClock(t)
	if auditLoginActor("T@X.COM", false) != auditLoginActor(" t@x.com", false) ||
		auditLoginActor(" t@x.com", false) != auditLoginActor("t@x.com", false) {
		t.Fatal("the spellings of one email must give one tag")
	}
	authRefuse("T@X.COM", false, 6, "192.0.2.70")
	authRefuse(" t@x.com", false, 7, "192.0.2.70")
	authRefuse("t@x.com", false, 8, "192.0.2.70")
	clock.add(61 * time.Second)
	auditFlushDue()
	tag := auditLoginActor("t@x.com", false)
	events, total := 0, 0
	for _, m := range buf.lines() {
		if m["action"] == "auth.signIn" {
			events++
			if m["actor"] != tag {
				t.Fatalf("a spelling was written under another name: %v", m["actor"])
			}
			total += auditCountOf(t, m)
		}
	}
	if events != 2 || total != 3 {
		t.Fatalf("three spellings on one named key: want 1 written + 1 merged event for 3 refusals, got %d events, %d refusals", events, total)
	}
}

// A named account refused from rotating addresses: the merged event lists
// the distinct addresses (up to 10) and counts the rest.
func TestAuditNamedEventListsItsSources(t *testing.T) {
	buf := auditStdoutForTest(t)
	clock := useFakeClock(t)
	for a := 0; a < 13; a++ {
		authRefuse("ada@example.com", true, 6+a, fmt.Sprintf("2001:db8:%x::1", a+1))
	}
	clock.add(61 * time.Second)
	auditFlushDue()
	for _, m := range buf.lines() {
		if m["actor"] != "ada@example.com" || detailOf(m, "merged") != "true" {
			continue
		}
		srcs := strings.Split(detailOf(m, "sources"), ", ")
		if len(srcs) != auditMergedSources || detailOf(m, "other_sources") != "2" {
			t.Fatalf("12 merged refusals from 12 addresses: want 10 sources and 2 others, got %v / %q",
				srcs, detailOf(m, "other_sources"))
		}
		return
	}
	t.Fatal("no merged named event")
}
