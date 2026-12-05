package rt

// v0.33.0: every credential argument of the stdlib is a Sky `Secret`
// (Std.Auth passwords and tokens, Middleware.withBasicAuth's password,
// Std.Email's API keys, SES secret and SMTP password). The kernels unwrap the
// Secret themselves. `%v` of a Secret is its redacted form, so a kernel that
// stringified the argument would compare against, or send, "<secret>" and
// never the real value. These tests pass a Secret and require the real value
// to be used.

import (
	"testing"
)

func TestCredentialSecret_BasicAuthComparesTheRevealedPassword(t *testing.T) {
	reached := false
	mw := Middleware_withBasicAuth("admin", Secret{v: "s3cret-pass"}, baInner(&reached)).(func(any) any)
	req := SkyRequest{Method: "GET", Path: "/p", Headers: map[string]any{"Authorization": basicHeader("admin", "s3cret-pass")}}
	res := anyTaskInvoke(mw(req))
	resp, _ := res.OkValue.(SkyResponse)
	if !reached || resp.Status != 200 {
		t.Fatalf("the right password given as a Secret must reach the handler: status %d reached %v", resp.Status, reached)
	}
	reached = false
	redacted := Secret{v: "s3cret-pass"}.String()
	req = SkyRequest{Method: "GET", Path: "/p", Headers: map[string]any{"Authorization": basicHeader("admin", redacted)}}
	res = anyTaskInvoke(mw(req))
	if reached {
		t.Fatalf("the redacted form %q of the Secret must not be accepted as the password", redacted)
	}
}

func TestCredentialSecret_HashAndVerifyAPasswordSecret(t *testing.T) {
	pw := Secret{v: "correct horse 42"}
	h := Auth_hashPassword(pw).(SkyResult[any, any])
	if h.Tag != 0 {
		t.Fatalf("hashPassword of a Secret failed: %v", h.ErrValue)
	}
	hash := h.OkValue.(string)
	ok := Auth_verifyPassword(pw, hash).(SkyResult[any, any])
	if ok.Tag != 0 || ok.OkValue != true {
		t.Fatalf("verifyPassword of the same Secret must match, got %v", ok)
	}
	// The hash is of the revealed text, never of the redacted form.
	bad := Auth_verifyPassword(Secret{v: Secret{v: "x"}.String()}, hash).(SkyResult[any, any])
	if bad.OkValue == true {
		t.Fatal("the redacted form must not match the hash")
	}
	st := Auth_passwordStrength(pw).(SkyResult[any, any])
	if st.Tag != 0 {
		t.Fatalf("passwordStrength of a Secret failed: %v", st.ErrValue)
	}
}

func TestCredentialSecret_VerifyTokenTakesASecretToken(t *testing.T) {
	signed := Auth_signToken(Secret{v: goodSecret}, map[string]any{"sub": "u1"}, 60).(SkyResult[any, any])
	if signed.Tag != 0 {
		t.Fatalf("signToken failed: %v", signed.ErrValue)
	}
	tok := signed.OkValue.(string)
	got := Auth_verifyTokenT(Secret{v: goodSecret}, Secret{v: tok}).(SkyResult[any, any])
	if got.Tag != 0 {
		t.Fatalf("verifyToken with a Secret token failed: %v", got.ErrValue)
	}
}

func TestCredentialSecret_EmailReadsTheRevealedKey(t *testing.T) {
	if k := credentialOf([]any{Secret{v: "re_live_key"}}, 0); k != "re_live_key" {
		t.Fatalf("an API key given as a Secret must be read as its text, got %q", k)
	}
	cfg := map[string]any{"region": "eu-west-1", "key": "AKIA", "secret": Secret{v: "aws-secret"}}
	if s := secretReveal(recordField(cfg, "Secret", "secret")); s != "aws-secret" {
		t.Fatalf("the SES secret must be read as its text, got %q", s)
	}
}
