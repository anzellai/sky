//go:build !js

package rt

// request_cookies.go — the cookies a Sky handler sees, and the Sky.Spa
// session cookie name on HTTPS (v0.32.6).
//
// SKY.SPA ON HTTPS. The Sky.Spa session token travels in `__Host-sky_spa`
// when the cookie is Secure (HTTPS, a TLS proxy, or the production gate:
// cookieSecureFor), and in `sky_spa` over plain HTTP. A `__Host-` cookie can
// be set only by this host, over HTTPS, with Path=/ and no Domain, so a
// sibling subdomain or a plain-HTTP page cannot plant a session token next to
// the real one (cookie tossing, then session fixation). The generated backend
// keeps writing and reading the name `sky_spa`; the runtime maps it:
//
//   - reading (requestCookieMap): on HTTPS the map's `sky_spa` is the value of
//     `__Host-sky_spa`, and a plain `sky_spa` is refused (left out), so a
//     browser that holds only the old cookie signs in again once. A
//     pre-v0.27 Spa token in the plain `sky_sid` is refused on HTTPS too;
//   - writing (spaSessionCookieLines): on HTTPS a `sky_spa=` Set-Cookie line
//     goes out as `__Host-sky_spa=`, and a plain `sky_spa` the request carried
//     is expired.
//
// DUPLICATES. A request can carry two cookies of one name (one set by this
// host, one by a parent domain or with a longer path). On HTTPS the session
// is decided by the `__Host-` cookie alone. Over plain HTTP there is no
// `__Host-`: the first cookie is used (a browser sends the one with the
// longer path, then the older one, first), the duplicate is logged once per
// name, and the response sets the cookie again so it stays the browser's
// first. Refusing the request would lock the visitor out, which a planted
// cookie must not be able to do.

import (
	"net/http"
	"strings"
	"sync"
)

// sessionCookieNamesWatched are the cookie names whose duplicates are logged.
var sessionCookieNamesWatched = []string{spaSessionCookieName, spaLegacySessionCookieName}

var duplicateCookieLogged sync.Map // name -> struct{}

// logDuplicateCookieOnce logs, once per name, a request that carried two
// cookies of one session cookie name. The values are never logged.
func logDuplicateCookieOnce(name string) {
	if _, seen := duplicateCookieLogged.LoadOrStore(name, struct{}{}); seen {
		return
	}
	logStructured("warn", "http.duplicate-cookie",
		"cookie", name,
		"detail", "a request carried more than one cookie named "+name+
			"; the first is used and the response sets it again. Another site on a parent domain "+
			"may be setting it: serve the app over HTTPS, where the __Host- cookie decides")
}

// spaCookiesSecure reports whether the Sky.Spa session cookie of r is Secure
// and so travels as `__Host-sky_spa`.
func spaCookiesSecure(r *http.Request) bool {
	return cookieSecureFor(r, spaSessionCookieName, http.SameSiteLaxMode)
}

// requestCookieMap is the cookie map a Sky handler sees (`Server.getCookie`,
// the Sky.Spa session token): the first cookie of each name, with the Sky.Spa
// session cookie resolved for the request's scheme (see the file comment).
func requestCookieMap(r *http.Request) map[string]string {
	out := map[string]string{}
	if r == nil {
		return out
	}
	count := map[string]int{}
	for _, c := range r.Cookies() {
		count[c.Name]++
		if _, ok := out[c.Name]; !ok {
			out[c.Name] = c.Value
		}
	}
	if spaCookiesSecure(r) {
		if v := out[hostCookiePrefix+spaSessionCookieName]; v != "" {
			out[spaSessionCookieName] = v
		} else {
			delete(out, spaSessionCookieName)
		}
		if v, ok := out[spaLegacySessionCookieName]; ok && !looksLikeLiveSID(v) {
			// A pre-v0.27 Spa token in the plain `sky_sid`: refused on HTTPS.
			delete(out, spaLegacySessionCookieName)
		}
		return out
	}
	for _, n := range sessionCookieNamesWatched {
		if count[n] > 1 {
			logDuplicateCookieOnce(n)
		}
	}
	return out
}

// firstCookieValue is the first cookie of a name ("" when none), and how many
// the request carried.
func firstCookieValue(r *http.Request, name string) (string, int) {
	v, n := "", 0
	for _, c := range r.Cookies() {
		if c.Name == name {
			if n == 0 {
				v = c.Value
			}
			n++
		}
	}
	return v, n
}

// spaSessionCookieLines maps the Set-Cookie lines of a response for the
// request's scheme (see the file comment) and returns them.
func spaSessionCookieLines(r *http.Request, lines []string) []string {
	if r == nil {
		return lines
	}
	plain := spaSessionCookieName + "="
	setsSpa := false
	for _, l := range lines {
		if strings.HasPrefix(l, plain) {
			setsSpa = true
		}
	}
	if spaCookiesSecure(r) {
		out := make([]string, 0, len(lines)+1)
		for _, l := range lines {
			if strings.HasPrefix(l, plain) && !cookieLineHasAttr(l, "domain") {
				l = hostCookiePrefix + l
			}
			out = append(out, l)
		}
		if _, n := firstCookieValue(r, spaSessionCookieName); n > 0 {
			// The plain cookie is refused on HTTPS: expire it.
			out = append(out, spaSessionCookieName+"=; "+spaSessionCookieAttrs+"; Max-Age=0")
		}
		return out
	}
	if setsSpa {
		return lines
	}
	if v, n := firstCookieValue(r, spaSessionCookieName); n > 1 && v != "" && validCookieValue(v) {
		// Over HTTP with a duplicate: set the cookie that was used again.
		return append(lines, spaSessionCookieName+"="+v+"; "+spaSessionCookieSetAttrs())
	}
	return lines
}

// cookieLineHasAttr reports whether a Set-Cookie line carries the attribute
// (name matched without case).
func cookieLineHasAttr(line, attr string) bool {
	parts := strings.Split(line, ";")
	for _, p := range parts[1:] {
		p = strings.TrimSpace(p)
		if eq := strings.IndexByte(p, '='); eq >= 0 {
			p = p[:eq]
		}
		if strings.EqualFold(strings.TrimSpace(p), attr) {
			return true
		}
	}
	return false
}
