package rt

// http_origin.go — Sky.Core.Http.Origin (v0.35.6): the scheme, host and port
// of an outbound request (RFC 6454), taken from configuration or a literal,
// never from the request data.
//
// An Origin comes from Origin.fromEnv (a variable, read once per process) or
// Origin.fromString (a string literal only: the compiler refuses any other
// argument and an invalid literal, [E2023]). Http.atOrigin joins it with path
// segments, each percent-encoded, and records the origin in the request's
// egress policy. The request is then refused (http_egress.go,
// egressOriginRefusal) when its URL does not have that origin, when its path
// has a "." or ".." segment or an empty segment that is not the last, or when
// a redirect goes to another origin.
//
// An origin that is not valid is a value, not a panic: it carries the
// reason, and a request built from it fails with an EgressRefused error that
// names the variable. The variables that the build can see (a literal name)
// are checked before the program serves anything (OriginCheckEnv, called by
// the generated main).

import (
	"fmt"
	"net/netip"
	"net/url"
	"os"
	"reflect"
	"runtime"
	"sort"
	"strconv"
	"strings"
	"sync"

	"sky-app/rt/procenv"
)

// Origin is the Go value of a Sky `Sky.Core.Http.Origin.Origin`.
type Origin struct {
	scheme string // "http" | "https"
	host   string // lower case; an IPv6 address without brackets
	port   string // "" for the default port of the scheme
	// source names where the origin came from, for an error text: the
	// variable of Origin.fromEnv, or "" for a string.
	source string
	// err is the reason the origin is not valid; "" when it is valid.
	err string
}

// String is the canonical text, so a log line shows the origin.
func (o Origin) String() string { return o.canonicalText() }

func (o Origin) valid() bool { return o.err == "" && o.scheme != "" }

// text is the canonical form: scheme://host[:port], "" when not valid.
func (o Origin) canonicalText() string {
	if !o.valid() {
		return ""
	}
	h := o.host
	if strings.Contains(h, ":") {
		h = "[" + h + "]"
	}
	if o.port != "" {
		return o.scheme + "://" + h + ":" + o.port
	}
	return o.scheme + "://" + h
}

// effectivePort is the port, or the default port of the scheme.
func (o Origin) effectivePort() string {
	if o.port != "" {
		return o.port
	}
	if o.scheme == "https" {
		return "443"
	}
	return "80"
}

// problem is the text of an origin that is not valid.
func (o Origin) problem() string {
	if o.source != "" {
		return o.source + ": " + o.err
	}
	return o.err
}

// parseOrigin reads an origin. It refuses (never strips) anything other than
// scheme://host[:port] with at most one trailing "/".
func parseOrigin(s string) Origin {
	StackGuard()
	bad := func(why string) Origin { return Origin{err: why} }
	if s == "" {
		return bad("it is empty (want scheme://host[:port], for example https://api.example.com)")
	}
	for _, c := range s {
		if c <= 0x20 || c == 0x7f {
			return bad("it has a space or a control character")
		}
		// Before any lowering: strings.ToLower maps some letters that are
		// not ASCII to ASCII (the Kelvin sign to "k").
		if c > 0x7f {
			return bad("it has a character that is not ASCII (use the ASCII form of the name)")
		}
	}
	i := strings.Index(s, "://")
	if i <= 0 {
		return bad("it has no scheme (want http:// or https://)")
	}
	scheme := strings.ToLower(s[:i])
	if scheme != "http" && scheme != "https" {
		return bad("it has a scheme other than http or https")
	}
	rest := strings.TrimSuffix(s[i+3:], "/")
	if j := strings.IndexAny(rest, "/?#@\\%"); j >= 0 {
		switch rest[j] {
		case '@':
			return bad("it has user info (\"@\"); an origin is scheme://host[:port]")
		case '/':
			return bad("it has a path; an origin is scheme://host[:port] (give the path to Http.atOrigin)")
		case '?':
			return bad("it has a query; an origin is scheme://host[:port] (add it with Http.withQuery)")
		case '#':
			return bad("it has a fragment; an origin is scheme://host[:port]")
		default:
			return bad(fmt.Sprintf("it has the character %q, which a host cannot hold", rest[j]))
		}
	}
	var host, port string
	if strings.HasPrefix(rest, "[") {
		end := strings.Index(rest, "]")
		if end < 0 {
			return bad("it has an IPv6 address with no \"]\"")
		}
		a, err := netip.ParseAddr(rest[1:end])
		if err != nil || !a.Is6() || a.Zone() != "" {
			return bad("it does not hold a valid IPv6 address in [ ]")
		}
		host = a.String()
		after := rest[end+1:]
		if after != "" {
			if !strings.HasPrefix(after, ":") {
				return bad("it has text after the IPv6 address")
			}
			port = after[1:]
			if port == "" {
				return bad("it has an empty port")
			}
		}
	} else {
		host = rest
		if k := strings.LastIndex(rest, ":"); k >= 0 {
			host, port = rest[:k], rest[k+1:]
			if port == "" {
				return bad("it has an empty port")
			}
		}
		host = strings.ToLower(host)
		if host == "" {
			return bad("it has no host")
		}
		if strings.HasPrefix(host, ".") || strings.HasSuffix(host, ".") || strings.Contains(host, "..") {
			return bad("it has an empty label in its host")
		}
		for _, c := range host {
			ok := (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') || c == '-' || c == '.' || c == '_'
			if !ok {
				return bad(fmt.Sprintf("it has the character %q in its host (use the ASCII form of the name)", c))
			}
		}
	}
	if !strings.Contains(host, ":") && originNumericShorthand(host) {
		return bad("it has a numeric host that is not a dotted IPv4 address (a.b.c.d)")
	}
	if port != "" {
		for _, c := range port {
			if c < '0' || c > '9' {
				return bad("it has a port that is not a number")
			}
		}
		if port[0] == '0' {
			return bad("it has a port with a leading zero")
		}
		n, err := strconv.Atoi(port)
		if err != nil || n < 1 || n > 65535 {
			return bad("it has a port outside 1 to 65535")
		}
		port = strconv.Itoa(n)
		if (scheme == "http" && n == 80) || (scheme == "https" && n == 443) {
			port = ""
		}
	}
	return Origin{scheme: scheme, host: host, port: port}
}

// originNumericShorthand reports a host whose last label is a number but
// that is not a plain dotted IPv4 address: 127.1, 0x7f.0.0.1, 2130706433,
// 010.0.0.1 (the WHATWG URL rule: such a host is an IPv4 shorthand that a
// resolver may read as another address).
func originNumericShorthand(host string) bool {
	labels := strings.Split(host, ".")
	last := labels[len(labels)-1]
	numeric := last != ""
	for _, c := range last {
		if c < '0' || c > '9' {
			numeric = false
		}
	}
	if strings.HasPrefix(last, "0x") || strings.HasPrefix(last, "0X") {
		numeric = true
	}
	if !numeric {
		return false
	}
	if len(labels) != 4 {
		return true
	}
	for _, l := range labels {
		n, err := strconv.Atoi(l)
		if err != nil || n < 0 || n > 255 || (len(l) > 1 && l[0] == '0') {
			return true
		}
	}
	return false
}

// originEnvCache holds each variable's reading: Origin.fromEnv reads a
// variable once per process, so the start-up check and every later read agree.
var originEnvCache sync.Map // name -> originEnvRead

type originEnvRead struct {
	origin Origin
	unset  bool // not set, or empty
}

func originReadEnv(name string) originEnvRead {
	if v, ok := originEnvCache.Load(name); ok {
		return v.(originEnvRead)
	}
	var r originEnvRead
	if strings.TrimSpace(name) == "" {
		r.origin = Origin{err: "Origin.fromEnv was given an empty variable name"}
	} else {
		raw, set := procenv.Lookup(name)
		raw = strings.TrimSpace(raw)
		switch {
		case !set:
			r = originEnvRead{origin: Origin{err: "the variable is not set (want scheme://host[:port], for example https://api.example.com)"}, unset: true}
		case raw == "":
			r = originEnvRead{origin: Origin{err: "the variable is empty (want scheme://host[:port], for example https://api.example.com)"}, unset: true}
		default:
			r.origin = parseOrigin(raw)
		}
	}
	r.origin.source = name
	actual, _ := originEnvCache.LoadOrStore(name, r)
	return actual.(originEnvRead)
}

func originFromEnv(name string) Origin { return originReadEnv(name).origin }

// Origin_fromEnv backs Origin.fromEnv.
func Origin_fromEnv(name any) any { return originFromEnv(AsString(name)) }

// Origin_fromEnvOr backs Origin.fromEnvOr: the fallback when the variable is
// not set or empty; a value that is set must be a valid origin.
func Origin_fromEnvOr(name any, fallback any) any {
	r := originReadEnv(AsString(name))
	if r.unset {
		fb := asOrigin(fallback)
		if originIsProduction() {
			if _, warned := originFallbackWarned.LoadOrStore(AsString(name), true); !warned {
				fmt.Fprintf(os.Stderr, "[sky.http] the origin variable %s is not set in production; the code's fallback %s is used\n", AsString(name), fb.canonicalText())
			}
		}
		return fb
	}
	return r.origin
}

// originFallbackWarned names each variable whose fallback a production
// process uses, so it is logged once.
var originFallbackWarned sync.Map

// Origin_fromString backs Origin.fromString.
func Origin_fromString(s any) any { return parseOrigin(AsString(s)) }

// Origin_toString backs Origin.toString: the canonical text, "" when the
// origin is not valid.
func Origin_toString(o any) any { return asOrigin(o).canonicalText() }

func asOrigin(v any) Origin {
	switch o := unwrapAny(v).(type) {
	case Origin:
		return o
	case *Origin:
		if o != nil {
			return *o
		}
	}
	return Origin{err: "the value is not an Origin"}
}

// originSegment encodes one path segment. A "." or ".." segment is kept as
// %2E / %2E%2E; The request
// is refused when it is sent (egressOriginRefusal).
func originSegment(s string) string {
	switch s {
	case ".":
		return "%2E"
	case "..":
		return "%2E%2E"
	}
	return url.PathEscape(s)
}

// Origin_url backs Http.atOrigin: the origin, then "/" and each segment
// percent-encoded. With no segment the URL is the origin and "/". An origin
// that is not valid gives "" (the request is refused when it is sent).
func Origin_url(o any, segments any) any {
	or := asOrigin(o)
	if !or.valid() {
		return ""
	}
	var b strings.Builder
	b.WriteString(or.canonicalText())
	segs := asList(segments)
	if len(segs) == 0 {
		b.WriteString("/")
	}
	for _, s := range segs {
		b.WriteString("/")
		b.WriteString(originSegment(AsString(s)))
	}
	return b.String()
}

// Origin_appendQuery backs Http.withQuery: each key and value encoded with
// url.QueryEscape, in the given order, after "?" (or "&" when the URL already
// has a query). A fragment stays at the end.
func Origin_appendQuery(rawURL any, pairs any) any {
	u := AsString(rawURL)
	var parts []string
	for _, p := range asList(pairs) {
		k, v, ok := originPair(p)
		if !ok {
			continue
		}
		parts = append(parts, url.QueryEscape(k)+"="+url.QueryEscape(v))
	}
	if len(parts) == 0 {
		return u
	}
	frag := ""
	if i := strings.Index(u, "#"); i >= 0 {
		u, frag = u[:i], u[i:]
	}
	sep := "?"
	if strings.Contains(u, "?") {
		sep = "&"
		if strings.HasSuffix(u, "?") || strings.HasSuffix(u, "&") {
			sep = ""
		}
	}
	return u + sep + strings.Join(parts, "&") + frag
}

// originPair reads a Sky ( String, String ) in any of its runtime shapes.
func originPair(p any) (string, string, bool) {
	p = unwrapAny(p)
	switch t := p.(type) {
	case T2[string, string]:
		return t.V0, t.V1, true
	case T2[any, any]:
		return AsString(t.V0), AsString(t.V1), true
	}
	rv := reflect.ValueOf(p)
	if rv.Kind() == reflect.Struct {
		v0, v1 := rv.FieldByName("V0"), rv.FieldByName("V1")
		if v0.IsValid() && v1.IsValid() {
			return AsString(v0.Interface()), AsString(v1.Interface()), true
		}
	}
	return "", "", false
}

// OriginCheckEnv is the start-up check of the generated main: it reads every
// variable that a literal Origin.fromEnv (required) or Origin.fromEnvOr
// (optional: only a value that is set is checked) names, and stops the program
// (exit 1, one line per bad variable on standard error, never the value)
// before it serves anything when one is missing or not a valid origin. A wasm
// client and a `sky test` run (SKY_TEST_MODE) skip it: a request built from
// such an origin is still refused when it is sent.
func OriginCheckEnv(required []string, optional []string) {
	StackGuard()
	if runtime.GOOS == "js" || testModeValueOn(procenv.Getenv("SKY_TEST_MODE")) {
		return
	}
	var bad []string
	seen := map[string]bool{}
	for _, n := range required {
		if seen[n] {
			continue
		}
		seen[n] = true
		if o := originFromEnv(n); !o.valid() {
			bad = append(bad, o.problem())
		}
	}
	for _, n := range optional {
		if seen[n] {
			continue
		}
		seen[n] = true
		if r := originReadEnv(n); !r.unset && !r.origin.valid() {
			bad = append(bad, r.origin.problem())
		}
	}
	if len(bad) == 0 {
		return
	}
	sort.Strings(bad)
	for _, b := range bad {
		fmt.Fprintf(os.Stderr, "[sky.http] the origin variable %s\n", b)
	}
	fmt.Fprintln(os.Stderr, "[sky.http] the program stops: every Origin.fromEnv variable must hold an origin such as https://api.example.com")
	originExit(1)
}
