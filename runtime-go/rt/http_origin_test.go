//go:build !js

package rt

// http_origin_test.go — Sky.Core.Http.Origin and Http.atOrigin (http_origin.go,
// http_egress.go). The allowed cases use loopback test servers; a refused
// request is refused before it connects.

import (
	"bufio"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"net/url"
	"os"
	"strings"
	"sync/atomic"
	"testing"
)

// originCases reads testdata/origin-cases.tsv, which the compiler's [E2023]
// test reads too.
func originCases(t *testing.T) [][2]string {
	t.Helper()
	f, err := os.Open("testdata/origin-cases.tsv")
	if err != nil {
		t.Fatal(err)
	}
	defer f.Close()
	var out [][2]string
	sc := bufio.NewScanner(f)
	for sc.Scan() {
		line := sc.Text()
		if strings.HasPrefix(line, "#") || line == "" {
			continue
		}
		in, want, ok := strings.Cut(line, "\t")
		if !ok {
			t.Fatalf("origin-cases.tsv: no tab in %q", line)
		}
		out = append(out, [2]string{strings.ReplaceAll(in, "{at}", "@"), want})
	}
	if len(out) < 40 {
		t.Fatalf("origin-cases.tsv: only %d cases", len(out))
	}
	return out
}

func TestOriginParseCases(t *testing.T) {
	for _, c := range originCases(t) {
		o := parseOrigin(c[0])
		if c[1] == "-" {
			if o.valid() {
				t.Errorf("%q: accepted as %q, want refused", c[0], o.canonicalText())
			} else if o.err == "" {
				t.Errorf("%q: refused with no reason", c[0])
			}
			continue
		}
		if !o.valid() {
			t.Errorf("%q: refused (%s), want %q", c[0], o.err, c[1])
		} else if o.canonicalText() != c[1] {
			t.Errorf("%q: %q, want %q", c[0], o.canonicalText(), c[1])
		}
	}
}

func TestOriginParseRefusesSpacesAndControls(t *testing.T) {
	for _, s := range []string{" https://a.example", "https://a.example ", "https://a .example", "https://a.example\n", "https://a\x00.example", "https://a.example\t", "https://a.example\x7f"} {
		if parseOrigin(s).valid() {
			t.Errorf("%q: accepted", s)
		}
	}
}

func TestOriginFromEnv(t *testing.T) {
	t.Setenv("SKY_T_ORIGIN_OK", "  https://Api.Example.com:443/ ")
	t.Setenv("SKY_T_ORIGIN_EMPTY", "")
	t.Setenv("SKY_T_ORIGIN_BAD", "https://api.example.com/v1")
	o := asOrigin(Origin_fromEnv("SKY_T_ORIGIN_OK"))
	if !o.valid() || o.canonicalText() != "https://api.example.com" {
		t.Fatalf("ok: %+v", o)
	}
	for name, want := range map[string]string{
		"SKY_T_ORIGIN_EMPTY":   "empty",
		"SKY_T_ORIGIN_BAD":     "has a path",
		"SKY_T_ORIGIN_MISSING": "not set",
	} {
		o := asOrigin(Origin_fromEnv(name))
		if o.valid() {
			t.Fatalf("%s: accepted", name)
		}
		if p := o.problem(); !strings.HasPrefix(p, name+": ") || !strings.Contains(p, want) {
			t.Fatalf("%s: problem %q", name, p)
		}
		if Origin_toString(o) != "" {
			t.Fatalf("%s: toString of an origin that is not valid", name)
		}
	}
	// Read once: a later change of the variable is not seen.
	t.Setenv("SKY_T_ORIGIN_OK", "https://other.example")
	if got := asOrigin(Origin_fromEnv("SKY_T_ORIGIN_OK")).canonicalText(); got != "https://api.example.com" {
		t.Fatalf("read again: %q", got)
	}
}

func TestOriginCheckEnvStopsTheProgram(t *testing.T) {
	t.Setenv("SKY_T_ORIGIN_START_OK", "https://a.example")
	var code atomic.Int32
	code.Store(-1)
	old := originExit
	originExit = func(c int) { code.Store(int32(c)) }
	defer func() { originExit = old }()

	t.Setenv("SKY_TEST_MODE", "")
	t.Setenv("SKY_T_ORIGIN_START_OPT_BAD", "https://a.example/path")
	OriginCheckEnv([]string{"SKY_T_ORIGIN_START_OK"}, []string{"SKY_T_ORIGIN_START_OPT_UNSET"})
	if code.Load() != -1 {
		t.Fatalf("a valid variable stopped the program")
	}
	// Standard error carries the variable name.
	r, w, _ := os.Pipe()
	stderr := os.Stderr
	os.Stderr = w
	OriginCheckEnv([]string{"SKY_T_ORIGIN_START_OK", "SKY_T_ORIGIN_START_MISSING"}, []string{"SKY_T_ORIGIN_START_OPT_BAD"})
	w.Close()
	os.Stderr = stderr
	var b strings.Builder
	sc := bufio.NewScanner(r)
	for sc.Scan() {
		b.WriteString(sc.Text() + "\n")
	}
	if code.Load() != 1 {
		t.Fatalf("a missing variable did not stop the program: %d", code.Load())
	}
	if !strings.Contains(b.String(), "SKY_T_ORIGIN_START_MISSING: the variable is not set") {
		t.Fatalf("stderr does not name the variable: %q", b.String())
	}
	if !strings.Contains(b.String(), "SKY_T_ORIGIN_START_OPT_BAD: it has a path") {
		t.Fatalf("stderr does not name the bad optional variable: %q", b.String())
	}
	if strings.Contains(b.String(), "SKY_T_ORIGIN_START_OK") || strings.Contains(b.String(), "/path") {
		t.Fatalf("stderr names a valid variable or holds a value: %q", b.String())
	}
	// A sky test run skips the check.
	code.Store(-1)
	t.Setenv("SKY_TEST_MODE", "1")
	OriginCheckEnv([]string{"SKY_T_ORIGIN_START_MISSING"}, nil)
	if code.Load() != -1 {
		t.Fatalf("test mode ran the start-up check")
	}
}

func TestOriginFromEnvOr(t *testing.T) {
	fallback := parseOrigin("http://127.0.0.1:8095")
	t.Setenv("SKY_T_ORIGIN_OR_SET", "https://psp.example")
	t.Setenv("SKY_T_ORIGIN_OR_EMPTY", " ")
	t.Setenv("SKY_T_ORIGIN_OR_BAD", "https://psp.example/v1")
	if got := Origin_toString(Origin_fromEnvOr("SKY_T_ORIGIN_OR_SET", fallback)); got != "https://psp.example" {
		t.Fatalf("set: %q", got)
	}
	for _, n := range []string{"SKY_T_ORIGIN_OR_UNSET", "SKY_T_ORIGIN_OR_EMPTY"} {
		if got := Origin_toString(Origin_fromEnvOr(n, fallback)); got != "http://127.0.0.1:8095" {
			t.Fatalf("%s: %q", n, got)
		}
	}
	if asOrigin(Origin_fromEnvOr("SKY_T_ORIGIN_OR_BAD", fallback)).valid() {
		t.Fatalf("a set value that is not an origin fell back")
	}
}

func TestOriginURLEncodesEachSegment(t *testing.T) {
	o := parseOrigin("https://api.example.com:8443")
	for _, c := range []struct {
		segs []any
		want string
	}{
		{nil, "https://api.example.com:8443/"},
		{[]any{"v1", "users"}, "https://api.example.com:8443/v1/users"},
		{[]any{"a/b"}, "https://api.example.com:8443/a%2Fb"},
		{[]any{"..", "x"}, "https://api.example.com:8443/%2E%2E/x"},
		{[]any{"."}, "https://api.example.com:8443/%2E"},
		{[]any{"@evil.com"}, "https://api.example.com:8443/@evil.com"},
		{[]any{"a?b#c"}, "https://api.example.com:8443/a%3Fb%23c"},
		{[]any{"100%", "a b"}, "https://api.example.com:8443/100%25/a%20b"},
		{[]any{`a\b`}, "https://api.example.com:8443/a%5Cb"},
		{[]any{"café"}, "https://api.example.com:8443/caf%C3%A9"},
		{[]any{"v1", ""}, "https://api.example.com:8443/v1/"},
	} {
		got := AsString(Origin_url(o, c.segs))
		if got != c.want {
			t.Errorf("%v: %q, want %q", c.segs, got, c.want)
			continue
		}
		u, err := url.Parse(got)
		if err != nil || !originHas(o, u) {
			t.Errorf("%v: %q does not keep the origin", c.segs, got)
		}
	}
	if Origin_url(parseOrigin("bad"), []any{"x"}) != "" {
		t.Fatalf("an origin that is not valid gave a URL")
	}
}

func TestOriginAppendQuery(t *testing.T) {
	pairs := []any{T2[string, string]{V0: "q", V1: "a&b=c"}, T2[any, any]{V0: "next", V1: "/x?y#z"}, T2[string, string]{V0: "sp ace", V1: ""}}
	for in, want := range map[string]string{
		"https://a.example/p":      "https://a.example/p?q=a%26b%3Dc&next=%2Fx%3Fy%23z&sp+ace=",
		"https://a.example/p?k=1":  "https://a.example/p?k=1&q=a%26b%3Dc&next=%2Fx%3Fy%23z&sp+ace=",
		"https://a.example/p?":     "https://a.example/p?q=a%26b%3Dc&next=%2Fx%3Fy%23z&sp+ace=",
		"https://a.example/p#frag": "https://a.example/p?q=a%26b%3Dc&next=%2Fx%3Fy%23z&sp+ace=#frag",
	} {
		if got := AsString(Origin_appendQuery(in, pairs)); got != want {
			t.Errorf("%q: %q, want %q", in, got, want)
		}
	}
	if got := AsString(Origin_appendQuery("https://a.example/p", []any{})); got != "https://a.example/p" {
		t.Fatalf("no pairs: %q", got)
	}
}

func withHeaders(rec map[string]any, h map[string]any) map[string]any {
	rec["headers"] = h
	return rec
}

// atRecord is the record of `Http.atOrigin o segments`.
func atRecord(o Origin, segs ...any) map[string]any {
	return egressRecord(AsString(Origin_url(o, segs)), map[string]any{"origin": Just[any](o)})
}

func TestOriginRequestReachesItsOrigin(t *testing.T) {
	t.Setenv("SKY_TEST_MODE", "")
	var path atomic.Value
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		path.Store(r.URL.EscapedPath())
		w.Write([]byte("ok"))
	}))
	defer srv.Close()
	o := parseOrigin(srv.URL)
	r := anyTaskInvoke(Http_request(atRecord(o, "v1", "a/b", "@x")))
	if r.Tag != 0 {
		t.Fatalf("refused: %v", r.ErrValue)
	}
	if got := path.Load(); got != "/v1/a%2Fb/@x" {
		t.Fatalf("path %v", got)
	}
	// Through Http.Stream as well.
	sr := anyTaskInvoke(HttpStream_open(atRecord(o, "s")))
	if sr.Tag != 0 {
		t.Fatalf("stream refused: %v", sr.ErrValue)
	}
	// Close it, so no stream outlives the test (lifecycle_leaks_test.go).
	anyTaskInvoke(HttpStream_close(sr.OkValue))
}

func TestOriginRequestRefusals(t *testing.T) {
	t.Setenv("SKY_TEST_MODE", "")
	var hits atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		hits.Add(1)
		w.Write([]byte("ok"))
	}))
	defer srv.Close()
	o := parseOrigin(srv.URL)
	other := parseOrigin("http://127.0.0.1:1")

	cases := map[string]struct {
		rec    map[string]any
		reason string
	}{
		// withUrl after Http.atOrigin: the URL no longer has the origin.
		"mismatch":       {egressRecord(srv.URL+"/x", map[string]any{"origin": Just[any](other)}), "origin-mismatch"},
		"userinfo":       {egressRecord(strings.Replace(srv.URL, "://", "://u@", 1)+"/x", map[string]any{"origin": Just[any](o)}), "origin-mismatch"},
		"dot":            {atRecord(o, "..", "admin"), "path-segment"},
		"dot-raw":        {egressRecord(srv.URL+"/a/../admin", map[string]any{"origin": Just[any](o)}), "path-segment"},
		"dot-lower":      {egressRecord(srv.URL+"/a/%2e%2e/admin", map[string]any{"origin": Just[any](o)}), "path-segment"},
		"empty-mid":      {atRecord(o, "", "evil.example"), "path-segment"},
		"at-host":        {egressRecord(srv.URL+"@evil.example/x", map[string]any{"origin": Just[any](o)}), "origin-mismatch"},
		"other-port":     {egressRecord("http://127.0.0.1:1/x", map[string]any{"origin": Just[any](o)}), "origin-mismatch"},
		"backslash":      {egressRecord(strings.Replace(srv.URL, "127.0.0.1", `evil.example\127.0.0.1`, 1)+"/x", map[string]any{"origin": Just[any](o)}), "origin-mismatch"},
		"dots-in-one":    {atRecord(o, "../admin"), "path-segment"},
		"dots-param":     {atRecord(o, "..;x", "admin"), "path-segment"},
		"backslash-dots": {atRecord(o, `..\admin`), "path-segment"},
		"mesh-header":    {withHeaders(atRecord(o, "x"), map[string]any{"l5d-dst-override": "admin.svc:80"}), "routing-header"},
		"fwd-header":     {withHeaders(atRecord(o, "x"), map[string]any{"X-Forwarded-Host": "evil.example"}), "routing-header"},
		"envoy-header":   {withHeaders(atRecord(o, "x"), map[string]any{"x-envoy-original-dst-host": "10.0.0.9:80"}), "routing-header"},
		"host-header":    {withHeaders(atRecord(o, "x"), map[string]any{"host": "evil.example"}), "routing-header"},
		"underscore":     {withHeaders(atRecord(o, "x"), map[string]any{"X_Forwarded_Host": "evil.example"}), "routing-header"},
		"invalid":        {atRecord(asOrigin(Origin_fromEnv("SKY_T_ORIGIN_NEVER_SET")), "x"), "origin"},
	}
	for name, c := range cases {
		f := egressRefusal(t, name, anyTaskInvoke(Http_request(c.rec)))
		if v, _ := f.Attr("reason"); v != c.reason {
			t.Errorf("%s: reason %q, want %q", name, v, c.reason)
		}
		egressRefusal(t, name+" (stream)", anyTaskInvoke(HttpStream_open(c.rec)))
	}
	if hits.Load() != 0 {
		t.Fatalf("a refused request reached the server %d times", hits.Load())
	}
	// The error text of an invalid origin names the variable.
	r := anyTaskInvoke(Http_request(cases["invalid"].rec))
	if !strings.Contains(originErrText(r.ErrValue), "SKY_T_ORIGIN_NEVER_SET") {
		t.Fatalf("the error does not name the variable: %v", r.ErrValue)
	}
}

func TestOriginRefusedInTestModeToo(t *testing.T) {
	// A test-mode mock answers before the transport: the check runs first.
	t.Setenv("SKY_TEST_MODE", "1")
	rec := egressRecord("http://a.example/x", map[string]any{"origin": Just[any](parseOrigin("http://b.example"))})
	egressRefusal(t, "test mode", anyTaskInvoke(Http_request(rec)))
}

func TestOriginRedirects(t *testing.T) {
	t.Setenv("SKY_TEST_MODE", "")
	var landed atomic.Int32
	other := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		landed.Add(1)
		w.Write([]byte("other"))
	}))
	defer other.Close()
	home := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/away":
			http.Redirect(w, r, other.URL+"/landing", http.StatusFound)
		case "/same":
			http.Redirect(w, r, "/kept", http.StatusFound)
		case "/dotty":
			w.Header().Set("Location", "/a/%2e%2e/admin")
			w.WriteHeader(http.StatusFound)
		case "/kept":
			w.Write([]byte("kept"))
		}
	}))
	defer home.Close()
	o := parseOrigin(home.URL)

	f := egressRefusal(t, "cross-origin redirect", anyTaskInvoke(Http_request(atRecord(o, "away"))))
	if v, _ := f.Attr("reason"); v != "redirect" {
		t.Fatalf("reason %q", v)
	}
	if landed.Load() != 0 {
		t.Fatalf("the redirect reached the other origin")
	}
	// A same-origin redirect is checked again: a dot segment in its target
	// is refused.
	f = egressRefusal(t, "same-origin redirect to a dot path", anyTaskInvoke(Http_request(atRecord(o, "dotty"))))
	if v, _ := f.Attr("reason"); v != "path-segment" {
		t.Fatalf("reason %q", v)
	}
	r := anyTaskInvoke(Http_request(atRecord(o, "same")))
	if r.Tag != 0 || r.OkValue.(HttpResponse).Body != "kept" {
		t.Fatalf("same-origin redirect: %+v", r)
	}
	// A request without an origin still follows a cross-origin redirect.
	r = anyTaskInvoke(Http_request(egressRecord(home.URL+"/away", nil)))
	if r.Tag != 0 || landed.Load() != 1 {
		t.Fatalf("plain request: %+v", r)
	}
}

func TestOriginDNSRebindingStillCaught(t *testing.T) {
	t.Setenv("SKY_TEST_MODE", "")
	var calls atomic.Int32
	stubLookup(t, func(host string) []netip.Addr {
		if host != "rebind-origin.example" {
			return nil
		}
		if calls.Add(1) == 1 {
			return []netip.Addr{netip.MustParseAddr("93.184.216.34")}
		}
		return []netip.Addr{netip.MustParseAddr("169.254.169.254")}
	})
	_, _ = egressLookup(t.Context(), "rebind-origin.example")
	o := parseOrigin("http://rebind-origin.example")
	f := egressRefusal(t, "rebinding through an origin", anyTaskInvoke(Http_request(atRecord(o, "x"))))
	if v, _ := f.Attr("reason"); v != "metadata" {
		t.Fatalf("reason %q", v)
	}
}

func TestOriginRecordWithoutTheField(t *testing.T) {
	// A record from a build before v0.35.6 has no origin field.
	p := httpEgressFromRecord(egressRecord("http://a.example", map[string]any{"publicOnly": true}))
	if p.origin != nil {
		t.Fatalf("origin %+v", p.origin)
	}
	p = httpEgressFromRecord(egressRecord("http://a.example", map[string]any{"origin": Nothing[any]()}))
	if p.origin != nil {
		t.Fatalf("Nothing gave an origin")
	}
}

func TestOriginHasComparesTheParsedURL(t *testing.T) {
	for _, c := range []struct {
		origin, raw string
		want        bool
	}{
		{"https://a.example", "https://a.example:443/x", true},
		{"https://a.example", "HTTPS://A.EXAMPLE/x", true},
		{"https://a.example:8443", "https://a.example:8443/x", true},
		{"https://a.example", "https://a.example:8443/x", false},
		{"https://a.example", "http://a.example/x", false},
		{"https://a.example", "https://a.example.evil.com/x", false},
		{"https://a.example", "https://a.example@evil.com/x", false},
		{"https://a.example", "https://evil.com@a.example/x", false},
		{"https://a.example", "https://a.example./x", false},
		{"http://[::1]:8080", "http://[0:0:0:0:0:0:0:1]:8080/x", true},
		{"http://[2001:db8::1]", "http://[2001:DB8:0::1]/x", true},
		{"http://[::1]", "http://127.0.0.1/x", false},
	} {
		u, err := url.Parse(c.raw)
		if err != nil {
			t.Fatalf("%s: %v", c.raw, err)
		}
		if got := originHas(parseOrigin(c.origin), u); got != c.want {
			t.Errorf("%s has %s: %v, want %v", c.raw, c.origin, got, c.want)
		}
	}
}

func TestOriginStreamRedirectRefused(t *testing.T) {
	t.Setenv("SKY_TEST_MODE", "")
	var landed atomic.Int32
	other := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		landed.Add(1)
	}))
	defer other.Close()
	home := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		http.Redirect(w, r, other.URL+"/landing", http.StatusFound)
	}))
	defer home.Close()
	egressRefusal(t, "stream redirect", anyTaskInvoke(HttpStream_open(atRecord(parseOrigin(home.URL), "s"))))
	if landed.Load() != 0 {
		t.Fatalf("the stream redirect reached the other origin")
	}
}

func TestOriginMessagesNeverHoldTheValue(t *testing.T) {
	const token = "s3cr3t-t0ken"
	for _, v := range []string{
		"https://user:" + token + "@api.example.com",
		"https://api.example.com/" + token,
		"https://api.example.com?k=" + token,
		token + "://api.example.com",
		"https://api.example.com:" + token,
		"https://[" + token + "]",
	} {
		t.Setenv("SKY_T_ORIGIN_LEAK", v)
		originEnvCache.Delete("SKY_T_ORIGIN_LEAK")
		o := originFromEnv("SKY_T_ORIGIN_LEAK")
		if o.valid() {
			t.Fatalf("%q accepted", v)
		}
		r := anyTaskInvoke(Http_request(atRecord(o, "x")))
		for _, text := range []string{o.problem(), originErrText(r.ErrValue)} {
			if strings.Contains(text, token) {
				t.Fatalf("a message holds the value: %q", text)
			}
		}
	}
}

// originErrText is the text of a Sky Error value.
func originErrText(e any) string {
	if adt, ok := e.(skyErrorAdt); ok && len(adt.Fields) >= 2 {
		return fmt.Sprintf("%v", adt.Fields[1])
	}
	return fmt.Sprintf("%v", e)
}
