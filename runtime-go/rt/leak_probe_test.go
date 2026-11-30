//go:build !js

package rt

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

// The leak probe (leak_probe.go) forces a GC and can dump every goroutine, so
// it must be absent unless the leak gate asks for it, absent in production
// whatever the variable says, and closed to a caller without the token.

const testLeakToken = "leak-probe-test-token-0123456789abcdef"

func leakProbeMux(t *testing.T) *http.ServeMux {
	t.Helper()
	mux := http.NewServeMux()
	mountLeakProbe(mux)
	return mux
}

func leakProbeGet(mux *http.ServeMux, auth string, query string) *httptest.ResponseRecorder {
	req := httptest.NewRequest(http.MethodGet, leakProbePath+query, nil)
	if auth != "" {
		req.Header.Set("Authorization", auth)
	}
	rec := httptest.NewRecorder()
	mux.ServeHTTP(rec, req)
	return rec
}

func TestLeakProbeIsAbsentByDefault(t *testing.T) {
	t.Setenv(leakProbeEnv, "")
	t.Setenv("ENV", "")
	clearProductionMode()
	t.Cleanup(clearProductionMode)
	rec := leakProbeGet(leakProbeMux(t), "Bearer "+testLeakToken, "")
	if rec.Code != http.StatusNotFound {
		t.Fatalf("with no %s the probe must not be mounted: got %d", leakProbeEnv, rec.Code)
	}
}

func TestLeakProbeRefusesAShortToken(t *testing.T) {
	t.Setenv(leakProbeEnv, "short")
	t.Setenv("ENV", "")
	clearProductionMode()
	t.Cleanup(clearProductionMode)
	rec := leakProbeGet(leakProbeMux(t), "Bearer short", "")
	if rec.Code != http.StatusNotFound {
		t.Fatalf("a token under %d bytes must leave the probe unmounted: got %d", leakProbeMinToken, rec.Code)
	}
}

func TestLeakProbeIsNeverMountedInProduction(t *testing.T) {
	t.Setenv(leakProbeEnv, testLeakToken)
	t.Setenv("ENV", "production")
	clearProductionMode()
	t.Cleanup(clearProductionMode)
	rec := leakProbeGet(leakProbeMux(t), "Bearer "+testLeakToken, "")
	if rec.Code != http.StatusNotFound {
		t.Fatalf("ENV=production must keep the probe unmounted: got %d", rec.Code)
	}

	// Mounted in development, then the process turns production on: the
	// per-request check answers 404.
	t.Setenv("ENV", "")
	clearProductionMode()
	mux := leakProbeMux(t)
	SetProductionMode(true)
	rec = leakProbeGet(mux, "Bearer "+testLeakToken, "")
	if rec.Code != http.StatusNotFound {
		t.Fatalf("a probe mounted before production turned on must answer 404: got %d", rec.Code)
	}
}

func TestLeakProbeNeedsTheBearerToken(t *testing.T) {
	t.Setenv(leakProbeEnv, testLeakToken)
	t.Setenv("ENV", "")
	clearProductionMode()
	t.Cleanup(clearProductionMode)
	mux := leakProbeMux(t)
	for _, auth := range []string{"", "Bearer wrong", "Bearer " + testLeakToken + "x", testLeakToken[:10]} {
		if rec := leakProbeGet(mux, auth, ""); rec.Code != http.StatusUnauthorized {
			t.Fatalf("auth %q: want 401, got %d", auth, rec.Code)
		}
	}
	rec := leakProbeGet(mux, "Bearer "+testLeakToken, "")
	if rec.Code != http.StatusOK {
		t.Fatalf("the right token: want 200, got %d", rec.Code)
	}
	var rep leakProbeReport
	if err := json.Unmarshal(rec.Body.Bytes(), &rep); err != nil {
		t.Fatalf("the answer is not JSON: %v: %s", err, rec.Body.String())
	}
	if rep.Goroutines <= 0 || rep.HeapAlloc == 0 || rep.NumGC == 0 {
		t.Fatalf("the answer must carry live numbers after a forced GC: %+v", rep)
	}
	if rep.LogRingCap == 0 || rep.SpanRingCap == 0 {
		t.Fatalf("the answer must carry the telemetry ring capacities: %+v", rep)
	}
	if rep.Stacks != "" {
		t.Fatalf("stacks only on ?stacks=1")
	}
	rec = leakProbeGet(mux, "Bearer "+testLeakToken, "?stacks=1")
	if !strings.Contains(rec.Body.String(), "goroutine profile") {
		t.Fatalf("?stacks=1 must carry the goroutine dump: %s", rec.Body.String())
	}
}

func TestLeakProbeIsMountedByTheObservabilityEndpoints(t *testing.T) {
	t.Setenv(leakProbeEnv, testLeakToken)
	t.Setenv("ENV", "")
	clearProductionMode()
	t.Cleanup(clearProductionMode)
	mux := http.NewServeMux()
	MountObservabilityEndpoints(mux)
	if rec := leakProbeGet(mux, "Bearer "+testLeakToken, ""); rec.Code != http.StatusOK {
		t.Fatalf("MountObservabilityEndpoints must mount the probe when asked: got %d", rec.Code)
	}

	t.Setenv(leakProbeEnv, "")
	mux = http.NewServeMux()
	MountObservabilityEndpoints(mux)
	if rec := leakProbeGet(mux, "Bearer "+testLeakToken, ""); rec.Code == http.StatusOK {
		t.Fatalf("MountObservabilityEndpoints must not mount the probe by default")
	}
}
