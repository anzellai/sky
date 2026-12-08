//go:build !js && !windows

package rt

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// A `--version` probe that runs out of time says so. It is not reported as a
// build that cannot run on this host, which is what "signal: killed" said
// when a slow CI runner took longer than the old 60 s bound.
func TestEngineProbeTimeoutIsNamed(t *testing.T) {
	dir := t.TempDir()
	bin := filepath.Join(dir, "llama-server")
	if err := os.WriteFile(bin, []byte("#!/bin/sh\necho initializing\nexec sleep 30\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	saved := aiEngineProbeTimeout
	aiEngineProbeTimeout = 300 * time.Millisecond
	defer func() { aiEngineProbeTimeout = saved }()
	err := aiCheckEngineRuns(bin)
	if err == nil {
		t.Fatal("a probe that never answers was accepted")
	}
	msg := err.Error()
	if !strings.Contains(msg, "did not finish within 300ms") {
		t.Fatalf("the timeout is not named: %s", msg)
	}
	if strings.Contains(msg, "failed on this host") {
		t.Fatalf("a timeout is reported as a build that cannot run: %s", msg)
	}
}

// A build that exits non-zero is still refused as one that cannot run here.
func TestEngineProbeFailureIsRefused(t *testing.T) {
	dir := t.TempDir()
	bin := filepath.Join(dir, "llama-server")
	if err := os.WriteFile(bin, []byte("#!/bin/sh\necho missing library >&2\nexit 1\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	err := aiCheckEngineRuns(bin)
	if err == nil || !strings.Contains(err.Error(), "failed on this host") {
		t.Fatalf("a build that exits 1 was not refused as failing: %v", err)
	}
}

// The production bound covers a slow host: far above the 60 s that failed.
func TestEngineProbeBoundIsGenerous(t *testing.T) {
	if aiEngineProbeTimeout < 3*time.Minute {
		t.Fatalf("the --version probe bound is %s; a slow host needs minutes", aiEngineProbeTimeout)
	}
}
