//go:build !js

package rt

// hsts.go — the Strict-Transport-Security header (v0.33.0).
//
// A browser that has seen the header uses HTTPS only for the site, for
// max-age seconds, so a later plain-HTTP link or a network attacker cannot
// downgrade the visit. Every Sky listener (Sky.Live, Sky.Http.Server, the
// Sky.Spa backend) sends it on a response over HTTPS in production:
//
//	Strict-Transport-Security: max-age=31536000
//
// "Over HTTPS" is requestIsHTTPS (cookie_secure.go): TLS, or a proxy that says
// so in X-Forwarded-Proto / X-Forwarded-Ssl. Those headers are trusted from
// any peer, as for the Secure cookie flag: a forged one can only add the
// header to a plain-HTTP response, and a browser ignores HSTS over HTTP.
//
// Precedence (code > env > default):
//
//   - `App.withHsts` (and `Live.withHsts`, `Server.withHsts`) sets the value;
//     `Hsts.off` sends none. Turning HSTS off is code only.
//   - `<PREFIX>_HSTS=subdomains` adds `includeSubDomains`: it can only make the
//     setting stronger. Any other value (`off` included) is logged once and
//     ignored.
//   - Default: max-age one year, no includeSubDomains (a sibling subdomain
//     may still serve HTTP; adding it is the app's or the operator's choice).

import (
	"net/http"
	"strings"
	"sync"
)

const hstsDefaultValue = "max-age=31536000"

var hstsEnvWarnOnce sync.Once

// hstsValue is the header value for a production response over HTTPS, or
// "" for none. s is the app's security settings, env the raw <PREFIX>_HSTS.
func hstsValue(s AppSecurity, env string) string {
	StackGuard()
	v := hstsDefaultValue
	if s.HstsSet {
		v = s.Hsts
		if v == "" {
			return "" // Hsts.off, in code
		}
	}
	switch e := strings.ToLower(strings.TrimSpace(env)); e {
	case "":
	case "subdomains":
		if !strings.Contains(v, "includeSubDomains") {
			v += "; includeSubDomains"
		}
	default:
		hstsEnvWarnOnce.Do(func() {
			logEmit(logLevelWarn, "warn", skyEnvName("HSTS")+"="+e+" is ignored: the env may only add "+
				"subdomains; turn HSTS off in code with App.withHsts Hsts.off", nil)
		})
	}
	return v
}

// hstsFor is the header value for one response ("" for none).
func hstsFor(r *http.Request) string {
	if !isProductionMode() || !requestIsHTTPS(r) {
		return ""
	}
	return hstsValue(AppSecurityConfig(), skyGetenv("HSTS"))
}

// hstsMiddleware adds the header to every response of a listener. It sets
// the header before the handler runs, so a handler that sets its own wins.
func hstsMiddleware(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if v := hstsFor(r); v != "" {
			w.Header().Set("Strict-Transport-Security", v)
		}
		next.ServeHTTP(w, r)
	})
}
