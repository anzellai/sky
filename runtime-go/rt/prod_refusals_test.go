//go:build !js

package rt

// A production process refuses to start with a test seam set
// (prod_refusals.go), and the refused list keeps up with every SKY_TEST_*
// variable the runtime reads.

import (
	"bytes"
	"go/ast"
	"go/parser"
	"go/token"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"testing"
)

func envOf(m map[string]string) func(string) string {
	return func(k string) string { return m[k] }
}

func TestProductionRefusesEveryTestSeam(t *testing.T) {
	all := append(append([]string{}, prodRefusedTestVars...), prodRefusedOtherVars...)
	for _, name := range all {
		var out bytes.Buffer
		code := -1
		refuseTestSeamsInProduction(envOf(map[string]string{name: "1", "ENV": "production"}), true, &out, func(c int) { code = c })
		if code != 1 {
			t.Fatalf("%s set in production: want exit 1, got %d", name, code)
		}
		if !strings.Contains(out.String(), name) || !strings.Contains(out.String(), "refusing to start") {
			t.Fatalf("%s: the refusal must name the variable: %q", name, out.String())
		}
	}
	for _, name := range []string{"SKY_TEST_MODE", "SKY_EMAIL_DRY_RUN", "SKY_LEAK_PROBE_TOKEN"} {
		code := -1
		refuseTestSeamsInProduction(envOf(map[string]string{name: "1"}), false, &bytes.Buffer{}, func(c int) { code = c })
		if code != -1 {
			t.Fatalf("%s outside production must not refuse", name)
		}
	}
	code := -1
	refuseTestSeamsInProduction(envOf(map[string]string{"SKY_TEST_POSTGRES_DSN": "x"}), true, &bytes.Buffer{}, func(c int) { code = c })
	if code != -1 {
		t.Fatal("a variable the runtime never reads must not refuse")
	}
	got := productionTestSeams(envOf(map[string]string{"SKY_TEST_SEED": "1", "SKY_EMAIL_DRY_RUN": "1"}), true)
	if strings.Join(got, ",") != "SKY_EMAIL_DRY_RUN,SKY_TEST_SEED" {
		t.Fatalf("every set seam must be named: %v", got)
	}
}

// A switch whose value turns it off is not a test seam. A CI script that
// keeps a production-like process out of test mode with SKY_TEST_MODE=0 (or
// SKY_EMAIL_DRY_RUN=0) was refused by v0.33.0, although the runtime reads
// both values as off (testModeValueOn, emailDryRun).
func TestProductionAcceptsAnOffSwitch(t *testing.T) {
	for _, v := range []string{"0", "false", " 0 "} {
		got := productionTestSeams(envOf(map[string]string{"SKY_TEST_MODE": v}), true)
		if len(got) != 0 {
			t.Fatalf("SKY_TEST_MODE=%q is off and must not refuse: %v", v, got)
		}
	}
	if got := productionTestSeams(envOf(map[string]string{"SKY_EMAIL_DRY_RUN": "0"}), true); len(got) != 0 {
		t.Fatalf("SKY_EMAIL_DRY_RUN=0 is off and must not refuse: %v", got)
	}
	got := productionTestSeams(envOf(map[string]string{"SKY_TEST_MODE": "true", "SKY_EMAIL_DRY_RUN": "1"}), true)
	if strings.Join(got, ",") != "SKY_EMAIL_DRY_RUN,SKY_TEST_MODE" {
		t.Fatalf("a switch that is on must still refuse: %v", got)
	}
}

func TestEmailDryRunNeverRunsInProduction(t *testing.T) {
	t.Setenv("SKY_EMAIL_DRY_RUN", "1")
	t.Setenv("ENV", "production")
	if emailDryRun() {
		t.Fatal("SKY_EMAIL_DRY_RUN must not skip sending in production")
	}
	t.Setenv("ENV", "development")
	if !emailDryRun() {
		t.Fatal("SKY_EMAIL_DRY_RUN must skip sending in development")
	}
}

// skyTestVarsRead returns every SKY_TEST_* string literal in the non-test Go
// files under root.
func skyTestVarsRead(t *testing.T, root string) []string {
	t.Helper()
	seen := map[string]bool{}
	fset := token.NewFileSet()
	err := filepath.Walk(root, func(p string, info os.FileInfo, err error) error {
		if err != nil {
			return err
		}
		if info.IsDir() || !strings.HasSuffix(p, ".go") || strings.HasSuffix(p, "_test.go") ||
			filepath.Base(p) == "prod_refusals.go" {
			return nil
		}
		f, perr := parser.ParseFile(fset, p, nil, parser.SkipObjectResolution)
		if perr != nil {
			return perr
		}
		ast.Inspect(f, func(n ast.Node) bool {
			lit, ok := n.(*ast.BasicLit)
			if !ok || lit.Kind != token.STRING {
				return true
			}
			if v, err := strconv.Unquote(lit.Value); err == nil && strings.HasPrefix(v, "SKY_TEST_") {
				seen[v] = true
			}
			return true
		})
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	var out []string
	for k := range seen {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}

func missingFromRefusals(read []string) []string {
	listed := map[string]bool{}
	for _, n := range prodRefusedTestVars {
		listed[n] = true
	}
	var missing []string
	for _, n := range read {
		if !listed[n] {
			missing = append(missing, n)
		}
	}
	return missing
}

func TestEveryRuntimeTestVarIsRefusedInProduction(t *testing.T) {
	read := skyTestVarsRead(t, "..")
	if len(read) == 0 {
		t.Fatal("the scan found no SKY_TEST_* reads at all; the scanner is broken")
	}
	if m := missingFromRefusals(read); len(m) != 0 {
		t.Fatalf("runtime reads SKY_TEST_* variables a production start does not refuse; add them to prodRefusedTestVars: %v", m)
	}
}

func TestTestVarGateFindsAPlantedRead(t *testing.T) {
	root := t.TempDir()
	src := "package rt\n\nimport \"os\"\n\nvar _ = os.Getenv(\"SKY_TEST_NEW_SEAM\")\n"
	if err := os.WriteFile(filepath.Join(root, "x.go"), []byte(src), 0o644); err != nil {
		t.Fatal(err)
	}
	if m := missingFromRefusals(skyTestVarsRead(t, root)); len(m) != 1 || m[0] != "SKY_TEST_NEW_SEAM" {
		t.Fatalf("the gate missed a planted SKY_TEST_* read: %v", m)
	}
}

// A shared secret shorter than 32 bytes is refused in production at start
// (v0.33.0): SKY_INGEST_TOKEN and SKY_CONSOLE_INTERNAL_TOKEN, like the hub's
// SKY_CONSOLE_HUB_TOKEN. The message names the variable, never its value.
func TestProductionShortTokensRefused(t *testing.T) {
	short := "tok-short-secret-value"
	long := "0123456789abcdef0123456789abcdef"
	env := map[string]string{"SKY_INGEST_TOKEN": short, "SKY_CONSOLE_INTERNAL_TOKEN": long, "ENV": "production"}
	getenv := func(k string) string { return env[k] }
	if got := productionShortTokens(getenv, true); len(got) != 1 || got[0] != "SKY_INGEST_TOKEN" {
		t.Fatalf("want SKY_INGEST_TOKEN refused, got %v", got)
	}
	if got := productionShortTokens(getenv, false); got != nil {
		t.Errorf("outside production nothing is refused, got %v", got)
	}
	env["SKY_CONSOLE_INTERNAL_TOKEN"] = "x"
	var b strings.Builder
	code := -1
	refuseShortTokensInProduction(getenv, true, &b, func(c int) { code = c })
	if code != 1 {
		t.Fatalf("exit code %d, want 1", code)
	}
	out := b.String()
	for _, want := range []string{"SKY_INGEST_TOKEN", "SKY_CONSOLE_INTERNAL_TOKEN", "32 bytes"} {
		if !strings.Contains(out, want) {
			t.Errorf("the refusal must name %q: %s", want, out)
		}
	}
	if strings.Contains(out, short) {
		t.Errorf("the refusal printed a token value: %s", out)
	}
	env["SKY_INGEST_TOKEN"], env["SKY_CONSOLE_INTERNAL_TOKEN"] = long, ""
	code = -1
	refuseShortTokensInProduction(getenv, true, &b, func(c int) { code = c })
	if code != -1 {
		t.Errorf("a 32-byte token must start")
	}
}

// Every operator shared secret is 32 bytes or more in production (v0.33.0):
// the console login token (also the console cookie's HKDF key), the admin /
// metrics token and its aliases, the hub token, the ingest and console
// internal tokens, and the GPU tier's service token. Before, only the ingest
// and internal tokens were checked, so ENV=production SKY_CONSOLE_TOKEN=a
// started and `a` opened the console.
func TestProductionShortTokensCoverEveryOperatorSecret(t *testing.T) {
	for _, name := range []string{
		"SKY_CONSOLE_TOKEN", "SKY_ADMIN_TOKEN", "SKY_METRICS_TOKEN", "SKY_CONSOLE_TOKEN_SECRET",
		"SKY_CONSOLE_HUB_TOKEN", "SKY_INGEST_TOKEN", "SKY_CONSOLE_INTERNAL_TOKEN", "SKY_AI_SERVE_TOKEN",
	} {
		getenv := envOf(map[string]string{name: "a", "ENV": "production"})
		if got := productionShortTokens(getenv, true); len(got) != 1 || got[0] != name {
			t.Errorf("%s=a in production: want it refused, got %v", name, got)
		}
		if got := productionShortTokens(getenv, false); got != nil {
			t.Errorf("%s=a outside production must keep working, got %v", name, got)
		}
	}
	if !SharedSecretTooShortInProduction("a", true) || SharedSecretTooShortInProduction("a", false) ||
		SharedSecretTooShortInProduction("0123456789abcdef0123456789abcdef", true) {
		t.Error("SharedSecretTooShortInProduction: want true only for a short value in production")
	}
}

// SKY_EMAIL_ENDPOINT_<PROVIDER> is a test override that sends a provider
// call, API key included, to another host. Production refuses it at start,
// and emailEndpoint ignores it in production whatever the provider name.
func TestEmailEndpointOverrideRefusedInProduction(t *testing.T) {
	for _, name := range []string{"SKY_EMAIL_ENDPOINT_RESEND", "SKY_EMAIL_ENDPOINT_SENDGRID", "SKY_EMAIL_ENDPOINT_SES"} {
		code := -1
		var out bytes.Buffer
		refuseTestSeamsInProduction(envOf(map[string]string{name: "http://127.0.0.1:9/x", "ENV": "production"}), true, &out, func(c int) { code = c })
		if code != 1 || !strings.Contains(out.String(), name) {
			t.Errorf("%s in production: want a refusal naming it, got %d %q", name, code, out.String())
		}
	}
	t.Setenv("SKY_EMAIL_ENDPOINT_RESEND", "http://127.0.0.1:9/x")
	t.Setenv("ENV", "production")
	if got := emailEndpoint("resend", "https://api.resend.com/emails"); got != "https://api.resend.com/emails" {
		t.Errorf("production must ignore the endpoint override, got %s", got)
	}
	t.Setenv("ENV", "development")
	if got := emailEndpoint("resend", "https://api.resend.com/emails"); got != "http://127.0.0.1:9/x" {
		t.Errorf("outside production the override still works for tests, got %s", got)
	}
}

// The GPU tier's service token (Serve.withToken or <PREFIX>_AI_SERVE_TOKEN)
// is checked when the tier starts, so a code value and a custom [env] prefix
// are covered too.
func TestAiServeTokenCheck(t *testing.T) {
	t.Setenv("ENV", "production")
	cfg := aiTierConfig{bind: "0.0.0.0:8080", token: "a"}
	if err := aiServeTokenCheck(cfg); err == nil || strings.Contains(err.Error(), `"a"`) {
		t.Errorf("a 1-byte service token in production: want a refusal without the value, got %v", err)
	}
	cfg.token = "0123456789abcdef0123456789abcdef"
	if err := aiServeTokenCheck(cfg); err != nil {
		t.Errorf("a 32-byte token must pass: %v", err)
	}
	cfg.token = ""
	if err := aiServeTokenCheck(cfg); err == nil {
		t.Error("no token on a public bind must still be refused")
	}
	t.Setenv("ENV", "development")
	cfg.token = "a"
	if err := aiServeTokenCheck(cfg); err != nil {
		t.Errorf("outside production a short token keeps working: %v", err)
	}
}

// A custom [env] prefix: <PREFIX>_ADMIN_TOKEN and <PREFIX>_AI_SERVE_TOKEN are
// checked when a listener starts, after the prefix is known.
func TestPrefixedShortSecrets(t *testing.T) {
	got := shortSecrets([]string{"FENCE_ADMIN_TOKEN", "FENCE_AI_SERVE_TOKEN"},
		envOf(map[string]string{"FENCE_ADMIN_TOKEN": "a", "FENCE_AI_SERVE_TOKEN": "0123456789abcdef0123456789abcdef"}), true)
	if len(got) != 1 || got[0] != "FENCE_ADMIN_TOKEN" {
		t.Errorf("want FENCE_ADMIN_TOKEN refused, got %v", got)
	}
	if names := prefixedSecretNames(func(s string) string { return "FENCE_" + s }); len(names) != 2 {
		t.Errorf("a custom prefix names two secrets, got %v", names)
	}
	if names := prefixedSecretNames(func(s string) string { return "SKY_" + s }); len(names) != 0 {
		t.Errorf("the default prefix is checked at init already, got %v", names)
	}
}

// The auto-generated console token in .sky/console-token is 32 bytes or
// more: a file whose trimmed content is shorter is replaced, not used.
// Before, the length was checked before trimming, so 31 characters and a
// newline passed.
func TestDevConsoleTokenFileIsAtLeast32Bytes(t *testing.T) {
	t.Chdir(t.TempDir())
	if err := os.MkdirAll(".sky", 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(".sky/console-token", []byte(strings.Repeat("a", 31)+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if tok := ensureDevConsoleToken(); len(tok) < 32 {
		t.Errorf("a 31-byte token file was used: %d bytes", len(tok))
	}
	if tok := ensureDevConsoleToken(); len(tok) < 32 {
		t.Errorf("the replacement token is %d bytes", len(tok))
	}
}
