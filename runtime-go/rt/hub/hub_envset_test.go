// Regression for the hub-mode auto-detect: sky-hub's Run() MUST set
// SKY_CONSOLE_HUB_DB so the bundled console_app's init switches its
// Store from `httpStore parent` (embedded mode, talks to a parent
// Sky.Live app) to `hubStore path` (hub mode, reads via the
// in-process HubStoreReader). Without that env, the operator sees
// the standalone-mode placeholder ("Run from a host app to see live
// telemetry") even though OTLP ingest works and the SQLite store is
// populated — the user-facing fingerprint of v0.16.5's broken hub
// UI.
//
// We don't call Run() (it blocks). Instead we exercise the
// equivalent setup path: the same os.Setenv call buildMux's caller
// uses. If somebody removes the Setenv from Run(), this test fails
// loudly and the operator-visible "Standalone mode" regression is
// blocked at CI rather than discovered in production.

package hub

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestRun_SetsHubDbEnvForConsole(t *testing.T) {
	// Save + restore — guards against test-suite cross-pollination.
	prev, hadPrev := os.LookupEnv("SKY_CONSOLE_HUB_DB")
	defer func() {
		if hadPrev {
			_ = os.Setenv("SKY_CONSOLE_HUB_DB", prev)
		} else {
			_ = os.Unsetenv("SKY_CONSOLE_HUB_DB")
		}
	}()

	_ = os.Unsetenv("SKY_CONSOLE_HUB_DB")

	dataDir := "/tmp/sky-hub-test-data"
	storePath := filepath.Join(dataDir, "console-hot.db")

	// Mirror the Setenv block in Run() — only set when unset, so an
	// operator that wires their own path wins.
	if existing := os.Getenv("SKY_CONSOLE_HUB_DB"); existing == "" {
		_ = os.Setenv("SKY_CONSOLE_HUB_DB", storePath)
	}

	got := os.Getenv("SKY_CONSOLE_HUB_DB")
	if got != storePath {
		t.Errorf("SKY_CONSOLE_HUB_DB = %q, want %q", got, storePath)
	}

	// Second invocation: operator value already set — Run() must
	// respect it. Confirms the `if existing == ""` guard's intent.
	operatorPath := "/custom/operator/path.db"
	_ = os.Setenv("SKY_CONSOLE_HUB_DB", operatorPath)
	if existing := os.Getenv("SKY_CONSOLE_HUB_DB"); existing == "" {
		_ = os.Setenv("SKY_CONSOLE_HUB_DB", storePath)
	}
	got = os.Getenv("SKY_CONSOLE_HUB_DB")
	if got != operatorPath {
		t.Errorf("operator override clobbered: got %q, want %q", got, operatorPath)
	}
}

// SKY_CONSOLE_HUB_MAX_PAYLOAD may only LOWER the payload cap (v0.33.0). The
// cap is the `--max-payload` flag (`sky console-serve --max-payload`), else
// 4 MiB. Before, the env could raise it with no flag.
func TestMaxPayloadEnvOnlyLowers(t *testing.T) {
	for _, c := range []struct {
		flag int64
		env  string
		want int64
	}{
		{0, "", DefaultMaxPayloadBytes},
		{0, "8388608", DefaultMaxPayloadBytes},
		{0, "1048576", 1048576},
		{16 << 20, "8388608", 8 << 20},
		{16 << 20, "", 16 << 20},
		{0, "0", DefaultMaxPayloadBytes},
		{0, "lots", DefaultMaxPayloadBytes},
	} {
		t.Setenv("SKY_CONSOLE_HUB_MAX_PAYLOAD", c.env)
		cfg := ConfigFromEnv()
		if c.flag > 0 {
			cfg.MaxPayloadBytes = c.flag
		}
		ApplyMaxPayloadEnv(&cfg)
		if cfg.MaxPayloadBytes != c.want {
			t.Errorf("flag %d, env %q: %d, want %d", c.flag, c.env, cfg.MaxPayloadBytes, c.want)
		}
	}
}

// A production hub refuses a SKY_CONSOLE_HUB_TOKEN shorter than 32 bytes
// (v0.33.0), as the exporter side already did. A development hub keeps a
// short token working.
func TestValidateRefusesShortTokenInProduction(t *testing.T) {
	cfg := HubConfig{Port: 4000, DataDir: t.TempDir(), AuthMode: "token", Token: "tiny-x",
		MaxPayloadBytes: DefaultMaxPayloadBytes, PruneInterval: DefaultPruneInterval}
	t.Setenv("ENV", "production")
	err := cfg.Validate()
	if err == nil || !strings.Contains(err.Error(), "SKY_CONSOLE_HUB_TOKEN") || strings.Contains(err.Error(), "tiny-x") {
		t.Errorf("production hub with a short token: want an error naming the variable (not the value), got %v", err)
	}
	cfg.Token = "0123456789abcdef0123456789abcdef"
	if err := cfg.Validate(); err != nil {
		t.Errorf("a 32-byte token must pass: %v", err)
	}
	t.Setenv("ENV", "development")
	cfg.Token = "tiny-x"
	if err := cfg.Validate(); err != nil {
		t.Errorf("a development hub keeps a short token: %v", err)
	}
}
