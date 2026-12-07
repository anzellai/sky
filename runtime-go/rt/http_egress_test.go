//go:build !js

package rt

// http_egress_test.go — the egress policy (http_egress.go, v0.33.0 P11).
//
// None of these tests connects to a metadata or private address: a refused
// dial is refused before connect, and the allowed cases use loopback test
// servers.

import (
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

// egressRefusal requires r to be an Err with the http / EgressRefused domain
// failure and returns it.
func egressRefusal(t *testing.T, what string, r SkyResult[any, any]) DomainFailure {
	t.Helper()
	if r.Tag == 0 {
		t.Fatalf("%s: the request was not refused: %+v", what, r.OkValue)
	}
	f, ok := DomainOf(r.ErrValue)
	if !ok || f.Domain != "http" || f.Code != "EgressRefused" {
		t.Fatalf("%s: want the http / EgressRefused failure, got %v", what, r.ErrValue)
	}
	if tag, _ := errorKindTagOf(r.ErrValue); tag != errKindPermissionDenied {
		t.Fatalf("%s: want PermissionDenied, got kind %d", what, tag)
	}
	return f
}

// stubLookup replaces the egress resolver for one test.
func stubLookup(t *testing.T, fn func(host string) []netip.Addr) {
	t.Helper()
	old := egressLookup
	egressLookup = func(_ context.Context, host string) ([]netip.Addr, error) {
		if a := fn(host); a != nil {
			return a, nil
		}
		return old(context.Background(), host)
	}
	t.Cleanup(func() { egressLookup = old })
}

func egressRecord(url string, egress map[string]any) map[string]any {
	rec := map[string]any{"method": "GET", "url": url, "body": "", "headers": map[string]any{}}
	if egress != nil {
		rec["egress"] = egress
	}
	return rec
}

func TestEgressMetadataRefusedThroughHttp(t *testing.T) {
	t.Setenv("SKY_TEST_MODE", "")
	for _, u := range []string{
		"http://169.254.169.254/latest/meta-data/",
		"http://[fd00:ec2::254]/latest/meta-data/",
		"http://100.100.100.200/latest/meta-data/",
		"http://[::ffff:169.254.169.254]/",
		"http://[64:ff9b::a9fe:a9fe]/",
		"http://[fe80::1]/",
	} {
		r := anyTaskInvoke(Http_request(egressRecord(u, nil)))
		f := egressRefusal(t, "Http.request "+u, r)
		if v, _ := f.Attr("reason"); v != "metadata" {
			t.Fatalf("%s: reason %q", u, v)
		}
		egressRefusal(t, "Http.get "+u, anyTaskInvoke(Http_get(u)))
		egressRefusal(t, "Http.post "+u, anyTaskInvoke(Http_post(u, "{}")))
	}
}

func TestEgressMetadataRefusedByName(t *testing.T) {
	stubLookup(t, func(host string) []netip.Addr {
		if host == "metadata.google.internal" {
			return []netip.Addr{netip.MustParseAddr("169.254.169.254")}
		}
		return nil
	})
	r := anyTaskInvoke(Http_request(egressRecord("http://metadata.google.internal/computeMetadata/v1/", nil)))
	egressRefusal(t, "Http.request metadata.google.internal", r)
}

func TestEgressMetadataRefusedThroughStream(t *testing.T) {
	r := anyTaskInvoke(HttpStream_open(egressRecord("http://169.254.169.254/stream", nil)))
	egressRefusal(t, "Http.Stream.open", r)
}

func TestEgressMetadataRefusedThroughWebSocket(t *testing.T) {
	r := anyTaskInvoke(WebSocket_connect("ws://169.254.169.254/socket"))
	egressRefusal(t, "WebSocket.connect", r)
}

func TestEgressMetadataRefusedThroughAiCompatibleURL(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	_, _, err := aiPostOnce(ctx, "http://169.254.169.254/v1/chat/completions", "k", true, "{}")
	if err == nil || !strings.Contains(err.Error(), "refused") || !strings.Contains(err.Error(), "metadata") {
		t.Fatalf("a Std.Ai compatible URL on the metadata address was not refused: %v", err)
	}
}

// v0.33.0: metadata refusal has no opt-out a program can reach. A request
// record that carries an allowMetadata field (as the pre-release
// Http.allowMetadata wrote it) is still refused at the dial.
func TestEgressRecordCannotOpenMetadata(t *testing.T) {
	rec := egressRecord("http://169.254.169.254/latest/meta-data/", map[string]any{"allowMetadata": true, "AllowMetadata": true})
	if p := httpEgressFromRecord(rec); p.allowMetadata {
		t.Fatal("a request record opened the metadata address")
	}
	r := anyTaskInvoke(Http_request(rec))
	egressRefusal(t, "Http.request", r)
}

// The stdlib-only kernel is the one path that reaches a metadata address. It
// opens metadata only: under publicOnly a private address stays refused.
func TestEgressRequestMetadataKernelOptIn(t *testing.T) {
	p := egressPolicy{allowMetadata: true}
	if err := p.rule().check(netip.MustParseAddr("169.254.169.254")); err != nil {
		t.Fatalf("allowMetadata did not open the metadata address: %v", err)
	}
	// The kernel sets the policy itself; the dial reaches the network layer
	// (no egress refusal), whatever the record says.
	t.Setenv("SKY_TEST_MODE", "")
	rec := egressRecord("http://169.254.169.254:1/", nil)
	rec["timeout"] = 300
	r := anyTaskInvoke(Egress_requestMetadata(rec))
	if tag, _, _ := anyResultView(r); tag == 0 {
		t.Fatal("expected a network error from the unroutable port")
	}
	if msg := extractErrMsg(r); strings.Contains(msg, "refused: a cloud metadata") {
		t.Fatalf("Egress_requestMetadata was refused by the egress policy: %s", msg)
	}
	// The same record through the public kernel is refused at the dial.
	egressRefusal(t, "Http.request", anyTaskInvoke(Http_request(rec)))
	// It opens metadata only: under publicOnly a private address stays refused.
	p.mode = egressModePublic
	if err := p.rule().check(netip.MustParseAddr("10.0.0.1")); err == nil {
		t.Fatal("allowMetadata opened a private address under publicOnly")
	}
	// The default policy refuses it.
	if err := (egressPolicy{}).rule().check(netip.MustParseAddr("169.254.169.254")); err == nil {
		t.Fatal("the default policy allowed the metadata address")
	}
}

func TestEgressPublicOnlyRefusesPrivate(t *testing.T) {
	r := anyTaskInvoke(Http_request(egressRecord("http://10.0.0.1/", map[string]any{"publicOnly": true})))
	f := egressRefusal(t, "publicOnly 10.0.0.1", r)
	if v, _ := f.Attr("address"); v != "10.0.0.1" {
		t.Fatalf("address %q", v)
	}
	for _, a := range []string{"127.0.0.1", "192.168.1.1", "172.16.0.1", "100.64.0.1", "fc00::1", "::1", "0.0.0.0"} {
		if err := (egressDialRule{publicOnly: true}).check(netip.MustParseAddr(a)); err == nil {
			t.Errorf("publicOnly allowed %s", a)
		}
	}
	if err := (egressDialRule{publicOnly: true}).check(netip.MustParseAddr("93.184.216.34")); err != nil {
		t.Errorf("publicOnly refused a public address: %v", err)
	}
}

func TestEgressEnvPublicAndAllowPrivate(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { w.Write([]byte("ok")) }))
	defer srv.Close()

	// The default allows loopback.
	if r := anyTaskInvoke(Http_request(egressRecord(srv.URL, nil))); r.Tag != 0 {
		t.Fatalf("the default policy refused loopback: %v", r.ErrValue)
	}
	// SKY_HTTP_EGRESS=public turns the check on.
	t.Setenv("SKY_HTTP_EGRESS", "public")
	egressRefusal(t, "SKY_HTTP_EGRESS=public loopback", anyTaskInvoke(Http_request(egressRecord(srv.URL, nil))))
	// A misspelt value fails closed.
	t.Setenv("SKY_HTTP_EGRESS", "pubic")
	egressRefusal(t, "SKY_HTTP_EGRESS misspelt", anyTaskInvoke(Http_request(egressRecord(srv.URL, nil))))
	// Http.allowPrivate (code) wins over the env.
	t.Setenv("SKY_HTTP_EGRESS", "public")
	if r := anyTaskInvoke(Http_request(egressRecord(srv.URL, map[string]any{"allowPrivate": true}))); r.Tag != 0 {
		t.Fatalf("allowPrivate did not open loopback under SKY_HTTP_EGRESS=public: %v", r.ErrValue)
	}
	// publicOnly wins over allowPrivate.
	egressRefusal(t, "publicOnly + allowPrivate", anyTaskInvoke(Http_request(egressRecord(srv.URL, map[string]any{"allowPrivate": true, "publicOnly": true}))))
	// The managed engine's client is pinned to loopback and ignores the env.
	resp, err := aiEngineClient.Get(srv.URL)
	if err != nil {
		t.Fatalf("the engine client was cut off from loopback by SKY_HTTP_EGRESS=public: %v", err)
	}
	resp.Body.Close()
}

func TestEgressEngineClientIsLoopbackOnly(t *testing.T) {
	_, err := aiEngineClient.Get("http://10.0.0.1:1/health")
	var ref *EgressRefusedError
	if !errors.As(err, &ref) || ref.Reason != "not-loopback" {
		t.Fatalf("the engine client dialled a non-loopback address: %v", err)
	}
}

func TestEgressRedirectDropsSecretsCrossOrigin(t *testing.T) {
	var mu sync.Mutex
	var got http.Header
	other := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		got = r.Header.Clone()
		mu.Unlock()
		w.Write([]byte("landed"))
	}))
	defer other.Close()
	var sameHits atomic.Int32
	var sameGot http.Header
	origin := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/away":
			http.Redirect(w, r, other.URL+"/landing", http.StatusFound)
		case "/home":
			http.Redirect(w, r, "/kept", http.StatusFound)
		case "/kept":
			sameHits.Add(1)
			mu.Lock()
			sameGot = r.Header.Clone()
			mu.Unlock()
			w.Write([]byte("kept"))
		}
	}))
	defer origin.Close()

	headers := map[string]any{
		"X-Api-Key":     "sk-secret",
		"Authorization": "Bearer tok",
		"Cookie":        "sid=1",
		"X-Trace":       "keep-me",
	}
	egress := map[string]any{"secretHeaders": []any{"X-Api-Key"}}
	rec := egressRecord(origin.URL+"/away", egress)
	rec["headers"] = headers
	r := anyTaskInvoke(Http_request(rec))
	if r.Tag != 0 {
		t.Fatalf("redirected request failed: %v", r.ErrValue)
	}
	mu.Lock()
	for _, h := range []string{"X-Api-Key", "Authorization", "Cookie"} {
		if v := got.Get(h); v != "" {
			t.Errorf("a redirect to another origin carried %s: %q", h, v)
		}
	}
	if got.Get("X-Trace") != "keep-me" {
		t.Errorf("a header not marked secret was dropped: %v", got)
	}
	mu.Unlock()

	// A same-origin redirect keeps them.
	rec = egressRecord(origin.URL+"/home", egress)
	rec["headers"] = headers
	if r := anyTaskInvoke(Http_request(rec)); r.Tag != 0 || sameHits.Load() != 1 {
		t.Fatalf("same-origin redirect failed: %+v", r)
	}
	mu.Lock()
	if sameGot.Get("X-Api-Key") != "sk-secret" || sameGot.Get("Authorization") != "Bearer tok" {
		t.Errorf("a same-origin redirect dropped the secret headers: %v", sameGot)
	}
	mu.Unlock()

	// The default policy (no secretHeaders) still drops Authorization and
	// Cookie across origins.
	rec = egressRecord(origin.URL+"/away", nil)
	rec["headers"] = headers
	if r := anyTaskInvoke(Http_request(rec)); r.Tag != 0 {
		t.Fatalf("redirect failed: %v", r.ErrValue)
	}
	mu.Lock()
	if got.Get("Authorization") != "" || got.Get("Cookie") != "" {
		t.Errorf("the default policy carried Authorization or Cookie across origins: %v", got)
	}
	mu.Unlock()
}

func TestEgressRedirectToMetadataRefused(t *testing.T) {
	origin := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		http.Redirect(w, r, "http://169.254.169.254/latest/meta-data/", http.StatusFound)
	}))
	defer origin.Close()
	egressRefusal(t, "redirect to metadata", anyTaskInvoke(Http_request(egressRecord(origin.URL, nil))))
}

func TestEgressUserinfoGoesToTheRealHost(t *testing.T) {
	// `http://localhost:@evil.example` names the host evil.example; the
	// "localhost:" part is userinfo. The check must be on evil.example's
	// address, never on "localhost".
	var asked []string
	stubLookup(t, func(host string) []netip.Addr {
		asked = append(asked, host)
		if host == "evil.example" {
			return []netip.Addr{netip.MustParseAddr("10.0.0.1")}
		}
		return nil
	})
	r := anyTaskInvoke(Http_request(egressRecord("http://localhost:@evil.example/", map[string]any{"publicOnly": true})))
	f := egressRefusal(t, "userinfo URL", r)
	if v, _ := f.Attr("address"); v != "10.0.0.1" {
		t.Fatalf("the check ran on %q, not on evil.example's address", v)
	}
	for _, h := range asked {
		if h == "localhost" {
			t.Fatalf("the userinfo was resolved as the host")
		}
	}
	// The same URL to the metadata address is refused even without publicOnly.
	stubLookup(t, func(host string) []netip.Addr {
		if host == "evil.example" {
			return []netip.Addr{netip.MustParseAddr("169.254.169.254")}
		}
		return nil
	})
	egressRefusal(t, "userinfo URL to metadata", anyTaskInvoke(Http_request(egressRecord("http://localhost:@evil.example/", nil))))
}

func TestEgressDNSRebindingCaughtAtDial(t *testing.T) {
	// The first answer is public (what an app that validates the host sees),
	// the second is the metadata address (what the dial would use).
	var calls atomic.Int32
	stubLookup(t, func(host string) []netip.Addr {
		if host != "rebind.example" {
			return nil
		}
		if calls.Add(1) == 1 {
			return []netip.Addr{netip.MustParseAddr("93.184.216.34")}
		}
		return []netip.Addr{netip.MustParseAddr("169.254.169.254")}
	})
	// The app's own validation sees a public address.
	first, _ := egressLookup(context.Background(), "rebind.example")
	if len(first) != 1 || egressIsMetadata(first[0]) || egressIsPrivate(first[0]) {
		t.Fatalf("stub: first answer %v", first)
	}
	r := anyTaskInvoke(Http_request(egressRecord("http://rebind.example/", nil)))
	f := egressRefusal(t, "DNS rebinding", r)
	if v, _ := f.Attr("address"); v != "169.254.169.254" {
		t.Fatalf("address %q", v)
	}
}

func TestEgressControlHookChecksTheSocketAddress(t *testing.T) {
	// The Control hook is the last check: dialling an address straight through
	// the inner dialer (bypassing resolve) is still refused.
	d := skyDialer(egressDialRule{})
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	_, err := d.inner.DialContext(ctx, "tcp", "169.254.169.254:80")
	var ref *EgressRefusedError
	if !errors.As(err, &ref) || ref.Reason != "metadata" {
		t.Fatalf("the Control hook let a metadata dial through: %v", err)
	}
}

func TestEgressPoolsArePerPolicy(t *testing.T) {
	tr := newSkyEgressTransport(nil)
	a := tr.pool(egressPolicy{allowMetadata: true}.rule())
	b := tr.pool(egressPolicy{}.rule())
	if a == b {
		t.Fatal("a request with allowMetadata shares a connection pool with one without it")
	}
}

// App.withPublicEgress (and its Std.Live / Sky.Http.Server twins) turns the
// public-only check on for the whole process, as SKY_HTTP_EGRESS=public does.
// The env var can only add to it: "default" or "" never turns off what the
// builder set. Http.allowPrivate keeps opening private ranges per request,
// and metadata addresses stay refused.
func TestEgressAppBuilderTurnsPublicOnForTheProcess(t *testing.T) {
	saved := AppSecurityConfig()
	t.Cleanup(func() { setAppSecurity(saved) })
	setAppSecurity(AppSecurity{})
	t.Setenv("SKY_HTTP_EGRESS", "")

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { w.Write([]byte("ok")) }))
	defer srv.Close()
	if r := anyTaskInvoke(Http_request(egressRecord(srv.URL, nil))); r.Tag != 0 {
		t.Fatalf("the default policy refused loopback: %v", r.ErrValue)
	}

	// The Sky.Spa split backend's boot step (App.applySecurity).
	if r, _ := Std_App_installSecurity(secPairs("publicEgress", "on")).(func() any)().(SkyResult[any, any]); r.Tag != 0 {
		t.Fatalf("install publicEgress: %v", r.ErrValue)
	}
	if !AppSecurityConfig().PublicEgress {
		t.Fatalf("the setting was not stored: %+v", AppSecurityConfig())
	}
	egressRefusal(t, "App.withPublicEgress loopback", anyTaskInvoke(Http_request(egressRecord(srv.URL, nil))))
	if !(egressPolicy{}).rule().publicOnly {
		t.Fatal("the default policy's dial rule is not public-only under App.withPublicEgress")
	}

	// The env var cannot turn it off.
	for _, v := range []string{"", "default", "DEFAULT"} {
		t.Setenv("SKY_HTTP_EGRESS", v)
		egressRefusal(t, "App.withPublicEgress with SKY_HTTP_EGRESS="+v, anyTaskInvoke(Http_request(egressRecord(srv.URL, nil))))
	}
	t.Setenv("SKY_HTTP_EGRESS", "")

	// Http.allowPrivate still opens a private range for one request.
	if r := anyTaskInvoke(Http_request(egressRecord(srv.URL, map[string]any{"allowPrivate": true}))); r.Tag != 0 {
		t.Fatalf("allowPrivate did not open loopback under App.withPublicEgress: %v", r.ErrValue)
	}
	// Metadata stays refused, allowPrivate or not.
	if err := (egressPolicy{mode: egressModePrivate}).rule().check(netip.MustParseAddr("169.254.169.254")); err == nil {
		t.Fatal("allowPrivate opened the metadata address under App.withPublicEgress")
	}
	// The managed engine's client stays pinned to loopback.
	resp, err := aiEngineClient.Get(srv.URL)
	if err != nil {
		t.Fatalf("the engine client was cut off from loopback by App.withPublicEgress: %v", err)
	}
	resp.Body.Close()

	// The Sky.Live path (Live.app / Std.App web targets) and Server.listenWith
	// install it the same way.
	setAppSecurity(AppSecurity{})
	if err := installLiveSecurity(Std_App_liveWithSecurity(secPairs("publicEgress", "on"), map[string]any{})); err != nil {
		t.Fatal(err)
	}
	egressRefusal(t, "Live.withPublicEgress loopback", anyTaskInvoke(Http_request(egressRecord(srv.URL, nil))))
	setAppSecurity(AppSecurity{})
	if r, _ := Std_Server_installSecurity(secPairs("publicEgress", "on")).(func() any)().(SkyResult[any, any]); r.Tag != 0 {
		t.Fatalf("Server install publicEgress: %v", r.ErrValue)
	}
	egressRefusal(t, "Server.withPublicEgress loopback", anyTaskInvoke(Http_request(egressRecord(srv.URL, nil))))

	// A value other than "on" is refused, naming the builder.
	if _, err := parseAppSecurity([]securityPair{{"publicEgress", "off"}}); err == nil || !strings.Contains(err.Error(), "withPublicEgress") {
		t.Fatalf("publicEgress=off: got %v, want an error naming withPublicEgress", err)
	}
}
