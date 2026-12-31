//go:build !js

package rt

// Strict mode (#552, v0.35.8): App.withOriginsOnly / Live.withOriginsOnly /
// Server.withOriginsOnly or SKY_HTTP_EGRESS=origins refuses every request a
// program builds that is not built with Http.atOrigin. The stdlib's own calls
// and the runtime's own clients pass, and the environment cannot turn it off.

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/coder/websocket"
)

// strictOn installs App.withOriginsOnly for the test and restores the old
// settings at the end.
func strictOn(t *testing.T) {
	t.Helper()
	saved := AppSecurityConfig()
	t.Cleanup(func() { setAppSecurity(saved) })
	setAppSecurity(AppSecurity{})
	if r, _ := Std_App_installSecurity(secPairs("originsOnly", "on")).(func() any)().(SkyResult[any, any]); r.Tag != 0 {
		t.Fatalf("install originsOnly: %v", r.ErrValue)
	}
	if !AppSecurityConfig().OriginsOnly {
		t.Fatalf("the setting was not stored: %+v", AppSecurityConfig())
	}
}

func strictRefusal(t *testing.T, what string, r SkyResult[any, any]) {
	t.Helper()
	egressRefusal(t, what, r)
	if msg := extractErrMsg(r); !strings.Contains(msg, "App.withOriginsOnly") {
		t.Fatalf("%s: the refusal does not name the builder: %s", what, msg)
	}
}

func TestOriginsOnlyRefusesAPlainRequest(t *testing.T) {
	t.Setenv("SKY_TEST_MODE", "")
	t.Setenv("SKY_HTTP_EGRESS", "")
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { w.Write([]byte("ok")) }))
	defer srv.Close()

	// Off by default: a plain request passes.
	saved := AppSecurityConfig()
	t.Cleanup(func() { setAppSecurity(saved) })
	setAppSecurity(AppSecurity{})
	if r := anyTaskInvoke(Http_request(egressRecord(srv.URL, nil))); r.Tag != 0 {
		t.Fatalf("a plain request was refused with strict mode off: %v", r.ErrValue)
	}

	strictOn(t)
	strictRefusal(t, "Http.request", anyTaskInvoke(Http_request(egressRecord(srv.URL, nil))))
	strictRefusal(t, "Http.get", anyTaskInvoke(Http_get(srv.URL)))
	strictRefusal(t, "Http.post", anyTaskInvoke(Http_post(srv.URL, "{}")))
	strictRefusal(t, "Http.Stream.open", anyTaskInvoke(HttpStream_open(egressRecord(srv.URL, nil))))
	strictRefusal(t, "WebSocket.connect", anyTaskInvoke(WebSocket_connect(strings.Replace(srv.URL, "http", "ws", 1))))
	if r := Http_getT(srv.URL)(); r.Tag == 0 || !strings.Contains(r.ErrValue, "App.withOriginsOnly") {
		t.Fatalf("typed Http.get was not refused: %+v", r)
	}
	// Under test mode a mock does not answer a plain request either.
	t.Setenv("SKY_TEST_MODE", "1")
	strictRefusal(t, "Http.request in test mode", anyTaskInvoke(Http_request(egressRecord(srv.URL, nil))))
	t.Setenv("SKY_TEST_MODE", "")

	// The transport backstop refuses a request a program's client sends
	// with no Http.atOrigin policy.
	req, _ := http.NewRequest("GET", srv.URL, nil)
	if _, err := skyHTTPClient().Do(req); err == nil || !strings.Contains(err.Error(), "App.withOriginsOnly") {
		t.Fatalf("the transport did not refuse a plain request: %v", err)
	}
}

func TestOriginsOnlyAllowsAtOriginAndStdlibCalls(t *testing.T) {
	t.Setenv("SKY_TEST_MODE", "")
	t.Setenv("SKY_HTTP_EGRESS", "")
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { w.Write([]byte("ok")) }))
	defer srv.Close()
	strictOn(t)

	o := parseOrigin(srv.URL)
	if r := anyTaskInvoke(Http_request(atRecord(o, "a", "b"))); r.Tag != 0 {
		t.Fatalf("an Http.atOrigin request was refused: %v", r.ErrValue)
	}
	if r := anyTaskInvoke(HttpStream_open(atRecord(o, "s"))); r.Tag != 0 {
		t.Fatalf("an Http.atOrigin stream was refused: %v", r.ErrValue)
	} else {
		_ = anyTaskInvoke(HttpStream_close(r.OkValue))
	}
	// The stdlib-only request path (Std.Ai.Provider, Std.Ai.Store,
	// Std.Ai.Cloud.Google, Std.App).
	if r := anyTaskInvoke(Egress_requestStdlib(egressRecord(srv.URL, nil))); r.Tag != 0 {
		t.Fatalf("Egress_requestStdlib was refused: %v", r.ErrValue)
	}
	// The runtime's own clients: artefact fetches, remote Std.Ai slots,
	// Std.Email's HTTP providers.
	for name, c := range map[string]*http.Client{
		"aiHTTPClient":    aiHTTPClient,
		"aiCallClient":    aiCallClient,
		"emailHTTPClient": emailHTTPClient(),
	} {
		resp, err := c.Get(srv.URL)
		if err != nil {
			t.Fatalf("%s was refused under strict mode: %v", name, err)
		}
		resp.Body.Close()
	}
}

// The environment turns strict mode on, and cannot turn the builder off.
func TestOriginsOnlyEnvOnlyTurnsItOn(t *testing.T) {
	t.Setenv("SKY_TEST_MODE", "")
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { w.Write([]byte("ok")) }))
	defer srv.Close()
	saved := AppSecurityConfig()
	t.Cleanup(func() { setAppSecurity(saved) })
	setAppSecurity(AppSecurity{})

	for _, v := range []string{"origins", "ORIGINS", " origins ", "public,origins", "origins public"} {
		t.Setenv("SKY_HTTP_EGRESS", v)
		egressRefusal(t, "SKY_HTTP_EGRESS="+v, anyTaskInvoke(Http_request(egressRecord(srv.URL, nil))))
	}
	// "origins" alone does not turn the public-only check on: an
	// Http.atOrigin request to a loopback service passes.
	t.Setenv("SKY_HTTP_EGRESS", "origins")
	if r := anyTaskInvoke(Http_request(atRecord(parseOrigin(srv.URL)))); r.Tag != 0 {
		t.Fatalf("SKY_HTTP_EGRESS=origins refused an Http.atOrigin loopback request: %v", r.ErrValue)
	}
	// "public,origins" turns both on.
	t.Setenv("SKY_HTTP_EGRESS", "public,origins")
	egressRefusal(t, "public,origins loopback", anyTaskInvoke(Http_request(atRecord(parseOrigin(srv.URL)))))

	// The builder stays on whatever the env says.
	strictOn(t)
	for _, v := range []string{"", "default", "public", "off", "none"} {
		t.Setenv("SKY_HTTP_EGRESS", v)
		strictRefusal(t, "App.withOriginsOnly with SKY_HTTP_EGRESS="+v, anyTaskInvoke(Http_request(egressRecord(srv.URL, nil))))
	}

	// Live and Server install it the same way.
	t.Setenv("SKY_HTTP_EGRESS", "")
	setAppSecurity(AppSecurity{})
	if err := installLiveSecurity(Std_App_liveWithSecurity(secPairs("originsOnly", "on"), map[string]any{})); err != nil {
		t.Fatal(err)
	}
	strictRefusal(t, "Live.withOriginsOnly", anyTaskInvoke(Http_request(egressRecord(srv.URL, nil))))
	setAppSecurity(AppSecurity{})
	if r, _ := Std_Server_installSecurity(secPairs("originsOnly", "on")).(func() any)().(SkyResult[any, any]); r.Tag != 0 {
		t.Fatalf("Server install originsOnly: %v", r.ErrValue)
	}
	strictRefusal(t, "Server.withOriginsOnly", anyTaskInvoke(Http_request(egressRecord(srv.URL, nil))))
	if _, err := parseAppSecurity([]securityPair{{"originsOnly", "off"}}); err == nil || !strings.Contains(err.Error(), "withOriginsOnly") {
		t.Fatalf("originsOnly=off: got %v, want an error naming withOriginsOnly", err)
	}
}

// WebSocket.connectAtOrigin: the socket's URL comes from an Origin. It passes
// strict mode, and its origin is checked like an Http.atOrigin request.
func TestOriginsOnlyWebSocketAtOrigin(t *testing.T) {
	t.Setenv("SKY_TEST_MODE", "")
	t.Setenv("SKY_HTTP_EGRESS", "")
	wsURL := wsScriptServer(t, func(ctx context.Context, conn *websocket.Conn) { <-ctx.Done() })
	strictOn(t)
	o := parseOrigin("http" + strings.TrimPrefix(wsURL, "ws"))
	r := anyTaskInvoke(WebSocket_connectAtOrigin(o, []any{"ws"}))
	if r.Tag != 0 {
		t.Fatalf("WebSocket.connectAtOrigin was refused: %v", r.ErrValue)
	}
	_ = anyTaskInvoke(WebSocket_close(r.OkValue))
	cfg := map[string]any{"url": "ignored", "headers": []any{}, "timeout": 2000, "pingInterval": 0}
	r = anyTaskInvoke(WebSocket_connectAtOriginWith(o, []any{"ws"}, cfg))
	if r.Tag != 0 {
		t.Fatalf("WebSocket.connectAtOriginWith was refused: %v", r.ErrValue)
	}
	_ = anyTaskInvoke(WebSocket_close(r.OkValue))
	// A "." or ".." segment is refused, as for Http.atOrigin.
	egressRefusal(t, "connectAtOrigin ..", anyTaskInvoke(WebSocket_connectAtOrigin(o, []any{".."})))
	// An origin that is not valid is refused.
	egressRefusal(t, "connectAtOrigin bad origin", anyTaskInvoke(WebSocket_connectAtOrigin(parseOrigin("nope"), []any{"ws"})))
	// A routing header is refused.
	cfg["headers"] = []any{T2[any, any]{V0: "X-Forwarded-Host", V1: "other"}}
	egressRefusal(t, "connectAtOriginWith routing header", anyTaskInvoke(WebSocket_connectAtOriginWith(o, []any{"ws"}, cfg)))
}
