//go:build !js

// response_cookies.go — the one place a SkyResponse's headers (and, in
// particular, its cookies) are turned into wire headers.
//
// Three dispatchers used to carry their own copy of
//
//	for k, v := range resp.Headers { w.Header().Set(k, v) }
//
// (`rt.go` buffered listener, `live.go` Sky.Live handler-route bridge,
// `server_stream.go` streaming path). `SkyResponse.Headers` is a
// `map[string]string` — ONE slot per header name — so a response could
// only ever carry a single `Set-Cookie`. Any second cookie silently
// overwrote the first, which is how `Middleware.withCsrf` destroyed a
// handler's session cookie on a visitor's first GET.
//
// Cookies therefore live in their own append-only field
// (`SkyResponse.Cookies`) and are emitted with `Header().Add`, which is
// what RFC 9110 §5.2 requires of Set-Cookie (repeated field, never
// comma-folded). `Headers["Set-Cookie"]` remains supported as a
// user-visible escape hatch — a Sky handler may still put a literal line
// in the `headers` Dict — and is emitted too, de-duplicated against
// `Cookies` so the common single-cookie case yields exactly one header.
//
// `Headers["Set-Cookie"]` is also how the cookies cross Sky code. A response
// whose type is known there is narrowed into the emitted
// `Sky_Http_Server_Response_R` record (status / body / headers /
// contentType), which has no `Cookies` field. The mirror therefore holds
// EVERY minted line, joined by "\n": a newline can never occur inside a
// header value (net/http refuses one), so it is an unambiguous separator,
// and `setCookieLines` splits it again. Before this, the mirror held only
// the first line, and every later cookie was lost at the first narrowing
// (a split Sky.Spa backend sent `sky_spa=…` but not `sky_sid=; Max-Age=0`).

package rt

import (
	"net/http"
	"strings"
)

// setCookieSep joins the Set-Cookie lines in the `Headers["Set-Cookie"]`
// mirror. See the file comment.
const setCookieSep = "\n"

// setCookieLines returns every Set-Cookie line a response should emit,
// in issue order, with the user-set `Headers["Set-Cookie"]` escape hatch
// appended if it is not already among the runtime-minted cookies.
func setCookieLines(resp SkyResponse) []string {
	lines := make([]string, 0, len(resp.Cookies)+1)
	lines = append(lines, resp.Cookies...)
	raw, ok := canonicalHeaders(resp.Headers)["Set-Cookie"]
	if !ok || raw == "" {
		return lines
	}
	for _, line := range strings.Split(raw, setCookieSep) {
		line = strings.TrimRight(line, "\r")
		if line == "" {
			continue
		}
		dup := false
		for _, l := range lines {
			if l == line {
				dup = true
				break
			}
		}
		if !dup {
			lines = append(lines, line)
		}
	}
	return lines
}

// addSetCookie appends a fully-formed Set-Cookie line to a response.
//
// The line is ALSO appended to the `Headers["Set-Cookie"]` mirror (lines
// joined by "\n"), so every cookie survives the narrowing into the typed
// Sky record, which carries only the headers. `setCookieLines` splits the
// mirror and de-duplicates it against `Cookies`, so the mirror never
// doubles a header on the wire.
func addSetCookie(resp SkyResponse, line string) SkyResponse {
	resp.Cookies = append(append([]string(nil), resp.Cookies...), line)
	// Copy-on-write, like Server.withHeader: the headers map may be shared
	// with another response derived from the same base value.
	mirror := line
	if existing, ok := canonicalHeaders(resp.Headers)["Set-Cookie"]; ok && existing != "" {
		mirror = existing + setCookieSep + line
	}
	return withResponseHeader(resp, "Set-Cookie", mirror)
}

// canonicalHeaders folds a headers map onto canonical names
// (http.CanonicalHeaderKey). A map built in Sky code can hold two spellings of
// one name; the canonical spelling wins, and among non-canonical spellings the
// lexically smallest does, so the result never depends on map order.
func canonicalHeaders(in map[string]string) map[string]string {
	out := make(map[string]string, len(in))
	chosen := make(map[string]string, len(in)) // canonical name → key it came from
	for k, v := range in {
		canon := http.CanonicalHeaderKey(k)
		prev, seen := chosen[canon]
		switch {
		case !seen:
		case prev == canon:
			continue // the canonical spelling already won
		case k != canon && k > prev:
			continue
		}
		chosen[canon] = k
		out[canon] = v
	}
	return out
}

// applySkyResponseHeaders writes a SkyResponse's headers onto an
// outgoing http.Header. Single source of truth for all three
// dispatchers.
//
// `r` is the request being answered, and it is what closes the last gap
// in the Secure story. `Server.withCookie` is called from Sky code with
// no request in hand, so at MINT time the only thing it can consult is
// the production gate — which left a user's auth cookie without Secure
// on a staging deploy served over HTTPS, while the runtime's own
// `sky_sid` (which does see the request) got it. The runtime was holding
// its own cookies to a stricter rule than the one it applied to the
// user's. Emission time is where the request exists, so the same
// predicate every other mint site uses is applied here, to every cookie
// on the response.
//
// Names are folded through canonicalHeaders first, so two spellings of one
// name emit one deterministic value instead of whichever map order ran last.
func applySkyResponseHeaders(h http.Header, r *http.Request, resp SkyResponse) {
	for k, v := range canonicalHeaders(resp.Headers) {
		if k == "Set-Cookie" {
			continue // handled below, as a repeated field
		}
		h.Set(k, v)
	}
	// The Sky.Spa session cookie is `__Host-sky_spa` on HTTPS
	// (request_cookies.go spaSessionCookieLines).
	for _, line := range spaSessionCookieLines(r, setCookieLines(resp)) {
		h.Add("Set-Cookie", securifyCookieLine(r, line))
	}
}

// securifyCookieLine adds `Secure` to a fully-formed Set-Cookie line
// when the shared predicate says the cookie needs it. The line is parsed
// with the STDLIB cookie parser — the browser's reading of it — so the
// name prefix and SameSite mode are the real ones, not a substring
// guess. An unparseable line is passed through untouched: emitting the
// user's bytes unchanged beats corrupting them.
func securifyCookieLine(r *http.Request, line string) string {
	parsed := (&http.Response{Header: http.Header{"Set-Cookie": []string{line}}}).Cookies()
	if len(parsed) != 1 {
		return line
	}
	c := parsed[0]
	if c.Secure {
		return line
	}
	if !cookieSecureFor(r, c.Name, c.SameSite) {
		return line
	}
	return line + "; Secure"
}

// ── Cookie name and value rules (v0.32.6) ─────────────────────────────
//
// `Server.withCookie` / `addCookie` used to put the name and value into the
// Set-Cookie line as they came. A value with `;` added attributes of the
// caller's choosing (`x; Domain=evil.example`), a space or a comma split the
// cookie in some clients, and a bad name made a line no browser stores. So the
// name must be an RFC 9110 token and the value RFC 6265 cookie-octets
// (printable ASCII less space, `"`, `,`, `;` and `\`), optionally in double
// quotes. A response that sets a cookie that breaks a rule is replaced by a
// 500 and the error is logged, classified as `http.invalid-cookie`
// (InvalidInput), naming the cookie and the rule, never its value. Encode a
// value that is not one (Encoding.urlEncode).

// validCookieName reports whether n is an RFC 9110 token.
func validCookieName(n string) bool {
	if n == "" {
		return false
	}
	for i := 0; i < len(n); i++ {
		c := n[i]
		switch {
		case c >= 'a' && c <= 'z', c >= 'A' && c <= 'Z', c >= '0' && c <= '9':
		case strings.IndexByte("!#$%&'*+-.^_`|~", c) >= 0:
		default:
			return false
		}
	}
	return true
}

// validCookieValue reports whether v is RFC 6265 cookie-octets, optionally in
// double quotes. The empty value is valid (it clears a cookie).
func validCookieValue(v string) bool {
	if len(v) >= 2 && v[0] == '"' && v[len(v)-1] == '"' {
		v = v[1 : len(v)-1]
	}
	for i := 0; i < len(v); i++ {
		c := v[i]
		if c < 0x21 || c > 0x7e || c == '"' || c == ',' || c == ';' || c == '\\' {
			return false
		}
	}
	return true
}

// cookieRuleBroken names the rule a cookie breaks, or "" when it breaks none.
func cookieRuleBroken(name, value string) string {
	if !validCookieName(name) {
		return "the name must be a token (letters, digits and !#$%&'*+-.^_`|~)"
	}
	if !validCookieValue(value) {
		return "the value must be printable ASCII without space, double quote, comma, semicolon or backslash; encode it first (Encoding.urlEncode)"
	}
	return ""
}

// invalidCookieResponse is the response that replaces one setting a cookie
// that breaks a rule: a 500, with the error logged.
func invalidCookieResponse(name, rule string) SkyResponse {
	shown := name
	if !validCookieName(name) {
		shown = "(not a token)"
	}
	logStructured("error", "http.invalid-cookie",
		"kind", "InvalidInput",
		"cookie", shown,
		"detail", "Server.withCookie refused the cookie: "+rule+". The response is a 500")
	return SkyResponse{
		Status:      http.StatusInternalServerError,
		Body:        "Internal Server Error",
		ContentType: "text/plain; charset=utf-8",
		Headers:     map[string]string{},
	}
}
