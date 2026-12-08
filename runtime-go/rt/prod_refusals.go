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
		v := strings.TrimSpace(getenv(name))
		if v == "" || prodSwitchOff(name, v) {
			continue
		}
		set = append(set, name)
	}
	sort.Strings(set)
	return set
}

// prodSwitchOff reports whether an on/off switch holds a value the runtime
// reads as off: SKY_TEST_MODE as testModeValueOn reads it, SKY_EMAIL_DRY_RUN
// as emailDryRun does (only "1" is on). Such a value changes nothing, so it is
// not a test seam: a CI script may keep a process out of test mode with
// SKY_TEST_MODE=0. Every other variable counts when it is set at all.
func prodSwitchOff(name, v string) bool {
	switch name {
	case "SKY_TEST_MODE":
		return !testModeValueOn(v)
	case "SKY_EMAIL_DRY_RUN":
		return v != "1"
	}
	return false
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
	StackGuard()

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

// productionStartProblems is the FULL production check, read under the
// program's real `[env]` prefix: the test seams that are set and the shared
// secrets (the SKY_ names and the prefixed ones) that are too short. The
// package init runs it too, but before the generated program sets a custom
// prefix, so `FENCE_ENV=production` reads as non-production there; every
// listener start runs it again (RefuseProductionMisconfig).
func productionStartProblems() (seams, short []string) {
	StackGuard()

	production := productionFromEnv()
	seams = productionTestSeams(os.Getenv, production)
	names := append(append([]string{}, prodSharedSecretVars...), prefixedSecretNames(skyEnvName)...)
	short = shortSecrets(names, func(n string) string { return lookupEnvValue(n) }, production)
	return seams, short
}

// lookupEnvValue is the in-process value of a variable (the operator's, else
// the program's own), as the runtime's readers see it.
func lookupEnvValue(name string) string {
	v, _ := lookupEnvRaw(name)
	return v
}

// RefuseProductionMisconfig runs productionStartProblems when a server starts
// serving (Sky.Live, Server.listen and so a Sky.Spa backend and the console
// sub-app it mounts, the console hub daemon, the GPU tier) and exits 1 naming
// every problem, never a value. A `go test` binary is exempt.
func RefuseProductionMisconfig() {
	StackGuard()
	if testing.Testing() {
		return
	}
	seams, short := productionStartProblems()
	if len(seams) > 0 {
		refuseTestSeamsInProduction(func(n string) string {
			for _, s := range seams {
				if s == n {
					return "1"
				}
			}
			return ""
		}, true, os.Stderr, ExitProcess)
	}
	if len(short) > 0 {
		refuseShortTokensInProduction(func(n string) string {
			for _, s := range short {
				if s == n {
					return "x"
				}
			}
			return ""
		}, true, os.Stderr, ExitProcess, short)
	}
}

// usableSecret reports whether a shared secret read at its point of use may
// authenticate: not too short for production. A short one is logged once,
// naming the variable and never the value, and the caller denies. This
// covers a value set after start (Process.loadEnv) and any ordering the
// start-up checks could miss.
func usableSecret(name, v string) bool {
	StackGuard()

	if !SharedSecretTooShort(v) {
		return true
	}
	logOnce("short-secret-"+name, func() {
		logEmit(logLevelError, "error", name+" is shorter than 32 bytes in a production process; "+
			"it authenticates nothing until it is 32 bytes or more (openssl rand -hex 32)", nil)
	})
	return false
}

// refuseShortTokensInProduction writes the refusal and exits when a shared
// secret is too short in production. It names the variable, never its value.
func refuseShortTokensInProduction(getenv func(string) string, production bool, w io.Writer, exit func(int), names ...[]string) {
	StackGuard()
	list := prodSharedSecretVars
	if len(names) > 0 {
		list = names[0]
	}
	short := shortSecrets(list, getenv, production)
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
