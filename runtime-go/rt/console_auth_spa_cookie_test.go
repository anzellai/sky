package rt

import "testing"

// The consoleAuth callback of a Sky.Spa app reads its session from the
// request's cookies, as a route handler does. Over HTTPS the session cookie is
// `__Host-sky_spa`, which every handler sees as `sky_spa`
// (requestCookieMap). The console gate built its Request from the raw
// cookies, so behind an HTTPS proxy the callback saw no session and the
// signed-in admin got 403 "consoleAuth callback returned Nothing".
func TestConsoleAuthRequest_SeesTheSpaSessionCookieAsAHandlerDoes(t *testing.T) {
	restore := withEnvVars(t, "dev", "")
	defer restore()
	got := buildConsoleAuthRequest(spaReq(true, "__Host-sky_spa=tok")).Cookies
	if got["sky_spa"] != "tok" {
		t.Fatalf("over HTTPS the callback's sky_spa = %q, want the __Host-sky_spa value; cookies %v", got["sky_spa"], got)
	}
	// A plain sky_spa planted over HTTPS is refused here as in a handler.
	got = buildConsoleAuthRequest(spaReq(true, "sky_spa=planted")).Cookies
	if v, ok := got["sky_spa"]; ok {
		t.Fatalf("a planted plain sky_spa reached the callback over HTTPS: %q", v)
	}
	// Plain HTTP keeps the plain cookie.
	got = buildConsoleAuthRequest(spaReq(false, "sky_spa=tok")).Cookies
	if got["sky_spa"] != "tok" {
		t.Fatalf("over HTTP the callback's sky_spa = %q, want tok", got["sky_spa"])
	}
}
