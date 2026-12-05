//go:build !js

package rt

import (
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"strings"
	"sync"
	"testing"
	"time"
	"unicode/utf8"
)

// Direct-send allowlist (live_direct_send.go). A POST /_sky/event with a Msg
// name and no handler id builds the Msg from client-supplied JSON. Only the
// constructors the app declares (App.withDirectSend) are accepted.

const dsMsgAdt = "rt.dsTest_Msg"

type dsTest_Msg interface {
	SkyVariantTag() int
	SkyVariantName() string
}

// AuthChanged String: the kind of Msg a JavaScript integration sends.
type dsTest_Msg_AuthChanged_V struct{ V0 string }

func (dsTest_Msg_AuthChanged_V) SkyVariantTag() int     { return 0 }
func (dsTest_Msg_AuthChanged_V) SkyVariantName() string { return "AuthChanged" }

// Saved String: the kind of Msg only the server makes (a Task result).
type dsTest_Msg_Saved_V struct{ V0 string }

func (dsTest_Msg_Saved_V) SkyVariantTag() int     { return 1 }
func (dsTest_Msg_Saved_V) SkyVariantName() string { return "Saved" }

// Clicked: bound in the view with a handler id.
type dsTest_Msg_Clicked_V struct{}

func (dsTest_Msg_Clicked_V) SkyVariantTag() int     { return 2 }
func (dsTest_Msg_Clicked_V) SkyVariantName() string { return "Clicked" }

var dsRegisterOnce sync.Once

func dsRegister() {
	dsRegisterOnce.Do(func() {
		str := func(raw []json.RawMessage) string {
			var s string
			if len(raw) >= 1 {
				_ = json.Unmarshal(raw[0], &s)
			}
			return s
		}
		RegisterAdtVariant(dsMsgAdt, "AuthChanged", func(raw []json.RawMessage) any {
			return dsTest_Msg_AuthChanged_V{V0: str(raw)}
		})
		RegisterAdtTag(dsMsgAdt, "AuthChanged", 0)
		RegisterAdtVariant(dsMsgAdt, "Saved", func(raw []json.RawMessage) any {
			return dsTest_Msg_Saved_V{V0: str(raw)}
		})
		RegisterAdtTag(dsMsgAdt, "Saved", 1)
		RegisterAdtVariant(dsMsgAdt, "Clicked", func(raw []json.RawMessage) any {
			return dsTest_Msg_Clicked_V{}
		})
		RegisterAdtTag(dsMsgAdt, "Clicked", 2)
	})
}

// dsFixture is one app and one session. updates records every Msg that
// reached update, by constructor name.
type dsFixture struct {
	app     *liveApp
	mu      sync.Mutex
	updates []string
	hid     string // the handler id of the view's button click
}

func (f *dsFixture) seen() []string {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]string(nil), f.updates...)
}

func newDsFixture(t *testing.T, declared []any) *dsFixture {
	t.Helper()
	return newDsFixtureWith(t, declared, true)
}

// newDsFixtureWith builds the fixture. typed=false gives update the
// `any`-typed adapter shape that Std.App and Live.config hand the runtime,
// whose signature does not name the Msg type.
func newDsFixtureWith(t *testing.T, declared []any, typed bool) *dsFixture {
	t.Helper()
	dsRegister()
	f := &dsFixture{}
	viewFn := func(model any) any {
		return velement("div", nil, []any{
			velement("button",
				[]any{eventPair{name: "click", msg: dsTest_Msg_Clicked_V{}}},
				[]any{vtext("Go")}),
		})
	}
	typedUpdate := func(msg dsTest_Msg, model any) any {
		f.mu.Lock()
		f.updates = append(f.updates, msg.SkyVariantName())
		f.mu.Unlock()
		return SkyTuple2{V0: model, V1: cmdT{kind: "none"}}
	}
	var update any = typedUpdate
	if !typed {
		update = func(msg, model any) any { return typedUpdate(msg.(dsTest_Msg), model) }
	}
	cfg := map[string]any{}
	if declared != nil {
		cfg = Live_withDirectSendAllowed(declared, cfg).(map[string]any)
	}
	f.app = &liveApp{
		update:     update,
		view:       viewFn,
		store:      newMemoryStore(30 * time.Minute),
		locker:     newSessionLocker(),
		msgTags:    map[string]int{},
		directSend: directSendSet(fieldOrNil(cfg, "DirectSend")),
	}
	want := dsMsgAdt
	if !typed {
		want = ""
	}
	if got := f.app.expectedMsgAdt(); got != want {
		t.Fatalf("expectedMsgAdt = %q, want %q", got, want)
	}
	tree := sky_call(viewFn, "seed").(VNode)
	assignSkyIDs(&tree, "r")
	handlers := map[string]any{}
	_ = renderVNode(tree, handlers)
	for k := range handlers {
		if strings.HasSuffix(k, ".click") {
			f.hid = k
		}
	}
	if f.hid == "" {
		t.Fatalf("the view rendered no click handler: %v", handlers)
	}
	f.app.store.Set("sid-ds", &liveSession{
		model:     "seed",
		handlers:  handlers,
		prevTree:  &tree,
		sseCh:     make(chan sseFrame, 8),
		cancelSub: make(chan struct{}),
	})
	return f
}

func (f *dsFixture) post(t *testing.T, body string) *httptest.ResponseRecorder {
	t.Helper()
	req := httptest.NewRequest(http.MethodPost, "/_sky/event", strings.NewReader(body))
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Cookie", "sky_sid=sid-ds")
	rr := httptest.NewRecorder()
	f.app.handleEvent(rr, req)
	return rr
}

// An undeclared constructor is refused with 403 before update runs. The log
// names the constructor once and never the arguments.
func TestDirectSend_UndeclaredConstructorIsRefused(t *testing.T) {
	f := newDsFixture(t, nil)
	var rr, rr2 *httptest.ResponseRecorder
	logged := captureStderr(t, func() {
		rr = f.post(t, `{"sessionId":"sid-ds","seq":1,"msg":"Saved","args":["secret-payload"]}`)
		rr2 = f.post(t, `{"sessionId":"sid-ds","seq":2,"msg":"Saved","args":["secret-payload"]}`)
	})
	for _, r := range []*httptest.ResponseRecorder{rr, rr2} {
		if r.Code != http.StatusForbidden {
			t.Fatalf("status = %d, want 403: %s", r.Code, r.Body.String())
		}
		if got := r.Header().Get("X-Sky-Live"); got != "1" {
			t.Fatalf("X-Sky-Live = %q, want \"1\"", got)
		}
		if !strings.Contains(r.Body.String(), `App.withDirectSend [ "Saved" ]`) {
			t.Fatalf("the reply must name the fix, got %q", r.Body.String())
		}
	}
	if got := f.seen(); len(got) != 0 {
		t.Fatalf("update ran for a refused direct-send: %v", got)
	}
	if n := strings.Count(logged, `"Saved" refused`); n != 1 {
		t.Fatalf("the refusal must be logged once, got %d times:\n%s", n, logged)
	}
	if strings.Contains(logged, "secret-payload") {
		t.Fatalf("the log must not contain the arguments:\n%s", logged)
	}
}

// A declared constructor reaches update with its decoded argument.
func TestDirectSend_DeclaredConstructorDispatches(t *testing.T) {
	f := newDsFixture(t, []any{"AuthChanged"})
	rr := f.post(t, `{"sessionId":"sid-ds","seq":1,"msg":"AuthChanged","args":["token"]}`)
	if rr.Code != http.StatusOK {
		t.Fatalf("status = %d, want 200: %s", rr.Code, rr.Body.String())
	}
	if got := f.seen(); len(got) != 1 || got[0] != "AuthChanged" {
		t.Fatalf("update saw %v, want [AuthChanged]", got)
	}
	// Declaring one constructor does not open the others.
	rr = f.post(t, `{"sessionId":"sid-ds","seq":2,"msg":"Saved","args":["x"]}`)
	if rr.Code != http.StatusForbidden {
		t.Fatalf("an undeclared constructor beside a declared one: status = %d, want 403", rr.Code)
	}
	if got := f.seen(); len(got) != 1 {
		t.Fatalf("update ran for the undeclared constructor: %v", got)
	}
}

// Events the view binds carry a handler id and need no declaration.
func TestDirectSend_HandlerIdEventsAreUnaffected(t *testing.T) {
	f := newDsFixture(t, nil)
	rr := f.post(t, `{"sessionId":"sid-ds","seq":1,"msg":"Clicked","args":[],"handlerId":"`+f.hid+`"}`)
	if rr.Code != http.StatusOK {
		t.Fatalf("status = %d, want 200: %s", rr.Code, rr.Body.String())
	}
	if got := f.seen(); len(got) != 1 || got[0] != "Clicked" {
		t.Fatalf("update saw %v, want [Clicked]", got)
	}
}

// The runtime's own `__sky*` sentinels keep their behaviour with no
// declaration: a no-op 204, and update does not run.
func TestDirectSend_SkySentinelsAreUnaffected(t *testing.T) {
	f := newDsFixture(t, nil)
	for _, m := range []string{"__skySessionPing", "__skyFragment"} {
		rr := f.post(t, `{"sessionId":"sid-ds","seq":1,"msg":"`+m+`","args":[]}`)
		if rr.Code != http.StatusNoContent {
			t.Fatalf("%s: status = %d, want 204: %s", m, rr.Code, rr.Body.String())
		}
	}
	rr := f.post(t, `{"sessionId":"sid-ds","seq":2,"msg":"__skyResync","args":[]}`)
	if rr.Code != http.StatusOK || !strings.Contains(rr.Body.String(), "<button") {
		t.Fatalf("__skyResync: status = %d, want 200 with the view: %s", rr.Code, rr.Body.String())
	}
	if got := f.seen(); len(got) != 0 {
		t.Fatalf("a sentinel reached update: %v", got)
	}
}

// An unknown name keeps its 400, declared or not.
func TestDirectSend_UnknownConstructorStays400(t *testing.T) {
	f := newDsFixture(t, []any{"NoSuchMsg"})
	rr := f.post(t, `{"sessionId":"sid-ds","seq":1,"msg":"NoSuchMsg","args":[]}`)
	if rr.Code != http.StatusBadRequest {
		t.Fatalf("status = %d, want 400: %s", rr.Code, rr.Body.String())
	}
	if !strings.Contains(rr.Body.String(), "unknown Msg constructor") {
		t.Fatalf("body = %q, want the unknown-constructor error", rr.Body.String())
	}
}

// The 400 reply names the client's string too, so it is cut like the log
// line: a long name never comes back whole, and a cut keeps UTF-8 valid.
func TestDirectSend_UnknownConstructorReplyIsCut(t *testing.T) {
	f := newDsFixture(t, nil)
	name := "N" + strings.Repeat("é", 2000)
	rr := f.post(t, fmt.Sprintf(`{"sessionId":"sid-ds","seq":1,"msg":%q,"args":[]}`, name))
	if rr.Code != http.StatusBadRequest {
		t.Fatalf("status = %d, want 400: %s", rr.Code, rr.Body.String())
	}
	body := rr.Body.String()
	if !strings.HasPrefix(body, "unknown Msg constructor: ") {
		t.Fatalf("body = %q, want the unknown-constructor error", body)
	}
	if len(body) > len("unknown Msg constructor: ")+unknownMsgNameMax+16 {
		t.Fatalf("a reply of %d bytes: the name is not cut", len(body))
	}
	if !utf8.ValidString(body) {
		t.Fatalf("a cut name split a UTF-8 sequence: %q", body)
	}
}

// The unload beacon's batch takes the same allowlist: an undeclared entry is
// dropped, a declared entry dispatches.
func TestDirectSend_BatchUsesTheAllowlist(t *testing.T) {
	f := newDsFixture(t, []any{"AuthChanged"})
	logged := captureStderr(t, func() {
		rr := f.post(t, `{"sessionId":"sid-ds","batch":[`+
			`{"seq":1,"msg":"Saved","args":["forged"]},`+
			`{"seq":2,"msg":"AuthChanged","args":["token"]}]}`)
		if rr.Code != http.StatusNoContent {
			t.Fatalf("batch status = %d, want 204", rr.Code)
		}
	})
	if got := f.seen(); len(got) != 1 || got[0] != "AuthChanged" {
		t.Fatalf("update saw %v, want [AuthChanged]", got)
	}
	if !strings.Contains(logged, `"Saved" refused (batched)`) || strings.Contains(logged, "forged") {
		t.Fatalf("want one refusal line without the arguments, got:\n%s", logged)
	}
}

// A declared name that is not a constructor of the Msg type is reported at
// boot (a typo would otherwise fail in silence).
func TestDirectSend_BootWarnsAboutAnUnknownName(t *testing.T) {
	f := newDsFixture(t, []any{"AuthChanged", "AuthChnged"})
	var unknown []string
	logged := captureStderr(t, func() { unknown = f.app.checkDirectSendNames() })
	if len(unknown) != 1 || unknown[0] != "AuthChnged" {
		t.Fatalf("unknown = %v, want [AuthChnged]", unknown)
	}
	if !strings.Contains(logged, `App.withDirectSend names "AuthChnged"`) {
		t.Fatalf("boot warning missing:\n%s", logged)
	}
}

// Live.withDirectSendAllowed sets the config field that buildLiveServer reads.
func TestDirectSend_BuilderSetsTheConfigField(t *testing.T) {
	cfg := Live_withDirectSendAllowed([]any{"A", "B"}, map[string]any{})
	set := directSendSet(fieldOrNil(cfg, "DirectSend"))
	if len(set) != 2 {
		t.Fatalf("directSendSet = %v, want {A, B}", set)
	}
	if directSendSet(fieldOrNil(map[string]any{}, "DirectSend")) != nil {
		t.Fatalf("no declaration must accept no constructor")
	}
}

// The browser client keeps the page when the server refuses an event with a
// 4xx (a refused direct-send, an unknown constructor). It used to patch the
// error text in as the view, which blanked the page. A 200 reply still
// patches. Driven in node against the real client.
func TestLiveJS_RefusedEventKeepsThePage(t *testing.T) {
	node := requireNode(t)
	harness := `
const vm = require("vm");
const fs = require("fs");
const src = fs.readFileSync(process.argv[2], "utf8");
const warns = [];
let reply = null;
function Headers(h) { this.h = h || {}; }
Headers.prototype.get = function (k) { return this.h[k] === undefined ? null : this.h[k]; };
const sandbox = {
  console: { warn(m) { warns.push(String(m)); }, log() {}, error() {} },
  setTimeout: () => 0, clearTimeout() {}, setInterval: () => 0, clearInterval() {},
  sessionStorage: { getItem: () => null, setItem() {}, removeItem() {} },
  location: { pathname: "/", href: "http://x/", reload() {} },
  navigator: {},
  document: {
    readyState: "loading",
    getElementById: (id) => id === "sky-live-cfg" ? { textContent: JSON.stringify({ sid: "S", tab: "tab-A", csrf: "tok" }) } : null,
    addEventListener() {}, querySelector: () => null, querySelectorAll: () => [],
    body: null, activeElement: null, visibilityState: "visible",
  },
  EventSource: function () { this.addEventListener = () => {}; this.close = () => {}; },
  fetch: () => Promise.resolve(reply),
  Uint8Array, JSON, Math, Date, Promise, Object, Array, String, Number, parseInt, encodeURIComponent,
};
sandbox.window = sandbox;
sandbox.window.addEventListener = () => {};
sandbox.window.crypto = { getRandomValues: (b) => { for (let i = 0; i < b.length; i++) b[i] = i; return b; } };
vm.createContext(sandbox);
vm.runInContext(src, sandbox);
const g = (n) => vm.runInContext(n, sandbox);
g('var __dsPatched = []; __skyPatch = function (t) { __dsPatched.push(t); }; __skyHandleResponse = function (s, a, apply) { apply(); };');
const settle = async () => { for (let i = 0; i < 8; i++) await new Promise((r) => setImmediate(r)); };
(async () => {
  const out = {};
  reply = { ok: false, status: 403, headers: new Headers({ "X-Sky-Live": "1", "Content-Type": "text/plain; charset=utf-8" }), text: async () => "Msg constructor \"Saved\" is not accepted by direct-send." };
  g('__skyPostEventNow({sessionId: "S", seq: 1, msg: "Saved", args: [], handlerId: ""})');
  await settle();
  out.refusedPatches = g('__dsPatched.length');
  out.warned = warns.some((w) => w.indexOf("event refused (403)") >= 0);
  reply = { ok: true, status: 200, headers: new Headers({ "X-Sky-Live": "1", "Content-Type": "text/html" }), text: async () => "<p>view</p>" };
  g('__skyPostEventNow({sessionId: "S", seq: 2, msg: "AuthChanged", args: [], handlerId: ""})');
  await settle();
  out.okPatches = g('__dsPatched.length');
  process.stdout.write(JSON.stringify(out));
})().catch((e) => { process.stdout.write("HARNESS-ERROR " + e.stack); process.exit(1); });
`
	dir := t.TempDir()
	jsPath := dir + "/client.js"
	harnessPath := dir + "/harness.js"
	if err := os.WriteFile(jsPath, []byte(liveClientJS), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(harnessPath, []byte(harness), 0o600); err != nil {
		t.Fatal(err)
	}
	out, err := exec.Command(node, harnessPath, jsPath).CombinedOutput()
	if err != nil {
		t.Fatalf("node harness failed: %v\n%s", err, out)
	}
	got := string(out)
	for _, want := range []string{`"refusedPatches":0`, `"warned":true`, `"okPatches":1`} {
		if !strings.Contains(got, want) {
			t.Errorf("refused event: missing %s in %s", want, got)
		}
	}
}

// Std.App hands the runtime an `any`-typed adapter of update, so update's
// signature does not name the Msg type. A declared direct-send still resolves
// before any event has run: the Msg type is read from the server's own render
// (the session's handler map). Before, every such direct-send was "unknown
// Msg constructor" unless a view event had dispatched that constructor first.
func TestDirectSend_UntypedUpdateLearnsTheMsgTypeFromTheView(t *testing.T) {
	f := newDsFixtureWith(t, []any{"AuthChanged"}, false)
	rr := f.post(t, `{"sessionId":"sid-ds","seq":1,"msg":"AuthChanged","args":["token"]}`)
	if rr.Code != http.StatusOK {
		t.Fatalf("declared direct-send with an untyped update: status = %d, want 200: %s", rr.Code, rr.Body.String())
	}
	if got := f.seen(); len(got) != 1 || got[0] != "AuthChanged" {
		t.Fatalf("update saw %v, want [AuthChanged]", got)
	}
	if got, _ := f.app.learnedMsgAdt.Load().(string); got != dsMsgAdt {
		t.Fatalf("learned Msg ADT = %q, want %q", got, dsMsgAdt)
	}
	rr = f.post(t, `{"sessionId":"sid-ds","seq":2,"msg":"Saved","args":["x"]}`)
	if rr.Code != http.StatusForbidden {
		t.Fatalf("undeclared direct-send with an untyped update: status = %d, want 403", rr.Code)
	}
	if got := f.seen(); len(got) != 1 {
		t.Fatalf("update ran for the undeclared constructor: %v", got)
	}
}

// adtOfVariant matches the variant's exact Go type, so a constructor name
// another ADT shares does not decide the answer.
func TestDirectSend_AdtOfVariantMatchesTheGoType(t *testing.T) {
	dsRegister()
	registerNsFixtures()
	if got := adtOfVariant(dsTest_Msg_Saved_V{}); got != dsMsgAdt {
		t.Fatalf("adtOfVariant(Saved) = %q, want %q", got, dsMsgAdt)
	}
	// "Submit" is a constructor of two ADTs; each variant type finds its own.
	if got := adtOfVariant(nsTest_AppMsg_Submit_V{}); got != nsAppMsgAdt {
		t.Fatalf("adtOfVariant(AppMsg.Submit) = %q, want %q", got, nsAppMsgAdt)
	}
	if got := adtOfVariant(nsTest_Widget_Submit_V{}); got != nsWidgetAdt {
		t.Fatalf("adtOfVariant(Widget.Submit) = %q, want %q", got, nsWidgetAdt)
	}
	if got := adtOfVariant("not a variant"); got != "" {
		t.Fatalf("adtOfVariant(string) = %q, want \"\"", got)
	}
}

// The compiler hands the runtime the Msg type at config time
// (std_app_live_msg.go). With an `any`-typed update and a view that binds no
// Sky event, nothing the server makes names the type before the first
// direct-send. The witness makes the declared constructor resolve on the first
// event, keeps the undeclared one refused, and makes the boot check work.
func TestDirectSend_CompilerWitnessNamesTheMsgTypeAtBoot(t *testing.T) {
	dsRegister()
	cfg := Live_withDirectSendAllowed([]any{"AuthChanged", "AuthChnged"}, map[string]any{})
	cfg = Std_App_liveWithMsgType(LiveMsgTypeOf[dsTest_Msg](), cfg)
	var seen []string
	app := &liveApp{
		update: func(msg, model any) any {
			seen = append(seen, msg.(dsTest_Msg).SkyVariantName())
			return SkyTuple2{V0: model, V1: cmdT{kind: "none"}}
		},
		view:           func(model any) any { return velement("div", nil, []any{vtext("widget")}) },
		store:          newMemoryStore(30 * time.Minute),
		locker:         newSessionLocker(),
		msgTags:        map[string]int{},
		directSend:     directSendSet(fieldOrNil(cfg, "DirectSend")),
		declaredMsgAdt: liveMsgTypeAdt(fieldOrNil(cfg, "MsgType")),
	}
	if got := app.expectedMsgAdt(); got != dsMsgAdt {
		t.Fatalf("expectedMsgAdt = %q, want %q", got, dsMsgAdt)
	}
	logged := captureStderr(t, func() {
		if got := app.checkDirectSendNames(); len(got) != 1 || got[0] != "AuthChnged" {
			t.Errorf("boot check = %v, want [AuthChnged]", got)
		}
	})
	if !strings.Contains(logged, `App.withDirectSend names "AuthChnged"`) {
		t.Fatalf("boot warning missing:\n%s", logged)
	}
	app.store.Set("sid-ds", &liveSession{
		model:     "seed",
		handlers:  map[string]any{},
		sseCh:     make(chan sseFrame, 8),
		cancelSub: make(chan struct{}),
	})
	post := func(body string) int {
		req := httptest.NewRequest(http.MethodPost, "/_sky/event", strings.NewReader(body))
		req.Header.Set("Content-Type", "application/json")
		req.Header.Set("Cookie", "sky_sid=sid-ds")
		rr := httptest.NewRecorder()
		app.handleEvent(rr, req)
		return rr.Code
	}
	if code := post(`{"sessionId":"sid-ds","seq":1,"msg":"AuthChanged","args":["tok"]}`); code != http.StatusOK {
		t.Fatalf("first direct-send of a declared constructor: status = %d, want 200", code)
	}
	if code := post(`{"sessionId":"sid-ds","seq":2,"msg":"Saved","args":["x"]}`); code != http.StatusForbidden {
		t.Fatalf("undeclared constructor: status = %d, want 403", code)
	}
	if len(seen) != 1 || seen[0] != "AuthChanged" {
		t.Fatalf("update saw %v, want [AuthChanged]", seen)
	}
}

// The witness can only come from LiveMsgTypeOf, names only a registered ADT,
// and AppWithLiveMsgType changes only the App field it owns.
func TestLiveMsgType_WitnessIsNarrow(t *testing.T) {
	dsRegister()
	if LiveMsgTypeOf[any]() != nil || LiveMsgTypeOf[SkyADT]() != nil {
		t.Fatalf("an `any` or rt.SkyADT Msg type must give no witness")
	}
	if got := liveMsgTypeAdt("rt.dsTest_Msg"); got != "" {
		t.Fatalf("a plain string must not be a witness, got %q", got)
	}
	type unregistered interface{ SkyVariantTag() int }
	if got := liveMsgTypeAdt(LiveMsgTypeOf[unregistered]()); got != "" {
		t.Fatalf("an ADT with no registered constructor must give no Msg type, got %q", got)
	}
	cfg := Std_App_liveWithMsgType("rt.dsTest_Msg", map[string]any{"A": 1})
	if _, ok := cfg.(map[string]any)["MsgType"]; ok {
		t.Fatalf("a non-witness must not reach the config")
	}

	type payload struct {
		Update      any
		LiveMsgType any
	}
	app := SkyADT{SkyName: "App", Fields: []any{payload{Update: "u"}}}
	tagged := AppWithLiveMsgType(app, LiveMsgTypeOf[dsTest_Msg]())
	p := tagged.Fields[0].(payload)
	if p.Update != "u" || liveMsgTypeAdt(p.LiveMsgType) != dsMsgAdt {
		t.Fatalf("tagged App payload = %+v", p)
	}
	if app.Fields[0].(payload).LiveMsgType != nil {
		t.Fatalf("AppWithLiveMsgType changed its argument")
	}
	if got := AppWithLiveMsgType(app, "rt.dsTest_Msg"); got.Fields[0].(payload).LiveMsgType != nil {
		t.Fatalf("a non-witness was stored")
	}
	if got := AppWithLiveMsgType[any](42, LiveMsgTypeOf[dsTest_Msg]()); got != 42 {
		t.Fatalf("a non-App value must be returned unchanged, got %v", got)
	}
}

// The "unknown Msg constructor" line names a client string. A client that
// sends many long, different names must not be able to flood the log: each
// name is cut, each is logged once, and the number of lines is bounded. The
// reply stays 400.
func TestUnknownMsg_LogIsBounded(t *testing.T) {
	app := &liveApp{
		store:   newMemoryStore(30 * time.Minute),
		locker:  newSessionLocker(),
		update:  func(msg, model any) any { return SkyTuple2{V0: model, V1: cmdT{kind: "none"}} },
		view:    func(model any) any { return velement("div", nil, []any{vtext("hi")}) },
		msgTags: map[string]int{},
	}
	// This test floods one session on purpose (900 events): lift the
	// session's event rate (App.withEventRate) so the flood reaches the
	// unknown-name path it measures.
	liveEventRateOverride.Store(&[2]int{1_000_000, 1_000_000})
	t.Cleanup(func() { liveEventRateOverride.Store(nil) })
	app.store.Set("sid-flood", &liveSession{
		model:     "m",
		handlers:  map[string]any{},
		sseCh:     make(chan sseFrame, 8),
		cancelSub: make(chan struct{}),
	})
	post := func(body string) int {
		req := httptest.NewRequest(http.MethodPost, "/_sky/event", strings.NewReader(body))
		req.Header.Set("Content-Type", "application/json")
		req.Header.Set("Cookie", "sky_sid=sid-flood")
		rr := httptest.NewRecorder()
		app.handleEvent(rr, req)
		return rr.Code
	}
	long := strings.Repeat("é", 2000) // 4000 bytes, two bytes a rune
	logged := captureStderr(t, func() {
		for i := 0; i < 300; i++ {
			name := fmt.Sprintf("N%03d%s", i, long)
			if code := post(fmt.Sprintf(`{"sessionId":"sid-flood","seq":%d,"msg":%q,"args":[]}`, i+1, name)); code != http.StatusBadRequest {
				t.Fatalf("unknown name %d: status = %d, want 400", i, code)
			}
			// The same name again, and through the beacon batch.
			_ = post(fmt.Sprintf(`{"sessionId":"sid-flood","seq":%d,"msg":%q,"args":[]}`, i+1, name))
			_ = post(fmt.Sprintf(`{"sessionId":"sid-flood","batch":[{"seq":%d,"msg":%q,"args":[]}]}`, i+1, name))
		}
	})
	lines := strings.Split(strings.TrimSpace(logged), "\n")
	if len(lines) > unknownMsgDistinctMax+1 {
		t.Fatalf("%d log lines for 300 unknown names, want at most %d", len(lines), unknownMsgDistinctMax+1)
	}
	if !strings.Contains(logged, "further ones are not logged") {
		t.Fatalf("the cap must say that later names are not logged:\n%s", lines[len(lines)-1])
	}
	for _, l := range lines {
		if len(l) > 2*unknownMsgNameMax+128 {
			t.Fatalf("a log line of %d bytes: the name is not cut", len(l))
		}
		if !utf8.ValidString(l) {
			t.Fatalf("a cut name split a UTF-8 sequence: %q", l)
		}
	}
}

// `window.__sky_send(name, args, opts)` is a direct-send whatever opts are:
// the options must not travel as the handler id (an object handler id is a
// view desync on the server, not the direct-send refusal and its hint).
func TestLiveJS_SkySendWithOptionsIsADirectSend(t *testing.T) {
	got := runSkySendHarness(t, []string{
		`window.__sky_send("AuthChanged", ["tok"], { noLoader: true })`,
		`window.__sky_send("MapClicked", [1, 2])`,
	})
	want := `[{"msg":"AuthChanged","hid":"","args":["tok"]},{"msg":"MapClicked","hid":"","args":[1,2]}]`
	if got != want {
		t.Fatalf("posted events:\n got %s\nwant %s", got, want)
	}
}

// `window.__sky_send(name, args, handlerId)` with a string third argument
// still sends that handler id, and a fourth argument is the options. App
// scripts (`window.__sky_send("", [u], hid)`) and the resilience desync
// scenario (`window.__sky_send('Increment', [], 'sky-999-9.click')`) depend
// on it.
func TestLiveJS_SkySendWithStringThirdArgIsTheHandlerId(t *testing.T) {
	got := runSkySendHarness(t, []string{
		`window.__sky_send("Increment", [], "sky-999-9.click")`,
		`window.__sky_send("Picked", ["u"], "sky-1-2.change", { noLoader: true })`,
	})
	want := `[{"msg":"Increment","hid":"sky-999-9.click","args":[]},{"msg":"Picked","hid":"sky-1-2.change","args":["u"]}]`
	if got != want {
		t.Fatalf("posted events:\n got %s\nwant %s", got, want)
	}
}

// runSkySendHarness loads the Sky.Live client in a node VM, runs each JS
// call in order, and returns the posted events as [{msg, hid, args}, ...]
// JSON.
func runSkySendHarness(t *testing.T, calls []string) string {
	t.Helper()
	node := requireNode(t)
	harness := `
const vm = require("vm");
const fs = require("fs");
const src = fs.readFileSync(process.argv[2], "utf8");
const posted = [];
function Headers(h) { this.h = h || {}; }
Headers.prototype.get = function (k) { return this.h[k] === undefined ? null : this.h[k]; };
const sandbox = {
  console: { warn() {}, log() {}, error() {} },
  setTimeout: () => 0, clearTimeout() {}, setInterval: () => 0, clearInterval() {},
  sessionStorage: { getItem: () => null, setItem() {}, removeItem() {} },
  location: { pathname: "/", href: "http://x/", reload() {} },
  navigator: {},
  document: {
    readyState: "loading",
    getElementById: (id) => id === "sky-live-cfg" ? { textContent: JSON.stringify({ sid: "S", tab: "tab-A", csrf: "tok" }) } : null,
    addEventListener() {}, querySelector: () => null, querySelectorAll: () => [],
    body: null, activeElement: null, visibilityState: "visible",
  },
  EventSource: function () { this.addEventListener = () => {}; this.close = () => {}; },
  fetch: (url, init) => {
    if (init && typeof init.body === "string") posted.push(JSON.parse(init.body));
    return Promise.resolve({ ok: true, status: 200, headers: new Headers({ "X-Sky-Live": "1", "Content-Type": "text/html" }), text: async () => "<p>v</p>" });
  },
  Uint8Array, JSON, Math, Date, Promise, Object, Array, String, Number, parseInt, encodeURIComponent,
};
sandbox.window = sandbox;
sandbox.window.addEventListener = () => {};
sandbox.window.crypto = { getRandomValues: (b) => { for (let i = 0; i < b.length; i++) b[i] = i; return b; } };
vm.createContext(sandbox);
vm.runInContext(src, sandbox);
const g = (n) => vm.runInContext(n, sandbox);
g('__skyPatch = function () {}; __skyHandleResponse = function (s, a, apply) { apply(); };');
const settle = async () => { for (let i = 0; i < 8; i++) await new Promise((r) => setImmediate(r)); };
(async () => {
  for (const c of JSON.parse(process.argv[3])) {
    g(c);
    await settle();
  }
  const ev = posted.filter((b) => b.seq !== undefined && b.msg !== "");
  process.stdout.write(JSON.stringify(ev.map((b) => ({ msg: b.msg, hid: b.handlerId, args: b.args }))));
})().catch((e) => { process.stdout.write("HARNESS-ERROR " + e.stack); process.exit(1); });
`
	dir := t.TempDir()
	jsPath := dir + "/client.js"
	harnessPath := dir + "/harness.js"
	if err := os.WriteFile(jsPath, []byte(liveClientJS), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(harnessPath, []byte(harness), 0o600); err != nil {
		t.Fatal(err)
	}
	callsJSON, err := json.Marshal(calls)
	if err != nil {
		t.Fatal(err)
	}
	out, err := exec.Command(node, harnessPath, jsPath, string(callsJSON)).CombinedOutput()
	if err != nil {
		t.Fatalf("node harness failed: %v\n%s", err, out)
	}
	return strings.TrimSpace(string(out))
}
