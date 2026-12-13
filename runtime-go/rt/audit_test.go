//go:build !js

package rt

import (
	"database/sql"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

// auditTestLog builds a started log over the given sinks.
func auditTestLog(queue int, sinks ...auditSink) *auditLog {
	l := newAuditLog(queue)
	l.sinks = sinks
	return l
}

func auditRecordN(t *testing.T, l *auditLog, n int) {
	t.Helper()
	for i := 0; i < n; i++ {
		ev, e := newAuditEvent("alice", "doc.update", "doc:"+string(rune('a'+i)), "success", "203.0.113.9", "req-1",
			[][2]string{{"field", "title"}})
		if e != nil {
			t.Fatalf("event: %v", e)
		}
		if e := l.record(ev); e != nil {
			t.Fatalf("record %d: %v", i, e)
		}
	}
}

func auditOpenSqliteFile(t *testing.T) *SkyDb {
	t.Helper()
	conn, err := sql.Open("sqlite", filepath.Join(t.TempDir(), "audit.db")+"?_pragma=busy_timeout(5000)&_pragma=journal_mode(WAL)")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { conn.Close() })
	return &SkyDb{conn: conn, driver: "sqlite"}
}

func auditResetFiles() {
	// The default log's file is among them: forget it as well.
	auditResetDefaultLog()
	auditFiles.mu.Lock()
	for k, s := range auditFiles.m {
		if s.f != nil {
			s.f.Close()
		}
		delete(auditFiles.m, k)
	}
	auditFiles.mu.Unlock()
}

// A changed, removed or reordered event breaks the chain, and the check
// names the first event that does not verify (JSON Lines sink).
func TestAuditFileChainBreakIsDetected(t *testing.T) {
	defer auditResetFiles()
	path := filepath.Join(t.TempDir(), "audit.jsonl")
	s, err := openAuditFile(path, nil)
	if err != nil {
		t.Fatal(err)
	}
	auditRecordN(t, auditTestLog(8, s), 5)
	v, err := verifyAuditFile(path, nil)
	if err != nil || !v.ok || v.events != 5 {
		t.Fatalf("an untouched file must verify with 5 events: %+v %v", v, err)
	}
	raw, _ := os.ReadFile(path)
	lines := strings.Split(strings.TrimRight(string(raw), "\n"), "\n")

	write := func(ls []string) {
		if err := os.WriteFile(path, []byte(strings.Join(ls, "\n")+"\n"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	// 1. A changed field in event 3.
	changed := append([]string(nil), lines...)
	changed[2] = strings.Replace(changed[2], `"actor":"alice"`, `"actor":"mallory"`, 1)
	write(changed)
	if v, _ := verifyAuditFile(path, nil); v.ok || v.atSeq != 3 || !strings.Contains(v.reason, "changed") {
		t.Fatalf("a changed event 3 must break the chain at 3: %+v", v)
	}
	// 2. Event 2 removed.
	write(append(append([]string(nil), lines[:1]...), lines[2:]...))
	if v, _ := verifyAuditFile(path, nil); v.ok || v.atSeq != 2 {
		t.Fatalf("a removed event 2 must break the chain at 2: %+v", v)
	}
	// 3. Events 4 and 5 swapped.
	swapped := append([]string(nil), lines...)
	swapped[3], swapped[4] = swapped[4], swapped[3]
	write(swapped)
	if v, _ := verifyAuditFile(path, nil); v.ok || v.atSeq != 4 {
		t.Fatalf("swapped events must break the chain at 4: %+v", v)
	}
	// 4. The last event removed is NOT detectable from the file alone; the
	// head hash a reader kept is what shows it.
	write(lines[:4])
	if v, _ := verifyAuditFile(path, nil); !v.ok || v.events != 4 {
		t.Fatalf("a cut tail still verifies, with fewer events: %+v", v)
	}
}

// With a key, rewriting the whole chain without the key is detected too.
func TestAuditKeyedChainRefusesARecomputedChain(t *testing.T) {
	defer auditResetFiles()
	dir := t.TempDir()
	key := []byte(strings.Repeat("k", 32))
	path := filepath.Join(dir, "keyed.jsonl")
	s, err := openAuditFile(path, key)
	if err != nil {
		t.Fatal(err)
	}
	auditRecordN(t, auditTestLog(8, s), 3)
	if v, _ := verifyAuditFile(path, key); !v.ok || v.events != 3 {
		t.Fatalf("keyed chain must verify with its key: %+v", v)
	}
	if v, _ := verifyAuditFile(path, nil); v.ok || v.atSeq != 1 {
		t.Fatalf("a keyed chain must not verify as a plain SHA-256 chain: %+v", v)
	}
	if v, _ := verifyAuditFile(path, []byte(strings.Repeat("x", 32))); v.ok {
		t.Fatalf("a keyed chain must not verify under another key: %+v", v)
	}
}

// The same checks on the store sink (SQLite).
func TestAuditStoreChainBreakIsDetected(t *testing.T) {
	d := auditOpenSqliteFile(t)
	auditRecordN(t, auditTestLog(8, &auditStoreSink{db: d}), 5)
	v, err := verifyAuditStore(d, nil)
	if err != nil || !v.ok || v.events != 5 {
		t.Fatalf("an untouched table must verify with 5 events: %+v %v", v, err)
	}
	if _, err := d.conn.Exec(`UPDATE sky_audit_events SET outcome = 'failure' WHERE seq = 3`); err != nil {
		t.Fatal(err)
	}
	if v, _ := verifyAuditStore(d, nil); v.ok || v.atSeq != 3 {
		t.Fatalf("a changed row 3 must break the chain at 3: %+v", v)
	}
	if _, err := d.conn.Exec(`UPDATE sky_audit_events SET outcome = 'success' WHERE seq = 3`); err != nil {
		t.Fatal(err)
	}
	if v, _ := verifyAuditStore(d, nil); !v.ok {
		t.Fatalf("the restored row must verify again: %+v", v)
	}
	if _, err := d.conn.Exec(`DELETE FROM sky_audit_events WHERE seq = 2`); err != nil {
		t.Fatal(err)
	}
	if v, _ := verifyAuditStore(d, nil); v.ok || v.atSeq != 2 {
		t.Fatalf("a deleted row 2 must break the chain at 2: %+v", v)
	}
}

// A torn last line (a write that never finished, so never acknowledged) is
// cut back when the file is opened, and the chain continues after it.
func TestAuditFileTornTailIsCutBack(t *testing.T) {
	defer auditResetFiles()
	path := filepath.Join(t.TempDir(), "torn.jsonl")
	s, err := openAuditFile(path, nil)
	if err != nil {
		t.Fatal(err)
	}
	auditRecordN(t, auditTestLog(8, s), 2)
	auditResetFiles()
	f, _ := os.OpenFile(path, os.O_APPEND|os.O_WRONLY, 0o600)
	f.WriteString(`{"seq":3,"time":1,"act`)
	f.Close()
	s2, err := openAuditFile(path, nil)
	if err != nil {
		t.Fatal(err)
	}
	auditRecordN(t, auditTestLog(8, s2), 1)
	if v, _ := verifyAuditFile(path, nil); !v.ok || v.events != 3 {
		t.Fatalf("after the cut the chain must continue at 3: %+v", v)
	}
}

// slowSink delays every write, so the queue fills.
type slowSink struct {
	inner auditSink
	delay time.Duration
}

func (s slowSink) describe() string { return "slow " + s.inner.describe() }
func (s slowSink) write(evs []auditEvent) error {
	time.Sleep(s.delay)
	return s.inner.write(evs)
}

// The load test: many writers against a slow sink and a small queue. Every
// record either is written (and verifies in order in both sinks) or fails
// with the Backpressure domain failure. No event is lost: the number of Ok
// answers equals the number of events in each sink.
func TestAuditNoEventLostUnderBackpressure(t *testing.T) {
	defer auditResetFiles()
	path := filepath.Join(t.TempDir(), "load.jsonl")
	fs, err := openAuditFile(path, nil)
	if err != nil {
		t.Fatal(err)
	}
	d := auditOpenSqliteFile(t)
	l := auditTestLog(4, slowSink{inner: fs, delay: 2 * time.Millisecond}, &auditStoreSink{db: d})
	if err := l.setPressure("load.*", auditPressure{failAfter: time.Millisecond}); err != nil {
		t.Fatal(err)
	}
	const writers, each = 32, 40
	var ok, refused, other atomic.Int64
	var wg sync.WaitGroup
	for w := 0; w < writers; w++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for i := 0; i < each; i++ {
				ev, _ := newAuditEvent("load", "load.write", "t", "success", "", "", nil)
				switch e := l.record(ev); {
				case e == nil:
					ok.Add(1)
				default:
					if f, isDomain := DomainOf(e); isDomain && f.Domain == "audit" && f.Code == "Backpressure" {
						refused.Add(1)
					} else {
						other.Add(1)
					}
				}
			}
		}()
	}
	wg.Wait()
	if other.Load() != 0 {
		t.Fatalf("%d records failed with something other than back-pressure", other.Load())
	}
	if refused.Load() == 0 {
		t.Fatalf("the load must reach back-pressure (queue 4, slow sink); ok=%d", ok.Load())
	}
	if ok.Load()+refused.Load() != writers*each {
		t.Fatalf("every record must answer: ok=%d refused=%d", ok.Load(), refused.Load())
	}
	vf, _ := verifyAuditFile(path, nil)
	vs, _ := verifyAuditStore(d, nil)
	if !vf.ok || vf.events != ok.Load() {
		t.Fatalf("file: %d acknowledged events, chain %+v", ok.Load(), vf)
	}
	if !vs.ok || vs.events != ok.Load() {
		t.Fatalf("store: %d acknowledged events, chain %+v", ok.Load(), vs)
	}

	// The same load with Wait: nothing is refused and every event is written.
	if err := l.setPressure("load.*", auditPressure{wait: true}); err != nil {
		t.Fatal(err)
	}
	before := ok.Load()
	var waited atomic.Int64
	for w := 0; w < writers; w++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for i := 0; i < each/4; i++ {
				ev, _ := newAuditEvent("load", "load.write", "t", "success", "", "", nil)
				if e := l.record(ev); e != nil {
					t.Errorf("Wait must not refuse: %v", e)
					return
				}
				waited.Add(1)
			}
		}()
	}
	wg.Wait()
	want := before + waited.Load()
	if vf, _ := verifyAuditFile(path, nil); !vf.ok || vf.events != want {
		t.Fatalf("file after Wait: want %d, chain %+v", want, vf)
	}
	if vs, _ := verifyAuditStore(d, nil); !vs.ok || vs.events != want {
		t.Fatalf("store after Wait: want %d, chain %+v", want, vs)
	}
}

// Two writers on one SQLite file (two replicas) keep one chain.
func TestAuditStoreTwoWritersKeepOneChain(t *testing.T) {
	dir := t.TempDir()
	open := func() *SkyDb {
		conn, err := sql.Open("sqlite", filepath.Join(dir, "shared.db")+"?_pragma=busy_timeout(5000)&_pragma=journal_mode(WAL)")
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { conn.Close() })
		return &SkyDb{conn: conn, driver: "sqlite"}
	}
	a, b := open(), open()
	la, lb := auditTestLog(16, &auditStoreSink{db: a}), auditTestLog(16, &auditStoreSink{db: b})
	var wg sync.WaitGroup
	for _, l := range []*auditLog{la, lb} {
		for w := 0; w < 4; w++ {
			wg.Add(1)
			go func(l *auditLog) {
				defer wg.Done()
				for i := 0; i < 25; i++ {
					ev, _ := newAuditEvent("r", "replica.write", "t", "success", "", "", nil)
					if e := l.record(ev); e != nil {
						t.Errorf("record: %v", e)
						return
					}
				}
			}(l)
		}
	}
	wg.Wait()
	if v, err := verifyAuditStore(a, nil); err != nil || !v.ok || v.events != 200 {
		t.Fatalf("two writers must keep one chain of 200: %+v %v", v, err)
	}
}

// A sink that fails fails the record: the action does not go ahead.
type failSink struct{}

func (failSink) describe() string         { return "fail" }
func (failSink) write([]auditEvent) error { return errors.New("disk full") }

func TestAuditSinkFailureFailsTheRecord(t *testing.T) {
	l := auditTestLog(4, failSink{})
	ev, _ := newAuditEvent("a", "x", "t", "success", "", "", nil)
	e := l.record(ev)
	f, ok := DomainOf(e)
	if !ok || f.Code != "SinkFailed" {
		t.Fatalf("a failed sink must answer SinkFailed, got %v", e)
	}
}

func TestAuditEventChecks(t *testing.T) {
	if _, e := newAuditEvent("", "x", "", "success", "", "", nil); e == nil {
		t.Fatal("an empty actor must be refused")
	}
	if _, e := newAuditEvent("a", " ", "", "success", "", "", nil); e == nil {
		t.Fatal("an empty action must be refused")
	}
	if _, e := newAuditEvent("a", "x", strings.Repeat("t", auditMaxField+1), "success", "", "", nil); e == nil {
		t.Fatal("an over-long target must be refused, not cut")
	}
	ev, e := newAuditEvent("a\xff", "x", "", "success", "", "", [][2]string{{"b", "2"}, {"a", "1"}, {"b", "3"}})
	if e != nil {
		t.Fatal(e)
	}
	if ev.Actor != "a�" {
		t.Fatalf("invalid UTF-8 must be made valid before hashing, got %q", ev.Actor)
	}
	if len(ev.Detail) != 2 || ev.Detail[0] != [2]string{"a", "1"} || ev.Detail[1] != [2]string{"b", "3"} {
		t.Fatalf("detail must be one entry per key, sorted, the last one winning: %v", ev.Detail)
	}
}

func TestAuditPressureLookup(t *testing.T) {
	l := newAuditLog(1)
	_ = l.setPressure("auth.*", auditPressure{wait: true})
	_ = l.setPressure("auth.signIn", auditPressure{failAfter: time.Second})
	_ = l.setPressure("*", auditPressure{failAfter: 7 * time.Millisecond})
	if p := l.pressureFor("auth.signIn"); p.wait || p.failAfter != time.Second {
		t.Fatalf("exact name wins: %+v", p)
	}
	if p := l.pressureFor("auth.signOut"); !p.wait {
		t.Fatalf("prefix applies: %+v", p)
	}
	if p := l.pressureFor("doc.edit"); p.failAfter != 7*time.Millisecond {
		t.Fatalf("default applies: %+v", p)
	}
	if err := l.setPressure("a*b", auditPressure{}); err == nil {
		t.Fatal("a pattern with a * inside must be refused")
	}
}

// A file removed or rotated away while the process holds it is opened again
// at its path, so no event goes to a file no reader sees. The new file
// continues the chain, so path.1 and path verify as one chain (v0.34.2).
func TestAuditFileRemovedIsReopened(t *testing.T) {
	defer auditResetFiles()
	path := filepath.Join(t.TempDir(), "rot.jsonl")
	s, err := openAuditFile(path, nil)
	if err != nil {
		t.Fatal(err)
	}
	l := auditTestLog(8, s)
	auditRecordN(t, l, 2)
	if err := os.Rename(path, path+".1"); err != nil {
		t.Fatal(err)
	}
	auditRecordN(t, l, 3)
	if v, _ := verifyAuditFile(path, nil); !v.ok || v.events != 5 {
		t.Fatalf("the new file must continue the chain with the 3 later events: %+v", v)
	}
	if v, _ := verifyAuditFile(path+".1", nil); !v.ok || v.events != 2 {
		t.Fatalf("the rotated file keeps its 2 events: %+v", v)
	}
}
