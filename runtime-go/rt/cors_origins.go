package rt

// cors_origins.go — the origins Middleware.withCors names (v0.33.0), and the
// origin normaliser the origin checks share (rpc_guard.go). No build tag:
// Middleware.withCors (rt.go) is built for the wasm client too.

import (
	cryptorand "crypto/rand"
	"encoding/hex"
	"net/url"
	"strings"
	"sync"
	"sync/atomic"
)

// corsAllowed holds every origin a Middleware.withCors list names
// (normalised). A route's handler is built before the server listens, so the
// list is complete before the first request. "*" is not recorded: it lets any
// page READ an answer, and it is no reason to let any page act with a
// visitor's cookie.
//
// The set only says that SOME withCors names an origin. Which route's list it
// is cannot be known when the route is registered (the compiler wraps a
// handler value between Middleware.withCors and Server.api), so the API
// origin check does not let such an origin through on its own (v0.33.0).
// It HOLDS the request (corsHold): the handler's Task is built, a withCors
// that wraps this route and lists the origin confirms the hold while it is
// built, and the dispatcher runs the Task only when the hold was confirmed.
// An origin allowed on route A is then refused on route B with the same 403.
var corsAllowed sync.Map // origin -> struct{}

// corsHoldHeader carries a held request's token to the withCors lists that
// wrap its handler. It is the runtime's own header: the API origin check
// removes one a client sent.
const corsHoldHeader = "X-Sky-Cors-Hold"

// corsHold is one held request: a cross-site, cookie-carrying API request
// from an origin some withCors list names.
type corsHold struct {
	token     string
	origin    string // normalised
	confirmed atomic.Bool
}

// corsHolds maps a hold token to its hold while the request runs.
var corsHolds sync.Map // token -> *corsHold

// newCorsHold registers a hold for a request from origin (normalised).
func newCorsHold(origin string) *corsHold {
	b := make([]byte, 16)
	_, _ = cryptorand.Read(b)
	h := &corsHold{token: hex.EncodeToString(b), origin: origin}
	corsHolds.Store(h.token, h)
	return h
}

// release forgets the hold once its request is answered.
func (h *corsHold) release() {
	if h != nil {
		corsHolds.Delete(h.token)
	}
}

// corsHoldOfHeaders is the hold a request's headers name, or nil.
func corsHoldOfHeaders(headers map[string]any) *corsHold {
	v, ok := requestHeaderLookup(headers, corsHoldHeader)
	if !ok || v == nil {
		return nil
	}
	tok, _ := v.(string)
	if tok == "" {
		return nil
	}
	if h, ok := corsHolds.Load(tok); ok {
		return h.(*corsHold)
	}
	return nil
}

// requestCorsHeld reports whether req (a SkyRequest or the Request record)
// is held by the API origin check.
func requestCorsHeld(req any) bool {
	r, ok := asSkyRequest(req)
	return ok && corsHoldOfHeaders(r.Headers) != nil
}

// confirmCorsHold confirms req's hold when allowed (one withCors list,
// normalised) names the held origin.
func confirmCorsHold(req any, allowed map[string]bool) {
	r, ok := asSkyRequest(req)
	if !ok {
		return
	}
	if h := corsHoldOfHeaders(r.Headers); h != nil && allowed[h.origin] {
		h.confirmed.Store(true)
	}
}

// innerTaskFor gives the Task handler builds for req. A runtime middleware
// (withLogging, withBasicAuth, withRateLimit, withCsrf) calls it in its
// outer function, so for a held request the inner Task, and a withCors in
// it, is built while the dispatcher builds the outer one: the hold is then
// confirmed before the dispatcher decides. Building a Task runs no effect.
func innerTaskFor(handler, req any) func() any {
	if requestCorsHeld(req) {
		t := SkyCall(handler, req)
		return func() any { return t }
	}
	return func() any { return SkyCall(handler, req) }
}

// registerCorsOrigins records the explicit origins of one withCors list.
func registerCorsOrigins(origins []string) {
	for _, o := range origins {
		if n, ok := normaliseOrigin(strings.TrimSpace(o)); ok {
			corsAllowed.Store(n, struct{}{})
		}
	}
}

func corsOriginAllowed(origin string) bool {
	_, ok := corsAllowed.Load(origin)
	return ok
}

// normaliseOrigin reduces a URL or an Origin header value to
// `scheme://host[:port]`, lower-cased, with the scheme's default port
// dropped. Any path is ignored, so SKY_PUBLIC_URL may be written with a
// trailing slash.
func normaliseOrigin(s string) (string, bool) {
	u, err := url.Parse(s)
	if err != nil || u.Scheme == "" || u.Host == "" {
		return "", false
	}
	scheme := strings.ToLower(u.Scheme)
	if scheme != "http" && scheme != "https" {
		return "", false
	}
	host := strings.ToLower(u.Hostname())
	port := u.Port()
	if (scheme == "http" && port == "80") || (scheme == "https" && port == "443") {
		port = ""
	}
	if strings.Contains(host, ":") {
		host = "[" + host + "]" // IPv6 literal
	}
	if port != "" {
		host += ":" + port
	}
	return scheme + "://" + host, true
}
