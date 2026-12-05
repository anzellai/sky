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

import (
	"sort"
	"strings"
)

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
		StackGuard()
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
		StackGuard()
		if err := installLiveSecurity(cfg); err != nil {
			return Err[any, any](ErrInvalidInput("Live." + err.Error()))
		}
		return run.(func() any)()
	}
}

// liveSessionCookieNames are the cookies the process-owning Sky.Live session
// can travel in: `sky_sid` over HTTP, `__Host-sky_sid` over HTTPS.
var liveSessionCookieNames = []string{"sky_sid", "__Host-sky_sid"}

// liveSessionCookieNamesNow are those two plus the cookies of every served
// app this process runs (`App.withName` / `Live.withName`, else `port-<N>`):
// `sky_sid_<ns>` and `__Host-sky_sid_<ns>` (live_namespace.go), in a fixed
// order.
func liveSessionCookieNamesNow() []string {
	StackGuard()
	var nss []string
	liveNamespaces.Range(func(k, _ any) bool {
		if ns, ok := k.(string); ok {
			nss = append(nss, ns)
		}
		return true
	})
	sort.Strings(nss)
	out := append([]string(nil), liveSessionCookieNames...)
	for _, ns := range nss {
		out = append(out, "sky_sid_"+ns, "__Host-sky_sid_"+ns)
	}
	return out
}

// Live_sessionCookieNames : () -> List String
//
// `Live.sessionCookieNames ()`: the session cookie names of the Sky.Live apps
// this process runs, read when called (a served app adds its names once it
// listens).
func Live_sessionCookieNames(_ any) any {
	names := liveSessionCookieNamesNow()
	out := make([]any, len(names))
	for i, n := range names {
		out[i] = n
	}
	return out
}

// Server_clearLiveSession : Response -> Response
//
// Expire every Sky.Live session cookie on the response (liveSessionCookieNamesNow:
// the process-owning app's and each served app's), so a page served by a
// plain handler can end the browser's Live session (sign-out from an
// `App.api` route).
func Server_clearLiveSession(resp any) any {
	r, ok := asSkyResponse(resp)
	if !ok {
		return resp
	}
	for _, n := range liveSessionCookieNamesNow() {
		attrs := "Path=/; Max-Age=0; HttpOnly; SameSite=Lax"
		if strings.HasPrefix(n, "__Host-") {
			attrs += "; Secure"
		}
		r = addSetCookie(r, n+"=; "+attrs)
	}
	return r
}

// Std_App_liveCrossSitePost : Live.Route page -> Live.Route page
//
// `App.crossSitePost` on the Sky.Live targets: the App.api route may take a
// mutating cross-site request that carries cookies (an identity provider's
// POST callback). Code only; serveAPI skips apiCookieOriginGuard for it. A
// page route is returned as it is.
func Std_App_liveCrossSitePost(route any) any {
	if ar, ok := route.(apiRoute); ok {
		ar.crossSitePost = true
		return ar
	}
	return route
}
