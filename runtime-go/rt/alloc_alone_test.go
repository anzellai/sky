//go:build !js

package rt

import (
	"os"
	"os/exec"
	"regexp"
	"strings"
	"testing"
)

// ── #474: an allocation count measures this test alone ──
//
// testing.AllocsPerRun and runtime.ReadMemStats count the allocations of the
// whole process, not of the function under test. The rt test binary runs many
// tests that leave goroutines behind (timers, idle queues, telemetry
// flushers), and when one of them allocates during a measurement the count is
// off, so the result depended on scheduling. runAloneForAllocs runs the
// calling test again in a fresh test process that runs only that test, where
// no earlier test left a goroutine, and fails the test when the child fails.
//
//	func TestX(t *testing.T) {
//		if !runAloneForAllocs(t) {
//			return
//		}
//		... testing.AllocsPerRun ...
//	}

const allocAloneEnv = "SKY_TEST_ALLOC_ALONE"

// runAloneForAllocs reports whether the caller should run its body: true
// in the child process, false in the parent (which ran the child and failed
// the test if the child did not pass).
func runAloneForAllocs(t *testing.T) bool {
	t.Helper()
	if os.Getenv(allocAloneEnv) == t.Name() {
		return true
	}
	parts := strings.Split(t.Name(), "/")
	for i, p := range parts {
		parts[i] = "^" + regexp.QuoteMeta(p) + "$"
	}
	cmd := exec.Command(os.Args[0], "-test.run="+strings.Join(parts, "/"), "-test.count=1", "-test.v")
	cmd.Env = append(os.Environ(), allocAloneEnv+"="+t.Name())
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("%s, run alone in a fresh test process, failed: %v\n%s", t.Name(), err, out)
	}
	if !strings.Contains(string(out), "--- PASS: "+parts0(t.Name())) {
		t.Fatalf("%s did not run in the fresh test process:\n%s", t.Name(), out)
	}
	return false
}

func parts0(name string) string { return strings.SplitN(name, "/", 2)[0] }
