package rt

// app_security_config.go — the security builder surface of v0.33.0, as data.
//
// The `Std.App` builders (`App.withMaxBody`, `withHsts`, `withCsp`, …), their
// `Std.Live` twins and the `Sky.Http.Server` settings (`Server.listenWith`)
// each turn their argument into one `( key, text )` pair. This file parses the
// pairs into an AppSecurity value and keeps it:
//
//   - process-wide (AppSecurityConfig), installed by `App.applySecurity` in a
//     Sky.Spa split backend, by `Server.listenWith`, and by `Live.app` /
//     `Live.serve` (the last app to start wins);
//   - per Sky.Live app (LiveSecurityConfig), in the app's config map under the
//     key "Security" (app_security_config_live.go).
//
// Per route (`Server.withMaxBody`, `withMaxUpload`, `crossSitePost`) the
// settings are kept by "METHOD pattern" (RouteSecurityConfig), as the CSRF
// exemptions of Server.rpc are (WithoutCsrfMethod).
//
// This phase STORES the values only. Nothing in the runtime reads them yet,
// so every request behaves as it did before; the later phases read the
// getters here and apply the precedence code builder > operator env (which
// may only lower a limit or turn a protection on) > safe default.
//
// Every value is checked when it is installed: a bad number, a header value
// that is not one, or a CSP source that is not a source expression fails the
// boot Task with InvalidInput naming the builder, so a typing mistake cannot
// weaken a setting in silence.

import (
	"fmt"
	"net/url"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
)

// AppSecurity is one app's security settings. A field is meaningful only
// when its *Set flag is true; an unset field means "today's behaviour".
type AppSecurity struct {
	MaxBody    int64 // App.withMaxBody: bytes of one request body
	MaxBodySet bool

	MaxUpload    int64 // App.withMaxUpload: bytes of one upload request
	MaxUploadSet bool

	TrustedProxies    []string // App.withTrustedProxies: addresses or CIDRs
	TrustedProxiesSet bool

	TrustedProxyHops    int // App.withTrustedProxyHops
	TrustedProxyHopsSet bool

	Hsts    string // App.withHsts: the header value, "" for Hsts.off
	HstsSet bool

	Csp    string // App.withCsp: the header value, "" for Csp.off
	CspSet bool

	FrameAncestors    []string // App.withFrameAncestors
	FrameAncestorsSet bool

	ConsoleEmbedOrigin    string // App.withConsoleEmbedOrigin
	ConsoleEmbedOriginSet bool

	// ConsoleOidc*: App.withConsoleOidc { issuer, clientId } (#412).
	ConsoleOidcIssuer   string
	ConsoleOidcClientID string
	ConsoleOidcSet      bool

	// ConsoleOperators: App.withConsoleOperators, the subjects and emails
	// with the console's operator role under OIDC (#412).
	ConsoleOperators    []string
	ConsoleOperatorsSet bool

	Session    string // App.withSession: the model's session field
	SessionSet bool

	PublicRpc    []string // App.withPublicRpc: Msg names
	PublicRpcSet bool

	ClientInput    []string // App.withClientInput: Msg names
	ClientInputSet bool

	RpcErrorDetail bool // App.withRpcErrorDetail

	EventRatePerSecond int // App.withEventRate
	EventRateBurst     int
	EventRateSet       bool

	MaxSessions    int // App.withMaxSessions
	MaxSessionsSet bool

	RecursionLimit    int // App.withRecursionLimit
	RecursionLimitSet bool

	// PublicEgress: App.withPublicEgress / Live.withPublicEgress /
	// Server.withPublicEgress. Outbound HTTP refuses private, loopback and
	// reserved addresses for the whole process, as SKY_HTTP_EGRESS=public
	// does (http_egress.go). The env var may only turn it on as well.
	PublicEgress bool

	// OriginsOnly: App.withOriginsOnly / Live.withOriginsOnly /
	// Server.withOriginsOnly (v0.35.8). Strict mode: outbound HTTP refuses
	// every request a program builds that is not built with Http.atOrigin,
	// as SKY_HTTP_EGRESS=origins does (http_egress.go). The env var may only
	// turn it on as well.
	OriginsOnly bool

	// LatestRpc: App.withLatestRpc (v0.35.8, #561). The Msg constructors whose
	// server RPC is latest-wins: a newer call of the same Msg from the same
	// page cancels the older one (spa_rpc_latest.go).
	LatestRpc []string

	// ServerTimeouts: App.withServerTimeouts / Live.withServerTimeouts /
	// Server.withServerTimeouts, in milliseconds, each 1000 or more. The
	// SKY_HTTP_*_TIMEOUT env may only shorten them (server_timeouts.go).
	ServerReadHeaderTimeoutMs int
	ServerReadTimeoutMs       int
	ServerWriteTimeoutMs      int
	ServerIdleTimeoutMs       int
	ServerTimeoutsSet         bool

	// SessionState: App.withSessionState / Live.withSessionState is present
	// (Std.Session, session_state.go). Without it no Session call has a
	// session in scope.
	SessionState bool
}

// clone copies the slices so a caller cannot change a stored value.
func (s AppSecurity) clone() AppSecurity {
	c := s
	c.TrustedProxies = append([]string(nil), s.TrustedProxies...)
	c.FrameAncestors = append([]string(nil), s.FrameAncestors...)
	c.PublicRpc = append([]string(nil), s.PublicRpc...)
	c.ClientInput = append([]string(nil), s.ClientInput...)
	c.ConsoleOperators = append([]string(nil), s.ConsoleOperators...)
	c.LatestRpc = append([]string(nil), s.LatestRpc...)
	return c
}

var (
	appSecurityMu sync.RWMutex
	appSecurity   AppSecurity
	// appSecurityInstalled is called after each install, with the installed
	// value. Only the test-only dump (app_security_config_dump.go, build tag
	// sky_security_dump) sets it.
	appSecurityInstalled func(AppSecurity)
	// egressPublicOn mirrors AppSecurity.PublicEgress for the outbound
	// dialer (http_egress.go), which reads it on every request.
	egressPublicOn atomic.Bool
	// egressOriginsOnlyOn mirrors AppSecurity.OriginsOnly (strict mode).
	egressOriginsOnlyOn atomic.Bool
)

// AppSecurityConfig returns the process-wide settings (a copy).
func AppSecurityConfig() AppSecurity {
	appSecurityMu.RLock()
	defer appSecurityMu.RUnlock()
	return appSecurity.clone()
}

// setAppSecurity replaces the process-wide settings.
func setAppSecurity(s AppSecurity) {
	StackGuard()
	appSecurityMu.Lock()
	appSecurity = s.clone()
	sessionStateOn.Store(s.SessionState)
	egressPublicOn.Store(s.PublicEgress)
	egressOriginsOnlyOn.Store(s.OriginsOnly)
	spaLatestRpcSet(s.LatestRpc)
	hook := appSecurityInstalled
	appSecurityMu.Unlock()
	// App.withRecursionLimit raises the stack byte budget (stack_guard.go).
	refreshStackBudget()
	if hook != nil {
		hook(s.clone())
	}
}

// securityPair is one builder's encoded value.
type securityPair struct{ key, value string }

// securityPairsOf reads a Sky `List ( String, String )`.
func securityPairsOf(v any) []securityPair {
	items := AsList(v)
	out := make([]securityPair, 0, len(items))
	for _, it := range items {
		t := AsTuple2(it)
		out = append(out, securityPair{AsString(t.V0), AsString(t.V1)})
	}
	return out
}

// securityBuilder names the builder of a key, for error messages.
var securityBuilder = map[string]string{
	"maxBody":            "withMaxBody",
	"maxUpload":          "withMaxUpload",
	"trustedProxies":     "withTrustedProxies",
	"trustedProxyHops":   "withTrustedProxyHops",
	"hsts":               "withHsts",
	"csp":                "withCsp",
	"frameAncestors":     "withFrameAncestors",
	"consoleEmbedOrigin": "withConsoleEmbedOrigin",
	"consoleOidc":        "withConsoleOidc",
	"consoleOperators":   "withConsoleOperators",
	"session":            "withSession",
	"publicRpc":          "withPublicRpc",
	"clientInput":        "withClientInput",
	"rpcErrorDetail":     "withRpcErrorDetail",
	"eventRate":          "withEventRate",
	"maxSessions":        "withMaxSessions",
	"recursionLimit":     "withRecursionLimit",
	"sessionState":       "withSessionState",
	"publicEgress":       "withPublicEgress",
	"originsOnly":        "withOriginsOnly",
	"latestRpc":          "withLatestRpc",
	"serverTimeouts":     "withServerTimeouts",
}

// parseAppSecurity folds the pairs, in order, onto the zero value: a later
// pair for the same key wins, as a later builder call does.
func parseAppSecurity(pairs []securityPair) (AppSecurity, error) {
	StackGuard()
	var s AppSecurity
	for _, p := range pairs {
		b, ok := securityBuilder[p.key]
		if !ok {
			return AppSecurity{}, fmt.Errorf("unknown security setting %q", p.key)
		}
		fail := func(why string) error {
			return fmt.Errorf("%s: %s", b, why)
		}
		switch p.key {
		case "maxBody", "maxUpload":
			n, err := strconv.ParseInt(p.value, 10, 64)
			if err != nil || n < 1 {
				return AppSecurity{}, fail("the limit must be a whole number of bytes, 1 or more, not " + strconv.Quote(p.value))
			}
			if p.key == "maxBody" {
				s.MaxBody, s.MaxBodySet = n, true
			} else {
				s.MaxUpload, s.MaxUploadSet = n, true
			}
		case "trustedProxies":
			list := securityList(p.value)
			for _, a := range list {
				if !validProxyAddress(a) {
					return AppSecurity{}, fail("not an IP address or CIDR range: " + strconv.Quote(a))
				}
			}
			s.TrustedProxies, s.TrustedProxiesSet = list, true
		case "trustedProxyHops":
			n, err := strconv.Atoi(p.value)
			if err != nil || n < 0 {
				return AppSecurity{}, fail("the hop count must be 0 or more, not " + strconv.Quote(p.value))
			}
			s.TrustedProxyHops, s.TrustedProxyHopsSet = n, true
		case "hsts":
			v := ""
			if p.value != "off" {
				if !validHstsValue(p.value) {
					return AppSecurity{}, fail("not a Strict-Transport-Security value: " + strconv.Quote(p.value))
				}
				v = p.value
			}
			s.Hsts, s.HstsSet = v, true
		case "csp":
			v := ""
			if p.value != "off" {
				if err := validCspValue(p.value); err != nil {
					return AppSecurity{}, fail(err.Error())
				}
				v = p.value
			}
			s.Csp, s.CspSet = v, true
		case "frameAncestors":
			list := securityList(p.value)
			for _, src := range list {
				if !validCspSource(src) {
					return AppSecurity{}, fail("not a CSP source expression: " + strconv.Quote(src))
				}
			}
			s.FrameAncestors, s.FrameAncestorsSet = list, true
		case "consoleEmbedOrigin":
			if !validOrigin(p.value) {
				return AppSecurity{}, fail("not an origin (scheme://host[:port]): " + strconv.Quote(p.value))
			}
			s.ConsoleEmbedOrigin, s.ConsoleEmbedOriginSet = p.value, true
		case "consoleOidc":
			parts := strings.SplitN(p.value, "\n", 2)
			if len(parts) != 2 || strings.TrimSpace(parts[1]) == "" {
				return AppSecurity{}, fail("the issuer and the client id must not be empty")
			}
			issuer := strings.TrimRight(strings.TrimSpace(parts[0]), "/")
			if u, err := url.Parse(issuer); err != nil || u.Host == "" || (u.Scheme != "https" && u.Scheme != "http") || u.RawQuery != "" || u.Fragment != "" {
				return AppSecurity{}, fail("the issuer is not an http(s) URL with no query: " + strconv.Quote(parts[0]))
			}
			s.ConsoleOidcIssuer, s.ConsoleOidcClientID, s.ConsoleOidcSet = issuer, strings.TrimSpace(parts[1]), true
		case "consoleOperators":
			s.ConsoleOperators, s.ConsoleOperatorsSet = securityList(p.value), true
		case "session":
			if !validSkyName(p.value) {
				return AppSecurity{}, fail("not a field name: " + strconv.Quote(p.value))
			}
			s.Session, s.SessionSet = p.value, true
		case "publicRpc", "clientInput":
			list := securityList(p.value)
			for _, n := range list {
				if !validSkyName(n) {
					return AppSecurity{}, fail("not a Msg constructor name: " + strconv.Quote(n))
				}
			}
			if p.key == "publicRpc" {
				s.PublicRpc, s.PublicRpcSet = list, true
			} else {
				s.ClientInput, s.ClientInputSet = list, true
			}
		case "rpcErrorDetail":
			s.RpcErrorDetail = p.value == "on"
		case "publicEgress":
			if p.value != "on" {
				return AppSecurity{}, fail("not a public egress setting: " + strconv.Quote(p.value))
			}
			s.PublicEgress = true
		case "latestRpc":
			list := securityList(p.value)
			for _, n := range list {
				if !validSkyName(n) || n[0] < 'A' || n[0] > 'Z' {
					return AppSecurity{}, fail("not a Msg constructor name: " + strconv.Quote(n))
				}
			}
			s.LatestRpc = list
		case "originsOnly":
			if p.value != "on" {
				return AppSecurity{}, fail("not an origins-only setting: " + strconv.Quote(p.value))
			}
			s.OriginsOnly = true
		case "serverTimeouts":
			parts := strings.Fields(p.value)
			if len(parts) != 4 {
				return AppSecurity{}, fail("bad timeouts " + strconv.Quote(p.value))
			}
			// 1000 ms is the floor (serverTimeoutFloor, server_timeouts.go).
			var ms [4]int
			for i, part := range parts {
				n, err := strconv.Atoi(part)
				if err != nil || n < 1000 {
					return AppSecurity{}, fail("each timeout must be a whole number of milliseconds, 1000 or more, not " + strconv.Quote(p.value))
				}
				ms[i] = n
			}
			s.ServerReadHeaderTimeoutMs, s.ServerReadTimeoutMs = ms[0], ms[1]
			s.ServerWriteTimeoutMs, s.ServerIdleTimeoutMs = ms[2], ms[3]
			s.ServerTimeoutsSet = true
		case "sessionState":
			if p.value != "on" {
				return AppSecurity{}, fail("not a session state setting: " + strconv.Quote(p.value))
			}
			s.SessionState = true
		case "eventRate":
			parts := strings.Fields(p.value)
			if len(parts) != 2 {
				return AppSecurity{}, fail("bad rate " + strconv.Quote(p.value))
			}
			per, err1 := strconv.Atoi(parts[0])
			burst, err2 := strconv.Atoi(parts[1])
			if err1 != nil || err2 != nil || per < 1 || burst < 1 {
				return AppSecurity{}, fail("perSecond and burst must be 1 or more, not " + strconv.Quote(p.value))
			}
			s.EventRatePerSecond, s.EventRateBurst, s.EventRateSet = per, burst, true
		case "maxSessions", "recursionLimit":
			n, err := strconv.Atoi(p.value)
			if err != nil || n < 1 {
				return AppSecurity{}, fail("the limit must be 1 or more, not " + strconv.Quote(p.value))
			}
			if p.key == "maxSessions" {
				s.MaxSessions, s.MaxSessionsSet = n, true
			} else {
				s.RecursionLimit, s.RecursionLimitSet = n, true
			}
		}
	}
	return s, nil
}

// securityList splits a newline-joined list; "" is the empty list.
func securityList(v string) []string {
	if v == "" {
		return []string{}
	}
	out := []string{}
	for _, x := range strings.Split(v, "\n") {
		if x = strings.TrimSpace(x); x != "" {
			out = append(out, x)
		}
	}
	return out
}

// validProxyAddress accepts an address or a CIDR range by the ONE rule of
// parseTrustEntry (client_ip.go): an IPv4-mapped range is read as IPv4, and a
// range wider than /8 (IPv4) or /16 (IPv6) is refused.
func validProxyAddress(a string) bool {
	n, why := parseTrustEntry(a)
	return n != nil && why == ""
}

func validHstsValue(v string) bool {
	rest, ok := strings.CutPrefix(v, "max-age=")
	if !ok {
		return false
	}
	num, tail, _ := strings.Cut(rest, ";")
	if _, err := strconv.ParseUint(num, 10, 63); err != nil {
		return false
	}
	tail = strings.TrimSpace(tail)
	return tail == "" || tail == "includeSubDomains"
}

// cspDirectives are the directive names a Std.Csp policy writes.
var cspDirectives = map[string]bool{
	"default-src": true, "script-src": true, "style-src": true,
	"img-src": true, "font-src": true, "connect-src": true,
	"frame-src": true, "object-src": true, "base-uri": true,
	"form-action": true,
}

// validCspValue checks a policy written by Std.Csp.header: known directive
// names, each source a source expression, no CR / LF / comma (a comma starts
// a second policy, a line break a second header).
func validCspValue(v string) error {
	if strings.ContainsAny(v, "\r\n,") {
		return fmt.Errorf("the policy holds a line break or a comma: %q", v)
	}
	for _, d := range strings.Split(v, ";") {
		fields := strings.Fields(d)
		if len(fields) == 0 {
			return fmt.Errorf("the policy holds an empty directive: %q", v)
		}
		if !cspDirectives[fields[0]] {
			return fmt.Errorf("not a CSP source expression (it split the policy): %q", fields[0])
		}
		for _, src := range fields[1:] {
			if !validCspSource(src) {
				return fmt.Errorf("not a CSP source expression: %q", src)
			}
		}
	}
	return nil
}

// validCspSource accepts a CSP source expression: a quoted keyword, a scheme
// (`data:`), or a host source (`https://*.example.com:443/path`).
func validCspSource(src string) bool {
	switch src {
	case "'self'", "'none'", "'unsafe-inline'", "'unsafe-eval'", "'wasm-unsafe-eval'",
		"'strict-dynamic'", "'unsafe-hashes'", "'report-sample'", "*":
		return true
	}
	if strings.HasPrefix(src, "'") {
		// 'nonce-…' / 'sha256-…': base64 between the quotes.
		inner := strings.TrimSuffix(strings.TrimPrefix(src, "'"), "'")
		if len(inner)+2 != len(src) {
			return false
		}
		for _, p := range []string{"nonce-", "sha256-", "sha384-", "sha512-"} {
			if b, ok := strings.CutPrefix(inner, p); ok && b != "" {
				return strings.Trim(b, "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=-_") == ""
			}
		}
		return false
	}
	for _, r := range src {
		if r <= ' ' || r == ';' || r == ',' || r == '\'' || r == '"' || r >= 0x7f {
			return false
		}
	}
	if strings.HasSuffix(src, ":") {
		scheme := strings.TrimSuffix(src, ":")
		return scheme != "" && strings.Trim(strings.ToLower(scheme), "abcdefghijklmnopqrstuvwxyz0123456789+.-") == ""
	}
	return true
}

func validOrigin(v string) bool {
	scheme, rest, ok := strings.Cut(v, "://")
	if !ok || (scheme != "https" && scheme != "http") || rest == "" {
		return false
	}
	for _, r := range rest {
		if r <= ' ' || r == '/' || r == '?' || r == '#' || r == '@' || r == ',' || r == ';' || r >= 0x7f {
			return false
		}
	}
	return true
}

func validSkyName(n string) bool {
	if n == "" {
		return false
	}
	for i, r := range n {
		ok := r == '_' || (r >= 'a' && r <= 'z') || (r >= 'A' && r <= 'Z') || (i > 0 && r >= '0' && r <= '9')
		if !ok {
			return false
		}
	}
	return true
}

// installSecurityTask is the Task behind every install kernel.
func installSecurityTask(pairsArg any, who string) any {
	pairs := securityPairsOf(pairsArg)
	return func() any {
		s, err := parseAppSecurity(pairs)
		if err != nil {
			return Err[any, any](ErrInvalidInput(who + "." + err.Error()))
		}
		setAppSecurity(s)
		return Ok[any, any](struct{}{})
	}
}

// Std_App_installSecurity : List ( String, String ) -> Task Error ()
//
// The kernel behind `App.applySecurity`: a Sky.Spa split backend installs the
// app's settings at boot, before it listens.
func Std_App_installSecurity(pairs any) any { return installSecurityTask(pairs, "App") }

// Std_Server_installSecurity : List ( String, String ) -> Task Error ()
//
// The kernel behind `Server.listenWith`. Named under `Std_` (not `Server_`):
// it is internal, not a `Sky.Http.Server` member.
func Std_Server_installSecurity(pairs any) any { return installSecurityTask(pairs, "Server") }

// ── Per route ─────────────────────────────────────────────────────────

// RouteSecurity is one route's settings.
type RouteSecurity struct {
	MaxBody       int64 // Server.withMaxBody
	MaxBodySet    bool
	MaxUpload     int64 // Server.withMaxUpload
	MaxUploadSet  bool
	CrossSitePost bool // Server.crossSitePost
}

var (
	routeSecurityMu sync.RWMutex
	routeSecurity   = map[string]RouteSecurity{}
)

func routeSecurityKey(method, pattern string) string {
	return strings.ToUpper(method) + " " + pattern
}

// RouteSecurityConfig returns the settings of the route `method pattern`
// (the zero value when it has none).
func RouteSecurityConfig(method, pattern string) RouteSecurity {
	routeSecurityMu.RLock()
	defer routeSecurityMu.RUnlock()
	return routeSecurity[routeSecurityKey(method, pattern)]
}

func updateRouteSecurity(route any, f func(*RouteSecurity)) any {
	r, ok := route.(SkyRoute)
	if !ok {
		return route
	}
	key := routeSecurityKey(r.Method, r.Path)
	routeSecurityMu.Lock()
	s := routeSecurity[key]
	f(&s)
	routeSecurity[key] = s
	routeSecurityMu.Unlock()
	return route
}

// Server_withMaxBody : Int -> Route -> Route
func Server_withMaxBody(n, route any) any {
	StackGuard()
	v := int64(AsInt(n))
	return updateRouteSecurity(route, func(s *RouteSecurity) { s.MaxBody, s.MaxBodySet = v, true })
}

// Server_withMaxUpload : Int -> Route -> Route
func Server_withMaxUpload(n, route any) any {
	StackGuard()
	v := int64(AsInt(n))
	return updateRouteSecurity(route, func(s *RouteSecurity) { s.MaxUpload, s.MaxUploadSet = v, true })
}

// Server_crossSitePost : Route -> Route
func Server_crossSitePost(route any) any {
	StackGuard()
	return updateRouteSecurity(route, func(s *RouteSecurity) { s.CrossSitePost = true })
}

// ── Request helpers ───────────────────────────────────────────────────

// Server_clientIp : Request -> String
//
// The client's address (client_ip.go): the peer, without its port, unless the
// peer is a trusted proxy (App.withTrustedProxies / withTrustedProxyHops;
// SKY_TRUSTED_PROXIES / SKY_TRUSTED_PROXY_HOPS may only narrow them), in
// which case it is the rightmost untrusted X-Forwarded-For hop.
func Server_clientIp(req any) any {
	r, ok := asSkyRequest(req)
	if !ok {
		return ""
	}
	return clientIPOfSky(r)
}

// Server_headerValues : String -> Request -> List String
//
// Every value of a header, name matched without case. The lines of a
// comma-list header (X-Forwarded-For, Accept, …) are split into their values.
func Server_headerValues(name, req any) any {
	r, ok := asSkyRequest(req)
	if !ok {
		return []any{}
	}
	out := []any{}
	for _, v := range skyHeaderValues(r, AsString(name)) {
		out = append(out, v)
	}
	return out
}

// Server_redirectLocal : String -> Response
//
// A 302 to a path on this site. A target that is not one (a scheme, `//host`,
// a backslash, a control character) redirects to "/".
func Server_redirectLocal(target any) any {
	t := AsString(target)
	if !isLocalRedirect(t) {
		t = "/"
	}
	return Server_redirect(t)
}

func isLocalRedirect(t string) bool {
	if !strings.HasPrefix(t, "/") || strings.HasPrefix(t, "//") || strings.HasPrefix(t, "/\\") {
		return false
	}
	for _, r := range t {
		if r < 0x20 || r == 0x7f || r == '\\' {
			return false
		}
	}
	return true
}
