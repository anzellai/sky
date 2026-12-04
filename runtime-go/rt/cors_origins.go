package rt

// cors_origins.go — the origins Middleware.withCors names (v0.32.6), and the
// origin normaliser the origin checks share (rpc_guard.go). No build tag:
// Middleware.withCors (rt.go) is built for the wasm client too.

import (
	"net/url"
	"strings"
	"sync"
)

// corsAllowed holds every origin a Middleware.withCors list names
// (normalised). A route's handler is built before the server listens, so the
// list is complete before the first request. "*" is not recorded: it lets any
// page READ an answer, and it is no reason to let any page act with a
// visitor's cookie.
var corsAllowed sync.Map // origin -> struct{}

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
