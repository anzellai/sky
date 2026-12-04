//go:build js

package rt

// runOutsideRequestScope: a wasm client has no Sky.Live session stamp, Sky
// deadline or trace stamp on its goroutine, so a CAF is computed as is
// (lazycaf_session.go is the server side).
func runOutsideRequestScope(f func()) { f() }
