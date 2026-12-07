//go:build !js

package rt

// config_code_first_test.go — the code-only security settings (v0.33.0).
//
// A setting that widens what telemetry records, or turns CSRF off, is taken
// from a Sky.Config builder only. An operator env value may narrow it (or turn
// security on) but never hides the code value: before this, ApplyConfig
// skipped a name the operator had set, so `SKY_CSRF=off` plus
// `withCsrf False` left CSRF ON, and `SKY_TELEMETRY_QUERY_KEYS` plus
// `withTelemetryQueryKeys` left telemetry with no keys.

import (
	"os"
	"testing"

	"sky-app/rt/telemetry"
)

func TestCodeFirst_QueryKeysEnvNarrowsCodeValue(t *testing.T) {
	resetEnvFor(t, "TELEMETRY_QUERY_KEYS")
	_ = os.Setenv(skyEnvName("TELEMETRY_QUERY_KEYS"), "page,secret")
	ApplyConfig(Config_withTelemetryQueryKeys([]any{"page", "sort"}, Config_default()))
	keys := telemetryQueryKeys()
	if len(keys) != 1 || !keys["page"] {
		t.Fatalf("code [page sort] + env [page secret] must keep the intersection {page}, got %v", keys)
	}
}

func TestCodeFirst_QueryKeysEnvAloneIgnored(t *testing.T) {
	resetEnvFor(t, "TELEMETRY_QUERY_KEYS")
	_ = os.Setenv(skyEnvName("TELEMETRY_QUERY_KEYS"), "page")
	if keys := telemetryQueryKeys(); len(keys) != 0 {
		t.Fatalf("an env allow-list with no code value must be ignored, got %v", keys)
	}
}

func TestCodeFirst_CsrfCodeOffNotHiddenByEnvOff(t *testing.T) {
	prior := csrfEnabled.Load()
	t.Cleanup(func() { csrfEnabled.Store(prior) })
	resetEnvFor(t, "CSRF")
	_ = os.Setenv(skyEnvName("CSRF"), "off")
	ApplyConfig(Config_withCsrf("off", Config_default()))
	refreshCsrfEnabled()
	if csrfEnabled.Load() {
		t.Fatal("withCsrf False with SKY_CSRF=off set must turn CSRF off (the code value was hidden)")
	}
}

func TestCodeFirst_CsrfEnvOnBeatsCodeOff(t *testing.T) {
	prior := csrfEnabled.Load()
	t.Cleanup(func() { csrfEnabled.Store(prior) })
	resetEnvFor(t, "CSRF")
	_ = os.Setenv(skyEnvName("CSRF"), "on")
	ApplyConfig(Config_withCsrf("off", Config_default()))
	refreshCsrfEnabled()
	if !csrfEnabled.Load() {
		t.Fatal("SKY_CSRF=on may turn security on over withCsrf False")
	}
}

func TestCodeFirst_CsrfEnvOffIgnoredWithCodeOn(t *testing.T) {
	prior := csrfEnabled.Load()
	t.Cleanup(func() { csrfEnabled.Store(prior) })
	resetEnvFor(t, "CSRF")
	_ = os.Setenv(skyEnvName("CSRF"), "off")
	ApplyConfig(Config_withCsrf("on", Config_default()))
	refreshCsrfEnabled()
	if !csrfEnabled.Load() {
		t.Fatal("SKY_CSRF=off must not turn CSRF off over withCsrf True")
	}
}

func TestCodeFirst_WithTelemetryUrlAndClientIp(t *testing.T) {
	clearTelemetryURLEnv(t)
	ApplyConfig(Config_withTelemetryClientIp("full", Config_withTelemetryUrl("full", Config_default())))
	if telemetryURLModeNow() != telemetryURLFull {
		t.Fatal("withTelemetryUrl full did not reach the runtime")
	}
	if !telemetryClientIPFull() {
		t.Fatal("withTelemetryClientIp full did not reach the runtime")
	}
	// The env narrows the code value.
	_ = os.Setenv(skyEnvName("TELEMETRY_URL"), "path")
	_ = os.Setenv(skyEnvName("TELEMETRY_CLIENT_IP"), "anonymised")
	if telemetryURLModeNow() != telemetryURLPath {
		t.Fatal("SKY_TELEMETRY_URL=path must narrow the code's full")
	}
	if telemetryClientIPFull() {
		t.Fatal("SKY_TELEMETRY_CLIENT_IP=anonymised must narrow the code's full")
	}
}

func TestCodeFirst_TelemetryEnvNeverWidens(t *testing.T) {
	clearTelemetryURLEnv(t)
	ApplyConfig(Config_withTelemetryUrl("path", Config_default()))
	_ = os.Setenv(skyEnvName("TELEMETRY_URL"), "full")
	_ = os.Setenv(skyEnvName("TELEMETRY_CLIENT_IP"), "full")
	if telemetryURLModeNow() != telemetryURLPath {
		t.Fatal("SKY_TELEMETRY_URL=full widened the code's path")
	}
	if telemetryClientIPFull() {
		t.Fatal("SKY_TELEMETRY_CLIENT_IP=full widened the anonymised default")
	}
}

// Sky.Config.withTelemetryTrustRemoteSampling reaches the sampler (v0.33.0).
// It is code only: there is no env name for it.
func TestCodeFirst_WithTelemetryTrustRemoteSampling(t *testing.T) {
	telemetry.SetTrustRemoteParentSampling(false)
	t.Cleanup(func() { telemetry.SetTrustRemoteParentSampling(false) })
	ApplyConfig(Config_default())
	if telemetry.TrustRemoteParentSampling() {
		t.Fatal("a config without the builder turned remote-parent sampling on")
	}
	ApplyConfig(Config_withTelemetryTrustRemoteSampling(Config_default()))
	if !telemetry.TrustRemoteParentSampling() {
		t.Fatal("withTelemetryTrustRemoteSampling did not reach the sampler")
	}
}
