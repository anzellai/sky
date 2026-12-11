//go:build !sky_passkey && !js

package rt

// passkey_off.go — a program that calls no Std.Auth.Passkey kernel is built
// without the `sky_passkey` tag (project/src/i18n.rs, FEATURE_TAGS): it
// links neither go-webauthn nor its dependencies, and serves no
// /_sky/passkey.js.

import "net/http"

func mountPasskeyClient(*http.ServeMux) {}
