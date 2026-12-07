package rt

// client_ip.go — who the client is (v0.33.0).
//
// This file is the ONE reader of a request's peer address (`RemoteAddr`) and
// of the client-address headers (`X-Forwarded-For`, `X-Real-Ip`). Every other
// file asks it: Server.clientIp, the rate limiters, telemetry, Std.Analytics,
// the Std.Ai device fallback, the console audit log. gate_client_ip_test.go
// fails the build on a read anywhere else (cookie_secure.go keeps the scheme
// headers, X-Forwarded-Proto / X-Forwarded-Ssl, which stay trusted from any
// peer because a forged one can only turn Secure ON).
//
// # Trust
//
// A header that names the client is only as good as the peer that sent it.
// With no setting, NO peer is trusted: the client is the peer, whatever
// `X-Forwarded-For` says. A client cannot choose its own address.
//
// The app names its proxies in code first:
//
//	App.withTrustedProxies [ "10.0.0.0/8", "127.0.0.1" ]   -- addresses / CIDRs
//	App.withTrustedProxyHops 1                             -- a count, for a
//	                                                        -- platform whose
//	                                                        -- proxy addresses change
//
// (`Live.withTrustedProxies` / `Server.withTrustedProxies` are the same
// settings.) The operator's `SKY_TRUSTED_PROXIES` (comma list) and
// `SKY_TRUSTED_PROXY_HOPS` may only NARROW what the code opened; alone they
// open nothing. One rule covers every combination:
//
//   - The code opens trust only with a non-empty list or a hop count above 0.
//     `withTrustedProxies []` and `withTrustedProxyHops 0` open nothing.
//   - When the code opens nothing, both variables are refused (named in the
//     start-up report, with the builder to use) and no peer is trusted.
//     Before v0.33.0 `SKY_TRUSTED_PROXIES=10.0.0.0/8` alone let any peer in
//     10/8 name the client.
//   - When the code opens trust, an env list must lie inside the code's list
//     (an entry outside it is refused); under a code hop count with no list
//     (which trusts every peer as the first proxy), an env list narrows that
//     to the listed peers. An env list whose every entry is refused trusts
//     nothing.
//   - Env hops must be 1 or more and no higher than a code hop count above
//     0; with no such count they are refused. 0 is refused: a hop count of 0
//     means "skip every trusted hop, no limit", so it would remove the
//     code's cap. Only the code's `withTrustedProxyHops 0` (or no hop
//     count) beside a list means that.
//   - A range wider than /8 (IPv4) or /16 (IPv6) is refused in code and env:
//     `0.0.0.0/0`, `::/0`, `::ffff:0.0.0.0/96` and a split into halves all
//     trust addresses no proxy holds. An IPv4-mapped range is read as its
//     IPv4 range (parseTrustEntry).
//
// The resolved set is printed in the start-up report.
//
// # The client
//
// From an untrusted peer the client is the peer. From a trusted peer, every
// `X-Forwarded-For` line is joined (a client can send its own line; Go keeps
// each line, and a proxy appends to the last), and the list is read from the
// right: each trusted hop is skipped, and the first untrusted address is the
// client. With a hop count N and no address list, the client is the entry N
// places from the right. A client-written entry on the left is never reached.

import (
	"net"
	"net/http"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
)

// The header names this file owns. Kept as constants so no other file needs
// the literals (gate_client_ip_test.go).
const (
	headerXForwardedFor = "X-Forwarded-For"
	headerXRealIP       = "X-Real-Ip"
)

// proxyTrust is the resolved trust set.
type proxyTrust struct {
	nets []*net.IPNet
	hops int
	// source says where the set came from, for the start-up report:
	// "code", "env", "code, narrowed by env" or "" (none).
	source string
	// refused lists the entries that were not accepted, with the reason.
	refused []string
}

// configured reports whether any peer is trusted to name the client.
func (t proxyTrust) configured() bool { return len(t.nets) > 0 || t.hops > 0 }

// trusts reports whether ip is one of the trusted proxies. With a hop count
// and no address list, every peer counts as the first proxy.
func (t proxyTrust) trusts(ip net.IP) bool {
	if ip == nil {
		return false
	}
	if len(t.nets) == 0 {
		return t.hops > 0
	}
	for _, n := range t.nets {
		if n.Contains(ip) {
			return true
		}
	}
	return false
}

// describe renders the set for the start-up report.
func (t proxyTrust) describe() string {
	if !t.configured() {
		return "none (X-Forwarded-For is ignored; set App.withTrustedProxies behind a proxy)"
	}
	var parts []string
	if len(t.nets) > 0 {
		var s []string
		for _, n := range t.nets {
			s = append(s, n.String())
		}
		parts = append(parts, strings.Join(s, ", "))
	}
	if t.hops > 0 {
		parts = append(parts, "hops "+strconv.Itoa(t.hops))
	}
	return strings.Join(parts, "; ") + " (" + t.source + ")"
}

// The narrowest a trusted range may be is not limited; the WIDEST is. No real
// proxy range is wider than a /8 (IPv4) or a /16 (IPv6), and a wider one, or
// two halves of the address space (`0.0.0.0/1` + `128.0.0.0/1`), trusts
// addresses no proxy holds, so any client there could name its own address.
const (
	trustMinPrefixV4 = 8
	trustMinPrefixV6 = 16
)

// parseTrustEntry reads one address or CIDR range. It is the ONE parser of a
// trusted range: the code builder (validProxyAddress, at install), the code
// list and the env list (resolveProxyTrust) all call it, so one rule holds:
//
//   - A bare address is its own /32 or /128.
//   - An IPv4-mapped IPv6 address or range (`::ffff:10.0.0.0/104`) is read as
//     its IPv4 form (`10.0.0.0/8`), so it matches an IPv4 peer and a peer in
//     mapped form alike. An IPv6 range with a prefix under 96 that holds the
//     whole mapped block (every IPv4 address) is refused.
//   - A range wider than /8 (IPv4) or /16 (IPv6) is refused, naming the
//     minimum. That covers `0.0.0.0/0`, `::/0`, `::ffff:0.0.0.0/96` (every
//     IPv4 address) and the two-halves split.
func parseTrustEntry(e string) (*net.IPNet, string) {
	e = strings.TrimSpace(e)
	if e == "" {
		return nil, ""
	}
	if !strings.Contains(e, "/") {
		ip := net.ParseIP(e)
		if ip == nil {
			return nil, e + ": not an IP address or CIDR range"
		}
		if v4 := ip.To4(); v4 != nil {
			return &net.IPNet{IP: v4, Mask: net.CIDRMask(32, 32)}, ""
		}
		return &net.IPNet{IP: ip, Mask: net.CIDRMask(128, 128)}, ""
	}
	_, n, err := net.ParseCIDR(e)
	if err != nil {
		return nil, e + ": not an IP address or CIDR range"
	}
	ones, bits := n.Mask.Size()
	if bits == 128 && n.IP.To4() != nil {
		n = &net.IPNet{IP: n.IP.To4(), Mask: net.CIDRMask(ones-96, 32)}
		ones, bits = ones-96, 32
	}
	every := ""
	if ones == 0 {
		every = "trusts every address; "
	}
	if bits == 32 && ones < trustMinPrefixV4 {
		return nil, e + ": " + every + "too wide (refused; an IPv4 range must be /" +
			strconv.Itoa(trustMinPrefixV4) + " or longer: name the proxies' range)"
	}
	if bits == 128 && ones < trustMinPrefixV6 {
		return nil, e + ": " + every + "too wide (refused; an IPv6 range must be /" +
			strconv.Itoa(trustMinPrefixV6) + " or longer: name the proxies' range)"
	}
	// An IPv6 range that holds the whole IPv4-mapped block (::ffff:0:0/96)
	// with a prefix under 96 is refused: its IPv4 part is every IPv4 address.
	if bits == 128 && ones < 96 && net.ParseIP("::ffff:0:0").Mask(n.Mask).Equal(n.IP) {
		return nil, e + ": holds every IPv4-mapped address (refused; name the proxies' IPv4 range)"
	}
	return n, ""
}

// netWithin reports whether every address of inner is in outer.
func netWithin(inner, outer *net.IPNet) bool {
	io, ib := inner.Mask.Size()
	oo, ob := outer.Mask.Size()
	return ib == ob && io >= oo && outer.Contains(inner.IP)
}

// resolveProxyTrust applies the precedence code > env (narrow only) > none.
//
// One rule decides every combination. The code OPENS trust only with a
// non-empty list or a hop count above 0 (`withTrustedProxies []` and
// `withTrustedProxyHops 0` open nothing). When the code opens nothing, every
// env value is refused, naming the builder. When it opens trust, the env may
// only narrow it: an env list must lie inside the code's list (under a hop
// count with no list, which trusts every peer as the first proxy, any list
// narrows it), and env hops must be 1 or more and no higher than a code hop
// count above 0 (with no such count they are refused). An env list whose every entry is refused
// trusts nothing.
func resolveProxyTrust(codeList []string, codeListSet bool, codeHops int, codeHopsSet bool, envList, envHops string) proxyTrust {
	var t proxyTrust
	var codeNets []*net.IPNet
	for _, e := range codeList {
		n, why := parseTrustEntry(e)
		if why != "" {
			t.refused = append(t.refused, "App.withTrustedProxies "+why)
			continue
		}
		if n != nil {
			codeNets = append(codeNets, n)
		}
	}
	if !codeHopsSet || codeHops < 0 {
		codeHops = 0
	}
	listOpens := len(codeNets) > 0
	hopsOpen := codeHops > 0
	codeOpens := listOpens || hopsOpen
	if codeOpens {
		t.nets, t.hops, t.source = codeNets, codeHops, "code"
	}
	narrowed := false

	if v := strings.TrimSpace(envList); v != "" {
		if !codeOpens {
			t.refused = append(t.refused, "SKY_TRUSTED_PROXIES "+strconv.Quote(v)+
				": refused, the app names no trusted proxies (the env may only narrow them; "+
				"name the proxies in code with App.withTrustedProxies)")
		} else {
			var envNets []*net.IPNet
			for _, e := range strings.Split(v, ",") {
				n, why := parseTrustEntry(e)
				if why != "" {
					t.refused = append(t.refused, "SKY_TRUSTED_PROXIES "+why)
					continue
				}
				if n == nil {
					continue
				}
				if listOpens {
					inside := false
					for _, c := range codeNets {
						if netWithin(n, c) {
							inside = true
							break
						}
					}
					if !inside {
						t.refused = append(t.refused, "SKY_TRUSTED_PROXIES "+n.String()+
							": outside the proxies the code names (the env may only narrow App.withTrustedProxies)")
						continue
					}
				}
				envNets = append(envNets, n)
			}
			narrowed = true
			if len(envNets) == 0 {
				// Every entry refused: the narrowest reading, trust nothing.
				t.nets, t.hops = nil, 0
			} else {
				t.nets = envNets
			}
		}
	}

	if v := strings.TrimSpace(envHops); v != "" {
		n, err := strconv.Atoi(v)
		switch {
		case !codeOpens:
			t.refused = append(t.refused, "SKY_TRUSTED_PROXY_HOPS "+strconv.Quote(v)+
				": refused, the app names no trusted proxies (the env may only lower the hop count; "+
				"set it in code with App.withTrustedProxyHops)")
		case err != nil || n < 1:
			// 0 is refused: a hop count of 0 means "skip every trusted hop,
			// no limit", which would remove the code's cap, not lower it.
			t.refused = append(t.refused, "SKY_TRUSTED_PROXY_HOPS "+strconv.Quote(v)+
				": not a count of 1 or more (the env may only lower App.withTrustedProxyHops, "+
				"and 0 would remove its limit)")
		case !hopsOpen:
			t.refused = append(t.refused, "SKY_TRUSTED_PROXY_HOPS "+strconv.Quote(v)+
				": refused, the app sets no hop count (the env may only lower App.withTrustedProxyHops)")
		case n > codeHops:
			t.refused = append(t.refused, "SKY_TRUSTED_PROXY_HOPS "+strconv.Itoa(n)+
				": higher than App.withTrustedProxyHops "+strconv.Itoa(codeHops)+" (the env may only lower it)")
		case t.configured():
			t.hops, narrowed = n, true
		}
	}

	if !t.configured() {
		t.nets, t.hops = nil, 0
	}
	if codeOpens && narrowed {
		t.source = "code, narrowed by env"
	}
	return t
}

// proxyTrustCache keeps the resolved set for the last inputs, so a request
// does not parse the lists again.
type proxyTrustCached struct {
	key string
	t   proxyTrust
}

var (
	proxyTrustCache    atomic.Pointer[proxyTrustCached]
	proxyTrustWarnMu   sync.Mutex
	proxyTrustWarned   = map[string]bool{}
	proxyTrustOverride atomic.Pointer[proxyTrust] // tests only
)

// currentProxyTrust is the trust set in force: the app's builders
// (AppSecurityConfig), then the env fallback.
func currentProxyTrust() proxyTrust {
	if o := proxyTrustOverride.Load(); o != nil {
		return *o
	}
	s := AppSecurityConfig()
	envList := skyGetenv("TRUSTED_PROXIES")
	envHops := skyGetenv("TRUSTED_PROXY_HOPS")
	key := strings.Join(s.TrustedProxies, "\n") + "|" + strconv.FormatBool(s.TrustedProxiesSet) + "|" +
		strconv.Itoa(s.TrustedProxyHops) + "|" + strconv.FormatBool(s.TrustedProxyHopsSet) + "|" + envList + "|" + envHops
	if c := proxyTrustCache.Load(); c != nil && c.key == key {
		return c.t
	}
	t := resolveProxyTrust(s.TrustedProxies, s.TrustedProxiesSet, s.TrustedProxyHops, s.TrustedProxyHopsSet, envList, envHops)
	proxyTrustCache.Store(&proxyTrustCached{key: key, t: t})
	proxyTrustWarnMu.Lock()
	for _, r := range t.refused {
		if !proxyTrustWarned[r] {
			proxyTrustWarned[r] = true
			logEmit(logLevelError, "error", "trusted proxy setting refused: "+r, nil)
		}
	}
	proxyTrustWarnMu.Unlock()
	return t
}

// proxyTrustReportLine is the start-up report's line for the trust set.
func proxyTrustReportLine() string {
	return "trusted proxies: " + currentProxyTrust().describe()
}

// peerIPString strips the port and IPv6 brackets from a RemoteAddr.
func peerIPString(addr string) string {
	addr = strings.TrimSpace(addr)
	if h, _, err := net.SplitHostPort(addr); err == nil {
		return h
	}
	return strings.TrimSuffix(strings.TrimPrefix(addr, "["), "]")
}

// forwardedHopIP reads one X-Forwarded-For entry: an address, with a port
// or IPv6 brackets allowed. nil when it is not an address.
func forwardedHopIP(e string) net.IP {
	e = strings.TrimSpace(e)
	if e == "" {
		return nil
	}
	if ip := net.ParseIP(e); ip != nil {
		return ip
	}
	if h, _, err := net.SplitHostPort(e); err == nil {
		return net.ParseIP(strings.TrimSuffix(strings.TrimPrefix(h, "["), "]"))
	}
	return net.ParseIP(strings.TrimSuffix(strings.TrimPrefix(e, "["), "]"))
}

// splitForwardedFor joins every X-Forwarded-For line and splits the list.
func splitForwardedFor(lines []string) []string {
	var out []string
	for _, l := range lines {
		for _, e := range strings.Split(l, ",") {
			if e = strings.TrimSpace(e); e != "" {
				out = append(out, e)
			}
		}
	}
	return out
}

// resolveClientIP is the rule, as a pure function. peer is the RemoteAddr,
// xff every X-Forwarded-For line, realIP the X-Real-Ip value.
func resolveClientIP(t proxyTrust, peer string, xff []string, realIP string) string {
	p := peerIPString(peer)
	pip := net.ParseIP(p)
	if !t.configured() || !t.trusts(pip) {
		return canonicalIP(p, pip)
	}
	hops := splitForwardedFor(xff)
	if len(hops) == 0 {
		// A trusted proxy that sets only X-Real-Ip (nginx's realip pattern).
		if ip := forwardedHopIP(realIP); ip != nil {
			return ip.String()
		}
		return canonicalIP(p, pip)
	}
	// nearest is the last address we have reason to believe: the peer, then
	// each trusted hop as we walk left.
	nearest := canonicalIP(p, pip)
	if len(t.nets) == 0 {
		// Hop count only: the peer is proxy 1, and each of the other hops-1
		// proxies appended one entry. The client is entry hops from the right.
		idx := len(hops) - t.hops
		if idx < 0 {
			idx = 0
		}
		if ip := forwardedHopIP(hops[idx]); ip != nil {
			return ip.String()
		}
		// Not an address where the client should be: the entry to its right
		// was written by a trusted proxy and is the best we know.
		for j := idx + 1; j < len(hops); j++ {
			if ip := forwardedHopIP(hops[j]); ip != nil {
				return ip.String()
			}
		}
		return nearest
	}
	skipped := 0
	for i := len(hops) - 1; i >= 0; i-- {
		ip := forwardedHopIP(hops[i])
		if ip == nil {
			// Garbage where an address should be: stop at the last hop a
			// trusted proxy vouched for.
			return nearest
		}
		if t.trusts(ip) && (t.hops == 0 || skipped < t.hops-1) {
			nearest = ip.String()
			skipped++
			continue
		}
		return ip.String()
	}
	// Every hop is a trusted proxy: the leftmost is the closest to the client.
	return nearest
}

// canonicalIP renders a parsed address in its standard form, else the raw
// text (an unparseable RemoteAddr, such as a unix socket path or a test's
// fake address, keeps its value).
func canonicalIP(raw string, ip net.IP) string {
	if ip != nil {
		return ip.String()
	}
	return raw
}

// clientBucketKey turns a client address into the key a per-client limit
// counts: the port is dropped (it changes per connection), an IPv4-mapped
// IPv6 address is its IPv4 address, and an IPv6 address counts by its /64
// (one client holds a whole /64). Anything that does not parse is used as
// given. The rate limiters and Auth.login (authClientKey) share it.
func clientBucketKey(addr string) string {
	a := strings.TrimSpace(addr)
	if host, _, err := net.SplitHostPort(a); err == nil {
		a = host
	}
	ip := net.ParseIP(a)
	if ip == nil {
		return a
	}
	if v4 := ip.To4(); v4 != nil {
		return v4.String()
	}
	return ip.Mask(net.CIDRMask(64, 128)).String() + "/64"
}

// clientIPOf is the client address of an HTTP request.
func clientIPOf(r *http.Request) string {
	if r == nil {
		return ""
	}
	return resolveClientIP(currentProxyTrust(), r.RemoteAddr, r.Header.Values(headerXForwardedFor), r.Header.Get(headerXRealIP))
}

// requestPeerAddr is the peer address of an HTTP request (`host:port`), for
// the SkyRequest the handlers receive. It is NOT the client behind a proxy:
// ask clientIPOf / clientIPOfSky for that.
func requestPeerAddr(r *http.Request) string {
	if r == nil {
		return ""
	}
	return r.RemoteAddr
}

// skyHeaderLines reads a header of a SkyRequest as its lines. The request
// carries one joined value per name (canonicalRequestHeaders).
func skyHeaderLines(headers map[string]any, name string) []string {
	v, ok := requestHeaderLookup(headers, name)
	if !ok || v == nil {
		return nil
	}
	s := AsString(v)
	if s == "" {
		return nil
	}
	return []string{s}
}

// clientIPOfSky is the client address of a SkyRequest (Server.clientIp).
func clientIPOfSky(r SkyRequest) string {
	real := ""
	if v, ok := requestHeaderLookup(r.Headers, headerXRealIP); ok {
		real = AsString(v)
	}
	return resolveClientIP(currentProxyTrust(), r.RemoteAddr, skyHeaderLines(r.Headers, headerXForwardedFor), real)
}

// skyRequestHasPeer reports whether the SkyRequest came from a connection
// (a handler called directly by a test has none).
func skyRequestHasPeer(r SkyRequest) bool { return strings.TrimSpace(r.RemoteAddr) != "" }

// ── Rate-limit keys ──────────────────────────────────────────────────

// rateLimitGlobalKey is the one key every request shares when the limiter
// cannot tell clients apart (an unconfigured proxy).
const rateLimitGlobalKey = "\x00global"

// unconfiguredProxy watches for the deployment where every request comes
// through one private proxy that the app does not trust: then every client
// has the proxy's address, and a per-address limit would let one client use
// up everyone's quota while the "per client" label hides it. The limiters
// then apply their limit to all traffic together (global only) and warn once.
var unconfiguredProxy struct {
	mu     sync.Mutex
	peer   string // the first peer seen
	mixed  bool   // a second peer was seen: not a lone proxy
	warned bool
}

// resetUnconfiguredProxy is for tests.
func resetUnconfiguredProxy() {
	unconfiguredProxy.mu.Lock()
	unconfiguredProxy.peer, unconfiguredProxy.mixed, unconfiguredProxy.warned = "", false, false
	unconfiguredProxy.mu.Unlock()
}

// isPrivatePeer reports a loopback, private (RFC 1918 / ULA) or link-local
// address: where a proxy in front of the app sits.
func isPrivatePeer(ip net.IP) bool {
	return ip != nil && (ip.IsLoopback() || ip.IsPrivate() || ip.IsLinkLocalUnicast())
}

// rateLimitKeyFor is the key a limiter counts a request against: the client
// address when the trust set can say who the client is, else the peer,
// except behind an unconfigured proxy, where it is the one global key.
//
// An IPv6 client counts by its /64 (clientBucketKey), the same as Auth.login:
// one client holds a whole /64, and keying on the full address let it rotate
// addresses and get a fresh bucket each time (v0.33.0).
func rateLimitKeyFor(t proxyTrust, peer string, xff []string, realIP string) string {
	if t.configured() {
		return clientBucketKey(resolveClientIP(t, peer, xff, realIP))
	}
	p := peerIPString(peer)
	pip := net.ParseIP(p)
	key := clientBucketKey(canonicalIP(p, pip))
	hasXFF := len(splitForwardedFor(xff)) > 0
	u := &unconfiguredProxy
	u.mu.Lock()
	defer u.mu.Unlock()
	if u.mixed {
		return key
	}
	if u.peer == "" {
		u.peer = key
	} else if u.peer != key {
		u.mixed = true
		return key
	}
	if hasXFF && isPrivatePeer(pip) {
		if !u.warned {
			u.warned = true
			logEmit(logLevelWarn, "warn",
				"requests arrive through a proxy ("+key+" sends X-Forwarded-For) that the app does not trust: "+
					"rate limits now count all clients together. Name the proxy with App.withTrustedProxies "+
					"(or SKY_TRUSTED_PROXIES) so each client gets its own limit; see docs/migration/v0.33.md#trusted-proxies", nil)
		}
		return rateLimitGlobalKey
	}
	return key
}

// rateLimitKeyOfSky is rateLimitKeyFor for a SkyRequest.
func rateLimitKeyOfSky(r SkyRequest) string {
	real := ""
	if v, ok := requestHeaderLookup(r.Headers, headerXRealIP); ok {
		real = AsString(v)
	}
	return rateLimitKeyFor(currentProxyTrust(), r.RemoteAddr, skyHeaderLines(r.Headers, headerXForwardedFor), real)
}

// rateLimitKeyOf is rateLimitKeyFor for an HTTP request.
func rateLimitKeyOf(r *http.Request) string {
	return rateLimitKeyFor(currentProxyTrust(), r.RemoteAddr, r.Header.Values(headerXForwardedFor), r.Header.Get(headerXRealIP))
}

// ── Header lists ─────────────────────────────────────────────────────

// commaListHeaders are the request headers whose lines are one list
// (RFC 9110 §5.3): a second line continues the list. They are joined with
// ", " so a reader sees every value, and so a client-sent first line cannot
// hide the line a proxy appended. Every other header keeps its first line.
var commaListHeaders = map[string]bool{
	"Accept":            true,
	"Accept-Encoding":   true,
	"Accept-Language":   true,
	"Cache-Control":     true,
	"Connection":        true,
	"Forwarded":         true,
	"If-Match":          true,
	"If-None-Match":     true,
	"Pragma":            true,
	"Prefer":            true,
	"Te":                true,
	"Trailer":           true,
	"Upgrade":           true,
	"Via":               true,
	"Warning":           true,
	headerXForwardedFor: true,
}

// joinRequestHeaderLines is the one value a SkyRequest carries for a header:
// the lines of a comma-list header joined with ", ", the Cookie lines joined
// with "; ", and otherwise the first line.
func joinRequestHeaderLines(name string, lines []string) string {
	if len(lines) == 0 {
		return ""
	}
	if len(lines) == 1 {
		return lines[0]
	}
	switch {
	case commaListHeaders[name]:
		return strings.Join(lines, ", ")
	case name == "Cookie":
		return strings.Join(lines, "; ")
	}
	return lines[0]
}

// headerValuesOf splits a header's joined value into its values: the
// elements of a comma-list header (quoted strings kept whole), else the one
// value.
func headerValuesOf(name, joined string) []string {
	StackGuard()
	if joined == "" {
		return nil
	}
	if !commaListHeaders[name] {
		return []string{joined}
	}
	var out []string
	var b strings.Builder
	inQuote, esc := false, false
	flush := func() {
		if s := strings.TrimSpace(b.String()); s != "" {
			out = append(out, s)
		}
		b.Reset()
	}
	for _, r := range joined {
		switch {
		case esc:
			esc = false
		case inQuote && r == '\\':
			esc = true
		case r == '"':
			inQuote = !inQuote
		case r == ',' && !inQuote:
			flush()
			continue
		}
		b.WriteRune(r)
	}
	flush()
	return out
}

// skyHeaderValues is Server.headerValues: every value of a header, the name
// matched without case.
func skyHeaderValues(r SkyRequest, name string) []string {
	canon := http.CanonicalHeaderKey(name)
	var keys []string
	for k := range r.Headers {
		if strings.EqualFold(k, name) {
			keys = append(keys, k)
		}
	}
	sort.Strings(keys)
	var out []string
	for _, k := range keys {
		out = append(out, headerValuesOf(canon, AsString(r.Headers[k]))...)
	}
	return out
}
