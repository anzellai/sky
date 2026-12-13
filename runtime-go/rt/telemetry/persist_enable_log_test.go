package telemetry

import (
	"testing"
	"time"

	"sky-app/rt/dbshare"
)

// A log line written while persistence opens its pool must not deadlock.
// v0.34.0 held persistMu.Lock across the pool open; the PostgreSQL TLS report
// logs from the DSN hook, and the log line took persistMu.RLock.
func TestPersistence_LogDuringEnableDoesNotDeadlock(t *testing.T) {
	s := NewStore()
	prev := dbshare.PrepareDSN
	dbshare.PrepareDSN = func(driver, dsn string) (string, error) {
		s.AppendLog(LogEntry{Level: "info", Message: "logged while the pool opens"})
		return dsn, nil
	}
	t.Cleanup(func() { dbshare.PrepareDSN = prev })

	done := make(chan error, 1)
	// A PostgreSQL address goes through the shared pool, so the DSN hook runs.
	// Nothing listens on port 1: the connect error after the hook is expected.
	dsn := "postgres://u:p@127.0.0.1:1/x?sslmode=disable&connect_timeout=1"
	go func() { done <- s.EnablePersistence(dsn) }()
	select {
	case <-done:
	case <-time.After(10 * time.Second):
		t.Fatal("EnablePersistence deadlocked when the DSN hook logged")
	}
	s.ClosePersistence()
}
