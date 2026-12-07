package telemetry

import (
	"database/sql"
	"errors"
	"path/filepath"
	"testing"
)

// TestTelemetrySchemaRunsOncePerHandle: the CREATE statements run once per
// database handle. After the first apply the table is dropped behind the
// runtime's back; a second apply on the same handle must not recreate it.
func TestTelemetrySchemaRunsOncePerHandle(t *testing.T) {
	db, err := sql.Open("sqlite", filepath.Join(t.TempDir(), "t.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	if err := applyTelemetrySchema(db, "sqlite"); err != nil {
		t.Fatal(err)
	}
	if _, err := db.Exec(`DROP TABLE telemetry_log`); err != nil {
		t.Fatal(err)
	}
	for i := 0; i < 5; i++ {
		if err := applyTelemetrySchema(db, "sqlite"); err != nil {
			t.Fatal(err)
		}
	}
	var n int
	_ = db.QueryRow(`SELECT count(*) FROM sqlite_master WHERE name = 'telemetry_log'`).Scan(&n)
	if n != 0 {
		t.Fatal("the telemetry schema ran again on the same handle")
	}
}

// TestTelemetrySchemaNamesAMissingDDLRight: a role that may not create the
// tables gets an error that says telemetry stays in memory.
func TestTelemetrySchemaNamesAMissingDDLRight(t *testing.T) {
	path := filepath.Join(t.TempDir(), "ro.db")
	w, err := sql.Open("sqlite", path)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := w.Exec(`CREATE TABLE other (x INTEGER)`); err != nil {
		t.Fatal(err)
	}
	w.Close()
	ro, err := sql.Open("sqlite", "file:"+path+"?mode=ro")
	if err != nil {
		t.Fatal(err)
	}
	defer ro.Close()
	err = applyTelemetrySchema(ro, "sqlite")
	var denied errTelemetryNoDDLRight
	if !errors.As(err, &denied) {
		t.Fatalf("want errTelemetryNoDDLRight, got %v", err)
	}
	if _, ok := telemetrySchemaApplied.Load(ro); ok {
		t.Fatal("a refused schema was recorded as applied")
	}
}
