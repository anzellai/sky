//go:build !js

package rt

// prod_refusals.go — a production process refuses to start with a test seam
// switched on.
//
// The runtime has switches that exist only for tests: SKY_TEST_MODE (a fixed
// clock, a seeded Random, mocked HTTP, captured logs), SKY_EMAIL_DRY_RUN (no
// email is sent, every send "succeeds") and SKY_LEAK_PROBE_TOKEN (a probe
// endpoint for the leak gate). Each is harmless in a test and a silent defect
// in production: a payment confirmation that was never emailed, a clock stuck
// in 2024, a random code an observer can predict. A deploy that carries one
// of them (a copied .env, a CI variable left on the service) must fail at
// start-up, loudly, not run that way.
//
// When productionFromEnv() is true (the one production predicate; this file
// does not change it), start-up exits 1 naming every such variable that is
// set. A `go test` binary is not a deployment and is exempt (testing.Testing),
// so the runtime's own tests can exercise production paths.
//
// gate: prod_refusals_test.go keeps prodRefusedTestVars in step with every
// SKY_TEST_* name a runtime file reads.

import (
	"fmt"
	"io"
	"os"
	"sort"
	"strings"
	"testing"
)

// prodRefusedTestVars are the SKY_TEST_* variables the runtime reads.
var prodRefusedTestVars = []string{
	"SKY_TEST_MODE",
	"SKY_TEST_CLOCK_MS",
	"SKY_TEST_SEED",
	"SKY_TEST_MOCKS_DIR",
	"SKY_TEST_LOG_CAPTURE",
}

// prodRefusedOtherVars are the other test-only switches.
var prodRefusedOtherVars = []string{
	"SKY_EMAIL_DRY_RUN",
	"SKY_LEAK_PROBE_TOKEN",
	"SKY_SPA_FORGE_EFFECTS",
}

// productionTestSeams returns the refused variables that are set (non-empty)
// when the process is in production, sorted. getenv and production are
// injected for tests.
func productionTestSeams(getenv func(string) string, production bool) []string {
	if !production {
		return nil
	}
	var set []string
	for _, name := range append(append([]string{}, prodRefusedTestVars...), prodRefusedOtherVars...) {
		if strings.TrimSpace(getenv(name)) != "" {
			set = append(set, name)
		}
	}
	sort.Strings(set)
	return set
}

// refuseTestSeamsInProduction writes the refusal and exits when a test seam
// is set in production.
func refuseTestSeamsInProduction(getenv func(string) string, production bool, w io.Writer, exit func(int)) {
	StackGuard()
	set := productionTestSeams(getenv, production)
	if len(set) == 0 {
		return
	}
	fmt.Fprintf(w, "sky: refusing to start: this is a production process (ENV=%s) and test-only "+
		"variables are set: %s. They turn off real behaviour (a fixed clock, a seeded Random, "+
		"mocked HTTP, emails not sent, a test probe endpoint). Unset them in the deployment, "+
		"or set ENV=development for a development run.\n",
		envForMessage(getenv), strings.Join(set, ", "))
	exit(1)
}

func envForMessage(getenv func(string) string) string {
	if v := getenv("ENV"); v != "" {
		return v
	}
	return skyGetenv("ENV")
}

func init() {
	StackGuard()
	if testing.Testing() {
		return
	}
	refuseTestSeamsInProduction(os.Getenv, productionFromEnv(), os.Stderr, ExitProcess)
}
