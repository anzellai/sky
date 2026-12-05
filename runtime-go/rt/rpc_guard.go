//go:build !js

// rpc_guard.go — the cookie-authenticated RPC route kind (`Server.rpc`).
//
// WHY A SEPARATE ROUTE KIND. `Server.api` is for machine clients that
// authenticate with a Bearer token or an HMAC signature. It is exempt from
// the double-submit CSRF token, and that is correct for it: a browser never
// attaches those credentials by itself. The Sky.Spa auto-split used it for
// every `POST /_rpc/<Msg>`, but those endpoints authenticate with the
// `sky_sid` session COOKIE, which the browser DOES attach by itself. So a
// cross-origin page could fire a CORS-simple request (`Content-Type:
// text/plain`, no custom header, no preflight) at an RPC and the handler ran
// with the victim's session. SameSite=Lax on `sky_sid` narrowed that to
// same-site attackers (a sibling subdomain, another localhost port) and to
// browsers without SameSite, but did not close it.
//
// The double-submit token cannot be used here: the CSRF cookie is HttpOnly
// and the wasm client's fetch has no way to read it. So a `Server.rpc` route
// keeps the CSRF exemption and runs this guard instead, before the handler:
//
//  1. The request method must be the route's method (POST for the split).
//  2. The body must be `Content-Type: application/json`. JSON is not a
//     CORS-safelisted content type, so every CORS-capable browser sends a
//     preflight for a cross-origin JSON POST, and the backend answers no
//     preflight. A form or text/plain body is refused outright.
//  3. `Sec-Fetch-Site: same-origin` (or `none`, a user-initiated request)
//     passes. Any other value needs an `Origin` that equals the app's public
//     origin. `Origin: null` (a sandboxed frame, a data: URL, some
//     redirects) is refused.
//  4. A request with neither `Origin` nor `Sec-Fetch-Site` is not from a
//     modern browser. It passes (with the JSON body of rule 2): a non-browser
//     client holds no victim's cookie, so it can only act as itself.
//
// The app's public origin is `SKY_PUBLIC_URL` when it is set (one exact https
// origin, read through publicOrigin in host_guard.go), else the
// request's own `Host` with the scheme the request arrived on (TLS, or the
// proxy's X-Forwarded-Proto — see requestIsHTTPS). `X-Forwarded-Host` is not
// read: the runtime has no trusted-proxy setting, and SKY_PUBLIC_URL is the
// explicit way to name a public host that differs from the Host header.
//
// Native shells (mobile / desktop, rust/crates/sky/src/app_url.rs) load the
// backend's own http(s) URL in the web view, so their fetches are
// same-origin and pass rule 3 like any browser tab.

package rt

import (
	"context"
	"fmt"
	"mime"
	"net/http"
	"strings"
)

// Server_rpc registers a cookie-authenticated RPC route. Sky surface:
//
//	Server.rpc : String -> (Request -> Task Error Response) -> Route
//
// `spec` is "METHOD /path"; an omitted method means POST (an RPC carries a
// JSON body). The route is exempt from the double-submit CSRF token for its
// method only, and serverRouteMux runs rpcRequestGuard before the handler.
func Server_rpc(spec any, handler any) any {
	s := fmt.Sprintf("%v", stackShallow(spec))
	method, pattern := "POST", strings.TrimSpace(s)
	if idx := strings.Index(s, " "); idx > 0 {
		method = strings.ToUpper(strings.TrimSpace(s[:idx]))
		pattern = strings.TrimSpace(s[idx+1:])
	}
	WithoutCsrfMethod(method, pattern)
	return SkyRoute{Method: method, Path: pattern, Handler: handler, Rpc: true}
}

// rpcRequestGuard applies the Server.rpc checks. It writes the refusal and
// returns false when the request must not reach the handler.
func rpcRequestGuard(w http.ResponseWriter, r *http.Request, method string) bool {
	if method != "" && !strings.EqualFold(r.Method, method) {
		w.Header().Set("Allow", method)
		rpcRefuse(w, http.StatusMethodNotAllowed, "rpc_method",
			"this RPC endpoint accepts "+method+" only")
		return false
	}
	// E-4: a tab running another wire schema (an old wasm across a deploy)
	// is told to reload before the handler runs (spa_wire.go).
	if spaWireCheck(r.Header.Get(spaWireHeader)) == spaWireMismatch {
		w.Header().Set("X-Sky-Status", "reload")
		w.Header().Set("Cache-Control", "no-store")
		rpcRefuse(w, http.StatusConflict, "rpc_wire",
			"this page was built for another version of the app; reload it")
		return false
	}
	if !rpcIsJSON(r.Header.Get("Content-Type")) {
		rpcRefuse(w, http.StatusForbidden, "rpc_content_type",
			"an RPC request body must be Content-Type: application/json")
		return false
	}
	if code, reason, ok := requestOriginAllowed(r); !ok {
		rpcRefuse(w, http.StatusForbidden, code, reason)
		return false
	}
	return true
}

// requestOriginAllowed is the origin rule a cookie-carrying browser request
// must pass (Server.rpc always, Server.api / App.api when it is mutating and
// carries a cookie but no Authorization header):
//
//  1. `Sec-Fetch-Site: same-origin` or `none` (typed in the address bar)
//     passes.
//  2. A request with neither `Origin` nor `Sec-Fetch-Site` is not from a
//     modern browser and passes: it holds no victim's cookie.
//  3. `Origin: null`, a malformed Origin, or a fetch site with no Origin is
//     refused.
//  4. An Origin equal to the app's public origin (rpcPublicOrigins) passes.
//     An origin a Middleware.withCors list names is decided per route by
//     apiCookieOriginGuard (a hold), not here.
//
// It returns the refusal code and reason when ok is false.
func requestOriginAllowed(r *http.Request) (code, reason string, ok bool) {
	site := strings.ToLower(strings.TrimSpace(r.Header.Get("Sec-Fetch-Site")))
	if site == "same-origin" || site == "none" {
		return "", "", true
	}
	origin := strings.TrimSpace(r.Header.Get("Origin"))
	if origin == "" {
		if site == "" {
			// Not a browser: no ambient cookie to abuse.
			return "", "", true
		}
		return "rpc_origin", "a " + site + " request without an Origin header is refused", false
	}
	if origin == "null" {
		return "rpc_origin", "Origin: null is refused", false
	}
	got, valid := normaliseOrigin(origin)
	if !valid {
		return "rpc_origin", "the Origin header is not a valid origin", false
	}
	for _, want := range rpcPublicOrigins(r) {
		if got == want {
			return "", "", true
		}
	}
	return "rpc_origin", "Origin " + got + " is not this app's origin", false
}

// apiCookieOriginGuard is the origin check of a `Server.api` / `App.api`
// route (v0.32.6). Such a route is exempt from the double-submit CSRF token,
// which is right for a machine client that authenticates with a header. A
// browser, though, attaches the visitor's cookies by itself, and an api route
// that reads a session cookie could be driven from another site. So a request
// that is mutating (POST, PUT, PATCH, DELETE), carries a Cookie header and no
// Authorization header must pass requestOriginAllowed, unless the route is
// marked `Server.crossSitePost` (an App.api route on a Sky.Live target:
// `App.crossSitePost`, which serveAPI checks before it calls this guard). A
// refusal is a 403 before the body is read. It returns false when it refused.
//
// An origin some Middleware.withCors list names is not refused here and not
// let through: the request is HELD (cors_origins.go corsHold). The returned
// request carries the hold, the dispatcher builds the handler's Task, and it
// runs the Task only when a withCors wrapping THIS route listed the origin
// (refuseUnconfirmedCorsHold). Before that, an origin allowed on one route
// passed the check on every api route.
func apiCookieOriginGuard(w http.ResponseWriter, r *http.Request, method, pattern string) (*http.Request, bool) {
	// The hold header is the runtime's own.
	r.Header.Del(corsHoldHeader)
	switch r.Method {
	case http.MethodPost, http.MethodPut, http.MethodPatch, http.MethodDelete:
	default:
		return r, true
	}
	if r.Header.Get("Cookie") == "" || r.Header.Get("Authorization") != "" {
		return r, true
	}
	if RouteSecurityConfig(method, pattern).CrossSitePost {
		return r, true
	}
	code, reason, ok := requestOriginAllowed(r)
	if ok {
		return r, true
	}
	if code == "rpc_origin" {
		if got, valid := normaliseOrigin(strings.TrimSpace(r.Header.Get("Origin"))); valid && corsOriginAllowed(got) {
			hold := newCorsHold(got)
			r.Header.Set(corsHoldHeader, hold.token)
			return r.WithContext(context.WithValue(r.Context(), corsHoldKey{}, hold)), true
		}
		code = "api_origin"
	}
	writeAPIOriginRefusal(w, code, reason)
	return r, false
}

// corsHoldKey is the request-context key of a held request's corsHold.
type corsHoldKey struct{}

// corsHoldOf is the hold apiCookieOriginGuard put on r, or nil.
func corsHoldOf(r *http.Request) *corsHold {
	h, _ := r.Context().Value(corsHoldKey{}).(*corsHold)
	return h
}

// refuseUnconfirmedCorsHold answers 403 for a held request whose handler
// Task was built and no withCors wrapping the route listed the origin. The
// Task has not run. It returns true when it refused.
func refuseUnconfirmedCorsHold(w http.ResponseWriter, r *http.Request) bool {
	h := corsHoldOf(r)
	if h == nil || h.confirmed.Load() {
		return false
	}
	writeAPIOriginRefusal(w, "api_origin", "Origin "+h.origin+" is not this app's origin, and no Middleware.withCors on this route lists it")
	return true
}

// writeAPIOriginRefusal writes the 403 of the API origin check.
func writeAPIOriginRefusal(w http.ResponseWriter, code, reason string) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(http.StatusForbidden)
	hint := "A cross-site request that carries cookies is refused on an API route. A client on another site authenticates with an Authorization header; a route that must take a cross-site POST with cookies is marked Server.crossSitePost (App.crossSitePost for an App.api route); a browser origin the route serves is listed in a Middleware.withCors that wraps that route's handler."
	fmt.Fprintf(w, `{"status":%q,"reason":%q,"hint":%q}`, code, reason, hint)
}

// rpcIsJSON reports whether a Content-Type header names application/json
// (parameters such as charset are allowed).
func rpcIsJSON(ct string) bool {
	if ct == "" {
		return false
	}
	mt, _, err := mime.ParseMediaType(ct)
	return err == nil && mt == "application/json"
}

// rpcPublicOrigins returns the origins an RPC request may come from: the
// public origin (publicOrigin, host_guard.go: one exact https origin) when it
// is set, else the request's own scheme + Host.
func rpcPublicOrigins(r *http.Request) []string {
	if o, ok := publicOrigin(); ok {
		if n, valid := normaliseOrigin(o); valid {
			return []string{n}
		}
		return nil
	}
	scheme := "http"
	if requestIsHTTPS(r) {
		scheme = "https"
	}
	if o, ok := normaliseOrigin(scheme + "://" + r.Host); ok {
		return []string{o}
	}
	return nil
}

// rpcRefuse writes the guard's refusal as a small JSON envelope that names
// the setting an operator changes when the refusal is a misconfiguration
// rather than an attack.
func rpcRefuse(w http.ResponseWriter, status int, code, reason string) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	hint := "Sky.Spa RPCs accept same-origin JSON requests only. Behind a proxy that rewrites the Host header, or a tunnel, set SKY_PUBLIC_URL to the URL the browser uses (for example https://app.example.com)."
	fmt.Fprintf(w, `{"status":%q,"reason":%q,"hint":%q}`, code, reason, hint)
}
