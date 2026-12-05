package rt

import (
	"bytes"
	"log"
	"os"
	"strings"
	"sync"
	"testing"
)

// v0.33.0: two fixes that shipped without a test. Each test fails if its fix
// is deleted.

// The fixed-cost PBKDF2 functions warn once that they are deprecated.
func TestLegacyPbkdfFunctionsWarnDeprecated(t *testing.T) {
	var buf bytes.Buffer
	old := log.Writer()
	log.SetOutput(&buf)
	t.Cleanup(func() { log.SetOutput(old) })
	salt := strings.Repeat("s", 16)

	for _, derive := range []struct {
		name string
		run  func()
	}{
		{"aesKeyFromPassword", func() { Crypto_aesKeyFromPassword(Secret{v: "pw"}, salt) }},
		{"chachaKeyFromPassword", func() { Crypto_chachaKeyFromPassword(Secret{v: "pw"}, salt) }},
	} {
		buf.Reset()
		legacyPbkdfWarning = sync.Once{}
		derive.run()
		if !strings.Contains(buf.String(), "deprecated") || !strings.Contains(buf.String(), "keyFromPasswordStrong") {
			t.Errorf("Crypto.%s must warn that it is deprecated and name keyFromPasswordStrong, logged %q", derive.name, buf.String())
		}
		buf.Reset()
		derive.run()
		if strings.Contains(buf.String(), "deprecated") {
			t.Errorf("Crypto.%s must warn once per process, warned again", derive.name)
		}
	}
}

// System.isProduction is the runtime's own production predicate.
func TestSystemIsProductionIsTheRuntimePredicate(t *testing.T) {
	clearBindEnv(t)
	for _, c := range []struct {
		env  string
		want bool
	}{
		{"", false}, {"dev", false}, {"development", false}, {"local", false},
		{"production", true}, {"staging", true},
	} {
		if c.env == "" {
			os.Unsetenv("ENV")
		} else {
			os.Setenv("ENV", c.env)
		}
		got, ok := System_isProduction(nil).(bool)
		if !ok || got != c.want || got != productionFromEnv() {
			t.Errorf("ENV=%q: System.isProduction () = %v, want %v (productionFromEnv %v)", c.env, got, c.want, productionFromEnv())
		}
	}
	src, err := os.ReadFile("../../sky-stdlib/Sky/Core/System.sky")
	if err != nil {
		t.Fatalf("read the System module: %v", err)
	}
	if !strings.Contains(string(src), "isProduction : () -> Bool") || !strings.Contains(string(src), `Ffi.kernel "System_isProduction"`) {
		t.Fatalf("Sky.Core.System must declare isProduction : () -> Bool bound to the System_isProduction kernel")
	}
}
