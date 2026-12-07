package rt

import (
	"strings"
	"testing"
)

func secPairs(kv ...string) []any {
	out := []any{}
	for i := 0; i+1 < len(kv); i += 2 {
		out = append(out, T2[any, any]{V0: kv[i], V1: kv[i+1]})
	}
	return out
}

// Every builder's encoded value parses into its typed field.
func TestParseAppSecurityEveryKey(t *testing.T) {
	s, err := parseAppSecurity(securityPairsOf(secPairs(
		"maxBody", "1048576",
		"maxUpload", "20971520",
		"trustedProxies", "10.0.0.0/8\n127.0.0.1",
		"trustedProxyHops", "2",
		"hsts", "max-age=600; includeSubDomains",
		"csp", "default-src 'self'; img-src 'self' https://img.example.com",
		"frameAncestors", "'self'\nhttps://portal.example.com",
		"consoleEmbedOrigin", "https://ops.example.com",
		"session", "session",
		"publicRpc", "SignIn\nSearch",
		"clientInput", "QueryChanged",
		"rpcErrorDetail", "on",
		"eventRate", "20 60",
		"maxSessions", "10000",
		"recursionLimit", "64",
	)))
	if err != nil {
		t.Fatal(err)
	}
	if s.MaxBody != 1048576 || !s.MaxBodySet || s.MaxUpload != 20971520 ||
		len(s.TrustedProxies) != 2 || s.TrustedProxyHops != 2 ||
		s.Hsts != "max-age=600; includeSubDomains" || !strings.Contains(s.Csp, "img.example.com") ||
		len(s.FrameAncestors) != 2 || s.ConsoleEmbedOrigin != "https://ops.example.com" ||
		s.Session != "session" || len(s.PublicRpc) != 2 || s.ClientInput[0] != "QueryChanged" ||
		!s.RpcErrorDetail || s.EventRatePerSecond != 20 || s.EventRateBurst != 60 ||
		s.MaxSessions != 10000 || s.RecursionLimit != 64 {
		t.Fatalf("parsed %+v", s)
	}
}

// "off" stores an empty header with the Set flag on; a later call wins.
func TestParseAppSecurityOffAndLastWins(t *testing.T) {
	s, err := parseAppSecurity(securityPairsOf(secPairs(
		"hsts", "max-age=10", "hsts", "off", "csp", "off", "maxBody", "5", "maxBody", "7",
	)))
	if err != nil {
		t.Fatal(err)
	}
	if !s.HstsSet || s.Hsts != "" || !s.CspSet || s.Csp != "" || s.MaxBody != 7 {
		t.Fatalf("parsed %+v", s)
	}
}

// A value that would weaken or break a setting in silence is refused,
// naming the builder.
func TestParseAppSecurityRefusesBadValues(t *testing.T) {
	for _, c := range []struct{ key, value, want string }{
		{"maxBody", "-1", "withMaxBody"},
		{"maxUpload", "lots", "withMaxUpload"},
		{"trustedProxies", "example.com", "withTrustedProxies"},
		{"trustedProxyHops", "-2", "withTrustedProxyHops"},
		{"hsts", "max-age=x", "withHsts"},
		{"csp", "default-src 'self'; script-src *, evil", "withCsp"},
		{"csp", "default-src 'self'; img-src https://a.com\r\nX: y", "withCsp"},
		{"csp", "default-src 'self'; report-uri x", "withCsp"},
		{"frameAncestors", "https://a.com;script-src", "withFrameAncestors"},
		{"consoleEmbedOrigin", "https://a.com/path", "withConsoleEmbedOrigin"},
		{"session", "a b", "withSession"},
		{"publicRpc", "Sign-In", "withPublicRpc"},
		{"eventRate", "0 5", "withEventRate"},
		{"maxSessions", "0", "withMaxSessions"},
		{"nope", "1", "unknown"},
	} {
		_, err := parseAppSecurity([]securityPair{{c.key, c.value}})
		if err == nil || !strings.Contains(err.Error(), c.want) {
			t.Errorf("%s=%q: got %v, want an error naming %s", c.key, c.value, err, c.want)
		}
	}
}

// The install Task stores the settings process-wide, and a bad value is the
// Task's Err (nothing stored).
func TestInstallSecurityTask(t *testing.T) {
	saved := AppSecurityConfig()
	t.Cleanup(func() { setAppSecurity(saved) })
	ok := Std_App_installSecurity(secPairs("maxSessions", "3")).(func() any)()
	if _, isOk := ok.(SkyResult[any, any]); !isOk || AppSecurityConfig().MaxSessions != 3 {
		t.Fatalf("install: %#v, config %+v", ok, AppSecurityConfig())
	}
	bad := Std_Server_installSecurity(secPairs("maxSessions", "0")).(func() any)()
	if r, _ := bad.(SkyResult[any, any]); r.Tag == 0 || AppSecurityConfig().MaxSessions != 3 {
		t.Fatalf("bad install: %#v, config %+v", bad, AppSecurityConfig())
	}
}

// Route settings are kept by METHOD + pattern, and the route passes through.
func TestRouteSecurity(t *testing.T) {
	r := Server_get("/sec-test-upload", nil)
	r = Server_withMaxUpload(1234, Server_withMaxBody(99, Server_crossSitePost(r)))
	if _, ok := r.(SkyRoute); !ok {
		t.Fatalf("route changed type: %T", r)
	}
	got := RouteSecurityConfig("GET", "/sec-test-upload")
	if got.MaxBody != 99 || got.MaxUpload != 1234 || !got.CrossSitePost {
		t.Fatalf("route config %+v", got)
	}
}

func TestRedirectLocal(t *testing.T) {
	for in, want := range map[string]string{
		"/account?x=1":       "/account?x=1",
		"https://evil.test/": "/",
		"//evil.test":        "/",
		"/\\evil.test":       "/",
		"/a\r\nb":            "/",
		"":                   "/",
	} {
		got := Server_redirectLocal(in).(SkyResponse).Headers["Location"]
		if got != want {
			t.Errorf("redirectLocal(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestClientIpAndHeaderValues(t *testing.T) {
	req := SkyRequest{RemoteAddr: "[2001:db8::1]:443", Headers: map[string]any{"X-Thing": "a"}}
	if got := Server_clientIp(req); got != "2001:db8::1" {
		t.Errorf("clientIp = %v", got)
	}
	if got := Server_clientIp(SkyRequest{RemoteAddr: "192.0.2.7:5000"}); got != "192.0.2.7" {
		t.Errorf("clientIp = %v", got)
	}
	if got := Server_headerValues("x-thing", req).([]any); len(got) != 1 || got[0] != "a" {
		t.Errorf("headerValues = %v", got)
	}
}
