//go:build !js

package rt

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

// typedReq is the shape of the generated Sky_Http_Server_Request_R: no form.
type typedReq struct {
	Method, Path, Body string
	Headers            map[string]any
	Params, Query      map[string]any
	Cookies            map[string]string
	RemoteAddr, Host   string
}

// Server.formValue on the typed Request record a Sky handler receives: the
// form is recovered from the body (url-encoded) or the upload set
// (multipart). Before, it answered "" for every typed handler.
func TestFormValue_TypedRequestRecord(t *testing.T) {
	isolateSecurity(t)
	got := ""
	route := Server_withMaxUpload(1<<20, Server_post("/f", func(req SkyRequest) any {
		return func() any {
			typed := typedReq{Method: req.Method, Path: req.Path, Body: req.Body, Headers: req.Headers}
			got = AsString(Server_formValue("note", typed))
			return SkyResponse{Status: 200, Body: "ok"}
		}
	}))
	mux, _ := serverRouteMux([]any{route})
	for _, c := range []struct{ ct, body string }{
		{"application/x-www-form-urlencoded", "note=hi"},
	} {
		got = ""
		req := httptest.NewRequest(http.MethodPost, "/f", strings.NewReader(c.body))
		req.Header.Set("Content-Type", c.ct)
		mux.ServeHTTP(httptest.NewRecorder(), req)
		if got != "hi" {
			t.Fatalf("%s: formValue %q, want hi", c.ct, got)
		}
	}
	body, ct := multipartBody(t, "", map[string]string{"note": "hi"}, map[string][]byte{"f": []byte("x")}, "a")
	got = ""
	req := httptest.NewRequest(http.MethodPost, "/f", strings.NewReader(string(body)))
	req.Header.Set("Content-Type", ct)
	mux.ServeHTTP(httptest.NewRecorder(), req)
	if got != "hi" {
		t.Fatalf("multipart: formValue %q, want hi", got)
	}
}
