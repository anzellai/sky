//go:build !js

package rt

// live_api_security_test.go — the Sky.Live side of two v0.33.0 security
// helpers: Server.clearLiveSession / Live.sessionCookieNames for an app named
// with App.withName, and the cross-site cookie POST opt-out of an App.api
// route (App.crossSitePost).

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestClearLiveSession_NamedAppCookies(t *testing.T) {
	release, err := claimLiveNamespace("shop")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(release)
	resp := Server_clearLiveSession(SkyResponse{Status: 200}).(SkyResponse)
	joined := strings.Join(resp.Cookies, "\n")
	for _, want := range []string{
		"sky_sid=; Path=/; Max-Age=0",
		"sky_sid_shop=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax",
		"__Host-sky_sid_shop=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax; Secure",
	} {
		if !strings.Contains(joined, want) {
			t.Fatalf("clearLiveSession does not expire %q:\n%s", want, joined)
		}
	}
	names := map[string]bool{}
	for _, n := range asList(Live_sessionCookieNames(struct{}{})) {
		names[AsString(n)] = true
	}
	for _, want := range []string{"sky_sid", "__Host-sky_sid", "sky_sid_shop", "__Host-sky_sid_shop"} {
		if !names[want] {
			t.Fatalf("Live.sessionCookieNames lacks %q: %v", want, names)
		}
	}
}

func liveApiCrossSitePost(t *testing.T, ar apiRoute) (int, int) {
	t.Helper()
	ran := 0
	ar.handler = func(req SkyRequest) any {
		return func() any {
			ran++
			return Ok[any, any](SkyResponse{Status: 200, Body: "ran", ContentType: "text/plain"})
		}
	}
	req := httptest.NewRequest(http.MethodPost, "http://app.example"+ar.pattern, strings.NewReader(`{}`))
	req.Header.Set("Content-Type", "text/plain")
	req.Header.Set("Cookie", "session=abc")
	req.Header.Set("Origin", "https://idp.example")
	req.Header.Set("Sec-Fetch-Site", "cross-site")
	rec := httptest.NewRecorder()
	(&liveApp{}).serveAPI(ar, nil, rec, req)
	return rec.Code, ran
}

func TestLiveApi_CrossSitePostOptOut(t *testing.T) {
	plain := Live_api("POST /lv/api/plain", nil).(apiRoute)
	if code, ran := liveApiCrossSitePost(t, plain); code != http.StatusForbidden || ran != 0 {
		t.Fatalf("cross-site cookie POST to an App.api route: status=%d ran=%d, want 403 and no run", code, ran)
	}
	open := Std_App_liveCrossSitePost(Live_api("POST /lv/api/open", nil)).(apiRoute)
	if code, ran := liveApiCrossSitePost(t, open); code != http.StatusOK || ran != 1 {
		t.Fatalf("App.crossSitePost route: status=%d ran=%d, want 200 and one run", code, ran)
	}
}
