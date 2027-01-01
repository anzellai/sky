//go:build !js

package rt

// http_egress.go — the ONE place the runtime builds an outbound HTTP client,
// an http.Transport or a net.Dialer (v0.33.0, P11).
//
// Every outbound client in rt (Sky.Core.Http, Http.Stream, WebSocket.connect,
// Std.Email's HTTP providers, Std.Ai's remote slots, artefact fetches and
// stores, the telemetry exporters) gets its connections from skyDialer and its
// redirect rule from skyCheckRedirect. gate_egress_test.go fails the build on
// a `&http.Client{`, `http.Client{`, `http.Transport{`, `net.Dialer{`,
// `http.DefaultClient` or `http.DefaultTransport` anywhere else, and on a
// `websocket.DialOptions{` without an HTTPClient.
//
// The policy, checked on the address the socket really connects to:
//
//   - Cloud metadata and link-local addresses (169.254.0.0/16, fe80::/10,
//     fd00:ec2::254, 100.100.100.200) are ALWAYS refused. A program has no
//     way to open them: no Http builder, no request field, no environment
//     variable. The one exception is the stdlib's own metadata-server calls
//     (Std.Ai.Cloud.Google, Std.Ai.Store), through the Egress_requestMetadata
//     kernel, which only stdlib code can bind (Sky.Ffi is stdlib-only,
//     [E1011]). IPv4-mapped and NAT64 (64:ff9b::/96) forms of those
//     addresses are refused the same way.
//   - Private ranges are allowed by default. Http.publicOnly (code, one
//     request), App.withPublicEgress (code, the whole process; also
//     Live.withPublicEgress and Server.withPublicEgress) or
//     SKY_HTTP_EGRESS=public (environment; it can only turn the check ON,
//     never off what the builder set) refuses loopback, RFC 1918, CGNAT
//     (100.64.0.0/10), ULA (fc00::/7), unspecified, multicast and reserved
//     addresses. Http.allowPrivate (code only, no environment form) keeps
//     private ranges open for one request under the builder or the env.
//   - Strict mode (v0.35.8, #552): App.withOriginsOnly (code; also
//     Live.withOriginsOnly and Server.withOriginsOnly) or
//     SKY_HTTP_EGRESS=origins (environment; on only) refuses every request a
//     program builds that is not built with Http.atOrigin from an Origin
//     (WebSocket.connectAtOrigin for a socket). The stdlib's own calls
//     (Egress_requestStdlib, Egress_requestMetadata) and the runtime's own
//     clients (newSkyRuntimeTransport, the fixed operator transports) pass.
//
// The check runs at dial time, in the dialer, on the resolved IP: the
// hostname is resolved once, each resolved address is checked, and the
// socket's Control hook checks the address again just before connect. A
// hostname that resolves to a public address when an app validates it and to
// 169.254.169.254 when the request is sent (DNS rebinding) is caught, because
// the only resolution that matters is the one the dial uses.
//
// Proxies: HTTP_PROXY / HTTPS_PROXY / NO_PROXY are honoured as before
// (http.ProxyFromEnvironment). Through a proxy the dial goes to the proxy, so
// the dial-time check applies to the PROXY's address. The target is checked
// before the request is handed to the proxy (an IP literal directly, a
// hostname by resolving it here), but the proxy resolves the name again, so
// against DNS rebinding through a proxy the proxy itself must refuse metadata
// addresses. Cloud images usually list 169.254.169.254 in NO_PROXY.
//
// One connection pool per policy: a connection opened by Egress_requestMetadata
// is never reused by any other request.

import (
	"context"
	"errors"
	"fmt"
	"net"
	"net/http"
	"net/netip"
	"net/url"
	"strings"
	"sync"
	"syscall"
	"time"

	"sky-app/rt/procenv"
)

// ─── policy ─────────────────────────────────────────────────────────────

// egressMode is the private-range rule of one request.
type egressMode uint8

const (
	// egressModeDefault: private ranges allowed, unless App.withPublicEgress
	// or SKY_HTTP_EGRESS=public.
	egressModeDefault egressMode = iota
	// egressModePublic: Http.publicOnly — private ranges refused.
	egressModePublic
	// egressModePrivate: Http.allowPrivate — private ranges allowed even under
	// App.withPublicEgress or SKY_HTTP_EGRESS=public. Code only.
	egressModePrivate
)

// egressPolicy is the outbound policy of one request. The zero value is the
// default policy.
type egressPolicy struct {
	allowMetadata bool
	mode          egressMode
	// secretHeaders are header names set by Http.withBearer / Http.withApiKey.
	// A cross-origin redirect drops them, with Authorization, Cookie and
	// Proxy-Authorization.
	secretHeaders []string
	// origin is the Origin of a request built with Http.atOrigin
	// (http_origin.go). When it is set, the request is refused unless its
	// URL has that origin, and a redirect to another origin is refused.
	origin *Origin
	// stdlib marks a request the stdlib or the runtime makes for itself
	// (Egress_requestStdlib, Egress_requestMetadata, newSkyRuntimeTransport):
	// strict mode (App.withOriginsOnly) does not refuse it. Nothing in a
	// request record sets it.
	stdlib bool
}

type egressPolicyKey struct{}

// withEgressPolicy returns ctx carrying p.
func withEgressPolicy(ctx context.Context, p egressPolicy) context.Context {
	return context.WithValue(ctx, egressPolicyKey{}, p)
}

// egressPolicyFrom returns the policy ctx carries, or the default.
func egressPolicyFrom(ctx context.Context) egressPolicy {
	if ctx == nil {
		return egressPolicy{}
	}
	if p, ok := ctx.Value(egressPolicyKey{}).(egressPolicy); ok {
		return p
	}
	return egressPolicy{}
}

// egressEnvName is the environment fallback. It may only turn checks ON. It
// is a list of words, split on commas or spaces: "public" turns the
// public-only check on, "origins" turns strict mode on (App.withOriginsOnly,
// v0.35.8), "" or "default" leaves the default. Any other word turns the
// public-only check on (a misspelt security switch fails closed) and is
// logged once.
const egressEnvName = "SKY_HTTP_EGRESS"

var egressEnvWarnOnce sync.Once

// egressEnvRead returns the checks SKY_HTTP_EGRESS turns on.
func egressEnvRead() (public, origins bool) {
	StackGuard()
	v := strings.ToLower(strings.TrimSpace(procenv.Getenv("SKY_HTTP_EGRESS")))
	unknown := false
	for _, w := range strings.FieldsFunc(v, func(r rune) bool { return r == ',' || r == ' ' || r == '\t' }) {
		switch w {
		case "default":
		case "public":
			public = true
		case "origins":
			origins = true
		default:
			unknown = true
		}
	}
	if unknown {
		public = true
		egressEnvWarnOnce.Do(func() {
			fmt.Printf("[sky.http] %s has a word that is not \"public\", \"origins\" or \"default\"; outbound HTTP refuses private addresses (public-only)\n", egressEnvName)
		})
	}
	return public, origins
}

func egressEnvPublic() bool {
	public, _ := egressEnvRead()
	return public
}

// egressOriginsOnlyNow reports strict mode: App.withOriginsOnly (code) or
// SKY_HTTP_EGRESS=origins. The env var can only turn it on.
func egressOriginsOnlyNow() bool {
	if egressOriginsOnlyOn.Load() {
		return true
	}
	_, origins := egressEnvRead()
	return origins
}

// egressStrictRefusal is the strict-mode check of a request a program built:
// nil when strict mode is off, when the request was built with Http.atOrigin
// (its origin is checked by egressOriginRefusal), or when the stdlib or the
// runtime makes it for itself.
func egressStrictRefusal(p egressPolicy, u *url.URL) error {
	if p.origin != nil || p.stdlib || p.allowMetadata {
		return nil
	}
	if !egressOriginsOnlyNow() {
		return nil
	}
	return &EgressRefusedError{Addr: egressURLOrigin(u), Reason: "origins-only"}
}

// egressStrictRefusalOf is egressStrictRefusal on a URL string.
func egressStrictRefusalOf(p egressPolicy, raw string) error {
	u, err := url.Parse(raw)
	if err != nil {
		u = nil
	}
	return egressStrictRefusal(p, u)
}

// publicOnlyNow resolves the private-range rule: the request's own builder
// (Http.publicOnly / Http.allowPrivate) > the app's builder
// (App.withPublicEgress) > env > default. The env var can only add the check:
// it never turns off what App.withPublicEgress set.
func (p egressPolicy) publicOnlyNow() bool {
	switch p.mode {
	case egressModePublic:
		return true
	case egressModePrivate:
		return false
	}
	if egressPublicOn.Load() {
		return true
	}
	return egressEnvPublic()
}

// egressDialRule is what a dialer enforces. One connection pool per rule.
type egressDialRule struct {
	allowMetadata bool
	publicOnly    bool
	// loopbackOnly pins the dialer to loopback addresses (the managed local
	// AI engine on 127.0.0.1). It overrides the other two.
	loopbackOnly bool
}

func (p egressPolicy) rule() egressDialRule {
	return egressDialRule{allowMetadata: p.allowMetadata, publicOnly: p.publicOnlyNow()}
}

// ─── address classification ─────────────────────────────────────────────

var (
	egressMetadataPrefixes = []netip.Prefix{
		netip.MustParsePrefix("169.254.0.0/16"),
		netip.MustParsePrefix("fe80::/10"),
		netip.MustParsePrefix("fd00:ec2::254/128"),
		netip.MustParsePrefix("100.100.100.200/32"),
	}
	egressPrivatePrefixes = []netip.Prefix{
		netip.MustParsePrefix("0.0.0.0/8"),
		netip.MustParsePrefix("10.0.0.0/8"),
		netip.MustParsePrefix("100.64.0.0/10"),
		netip.MustParsePrefix("127.0.0.0/8"),
		netip.MustParsePrefix("172.16.0.0/12"),
		netip.MustParsePrefix("192.0.0.0/24"),
		netip.MustParsePrefix("192.168.0.0/16"),
		netip.MustParsePrefix("198.18.0.0/15"),
		netip.MustParsePrefix("224.0.0.0/4"),
		netip.MustParsePrefix("240.0.0.0/4"),
		netip.MustParsePrefix("::/128"),
		netip.MustParsePrefix("::1/128"),
		netip.MustParsePrefix("fc00::/7"),
		netip.MustParsePrefix("ff00::/8"),
	}
	egressNat64 = netip.MustParsePrefix("64:ff9b::/96")
)

// egressCanonical strips the zone and unwraps IPv4-mapped and NAT64 forms, so
// ::ffff:169.254.169.254 and 64:ff9b::a9fe:a9fe are checked as 169.254.169.254.
func egressCanonical(ip netip.Addr) netip.Addr {
	ip = ip.WithZone("").Unmap()
	if ip.Is6() && egressNat64.Contains(ip) {
		b := ip.As16()
		return netip.AddrFrom4([4]byte{b[12], b[13], b[14], b[15]})
	}
	return ip
}

func egressIsMetadata(ip netip.Addr) bool {
	ip = egressCanonical(ip)
	for _, p := range egressMetadataPrefixes {
		if p.Contains(ip) {
			return true
		}
	}
	return false
}

func egressIsPrivate(ip netip.Addr) bool {
	ip = egressCanonical(ip)
	for _, p := range egressPrivatePrefixes {
		if p.Contains(ip) {
			return true
		}
	}
	return false
}

// EgressRefusedError is the error of a dial the egress policy refused.
type EgressRefusedError struct {
	Addr   string
	Reason string // "metadata" | "private" | "not-loopback" | "origin" | "origin-mismatch" | "path-segment" | "routing-header" | "redirect" | "origins-only"
	// Detail is the text of an origin refusal.
	Detail string
}

func (e *EgressRefusedError) Error() string {
	switch e.Reason {
	case "origin":
		return "outbound request refused: the origin is not valid: " + e.Detail
	case "origins-only":
		to := "an URL"
		if e.Addr != "" && e.Addr != "://" {
			to = e.Addr
		}
		return "outbound request to " + to + " refused: strict mode (App.withOriginsOnly or SKY_HTTP_EGRESS=origins) allows only a request built with Http.atOrigin from an Origin (WebSocket.connectAtOrigin for a socket)"
	case "origin-mismatch":
		return "outbound request to " + e.Addr + " refused: the request was built with Http.atOrigin from the origin " + e.Detail + ", and its URL no longer has that origin (do not change the URL of an Http.atOrigin request)"
	case "path-segment":
		return "outbound request to " + e.Addr + " refused: a path segment of an Http.atOrigin request is \".\", \"..\" or empty (before the last), which would change the path at the server"
	case "routing-header":
		return "outbound request to " + e.Addr + " refused: an Http.atOrigin request may not carry the header " + e.Detail + ", which a proxy or a service mesh reads to choose another destination"
	case "redirect":
		return "redirect to " + e.Addr + " refused: the request was built with Http.atOrigin from the origin " + e.Detail + ", and a redirect may not leave that origin"
	case "metadata":
		return "outbound connection to " + e.Addr + " refused: a cloud metadata or link-local address (always refused for application requests)"
	case "private":
		return "outbound connection to " + e.Addr + " refused: a private, loopback or reserved address under the public-only policy (Http.publicOnly, App.withPublicEgress or SKY_HTTP_EGRESS=public; Http.allowPrivate opens it)"
	default:
		return "outbound connection to " + e.Addr + " refused: this client only connects to loopback"
	}
}

// check applies the rule to one address. nil means allowed.
func (r egressDialRule) check(ip netip.Addr) error {
	c := egressCanonical(ip)
	if r.loopbackOnly {
		if c.IsLoopback() {
			return nil
		}
		return &EgressRefusedError{Addr: c.String(), Reason: "not-loopback"}
	}
	if egressIsMetadata(c) {
		if r.allowMetadata {
			return nil
		}
		return &EgressRefusedError{Addr: c.String(), Reason: "metadata"}
	}
	if r.publicOnly && egressIsPrivate(c) {
		return &EgressRefusedError{Addr: c.String(), Reason: "private"}
	}
	return nil
}

// ─── the dialer ─────────────────────────────────────────────────────────

// egressLookup resolves a host name. A variable so the tests can stand in a
// resolver that answers differently on each call (DNS rebinding).
var egressLookup = func(ctx context.Context, host string) ([]netip.Addr, error) {
	return net.DefaultResolver.LookupNetIP(ctx, "ip", host)
}

// egressDialer is skyDialer's result: it resolves, checks every address, and
// dials only addresses the rule allows, with a Control hook that checks the
// socket address once more before connect.
type egressDialer struct {
	rule  egressDialRule
	inner *net.Dialer
}

// skyDialer returns the dialer for a rule. Every outbound connection of an
// http.Client in rt is made by one of these.
func skyDialer(rule egressDialRule) *egressDialer {
	d := &egressDialer{rule: rule}
	d.inner = &net.Dialer{
		Timeout:   30 * time.Second,
		KeepAlive: 30 * time.Second,
		ControlContext: func(_ context.Context, _ string, address string, _ syscall.RawConn) error {
			host, _, err := net.SplitHostPort(address)
			if err != nil {
				return err
			}
			ip, err := netip.ParseAddr(host)
			if err != nil {
				return fmt.Errorf("egress: dial address %q is not an IP", address)
			}
			return rule.check(ip)
		},
	}
	return d
}

// resolve returns the addresses of host that the rule allows. When none is
// allowed it returns the first refusal.
func (d *egressDialer) resolve(ctx context.Context, host string) ([]netip.Addr, error) {
	StackGuard()
	var addrs []netip.Addr
	if ip, err := netip.ParseAddr(host); err == nil {
		addrs = []netip.Addr{ip}
	} else {
		addrs, err = egressLookup(ctx, host)
		if err != nil {
			return nil, err
		}
	}
	var allowed []netip.Addr
	var firstErr error
	for _, ip := range addrs {
		if err := d.rule.check(ip); err != nil {
			if firstErr == nil {
				firstErr = err
			}
			continue
		}
		allowed = append(allowed, ip)
	}
	if len(allowed) == 0 {
		if firstErr == nil {
			firstErr = fmt.Errorf("egress: %s has no address", host)
		}
		return nil, firstErr
	}
	return allowed, nil
}

// DialContext connects to address, which may name a host.
func (d *egressDialer) DialContext(ctx context.Context, network, address string) (net.Conn, error) {
	host, port, err := net.SplitHostPort(address)
	if err != nil {
		return nil, err
	}
	addrs, err := d.resolve(ctx, host)
	if err != nil {
		return nil, &net.OpError{Op: "dial", Net: network, Err: err}
	}
	var lastErr error
	for _, ip := range addrs {
		c, err := d.inner.DialContext(ctx, network, net.JoinHostPort(ip.WithZone("").String(), port))
		if err == nil {
			return c, nil
		}
		lastErr = err
		if ctx.Err() != nil {
			break
		}
	}
	return nil, lastErr
}

// ─── the transport ──────────────────────────────────────────────────────

// skyEgressTransport routes each request to the pool of its policy's dial
// rule. A fixed rule (the managed engine's loopback pin, an operator-set
// telemetry target) ignores the request's policy.
type skyEgressTransport struct {
	configure func(*http.Transport)
	fixed     *egressDialRule
	// runtime marks a transport of the runtime's own calls (artefact fetches,
	// remote Std.Ai slots, Std.Email's HTTP providers): strict mode
	// (App.withOriginsOnly) does not refuse its requests.
	runtime bool

	mu    sync.Mutex
	pools map[egressDialRule]*http.Transport
}

// newSkyEgressTransport builds an egress transport. configure sets the
// timeouts, pool sizes, proxy and TLS of each pool; whatever it does to the
// dial fields is overwritten with skyDialer.
func newSkyEgressTransport(configure func(*http.Transport)) *skyEgressTransport {
	return &skyEgressTransport{configure: configure, pools: map[egressDialRule]*http.Transport{}}
}

// newSkyRuntimeTransport builds an egress transport for the runtime's own
// calls. It applies each request's policy like newSkyEgressTransport, and
// strict mode (App.withOriginsOnly) does not refuse its requests.
func newSkyRuntimeTransport(configure func(*http.Transport)) *skyEgressTransport {
	t := newSkyEgressTransport(configure)
	t.runtime = true
	return t
}

// newSkyFixedTransport builds a transport whose every request uses rule.
func newSkyFixedTransport(rule egressDialRule, configure func(*http.Transport)) *skyEgressTransport {
	t := newSkyEgressTransport(configure)
	t.fixed = &rule
	return t
}

// egressRuleOperator is the rule of a target an operator configures (a
// telemetry hub, an OTLP collector, a model-serving engine URL, the app's
// own server): private ranges allowed whatever App.withPublicEgress or
// SKY_HTTP_EGRESS says, metadata
// still refused.
var egressRuleOperator = egressDialRule{}

// egressRuleLoopback pins a client to loopback: the managed local AI engine,
// which always listens on 127.0.0.1.
var egressRuleLoopback = egressDialRule{loopbackOnly: true}

func (t *skyEgressTransport) pool(rule egressDialRule) *http.Transport {
	StackGuard()
	t.mu.Lock()
	defer t.mu.Unlock()
	if p, ok := t.pools[rule]; ok {
		return p
	}
	p := &http.Transport{
		Proxy:                 http.ProxyFromEnvironment,
		ForceAttemptHTTP2:     true,
		MaxIdleConns:          100,
		IdleConnTimeout:       90 * time.Second,
		TLSHandshakeTimeout:   10 * time.Second,
		ExpectContinueTimeout: 1 * time.Second,
	}
	if t.configure != nil {
		t.configure(p)
	}
	d := skyDialer(rule)
	p.DialContext = d.DialContext
	p.Dial = nil           //nolint:staticcheck // cleared so only skyDialer dials
	p.DialTLS = nil        //nolint:staticcheck
	p.DialTLSContext = nil // TLS runs over skyDialer's connection
	t.pools[rule] = p
	return p
}

// RoundTrip sends req through the pool of its rule.
func (t *skyEgressTransport) RoundTrip(req *http.Request) (*http.Response, error) {
	StackGuard()
	var rule egressDialRule
	if t.fixed != nil {
		rule = *t.fixed
	} else {
		pol := egressPolicyFrom(req.Context())
		err := egressOriginRefusal(pol, req.URL)
		if err == nil && !t.runtime {
			// Strict mode (App.withOriginsOnly): the entry points refuse a
			// plain request first; this is the backstop for every request
			// through a program's transport.
			err = egressStrictRefusal(pol, req.URL)
		}
		if err == nil {
			err = egressOriginHeaderRefusal(pol, req.URL, req.Header)
		}
		if err != nil {
			if req.Body != nil {
				_ = req.Body.Close()
			}
			return nil, err
		}
		rule = pol.rule()
	}
	p := t.pool(rule)
	// Through a proxy the dial reaches only the proxy: check the target here.
	if p.Proxy != nil && req.URL != nil {
		if pu, err := p.Proxy(req); err == nil && pu != nil {
			if err := egressCheckTarget(req.Context(), rule, req.URL.Hostname()); err != nil {
				if req.Body != nil {
					_ = req.Body.Close()
				}
				return nil, err
			}
		}
	}
	return p.RoundTrip(req)
}

// CloseIdleConnections closes the idle connections of every pool.
func (t *skyEgressTransport) CloseIdleConnections() {
	t.mu.Lock()
	defer t.mu.Unlock()
	for _, p := range t.pools {
		p.CloseIdleConnections()
	}
}

// egressCheckTarget checks a proxied request's target host: an IP literal
// directly, a name by resolving it.
func egressCheckTarget(ctx context.Context, rule egressDialRule, host string) error {
	if host == "" {
		return nil
	}
	_, err := (&egressDialer{rule: rule}).resolve(ctx, host)
	var ref *EgressRefusedError
	if errors.As(err, &ref) {
		return err
	}
	return nil // a lookup failure here is left to the proxy
}

// ─── redirects ──────────────────────────────────────────────────────────

// egressAlwaysSecret are the headers a cross-origin redirect always drops.
var egressAlwaysSecret = []string{"Authorization", "Cookie", "Proxy-Authorization"}

// skyCheckRedirect is the redirect rule of every client: follow at most max
// redirects (none when follow is false), and on a redirect to another origin
// (scheme, host or port) drop Authorization, Cookie, Proxy-Authorization and
// every header the request's policy names as secret (Http.withBearer,
// Http.withApiKey). The new hop is dialled through the same egress policy.
func skyCheckRedirect(follow bool, max int) func(*http.Request, []*http.Request) error {
	if max <= 0 {
		max = 10
	}
	return func(req *http.Request, via []*http.Request) error {
		if !follow {
			return http.ErrUseLastResponse
		}
		if len(via) >= max {
			return fmt.Errorf("stopped after %d redirects", max)
		}
		if len(via) > 0 {
			// An Http.atOrigin request may not be redirected to another origin.
			if o := egressPolicyFrom(via[0].Context()).origin; o != nil && !originHas(*o, req.URL) {
				return &EgressRefusedError{Addr: egressURLOrigin(req.URL), Reason: "redirect", Detail: o.canonicalText()}
			}
		}
		if len(via) > 0 && !egressSameOrigin(via[0].URL, req.URL) {
			for _, h := range egressAlwaysSecret {
				req.Header.Del(h)
			}
			for _, h := range egressPolicyFrom(via[0].Context()).secretHeaders {
				req.Header.Del(h)
			}
		}
		return nil
	}
}

func egressSameOrigin(a, b *url.URL) bool {
	if a == nil || b == nil {
		return false
	}
	return strings.EqualFold(a.Scheme, b.Scheme) &&
		strings.EqualFold(a.Hostname(), b.Hostname()) &&
		egressPort(a) == egressPort(b)
}

func egressPort(u *url.URL) string {
	if p := u.Port(); p != "" {
		return p
	}
	switch strings.ToLower(u.Scheme) {
	case "https", "wss":
		return "443"
	}
	return "80"
}

// ─── clients ────────────────────────────────────────────────────────────

// skyClientOptions configures newSkyClient.
type skyClientOptions struct {
	// Timeout is the whole-request deadline; 0 is none.
	Timeout time.Duration
	// Transport is an egress transport (newSkyEgressTransport /
	// newSkyFixedTransport), optionally wrapped (testHttpTransport). nil uses
	// skyDefaultEgressTransport.
	Transport http.RoundTripper
	// NoRedirects returns the first response.
	NoRedirects bool
	// MaxRedirects caps the chain; 0 is 10.
	MaxRedirects int
}

// newSkyClient is the only http.Client constructor in rt.
func newSkyClient(o skyClientOptions) *http.Client {
	StackGuard()
	tr := o.Transport
	if tr == nil {
		tr = skyDefaultEgressTransport()
	}
	return &http.Client{
		Timeout:       o.Timeout,
		Transport:     tr,
		CheckRedirect: skyCheckRedirect(!o.NoRedirects, o.MaxRedirects),
	}
}

// skyDefaultEgressTransport is the shared egress transport with the standard
// library's default pool settings.
var skyDefaultEgressTransport = sync.OnceValue(func() *skyEgressTransport {
	return newSkyEgressTransport(nil)
})

// ─── errors for the Sky surface ─────────────────────────────────────────

// httpCodeEgressRefused is the http domain's code for a refused destination.
const httpCodeEgressRefused = "EgressRefused"

// egressRefusalErr turns a refused dial into a PermissionDenied Error with the
// domain failure http / EgressRefused (attributes op, address, reason). nil
// when err is not an egress refusal.
func egressRefusalErr(op string, err error) any {
	var ref *EgressRefusedError
	if !errors.As(err, &ref) {
		return nil
	}
	f := DomainFailure{Domain: "http", Code: httpCodeEgressRefused, RetryAfterMs: -1}.
		With("op", op).
		With("address", ref.Addr).
		With("reason", ref.Reason)
	return Err[any, any](ErrDomain(errKindPermissionDenied, op+": "+ref.Error(), f))
}

// httpEgressFromRecord reads the `egress` field of a Sky HttpRequest record
// (Http.publicOnly / allowPrivate, and the header names withBearer /
// withApiKey recorded). A record without the field (a build from before
// v0.33.0) gets the default policy. Nothing in the record opens a metadata
// address: only Egress_requestMetadata sets allowMetadata.
func httpEgressFromRecord(rec any) egressPolicy {
	var p egressPolicy
	e := recordField(rec, "Egress", "egress")
	if e == nil {
		return p
	}
	pub, _ := recordField(e, "PublicOnly", "publicOnly").(bool)
	priv, _ := recordField(e, "AllowPrivate", "allowPrivate").(bool)
	switch {
	case pub: // publicOnly wins over allowPrivate: the safer of the two
		p.mode = egressModePublic
	case priv:
		p.mode = egressModePrivate
	}
	p.secretHeaders = egressStringList(recordField(e, "SecretHeaders", "secretHeaders"))
	// `origin : Maybe Origin` (Http.atOrigin, v0.35.6). A record without the field
	// (a build from before v0.35.6) has no origin.
	if m := recordField(e, "Origin", "origin"); m != nil && MaybeTag(m) == 0 {
		o := asOrigin(MaybeJust(m))
		p.origin = &o
	}
	return p
}

// egressOriginRefusal is the check of a request built with Http.atOrigin: nil when
// the policy has no origin, or when u has the policy's origin and no "." or
// ".." path segment.
func egressOriginRefusal(p egressPolicy, u *url.URL) error {
	StackGuard()
	if p.origin == nil {
		return nil
	}
	o := *p.origin
	if !o.valid() {
		return &EgressRefusedError{Addr: egressURLOrigin(u), Reason: "origin", Detail: o.problem()}
	}
	if !originHas(o, u) {
		return &EgressRefusedError{Addr: egressURLOrigin(u), Reason: "origin-mismatch", Detail: o.canonicalText()}
	}
	// An empty segment before the last ("//") on the path as sent.
	raw := strings.Split(u.EscapedPath(), "/")
	for i := 1; i < len(raw)-1; i++ {
		if raw[i] == "" {
			return &EgressRefusedError{Addr: egressURLOrigin(u), Reason: "path-segment", Detail: o.canonicalText()}
		}
	}
	// A "." or ".." segment after one percent-decoding, split on "/" and
	// "\": a server that decodes %2F or treats "\" as "/" (some do) would
	// otherwise go up the path ("..%2Fadmin"). A double-encoded dot
	// (%252e) is outside this check.
	dec, err := url.PathUnescape(u.EscapedPath())
	if err != nil {
		dec = u.EscapedPath()
	}
	for _, seg := range strings.FieldsFunc(dec, func(r rune) bool { return r == '/' || r == '\\' }) {
		// A ";" parameter is dropped by some servers (Tomcat, Spring), so
		// "..;x" is "..".
		if i := strings.IndexByte(seg, ';'); i >= 0 {
			seg = seg[:i]
		}
		if seg == "." || seg == ".." {
			return &EgressRefusedError{Addr: egressURLOrigin(u), Reason: "path-segment", Detail: o.canonicalText()}
		}
	}
	return nil
}

// egressRoutingHeaders are request headers that a proxy or a service mesh
// reads to choose the destination: on a request built with Http.atOrigin they could
// send it to another service while its URL keeps the origin.
var egressRoutingHeaders = []string{
	"L5d-Dst-Override",          // Linkerd
	"X-Envoy-Original-Dst-Host", // Envoy / Istio original_dst
	"X-Forwarded-Host",
	"X-Forwarded-Server",
	"Forwarded",
	"X-Host",
	"X-Original-Host",
	"X-Http-Host-Override",
	"X-Original-Url",
	"X-Rewrite-Url",
	// Go's client never sends Header["Host"]; refused so a later change that
	// copies it into req.Host cannot reach an Http.atOrigin request.
	"Host",
}

// egressOriginHeaderRefusal refuses a routing header on an Http.atOrigin request.
func egressOriginHeaderRefusal(p egressPolicy, u *url.URL, h http.Header) error {
	if p.origin == nil {
		return nil
	}
	// Match in any case, and with "_" for "-" (a proxy may read
	// X_Forwarded_Host as X-Forwarded-Host).
	for k := range h {
		key := strings.ToLower(strings.ReplaceAll(k, "_", "-"))
		for _, name := range egressRoutingHeaders {
			if key == strings.ToLower(name) {
				return &EgressRefusedError{Addr: egressURLOrigin(u), Reason: "routing-header", Detail: name}
			}
		}
	}
	return nil
}

// egressOriginRefusalOf is egressOriginRefusal on a URL string: an Http.atOrigin
// request whose URL does not parse is refused too.
func egressOriginRefusalOf(p egressPolicy, raw string) error {
	if p.origin == nil {
		return nil
	}
	u, err := url.Parse(raw)
	if err != nil {
		o := *p.origin
		if !o.valid() {
			return &EgressRefusedError{Reason: "origin", Detail: o.problem()}
		}
		return &EgressRefusedError{Addr: "an URL that does not parse", Reason: "origin-mismatch", Detail: o.canonicalText()}
	}
	return egressOriginRefusal(p, u)
}

// originHas reports whether u has the origin o: the same scheme, host and
// effective port, no user info and no opaque part.
func originHas(o Origin, u *url.URL) bool {
	if u == nil || !o.valid() || u.User != nil || u.Opaque != "" {
		return false
	}
	if !strings.EqualFold(u.Scheme, o.scheme) {
		return false
	}
	h := strings.ToLower(u.Hostname())
	if a, err := netip.ParseAddr(h); err == nil && a.Is6() {
		h = a.String()
	}
	return h == o.host && egressPort(u) == o.effectivePort()
}

// egressURLOrigin is the scheme://host[:port] of u, for an error text.
func egressURLOrigin(u *url.URL) string {
	if u == nil {
		return ""
	}
	return u.Scheme + "://" + u.Host
}

// egressStringList reads a Sky `List String` in any of its runtime shapes.
func egressStringList(v any) []string {
	switch l := v.(type) {
	case nil:
		return nil
	case []string:
		return append([]string(nil), l...)
	case []any:
		out := make([]string, 0, len(l))
		for _, x := range l {
			if s, ok := x.(string); ok {
				out = append(out, s)
			}
		}
		return out
	}
	var out []string
	for _, x := range asList(v) {
		if s, ok := x.(string); ok {
			out = append(out, s)
		}
	}
	return out
}
