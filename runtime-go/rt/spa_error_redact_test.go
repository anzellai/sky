package rt

import (
	"regexp"
	"testing"
)

// The client may see an error's full text in development, and in production
// only when the app set App.withRpcErrorDetail (v0.33.0 P10a).
func TestErrorClientDetail_DevFullProductionRedactedOptIn(t *testing.T) {
	saved := AppSecurityConfig()
	t.Cleanup(func() { setAppSecurity(saved) })
	t.Setenv("SKY_ENV", "")

	setAppSecurity(AppSecurity{})
	t.Setenv("ENV", "")
	if Error_clientDetail(nil) != true {
		t.Fatal("no ENV is development: the client gets the full text")
	}
	t.Setenv("ENV", "dev")
	if Error_clientDetail(nil) != true {
		t.Fatal("ENV=dev is development: the client gets the full text")
	}
	t.Setenv("ENV", "production")
	if Error_clientDetail(nil) != false {
		t.Fatal("production without App.withRpcErrorDetail must redact")
	}
	setAppSecurity(AppSecurity{RpcErrorDetail: true})
	if Error_clientDetail(nil) != true {
		t.Fatal("App.withRpcErrorDetail opts a production app in to the full text")
	}
}

// Each redaction gets its own reference, 12 hex digits, which the client
// shows and the server log carries beside the full text.
func TestErrorLogForRef_DistinctHexReferences(t *testing.T) {
	re := regexp.MustCompile(`^[0-9a-f]{12}$`)
	seen := map[string]bool{}
	for i := 0; i < 64; i++ {
		r, ok := Error_logForRef("IO: secret").(string)
		if !ok || !re.MatchString(r) {
			t.Fatalf("reference %q is not 12 hex digits", r)
		}
		if seen[r] {
			t.Fatalf("reference %q repeated", r)
		}
		seen[r] = true
	}
}
