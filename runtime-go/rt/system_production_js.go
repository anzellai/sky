//go:build js

package rt

// System_isProduction : () -> Bool. A browser client (Sky.Spa) has no
// deployment environment; System is a server-only kernel there.
func System_isProduction(_ any) any { return false }

// productionFromEnv is false in a browser client: it has no deployment
// environment. The test-seam guards (test_mode.go, spa_fuzz.go) call it in
// every build.
func productionFromEnv() bool { return false }
