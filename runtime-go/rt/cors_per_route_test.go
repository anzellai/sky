//go:build !js

package rt

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

// v0.32.6: the origins a Middleware.withCors list names pass the API origin
// check only on the route that list wraps. Before the fix they were recorded
// process-wide, so an origin allowed on route A also drove a cookie-carrying
// POST on route B.

func corsPerRouteServer(t *testing.T) (http.Handler, *int, *int) {
	t.Helper()
	resetCsrf(t)
	withTestAppSecurity(t, AppSecurity{})
	hitsA, hitsB := new(int), new(int)
	handlerOf := func(hits *int) any {
		return func(req any) any {
			return func() any {
				*hits++
				return SkyResponse{Status: 200, Body: "ran", ContentType: "text/plain"}
			}
		}
	}
	routeA := Server_api("POST /cors/a", Middleware_withCors([]any{"https://partner-a.example"}, handlerOf(hitsA)))
	// withCors nested inside another runtime middleware still counts.
	routeN := Server_api("POST /cors/nested", Middleware_withLogging(Middleware_withCors([]any{"https://partner-a.example"}, handlerOf(hitsA))))
	routeB := Server_api("POST /cors/b", handlerOf(hitsB))
	// A route whose withCors lists another origin.
	routeC := Server_api("POST /cors/c", Middleware_withCors([]any{"https://partner-c.example"}, handlerOf(hitsB)))
	mux, root := serverRouteMux([]any{routeA, routeN, routeB, routeC})
	return serverListenerHandler(mux, root, "0.0.0.0"), hitsA, hitsB
}

func corsCookiePost(h http.Handler, path, origin string) *httptest.ResponseRecorder {
	req := httptest.NewRequest(http.MethodPost, "http://app.example"+path, strings.NewReader(`{}`))
	req.Header.Set("Content-Type", "text/plain")
	req.Header.Set("Cookie", "session=abc")
	req.Header.Set("Origin", origin)
	req.Header.Set("Sec-Fetch-Site", "cross-site")
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	return rec
}

func TestWithCorsOriginsArePerRoute(t *testing.T) {
	h, hitsA, hitsB := corsPerRouteServer(t)

	if rec := corsCookiePost(h, "/cors/a", "https://partner-a.example"); rec.Code != 200 || *hitsA != 1 {
		t.Fatalf("route A lists the origin: status=%d body=%q runs=%d, want 200 and one run", rec.Code, rec.Body.String(), *hitsA)
	}
	if rec := corsCookiePost(h, "/cors/nested", "https://partner-a.example"); rec.Code != 200 || *hitsA != 2 {
		t.Fatalf("withCors inside withLogging lists the origin: status=%d body=%q, want 200", rec.Code, rec.Body.String())
	}
	rec := corsCookiePost(h, "/cors/b", "https://partner-a.example")
	if rec.Code != http.StatusForbidden || *hitsB != 0 {
		t.Fatalf("route B has no withCors: an origin allowed on route A got status=%d and %d runs, want 403 and no run", rec.Code, *hitsB)
	}
	if !strings.Contains(rec.Body.String(), "api_origin") {
		t.Fatalf("the refusal must name the rule, got %q", rec.Body.String())
	}
	if rec := corsCookiePost(h, "/cors/c", "https://partner-a.example"); rec.Code != http.StatusForbidden || *hitsB != 0 {
		t.Fatalf("route C lists another origin: status=%d runs=%d, want 403 and no run", rec.Code, *hitsB)
	}
	if rec := corsCookiePost(h, "/cors/c", "https://partner-c.example"); rec.Code != 200 || *hitsB != 1 {
		t.Fatalf("route C lists partner-c: status=%d, want 200", rec.Code)
	}
	// A forged hold header from the client changes nothing.
	req := httptest.NewRequest(http.MethodPost, "http://app.example/cors/b", strings.NewReader(`{}`))
	req.Header.Set("Content-Type", "text/plain")
	req.Header.Set("Cookie", "session=abc")
	req.Header.Set("Origin", "https://partner-a.example")
	req.Header.Set("Sec-Fetch-Site", "cross-site")
	req.Header.Set(corsHoldHeader, "forged")
	rec = httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	if rec.Code != http.StatusForbidden || *hitsB != 1 {
		t.Fatalf("a forged hold header: status=%d, want 403", rec.Code)
	}
}

func TestWithCorsOriginsArePerRouteOnLiveApi(t *testing.T) {
	withTestAppSecurity(t, AppSecurity{})
	app := newMirrorTestApp()
	ranA, ranB := 0, 0
	inner := func(n *int) any {
		return func(req any) any {
			return func() any { *n++; return Ok[any, any](SkyResponse{Status: 200, Body: "ok"}) }
		}
	}
	arA := apiRoute{method: "POST", pattern: "/cors/live/a", handler: Middleware_withCors([]any{"https://partner-live.example"}, inner(&ranA))}
	arB := apiRoute{method: "POST", pattern: "/cors/live/b", handler: inner(&ranB)}
	post := func(ar apiRoute) *httptest.ResponseRecorder {
		req := httptest.NewRequest(http.MethodPost, "http://app.example"+ar.pattern, strings.NewReader("x"))
		req.Header.Set("Cookie", "session=abc")
		req.Header.Set("Origin", "https://partner-live.example")
		req.Header.Set("Sec-Fetch-Site", "cross-site")
		rec := httptest.NewRecorder()
		app.serveAPI(ar, nil, rec, req)
		return rec
	}
	if rec := post(arA); rec.Code != 200 || ranA != 1 {
		t.Fatalf("Live api route A: status=%d body=%q, want 200", rec.Code, rec.Body.String())
	}
	if rec := post(arB); rec.Code != http.StatusForbidden || ranB != 0 {
		t.Fatalf("Live api route B: status=%d ran=%d, want 403 and no run", rec.Code, ranB)
	}
}
