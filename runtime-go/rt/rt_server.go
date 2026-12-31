//go:build !js

package rt

import (
	cryptorand "crypto/rand"
	"crypto/subtle"
	"encoding/base64"
	"fmt"
	"net"
	"net/http"
	"net/url"
	"os"
	"os/signal"
	"reflect"
	"sky-app/rt/procenv"
	"sort"
	"strings"
	"syscall"
	"time"
)

// System_exit: never returns (process terminates) — kept eager and
// polymorphic per the rationale in lookupKernelType.
//
// IMPORTANT: os.Exit BYPASSES all `defer` blocks, including the
// terminal teardown deferred by Sky.Tui's tuiAppRun. If the user
// code calls System.exit from inside a Tui app, the terminal would
// be left in raw mode + alt-screen + dirty modes — readline broken
// for the rest of the shell session. Run tuiTeardown explicitly
// before os.Exit so the user's terminal is restored regardless of
// how the app exits.
//
// tuiTeardown is idempotent (deferred path will no-op when it
// already ran via this fast path). On non-Tui programs the active
// state is nil and the call returns immediately.
func System_exit(code any) any {
	tuiTeardown()
	// ExitProcess, not os.Exit: `Std.System.exit` is the ordinary way a
	// `Sky.Cli` job ends, and os.Exit skips generated main's
	// `defer rt.StopEmbeddedPostgres()`. A one-shot job built with `--embed`
	// would leave its own database running with nothing left to stop it.
	ExitProcess(AsInt(code))
	return struct{}{}
}

// dispatchSkyHandler runs one Sky HTTP handler for a request and writes its
// response: panic recovery, body bounding, cookie/header/form/query/param
// marshalling, Task→SkyResult→SkyResponse extraction, WebSocket/stream handling,
// the default+override Content-Type, security headers, and HTML CSRF + dev-banner
// injection. It is shared by the per-route mux handlers and the Server.static SPA
// NotFound fallback (a genuine file-server 404 SSRs the app's NotFound page
// through this same path, so the fallback page gets identical treatment).
// canonicalRequestHeaders is the one place a request's headers become the
// `headers` a Sky handler sees (a route, a Sky.Spa /_rpc call, a Sky.Live api
// route, the withRequest seed, the console request). Every name is canonical
// (canonicalHeaderMap). Go's server already canonicalises a name it parses;
// this also covers a header map built another way (a handler wrapper, a
// test). A repeated comma-list header (X-Forwarded-For, Forwarded, Via,
// Accept, …) keeps every line, joined with ", ", and repeated Cookie lines are
// joined with "; " (joinRequestHeaderLines, client_ip.go): a client-sent first
// line can no longer hide the line a proxy appended. Any other repeated header
// keeps its first value. `host` (Go keeps it in r.Host) is added under "Host".
func canonicalRequestHeaders(h http.Header, host string) map[string]any {
	canon := canonicalHeaderMap(requestHeaderValues(h))
	out := make(map[string]any, len(canon)+1)
	for k, v := range canon {
		out[k] = v
	}
	requestHostHeader(out, host)
	return out
}

// requestHeaderValues lists each header name in h with its value as a
// SkyRequest carries it (joinRequestHeaderLines).
func requestHeaderValues(h http.Header) (names, values []string) {
	for k, vs := range h {
		if len(vs) > 0 {
			names = append(names, k)
			values = append(values, joinRequestHeaderLines(http.CanonicalHeaderKey(k), vs))
		}
	}
	return names, values
}

// firstHeaderValues lists each header name in h with its first value.
func firstHeaderValues(h http.Header) (names, values []string) {
	for k, vs := range h {
		if len(vs) > 0 {
			names = append(names, k)
			values = append(values, vs[0])
		}
	}
	return names, values
}

func dispatchSkyHandler(w http.ResponseWriter, req *http.Request, handler any, paramNames []string) {
	dispatchSkyHandlerAdmitted(w, req, handler, paramNames, nil, routeRef{method: req.Method, pattern: req.URL.Path, kind: kindServer})
}

// dispatchSkyHandlerAdmitted is dispatchSkyHandler for a route behind the
// admission gate (admission_http.go): the request is built once, then the
// policy's hook decides with it, then the handler runs. A nil ticket is no
// gate. route names the route (its method and pattern as registered, the key
// of its Server.withMaxBody / withMaxUpload settings) and its kind, which
// pick the body limit (body_limits.go).
func dispatchSkyHandlerAdmitted(w http.ResponseWriter, req *http.Request, handler any, paramNames []string, ticket *admissionTicket, route routeRef) {
	StackGuard()
	// The mux set req.Pattern. Record it now, so a panic report and
	// Middleware.withLogging inside the handler see the route template, not
	// the raw path (telemetry_url.go).
	noteTelemetryPattern(req, req.Pattern)
	// Panic recovery — one bad handler mustn't kill the process.
	// Audit P1-5: prod-mode logs omit the Go stack trace from
	// stderr (to avoid leaking internal paths + memory
	// addresses) and write the full frame to .skylog/panic.log
	// for post-mortem inspection. Dev mode keeps the full
	// stack on stderr for fast-feedback debugging.
	defer func() {
		rec := recover()
		if rec == nil {
			return
		}
		// http.ErrAbortHandler is Go's sentinel value
		// handlers use to abort cleanly (httputil.
		// ReverseProxy panics with it when a client
		// disconnects mid-SSE-stream). Re-panic so
		// net/http's own handler-recover treats it as
		// the no-op abort it's meant to be.
		if rec == http.ErrAbortHandler {
			panic(rec)
		}
		logPanicFrame(req.Method, telemetryPath(req), rec)
		w.WriteHeader(500)
		fmt.Fprint(w, "Internal Server Error")
	}()
	// Std.Analytics state is per visitor for every Sky handler (a Sky.Spa
	// /_rpc call included), not one process-wide state (analytics_kernel.go).
	defer analyticsEnterRequest(req)()
	// The body limit of the route kind (body_limits.go): a declared
	// Content-Length over it, or a body the memory budget cannot hold, is
	// refused here, before the body is read.
	plan := planBody(route, isMultipartRequest(req))
	reservation, admitted := admitBody(w, req, plan)
	if !admitted {
		return
	}
	defer reservation.release()

	skyReq := SkyRequest{
		Method:     req.Method,
		Path:       req.URL.Path,
		Headers:    make(map[string]any),
		Params:     make(map[string]any),
		Query:      make(map[string]any),
		Cookies:    make(map[string]string),
		RemoteAddr: requestPeerAddr(req),
		Host:       req.Host,
	}
	skyReq.Cookies = requestCookieMap(req)
	skyReq.Headers = canonicalRequestHeaders(req.Header, req.Host)
	// The upload-set header is the runtime's own (uploads.go): a client
	// cannot name another request's files.
	for k := range skyReq.Headers {
		if strings.EqualFold(k, uploadHeaderName) {
			delete(skyReq.Headers, k)
		}
	}
	if req.Method == "POST" || req.Method == "PUT" || req.Method == "PATCH" {
		skyReq.Form = make(map[string]string)
	}
	if plan.upload && plan.multipart {
		// An upload route: the one multipart parse (begun by the CSRF
		// middleware when it read the form token) goes on here. Fields go
		// to Server.formValue, files to disk for Server.uploads, and the
		// files are deleted when the handler's Task ends.
		if skyReq.Form == nil {
			skyReq.Form = make(map[string]string)
		}
		token, cleanup, ok := readMultipart(w, req, plan, skyReq.Form)
		if !ok {
			return
		}
		defer cleanup()
		skyReq.Headers[uploadHeaderName] = token
	} else if req.Body != nil {
		bodyBytes, ok := readWholeBody(w, req, plan)
		if !ok {
			return
		}
		skyReq.Body = string(bodyBytes)
	}
	// Parse form data (application/x-www-form-urlencoded)
	// from the body so Server.formValue works.
	if req.Method == "POST" || req.Method == "PUT" || req.Method == "PATCH" {
		ct := req.Header.Get("Content-Type")
		if strings.HasPrefix(ct, "application/x-www-form-urlencoded") || ct == "" {
			vals, err := url.ParseQuery(skyReq.Body)
			if err == nil {
				for k, v := range vals {
					if len(v) > 0 {
						skyReq.Form[k] = v[0]
					}
				}
			}
		}
	}
	for k, v := range req.URL.Query() {
		if len(v) > 0 {
			skyReq.Query[k] = v[0]
		}
	}
	// URL path captures — Server.param reads these. paramNames was
	// derived from the `:name` segments this route registered.
	for _, pn := range paramNames {
		skyReq.Params[pn] = req.PathValue(pn)
	}
	if !admissionAdmit(w, ticket, skyReq, func() string { return admissionSpaSession(skyReq.Cookies) }) {
		return
	}

	// Call the Sky handler and invoke the returned Task
	// thunk. SkyCall uses reflect so it accepts any
	// callable shape (any/typed codegen both work).
	// anyTaskInvoke normalises the thunk regardless of
	// whether it's `func() any`, `SkyTask[any, any]`, or
	// an already-resolved SkyResult.
	task := SkyCall(handler, skyReq)
	// A request the API origin check held runs only when a withCors on this
	// route listed its origin while the Task was built (rpc_guard.go).
	if refuseUnconfirmedCorsHold(w, req) {
		return
	}
	result := any(anyTaskInvoke(task))

	// Accept both the bare SkyResult[any,any] AND the
	// wider typed SkyResult shapes that typed codegen may
	// now emit. Fall back via reflect.
	resp, ok := result.(SkyResult[any, any])
	if !ok {
		rv := reflect.ValueOf(result)
		if rv.IsValid() && rv.Kind() == reflect.Struct {
			tagF := rv.FieldByName("Tag")
			okF := rv.FieldByName("OkValue")
			if tagF.IsValid() && okF.IsValid() {
				resp = SkyResult[any, any]{
					Tag:     int(tagF.Int()),
					OkValue: okF.Interface(),
				}
				ok = true
			}
		}
	}
	if ok && resp.Tag == 0 {
		// v0.15.44: bridge typed Sky_Http_Server_Response_R
		// (record alias declared in Layer-3 Server.sky) into
		// the runtime SkyResponse shape. Older handlers that
		// return bare `rt.SkyResponse` (FFI direct path,
		// Server_text/json/html before Layer-3 wrap) keep
		// the fast-path assertion via asSkyResponse.
		skyResp, okR := asSkyResponse(resp.OkValue)
		if !okR {
			w.WriteHeader(500)
			fmt.Fprint(w, "Internal Server Error")
			return
		}
		// v0.15.46: WebSocket upgrade.  The user's handler returned
		// Server.WebSocket.upgrade; asSkyResponse has already resolved
		// the cfg out of the pending registry into WSUpgrade (draining
		// the token). Hijack the connection and run the upgrade-and-loop
		// dance.
		if skyResp.WSUpgrade != nil {
			serveWebSocketUpgrade(w, req, *skyResp.WSUpgrade)
			return
		}
		// Streaming response (Sky.Http.Server.Stream): dispatch
		// the user's handler over a chunk-writer instead of
		// buffering the body. The branch sets headers + flushes,
		// then drives the handler Task to completion. After
		// return the connection closes naturally.
		if skyResp.StreamHandler != nil {
			serveStreamingResponse(w, req, skyResp)
			return
		}
		// Apply the response's default ContentType FIRST so the
		// Headers map (populated by Server.withHeader) can
		// override it. Otherwise an explicit
		// `withHeader "Content-Type" "application/javascript"`
		// applied to a Server.text/json/html response would be
		// silently clobbered by the default ("text/plain" etc).
		if skyResp.ContentType != "" {
			w.Header().Set("Content-Type", skyResp.ContentType)
		}
		applySkyResponseHeaders(w.Header(), req, skyResp)
		// Safe-by-default security headers (security_headers.go); a
		// header the response set is kept.
		securityHeadersFor(w.Header(), req.URL.Path)
		// CSRF auto-injection: for HTML responses, walk every
		// `<form method="POST">` (case-insensitive on both tag
		// and attribute) and inject a hidden `__sky_csrf` input
		// just inside the opening tag. The submitted token will
		// match the cookie via the `r.FormValue("__sky_csrf")`
		// fallback in the CSRF middleware. Skip injection when
		// the form already declares the field (idempotent on
		// double-render). User code stays clean — no per-form
		// boilerplate.
		body := skyResp.Body
		if strings.HasPrefix(w.Header().Get("Content-Type"), "text/html") {
			tok := CurrentCsrfToken(req)
			if tok != "" {
				injected := injectCsrfIntoForms(body, tok)
				if injected != body {
					markPerVisitorPage(w.Header())
				}
				body = injected
			}
			// Dev-only "🔍 Console" floating link. Injected
			// just before </body> so it lives outside any
			// user route container. Returns "" in production
			// (productionFromEnv() == true), making this a
			// no-op for staging / prod deployments.
			if banner := devBannerHTML(); banner != "" {
				body = injectDevBanner(body, banner)
			}
		}
		if skyResp.Status > 0 {
			w.WriteHeader(skyResp.Status)
		}
		fmt.Fprint(w, body)
	} else {
		w.WriteHeader(500)
		fmt.Fprint(w, "Internal Server Error")
	}
}

// markPerVisitorPage marks a page that carries one visitor's CSRF token (a
// form got the `__sky_csrf` field) so a shared cache never serves it to
// another visitor. The response also sets that visitor's CSRF cookie. A
// shared cache that stored both would give every later visitor the same
// cookie and the same token, and the token would no longer be a secret.
// `Cache-Control: private` keeps a shared cache from storing the page (an app
// Cache-Control keeps its other directives, less `public` and `s-maxage`),
// and `Vary: Cookie` keys any cache that does store it by the cookie.
func markPerVisitorPage(h http.Header) {
	if !headerHasToken(h.Values("Vary"), "Cookie") && !headerHasToken(h.Values("Vary"), "*") {
		h.Add("Vary", "Cookie")
	}
	h.Set("Cache-Control", privateCacheControl(h.Get("Cache-Control")))
}

// privateCacheControl returns cc with `private` in force: unchanged when it
// already says `private` or `no-store`, else `private` plus every directive
// but `public` and `s-maxage` (which only a shared cache reads).
func privateCacheControl(cc string) string {
	if cc == "" {
		return "private"
	}
	keep := []string{"private"}
	for _, part := range strings.Split(cc, ",") {
		p := strings.TrimSpace(part)
		l := strings.ToLower(p)
		switch {
		case l == "private" || l == "no-store":
			return cc
		case l == "" || l == "public" || strings.HasPrefix(l, "s-maxage"):
			continue
		}
		keep = append(keep, p)
	}
	return strings.Join(keep, ", ")
}

// headerHasToken reports whether a comma-separated header (all its values)
// lists tok, ignoring case.
func headerHasToken(values []string, tok string) bool {
	for _, v := range values {
		for _, part := range strings.Split(v, ",") {
			if strings.EqualFold(strings.TrimSpace(part), tok) {
				return true
			}
		}
	}
	return false
}

// spaNotFoundInterceptWriter wraps a ResponseWriter for a static file server so a
// 404 status is CAUGHT rather than written: WriteHeader(404) sets swallowed404
// and suppresses the file server's "404 page not found" body, leaving the real
// ResponseWriter untouched so the SPA NotFound fallback can render its own page.
// Every other status (200, 206, 301, 304, …) passes straight through.
type spaNotFoundInterceptWriter struct {
	http.ResponseWriter
	swallowed404 bool
}

func (w *spaNotFoundInterceptWriter) WriteHeader(code int) {
	StackGuard()
	if code == http.StatusNotFound {
		w.swallowed404 = true
		return
	}
	w.ResponseWriter.WriteHeader(code)
}

func (w *spaNotFoundInterceptWriter) Write(b []byte) (int, error) {
	StackGuard()
	if w.swallowed404 {
		// Discard the file server's 404 body; the fallback writes the real one.
		return len(b), nil
	}
	return w.ResponseWriter.Write(b)
}

// Unwrap exposes the wrapped writer to http.ResponseController (see
// stream_deadline.go).
func (w *spaNotFoundInterceptWriter) Unwrap() http.ResponseWriter { return w.ResponseWriter }

// spaStaticFallbackHandler serves static files from `fileHandler`, falling back
// to the Sky `notFound` handler (which SSRs the app's NotFound page) ONLY on a
// genuine file-server 404. A request that maps to a real file is served as the
// file (200) and never reaches the fallback, so real assets (wasm_exec.js,
// main.<hash>.wasm) are never shadowed — this is the SPA deep-link contract:
// unmatched app paths SSR NotFound, real files still serve.
func spaStaticFallbackHandler(fileHandler http.Handler, notFound any) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		if req.Method == http.MethodPost {
			// A form on the NotFound page (or any page the fallback serves)
			// submitted before the client is live: 303 to the same URL, as
			// for a page route (Spa_pageRoute). Never a file or a 403.
			pagePostRedirect(w, req)
			return
		}
		iw := &spaNotFoundInterceptWriter{ResponseWriter: w}
		fileHandler.ServeHTTP(iw, req)
		if !iw.swallowed404 {
			return
		}
		// Genuine 404 → SSR the NotFound page. Drop the file server's stale
		// content headers so the Sky handler sets its own (text/html + length).
		w.Header().Del("Content-Type")
		w.Header().Del("Content-Length")
		dispatchSkyHandler(w, req, notFound, nil)
	})
}

// serverRouteMux registers a Server.listen route list on a new mux: the user's
// Sky handlers, the static mounts, and the runtime-owned assets. Server_listen
// adds the console and the observability endpoints to it. rootFiles is the
// file server of the `/` static mount (nil without one), for skyAssetGuard.
func serverRouteMux(routeList []any) (mux *http.ServeMux, rootFiles http.Handler) {
	StackGuard()
	mux = http.NewServeMux()
	pages := newSpaPageSet(mux)
	spaPageSets.Store(mux, pages)
	// The Sky.Spa boot loader, from memory (runtime_assets.go). A Sky-owned,
	// content-hashed name: the backend serves it itself, so the page boots
	// whether or not the frontend dist is reachable from its directory.
	registerSpaBootLoader(mux, routeList)
	// The Std.Ai.Device routes, when the program has a device slot
	// (ai_device_serve.go).
	registerAiDeviceRoutes(mux)

	// v0.16.3 #466 follow-up: count paths so we know when to apply
	// method-aware registration. Method-aware patterns ("GET /api/x")
	// disambiguate two routes on the SAME path with DIFFERENT methods,
	// but they CONFLICT with wildcard-method routes registered on
	// MORE SPECIFIC paths (Go's mux gates this case — neither pattern
	// strictly more specific). The MountEmbeddedConsole subapp
	// registers `/_sky/console/_sky/event` wildcard-method, so a
	// blanket `GET /` from a user handler trips that gate. Fix:
	// use the method prefix ONLY when 2+ routes share the path —
	// otherwise stay path-only (which Go's mux happily treats as
	// "any method on this path"). Preserves the same-path-different-
	// method coexistence that #466 unlocked without breaking the
	// console mount.
	//
	// Paths are counted by muxPathKey, which ignores wildcard names:
	// `/post/:slug` and `/post/:id` are one mux path. Counted by their text,
	// each was registered method-less and Go's mux panicked at start (v0.29.1:
	// a page `/post/:slug` next to `App.api "POST /post/:id"`).
	pathRouteCount := make(map[string]int, len(routeList))
	// postClaimed: a path where a route other than a Sky.Spa page takes POST
	// (an explicit POST route, or a method-less / "*" route). A page on that
	// path leaves POST to it (Spa_pageRoute).
	postClaimed := make(map[string]bool, len(routeList))
	for _, r := range routeList {
		if rt, ok := r.(SkyRoute); ok && rt.StaticDir == "" {
			key := muxPathKey(rt.Path)
			pathRouteCount[key]++
			if m := strings.ToUpper(rt.Method); !rt.SpaPage && (m == "" || m == "*" || m == http.MethodPost) {
				postClaimed[key] = true
			}
		}
	}

	for _, r := range routeList {
		route := r.(SkyRoute)
		handler := route.Handler
		pattern := route.Path

		// Static-file routes (registered via Server_static) bypass
		// the Sky-handler dispatch entirely. http.FileServer +
		// http.StripPrefix delivers path-traversal protection,
		// MIME detection, Last-Modified, and Range support — all
		// the things a hand-rolled static handler in Sky would
		// have to re-implement.
		//
		// Pattern is already prefix-form ("/static/" with trailing
		// slash) so ServeMux longest-prefix-matches every nested
		// path. StripPrefix removes the prefix (keeping the
		// trailing slash) before FileServer maps the rest onto the
		// directory.
		if route.StaticDir != "" {
			stripPattern := pattern
			if len(stripPattern) > 1 && stripPattern[len(stripPattern)-1] == '/' {
				stripPattern = stripPattern[:len(stripPattern)-1]
			}
			// A file missing from a sub-path mount falls back to the `/` static
			// mount at the same URL path. The Sky.Spa backend mounts the app's
			// declared static dir live (`Server.static "/static" "public"`, for
			// runtime uploads) AND serves the build's dist, which holds the same
			// committed files under dist/static. A deploy that ships the binary
			// and the dist, but not the backend's own copy of the static dir, got
			// a 404 for every committed asset (/static/app.js as text/plain) until
			// it copied them by hand.
			fallbackRoot := ""
			if pattern != "/" {
				fallbackRoot = rootStaticDir(routeList)
			}
			fileHandler := staticMount(stripPattern, route.StaticDir, fallbackRoot)
			// SPA NotFound fallback (Server.staticNotFound): a request that maps to
			// a REAL file is still served by the file server (200); only a genuine
			// 404 falls through to the Sky handler, which SSRs the app's NotFound
			// page. Without a fallback the route is a plain static mount.
			if pattern == "/" {
				rootFiles = fileHandler
			}
			if route.NotFound != nil {
				// The fallback renders a page for every path under its prefix
				// that no other route takes, so a native form POST the mux
				// gives to it answers 303 too.
				pages.add(pattern, spaNotFoundPage)
				mux.Handle(pattern, spaStaticFallbackHandler(fileHandler, route.NotFound))
			} else {
				mux.Handle(pattern, fileHandler)
			}
			continue
		}

		// v0.16.3 fix(#466) + refinement: register with Go 1.22+
		// method-aware mux pattern ONLY when 2+ routes share this
		// path (i.e. same-path-different-method case that #466 was
		// originally about). For unique paths, stay path-only — that
		// keeps Go's "wildcard-method on more-specific path" conflict
		// rule from tripping on the console mount (#466 follow-up,
		// caught 2026-06-04 by VerifyScenarioSpec via 15-http-server).
		// Translate `:name` → `{name}` so Go's mux captures the segment
		// (raw `:name` matched only the literal path). paramNames drives
		// req.PathValue read-back inside the handler below.
		translated, paramNames := colonToMuxPattern(pattern)
		muxPattern := translated
		if pathRouteCount[muxPathKey(pattern)] > 1 && route.Method != "" && route.Method != "*" {
			muxPattern = route.Method + " " + translated
		}
		if route.SpaPage {
			// A Sky.Spa SSR page (Spa_pageRoute). A browser that submits a
			// form on the page before the wasm client is live (or with no
			// JavaScript) POSTs it to the page's own URL. No handler takes
			// that POST, so it answers 303 to the same URL and the browser
			// GETs the page again (pagePostRedirect). Registered path-only,
			// this one handler sees the POST itself; registered method-keyed
			// (another route shares the path), a POST entry is added unless
			// that other route takes POST. The pattern is then known to the
			// CSRF middleware, which answers a failed native POST to it with
			// the same 303 instead of the JSON 403.
			page := handler
			names := paramNames
			mux.HandleFunc(muxPattern, func(w http.ResponseWriter, req *http.Request) {
				if req.Method == http.MethodPost {
					pagePostRedirect(w, req)
					return
				}
				dispatchSkyHandler(w, req, page, names)
			})
			if muxPattern == translated {
				pages.add(translated, spaPageRoute)
			} else if !postClaimed[muxPathKey(pattern)] &&
				muxHandleOrSkip(mux, http.MethodPost+" "+translated, http.HandlerFunc(pagePostRedirect)) {
				pages.add(http.MethodPost+" "+translated, spaPageRoute)
			}
			continue
		}
		if route.Rpc {
			// Server.rpc: the origin / content-type guard runs BEFORE the
			// handler, so a refused request never reaches app code.
			// Then the admission gate (admission_http.go): a refused
			// request is answered before its body is read.
			rpcMethod := route.Method
			rpcRoute := route.Path
			mux.HandleFunc(muxPattern, func(w http.ResponseWriter, req *http.Request) {
				StackGuard()

				if !rpcRequestGuard(w, req, rpcMethod) {
					return
				}
				ticket, ok := admissionEnter(w, admissionRpc, rpcRoute)
				if !ok {
					return
				}
				defer ticket.release()
				// App.withLatestRpc: a newer call of the same Msg from the
				// same page cancels this one (spa_rpc_latest_server.go).
				if call := spaLatestBegin(req, rpcRoute); call != nil {
					defer call.end()
					defer call.enter()()
					w = call.writer(w)
				}
				dispatchSkyHandlerAdmitted(w, req, handler, paramNames, ticket, routeRef{method: rpcMethod, pattern: rpcRoute, kind: kindRpc})
			})
			continue
		}
		if route.Api {
			// Server.api / App.api: behind the admission gate's Api class.
			apiRoute := route.Path
			apiMethod := route.Method
			mux.HandleFunc(muxPattern, func(w http.ResponseWriter, req *http.Request) {
				// A mutating browser request with a cookie and no
				// Authorization header must come from the app's own origin
				// (rpc_guard.go apiCookieOriginGuard).
				req, ok := apiCookieOriginGuard(w, req, apiMethod, apiRoute)
				if !ok {
					return
				}
				defer corsHoldOf(req).release()
				ticket, ok := admissionEnter(w, admissionApi, apiRoute)
				if !ok {
					return
				}
				defer ticket.release()
				dispatchSkyHandlerAdmitted(w, req, handler, paramNames, ticket, routeRef{method: apiMethod, pattern: apiRoute, kind: kindApi})
			})
			continue
		}
		plainRef := routeRef{method: route.Method, pattern: route.Path, kind: kindServer}
		mux.HandleFunc(muxPattern, func(w http.ResponseWriter, req *http.Request) {
			dispatchSkyHandlerAdmitted(w, req, handler, paramNames, nil, plainRef)
		})
	}
	registerSharedPathPreflights(mux, routeList, pathRouteCount)
	return mux, rootFiles
}

// muxPathKey is a route path as Go's mux compares it: the `:name` and
// `{name}` wildcards lose their names, so `/post/:slug` and `/post/{id}` are
// the same key. Two routes with one key share a mux path and must be
// registered method-keyed, or the mux panics on the second one.
func muxPathKey(path string) string {
	translated, _ := colonToMuxPattern(path)
	segs := strings.Split(translated, "/")
	for i, seg := range segs {
		if strings.HasPrefix(seg, "{") && strings.HasSuffix(seg, "}") && seg != "{$}" {
			if strings.HasSuffix(seg, "...}") {
				segs[i] = "{...}"
			} else {
				segs[i] = "{}"
			}
		}
	}
	return strings.Join(segs, "/")
}

// muxHandleOrSkip registers an OPTIONAL route: the 303 answer for a native
// POST to a Sky.Spa page. Go's mux panics when a pattern conflicts with one
// already registered (two wildcard patterns that match the same requests).
// An app route always wins over this optional one, so a conflict skips it
// with a log line and the server still starts. It reports whether the route
// was registered. The mux checks for a conflict before it changes anything,
// so a recovered panic leaves it as it was.
func muxHandleOrSkip(mux *http.ServeMux, pattern string, h http.Handler) (ok bool) {
	defer func() {
		if rec := recover(); rec != nil {
			fmt.Fprintf(os.Stderr, "[sky.http] %s: not registered, another route conflicts: %v\n", pattern, stackShallow(rec))
			ok = false
		}
	}()
	mux.Handle(pattern, h)
	return true
}

// registerSharedPathPreflights answers OPTIONS on a path that 2+ routes share.
//
// A path with ONE route is registered method-less, so an OPTIONS preflight
// reaches that route's handler, and a handler wrapped in Middleware.withCors
// answers it. A path with two routes ("GET /p", "POST /p") is registered
// method-keyed, and Go's mux answered OPTIONS with its own 405 — the withCors
// wrapper never saw the preflight, and the browser then refused the real
// request. This gives the shared path the same behaviour as a single route:
// a preflight goes to the handler of the route its
// Access-Control-Request-Method names (GET also serves HEAD). An OPTIONS that
// names no served method gets a 405 with an Allow header, as before.
//
// Skipped when a route on the path already takes OPTIONS (a method-less or
// "*" route, or an explicit OPTIONS route), and for Server.rpc routes, which
// are same-origin by design (rpc_guard.go).
func registerSharedPathPreflights(mux *http.ServeMux, routeList []any, pathRouteCount map[string]int) {
	StackGuard()
	byPath := map[string][]SkyRoute{}
	var order []string
	for _, r := range routeList {
		rt, ok := r.(SkyRoute)
		if !ok || rt.StaticDir != "" || pathRouteCount[muxPathKey(rt.Path)] < 2 {
			continue
		}
		key := muxPathKey(rt.Path)
		if _, seen := byPath[key]; !seen {
			order = append(order, key)
		}
		byPath[key] = append(byPath[key], rt)
	}
	for _, key := range order {
		routes := byPath[key]
		path := routes[0].Path
		takesOptions := false
		for _, rt := range routes {
			m := strings.ToUpper(rt.Method)
			if m == "" || m == "*" || m == http.MethodOptions {
				takesOptions = true
			}
		}
		if takesOptions {
			continue
		}
		translated, paramNames := colonToMuxPattern(path)
		allowSet := map[string]bool{http.MethodOptions: true}
		for _, rt := range routes {
			m := strings.ToUpper(rt.Method)
			allowSet[m] = true
			if m == http.MethodGet {
				allowSet[http.MethodHead] = true
			}
		}
		allow := make([]string, 0, len(allowSet))
		for m := range allowSet {
			allow = append(allow, m)
		}
		sort.Strings(allow)
		mux.HandleFunc(http.MethodOptions+" "+translated, func(w http.ResponseWriter, req *http.Request) {
			want := strings.ToUpper(strings.TrimSpace(req.Header.Get("Access-Control-Request-Method")))
			if want == http.MethodHead {
				want = http.MethodGet
			}
			for _, rt := range routes {
				if want != "" && strings.ToUpper(rt.Method) == want && !rt.Rpc {
					// The OPTIONS entry carries the first route's wildcard
					// names. A route that names its segments differently
					// reads them under its own names.
					_, own := colonToMuxPattern(rt.Path)
					for i, name := range own {
						if i < len(paramNames) && name != paramNames[i] {
							req.SetPathValue(name, req.PathValue(paramNames[i]))
						}
					}
					dispatchSkyHandlerAdmitted(w, req, rt.Handler, own, nil, routeRef{method: rt.Method, pattern: rt.Path, kind: kindServer})
					return
				}
			}
			w.Header().Set("Allow", strings.Join(allow, ", "))
			http.Error(w, "Method Not Allowed", http.StatusMethodNotAllowed)
		})
	}
}

// rpcRefusesHeaderSessions reports why a route set with a Server.rpc route
// cannot run under the header session transport, or nil. Since v0.33.0 the
// transport is set in code only (SKY_LIVE_SESSION_TRANSPORT is ignored), so
// only a code-set value (a Sky.Config value, a seeded one) reaches here.
func rpcRefusesHeaderSessions(routes []any) error {
	if resolveSessionTransport("") != sessionTransportHeader {
		return nil
	}
	for _, r := range routes {
		if sr, ok := r.(SkyRoute); ok && sr.Rpc {
			return fmt.Errorf("the header session transport is set, but this server has "+
				"Server.rpc routes (%s %s; a Sky.Spa backend has one per Msg). They authenticate "+
				"with the sky_sid session cookie, and the header session transport is Sky.Live "+
				"only. Remove the header transport for this server, or build the app for "+
				"--target web (Sky.Live)", sr.Method, sr.Path)
		}
	}
	return nil
}

// Server_listen builds the Task; the returned thunk binds and serves. Nothing
// happens at the call: `Task.spawn (Server.listen port routes)` must reach the
// spawn (see server_listen_deferred_test.go). The routes are captured now.
func Server_listen(port any, routes any) any {
	return func() any {
		return serverListenRun(port, routes)
	}
}

func serverListenRun(port any, routes any) any {
	StackGuard()
	p := AsInt(port)
	// The header session transport is Sky.Live's (live_session_header.go). A
	// Server.rpc route (every Sky.Spa `/_rpc/<Msg>`, and `/_sky/sub`)
	// authenticates with the session COOKIE, so the header transport set for
	// a Sky.Spa backend would give a
	// server whose every RPC is anonymous in a cookie-less host. Refuse to
	// start, and say why, rather than serve that.
	if err := rpcRefusesHeaderSessions(AsList(routes)); err != nil {
		fmt.Fprintln(os.Stderr, "[sky.http] "+err.Error())
		return Err[any, any](ErrInvalidInput(err.Error()))
	}
	mux, rootFiles := serverRouteMux(AsList(routes))

	// Bind FIRST, before anything process-wide is touched. A port already in
	// use is then reported before the console mounts or the app announces
	// itself, and it is the Task's Err: a program that runs two servers
	// (`Task.spawn (Server.listen 9001 adminRoutes)`) handles it like any
	// other failure, and `main = Server.listen …` still exits 1 through the
	// entry's Err path. Port 0 asks the kernel for a free port.
	bindHost, _ := resolveBindHost()
	if err := refuseTestModePublicBind(bindHost); err != nil {
		fmt.Fprintln(os.Stderr, "[sky.http] "+err.Error())
		return Err[any, any](ErrInvalidInput("Server.listen did not start: " + err.Error()))
	}
	ln, lerr := net.Listen("tcp", joinBindAddr(bindHost, p))
	if lerr != nil {
		if isAddrInUse(lerr) {
			reportPortInUse(p, "pass a different port to Server.listen")
			return Err[any, any](ErrUnavailable(fmt.Sprintf(
				"Server.listen did not start: port %d is already in use", p)))
		}
		return Err[any, any](ErrUnavailable("Server.listen did not start: " + lerr.Error()))
	}
	recordServingBind(bindHost) // console / metrics gate (consoleMustGate)
	// Every way out closes the listener, a panic below included: a port that
	// is bound but never served would hang its clients instead of refusing
	// them. (srv.Serve closes it too, and a second Close is harmless.)
	defer func() { _ = ln.Close() }()
	if tcp, ok := ln.Addr().(*net.TCPAddr); ok {
		p = tcp.Port
	}

	// v0.16.1 PR7 — seed SKY_PARENT_URL so the inline console_app's
	// init_ reads OUR OWN listener's loopback when it builds the
	// initial Model. Mirror of the liveAppRun setup; see that path's
	// comment for the full rationale. Same safety: StartPushExporter
	// needs BOTH SKY_PARENT_URL + SKY_LIVE_NAMESPACE — we only seed
	// the URL, so push-export stays inactive for standalone apps.
	// Into the program's own table (procenv): a child process must not
	// inherit this process's loopback as its parent URL (v0.27.7).
	if procenv.Getenv("SKY_PARENT_URL") == "" {
		procenv.Set("SKY_PARENT_URL", fmt.Sprintf("http://127.0.0.1:%d", p), procenv.Runtime)
	}
	// The inline Sky Console is ONE per process (console.go). Each
	// Server.listen is its own owner: the first listener in the process
	// mounts the console, a second one serves none, and the console is
	// released when its owner stops. Before v0.28.0 every Server.listen
	// shared one owner token, so a second listener took itself for the
	// owner, mounted the console sub-app again and panicked ("sub-app
	// already mounted at /_sky/console"): the second server never bound
	// and its Task never ended. Must run BEFORE MountObservabilityEndpoints
	// so the legacy console HTML root there defers to the inline one.
	owner := new(serverListenOwner)
	defer releaseConsole(owner)
	mountEmbeddedConsoleFor(mux, owner, nil)
	MountObservabilityEndpoints(mux)
	// v0.16.1 PR 2 — boot-time mount-precedence invariant. When the
	// user EXPLICITLY asked for a console (SKY_CONSOLE_AUTH=token|app,
	// not a sub-app, SKY_CONSOLE_EMBED not off) but neither the
	// inline nor the legacy mount actually claimed /_sky/console, the
	// server does not start. It is the Task's Err, as every other
	// refusal to start is (the entry's Err path exits 1).
	if err := consoleInvariantError(); err != nil {
		fmt.Fprintf(os.Stderr, "[sky.console] FATAL: %v\n", err)
		return Err[any, any](ErrInvalidInput(err.Error()))
	}
	// An AI variable whose value does not parse refuses the start
	// (ai_startup.go): the Task's Err is the typed InvalidSetting failure.
	if err := aiStartupSettingsError(); err != nil {
		fmt.Fprintln(os.Stderr, aiStartupRefusal(err))
		return aiTaskErr(err)
	}
	// If THIS process is a sub-app (SKY_PARENT_URL + SKY_LIVE_NAMESPACE
	// set), start the push-exporter so Log.* / metric / span writes
	// flow back to the parent. No-op for standalone runs.
	StartPushExporter()
	// Production-mode gate — single source of truth in
	// `productionFromEnv`: any ENV / SKY_ENV value EXCEPT
	// {"dev", "development", "local"} gates. Unset → open.
	SetProductionMode(productionFromEnv())
	// The full production check again, now under the real [env] prefix:
	// test seams and short shared secrets stop the start (prod_refusals.go).
	RefuseProductionMisconfig()

	// Step 7 — OTel tracer init. Same shape as Sky.Live; non-fatal
	// on failure (logs + continues with noop tracer).
	if err := InitTracingFromEnv(); err != nil {
		fmt.Fprintf(os.Stderr, "[sky.http] OTel init failed (continuing without trace export): %v\n", err)
	}

	// The handler chain (Host guard, observability, CSRF, RPC dedupe, the
	// asset guard, the mux) is built by serverListenerHandler so a test can
	// drive the same handler the listener serves.
	listenerHandler := serverListenerHandler(mux, rootFiles, bindHost)

	timeouts := resolveServerTimeouts(AppSecurityConfig())
	srv := &http.Server{
		// bindAddr → 127.0.0.1:port in dev, :port (all interfaces) in
		// prod, SKY_HOST:port when set. Shared with Sky.Live so the two
		// listeners cannot drift. See resolveBindHost (live.go).
		Addr:    joinBindAddr(bindHost, p),
		Handler: listenerHandler,
		// App.withServerTimeouts (code) > default; the SKY_HTTP_*_TIMEOUT
		// env may only shorten them (server_timeouts.go).
		ReadHeaderTimeout: timeouts.readHeader,
		ReadTimeout:       timeouts.read,
		WriteTimeout:      timeouts.write,
		IdleTimeout:       timeouts.idle,
		MaxHeaderBytes:    serverMaxHeaderBytes,
	}
	// Under `--embed` the supervisor in pg_embed.go owns the shutdown
	// SEQUENCE, because the embedded database must be stopped strictly after
	// the app has stopped accepting and drained. Handing it the listener is
	// what makes its first phase real; it is a no-op registration when no
	// cluster is being supervised. Scoped: a server that has stopped is
	// taken off the list.
	unregisterStopper := registerAcceptStopperScoped("http.Server", func() { _ = srv.Close() })
	defer unregisterStopper()
	if serverListenStartedHook != nil {
		serverListenStartedHook(srv)
	}
	// v0.16.0: inline console runs in-process — no children to
	// signal. Still install a SIGINT/SIGTERM/SIGHUP handler so the
	// server closes gracefully (drains in-flight requests) rather
	// than dropping connections.
	// The drain below ends the children, so this handler owns the
	// termination sequence while it is installed (child_signal.go).
	releaseSignals := acquireSignalOwner()
	srvSigCh := make(chan os.Signal, 2)
	signal.Notify(srvSigCh, syscall.SIGINT, syscall.SIGTERM, syscall.SIGHUP)
	go func() {
		defer recoverGoroutineExit("Server.listen signal handler", 2)
		if _, ok := <-srvSigCh; !ok {
			return
		}
		// v0.16.1: drain HubExporter (and any other shutdown
		// hook) BEFORE srv.Close so pending telemetry pushes
		// reach the hub within Cloud Run / k8s grace windows.
		// 8 s budget matches Sky.Live's signal handler. The
		// release phase that follows the drain closes whatever
		// registered a resource closer (a mounted sub-app's
		// session store, on this shape).
		drainAndRelease(8*time.Second, func() { _ = srv.Close() })
	}()
	// The listener is bound, so the "listening" line is true when printed: a
	// supervisor, `sky run` and every test that waits for that line connect
	// as soon as they read it (v0.28.0, the `ai-device-partition` gate after
	// a rebuild: connection refused).
	fmt.Printf("Sky server listening on http://localhost:%d\n", p)
	printStartupReport(p) // see startup_report.go — added under, never in place of
	err := srv.Serve(ln)
	signal.Stop(srvSigCh)
	close(srvSigCh)
	releaseSignals()
	// If the listener closed because the embedded-PostgreSQL supervisor is
	// mid-shutdown, returning here would let main exit and take the database
	// down with a kill instead of a clean stop. It exits the process itself
	// once PostgreSQL is down.
	BlockIfEmbeddedShuttingDown()
	if err != nil && err != http.ErrServerClosed {
		return Err[any, any](ErrFfi(err.Error()))
	}
	return Ok[any, any](struct{}{})
}

// serverListenOwner is a Server.listen's console owner token (console.go):
// one per call. It has a field so that two tokens never share an address.
type serverListenOwner struct{ _ byte }

// serverListenStartedHook, when set, sees each Server.listen's *http.Server
// just before it serves, so a test can stop the server it started
// (Server.listen has no stop of its own). Nil outside tests.
var serverListenStartedHook func(srv *http.Server)

// Server_api registers an API route — a REST / machine-to-machine
// endpoint (server-to-server calls, webhooks) that authenticates via
// Bearer token or HMAC, NOT the browser session cookie. API routes
// bypass CSRF protection: the double-submit CSRF guard is a
// browser-form-forgery defence for cookie-authed requests, and an
// API client neither has nor needs a CSRF token. Mirrors Sky.Live's
// Live.api so the "API endpoint" category is consistent across both
// server kinds.
//
// `spec` is "METHOD /path" (e.g. "POST /v1/generate"); an omitted
// method matches any verb. The CSRF exemption is keyed by the same
// METHOD + path: `Server.api "GET /report"` does not exempt a
// `POST /report` form route. A method-less spec exempts every method.
//
// A route that authenticates with the browser's session COOKIE is not
// an API route: use `Server.rpc` (rpc_guard.go), which keeps the CSRF
// exemption but checks the request's origin and content type instead.
func Server_api(spec any, handler any) any {
	s := fmt.Sprintf("%v", stackShallow(spec))
	method, pattern := "", s
	if idx := strings.Index(s, " "); idx > 0 {
		method = strings.ToUpper(strings.TrimSpace(s[:idx]))
		pattern = strings.TrimSpace(s[idx+1:])
	}
	WithoutCsrfMethod(method, pattern)
	return SkyRoute{Method: method, Path: pattern, Handler: handler, Api: true}
}

// Middleware.withCsrf : Handler -> Handler
//
// task #663 — CSRF protection via the double-submit cookie pattern.
// See sky-stdlib/Sky/Http/Middleware.sky's `withCsrf` docstring for
// the full contract.  Defaults (cookie name `__Host-sky_csrf`,
// header `X-Csrf-Token`, form field `_csrf`) are baked in; a future
// config-record overload can ship if real apps demand it.
//
// Token gen: 32 bytes from crypto/rand → base64-URL (no padding).
// Token compare: subtle.ConstantTimeCompare (no timing leak).
// Cookie attrs: Path=/; Secure; SameSite=Lax — unconditional, because
// the `__Host-` name prefix mandates Secure (RFC 6265bis §4.1.3.2) and a
// client rejects the cookie without it, in dev as well as production.
// (`securifyCookieAttrs` only ever APPENDS Secure, never strips it, so
// the literal in the attrs below stands on its own either way.)
func Middleware_withCsrf(handler any) any {
	const (
		csrfCookie    = "__Host-sky_csrf"
		csrfHeader    = "X-Csrf-Token"
		csrfFormField = "_csrf"
	)
	return func(req any) any {
		build := innerTaskFor(handler, req)
		return func() any {
			StackGuard()

			r, ok := asSkyRequest(req)
			if !ok {
				// Non-request shape: defer to handler.
				task := build()
				return any(anyTaskInvoke(task))
			}
			method := strings.ToUpper(r.Method)
			isSafe := method == "GET" || method == "HEAD" || method == "OPTIONS"

			if isSafe {
				// Safe method — pass through; ensure cookie is set
				// if not already present so the next unsafe request
				// can supply the matching token.
				task := build()
				var resp any = anyTaskInvoke(task)
				if _, hasCookie := r.Cookies[csrfCookie]; !hasCookie {
					b := make([]byte, 32)
					if _, err := cryptorand.Read(b); err == nil {
						token := base64.RawURLEncoding.EncodeToString(b)
						// anyTaskInvoke returns the handler's payload —
						// commonly Ok[any, any](SkyResponse{...}). Unwrap
						// the SkyResponse so the Set-Cookie header lands
						// on the response struct, then re-wrap.
						// `__Host-` mandates Secure (RFC 6265bis
						// §4.1.3.2) — not env-conditional.
						cookieHeader := fmt.Sprintf("%s=%s; %s",
							csrfCookie, token, "Path=/; Secure; SameSite=Lax")
						// Unwrap via asSkyResponse, NOT a raw
						// `.(SkyResponse)` assertion: a handler whose
						// return type is the typed Sky record
						// (`Sky_Http_Server_Response_R`) failed that
						// assertion and fell through to
						// `setCookieHeader(resp, …)` — whose argument
						// was the Ok WRAPPER, which asSkyResponse
						// rejects, so the CSRF cookie was dropped
						// entirely and every later POST 403'd.
						if okResult, isResult := resp.(SkyResult[any, any]); isResult && okResult.Tag == 0 {
							if sr, isResp := asSkyResponse(okResult.OkValue); isResp {
								return Ok[any, any](any(addSetCookie(sr, cookieHeader)))
							}
						}
						// Fallback for handlers that return a bare
						// response rather than Ok-wrapped.
						if sr, isResp := asSkyResponse(resp); isResp {
							resp = addSetCookie(sr, cookieHeader)
						}
					}
				}
				return resp
			}

			// Unsafe method — validate.
			cookieToken, hasCookie := r.Cookies[csrfCookie]
			if !hasCookie || cookieToken == "" {
				return Ok[any, any](SkyResponse{
					Status:  403,
					Body:    "CSRF protection: missing token cookie. Submit the form after first loading a safe (GET) page.",
					Headers: map[string]string{"Content-Type": "text/plain"},
				})
			}
			// Header takes precedence over form field.
			var providedToken string
			if v, ok := requestHeaderLookup(r.Headers, csrfHeader); ok && AsString(v) != "" {
				providedToken = AsString(v)
			} else if r.Form != nil {
				if v, ok := r.Form[csrfFormField]; ok {
					providedToken = v
				}
			}
			if providedToken == "" {
				return Ok[any, any](SkyResponse{
					Status:  403,
					Body:    "CSRF protection: missing token in request. Include the token via X-Csrf-Token header or _csrf form field.",
					Headers: map[string]string{"Content-Type": "text/plain"},
				})
			}
			if subtle.ConstantTimeCompare([]byte(cookieToken), []byte(providedToken)) != 1 {
				return Ok[any, any](SkyResponse{
					Status:  403,
					Body:    "CSRF protection: token mismatch. Re-load the form and re-submit.",
					Headers: map[string]string{"Content-Type": "text/plain"},
				})
			}
			// Validated — defer to handler.
			task := build()
			return any(anyTaskInvoke(task))
		}
	}
}

// Server.withCookie — flexible arity so Sky can pipe either a pre-built
// cookie object or a name/value/attrs triple straight into a response.
// Forms:
//
//	withCookie(Cookie, Response) -> Response
//	withCookie(name, value, Response) -> Response      (no extra attrs)
//	withCookie(name, value, attrs, Response) -> Response
func Server_withCookie(args ...any) any {
	switch len(args) {
	case 2:
		cookie, resp := args[0], args[1]
		// v0.15.44: bridge typed Sky_Http_Server_Response_R.
		r, ok := asSkyResponse(resp)
		if !ok {
			return resp
		}
		c, cok := cookie.(SkyCookie)
		if !cok {
			return resp
		}
		if rule := cookieRuleBroken(c.Name, c.Value); rule != "" {
			return invalidCookieResponse(c.Name, rule)
		}
		return addSetCookie(r, fmt.Sprintf("%s=%s; %s", c.Name, c.Value,
			securifyCookieAttrs("Path=/; HttpOnly; SameSite=Lax")))
	case 3:
		name, value, resp := args[0], args[1], args[2]
		return setCookieHeader(resp, fmt.Sprintf("%v", stackShallow(name)), fmt.Sprintf("%v", stackShallow(value)), "Path=/; HttpOnly; SameSite=Lax")
	case 4:
		name, value, attrs, resp := args[0], args[1], args[2], args[3]
		return setCookieHeader(resp, fmt.Sprintf("%v", stackShallow(name)), fmt.Sprintf("%v", stackShallow(value)), fmt.Sprintf("%v", stackShallow(attrs)))
	default:
		return nil
	}
}

func setCookieHeader(resp any, name, value, attrs string) any {
	r, ok := asSkyResponse(resp)
	if !ok {
		return resp
	}
	// The name and value rules (response_cookies.go). The attributes are the
	// caller's own text and must not start a second line.
	if rule := cookieRuleBroken(name, value); rule != "" {
		return invalidCookieResponse(name, rule)
	}
	if strings.ContainsAny(attrs, "\r\n") {
		return invalidCookieResponse(name, "the attributes hold a line break")
	}
	return addSetCookie(r, fmt.Sprintf("%s=%s; %s", name, value, securifyCookieAttrs(attrs)))
}

// Server.csrfIssue : SkyResponse -> ( String, SkyResponse )
// Generates a fresh token and attaches it as a Set-Cookie header on
// the response. Returns the token + updated response as a Sky tuple
// so the caller can embed the token in their HTML form.
func Server_csrfIssue(resp any) any {
	r, ok := asSkyResponse(resp)
	if !ok {
		// Honour the contract even when the wrong shape comes in;
		// the caller's pattern-match will catch the (empty, resp)
		// pair if the response wasn't a SkyResponse.
		return SkyTuple2{V0: "", V1: resp}
	}
	token := generateCsrfToken()
	r = addSetCookie(r, fmt.Sprintf(
		"%s=%s; %s", csrfCookieName, token,
		securifyCookieAttrs("Path=/; HttpOnly; SameSite=Strict")))
	return SkyTuple2{V0: token, V1: r}
}

// serverListenerHandler builds the handler the Sky.Http.Server listener
// serves, from the outside in: the loopback Host guard (host_guard.go — anti
// DNS rebinding, applied only when bindHost is loopback), observability, CSRF,
// the RPC dedupe layer, the asset guard and the mux.
//
// Observability is OUTSIDE CSRF so CSRF rejections still get metered as 403 —
// that surfaces attacks and misconfigurations in dashboards. The RPC dedupe
// layer sits INSIDE CSRF so a rejected request is never cached; it answers a
// retried auto-split RPC id from its first run. The Host guard is outermost,
// so a request with a foreign Host reaches no route at all — the dev console
// included.
func serverListenerHandler(mux *http.ServeMux, rootFiles http.Handler, bindHost string) http.Handler {
	csrfed := csrfMiddlewareWithPages(spaRpcDedupeMiddleware(skyAssetGuard(mux, rootFiles)), spaPagesOf(mux))
	return hostGuardMiddleware(bindHost, securityHeadersMiddleware(ObservabilityMiddleware(csrfed)))
}
