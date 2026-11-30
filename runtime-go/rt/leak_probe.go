//go:build !js

package rt

// The leak probe: a test-only endpoint the memory and CPU leak gate
// (`xtask leak-gate`, docs/tooling/leak-gate.md) reads after load stops.
//
// GET /_sky/leak-probe runs a forced garbage collection (runtime.GC twice,
// then debug.FreeOSMemory) and answers the live goroutine count and the live
// heap after that collection, as JSON. `?stacks=1` adds the goroutine dump, so
// a red gate can name the goroutine that stayed behind, and `?heap=1` the heap
// profile, so a red heap verdict can name what grew.
//
// It is OFF by default and it is never mounted in production:
//
//   - It is mounted only when SKY_LEAK_PROBE_TOKEN holds a token of at least
//     32 bytes. There is no sky.toml key and no builder: the gate sets the
//     variable on the process it measures, and nothing else should.
//   - It is not mounted when the process runs in production (ENV / SKY_ENV
//     is not a development spelling), whatever the variable says. The check
//     runs again on every request, so a process that turns production on
//     after boot answers 404 too.
//   - Every request must carry `Authorization: Bearer <token>`. The compare is
//     constant time. A wrong or missing token gets 401.
//
// A forced GC on demand is a denial-of-service lever, and a goroutine dump
// names internal state. Those are why each of the three rules exists.
// leak_probe_test.go proves each one.

import (
	"crypto/subtle"
	"encoding/json"
	"net/http"
	"os"
	"runtime"
	"runtime/debug"
	"runtime/pprof"
	"strings"

	"sky-app/rt/telemetry"
)

// leakProbeEnv names the variable that turns the probe on.
const leakProbeEnv = "SKY_LEAK_PROBE_TOKEN"

// leakProbeMinToken is the shortest token the probe accepts. A shorter one
// leaves the probe unmounted rather than guessable.
const leakProbeMinToken = 32

// leakProbePath is where the probe is mounted.
const leakProbePath = "/_sky/leak-probe"

// leakProbeToken returns the configured token, or "" when the probe must stay
// unmounted: no token, a token that is too short, or a production process.
func leakProbeToken() string {
	tok := strings.TrimSpace(os.Getenv(leakProbeEnv))
	if len(tok) < leakProbeMinToken {
		return ""
	}
	if isProductionMode() || productionFromEnv() {
		return ""
	}
	return tok
}

// mountLeakProbe registers the probe on mux when leakProbeToken allows it.
// Called from MountObservabilityEndpoints, so every Sky server shape (Sky.Live,
// Sky.Http.Server, a Sky.Spa backend) has it under the same rule.
func mountLeakProbe(mux *http.ServeMux) {
	if leakProbeToken() == "" {
		return
	}
	safeMount(mux, leakProbePath, handleLeakProbe)
}

// leakProbeReport is the probe's answer.
type leakProbeReport struct {
	Goroutines  int    `json:"goroutines"`
	HeapAlloc   uint64 `json:"heapAlloc"`
	HeapInuse   uint64 `json:"heapInuse"`
	HeapObjects uint64 `json:"heapObjects"`
	NumGC       uint32 `json:"numGC"`
	// The telemetry rings (telemetry.NewStore: 10,000 log entries, 1,000
	// spans). The gate fills them before its baseline.
	LogRing     int    `json:"logRing"`
	LogRingCap  int    `json:"logRingCap"`
	SpanRing    int    `json:"spanRing"`
	SpanRingCap int    `json:"spanRingCap"`
	Stacks      string `json:"stacks,omitempty"`
	Heap        string `json:"heap,omitempty"`
}

func handleLeakProbe(w http.ResponseWriter, r *http.Request) {
	tok := leakProbeToken()
	if tok == "" {
		http.NotFound(w, r)
		return
	}
	got := strings.TrimSpace(strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer "))
	if subtle.ConstantTimeCompare([]byte(got), []byte(tok)) != 1 {
		w.WriteHeader(http.StatusUnauthorized)
		return
	}
	if r.Method != http.MethodGet {
		w.WriteHeader(http.StatusMethodNotAllowed)
		return
	}
	// Twice: the first cycle runs finalizers, which can free more.
	runtime.GC()
	runtime.GC()
	debug.FreeOSMemory()
	var ms runtime.MemStats
	runtime.ReadMemStats(&ms)
	rep := leakProbeReport{
		Goroutines:  runtime.NumGoroutine(),
		HeapAlloc:   ms.HeapAlloc,
		HeapInuse:   ms.HeapInuse,
		HeapObjects: ms.HeapObjects,
		NumGC:       ms.NumGC,
	}
	rep.LogRing, rep.LogRingCap, rep.SpanRing, rep.SpanRingCap = telemetry.Default().RingFill()
	if r.URL.Query().Get("stacks") == "1" {
		var b strings.Builder
		_ = pprof.Lookup("goroutine").WriteTo(&b, 1)
		rep.Stacks = b.String()
	}
	if r.URL.Query().Get("heap") == "1" {
		var b strings.Builder
		_ = pprof.Lookup("heap").WriteTo(&b, 1)
		rep.Heap = b.String()
	}
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	_ = json.NewEncoder(w).Encode(rep)
}
