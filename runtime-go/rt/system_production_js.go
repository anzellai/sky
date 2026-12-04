//go:build js

package rt

// System_isProduction : () -> Bool. A browser client (Sky.Spa) has no
// deployment environment; System is a server-only kernel there.
func System_isProduction(_ any) any { return false }
