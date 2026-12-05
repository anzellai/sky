//go:build sky_security_dump && !js

package rt

// app_security_config_dump.go — TEST ONLY. Compiled only with the build tag
// `sky_security_dump` (GOFLAGS=-tags=sky_security_dump), which no release
// build sets. rust/crates/sky/tests/app_builders_reach_web_app.rs builds an
// app with it to read the settings the app installed at boot.
//
// When SKYTEST_SECURITY_DUMP names a file (a test variable: it has no SKY_
// prefix, so it is not in the runtime's configuration census), the first
// install writes the settings there as JSON and the process exits 0, before
// it serves anything.

import (
	"encoding/json"
	"os"
)

func init() {
	appSecurityInstalled = func(s AppSecurity) {
		path := os.Getenv("SKYTEST_SECURITY_DUMP")
		if path == "" {
			return
		}
		b, err := json.MarshalIndent(s, "", "  ")
		if err != nil {
			ExitProcess(3)
		}
		if err := os.WriteFile(path, b, 0o600); err != nil {
			ExitProcess(4)
		}
		ExitProcess(0)
	}
}
