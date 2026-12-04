//go:build !js

package rt

// csp.go — the Content-Security-Policy every response carries (v0.32.6).
//
// Every page Sky serves runs under `script-src 'self' 'wasm-unsafe-eval'` with
// no hashes, no nonces, no 'unsafe-inline' and no 'unsafe-eval': the Sky.Live
// client (live_client_asset.go), the Sky.Spa boot loader (spa_boot.go) and the
// legacy console shell (console_html.go) are same-origin files, and per-page
// data is in <script type="application/json"> blocks. So the strict policy is
// the DEFAULT, in every mode (before v0.32.6 it was opt-in, SKY_CSP=strict).
//
// Contract (csp_strict_test.go, security_headers_test.go):
//   - code first: `App.withCsp` / `Server.withCsp` / `Live.withCsp` replace the
//     policy with a Std.Csp policy (the strict one plus the app's sources);
//     `Csp.off` sends none (for an app behind a proxy that sends its own). Both
//     are code only;
//   - the env may only turn the policy ON: SKY_CSP=strict is accepted (it is
//     the default). SKY_CSP=off (or none / false / 0) would weaken the default,
//     so it is logged once and ignored; an unknown value is logged once too;
//   - never overwrites: a Content-Security-Policy already on the response (set
//     by the app, e.g. Server.withHeader, or by a middleware) wins;
//   - frame-ancestors comes from `App.withFrameAncestors` only
//     (security_headers.go), never from the env.

import (
	"net/http"
	"strings"
	"sync"
)

// strictCSPBase is the policy minus frame-ancestors (appended per call from
// App.withFrameAncestors). style-src keeps 'unsafe-inline' because Std.Ui
// renders style attributes; 'wasm-unsafe-eval' lets Sky.Spa instantiate its
// wasm and does not allow JS eval. Std.Csp.policy writes the same text.
const strictCSPBase = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; " +
	"style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; " +
	"connect-src 'self'; object-src 'none'; base-uri 'self'; form-action 'self'"

var cspEnvLogged sync.Map // env value -> struct{}

// cspEnvValue reads SKY_CSP (prefix-aware). The env may only turn the policy
// on, and it is on by default, so no value changes what is sent: `strict` (or
// unset) is silent, a value that asks to turn it off is logged once and
// ignored (`App.withCsp Csp.off` is the code-only way), and an unknown value is
// logged once.
func cspEnvValue() {
	v := strings.ToLower(strings.TrimSpace(skyGetenv("CSP")))
	switch v {
	case "", "strict":
		return
	}
	if _, seen := cspEnvLogged.LoadOrStore(v, struct{}{}); seen {
		return
	}
	switch v {
	case "off", "none", "false", "0":
		logEmit(logLevelWarn, "warn",
			skyEnvName("CSP")+"="+v+" is ignored: the strict Content-Security-Policy is the default "+
				"and the environment may not turn it off. Use App.withCsp Csp.off (or Server.withCsp "+
				"Csp.off) in code for an app behind a proxy that sends its own policy",
			nil)
	default:
		logEmit(logLevelWarn, "warn",
			"unknown "+skyEnvName("CSP")+" value "+`"`+v+`"`+
				" is ignored; the only accepted value is strict (the default)",
			nil)
	}
}

// cspPolicy returns the policy this process sends, frame-ancestors included,
// and false when the app turned the policy off in code (Csp.off).
func cspPolicy() (string, bool) {
	cspEnvValue()
	s := AppSecurityConfig()
	base := strictCSPBase
	if s.CspSet {
		if s.Csp == "" {
			return "", false
		}
		base = s.Csp
	}
	return base + "; frame-ancestors " + frameAncestorsValue(s), true
}

// strictCSPPolicy is the full policy (cspPolicy), or "" under Csp.off.
func strictCSPPolicy() string {
	p, _ := cspPolicy()
	return p
}

// applyStrictCSP adds the policy to h when h has no Content-Security-Policy
// yet and the app did not turn it off. It reports whether it set one.
func applyStrictCSP(h http.Header) bool {
	if h.Get("Content-Security-Policy") != "" {
		return false
	}
	p, ok := cspPolicy()
	if !ok {
		return false
	}
	h.Set("Content-Security-Policy", p)
	return true
}

// withStrictCSP wraps a handler (a static file server) so its responses carry
// the security headers. They are filled in when the handler writes its
// headers, so a handler that sets its own policy keeps it.
func withStrictCSP(h http.Handler) http.Handler {
	return securityHeadersMiddleware(h)
}
