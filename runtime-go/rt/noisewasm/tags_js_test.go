//go:build js && wasm

package noisewasm

import (
	"os"
	"strings"
	"testing"

	"sky-app/rt"
)

// The Sky.Spa signed-value hash (rt/spa_tags.go) gives the same root in the
// wasm client as in the native backend: the fixed vectors here, and 2000
// fuzzed JSON texts that the native side hashes again and compares
// (rt/noise_wasm_interop_test.go, /tagroots).
func TestWasmSpaTagRootsMatchNative(t *testing.T) {
	for _, v := range rt.SpaTagRootVectors() {
		if got := rt.SpaTagRoot(v[0]); got != v[1] {
			t.Fatalf("wasm root of %s = %s, want %s", v[0], got, v[1])
		}
	}
	base := os.Getenv("SKY_NOISE_SERVER")
	if base == "" {
		t.Fatal("SKY_NOISE_SERVER is not set: run this through rt/noise_wasm_interop_test.go")
	}
	lines := rt.SpaTagRandomRoots(7, 2000)
	if reply := post(t, base+"/tagroots", strings.Join(lines, "\n")); reply != "same 2000" {
		t.Fatalf("the native side disagrees: %s", reply)
	}
}
