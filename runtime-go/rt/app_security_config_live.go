//go:build !js

package rt

// app_security_config_live.go — the Sky.Live side of app_security_config.go.
//
// `Live.withMaxBody` and its twins (and `Std.App`, which builds a Live config
// for the `web` / `tablet` / `desktop` targets) append `( key, text )` pairs
// to the app's config map under "Security". `Live.app` / `Live.serve` parse
// them before the server starts: a bad value fails the start, and the value
// becomes the process-wide setting (AppSecurityConfig), so the later phases
// read one place. LiveSecurityConfig reads one app's own settings.

import "strings"

// liveSecurityPairs returns the pairs stored in a Live config map.
func liveSecurityPairs(cfg any) []securityPair {
	m, ok := cfg.(map[string]any)
	if !ok {
		return nil
	}
	pairs, _ := m["Security"].([]securityPair)
	return pairs
}

// liveWithSecurityPairs returns a clone of cfg with more pairs appended.
func liveWithSecurityPairs(cfg any, more []securityPair) any {
	old := liveSecurityPairs(cfg)
	all := make([]securityPair, 0, len(old)+len(more))
	all = append(all, old...)
	all = append(all, more...)
	return liveCfgSet(cfg, "Security", all)
}

// LiveSecurityConfig returns one Sky.Live app's settings. A config whose
// pairs do not parse has none (Live.app refuses to start it).
func LiveSecurityConfig(cfg any) AppSecurity {
	s, err := parseAppSecurity(liveSecurityPairs(cfg))
	if err != nil {
		return AppSecurity{}
	}
	return s
}

// Live_withSecuritySetting : String -> String -> AppConfig model msg -> AppConfig model msg
//
// The kernel behind every `Live.with…` security twin.
func Live_withSecuritySetting(key, value, cfg any) any {
	return liveWithSecurityPairs(cfg, []securityPair{{AsString(key), AsString(value)}})
}

// Std_App_liveWithSecurity : List ( String, String ) -> Live.AppConfig model msg -> Live.AppConfig model msg
//
// Std.App hands its security builders to the Live config it runs.
func Std_App_liveWithSecurity(pairs, cfg any) any {
	return liveWithSecurityPairs(cfg, securityPairsOf(pairs))
}

// installLiveSecurity parses an app's pairs and makes them the process-wide
// settings. An app with none leaves the process-wide settings as they are.
func installLiveSecurity(cfg any) error {
	pairs := liveSecurityPairs(cfg)
	if len(pairs) == 0 {
		return nil
	}
	s, err := parseAppSecurity(pairs)
	if err != nil {
		return err
	}
	setAppSecurity(s)
	return nil
}

// Live_appSecured : AppConfig model msg -> Task Error ()
//
// `Live.app`: install the app's security settings, then run it (Live_app).
func Live_appSecured(cfg any) any {
	run := Live_app(cfg)
	return func() any {
		if err := installLiveSecurity(cfg); err != nil {
			return Err[any, any](ErrInvalidInput("Live." + err.Error()))
		}
		return run.(func() any)()
	}
}

// Live_serveSecured : AppConfig model msg -> Task Error Running
//
// `Live.serve`: install the app's security settings, then serve it.
func Live_serveSecured(cfg any) any {
	run := Live_serve(cfg)
	return func() any {
		if err := installLiveSecurity(cfg); err != nil {
			return Err[any, any](ErrInvalidInput("Live." + err.Error()))
		}
		return run.(func() any)()
	}
}

// liveSessionCookieNames are the cookies a Sky.Live session can travel in:
// `sky_sid` over HTTP, `__Host-sky_sid` over HTTPS. Std/Live.sky's
// `sessionCookieNames` lists the same two.
var liveSessionCookieNames = []string{"sky_sid", "__Host-sky_sid"}

// Server_clearLiveSession : Response -> Response
//
// Expire every Sky.Live session cookie on the response, so a page served by
// a plain handler can end the browser's Live session (sign-out from an
// `App.api` route).
func Server_clearLiveSession(resp any) any {
	r, ok := asSkyResponse(resp)
	if !ok {
		return resp
	}
	for _, n := range liveSessionCookieNames {
		attrs := "Path=/; Max-Age=0; HttpOnly; SameSite=Lax"
		if strings.HasPrefix(n, "__Host-") {
			attrs += "; Secure"
		}
		r = addSetCookie(r, n+"=; "+attrs)
	}
	return r
}
