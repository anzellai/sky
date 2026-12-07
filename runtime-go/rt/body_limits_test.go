//go:build !js

package rt

import (
	"bytes"
	"fmt"
	"io"
	"mime/multipart"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"
)

// isolateSecurity gives a test empty process-wide and per-route security
// settings and puts the old ones back after it.
func isolateSecurity(t *testing.T) {
	t.Helper()
	prevApp := AppSecurityConfig()
	routeSecurityMu.Lock()
	prevRoutes := routeSecurity
	routeSecurity = map[string]RouteSecurity{}
	routeSecurityMu.Unlock()
	setAppSecurity(AppSecurity{})
	t.Cleanup(func() {
		setAppSecurity(prevApp)
		routeSecurityMu.Lock()
		routeSecurity = prevRoutes
		routeSecurityMu.Unlock()
	})
	t.Setenv("SKY_MAX_BODY_BYTES", "")
	t.Setenv("SKY_MAX_UPLOAD_BYTES", "")
}

// echoHandler answers the body length, the form field "note", and each
// upload as "field:size:pathHasClientName".
func echoHandler(seen *SkyRequest) func(SkyRequest) any {
	return func(req SkyRequest) any {
		return func() any {
			if seen != nil {
				*seen = req
			}
			var b strings.Builder
			fmt.Fprintf(&b, "body=%d note=%s", len(req.Body), req.Form["note"])
			for _, u := range AsList(Server_uploads(req)) {
				m := u.(map[string]any)
				fmt.Fprintf(&b, " up=%s:%d", m["field"], m["size"])
			}
			return SkyResponse{Status: 200, Body: b.String(), ContentType: "text/plain"}
		}
	}
}

func bodyPost(h http.Handler, target, ct string, body []byte, hdr map[string]string) *httptest.ResponseRecorder {
	req := httptest.NewRequest(http.MethodPost, target, bytes.NewReader(body))
	req.Header.Set("Content-Type", ct)
	for k, v := range hdr {
		req.Header.Set(k, v)
	}
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	return rec
}

func want413(t *testing.T, rec *httptest.ResponseRecorder, route, builder string) {
	t.Helper()
	if rec.Code != http.StatusRequestEntityTooLarge {
		t.Fatalf("status %d, want 413; body %q", rec.Code, truncateForMsg(rec.Body.String()))
	}
	if !strings.Contains(rec.Body.String(), route) || !strings.Contains(rec.Body.String(), builder) {
		t.Fatalf("the 413 must name the route %q and the builder %q: %q", route, builder, rec.Body.String())
	}
}

// App.api / Server.api: 1 MiB by default, before the handler runs.
func TestBodyLimit_ApiDefaultIsOneMiB(t *testing.T) {
	isolateSecurity(t)
	runs := 0
	route := Server_api("POST /api/import", func(req SkyRequest) any {
		return func() any { runs++; return SkyResponse{Status: 200, Body: "ok"} }
	})
	mux, _ := serverRouteMux([]any{route})
	if rec := bodyPost(mux, "/api/import", "application/json", make([]byte, 1<<20), nil); rec.Code != 200 {
		t.Fatalf("1 MiB: status %d", rec.Code)
	}
	rec := bodyPost(mux, "/api/import", "application/json", make([]byte, 1<<20+1), nil)
	want413(t, rec, "POST /api/import", "App.withMaxBody")
	if runs != 1 {
		t.Fatalf("the handler ran %d times, want 1 (never for the refused body)", runs)
	}
	// App.withMaxBody raises it.
	setAppSecurity(AppSecurity{MaxBody: 2 << 20, MaxBodySet: true})
	if rec := bodyPost(mux, "/api/import", "application/json", make([]byte, 3<<19), nil); rec.Code != 200 {
		t.Fatalf("App.withMaxBody 2 MiB, 1.5 MiB body: status %d", rec.Code)
	}
}

// A Server JSON route and a form route: 1 MiB by default, Server.withMaxBody
// raises one route's, and the operator variable only lowers.
func TestBodyLimit_ServerJSONAndFormRoutes(t *testing.T) {
	isolateSecurity(t)
	big := Server_withMaxBody(4<<20, Server_post("/big", echoHandler(nil)))
	small := Server_post("/small", echoHandler(nil))
	mux, _ := serverRouteMux([]any{big, small})

	rec := bodyPost(mux, "/small", "application/json", make([]byte, 1<<20+10), nil)
	want413(t, rec, "POST /small", "Server.withMaxBody")
	form := []byte("note=" + strings.Repeat("a", 1<<20))
	want413(t, bodyPost(mux, "/small", "application/x-www-form-urlencoded", form, nil), "POST /small", "Server.withMaxBody")

	if rec := bodyPost(mux, "/big", "application/json", make([]byte, 3<<20), nil); rec.Code != 200 {
		t.Fatalf("withMaxBody 4 MiB, 3 MiB body: status %d", rec.Code)
	}
	// The operator may lower it ...
	t.Setenv("SKY_MAX_BODY_BYTES", "1000")
	want413(t, bodyPost(mux, "/big", "application/json", make([]byte, 2000), nil), "POST /big", "Server.withMaxBody")
	// ... never raise it.
	t.Setenv("SKY_MAX_BODY_BYTES", "99999999")
	want413(t, bodyPost(mux, "/small", "application/json", make([]byte, 1<<20+10), nil), "POST /small", "Server.withMaxBody")
	// Nor turn it off.
	t.Setenv("SKY_MAX_BODY_BYTES", "0")
	want413(t, bodyPost(mux, "/small", "application/json", make([]byte, 1<<20+10), nil), "POST /small", "Server.withMaxBody")
}

// A Sky.Spa upload Msg takes App.withMaxUpload's limit (the split emits
// `withMaxUpload` on its route), any other Msg max(1 MiB, 3,000,000).
func TestBodyLimit_SpaUploadMsgVersusPlainMsg(t *testing.T) {
	isolateSecurity(t)
	resetCsrf(t)
	h := func(req SkyRequest) any {
		return func() any { return SkyResponse{Status: 200, Body: "ran"} }
	}
	upload := Server_withMaxUpload(25<<20, Server_rpc("POST /_rpc/PhotoPicked", h))
	plain := Server_withMaxBody(3_000_000, Server_rpc("POST /_rpc/Save", h))
	mux, _ := serverRouteMux([]any{upload, plain})
	hdr := map[string]string{"Origin": "http://example.com"}
	body := make([]byte, 4_000_000)
	if rec := bodyPost(mux, "http://example.com/_rpc/PhotoPicked", "application/json", body, hdr); rec.Code != 200 {
		t.Fatalf("upload Msg, 4 MB: status %d %q", rec.Code, rec.Body.String())
	}
	want413(t, bodyPost(mux, "http://example.com/_rpc/Save", "application/json", body, hdr), "POST /_rpc/Save", "App.withMaxBody")
	if rec := bodyPost(mux, "http://example.com/_rpc/Save", "application/json", make([]byte, 2_999_000), hdr); rec.Code != 200 {
		t.Fatalf("plain Msg under 3,000,000 bytes: status %d", rec.Code)
	}
	// The upload Msg has its own limit too.
	want413(t, bodyPost(mux, "http://example.com/_rpc/PhotoPicked", "application/json", make([]byte, 25<<20+1), hdr),
		"POST /_rpc/PhotoPicked", "App.withMaxUpload")
}

func multipartBody(t *testing.T, csrf string, fields map[string]string, files map[string][]byte, clientName string) ([]byte, string) {
	t.Helper()
	var buf bytes.Buffer
	mw := multipart.NewWriter(&buf)
	if csrf != "" {
		_ = mw.WriteField("__sky_csrf", csrf)
	}
	for k, v := range fields {
		_ = mw.WriteField(k, v)
	}
	for field, data := range files {
		fw, err := mw.CreateFormFile(field, clientName)
		if err != nil {
			t.Fatal(err)
		}
		_, _ = fw.Write(data)
	}
	_ = mw.Close()
	return buf.Bytes(), mw.FormDataContentType()
}

// Multipart on a route that declared no upload is a plain body of at most
// 1 MiB: no file is parsed, nothing is written to disk.
func TestBodyLimit_UndeclaredMultipartIsOneMiB(t *testing.T) {
	isolateSecurity(t)
	var seen SkyRequest
	route := Server_withMaxBody(8<<20, Server_post("/form", echoHandler(&seen)))
	mux, _ := serverRouteMux([]any{route})
	body, ct := multipartBody(t, "", map[string]string{"note": "hi"}, map[string][]byte{"doc": make([]byte, 1<<20)}, "a.bin")
	want413(t, bodyPost(mux, "/form", ct, body, nil), "POST /form", "Server.withMaxUpload")
	small, ct := multipartBody(t, "", map[string]string{"note": "hi"}, map[string][]byte{"doc": []byte("abc")}, "a.bin")
	rec := bodyPost(mux, "/form", ct, small, nil)
	if rec.Code != 200 || strings.Contains(rec.Body.String(), "up=") || seen.Body == "" {
		t.Fatalf("undeclared multipart: status %d %q, body len %d (want the raw body, no uploads)", rec.Code, rec.Body.String(), len(seen.Body))
	}
}

// csrfServer serves routes behind the CSRF middleware with a known token.
func csrfServer(t *testing.T, routes ...any) (http.Handler, string) {
	t.Helper()
	resetCsrf(t)
	mux, _ := serverRouteMux(routes)
	return CSRFMiddleware(mux), "tok-" + strings.Repeat("x", 30)
}

func csrfPost(h http.Handler, tok, target, ct string, body []byte) *httptest.ResponseRecorder {
	req := httptest.NewRequest(http.MethodPost, "http://example.com"+target, bytes.NewReader(body))
	req.Header.Set("Content-Type", ct)
	req.Header.Set("Origin", "http://example.com")
	req.AddCookie(&http.Cookie{Name: "__sky_csrf", Value: tok})
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	return rec
}

// The CSRF middleware reads the form token of a multipart post without
// consuming the body: the upload route's handler gets every field and file.
// (r.FormValue used to parse the whole body and leave the handler none.)
func TestUploads_CsrfMultipartBodyReachesTheHandler(t *testing.T) {
	isolateSecurity(t)
	uploadTempRoot = t.TempDir()
	t.Cleanup(func() { uploadTempRoot = "" })
	var seen SkyRequest
	route := Server_withMaxUpload(4<<20, Server_post("/upload", echoHandler(&seen)))
	h, tok := csrfServer(t, route)
	data := bytes.Repeat([]byte("z"), 300<<10)
	body, ct := multipartBody(t, tok, map[string]string{"note": "hello"}, map[string][]byte{"doc": data}, "photo.jpg")
	rec := csrfPost(h, tok, "/upload", ct, body)
	if rec.Code != 200 || !strings.Contains(rec.Body.String(), "note=hello") || !strings.Contains(rec.Body.String(), fmt.Sprintf("up=doc:%d", len(data))) {
		t.Fatalf("status %d body %q, want the field and the %d-byte file", rec.Code, rec.Body.String(), len(data))
	}
	// A wrong token is still refused.
	bad, ct := multipartBody(t, "wrong", nil, map[string][]byte{"doc": data}, "photo.jpg")
	if rec := csrfPost(h, tok, "/upload", ct, bad); rec.Code != http.StatusForbidden {
		t.Fatalf("wrong token: status %d, want 403", rec.Code)
	}
}

// The url-encoded twin: the CSRF read puts the body back.
func TestUploads_CsrfUrlEncodedBodyReachesTheHandler(t *testing.T) {
	isolateSecurity(t)
	route := Server_post("/save", echoHandler(nil))
	h, tok := csrfServer(t, route)
	rec := csrfPost(h, tok, "/save", "application/x-www-form-urlencoded", []byte("__sky_csrf="+tok+"&note=kept"))
	if rec.Code != 200 || !strings.Contains(rec.Body.String(), "note=kept") {
		t.Fatalf("status %d body %q, want the form field in the handler", rec.Code, rec.Body.String())
	}
}

// Temp file rules: the client's file name is never in the path, the file is
// 0600 in a 0700 directory, and it is deleted when the handler's Task ends.
func TestUploads_TempFileNameModeAndDeletion(t *testing.T) {
	isolateSecurity(t)
	root := t.TempDir()
	uploadTempRoot = root
	t.Cleanup(func() { uploadTempRoot = "" })
	var path string
	var mode, dirMode os.FileMode
	route := Server_withMaxUpload(1<<20, Server_post("/up", func(req SkyRequest) any {
		return func() any {
			ups := AsList(Server_uploads(req))
			if len(ups) == 1 {
				path = ups[0].(map[string]any)["path"].(string)
				if st, err := os.Stat(path); err == nil {
					mode = st.Mode().Perm()
				}
				if st, err := os.Stat(filepath.Dir(path)); err == nil {
					dirMode = st.Mode().Perm()
				}
			}
			return SkyResponse{Status: 200, Body: "ok"}
		}
	}))
	mux, _ := serverRouteMux([]any{route})
	body, ct := multipartBody(t, "", nil, map[string][]byte{"f": []byte("data")}, "../../etc/passwd")
	if rec := bodyPost(mux, "/up", ct, body, nil); rec.Code != 200 {
		t.Fatalf("status %d %q", rec.Code, rec.Body.String())
	}
	if path == "" || strings.Contains(path, "passwd") || !strings.HasPrefix(path, root) {
		t.Fatalf("upload path %q must be under %q and never carry the client's name", path, root)
	}
	if mode != 0o600 || dirMode != 0o700 {
		t.Fatalf("modes: file %o dir %o, want 600 and 700", mode, dirMode)
	}
	if _, err := os.Stat(path); !os.IsNotExist(err) {
		t.Fatalf("the upload %q still exists after the handler's Task ended", path)
	}
	if n := uploadDiskInUse.Load(); n != 0 {
		t.Fatalf("disk quota in use after the request: %d, want 0", n)
	}
	// A forged upload-set header from the client names nothing.
	req := httptest.NewRequest(http.MethodPost, "/up", bytes.NewReader(body))
	req.Header.Set("Content-Type", ct)
	req.Header.Set(uploadHeaderName, "forged")
	rec := httptest.NewRecorder()
	mux.ServeHTTP(rec, req)
	if rec.Code != 200 {
		t.Fatalf("status %d", rec.Code)
	}
}

// The disk quota: an upload that would pass it is refused with 503 and
// Retry-After, and its partial file is deleted.
func TestUploads_DiskQuota(t *testing.T) {
	isolateSecurity(t)
	root := t.TempDir()
	uploadTempRoot = root
	prev := uploadDiskQuota.Load()
	uploadDiskQuota.Store(100 << 10)
	t.Cleanup(func() { uploadTempRoot = ""; uploadDiskQuota.Store(prev) })
	route := Server_withMaxUpload(4<<20, Server_post("/up", echoHandler(nil)))
	mux, _ := serverRouteMux([]any{route})
	body, ct := multipartBody(t, "", nil, map[string][]byte{"f": make([]byte, 200<<10)}, "a")
	rec := bodyPost(mux, "/up", ct, body, nil)
	if rec.Code != http.StatusServiceUnavailable || rec.Header().Get("Retry-After") == "" {
		t.Fatalf("over the quota: status %d Retry-After %q, want 503 with Retry-After", rec.Code, rec.Header().Get("Retry-After"))
	}
	left, _ := os.ReadDir(root)
	if len(left) != 0 || uploadDiskInUse.Load() != 0 {
		t.Fatalf("after a refused upload: %d entries left, %d bytes counted", len(left), uploadDiskInUse.Load())
	}
}

// countingReader records how many bytes were read.
type countingReader struct {
	r io.Reader
	n atomic.Int64
}

func (c *countingReader) Read(p []byte) (int, error) {
	n, err := c.r.Read(p)
	c.n.Add(int64(n))
	return n, err
}

// Admission runs before the body read: a declared length over the limit
// and a body the memory budget cannot hold are refused with no byte read.
func TestBodyLimit_AdmissionBeforeTheBodyRead(t *testing.T) {
	isolateSecurity(t)
	runs := 0
	route := Server_api("POST /api/x", func(req SkyRequest) any {
		return func() any { runs++; return SkyResponse{Status: 200, Body: "ok"} }
	})
	mux, _ := serverRouteMux([]any{route})

	src := &countingReader{r: bytes.NewReader(make([]byte, 2<<20))}
	req := httptest.NewRequest(http.MethodPost, "/api/x", src)
	req.ContentLength = 2 << 20
	req.Header.Set("Content-Type", "application/json")
	rec := httptest.NewRecorder()
	mux.ServeHTTP(rec, req)
	if rec.Code != 413 || src.n.Load() != 0 {
		t.Fatalf("declared 2 MiB: status %d, %d bytes read; want 413 and none", rec.Code, src.n.Load())
	}

	bodyBudgetOverride.Store(1000)
	t.Cleanup(func() { bodyBudgetOverride.Store(0) })
	src = &countingReader{r: bytes.NewReader(make([]byte, 5000))}
	req = httptest.NewRequest(http.MethodPost, "/api/x", src)
	req.ContentLength = 5000
	req.Header.Set("Content-Type", "application/json")
	rec = httptest.NewRecorder()
	mux.ServeHTTP(rec, req)
	if rec.Code != 503 || rec.Header().Get("Retry-After") == "" || src.n.Load() != 0 || runs != 0 {
		t.Fatalf("over the budget: status %d Retry-After %q read %d runs %d; want 503, Retry-After, nothing read, no run",
			rec.Code, rec.Header().Get("Retry-After"), src.n.Load(), runs)
	}
	if bodyBytesInFlight.Load() != 0 {
		t.Fatalf("budget in flight after the requests: %d", bodyBytesInFlight.Load())
	}
}

// A body must arrive at the minimum throughput: a client that sends a few
// bytes and stalls is cut off with 408 soon after the grace, not left to
// hold the connection.
func TestBodyLimit_ThroughputDeadline(t *testing.T) {
	isolateSecurity(t)
	prevGrace, prevRate := bodyReadGrace, bodyMinBytesPerSecond
	bodyReadGrace, bodyMinBytesPerSecond = 300*time.Millisecond, 1<<20
	t.Cleanup(func() { bodyReadGrace, bodyMinBytesPerSecond = prevGrace, prevRate })
	route := Server_api("POST /api/slow", func(req SkyRequest) any {
		return func() any { return SkyResponse{Status: 200, Body: "ok"} }
	})
	mux, _ := serverRouteMux([]any{route})
	srv := httptest.NewServer(mux)
	conn, err := net.Dial("tcp", strings.TrimPrefix(srv.URL, "http://"))
	if err != nil {
		t.Fatal(err)
	}
	// Close the client first, then every server connection: with no
	// deadline the handler would wait on the body for ever.
	defer func() { _ = conn.Close(); srv.CloseClientConnections(); srv.Close() }()
	fmt.Fprintf(conn, "POST /api/slow HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: 900000\r\n\r\n{\"a\":")
	start := time.Now()
	_ = conn.SetReadDeadline(time.Now().Add(10 * time.Second))
	buf := make([]byte, 512)
	n, _ := conn.Read(buf)
	took := time.Since(start)
	if !strings.Contains(string(buf[:n]), "408") || took > 5*time.Second {
		t.Fatalf("a stalled body: answer %q after %v, want 408 within a few seconds", string(buf[:n]), took)
	}
}

// The event rate: the default sits above what the client sends at most (a
// Canvas pointermove once per animation frame, 240 per second on a 240 Hz
// display) and refuses a flood.
func TestEventRate_CanvasThrottlingPassesAFloodDoesNot(t *testing.T) {
	isolateSecurity(t)
	liveEventBuckets.reset()
	now := time.Unix(1_000_000, 0)
	// Five seconds of pointermoves at 240 per second: every one passes.
	for i := 0; i < 5*240; i++ {
		ts := now.Add(time.Duration(i) * time.Second / 240)
		if ok, _ := allowEvents("canvas", 1, ts); !ok {
			t.Fatalf("pointermove %d at 240/s was refused", i)
		}
	}
	// A flood of 5,000 events in one second: most are refused.
	refused := 0
	flood := now.Add(time.Hour)
	for i := 0; i < 5000; i++ {
		if ok, _ := allowEvents("flood", 1, flood.Add(time.Duration(i)*time.Second/5000)); !ok {
			refused++
		}
	}
	if refused < 4000 {
		t.Fatalf("a flood of 5000 events in one second: %d refused, want most", refused)
	}
	// App.withEventRate sets it.
	setAppSecurity(AppSecurity{EventRatePerSecond: 2, EventRateBurst: 2, EventRateSet: true})
	liveEventBuckets.reset()
	a, _ := allowEvents("s", 1, now)
	b, _ := allowEvents("s", 1, now)
	c, wait := allowEvents("s", 1, now)
	if !a || !b || c || wait <= 0 {
		t.Fatalf("rate 2/2: %v %v %v wait %v, want two passes then a refusal with a wait", a, b, c, wait)
	}
}
