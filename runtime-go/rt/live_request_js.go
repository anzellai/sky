//go:build js

package rt

// liveHTTPRequest on the wasm client: no request ever reaches it there (see
// live_request_host.go).
type liveHTTPRequest = *struct{}
