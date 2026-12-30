//go:build !js

package rt

import "net/http"

// The client address helpers that read a net/http request. The wasm client
// does not link net/http (live_request_host.go).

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

// rateLimitKeyOf is rateLimitKeyFor for an HTTP request.
func rateLimitKeyOf(r *http.Request) string {
	return rateLimitKeyFor(currentProxyTrust(), r.RemoteAddr, r.Header.Values(headerXForwardedFor), r.Header.Get(headerXRealIP))
}
