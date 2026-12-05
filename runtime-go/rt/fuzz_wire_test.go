//go:build !js

package rt

// fuzz_wire_test.go — fuzz targets for the request and protocol decoders of
// untrusted input (v0.32.6 P15a1; the contract is in fuzz_helpers_test.go):
// the Sky.Live /_sky/event payload, the Sky.Spa wire (the persisted model a
// client sends back, the scroll wire, the wire-hash header), cookies and the
// signed session cookie, url-encoded and multipart form bodies, typed form
// decode, WebSocket frames, and Noise and CPace handshake messages.

import (
	"bufio"
	"bytes"
	"io"
	"log"
	"mime/multipart"
	"net"
	"net/http"
	"net/http/httptest"
	"reflect"
	"strings"
	"sync"
	"testing"
	"time"
)

// fuzzEventApp is a one-button Sky.Live app and a fresh session for one
// fuzzed /_sky/event body.
func fuzzEventApp() (*liveApp, string) {
	viewFn := func(model any) any {
		return velement("button",
			[]any{eventPair{name: "click", msg: "Click"}, eventPair{name: "input", msg: func(s any) any { return s }}},
			[]any{vtext("go")})
	}
	app := &liveApp{
		update: func(msg, model any) any {
			return SkyTuple2{V0: model, V1: cmdT{kind: "none"}}
		},
		view:    viewFn,
		store:   newMemoryStore(30 * time.Minute),
		locker:  newSessionLocker(),
		msgTags: map[string]int{},
	}
	init := sky_call(viewFn, "seed").(VNode)
	assignSkyIDs(&init, "r")
	handlers := map[string]any{}
	_ = renderVNode(init, handlers)
	app.store.Set("sid-fuzz", &liveSession{
		model:     "seed",
		handlers:  handlers,
		prevTree:  &init,
		sseCh:     make(chan sseFrame, 64),
		cancelSub: make(chan struct{}),
	})
	return app, init.SkyID
}

// FuzzLiveEvent: the /_sky/event handler with a fuzzed body, the real
// session cookie, and the button's handler ids in the seeds.
func FuzzLiveEvent(f *testing.F) {
	_, root := fuzzEventApp()
	for _, s := range []string{
		`{"sessionId":"sid-fuzz","seq":1,"msg":"","args":[],"handlerId":"` + root + `.click"}`,
		`{"sessionId":"sid-fuzz","seq":2,"msg":"","args":["typed"],"handlerId":"` + root + `.input"}`,
		`{"sessionId":"sid-fuzz","seq":3,"msg":"Click","args":[{"a":[1,{"b":null}]}]}`,
		`{"sessionId":"other","seq":-1,"handlerId":"x.y","view":"v9"}`,
		`{"seq":1e99}`, `[]`, `null`, `{"args":"notalist"}`,
	} {
		f.Add(s)
	}
	f.Fuzz(func(t *testing.T, body string) {
		if len(body) > fuzzMaxInput {
			return
		}
		app, _ := fuzzEventApp()
		fuzzAnswer(t, "handleEvent", func() {
			req := httptest.NewRequest(http.MethodPost, "/_sky/event", strings.NewReader(body))
			req.Header.Set("Content-Type", "application/json")
			req.Header.Set("Cookie", "sky_sid=sid-fuzz")
			rr := httptest.NewRecorder()
			app.handleEvent(rr, req)
			if rr.Code >= 500 {
				t.Fatalf("/_sky/event answered %d to a client body: %s", rr.Code, rr.Body.String())
			}
		})
	})
}

// FuzzSpaWire: the Sky.Spa model a client stores and sends back (merge over
// the seed, fill from init, identity, strip), the scroll wire and the
// wire-hash header.
func FuzzSpaWire(f *testing.F) {
	seed := `{"count":1,"name":"a","session":{"user":"u"},"items":[1,2]}`
	for _, s := range []string{
		seed, `{"count":"x"}`, `{"session":{"user":"evil"}}`, `{"count":1,"count":2}`, `[]`, `null`, `{"a":` + strings.Repeat("[", 300),
		`{"version":1,"commands":[{"kind":"scroll","target":"x","top":true}]}`, `{"version":1,"commands":[{"kind":"scroll","kind":"x"}]}`,
	} {
		f.Add(s)
	}
	protected := []string{"session"}
	exclude := []string{"items"}
	f.Fuzz(func(t *testing.T, s string) {
		if len(s) > fuzzMaxInput {
			return
		}
		fuzzAnswer(t, "spaIndexTop", func() { _, _ = spaIndexTop(s) })
		fuzzAnswer(t, "spaMergeStoredOverSeed", func() {
			merged, use := spaMergeStoredOverSeed(s, seed, protected, 1<<20)
			if use && !strings.Contains(merged, `"session":{"user":"u"}`) {
				t.Fatalf("a stored model replaced the protected field: %s", merged)
			}
		})
		fuzzAnswer(t, "spaFillFromInit", func() { _ = spaFillFromInit(s, seed, exclude, protected) })
		fuzzAnswer(t, "spaIdentityOf", func() { _, _ = spaIdentityOf(s, protected) })
		fuzzAnswer(t, "spaPersistStripFields", func() { _ = spaPersistStripFields(s, exclude, protected) })
		fuzzAnswer(t, "spaScrollJSON", func() {
			var x map[string]any
			_ = spaScrollJSON(s, &x)
		})
		fuzzAnswer(t, "spaWireCheck", func() { _ = spaWireCheck(s) })
	})
}

// FuzzCookies: the Cookie header as the runtime reads it (the cookie map, the
// Sky.Live session token, the Sky.Spa session cookie and its verification).
func FuzzCookies(f *testing.F) {
	for _, s := range []string{
		"sky_sid=abc", "sky_spa=a.b.c; sky_sid=x", "__Host-sky_spa=eyJ.eyJ.sig", "a=1; a=2; ;;=; b",
		"sky_sid=\"quoted\"", "sky_sid=" + strings.Repeat("x", 5000), "\x00=\x01",
	} {
		f.Add(s, false)
	}
	secret := Secret{v: "fuzz-spa-session-secret-32-bytes"}
	f.Fuzz(func(t *testing.T, header string, https bool) {
		if len(header) > fuzzMaxInput {
			return
		}
		fuzzAnswer(t, "cookies", func() {
			req := httptest.NewRequest(http.MethodGet, "/", nil)
			if https {
				req = httptest.NewRequest(http.MethodGet, "https://app.test/", nil)
			}
			req.Header.Set("Cookie", header)
			m := requestCookieMap(req)
			_ = presentedSessionToken(req)
			tok, _ := spaEffectiveToken(secret, m)
			if tok != "" {
				if fuzzMustBeResult(t, "Spa_verifySession", Spa_verifySession(secret, tok)) == 0 {
					t.Fatalf("an unsigned session cookie verified: %q", tok)
				}
			}
		})
	})
}

type fuzzFormRecord struct {
	Name   string           `sky:"name,String"`
	Age    int              `sky:"age,Int"`
	Score  float64          `sky:"score,Float"`
	Agree  bool             `sky:"agree,Bool"`
	Middle SkyMaybe[string] `sky:"middle,Maybe String"`
	Count  SkyMaybe[int]    `sky:"count,Maybe Int"`
}

// FuzzForms: an url-encoded body (parseFormBody), the typed record decode of
// its fields (Ui.form with a record), and a multipart body read the way an
// upload route reads it.
func FuzzForms(f *testing.F) {
	for _, s := range []string{
		"name=Ada&age=40&score=1.5&agree=true&middle=", "age=1e3&age=2", "%zz=1", "name=%00&agree=on", "&&=&",
		"count=99999999999999999999", "score=NaN&score=Inf",
	} {
		f.Add(s, "BOUNDARY")
	}
	var mp bytes.Buffer
	w := multipart.NewWriter(&mp)
	_ = w.SetBoundary("BOUNDARY")
	_ = w.WriteField("name", "Ada")
	fw, _ := w.CreateFormFile("file", "a.txt")
	_, _ = fw.Write([]byte("hello"))
	_ = w.Close()
	f.Add(mp.String(), "BOUNDARY")
	target := reflect.TypeOf(fuzzFormRecord{})
	f.Fuzz(func(t *testing.T, body, boundary string) {
		if len(body) > fuzzMaxInput {
			return
		}
		fuzzAnswer(t, "parseFormBody", func() {
			m, err := parseFormBody(body)
			if err != nil {
				return
			}
			fields := map[string]any{}
			for k, v := range m {
				fields[k] = v
			}
			_, _ = decodeFormRecord(NewFormFields(fields), target)
		})
		fuzzAnswer(t, "readMultipart", func() {
			req := httptest.NewRequest(http.MethodPost, "/upload", strings.NewReader(body))
			req.Header.Set("Content-Type", "multipart/form-data; boundary="+boundary)
			rr := httptest.NewRecorder()
			plan := bodyPlan{route: routeRef{method: http.MethodPost, pattern: "/upload"}, limit: 1 << 20, upload: true, multipart: true}
			form := map[string]string{}
			_, cleanup, _ := readMultipart(rr, req, plan, form)
			cleanup()
		})
	})
}

// fuzzWsServer is one WebSocket endpoint for the whole fuzz process: a
// Sky.Http.Server.WebSocket upgrade built through the real kernel, every
// callback a no-op. net/http recovers a handler panic and logs it, so the
// log is kept and every input checks it.
var (
	fuzzWsOnce sync.Once
	fuzzWsAddr string
	fuzzWsLog  struct {
		sync.Mutex
		bytes.Buffer
	}
)

type fuzzWsLogWriter struct{}

func (fuzzWsLogWriter) Write(p []byte) (int, error) {
	fuzzWsLog.Lock()
	defer fuzzWsLog.Unlock()
	return fuzzWsLog.Write(p)
}

func fuzzWsServer() string {
	fuzzWsOnce.Do(func() {
		ok := func() any { return Ok[any, any](skyUnit()) }
		noop1 := func(_ any) any { return ok }
		noop2 := func(_ any) any { return func(_ any) any { return ok } }
		cfg := map[string]any{
			"onConnect": noop1, "onMessage": noop2, "onFrame": noop2, "frameMode": true,
			"onClose": noop1, "onError": noop2, "maxMessageBytes": 1 << 12, "originPatterns": []any{},
		}
		srv := httptest.NewUnstartedServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			res := ServerWebSocket_upgrade(nil, cfg).(func() any)().(SkyResult[any, any])
			if res.Tag != 0 {
				return
			}
			token, isWs := extractPendingWebSocketToken(res.OkValue.(SkyResponse).Body)
			if !isWs {
				return
			}
			if wsCfg, found := takePendingWebSocketCfg(token); found {
				serveWebSocketUpgrade(w, r, wsCfg)
			}
		}))
		srv.Config.ErrorLog = log.New(fuzzWsLogWriter{}, "", 0)
		srv.Start()
		fuzzWsAddr = srv.Listener.Addr().String()
	})
	return fuzzWsAddr
}

// FuzzWebSocketFrames: raw bytes after a real upgrade handshake, as a client
// that writes any frames it likes. Property: the server never panics (a
// recovered handler panic is in the server log) and closes or answers.
func FuzzWebSocketFrames(f *testing.F) {
	mask := []byte{1, 2, 3, 4}
	frame := func(op byte, payload string) string {
		b := []byte{0x80 | op, 0x80 | byte(len(payload))}
		b = append(b, mask...)
		for i := 0; i < len(payload); i++ {
			b = append(b, payload[i]^mask[i%4])
		}
		return string(b)
	}
	f.Add(frame(1, "hello"))
	f.Add(frame(2, "\x00\xff"))
	f.Add(frame(1, "\xff\xfe") + frame(8, "\x03\xe8"))
	f.Add(frame(0, "cont"))
	f.Add(frame(9, "ping") + frame(10, "pong"))
	f.Add("\x81\x7f\xff\xff\xff\xff\xff\xff\xff\xff" + string(mask))
	f.Add("\x01\x83" + string(mask) + "abc" + frame(0, "d"))
	f.Fuzz(func(t *testing.T, raw string) {
		if len(raw) > fuzzMaxInput {
			return
		}
		addr := fuzzWsServer()
		conn, err := net.DialTimeout("tcp", addr, 2*time.Second)
		if err != nil {
			t.Fatalf("dial the in-process fuzz server: %v", err)
		}
		defer conn.Close()
		_ = conn.SetDeadline(time.Now().Add(3 * time.Second))
		hs := "GET /ws HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n" +
			"Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
		if _, err := conn.Write([]byte(hs)); err != nil {
			return
		}
		br := bufio.NewReader(conn)
		resp, err := http.ReadResponse(br, nil)
		if err != nil || resp.StatusCode != http.StatusSwitchingProtocols {
			t.Fatalf("the upgrade failed: %v %v", err, resp)
		}
		_, _ = conn.Write([]byte(raw))
		if tc, ok := conn.(*net.TCPConn); ok {
			_ = tc.CloseWrite()
		}
		_, _ = io.Copy(io.Discard, br)
		fuzzWsLog.Lock()
		logged := fuzzWsLog.String()
		fuzzWsLog.Reset()
		fuzzWsLog.Unlock()
		if strings.Contains(logged, "panic") {
			t.Fatalf("the WebSocket handler panicked on client frames: %s", logged)
		}
	})
}

// FuzzNoiseCpace: a Noise IK responder reading a first message, an initiator
// reading a second, a transport decrypting; CPace respond / finish reading a
// peer message.
func FuzzNoiseCpace(f *testing.F) {
	task := func(v any) any {
		r := anyTaskInvoke(v)
		if r.Tag != 0 {
			panic("fuzz setup failed")
		}
		return r.OkValue
	}
	iS := task(Kx_generate(nil))
	rS := task(Kx_generate(nil))
	ini := task(Noise_initiator(iS, Kx_publicKey(rS), "fuzz"))
	if r, ok := Noise_writeMessage("hello", ini).(SkyResult[any, any]); ok && r.Tag == 0 {
		f.Add(r.OkValue.(SkyTuple2).V1.(string))
	}
	pw := Secret{v: "fuzz-pairing-code"}
	if st := anyTaskInvoke(Cpace_start(pw, "c", "s", "a")); st.Tag == 0 {
		f.Add(st.OkValue.(SkyTuple2).V1.(string))
	}
	f.Add("")
	f.Add(strings.Repeat("\x00", 96))
	f.Fuzz(func(t *testing.T, msg string) {
		if len(msg) > fuzzMaxInput {
			return
		}
		fuzzAnswer(t, "Noise_readMessage", func() {
			res := task(Noise_responder(rS, "fuzz"))
			fuzzMustBeResult(t, "Noise_readMessage", Noise_readMessage(msg, res))
		})
		fuzzAnswer(t, "Noise initiator", func() {
			ini := task(Noise_initiator(iS, Kx_publicKey(rS), "fuzz"))
			if r, ok := Noise_writeMessage("hi", ini).(SkyResult[any, any]); ok && r.Tag == 0 {
				fuzzMustBeResult(t, "Noise_readMessage", Noise_readMessage(msg, r.OkValue.(SkyTuple2).V0))
			}
		})
		fuzzAnswer(t, "Cpace", func() {
			_ = Cpace_messageData(msg)
			_ = anyTaskInvoke(Cpace_respond(pw, "c", "s", "b", msg))
			if st := anyTaskInvoke(Cpace_start(pw, "c", "s", "a")); st.Tag == 0 {
				fuzzMustBeResult(t, "Cpace_finish", Cpace_finish(st.OkValue.(SkyTuple2).V0, msg))
			}
		})
	})
}
