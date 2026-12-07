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
	// The email providers' endpoint overrides (emailEndpoint): a test points
	// a provider call at a local server. In production one would send the
	// call, API key included, to another host.
	"SKY_EMAIL_ENDPOINT_RESEND",
	"SKY_EMAIL_ENDPOINT_SENDGRID",
	"SKY_EMAIL_ENDPOINT_SES",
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

// sharedSecretMinBytes is the shortest shared secret the runtime accepts in
// production, as for the hub's SKY_CONSOLE_HUB_TOKEN (telemetry/exporter.go).
const sharedSecretMinBytes = 32

// prodSharedSecretVars are the operator-set shared secrets the runtime
// compares a request's credential with, or derives a key from. In production
// each must be sharedSecretMinBytes or more, or the process does not start:
//
//   - SKY_CONSOLE_TOKEN: the console login token, and the HKDF key of the
//     console cookie (console_auth_v2.go).
//   - SKY_ADMIN_TOKEN and its aliases SKY_METRICS_TOKEN /
//     SKY_CONSOLE_TOKEN_SECRET: the /_sky/metrics and console API bearer
//     (console_auth.go adminTokenSecret).
//   - SKY_CONSOLE_HUB_TOKEN: the hub's bearer, on the app (exporter) side and
//     in the hub daemon, which imports this package (and checks it again in
//     HubConfig.Validate).
//   - SKY_INGEST_TOKEN, SKY_CONSOLE_INTERNAL_TOKEN: the observability ingest
//     bearer and the console's internal API token (minted per boot when
//     unset).
//   - SKY_AI_SERVE_TOKEN: the GPU tier's service token (also checked, with a
//     custom [env] prefix or a Serve.withToken code value, when the tier
//     starts: aiServeTokenCheck).
//
// SKY_SPA_SESSION_SECRET has its own 32-byte rule (spa_session_secret.go).
// This init runs before the generated program applies a custom `[env]`
// prefix, so the list holds the default SKY_ names; a prefixed
// `<PREFIX>_ADMIN_TOKEN` is checked where it is read.
var prodSharedSecretVars = []string{
	"SKY_CONSOLE_TOKEN",
	"SKY_ADMIN_TOKEN",
	"SKY_METRICS_TOKEN",
	"SKY_CONSOLE_TOKEN_SECRET",
	"SKY_CONSOLE_HUB_TOKEN",
	"SKY_INGEST_TOKEN",
	"SKY_CONSOLE_INTERNAL_TOKEN",
	"SKY_AI_SERVE_TOKEN",
}

// SharedSecretTooShortInProduction reports whether a shared secret is too
// short for a production process: set, and under sharedSecretMinBytes.
// Outside production a short secret keeps working (tests, local runs).
func SharedSecretTooShortInProduction(v string, production bool) bool {
	v = strings.TrimSpace(v)
	return production && v != "" && len(v) < sharedSecretMinBytes
}

// SharedSecretTooShort is SharedSecretTooShortInProduction for this process
// (productionFromEnv). The hub daemon's HubConfig.Validate calls it.
func SharedSecretTooShort(v string) bool {
	return SharedSecretTooShortInProduction(v, productionFromEnv())
}

// productionShortTokens returns the shared-secret variables that are set but
// shorter than sharedSecretMinBytes, in production, sorted.
func productionShortTokens(getenv func(string) string, production bool) []string {
	return shortSecrets(prodSharedSecretVars, getenv, production)
}

// shortSecrets returns the names among `names` whose value is too short for
// production, sorted; nil outside production.
func shortSecrets(names []string, getenv func(string) string, production bool) []string {
	if !production {
		return nil
	}
	var short []string
	for _, name := range names {
		if SharedSecretTooShortInProduction(getenv(name), production) {
			short = append(short, name)
		}
	}
	sort.Strings(short)
	return short
}

// prefixedSecretNames are the shared secrets read through the `[env]`
// prefix, under a custom prefix (the default SKY_ names are checked at init).
// envName is skyEnvName, injected for tests.
func prefixedSecretNames(envName func(string) string) []string {
	var out []string
	for _, suffix := range []string{"ADMIN_TOKEN", "AI_SERVE_TOKEN"} {
		if n := envName(suffix); !strings.HasPrefix(n, "SKY_") {
			out = append(out, n)
		}
	}
	return out
}

// refusePrefixedShortSecrets checks the prefixed shared secrets when a
// listener starts (Server.listen, Sky.Live), after the program applied its
// `[env]` prefix, which the package init runs before.
func refusePrefixedShortSecrets() {
	StackGuard()
	if testing.Testing() {
		return
	}
	short := shortSecrets(prefixedSecretNames(skyEnvName), os.Getenv, productionFromEnv())
	if len(short) == 0 {
		return
	}
	fmt.Fprintf(os.Stderr, "sky: refusing to start: this is a production process and %s %s shorter "+
		"than %d bytes. A short shared secret can be guessed. Set at least %d random bytes "+
		"(for example `openssl rand -hex 32`).\n",
		strings.Join(short, ", "), isAre(len(short)), sharedSecretMinBytes, sharedSecretMinBytes)
	ExitProcess(1)
}

// refuseShortTokensInProduction writes the refusal and exits when a shared
// secret is too short in production. It names the variable, never its value.
func refuseShortTokensInProduction(getenv func(string) string, production bool, w io.Writer, exit func(int)) {
	StackGuard()
	short := productionShortTokens(getenv, production)
	if len(short) == 0 {
		return
	}
	fmt.Fprintf(w, "sky: refusing to start: this is a production process (ENV=%s) and %s %s shorter "+
		"than %d bytes. A short shared secret can be guessed. Set at least %d random bytes "+
		"(for example `openssl rand -hex 32`), or unset it and the runtime mints one per boot.\n",
		envForMessage(getenv), strings.Join(short, ", "), isAre(len(short)), sharedSecretMinBytes, sharedSecretMinBytes)
	exit(1)
}

func isAre(n int) string {
	if n == 1 {
		return "is"
	}
	return "are"
}

func init() {
	StackGuard()
	if testing.Testing() {
		return
	}
	refuseTestSeamsInProduction(os.Getenv, productionFromEnv(), os.Stderr, ExitProcess)
	refuseShortTokensInProduction(os.Getenv, productionFromEnv(), os.Stderr, ExitProcess)
}
