//go:build !js

package rt

// The audit stdout sink and the structured log share one line lock
// (log_out.go). v0.34.1 (#432) removed a deadlock between the log path and
// the telemetry persistence lock: the PostgreSQL TLS report logs from the
// connection hook while persistence opens its pool. The line lock is a leaf
// (held only around the raw write, never while another lock is taken, never
// across a DB call or a channel send), so logging and auditing from that hook,
// with both paths busy, must not stall start-up.

import (
	"bytes"
	"sync"
	"testing"
	"time"

	"sky-app/rt/dbshare"
	"sky-app/rt/telemetry"
)

func TestAuditAndLogFromTheConnectionHookDoNotDeadlockStartup(t *testing.T) {
	_ = auditStdoutForTest(t)
	auditStdout = &syncBuf{}
	s := telemetry.NewStore()
	prev := dbshare.PrepareDSN
	dbshare.PrepareDSN = func(driver, dsn string) (string, error) {
		logStructured("info", "data.tls", "event", "data.tls.report", "host", "127.0.0.1:1")
		s.AppendLog(telemetry.LogEntry{Level: "info", Message: "logged while the pool opens"})
		ev, _ := newAuditEvent("app", "data.tls.report", "127.0.0.1:1", "success", "", "", nil)
		if e := auditLogFor(nil).record(ev); e != nil {
			t.Errorf("the audit event from the hook: %v", e)
		}
		return dsn, nil
	}
	t.Cleanup(func() { dbshare.PrepareDSN = prev })

	// Keep both paths busy while persistence opens.
	stop := make(chan struct{})
	var wg sync.WaitGroup
	for i := 0; i < 4; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for {
				select {
				case <-stop:
					return
				default:
				}
				logStructured("info", "load", "event", "load.tick")
				ev, _ := newAuditEvent("app", "load.tick", "t", "success", "", "", nil)
				_ = auditLogFor(nil).record(ev)
			}
		}()
	}
	done := make(chan error, 1)
	dsn := "postgres://u:p@127.0.0.1:1/x?sslmode=disable&connect_timeout=1"
	go func() { done <- s.EnablePersistence(dsn) }()
	select {
	case <-done:
	case <-time.After(15 * time.Second):
		t.Fatal("start-up stalled: logging and auditing from the connection hook deadlocked")
	}
	close(stop)
	wg.Wait()
	s.ClosePersistence()
}

// The line lock keeps whole lines: concurrent log and audit lines never mix.
func TestLogAndAuditLinesNeverInterleave(t *testing.T) {
	var mu sync.Mutex
	var out bytes.Buffer
	w := writerFunc(func(p []byte) (int, error) {
		// Write in two halves, as a short write to a pipe would: another
		// writer could slip in between them but for the line lock.
		h := len(p) / 2
		mu.Lock()
		out.Write(p[:h])
		mu.Unlock()
		time.Sleep(time.Microsecond)
		mu.Lock()
		out.Write(p[h:])
		mu.Unlock()
		return len(p), nil
	})
	var wg sync.WaitGroup
	for i := 0; i < 8; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			for j := 0; j < 50; j++ {
				_ = logWriteLine(w, "line-start "+string(rune('a'+i))+" line-end")
			}
		}(i)
	}
	wg.Wait()
	for _, l := range bytes.Split(bytes.TrimSpace(out.Bytes()), []byte("\n")) {
		if !bytes.HasPrefix(l, []byte("line-start ")) || !bytes.HasSuffix(l, []byte(" line-end")) {
			t.Fatalf("a line was interleaved: %q", l)
		}
	}
}

type writerFunc func(p []byte) (int, error)

func (f writerFunc) Write(p []byte) (int, error) { return f(p) }
