//go:build js

package rt

// originIsProduction is false in a wasm client: the fallback log of
// Origin.fromEnvOr is a server concern (http_origin.go).
func originIsProduction() bool { return false }

// originExit does nothing in a wasm client: OriginCheckEnv returns before it
// there (a browser has no environment).
var originExit = func(int) {}
