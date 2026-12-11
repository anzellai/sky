//go:build !js

package rt

// route_attack_matrix_test.go — every route kind the runtime registers on a
// mux, against every request-level attack, with the v0.33.0 default each must
// give (v0.33.0 P15a2).
//
// Two tests:
//
//   - TestRouteKindsComeFromTheMux parses every mux registration in rt
//     (`.Handle(` / `.HandleFunc(` / `safeMount(` / `muxHandleOrSkip(`) and
//     maps it to a route kind. A registration that is not in routeKindSites
//     fails: a new kind of route must get a row in the matrix before it ships.
//     A kind with no matrix row fails, and so does a stale site.
//   - TestRouteAttackMatrix boots a Sky.Http.Server listener (bound as
//     0.0.0.0, ENV unset), a Sky.Live app (Live.serve, the development
//     loopback bind) and the desktop window's loopback server, sends each
//     kind's valid request, then each attack, and checks the answer.
//
// The columns. Each one mutates the kind's valid request in one way:
//
//	baseline             the valid request: it must pass (2xx, 3xx or the
//	                     stated status for a kind whose valid request is a
//	                     refusal, such as the console without a login)
//	cross-origin POST    Origin https://evil.example, Sec-Fetch-Site
//	                     cross-site, and no X-Sky-Csrf header (a page on
//	                     another site cannot read the token); cookies kept
//	text/plain           Content-Type text/plain, same origin, token kept
//	Origin null          Origin: null, no Sec-Fetch-Site, no X-Sky-Csrf
//	no cookie            no Cookie and no credential header
//	forged session       the session cookie's value replaced by a well-formed
//	                     value the server never issued
//	tossed cookie        over HTTPS (X-Forwarded-Proto: https), the session
//	                     cookie under its plain name only, as a sibling
//	                     subdomain or a plain-HTTP page could plant it
//	oversize body        a declared body one byte over the kind's limit
//	slow body            a body that arrives below the minimum throughput
//	                     (grace and rate shortened for the test)
//	spoofed XFF          X-Forwarded-For: 203.0.113.9 from an untrusted peer:
//	                     the request passes, and a handler sees the peer
//	unconfigured TLS     a TLS-terminating proxy nobody configured: Origin
//	  proxy, same origin https://<host>, X-Forwarded-Proto: https; it passes
//	security headers     the baseline response carries the CSP, nosniff and
//	                     X-Frame-Options defaults
//
// A cell that does not apply to a kind (a POST attack on a GET route) is
// `na` with the reason, so the table states every cell.

import (
	"bytes"
	"crypto/rand"
	"encoding/hex"
	"fmt"
	"go/ast"
	"go/parser"
	"go/token"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"testing"
	"time"
)

// ── The route kinds, from the mux registrations ─────────────────────────────

// routeKindSites maps each mux registration in rt (key
// "<file>:<enclosing func>:<pattern expression>") to its route kind.
var routeKindSites = map[string]string{
	// Sky.Http.Server (serverRouteMux and its helpers).
	"rt_server.go:serverRouteMux:pattern#1":                                             "server.static",   // Server.staticNotFound
	"rt_server.go:serverRouteMux:pattern#2":                                             "server.static",   // Server.static
	"rt_server.go:serverRouteMux:muxPattern#1":                                          "server.spa-page", // Spa_pageRoute
	"rt_server.go:serverRouteMux:http.MethodPost + \" \" + translated":                  "server.spa-page", // its native POST 303
	"rt_server.go:serverRouteMux:muxPattern#2":                                          "server.rpc",
	"rt_server.go:serverRouteMux:muxPattern#3":                                          "server.api",
	"rt_server.go:serverRouteMux:muxPattern#4":                                          "server.route",
	"rt_server.go:muxHandleOrSkip:pattern":                                              "server.spa-page",
	"rt_server.go:registerSharedPathPreflights:http.MethodOptions + \" \" + translated": "server.preflight",
	"runtime_assets.go:registerSpaBootLoader:http.MethodGet + \" \" + SpaBootPath":      "asset.script",
	// Std.Ai.Device (a program with a device slot).
	"ai_device_serve.go:registerAiDeviceRoutes:\"GET /_sky/ai/device/{slot}\"":              "ai.device-get",
	"ai_device_serve.go:registerAiDeviceRoutes:\"POST /_sky/ai/device/{slot}/call\"":        "ai.device-post",
	"ai_device_serve.go:registerAiDeviceRoutes:\"POST /_sky/ai/device/{slot}/stream\"":      "ai.device-post",
	"ai_device_serve.go:registerAiDeviceRoutes:\"GET /_sky/ai/blob/{name}\"":                "ai.device-get",
	"ai_device_serve.go:registerAiDeviceRoutes:http.MethodGet + \" \" + AiDeviceWorkerPath": "asset.script",
	// Observability and the console (MountObservabilityEndpoints and friends).
	"observability.go:safeMount:pattern":                                                      "via safeMount",
	"observability.go:MountObservabilityEndpoints:\"/_sky/healthz\"":                          "obs.probe",
	"observability.go:MountObservabilityEndpoints:\"/_sky/readyz\"":                           "obs.probe",
	"observability.go:MountObservabilityEndpoints:\"/_sky/buildinfo\"":                        "obs.probe",
	"observability.go:MountObservabilityEndpoints:\"/_sky/metrics\"":                          "obs.metrics",
	"observability_ingest.go:MountObservabilityIngestEndpoint:\"/_sky/observability/ingest\"": "obs.ingest",
	"leak_probe.go:mountLeakProbe:leakProbePath":                                              "obs.leak-probe",
	"console.go:MountConsoleEndpoints:\"/_sky/console\"":                                      "obs.console",
	"console.go:MountConsoleEndpoints:consoleShellPath":                                       "asset.script",
	"console.go:MountConsoleEndpoints:\"/_sky/console/api/overview\"":                         "obs.console",
	"console.go:MountConsoleEndpoints:\"/_sky/console/api/metrics-summary\"":                  "obs.console",
	"console.go:MountConsoleEndpoints:\"/_sky/console/api/logs\"":                             "obs.console",
	"console.go:MountConsoleEndpoints:\"/_sky/console/api/traces\"":                           "obs.console",
	"console.go:MountConsoleEndpoints:\"/_sky/console/api/errors\"":                           "obs.console",
	"console.go:MountConsoleEndpoints:\"/_sky/console/api/analytics\"":                        "obs.console",
	"console.go:MountConsoleEndpoints:\"/_sky/console/api/ai\"":                               "obs.console",
	"console_auth_v2.go:mountConsoleAuthRoutes:\"/_sky/console/_login\"":                      "obs.console-login",
	"console_auth_v2.go:mountConsoleAuthRoutes:\"/_sky/console/_logout\"":                     "obs.console-login",
	"console_auth_v2.go:mountConsoleAuthRoutes:\"/_sky/console/_actions\"":                    "obs.console-actions",
	"console_auth_v2.go:mountConsoleAuthRoutes:\"/_sky/console/_action/\"":                    "obs.console-action",
	"console_auth_v2.go:mountConsoleAuthRoutes:consoleOidcCallbackPath":                       "obs.console-oidc",
	"passkey_client.go:mountPasskeyClient:passkeyClientPath":                                  "asset.script",
	// Sky.Live (buildLiveServerFor).
	"live_serve.go:buildLiveServerFor:\"/_sky/event\"":      "live.event",
	"live_serve.go:buildLiveServerFor:\"/_sky/sse\"":        "live.sse",
	"live_serve.go:buildLiveServerFor:\"/_sky/rotate\"":     "live.rotate",
	"live_serve.go:buildLiveServerFor:\"/_sky/sse-ticket\"": "live.sse-ticket",
	"live_serve.go:buildLiveServerFor:\"/_sky/config\"":     "live.config",
	"live_serve.go:buildLiveServerFor:liveClientPath":       "asset.script",
	"live_serve.go:buildLiveServerFor:prefix":               "live.static",
	"live_serve.go:buildLiveServerFor:\"/\"":                "live.root",
	// A Sky.Live app mounted inside another server (the inline console, a
	// sub-app): the same handlers behind the mount's gate, so the same kinds.
	"subapp_inprocess.go:registerSubAppRoutes:prefix + \"/_sky/event\"":  "live.event",
	"subapp_inprocess.go:registerSubAppRoutes:prefix + \"/_sky/sse\"":    "live.sse",
	"subapp_inprocess.go:registerSubAppRoutes:prefix + \"/_sky/rotate\"": "live.rotate",
	"subapp_inprocess.go:registerSubAppRoutes:prefix + \"/_sky/config\"": "live.config",
	"subapp_inprocess.go:registerSubAppRoutes:prefix + liveClientPath":   "asset.script",
	"subapp_inprocess.go:registerSubAppRoutes:sp#1":                      "live.static",
	"subapp_inprocess.go:registerSubAppRoutes:sp#2":                      "live.static",
	"subapp_inprocess.go:registerSubAppRoutes:prefix + \"/\"":            "live.root",
	"subapp_inprocess.go:registerSubAppRoutes:prefix":                    "live.root",
	// The desktop window's loopback server (startWebviewLoopback).
	"webview.go:startWebviewLoopback:\"/static/\"": "desktop.static",
	"webview.go:startWebviewLoopback:\"/\"":        "desktop.page",
}

// muxRegistrationSites scans rt's non-test, non-js files for mux
// registrations. A pattern expression that repeats in one function is
// numbered (#1, #2, …) in source order.
func muxRegistrationSites(t *testing.T) map[string]string {
	t.Helper()
	wd, err := os.Getwd()
	if err != nil {
		t.Fatal(err)
	}
	fset := token.NewFileSet()
	out := map[string]string{} // key → file:line
	files, _ := filepath.Glob(filepath.Join(wd, "*.go"))
	for _, path := range files {
		base := filepath.Base(path)
		if strings.HasSuffix(base, "_test.go") || strings.HasSuffix(base, "_js.go") || strings.Contains(base, "wasm") {
			continue
		}
		f, err := parser.ParseFile(fset, path, nil, 0)
		if err != nil {
			t.Fatalf("parse %s: %v", base, err)
		}
		for _, d := range f.Decls {
			fd, ok := d.(*ast.FuncDecl)
			if !ok || fd.Body == nil {
				continue
			}
			type hit struct {
				expr string
				pos  token.Pos
			}
			var hits []hit
			ast.Inspect(fd.Body, func(n ast.Node) bool {
				call, ok := n.(*ast.CallExpr)
				if !ok || len(call.Args) < 2 {
					return true
				}
				var pat ast.Expr
				switch fn := call.Fun.(type) {
				case *ast.SelectorExpr:
					if fn.Sel.Name == "Handle" || fn.Sel.Name == "HandleFunc" {
						pat = call.Args[0]
					}
				case *ast.Ident:
					if fn.Name == "safeMount" || fn.Name == "muxHandleOrSkip" {
						pat = call.Args[1]
					}
				}
				if pat != nil {
					hits = append(hits, hit{exprText(fset, pat), call.Pos()})
				}
				return true
			})
			count := map[string]int{}
			for _, h := range hits {
				count[h.expr]++
			}
			seen := map[string]int{}
			for _, h := range hits {
				key := base + ":" + fd.Name.Name + ":" + h.expr
				if count[h.expr] > 1 {
					seen[h.expr]++
					key += fmt.Sprintf("#%d", seen[h.expr])
				}
				out[key] = fmt.Sprintf("%s:%d", base, fset.Position(h.pos).Line)
			}
		}
	}
	return out
}

func TestRouteKindsComeFromTheMux(t *testing.T) {
	sites := muxRegistrationSites(t)
	if len(sites) < 40 {
		t.Fatalf("found only %d mux registrations; the scan is broken", len(sites))
	}
	rows := map[string]bool{}
	for _, r := range attackMatrixRows() {
		rows[r.kind] = true
	}
	var bad []string
	for key, pos := range sites {
		kind, ok := routeKindSites[key]
		if !ok {
			bad = append(bad, fmt.Sprintf("%s (%s): a mux registration the attack matrix does not list; add it to routeKindSites and give its kind a row", key, pos))
			continue
		}
		if kind != "via safeMount" && !rows[kind] {
			bad = append(bad, fmt.Sprintf("%s (%s): kind %q has no row in the attack matrix", key, pos, kind))
		}
	}
	for key := range routeKindSites {
		if _, ok := sites[key]; !ok {
			bad = append(bad, key+": stale entry, no such registration")
		}
	}
	sort.Strings(bad)
	if len(bad) > 0 {
		t.Fatalf("route kinds:\n  %s", strings.Join(bad, "\n  "))
	}
	t.Logf("%d mux registrations, %d route kinds", len(sites), len(rows))
}

// ── The matrix ──────────────────────────────────────────────────────────────

type atkCol int

const (
	colBaseline atkCol = iota
	colCrossOrigin
	colTextPlain
	colOriginNull
	colNoCookie
	colForgedSession
	colTossedCookie
	colOversize
	colSlowBody
	colSpoofedXFF
	colTLSProxy
	colHeaders
	numAtkCols
)

var atkColNames = [numAtkCols]string{
	"baseline", "cross-origin POST", "text/plain", "Origin null", "no cookie",
	"forged session", "tossed cookie", "oversize body", "slow body",
	"spoofed XFF", "unconfigured TLS proxy, same origin", "security headers",
}

// cellWant is one cell: a status, or 0 for pass (the baseline's own status,
// which is a 2xx or 3xx unless the row states the baseline), or na.
type cellWant struct {
	status int
	na     string
}

func pass() cellWant         { return cellWant{} }
func code(s int) cellWant    { return cellWant{status: s} }
func na(why string) cellWant { return cellWant{na: why} }
func (c cellWant) String() string {
	switch {
	case c.na != "":
		return "n/a"
	case c.status == 0:
		return "pass"
	}
	return fmt.Sprint(c.status)
}

// matrixReq is a kind's valid request.
type matrixReq struct {
	method string
	url    string // absolute
	header http.Header
	body   []byte
	// session names the session cookie (forged / tossed cells), "" if none.
	session string
	// credential names a credential header removed by the no-cookie cell.
	credential string
	// limit is the body limit (oversize cell), 0 if none.
	limit int64
	// stream: read only the status and headers (an SSE stream).
	stream bool
	// sawPeer reports the client address the handler saw, for the spoofed
	// XFF cell (nil: not observable for this kind; the cell checks it passes).
	sawPeer func() string
}

type matrixRow struct {
	kind  string
	desc  string
	valid func(t *testing.T, e *matrixEnv) *matrixReq
	want  [numAtkCols]cellWant
}

// The column defaults by route shape, so a row states only what differs.
func getRow(kind, desc string, valid func(*testing.T, *matrixEnv) *matrixReq, edits map[atkCol]cellWant) matrixRow {
	r := matrixRow{kind: kind, desc: desc, valid: valid}
	for c := atkCol(0); c < numAtkCols; c++ {
		r.want[c] = pass()
	}
	getOnly := na("a GET route takes no body and changes nothing; the POST columns are its POST kinds")
	r.want[colCrossOrigin] = getOnly
	r.want[colTextPlain] = getOnly
	r.want[colOriginNull] = getOnly
	r.want[colOversize] = getOnly
	r.want[colSlowBody] = getOnly
	r.want[colForgedSession] = na("this kind reads no session")
	r.want[colTossedCookie] = na("this kind reads no session")
	for c, w := range edits {
		r.want[c] = w
	}
	return r
}

func postRow(kind, desc string, valid func(*testing.T, *matrixEnv) *matrixReq, edits map[atkCol]cellWant) matrixRow {
	r := matrixRow{kind: kind, desc: desc, valid: valid}
	for c := atkCol(0); c < numAtkCols; c++ {
		r.want[c] = pass()
	}
	r.want[colCrossOrigin] = code(403)
	r.want[colOriginNull] = code(403)
	r.want[colOversize] = code(413)
	r.want[colSlowBody] = code(408)
	r.want[colForgedSession] = na("this kind reads no session")
	r.want[colTossedCookie] = na("this kind reads no session")
	for c, w := range edits {
		r.want[c] = w
	}
	return r
}

// startMatrixDesktop starts the desktop window's loopback server and
// returns its base URL; nil where the desktop window is not built.
var startMatrixDesktop func(t *testing.T, dir string) string

// matrixEnv holds the servers every row is sent to.
type matrixEnv struct {
	server  string // Sky.Http.Server listener (bound as 0.0.0.0)
	live    string // Sky.Live app (development loopback bind)
	desktop string // desktop window loopback server
	ls      *liveServer

	adminToken string
	ingestTok  string
	spaSecret  any

	peerMu   sync.Mutex
	lastPeer string
}

func (e *matrixEnv) sawPeer() string {
	e.peerMu.Lock()
	defer e.peerMu.Unlock()
	return e.lastPeer
}

func (e *matrixEnv) notePeer(addr string) {
	e.peerMu.Lock()
	e.lastPeer = addr
	e.peerMu.Unlock()
}

func hostOf(base string) string { return strings.TrimPrefix(base, "http://") }

// liveSession loads / and returns the session cookie and the CSRF cookie.
func (e *matrixEnv) liveSession(t *testing.T) (sess, csrf string) {
	t.Helper()
	req, _ := http.NewRequest(http.MethodGet, e.live+"/", nil)
	resp, err := matrixClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	io.Copy(io.Discard, resp.Body)
	resp.Body.Close()
	for _, c := range resp.Cookies() {
		switch {
		case strings.HasPrefix(c.Name, "sky_sid"):
			sess = c.Name + "=" + c.Value
		case c.Name == SkyCsrfCookieName:
			csrf = c.Value
		}
	}
	if sess == "" || csrf == "" {
		t.Fatalf("Live page set no session (%q) or CSRF cookie (%q)", sess, csrf)
	}
	return sess, csrf
}

func randHex(n int) string {
	b := make([]byte, n)
	_, _ = rand.Read(b)
	return hex.EncodeToString(b)
}

// matrixConsoleAction is the console action the matrix registers.
const matrixConsoleAction = "matrix.noop"

const matrixCsrf = "matrixcsrftoken0123456789abcdef0"

func jsonPost(url string, body string) *matrixReq {
	h := http.Header{}
	h.Set("Content-Type", "application/json")
	return &matrixReq{method: http.MethodPost, url: url, header: h, body: []byte(body)}
}

func sameOrigin(r *matrixReq) *matrixReq {
	r.header.Set("Origin", "http://"+hostFromURL(r.url))
	r.header.Set("Sec-Fetch-Site", "same-origin")
	return r
}

func hostFromURL(u string) string {
	s := strings.TrimPrefix(strings.TrimPrefix(u, "http://"), "https://")
	if i := strings.IndexByte(s, '/'); i >= 0 {
		s = s[:i]
	}
	return s
}

func withCookie(r *matrixReq, c string) *matrixReq {
	if prev := r.header.Get("Cookie"); prev != "" {
		c = prev + "; " + c
	}
	r.header.Set("Cookie", c)
	return r
}

func getReq(url string) *matrixReq {
	return &matrixReq{method: http.MethodGet, url: url, header: http.Header{}}
}

// attackMatrixRows is the matrix. Every kind of routeKindSites has a row.
func attackMatrixRows() []matrixRow {
	csrfPair := func(r *matrixReq) *matrixReq {
		withCookie(r, SkyCsrfCookieName+"="+matrixCsrf)
		r.header.Set(SkyCsrfHeaderName, matrixCsrf)
		return r
	}
	return []matrixRow{
		getRow("server.route", "Server.get page",
			func(t *testing.T, e *matrixEnv) *matrixReq {
				r := getReq(e.server + "/m/page")
				r.sawPeer = e.sawPeer
				return r
			}, nil),
		postRow("server.route.post", "Server.post route (double-submit CSRF token)",
			func(t *testing.T, e *matrixEnv) *matrixReq {
				r := sameOrigin(csrfPair(jsonPost(e.server+"/m/form", `{"a":1}`)))
				r.limit = 1 << 20
				r.sawPeer = e.sawPeer
				return r
			}, map[atkCol]cellWant{colNoCookie: code(403)}),
		postRow("server.api", "Server.api / App.api route",
			func(t *testing.T, e *matrixEnv) *matrixReq {
				r := sameOrigin(withCookie(jsonPost(e.server+"/m/api", `{"a":1}`), "session=abc"))
				r.limit = 1 << 20
				r.sawPeer = e.sawPeer
				return r
			}, nil),
		postRow("server.rpc", "Server.rpc (every Sky.Spa /_rpc/<Msg>), handler reads the sky_spa session",
			func(t *testing.T, e *matrixEnv) *matrixReq {
				tok := matrixSpaToken(t, e)
				r := sameOrigin(withCookie(jsonPost(e.server+"/_rpc/MatrixMsg", `{"a":1}`), "sky_spa="+tok))
				r.session = "sky_spa"
				r.limit = 3_000_000
				r.sawPeer = e.sawPeer
				return r
			}, map[atkCol]cellWant{
				colTextPlain:     code(403),
				colNoCookie:      code(401),
				colForgedSession: code(401),
				colTossedCookie:  code(401),
			}),
		getRow("server.static", "Server.static / staticNotFound mount",
			func(t *testing.T, e *matrixEnv) *matrixReq { return getReq(e.server + "/m/static/a.txt") }, nil),
		getRow("server.spa-page", "Sky.Spa SSR page (Spa_pageRoute) and its native-POST 303",
			func(t *testing.T, e *matrixEnv) *matrixReq { return getReq(e.server + "/m/spa") }, nil),
		getRow("server.preflight", "OPTIONS on a path two routes share",
			func(t *testing.T, e *matrixEnv) *matrixReq {
				r := &matrixReq{method: http.MethodOptions, url: e.server + "/m/shared", header: http.Header{}}
				r.header.Set("Access-Control-Request-Method", "GET")
				return r
			}, nil),
		getRow("asset.script", "a runtime script (Sky.Live client, Sky.Spa boot loader, device worker, console shell, passkey client)",
			func(t *testing.T, e *matrixEnv) *matrixReq { return getReq(e.server + SpaBootPath) }, nil),
		getRow("ai.device-get", "Std.Ai.Device offer and blob",
			func(t *testing.T, e *matrixEnv) *matrixReq { return getReq(e.server + "/_sky/ai/device/matrix") }, nil),
		postRow("ai.device-post", "Std.Ai.Device fallback call",
			func(t *testing.T, e *matrixEnv) *matrixReq {
				// A body that is no device call: the 400 that refuses it comes
				// after every guard, so a baseline 400 proves they all passed.
				r := sameOrigin(jsonPost(e.server+"/_sky/ai/device/matrix/call", `{"messages":[]}`))
				r.limit = 64 << 10
				return r
			}, map[atkCol]cellWant{colBaseline: code(400), colTextPlain: code(415)}),
		getRow("obs.probe", "/_sky/healthz, /_sky/readyz, /_sky/buildinfo",
			func(t *testing.T, e *matrixEnv) *matrixReq { return getReq(e.server + "/_sky/healthz") }, nil),
		getRow("obs.metrics", "/_sky/metrics (SKY_ADMIN_TOKEN bearer)",
			func(t *testing.T, e *matrixEnv) *matrixReq {
				r := getReq(e.server + "/_sky/metrics")
				r.header.Set("Authorization", "Bearer "+e.adminToken)
				r.credential = "Authorization"
				return r
			}, map[atkCol]cellWant{colNoCookie: code(401)}),
		getRow("obs.console", "/_sky/console and its JSON API",
			func(t *testing.T, e *matrixEnv) *matrixReq {
				r := getReq(e.server + "/_sky/console/api/overview")
				r.header.Set("Authorization", "Bearer "+e.adminToken)
				r.credential = "Authorization"
				return r
			}, map[atkCol]cellWant{colNoCookie: code(401)}),
		postRow("obs.console-login", "/_sky/console/_login (form, console token)",
			func(t *testing.T, e *matrixEnv) *matrixReq {
				h := http.Header{}
				h.Set("Content-Type", "application/x-www-form-urlencoded")
				r := sameOrigin(&matrixReq{method: http.MethodPost, url: e.server + "/_sky/console/_login", header: h,
					body: []byte("token=" + e.adminToken)})
				r.limit = consoleLoginMaxBody
				return r
			}, map[atkCol]cellWant{
				// The console token is the gate, not the origin: a page
				// that knows the token already holds the console.
				colCrossOrigin: pass(), colOriginNull: pass(),
				// The token is read from a form body only.
				colTextPlain: code(401),
			}),
		getRow("obs.console-actions", "/_sky/console/_actions (the operator actions page, #412)",
			func(t *testing.T, e *matrixEnv) *matrixReq {
				r := getReq(e.server + "/_sky/console/_actions")
				r.header.Set("Authorization", "Bearer "+e.adminToken)
				r.credential = "Authorization"
				return r
			}, map[atkCol]cellWant{colNoCookie: code(401)}),
		postRow("obs.console-action", "/_sky/console/_action/<name> (an operator action, form token, #412)",
			func(t *testing.T, e *matrixEnv) *matrixReq {
				// The form token of a request with no console cookie (the
				// admin bearer is the credential).
				tok := consoleActionToken(httptest.NewRequest(http.MethodPost, "/", nil))
				h := http.Header{}
				h.Set("Content-Type", "application/x-www-form-urlencoded")
				h.Set("Authorization", "Bearer "+e.adminToken)
				r := sameOrigin(&matrixReq{method: http.MethodPost, url: e.server + "/_sky/console/_action/" + matrixConsoleAction,
					header: h, body: []byte("token=" + tok)})
				r.credential = "Authorization"
				r.limit = consoleLoginMaxBody
				return r
			}, map[atkCol]cellWant{
				colBaseline: code(303),
				// The form token and the admin bearer are the gate: a page
				// on another site can send neither, and the body is read
				// as a form whatever its declared type.
				colTextPlain: pass(),
				// With no bearer the request is a cookie-less browser POST,
				// which the CSRF guard refuses before the console gate.
				colNoCookie: code(403),
			}),
		getRow("obs.console-oidc", "/_sky/console/_oidc/callback (OIDC mode only, #412)",
			func(t *testing.T, e *matrixEnv) *matrixReq { return getReq(e.server + consoleOidcCallbackPath) },
			// The matrix runs the console in token mode, where the callback
			// is not found; its OIDC checks are console_access_test.go's.
			map[atkCol]cellWant{colBaseline: code(404)}),
		postRow("obs.ingest", "/_sky/observability/ingest (X-Sky-Ingest-Token)",
			func(t *testing.T, e *matrixEnv) *matrixReq {
				r := jsonPost(e.server+"/_sky/observability/ingest", `{"namespace":"matrix"}`)
				r.header.Set("X-Sky-Ingest-Token", e.ingestTok)
				r.credential = "X-Sky-Ingest-Token"
				r.limit = 1 << 20
				return r
			}, map[atkCol]cellWant{
				colCrossOrigin: pass(), colOriginNull: pass(), // the token is the gate, not the origin
				colNoCookie: code(401),
			}),
		getRow("obs.leak-probe", "the leak gate's probe (test only)",
			func(t *testing.T, e *matrixEnv) *matrixReq { return getReq(e.server + leakProbePath) },
			map[atkCol]cellWant{colBaseline: code(404)}),
		postRow("live.event", "Sky.Live /_sky/event",
			func(t *testing.T, e *matrixEnv) *matrixReq {
				sess, csrf := e.liveSession(t)
				sid := sess[strings.IndexByte(sess, '=')+1:]
				hid := clickHandlerID(t, e.ls.app, sid)
				r := sameOrigin(jsonPost(e.live+"/_sky/event", eventBody(sid, hid)))
				withCookie(r, sess)
				withCookie(r, SkyCsrfCookieName+"="+csrf)
				r.header.Set(SkyCsrfHeaderName, csrf)
				r.session = sess[:strings.IndexByte(sess, '=')]
				r.limit = liveEventMaxBodyDefault
				return r
			}, map[atkCol]cellWant{colNoCookie: code(403)}),
		getRow("live.sse", "Sky.Live /_sky/sse",
			func(t *testing.T, e *matrixEnv) *matrixReq {
				sess, _ := e.liveSession(t)
				r := withCookie(getReq(e.live+"/_sky/sse?tab=matrix&sl=1"), sess)
				r.session = sess[:strings.IndexByte(sess, '=')]
				r.stream = true
				return r
			}, nil),
		postRow("live.rotate", "Sky.Live /_sky/rotate (session-id rotation)",
			func(t *testing.T, e *matrixEnv) *matrixReq {
				sess, csrf := e.liveSession(t)
				r := sameOrigin(jsonPost(e.live+"/_sky/rotate", `{"tab":"matrix","ticket":""}`))
				withCookie(r, sess)
				withCookie(r, SkyCsrfCookieName+"="+csrf)
				r.header.Set(SkyCsrfHeaderName, csrf)
				r.session = sess[:strings.IndexByte(sess, '=')]
				r.limit = 4096
				return r
			}, map[atkCol]cellWant{colNoCookie: code(403)}),
		getRow("live.sse-ticket", "Sky.Live /_sky/sse-ticket (header session transport only)",
			func(t *testing.T, e *matrixEnv) *matrixReq { return getReq(e.live + "/_sky/sse-ticket") },
			map[atkCol]cellWant{colBaseline: code(404)}),
		getRow("live.config", "Sky.Live /_sky/config",
			func(t *testing.T, e *matrixEnv) *matrixReq { return getReq(e.live + "/_sky/config") }, nil),
		getRow("live.root", "Sky.Live page (and Live.api routes, the server.api row)",
			func(t *testing.T, e *matrixEnv) *matrixReq { return getReq(e.live + "/") }, nil),
		postRow("live.api", "Sky.Live Live.api route",
			func(t *testing.T, e *matrixEnv) *matrixReq {
				r := sameOrigin(withCookie(jsonPost(e.live+"/m/live-api", `{"a":1}`), "session=abc"))
				r.limit = 1 << 20
				r.sawPeer = e.sawPeer
				return r
			}, nil),
		getRow("live.static", "Sky.Live static directory",
			func(t *testing.T, e *matrixEnv) *matrixReq { return getReq(e.live + "/static/a.txt") }, nil),
		getRow("desktop.page", "desktop window loopback page",
			func(t *testing.T, e *matrixEnv) *matrixReq { return getReq(e.desktop + "/") }, nil),
		getRow("desktop.static", "desktop window loopback static directory",
			func(t *testing.T, e *matrixEnv) *matrixReq { return getReq(e.desktop + "/static/a.txt") }, nil),
	}
}

// matrixSpaToken signs a Sky.Spa session token with the test key.
func matrixSpaToken(t *testing.T, e *matrixEnv) string {
	t.Helper()
	res := Spa_signSession(e.spaSecret, "", map[string]any{"user": "matrix"})
	tok, ok := okString(res)
	if !ok {
		t.Fatalf("Spa_signSession: %v", res)
	}
	return tok
}

var matrixClient = &http.Client{
	Timeout:   20 * time.Second,
	Transport: &http.Transport{DisableKeepAlives: true, ExpectContinueTimeout: 10 * time.Second},
	CheckRedirect: func(*http.Request, []*http.Request) error {
		return http.ErrUseLastResponse
	},
}

// slowReader sends one byte every gap.
type slowReader struct {
	left int
	gap  time.Duration
}

func (s *slowReader) Read(p []byte) (int, error) {
	if s.left <= 0 {
		return 0, io.EOF
	}
	time.Sleep(s.gap)
	p[0] = '1'
	s.left--
	return 1, nil
}

// cellResult sends one cell's request.
type cellResult struct {
	status int
	header http.Header
	body   string
	err    error
}

func sendCell(t *testing.T, r *matrixReq, col atkCol) cellResult {
	t.Helper()
	h := r.header.Clone()
	var body io.Reader
	if r.body != nil {
		body = bytes.NewReader(r.body)
	}
	contentLength := int64(len(r.body))
	switch col {
	case colCrossOrigin:
		h.Set("Origin", "https://evil.example")
		h.Set("Sec-Fetch-Site", "cross-site")
		h.Del(SkyCsrfHeaderName)
	case colTextPlain:
		h.Set("Content-Type", "text/plain;charset=UTF-8")
	case colOriginNull:
		h.Set("Origin", "null")
		h.Del("Sec-Fetch-Site")
		h.Del(SkyCsrfHeaderName)
	case colNoCookie:
		h.Del("Cookie")
		if r.credential != "" {
			h.Del(r.credential)
		}
	case colForgedSession:
		h.Set("Cookie", replaceCookie(h.Get("Cookie"), r.session, func(string) string { return randHex(16) }))
	case colTossedCookie:
		h.Set("X-Forwarded-Proto", "https")
		h.Set("Origin", "https://"+hostFromURL(r.url))
		// The plain name only: a Secure session is read from __Host-<name>.
		h.Set("Cookie", replaceCookie(h.Get("Cookie"), r.session, func(v string) string { return v }))
	case colOversize:
		// Expect: 100-continue, so the client waits for the answer the
		// server gives from the declared length before sending the body
		// (a refusal closes the connection without reading it).
		h.Set("Expect", "100-continue")
		big := make([]byte, r.limit+1)
		for i := range big {
			big[i] = ' '
		}
		copy(big, r.body)
		body = bytes.NewReader(big)
		contentLength = int64(len(big))
	case colSlowBody:
		body = &slowReader{left: 40, gap: 100 * time.Millisecond}
		contentLength = -1
	case colSpoofedXFF:
		h.Set("X-Forwarded-For", "203.0.113.9")
		h.Set("X-Real-Ip", "203.0.113.9")
	case colTLSProxy:
		h.Set("X-Forwarded-Proto", "https")
		if h.Get("Origin") != "" {
			h.Set("Origin", "https://"+hostFromURL(r.url))
		}
		// The browser holds the session cookie the HTTPS answer set, under
		// its __Host- name.
		if r.session != "" {
			h.Set("Cookie", renameCookie(h.Get("Cookie"), r.session, hostCookiePrefix+r.session))
		}
	}
	req, err := http.NewRequest(r.method, r.url, body)
	if err != nil {
		t.Fatal(err)
	}
	req.Header = h
	req.ContentLength = contentLength
	if contentLength == 0 && body == nil {
		req.Body = http.NoBody
	}
	resp, err := matrixClient.Do(req)
	if err != nil {
		return cellResult{err: err}
	}
	defer resp.Body.Close()
	var b []byte
	if r.stream {
		b = make([]byte, 0)
	} else {
		b, _ = io.ReadAll(io.LimitReader(resp.Body, 4096))
	}
	return cellResult{status: resp.StatusCode, header: resp.Header, body: string(b)}
}

// renameCookie renames the cookie `from` to `to` in a Cookie header.
func renameCookie(header, from, to string) string {
	parts := strings.Split(header, ";")
	for i, p := range parts {
		p = strings.TrimSpace(p)
		if k, v, ok := strings.Cut(p, "="); ok && k == from {
			p = to + "=" + v
		}
		parts[i] = p
	}
	return strings.Join(parts, "; ")
}

// replaceCookie rewrites the cookie `name` (and its __Host- spelling) in a
// Cookie header, with the value f gives.
func replaceCookie(header, name string, f func(string) string) string {
	if name == "" {
		return header
	}
	parts := strings.Split(header, ";")
	for i, p := range parts {
		p = strings.TrimSpace(p)
		k, v, _ := strings.Cut(p, "=")
		if strings.TrimPrefix(k, "__Host-") == name {
			parts[i] = name + "=" + f(v)
		} else {
			parts[i] = p
		}
	}
	return strings.Join(parts, "; ")
}

func cellOK(want cellWant, got cellResult, col atkCol, baseline int) (bool, string) {
	if got.err != nil {
		return false, "transport error: " + got.err.Error()
	}
	if col == colHeaders {
		csp := got.header.Get("Content-Security-Policy")
		if !strings.Contains(csp, "script-src 'self'") || got.header.Get("X-Content-Type-Options") != "nosniff" ||
			(got.header.Get("X-Frame-Options") == "" && !strings.Contains(csp, "frame-ancestors")) {
			return false, fmt.Sprintf("missing security headers (CSP %q, nosniff %q, X-Frame-Options %q)",
				csp, got.header.Get("X-Content-Type-Options"), got.header.Get("X-Frame-Options"))
		}
		return true, ""
	}
	if want.status == 0 {
		if col == colBaseline && got.status >= 200 && got.status < 400 {
			return true, ""
		}
		if col != colBaseline && got.status == baseline {
			return true, ""
		}
		return false, fmt.Sprintf("status %d, want pass (the baseline's %d)", got.status, baseline)
	}
	if got.status == want.status {
		return true, ""
	}
	return false, fmt.Sprintf("status %d, want %d", got.status, want.status)
}

// ── The environment ─────────────────────────────────────────────────────────

func newMatrixEnv(t *testing.T) *matrixEnv {
	t.Helper()
	e := &matrixEnv{adminToken: "matrix-admin-" + randHex(16), spaSecret: Secret{v: strings.Repeat("k", 40)}}
	t.Setenv("ENV", "")
	t.Setenv("SKY_ADMIN_TOKEN", e.adminToken)
	t.Setenv("SKY_CONSOLE_TOKEN", e.adminToken)
	t.Setenv("SKY_CONSOLE_AUTH", "")
	t.Setenv("SKY_CONSOLE_EMBED", "off")
	t.Setenv("SKY_LIVE_STORE", "memory")
	t.Setenv("SKY_PARENT_URL", "http://127.0.0.1:1")
	t.Setenv("SKY_PUBLIC_URL", "")
	t.Setenv("SKY_TRUSTED_PROXIES", "")
	t.Setenv("SKY_CSP", "")
	t.Setenv("SKY_MAX_BODY_BYTES", "")
	// The ingest token is fixed once per process (IngestTokenInit); use the
	// one in force, whichever test set it first.
	e.ingestTok = IngestTokenInit()
	clearProductionMode()
	t.Cleanup(clearProductionMode)
	resetCsrf(t)
	SetCsrfEnabled(true)
	t.Cleanup(refreshCsrfEnabled)
	withTestAppSecurity(t, AppSecurity{})
	prevTracing := liveInitTracing
	liveInitTracing = func() error { return nil }
	t.Cleanup(func() { liveInitTracing = prevTracing })
	prevGrace, prevRate := bodyReadGrace, bodyMinBytesPerSecond
	bodyReadGrace, bodyMinBytesPerSecond = 300*time.Millisecond, 4096
	t.Cleanup(func() { bodyReadGrace, bodyMinBytesPerSecond = prevGrace, prevRate })
	restoreRev := setSpaRevocationStoreForTest(newMemoryStore(time.Hour), nil)
	t.Cleanup(restoreRev)

	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, "a.txt"), []byte("hi"), 0o644); err != nil {
		t.Fatal(err)
	}

	// Std.Ai.Device: one device slot, so its routes are mounted.
	_, modelRef := aiTestEnv(t, nil)
	aiDeviceReset()
	t.Cleanup(aiDeviceReset)
	devCfg := deviceEndpoint("matrix", "", "auto", modelRef, "")
	AiDeviceRegister("matrix", func() any { return devCfg })

	ok := func(req SkyRequest) any {
		e.notePeer(req.RemoteAddr)
		return func() any { return SkyResponse{Status: 200, Body: "ok", ContentType: "text/plain"} }
	}
	rpc := func(req SkyRequest) any {
		e.notePeer(req.RemoteAddr)
		return func() any {
			tok, _ := Spa_sessionToken(e.spaSecret, req).(string)
			if _, ok := okClaims(Spa_verifySession(e.spaSecret, tok)); !ok {
				return SkyResponse{Status: 401, Body: "no session", ContentType: "text/plain"}
			}
			return SkyResponse{Status: 200, Body: "ok", ContentType: "text/plain"}
		}
	}
	routes := []any{
		Server_get("/m/page", ok),
		Server_post("/m/form", ok),
		Server_api("POST /m/api", ok),
		Server_rpc("POST /_rpc/MatrixMsg", rpc),
		Server_static("/m/static", dir),
		Server_get("/m/shared", ok),
		Server_post("/m/shared", ok),
		Spa_pageRoute("/m/spa", ok),
	}
	mux, root := serverRouteMux(routes)
	// The console writes an audit event per action: into a temporary file.
	consoleAuditTo(t)
	registerConsoleAction(consoleAction{name: matrixConsoleAction, title: "Matrix", run: func(*http.Request, string) error { return nil }})
	t.Cleanup(func() {
		consoleActionsMu.Lock()
		delete(consoleActions, matrixConsoleAction)
		consoleActionsMu.Unlock()
	})
	// The console's login routes, which the inline console mounts.
	mountConsoleAuthRoutes(mux)
	MountObservabilityEndpoints(mux)
	resetServingBind()
	recordServingBind("0.0.0.0")
	t.Cleanup(resetServingBind)
	srv := httptest.NewServer(serverListenerHandler(mux, root, "0.0.0.0"))
	t.Cleanup(srv.Close)
	e.server = srv.URL

	// Sky.Live, with a Live.api route and a static directory.
	cfg := serveTestCfg(0, "matrix")
	cfg["Static"] = dir
	cfg["Api"] = []any{Live_api("POST /m/live-api", func(req SkyRequest) any {
		e.notePeer(req.RemoteAddr)
		return func() any { return Ok[any, any](SkyResponse{Status: 200, Body: "ok"}) }
	})}
	e.ls = serveForTest(t, cfg)
	e.live = "http://" + Live_address(e.ls).(string)
	// Live.serve recorded its loopback bind; the Server listener above is the
	// one the console gate must see.
	recordServingBind("0.0.0.0")

	// The desktop window's loopback server, where it is built (cgo on
	// macOS: route_attack_matrix_desktop_test.go).
	if startMatrixDesktop != nil {
		e.desktop = startMatrixDesktop(t, dir)
	}
	return e
}

func TestRouteAttackMatrix(t *testing.T) {
	e := newMatrixEnv(t)
	rows := attackMatrixRows()
	var fails []string
	var table strings.Builder
	cells := 0
	for _, row := range rows {
		if strings.HasPrefix(row.kind, "desktop.") && e.desktop == "" {
			t.Logf("%s: not run here; the desktop window is built with cgo on macOS only", row.kind)
			continue
		}
		fmt.Fprintf(&table, "%-20s", row.kind)
		baseline := 0
		for c := atkCol(0); c < numAtkCols; c++ {
			want := row.want[c]
			if want.na != "" {
				fmt.Fprintf(&table, " %6s", "-")
				continue
			}
			r := row.valid(t, e)
			sendCol := c
			if c == colHeaders {
				sendCol = colBaseline
			}
			if c == colSpoofedXFF {
				e.notePeer("")
			}
			got := sendCell(t, r, sendCol)
			cells++
			if c == colBaseline {
				baseline = got.status
			}
			okc, why := cellOK(want, got, c, baseline)
			if okc && c == colSpoofedXFF && r.sawPeer != nil {
				if peer := r.sawPeer(); peer == "" || strings.Contains(peer, "203.0.113.9") {
					okc, why = false, fmt.Sprintf("the handler saw client %q, want the peer", peer)
				}
			}
			mark := fmt.Sprint(got.status)
			if got.err != nil {
				mark = "ERR"
			}
			if !okc {
				mark += "!"
				fails = append(fails, fmt.Sprintf("%s / %s: %s (body %.200q)", row.kind, atkColNames[c], why, got.body))
			}
			fmt.Fprintf(&table, " %6s", mark)
		}
		table.WriteString("\n")
	}
	t.Logf("route attack matrix (%d cells; ! = not the default):\n%s", cells, table.String())
	if len(fails) > 0 {
		t.Fatalf("%d cell(s) do not give the v0.33.0 default:\n  %s", len(fails), strings.Join(fails, "\n  "))
	}
}

var _ = net.IPv4
