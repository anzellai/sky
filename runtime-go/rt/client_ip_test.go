//go:build !js

package rt

// client_ip_test.go — who the client is (v0.33.0, P5): the trust set, the
// client-address rule, the joined header lists and the bounded rate limiters.

import (
	"net"
	"net/http"
	"net/http/httptest"
	"strconv"
	"strings"
	"testing"
	"time"

	"sky-app/rt/telemetry"
)

// captureLogLines returns a reader of the log messages emitted (logEmit)
// since the call.
func captureLogLines(t *testing.T) func() string {
	t.Helper()
	start := time.Now()
	return func() string {
		var b strings.Builder
		for _, e := range telemetry.Default().RecentLogs(100000) {
			if !e.TS.Before(start) {
				b.WriteString(e.Message)
				b.WriteString("\n")
			}
		}
		return b.String()
	}
}

// withProxyTrust pins the trust set for one test.
func withProxyTrust(t *testing.T, tr proxyTrust) {
	t.Helper()
	proxyTrustOverride.Store(&tr)
	t.Cleanup(func() { proxyTrustOverride.Store(nil) })
}

func TestResolveClientIP_Table(t *testing.T) {
	cidr := func(list ...string) proxyTrust { return resolveProxyTrust(list, true, 0, false, "", "") }
	hops := func(n int) proxyTrust { return resolveProxyTrust(nil, false, n, true, "", "") }
	cases := []struct {
		name   string
		trust  proxyTrust
		peer   string
		xff    []string
		realIP string
		want   string
	}{
		{"no trust: peer, port stripped", proxyTrust{}, "203.0.113.9:5555", nil, "", "203.0.113.9"},
		{"no trust: spoofed XFF ignored", proxyTrust{}, "203.0.113.9:5555", []string{"1.1.1.1"}, "", "203.0.113.9"},
		{"no trust: spoofed X-Real-Ip ignored", proxyTrust{}, "203.0.113.9:5555", nil, "1.1.1.1", "203.0.113.9"},
		{"no trust: IPv6 peer", proxyTrust{}, "[2001:db8::1]:443", nil, "", "2001:db8::1"},
		{"trusted proxy: rightmost hop", cidr("10.0.0.0/8"), "10.0.0.2:80", []string{"198.51.100.7"}, "", "198.51.100.7"},
		{"trusted proxy: spoofed leftmost ignored", cidr("10.0.0.0/8"), "10.0.0.2:80", []string{"6.6.6.6, 198.51.100.7"}, "", "198.51.100.7"},
		{"trusted proxy: multi-line, client line first", cidr("10.0.0.0/8"), "10.0.0.2:80", []string{"6.6.6.6", "198.51.100.7"}, "", "198.51.100.7"},
		{"trusted chain skipped", cidr("10.0.0.0/8"), "10.0.0.2:80", []string{"198.51.100.7, 10.1.1.1, 10.2.2.2"}, "", "198.51.100.7"},
		{"hop with port", cidr("10.0.0.0/8"), "10.0.0.2:80", []string{"198.51.100.7:4711"}, "", "198.51.100.7"},
		{"IPv6 hop in brackets with port", cidr("10.0.0.0/8"), "10.0.0.2:80", []string{"[2001:db8::7]:4711"}, "", "2001:db8::7"},
		{"untrusted peer with XFF", cidr("10.0.0.0/8"), "203.0.113.9:1", []string{"198.51.100.7"}, "", "203.0.113.9"},
		{"garbage rightmost: nearest trusted", cidr("10.0.0.0/8"), "10.0.0.2:80", []string{"198.51.100.7, nonsense"}, "", "10.0.0.2"},
		{"all hops trusted: leftmost", cidr("10.0.0.0/8"), "10.0.0.2:80", []string{"10.9.9.9, 10.8.8.8"}, "", "10.9.9.9"},
		{"trusted proxy, X-Real-Ip only", cidr("10.0.0.0/8"), "10.0.0.2:80", nil, "198.51.100.8", "198.51.100.8"},
		{"hops 1: rightmost", hops(1), "35.191.0.1:1", []string{"6.6.6.6, 198.51.100.7"}, "", "198.51.100.7"},
		{"hops 2: second from right", hops(2), "35.191.0.1:1", []string{"6.6.6.6, 198.51.100.7, 35.191.9.9"}, "", "198.51.100.7"},
		{"hops beyond the list: leftmost", hops(3), "35.191.0.1:1", []string{"198.51.100.7"}, "", "198.51.100.7"},
		{"hops, multi-line joined", hops(1), "35.191.0.1:1", []string{"6.6.6.6", "198.51.100.7"}, "", "198.51.100.7"},
	}
	for _, c := range cases {
		if got := resolveClientIP(c.trust, c.peer, c.xff, c.realIP); got != c.want {
			t.Errorf("%s: got %q, want %q", c.name, got, c.want)
		}
	}
}

func TestResolveProxyTrust_RefusesEveryAddress(t *testing.T) {
	for _, all := range []string{"0.0.0.0/0", "::/0"} {
		// Under a code list, so the env entry itself is read (alone it is
		// refused before that: TestResolveProxyTrust_EnvAloneOpensNothing).
		tr := resolveProxyTrust([]string{"10.0.0.0/8"}, true, 0, false, all, "")
		if tr.configured() {
			t.Errorf("SKY_TRUSTED_PROXIES=%s must be refused, got a trust set %s", all, tr.describe())
		}
		if len(tr.refused) == 0 || !strings.Contains(tr.refused[0], "every address") {
			t.Errorf("SKY_TRUSTED_PROXIES=%s: want a refusal naming it, got %v", all, tr.refused)
		}
		tr = resolveProxyTrust([]string{all}, true, 0, false, "", "")
		if tr.configured() {
			t.Errorf("App.withTrustedProxies [%q] must be refused too", all)
		}
	}
}

func TestResolveProxyTrust_EnvOnlyNarrowsCode(t *testing.T) {
	// Code names 10/8; env names a sub-range and an address outside it.
	tr := resolveProxyTrust([]string{"10.0.0.0/8"}, true, 2, true, "10.1.0.0/16, 192.168.1.1", "5")
	if len(tr.nets) != 1 || tr.nets[0].String() != "10.1.0.0/16" {
		t.Fatalf("env should narrow the code's set to 10.1.0.0/16, got %s", tr.describe())
	}
	if tr.hops != 2 {
		t.Errorf("an env hop count above the code's must be refused, got hops %d", tr.hops)
	}
	if len(tr.refused) != 2 {
		t.Errorf("want 2 refusals (192.168.1.1 outside, hops 5 above), got %v", tr.refused)
	}
	if tr.source != "code, narrowed by env" {
		t.Errorf("source: got %q", tr.source)
	}
	// A code hop count alone trusts every peer as the first proxy; an env
	// list narrows that to the listed peers.
	tr = resolveProxyTrust(nil, false, 1, true, "10.0.0.0/8", "")
	if len(tr.nets) != 1 || tr.hops != 1 || tr.source != "code, narrowed by env" {
		t.Errorf("env list under a code hop count should narrow it, got %s", tr.describe())
	}
	// Env hops need a code hop count above 0: under a code list alone they
	// are refused (one rule, TestResolveProxyTrust_EnvNeverWidensTheCode).
	tr = resolveProxyTrust([]string{"10.0.0.0/8"}, true, 0, false, "", "1")
	if tr.hops != 0 || len(tr.nets) != 1 || len(tr.refused) != 1 {
		t.Errorf("env hops under a code list alone should be refused, got %s %v", tr.describe(), tr.refused)
	}
	// Env lowers the code's hops.
	tr = resolveProxyTrust(nil, false, 2, true, "", "1")
	if tr.hops != 1 {
		t.Errorf("env may lower hops 2 to 1, got %d", tr.hops)
	}
}

// The env alone opens nothing (v0.33.0): with no App.withTrustedProxies and
// no App.withTrustedProxyHops, SKY_TRUSTED_PROXIES and SKY_TRUSTED_PROXY_HOPS
// are refused, named in the start-up report, and no peer is trusted. Before,
// SKY_TRUSTED_PROXIES=10.0.0.0/8 alone let any peer in 10/8 name the client.
func TestResolveProxyTrust_EnvAloneOpensNothing(t *testing.T) {
	tr := resolveProxyTrust(nil, false, 0, false, "10.0.0.0/8", "")
	if tr.configured() {
		t.Errorf("SKY_TRUSTED_PROXIES with no code builder must trust nothing, got %s", tr.describe())
	}
	if len(tr.refused) != 1 || !strings.Contains(tr.refused[0], "App.withTrustedProxies") {
		t.Errorf("want one refusal naming App.withTrustedProxies, got %v", tr.refused)
	}
	tr = resolveProxyTrust(nil, false, 0, false, "", "2")
	if tr.configured() {
		t.Errorf("SKY_TRUSTED_PROXY_HOPS with no code builder must trust nothing, got %s", tr.describe())
	}
	if len(tr.refused) != 1 || !strings.Contains(tr.refused[0], "App.withTrustedProxyHops") {
		t.Errorf("want one refusal naming App.withTrustedProxyHops, got %v", tr.refused)
	}
	if tr.source != "" {
		t.Errorf("source: got %q, want none", tr.source)
	}

	// The start-up report names the refusal beside the set in force.
	withTestAppSecurity(t, AppSecurity{})
	t.Setenv("SKY_TRUSTED_PROXIES", "10.0.0.0/8")
	t.Setenv("SKY_TRUSTED_PROXY_HOPS", "")
	if got := currentProxyTrust(); got.configured() || len(got.refused) != 1 {
		t.Errorf("SKY_TRUSTED_PROXIES alone at run time: want no trust and one refusal, got %s %v", got.describe(), got.refused)
	}
}

func TestClientIPOf_UsesAppBuilder(t *testing.T) {
	prev := AppSecurityConfig()
	t.Cleanup(func() { setAppSecurity(prev) })
	setAppSecurity(AppSecurity{TrustedProxies: []string{"127.0.0.1"}, TrustedProxiesSet: true})
	r := httptest.NewRequest(http.MethodGet, "/", nil)
	r.RemoteAddr = "127.0.0.1:9000"
	r.Header.Add("X-Forwarded-For", "6.6.6.6")
	r.Header.Add("X-Forwarded-For", "198.51.100.7")
	if got := clientIPOf(r); got != "198.51.100.7" {
		t.Fatalf("with App.withTrustedProxies the rightmost untrusted hop is the client, got %q", got)
	}
	if !strings.Contains(proxyTrustReportLine(), "127.0.0.1/32 (code)") {
		t.Errorf("start-up line should print the trust set, got %q", proxyTrustReportLine())
	}
}

func TestServerClientIpAndHeaderValues(t *testing.T) {
	withProxyTrust(t, resolveProxyTrust([]string{"10.0.0.0/8"}, true, 0, false, "", ""))
	h := http.Header{}
	h.Add("X-Forwarded-For", "6.6.6.6")
	h.Add("X-Forwarded-For", "198.51.100.7")
	h.Add("Accept", "text/html")
	h.Add("Accept", `application/json;q="0.9,x"`)
	h.Add("Authorization", "Bearer a")
	h.Add("Authorization", "Bearer b")
	req := SkyRequest{RemoteAddr: "10.0.0.2:80", Headers: canonicalRequestHeaders(h, "app.test")}
	if got := Server_clientIp(req); got != "198.51.100.7" {
		t.Errorf("Server.clientIp: got %v", got)
	}
	if got := req.Headers["X-Forwarded-For"]; got != "6.6.6.6, 198.51.100.7" {
		t.Errorf("X-Forwarded-For lines must be joined, got %v", got)
	}
	if got := req.Headers["Authorization"]; got != "Bearer a" {
		t.Errorf("a non-list header keeps its first line, got %v", got)
	}
	vals := Server_headerValues("accept", req).([]any)
	if len(vals) != 2 || vals[0] != "text/html" || vals[1] != `application/json;q="0.9,x"` {
		t.Errorf("Server.headerValues accept: got %v", vals)
	}
	if vals := Server_headerValues("x-missing", req).([]any); len(vals) != 0 {
		t.Errorf("a missing header has no values, got %v", vals)
	}
}

// ── Rate limiters ──────────────────────────────────────────────────

func TestRateLimit_SpoofedXFFDoesNotBypass(t *testing.T) {
	rateLimitReset()
	withProxyTrust(t, proxyTrust{})
	inner := func(_ any) any { return func() any { return Ok[any, any](SkyResponse{Status: 200}) } }
	mw := Middleware_rateLimit(3, inner).(func(any) any)
	allowed := 0
	for i := 0; i < 10; i++ {
		req := SkyRequest{Method: "GET", RemoteAddr: "203.0.113.9:1", Headers: map[string]any{"X-Forwarded-For": "1.1.1." + strconv.Itoa(i)}}
		resp, _ := anyTaskInvoke(mw(req)).OkValue.(SkyResponse)
		if resp.Status == 200 {
			allowed++
		}
	}
	if allowed != 3 {
		t.Fatalf("a client rotating X-Forwarded-For must stay limited to 3, got %d", allowed)
	}
}

func TestRateLimit_WithRateLimitSpoofedXFFDoesNotBypass(t *testing.T) {
	withProxyTrust(t, proxyTrust{})
	resetUnconfiguredProxy()
	inner := func(_ any) any { return func() any { return Ok[any, any](SkyResponse{Status: 200}) } }
	mw := Middleware_withRateLimit("p5-spoof-"+t.Name(), 2, 1, inner).(func(any) any)
	allowed := 0
	for i := 0; i < 10; i++ {
		req := SkyRequest{Method: "GET", RemoteAddr: "203.0.113.10:1", Headers: map[string]any{"X-Forwarded-For": "1.1.1." + strconv.Itoa(i)}}
		resp, _ := anyTaskInvoke(mw(req)).OkValue.(SkyResponse)
		if resp.Status == 200 {
			allowed++
		}
	}
	if allowed != 2 {
		t.Fatalf("withRateLimit keyed on the leftmost XFF let a rotating client through: %d allowed", allowed)
	}
}

func TestBoundedKeys_MillionKeysStayBounded(t *testing.T) {
	b := newBoundedKeys[slidingCount](rateLimitMaxKeys, time.Hour)
	now := time.Now()
	for i := 0; i < 1_000_000; i++ {
		b.with("k"+strconv.Itoa(i), now, func(c *slidingCount, _ bool) bool { return c.hit(now, 5, time.Minute) })
	}
	if n := b.len(); n > rateLimitMaxKeys {
		t.Fatalf("1M distinct keys: the limiter holds %d keys, bound is %d", n, rateLimitMaxKeys)
	}
	// The shared limiters use the same type with the same bound.
	rateLimitReset()
	for i := 0; i < 200_000; i++ {
		rateLimitHit("addr"+strconv.Itoa(i), 10)
	}
	if n := rateLimitBuckets.len(); n > rateLimitMaxKeys {
		t.Fatalf("Middleware.rateLimit holds %d keys past its bound", n)
	}
	for i := 0; i < 200_000; i++ {
		RateLimit_allow("p5-bound", "addr"+strconv.Itoa(i), 5, 1)
	}
	rateLimiterRegistry.Lock()
	rl := rateLimiterRegistry.items["p5-bound"]
	rateLimiterRegistry.Unlock()
	if n := rl.buckets.len(); n > rateLimitMaxKeys {
		t.Fatalf("RateLimit.allow holds %d keys past its bound", n)
	}
}

func TestBoundedKeys_IdleSweep(t *testing.T) {
	b := newBoundedKeys[int](10, time.Minute)
	t0 := time.Now()
	for i := 0; i < 5; i++ {
		b.with("k"+strconv.Itoa(i), t0, func(*int, bool) bool { return true })
	}
	b.with("late", t0.Add(2*time.Minute), func(*int, bool) bool { return true })
	if n := b.len(); n != 1 {
		t.Fatalf("idle keys should be swept, %d left", n)
	}
}

func TestAiDeviceLimiter_Bounded(t *testing.T) {
	aiDeviceLimiter.reset()
	now := time.Now()
	for i := 0; i < 2*rateLimitMaxKeys; i++ {
		aiDeviceLimiter.allow("addr:"+strconv.Itoa(i), now)
	}
	if n := aiDeviceLimiter.hits.len(); n > rateLimitMaxKeys {
		t.Fatalf("the device fallback limiter holds %d keys past its bound", n)
	}
	aiDeviceLimiter.reset()
}

func TestRateLimit_UnconfiguredProxyIsGlobalOnlyAndWarnsOnce(t *testing.T) {
	rateLimitReset()
	withProxyTrust(t, proxyTrust{})
	logs := captureLogLines(t)
	inner := func(_ any) any { return func() any { return Ok[any, any](SkyResponse{Status: 200}) } }
	mw := Middleware_rateLimit(5, inner).(func(any) any)
	allowed := 0
	// Twenty different clients behind one private proxy, which the app does
	// not trust: they share one limit.
	for i := 0; i < 20; i++ {
		req := SkyRequest{Method: "GET", RemoteAddr: "10.0.0.5:4000", Headers: map[string]any{"X-Forwarded-For": "198.51.100." + strconv.Itoa(i)}}
		resp, _ := anyTaskInvoke(mw(req)).OkValue.(SkyResponse)
		if resp.Status == 200 {
			allowed++
		}
	}
	if allowed != 5 {
		t.Fatalf("behind an unconfigured proxy the limit is global: want 5 allowed, got %d", allowed)
	}
	if n := strings.Count(logs(), "does not trust"); n != 1 {
		t.Fatalf("want exactly one warning, got %d in:\n%s", n, logs())
	}
	if key := rateLimitKeyFor(proxyTrust{}, "10.0.0.5:4000", []string{"1.2.3.4"}, ""); key != rateLimitGlobalKey {
		t.Fatalf("the key behind an unconfigured proxy should be the global key, got %q", key)
	}
	// A second peer shows it is not one proxy: per-peer keys again.
	rateLimitKeyFor(proxyTrust{}, "203.0.113.50:1", nil, "")
	if key := rateLimitKeyFor(proxyTrust{}, "10.0.0.5:4000", []string{"1.2.3.4"}, ""); key != "10.0.0.5" {
		t.Fatalf("after a second peer the key is the peer, got %q", key)
	}
}

// XFP https from an untrusted peer still gives __Host-sky_sid: the scheme
// headers stay trusted from any peer (a forged one can only turn Secure on).
func TestXForwardedProtoFromUntrustedPeerKeepsHostCookie(t *testing.T) {
	withProxyTrust(t, proxyTrust{})
	r := httptest.NewRequest(http.MethodGet, "http://app.example/", nil)
	r.RemoteAddr = "203.0.113.9:1"
	r.Header.Set("X-Forwarded-Proto", "https")
	if !requestIsHTTPS(r) {
		t.Fatal("X-Forwarded-Proto https from any peer must still count as HTTPS")
	}
	if got := sessionCookieNameFor(r, "sky_sid"); got != "__Host-sky_sid" {
		t.Fatalf("want __Host-sky_sid behind an unconfigured TLS proxy, got %q", got)
	}
}

// v0.33.0: the per-IP rate limiters key an IPv6 client by its /64, the same
// as Auth.login (authClientKey). One client holds a whole /64, so keying on
// the full address let it rotate addresses and get a fresh bucket each time.
// IPv4 and an IPv4-mapped IPv6 address stay one address.
func TestRateLimitKeyGroupsIPv6ByPrefix64(t *testing.T) {
	resetUnconfiguredProxy()
	t.Cleanup(resetUnconfiguredProxy)
	// Mark the deployment as direct (several peers seen) so keys are per peer.
	rateLimitKeyFor(proxyTrust{}, "203.0.113.1:1", nil, "")
	rateLimitKeyFor(proxyTrust{}, "203.0.113.2:1", nil, "")

	a := rateLimitKeyFor(proxyTrust{}, "[2001:db8:1:2::1]:4000", nil, "")
	b := rateLimitKeyFor(proxyTrust{}, "[2001:db8:1:2:ffff:abcd:1234:5678]:4001", nil, "")
	if a != b {
		t.Fatalf("two addresses in one /64 must share one bucket, got %q and %q", a, b)
	}
	if c := rateLimitKeyFor(proxyTrust{}, "[2001:db8:1:3::1]:4000", nil, ""); c == a {
		t.Fatalf("another /64 must get its own bucket, got %q for both", c)
	}
	if k := rateLimitKeyFor(proxyTrust{}, "198.51.100.7:9", nil, ""); k != "198.51.100.7" {
		t.Fatalf("an IPv4 client keys on its address, got %q", k)
	}
	if k := rateLimitKeyFor(proxyTrust{}, "[::ffff:198.51.100.7]:9", nil, ""); k != "198.51.100.7" {
		t.Fatalf("an IPv4-mapped IPv6 client keys on its IPv4 address, got %q", k)
	}

	// The same through RateLimit_allow: rotating inside one /64 spends one bucket.
	name := "test-ipv6-prefix-bucket"
	allowed := 0
	for i := 0; i < 10; i++ {
		key := rateLimitKeyFor(proxyTrust{}, "[2001:db8:9:9::"+strconv.FormatInt(int64(i+1), 16)+"]:1", nil, "")
		if RateLimit_allow(name, key, 3, 1).(bool) {
			allowed++
		}
	}
	if allowed != 3 {
		t.Fatalf("rotating addresses inside one /64 should share a bucket of 3, %d were allowed", allowed)
	}
}

// One rule for the env (v0.33.0): the code opens trust only with a non-empty
// list or a hop count above 0. When it opens nothing, every env value is
// refused. When it opens trust, the env may only narrow it, and env hops need
// a code hop count above 0. Every combination is checked: the trusted set is
// never wider than the code's own.
func TestResolveProxyTrust_EnvNeverWidensTheCode(t *testing.T) {
	type codeList struct {
		name string
		list []string
		set  bool
	}
	type codeHops struct {
		name string
		n    int
		set  bool
	}
	lists := []codeList{{"absent", nil, false}, {"empty", []string{}, true}, {"10/8", []string{"10.0.0.0/8"}, true}}
	hopsAll := []codeHops{{"absent", 0, false}, {"0", 0, true}, {"1", 1, true}, {"2", 2, true}}
	envLists := []string{"", "10.1.0.0/16", "192.168.0.0/16", "10.1.0.0/16,192.168.0.0/16", "nonsense"}
	envHopsAll := []string{"", "0", "1", "5"}
	peers := []string{"10.1.2.3", "10.200.0.1", "192.168.1.1", "8.8.8.8"}
	for _, cl := range lists {
		for _, ch := range hopsAll {
			code := resolveProxyTrust(cl.list, cl.set, ch.n, ch.set, "", "")
			codeOpens := len(cl.list) > 0 || ch.n > 0
			for _, el := range envLists {
				for _, eh := range envHopsAll {
					name := "code list " + cl.name + ", code hops " + ch.name + ", env list " + strconv.Quote(el) + ", env hops " + strconv.Quote(eh)
					got := resolveProxyTrust(cl.list, cl.set, ch.n, ch.set, el, eh)
					for _, p := range peers {
						ip := net.ParseIP(p)
						if got.configured() && got.trusts(ip) && !(code.configured() && code.trusts(ip)) {
							t.Errorf("%s: trusts %s, which the code does not (%s)", name, p, got.describe())
						}
						// The client a spoofing peer could name: never one the
						// code alone would not give.
						xff := []string{"6.6.6.6, 10.9.9.9"}
						if a, b := resolveClientIP(got, p+":1", xff, ""), resolveClientIP(code, p+":1", xff, ""); a != b && a != peerIPString(p+":1") {
							if !(code.configured() && code.trusts(ip)) {
								t.Errorf("%s: peer %s names client %s, the code alone gives %s", name, p, a, b)
							}
						}
						// From a peer the code DOES trust, over multi-entry
						// chains: the client resolved with the env is never
						// further left in the chain than the code-only client.
						for _, chain := range proxyTestChains {
							a := resolveClientIP(got, p+":1", []string{chain}, "")
							b := resolveClientIP(code, p+":1", []string{chain}, "")
							if ca, cb := chainIndex(chain, p, a), chainIndex(chain, p, b); ca < cb {
								t.Errorf("%s: peer %s, XFF %q: client %s is left of the code-only client %s", name, p, chain, a, b)
							}
						}
					}
					if code.hops == 0 && got.hops != 0 {
						t.Errorf("%s: env hops %d where the code has none", name, got.hops)
					}
					if code.hops > 0 && got.hops > code.hops {
						t.Errorf("%s: hops %d above the code's %d", name, got.hops, code.hops)
					}
					if !codeOpens {
						if got.configured() {
							t.Errorf("%s: the code opens nothing, yet %s", name, got.describe())
						}
						want := 0
						if el != "" {
							want++
						}
						if eh != "" {
							want++
						}
						if len(got.refused) != want {
							t.Errorf("%s: want %d refusals, got %v", name, want, got.refused)
						}
						for _, r := range got.refused {
							if !strings.Contains(r, "App.withTrustedProx") {
								t.Errorf("%s: refusal %q does not name the builder", name, r)
							}
						}
					}
				}
			}
		}
	}
	// The reported repros.
	capped := []string{"10.0.0.0/8"}
	code := resolveProxyTrust(capped, true, 1, true, "", "")
	withEnv0 := resolveProxyTrust(capped, true, 1, true, "", "0")
	if a, b := resolveClientIP(withEnv0, "10.0.0.1:1", []string{"1.2.3.4, 10.0.0.9"}, ""), resolveClientIP(code, "10.0.0.1:1", []string{"1.2.3.4, 10.0.0.9"}, ""); a != b || b != "10.0.0.9" {
		t.Errorf("SKY_TRUSTED_PROXY_HOPS=0 under a code hop count of 1: client %s, the code alone gives %s (want 10.0.0.9)", a, b)
	}
	if len(withEnv0.refused) != 1 || !strings.Contains(withEnv0.refused[0], "SKY_TRUSTED_PROXY_HOPS") {
		t.Errorf("SKY_TRUSTED_PROXY_HOPS=0 must be refused with a message, got %v", withEnv0.refused)
	}
	if tr := resolveProxyTrust(nil, false, 0, true, "10.0.0.0/8", ""); tr.configured() {
		t.Errorf("withTrustedProxyHops 0 + SKY_TRUSTED_PROXIES: %s", tr.describe())
	}
	tr := resolveProxyTrust([]string{}, true, 0, false, "", "1")
	if tr.configured() {
		t.Errorf("withTrustedProxies [] + SKY_TRUSTED_PROXY_HOPS=1: %s", tr.describe())
	}
	if got := resolveClientIP(tr, "8.8.8.8:1", []string{"6.6.6.6"}, ""); got != "8.8.8.8" {
		t.Errorf("withTrustedProxies [] + SKY_TRUSTED_PROXY_HOPS=1: client %s, want the peer", got)
	}
}

// proxyTestChains are X-Forwarded-For values with trusted and untrusted
// hops, each address once and none of them a test peer, so a client's
// position in the chain is unambiguous.
var proxyTestChains = []string{
	"1.2.3.4, 10.0.0.9",
	"1.2.3.4, 10.1.0.5, 10.0.0.9",
	"6.6.6.6, 10.200.0.2, 10.1.9.9",
	"6.6.6.6, 192.168.7.7, 10.1.0.5",
	"5.5.5.5, 6.6.6.6, 10.1.0.5, 10.1.0.6, 10.1.0.7",
}

// chainIndex is the position of client in the chain followed by the peer
// (the peer is the rightmost entry); -1 when it is not there.
func chainIndex(chain, peer, client string) int {
	all := append(splitForwardedFor([]string{chain}), peer)
	for i := len(all) - 1; i >= 0; i-- {
		if all[i] == client {
			return i
		}
	}
	return -1
}

// One rule for a trusted range (v0.33.0), in code and env: an IPv4-mapped
// IPv6 range is read as its IPv4 range, and a range wider than /8 (IPv4) or
// /16 (IPv6) is refused. Before, only a prefix of 0 was refused, so
// `::ffff:0.0.0.0/96` (every IPv4 address) or the two halves `0.0.0.0/1` and
// `128.0.0.0/1` trusted every peer.
func TestTrustRange_MinimumPrefixAndMappedRanges(t *testing.T) {
	for _, wide := range []string{
		"0.0.0.0/0", "::/0", "::ffff:0.0.0.0/96", "::ffff:0.0.0.0/95", "::ffff:0:0/100",
		"0.0.0.0/1", "128.0.0.0/1", "10.0.0.0/7", "::/1", "8000::/1", "2001::/15",
	} {
		if validProxyAddress(wide) {
			t.Errorf("App.withTrustedProxies [%q] must be refused", wide)
		}
		if n, why := parseTrustEntry(wide); n != nil || why == "" {
			t.Errorf("SKY_TRUSTED_PROXIES=%s must be refused, got %v", wide, n)
		}
		tr := resolveProxyTrust([]string{wide}, true, 0, false, "", "")
		if tr.configured() {
			t.Errorf("code list [%q] trusts %s", wide, tr.describe())
		}
		tr = resolveProxyTrust([]string{"10.0.0.0/8", "2001:db8::/32"}, true, 0, false, wide, "")
		if tr.trusts(net.ParseIP("10.1.2.3")) || tr.trusts(net.ParseIP("8.8.8.8")) {
			t.Errorf("env list %q under a code list widened trust: %s", wide, tr.describe())
		}
	}
	if n, why := parseTrustEntry("::/0"); n != nil || !strings.Contains(why, "/16") {
		t.Errorf("the refusal must name the minimum prefix, got %q", why)
	}
	for _, ok := range []string{"10.0.0.0/8", "35.191.0.0/16", "2001:db8::/32", "fd00::/16", "127.0.0.1", "::1"} {
		if !validProxyAddress(ok) {
			t.Errorf("%q is a real proxy range and must be accepted", ok)
		}
	}
	// A mapped range is read as its IPv4 range, so it matches an IPv4 peer
	// and a peer that arrives in mapped form alike.
	n, why := parseTrustEntry("::ffff:10.0.0.0/104")
	if n == nil || n.String() != "10.0.0.0/8" {
		t.Fatalf("::ffff:10.0.0.0/104 should read as 10.0.0.0/8, got %v %q", n, why)
	}
	tr := resolveProxyTrust([]string{"::ffff:10.0.0.0/104"}, true, 0, false, "", "")
	for _, peer := range []string{"10.1.2.3", "::ffff:10.1.2.3"} {
		if !tr.trusts(net.ParseIP(peer)) {
			t.Errorf("a mapped range must trust the peer %s", peer)
		}
	}
	tr = resolveProxyTrust([]string{"10.0.0.0/8"}, true, 0, false, "", "")
	if got := resolveClientIP(tr, "[::ffff:10.1.2.3]:1", []string{"198.51.100.7"}, ""); got != "198.51.100.7" {
		t.Errorf("an IPv4 range must match a peer in mapped form, got client %s", got)
	}
	if tr.trusts(net.ParseIP("::ffff:11.1.2.3")) {
		t.Error("a mapped peer outside the range must not be trusted")
	}
	// An env range in mapped form narrows a code IPv4 list.
	tr = resolveProxyTrust([]string{"10.0.0.0/8"}, true, 0, false, "::ffff:10.1.0.0/112", "")
	if len(tr.nets) != 1 || tr.nets[0].String() != "10.1.0.0/16" {
		t.Errorf("a mapped env range inside the code list should narrow it, got %s %v", tr.describe(), tr.refused)
	}
}
