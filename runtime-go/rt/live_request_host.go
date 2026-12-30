//go:build !js

package rt

import "net/http"

// liveHTTPRequest is the request an event batch came in (liveEntry.req). The
// wasm client builds no net/http server, so its build has a placeholder type
// (live_request_js.go) and does not link net/http, crypto/tls and crypto/x509
// (about 0.9 MB of every Sky.Spa client, #547 round 2).
type liveHTTPRequest = *http.Request
