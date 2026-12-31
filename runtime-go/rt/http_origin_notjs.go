//go:build !js

package rt

// originIsProduction reports a production process, for the one log line of
// Origin.fromEnvOr when it uses its fallback (http_origin.go).
func originIsProduction() bool { return isProductionMode() }

// originExit is ExitProcess (it stops an --embed database first), a variable
// so a test can see the exit.
var originExit = ExitProcess
