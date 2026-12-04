//go:build js

package rt

import "net/http"

// withStrictCSP on the wasm client: a static file server never runs there,
// so the security headers (csp.go, security_headers.go) are not built.
func withStrictCSP(h http.Handler) http.Handler { return h }
