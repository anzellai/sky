//go:build !js

package rt

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

// With a custom [env] prefix, the package init runs before the prefix is
// set, so FENCE_ENV=production read as non-production there. Every listener
// start runs the FULL production check again, under the real prefix: every
// shared secret (the SKY_ names and the prefixed ones) and every test seam.
func TestProductionStartCheckUnderCustomPrefix(t *testing.T) {
	SetEnvPrefix("FENCE")
	t.Cleanup(func() { SetEnvPrefix("SKY") })
	t.Setenv("ENV", "")
	t.Setenv("SKY_ENV", "")
	t.Setenv("FENCE_ENV", "production")
	if !productionFromEnv() {
		t.Fatal("FENCE_ENV=production must be production under the FENCE prefix")
	}
	for _, name := range append(append([]string{}, prodSharedSecretVars...), "FENCE_ADMIN_TOKEN", "FENCE_AI_SERVE_TOKEN") {
		t.Setenv(name, "a")
		seams, short := productionStartProblems()
		if len(seams) != 0 || len(short) != 1 || short[0] != name {
			t.Errorf("%s=a under FENCE_ENV=production: want it refused, got seams %v short %v", name, seams, short)
		}
		t.Setenv(name, "")
	}
	for _, name := range append(append([]string{}, prodRefusedTestVars...), prodRefusedOtherVars...) {
		t.Setenv(name, "1")
		seams, _ := productionStartProblems()
		if len(seams) != 1 || seams[0] != name {
			t.Errorf("%s under FENCE_ENV=production: want it refused at listener start, got %v", name, seams)
		}
		t.Setenv(name, "")
	}
	t.Setenv("FENCE_ENV", "development")
	t.Setenv("SKY_CONSOLE_TOKEN", "a")
	if seams, short := productionStartProblems(); len(seams)+len(short) != 0 {
		t.Errorf("outside production nothing is refused, got %v %v", seams, short)
	}
}

// At the point of use: a secret that turned short in production after start
// (a run-time Process.loadEnv, or a prefix the init could not see) is not
// accepted. The request is denied, and the log names the variable.
func TestShortSecretsDeniedAtPointOfUse(t *testing.T) {
	SetEnvPrefix("FENCE")
	t.Cleanup(func() { SetEnvPrefix("SKY") })
	t.Setenv("ENV", "")
	t.Setenv("FENCE_ENV", "production")
	t.Setenv("SKY_CONSOLE_TOKEN", "a")
	t.Setenv("SKY_ADMIN_TOKEN", "a")
	t.Setenv("FENCE_ADMIN_TOKEN", "a")
	forgetLogOnceKeys(t)
	logs := captureLogLines(t)
	if tok, ok := consoleLoginToken(); ok || tok != "" {
		t.Errorf("console login with SKY_CONSOLE_TOKEN=a in production: want no usable token, got %q %v", tok, ok)
	}
	if got := adminTokenSecret(); got != "" {
		t.Errorf("SKY_ADMIN_TOKEN=a in production must not be the metrics bearer, got %q", got)
	}
	r := httptest.NewRequest(http.MethodGet, "/_sky/console/api/overview", nil)
	r.Header.Set("Authorization", "Bearer a")
	if consoleBearerAllowed(r) {
		t.Error("Bearer a must not open the console API in production")
	}
	if ingestTokenUsable("a") {
		t.Error("a 1-byte ingest token must not be usable in production")
	}
	out := logs()
	if !strings.Contains(out, "SKY_ADMIN_TOKEN") || strings.Contains(out, "=a") {
		t.Errorf("the log must name the variable, never the value: %q", out)
	}
	t.Setenv("FENCE_ENV", "development")
	if tok, ok := consoleLoginToken(); !ok || tok != "a" {
		t.Errorf("outside production a short console token keeps working, got %q %v", tok, ok)
	}
	if consoleBearerAllowed(r) != true {
		t.Error("outside production the admin bearer keeps working")
	}
}

// Test seams are ignored in production at the point of use too: test mode
// and the fuzz forge counter.
func TestTestSeamsIgnoredInProductionAtUse(t *testing.T) {
	t.Setenv("ENV", "production")
	prev := testModeOn
	testModeOn = true
	t.Cleanup(func() { testModeOn = prev })
	initTestMode()
	if testModeActive() {
		t.Error("test mode must be off in production, whatever SKY_TEST_MODE said")
	}
	forgeOn.Store(true)
	t.Cleanup(func() { forgeOn.Store(false) })
	if forgeActive() {
		t.Error("the forge counter must be off in production")
	}
}
