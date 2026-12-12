//go:build !js

package rt

import (
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/rsa"
	"crypto/sha1" // #nosec G505 -- RFC 6238 codes in the test
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"math/big"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/golang-jwt/jwt/v5"
)

// ── An in-process OpenID Connect provider ────────────────────────────

type oidcGrant struct {
	nonce     string
	challenge string
	redirect  string
	claims    jwt.MapClaims // extra or replaced claims
	alg       string        // "" = RS256 with the published key
	foreign   bool          // sign with a key that is not published
}

type oidcStub struct {
	srv     *httptest.Server
	key     *rsa.PrivateKey
	foreign *rsa.PrivateKey
	mu      sync.Mutex
	grants  map[string]oidcGrant
}

func newOidcStub(t *testing.T) *oidcStub {
	t.Helper()
	k, err := rsa.GenerateKey(rand.Reader, 2048)
	if err != nil {
		t.Fatal(err)
	}
	f, _ := rsa.GenerateKey(rand.Reader, 2048)
	s := &oidcStub{key: k, foreign: f, grants: map[string]oidcGrant{}}
	mux := http.NewServeMux()
	s.srv = httptest.NewServer(mux)
	t.Cleanup(s.srv.Close)
	mux.HandleFunc("/.well-known/openid-configuration", func(w http.ResponseWriter, r *http.Request) {
		_ = json.NewEncoder(w).Encode(map[string]any{
			"issuer":                                s.srv.URL,
			"authorization_endpoint":                s.srv.URL + "/authorize",
			"token_endpoint":                        s.srv.URL + "/token",
			"jwks_uri":                              s.srv.URL + "/jwks",
			"id_token_signing_alg_values_supported": []string{"RS256"},
		})
	})
	mux.HandleFunc("/jwks", func(w http.ResponseWriter, r *http.Request) {
		_ = json.NewEncoder(w).Encode(map[string]any{"keys": []map[string]any{{
			"kty": "RSA", "kid": "k1", "use": "sig", "alg": "RS256",
			"n": base64.RawURLEncoding.EncodeToString(s.key.N.Bytes()),
			"e": base64.RawURLEncoding.EncodeToString(big.NewInt(int64(s.key.E)).Bytes()),
		}}})
	})
	mux.HandleFunc("/token", func(w http.ResponseWriter, r *http.Request) {
		_ = r.ParseForm()
		s.mu.Lock()
		g, ok := s.grants[r.PostForm.Get("code")]
		delete(s.grants, r.PostForm.Get("code"))
		s.mu.Unlock()
		sum := sha256.Sum256([]byte(r.PostForm.Get("code_verifier")))
		if !ok || base64.RawURLEncoding.EncodeToString(sum[:]) != g.challenge ||
			r.PostForm.Get("redirect_uri") != g.redirect || r.PostForm.Get("client_id") != "sky-console" {
			w.WriteHeader(http.StatusBadRequest)
			_ = json.NewEncoder(w).Encode(map[string]string{"error": "invalid_grant"})
			return
		}
		now := time.Now().Unix()
		claims := jwt.MapClaims{"iss": s.srv.URL, "aud": "sky-console", "sub": "u-1",
			"email": "ada@example.test", "email_verified": true, "nonce": g.nonce, "iat": now, "exp": now + 300}
		for k, v := range g.claims {
			if v == nil {
				delete(claims, k)
			} else {
				claims[k] = v
			}
		}
		var signed string
		switch g.alg {
		case "none":
			signed, _ = jwt.NewWithClaims(jwt.SigningMethodNone, claims).SignedString(jwt.UnsafeAllowNoneSignatureType)
		case "HS256":
			// An HMAC under the public key's bytes: the classic confusion.
			signed, _ = jwt.NewWithClaims(jwt.SigningMethodHS256, claims).SignedString(s.key.N.Bytes())
		default:
			tok := jwt.NewWithClaims(jwt.SigningMethodRS256, claims)
			tok.Header["kid"] = "k1"
			key := s.key
			if g.foreign {
				key = s.foreign
			}
			signed, _ = tok.SignedString(key)
		}
		_ = json.NewEncoder(w).Encode(map[string]string{"id_token": signed, "token_type": "Bearer"})
	})
	return s
}

// grant answers the authorize step for a redirect the console made.
func (s *oidcStub) grant(t *testing.T, location string, g oidcGrant) (code, state string) {
	t.Helper()
	u, err := url.Parse(location)
	if err != nil || !strings.HasPrefix(location, s.srv.URL+"/authorize") {
		t.Fatalf("the console must redirect to the authorize endpoint, got %q", location)
	}
	q := u.Query()
	if q.Get("code_challenge_method") != "S256" || q.Get("code_challenge") == "" || q.Get("nonce") == "" ||
		q.Get("state") == "" || q.Get("response_type") != "code" || !strings.Contains(q.Get("scope"), "openid") {
		t.Fatalf("the authorize request lacks PKCE, nonce, state or scope: %s", u.RawQuery)
	}
	if g.nonce == "" {
		g.nonce = q.Get("nonce")
	}
	if g.challenge == "" {
		g.challenge = q.Get("code_challenge")
	}
	g.redirect = q.Get("redirect_uri")
	code = oidcRandom()
	s.mu.Lock()
	s.grants[code] = g
	s.mu.Unlock()
	return code, q.Get("state")
}

func setupConsoleOidc(t *testing.T, s *oidcStub) {
	t.Helper()
	consoleAuditTo(t)
	t.Setenv("SKY_CONSOLE_AUTH", "oidc")
	t.Setenv("SKY_CONSOLE_OIDC_ISSUER", s.srv.URL)
	t.Setenv("SKY_CONSOLE_OIDC_CLIENT_ID", "sky-console")
	t.Setenv("SKY_CONSOLE_OPERATORS", "ops@example.test")
	t.Setenv("SKY_CONSOLE_TOKEN", strings.Repeat("c", 40))
	ResetConsoleAuthStateForTesting()
	t.Cleanup(ResetConsoleAuthStateForTesting)
}

// oidcSignIn runs the whole flow; it returns the callback's response.
func oidcSignIn(t *testing.T, s *oidcStub, g oidcGrant, tamper func(code, state string) (string, string)) *httptest.ResponseRecorder {
	t.Helper()
	start := httptest.NewRecorder()
	if ConsoleGate(start, httptest.NewRequest("GET", "/_sky/console/?tab=logs", nil)) {
		t.Fatal("no cookie: the gate must not admit")
	}
	if start.Code != http.StatusFound {
		t.Fatalf("a page view must start the sign-in (302), got %d: %s", start.Code, start.Body.String())
	}
	code, state := s.grant(t, start.Header().Get("Location"), g)
	if tamper != nil {
		code, state = tamper(code, state)
	}
	cb := httptest.NewRequest("GET", consoleOidcCallbackPath+"?code="+url.QueryEscape(code)+"&state="+url.QueryEscape(state), nil)
	for _, c := range start.Result().Cookies() {
		cb.AddCookie(c)
	}
	w := httptest.NewRecorder()
	handleConsoleOidcCallback(w, cb)
	return w
}

func consoleCookieOf(t *testing.T, w *httptest.ResponseRecorder) (consoleCookieClaims, *http.Cookie) {
	t.Helper()
	for _, c := range w.Result().Cookies() {
		if c.Name == consoleAuthCookieV2Name && c.Value != "" {
			claims, ok := verifyConsoleCookie(loadConsoleAuthState().signKey, c.Value)
			if !ok {
				t.Fatal("the issued console cookie does not verify")
			}
			return claims, c
		}
	}
	return consoleCookieClaims{}, nil
}

func TestConsoleOidcSignInChecksTheIDToken(t *testing.T) {
	s := newOidcStub(t)
	setupConsoleOidc(t, s)

	// An operator from the list.
	w := oidcSignIn(t, s, oidcGrant{claims: jwt.MapClaims{"email": "ops@example.test"}}, nil)
	claims, cookie := consoleCookieOf(t, w)
	if w.Code != http.StatusSeeOther || cookie == nil || claims.subject != "ops@example.test" || claims.role != consoleRoleOperator {
		t.Fatalf("operator sign-in: %d %+v", w.Code, claims)
	}
	if loc := w.Header().Get("Location"); loc != "/_sky/console/?tab=logs" {
		t.Fatalf("the sign-in must return to the page it was asked for, got %q", loc)
	}
	// Anyone else is read-only.
	w = oidcSignIn(t, s, oidcGrant{}, nil)
	if claims, _ := consoleCookieOf(t, w); claims.role != consoleRoleReadOnly || claims.subject != "ada@example.test" {
		t.Fatalf("a person not listed must be read-only: %+v", claims)
	}

	refused := []struct {
		name   string
		g      oidcGrant
		tamper func(code, state string) (string, string)
	}{
		{"another nonce", oidcGrant{nonce: "not-this-sign-in"}, nil},
		{"another audience", oidcGrant{claims: jwt.MapClaims{"aud": "someone-else"}}, nil},
		{"another issuer", oidcGrant{claims: jwt.MapClaims{"iss": "https://evil.example"}}, nil},
		{"an expired token", oidcGrant{claims: jwt.MapClaims{"exp": time.Now().Add(-time.Hour).Unix()}}, nil},
		{"no expiry", oidcGrant{claims: jwt.MapClaims{"exp": nil}}, nil},
		{"a key the issuer did not publish", oidcGrant{foreign: true}, nil},
		{"alg none", oidcGrant{alg: "none"}, nil},
		{"an HMAC under the public key", oidcGrant{alg: "HS256"}, nil},
		{"several audiences and no azp", oidcGrant{claims: jwt.MapClaims{"aud": []string{"sky-console", "other"}}}, nil},
		{"a state from another sign-in", oidcGrant{}, func(c, _ string) (string, string) { return c, "forged" }},
		{"PKCE: the code was issued for another challenge", oidcGrant{challenge: "another-challenge"}, nil},
	}
	for _, tc := range refused {
		w := oidcSignIn(t, s, tc.g, tc.tamper)
		if claims, cookie := consoleCookieOf(t, w); w.Code != http.StatusUnauthorized || cookie != nil {
			t.Errorf("%s: must be refused with no cookie, got %d %+v", tc.name, w.Code, claims)
		}
	}

	// The callback is one use: the pending cookie is cleared.
	start := httptest.NewRecorder()
	ConsoleGate(start, httptest.NewRequest("GET", "/_sky/console/", nil))
	code, state := s.grant(t, start.Header().Get("Location"), oidcGrant{})
	cb := func() *httptest.ResponseRecorder {
		r := httptest.NewRequest("GET", consoleOidcCallbackPath+"?code="+code+"&state="+state, nil)
		for _, c := range start.Result().Cookies() {
			r.AddCookie(c)
		}
		w := httptest.NewRecorder()
		handleConsoleOidcCallback(w, r)
		return w
	}
	if w := cb(); w.Code != http.StatusSeeOther {
		t.Fatalf("first callback must sign in, got %d", w.Code)
	}
	if w := cb(); w.Code != http.StatusUnauthorized {
		t.Fatalf("a replayed callback must be refused (the code is used), got %d", w.Code)
	}
}

// signedRequest builds a request with a console cookie of the role.
func signedRequest(t *testing.T, method, target, subject, role string, body string) *http.Request {
	t.Helper()
	w := httptest.NewRecorder()
	setConsoleCookieRole(w, loadConsoleAuthState().signKey, subject, role)
	r := httptest.NewRequest(method, target, strings.NewReader(body))
	if body != "" {
		r.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	}
	for _, c := range w.Result().Cookies() {
		r.AddCookie(c)
	}
	return r
}

func TestConsoleReadOnlyCannotRunAnOperatorAction(t *testing.T) {
	s := newOidcStub(t)
	setupConsoleOidc(t, s)
	_, actions := consoleAuditTo(t)
	ran := 0
	registerConsoleAction(consoleAction{name: "test.touch", title: "Touch", run: func(*http.Request, string) error {
		ran++
		return nil
	}})

	post := func(subject, role string, withToken bool) *httptest.ResponseRecorder {
		r := signedRequest(t, "POST", "/_sky/console/_action/test.touch", subject, role, "")
		form := url.Values{}
		if withToken {
			form.Set("token", consoleActionToken(r))
		}
		r2 := httptest.NewRequest("POST", r.URL.Path, strings.NewReader(form.Encode()))
		r2.Header.Set("Content-Type", "application/x-www-form-urlencoded")
		r2.Header.Set("Sec-Fetch-Site", "same-origin")
		for _, c := range r.Cookies() {
			r2.AddCookie(c)
		}
		w := httptest.NewRecorder()
		handleConsoleAction(w, r2)
		return w
	}
	if w := post("ada@example.test", consoleRoleReadOnly, true); w.Code != http.StatusForbidden || ran != 0 {
		t.Fatalf("read-only must get 403 and the action must not run: %d ran=%d", w.Code, ran)
	}
	if w := post("ops@example.test", consoleRoleOperator, false); w.Code != http.StatusForbidden || ran != 0 {
		t.Fatalf("an operator without the form token must get 403: %d ran=%d", w.Code, ran)
	}
	if w := post("ops@example.test", consoleRoleOperator, true); w.Code != http.StatusSeeOther || ran != 1 {
		t.Fatalf("an operator runs the action: %d ran=%d", w.Code, ran)
	}
	got := strings.Join(actions(), ",")
	want := "console.action.test.touch denied,console.action.test.touch denied,console.action.test.touch success"
	if got != want {
		t.Fatalf("audit: %s\nwant %s", got, want)
	}
}

// Every console action writes an event: a page view, a Msg, an API read,
// an operator action and a sign-out.
func TestConsoleEveryActionWritesAnEvent(t *testing.T) {
	s := newOidcStub(t)
	setupConsoleOidc(t, s)
	_, actions := consoleAuditTo(t)
	t.Setenv("SKY_ADMIN_TOKEN", strings.Repeat("a", 40))

	view := signedRequest(t, "GET", "/_sky/console/?tab=traces", "ops@example.test", consoleRoleOperator, "")
	if !ConsoleGate(httptest.NewRecorder(), view) {
		t.Fatal("a signed-in page view must pass")
	}
	consoleUserMsg(view, SkyADT{Tag: 0, SkyName: "SelectTab", Fields: []any{"logs"}})
	consoleUserMsg(view, SkyADT{Tag: 1, SkyName: "GlobalQuery", Fields: []any{"timeout"}})
	api := httptest.NewRequest("GET", "/_sky/console/api/logs", nil)
	api.Header.Set("Authorization", "Bearer "+strings.Repeat("a", 40))
	if !consoleAccessAllowed(httptest.NewRecorder(), api) {
		t.Fatal("the admin token must read the API")
	}
	r := signedRequest(t, "POST", "/_sky/console/_action/sessions.revokeAll", "ops@example.test", consoleRoleOperator, "")
	form := url.Values{"token": {consoleActionToken(r)}}
	r2 := httptest.NewRequest("POST", r.URL.Path, strings.NewReader(form.Encode()))
	r2.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	for _, c := range r.Cookies() {
		r2.AddCookie(c)
	}
	w := httptest.NewRecorder()
	handleConsoleAction(w, r2)
	if w.Code != http.StatusSeeOther {
		t.Fatalf("revokeAll: %d %s", w.Code, w.Body.String())
	}
	// Every cookie from before is now refused, the operator's own too.
	if ConsoleGate(httptest.NewRecorder(), view) {
		t.Fatal("after revokeAll an older cookie must be refused")
	}
	// The in-process console's loopback read writes none (its person's Msgs do).
	internal := httptest.NewRequest("GET", "/_sky/console/api/logs", nil)
	ConsoleInternalTokenInit()
	internal.Header.Set("Authorization", "Bearer "+currentConsoleInternalToken())
	if !consoleAccessAllowed(httptest.NewRecorder(), internal) {
		t.Fatal("the internal token must read the API")
	}

	got := strings.Join(actions(), ",")
	want := "console.view success,console.SelectTab success,console.GlobalQuery success,console.api.read success,console.action.sessions.revokeAll success"
	if got != want {
		t.Fatalf("audit: %s\nwant %s", got, want)
	}
}

func TestConsoleIdleTimeout(t *testing.T) {
	s := newOidcStub(t)
	setupConsoleOidc(t, s)
	t0 := time.Unix(1_900_000_000, 0)
	now := t0
	old := consoleNow
	consoleNow = func() time.Time { return now }
	defer func() { consoleNow = old }()

	r := signedRequest(t, "GET", "/_sky/console/", "ops@example.test", consoleRoleOperator, "")
	now = t0.Add(10 * time.Minute)
	if !ConsoleGate(httptest.NewRecorder(), r) {
		t.Fatal("10 minutes idle: still signed in")
	}
	// That page view was activity: 10 more minutes are fine.
	now = t0.Add(20 * time.Minute)
	if !ConsoleGate(httptest.NewRecorder(), r) {
		t.Fatal("activity must reset the idle clock")
	}
	now = t0.Add(36 * time.Minute)
	if ConsoleGate(httptest.NewRecorder(), r) {
		t.Fatal("16 minutes with no activity must end the session")
	}
	t.Setenv("SKY_CONSOLE_IDLE_TIMEOUT", "5")
	r2 := signedRequest(t, "GET", "/_sky/console/", "ops@example.test", consoleRoleOperator, "")
	now = now.Add(6 * time.Minute)
	if ConsoleGate(httptest.NewRecorder(), r2) {
		t.Fatal("SKY_CONSOLE_IDLE_TIMEOUT=5 must shorten the idle timeout")
	}
	t.Setenv("SKY_CONSOLE_IDLE_TIMEOUT", "60")
	if consoleIdleTimeout() != consoleIdleDefault {
		t.Fatal("SKY_CONSOLE_IDLE_TIMEOUT may not lengthen the idle timeout")
	}
}

// consoleTokenLogin posts the console sign-in form in production token mode.
func consoleTokenLogin(form url.Values) *httptest.ResponseRecorder {
	r := httptest.NewRequest("POST", "/_sky/console/_login", strings.NewReader(form.Encode()))
	r.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	w := httptest.NewRecorder()
	handleConsoleLogin(w, r, loadConsoleAuthState())
	return w
}

// The TOTP second factor is optional: in production, with no
// SKY_CONSOLE_TOTP_SECRET, the token alone signs in, as before #412.
// `sky audit --posture` and the startup report name the missing factor.
func TestConsoleTokenSignInWithoutATotpSecretUsesTheTokenAlone(t *testing.T) {
	consoleAuditTo(t)
	tok := strings.Repeat("t", 40)
	t.Setenv("ENV", "production")
	t.Setenv("SKY_CONSOLE_AUTH", "token")
	t.Setenv("SKY_CONSOLE_TOKEN", tok)
	t.Setenv("SKY_CONSOLE_TOTP_SECRET", "")
	ResetConsoleAuthStateForTesting()
	defer ResetConsoleAuthStateForTesting()

	w := consoleTokenLogin(url.Values{"token": {tok}, "redirect": {"/_sky/console/?tab=errors"}})
	if w.Code != http.StatusSeeOther || len(w.Result().Cookies()) == 0 {
		t.Fatalf("production with no TOTP secret must sign in with the token alone: %d %s", w.Code, w.Body.String())
	}
	if strings.Contains(w.Body.String(), `name="pending"`) {
		t.Fatal("no code form without a TOTP secret")
	}
	if w := consoleTokenLogin(url.Values{"token": {"wrong"}}); w.Code != http.StatusUnauthorized || len(w.Result().Cookies()) != 0 {
		t.Fatalf("a wrong token must still be refused: %d", w.Code)
	}
}

// With SKY_CONSOLE_TOTP_SECRET set, the token sign-in needs the code too.
func TestConsoleTokenSignInNeedsTheCodeWhenATotpSecretIsSet(t *testing.T) {
	consoleAuditTo(t)
	tok := strings.Repeat("t", 40)
	t.Setenv("ENV", "production")
	t.Setenv("SKY_CONSOLE_AUTH", "token")
	t.Setenv("SKY_CONSOLE_TOKEN", tok)
	ResetConsoleAuthStateForTesting()
	defer ResetConsoleAuthStateForTesting()
	login := consoleTokenLogin

	secret := "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP"
	t.Setenv("SKY_CONSOLE_TOTP_SECRET", secret)
	w := login(url.Values{"token": {tok}, "redirect": {"/_sky/console/?tab=errors"}})
	if w.Code != http.StatusOK || len(w.Result().Cookies()) != 0 || !strings.Contains(w.Body.String(), `name="pending"`) {
		t.Fatalf("a right token must ask for the code, with no cookie yet: %d", w.Code)
	}
	pending := between(w.Body.String(), `name="pending" value="`, `"`)
	key, _ := totpB32.DecodeString(secret)
	code := totpCode(sha1.New, key, uint64(time.Now().Unix()/30), 6)
	if w := login(url.Values{"pending": {pending}, "code": {"000000"}}); w.Code != http.StatusUnauthorized {
		t.Fatalf("a wrong code must be refused: %d", w.Code)
	}
	if w := login(url.Values{"pending": {pending}, "code": {code}}); w.Code != http.StatusUnauthorized {
		t.Fatalf("a pending token works once: %d", w.Code)
	}
	w = login(url.Values{"token": {tok}})
	pending = between(w.Body.String(), `name="pending" value="`, `"`)
	w = login(url.Values{"pending": {pending}, "code": {code}})
	if w.Code != http.StatusSeeOther || len(w.Result().Cookies()) == 0 {
		t.Fatalf("token and code must sign in: %d %s", w.Code, w.Body.String())
	}
	w = login(url.Values{"token": {tok}})
	pending = between(w.Body.String(), `name="pending" value="`, `"`)
	if w := login(url.Values{"pending": {pending}, "code": {code}}); w.Code != http.StatusUnauthorized {
		t.Fatalf("a used code must be refused: %d", w.Code)
	}
}

func between(s, a, b string) string {
	i := strings.Index(s, a)
	if i < 0 {
		return ""
	}
	s = s[i+len(a):]
	if j := strings.Index(s, b); j >= 0 {
		return s[:j]
	}
	return s
}

// An EC P-256 key from a JWKS reads, and a point not on the curve does not.
func TestOidcJwkKeys(t *testing.T) {
	k, _ := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	j := jwk{Kty: "EC", Crv: "P-256", X: base64.RawURLEncoding.EncodeToString(k.X.Bytes()), Y: base64.RawURLEncoding.EncodeToString(k.Y.Bytes())}
	if _, err := j.publicKey(); err != nil {
		t.Fatal(err)
	}
	j.Y = base64.RawURLEncoding.EncodeToString(big.NewInt(7).Bytes())
	if _, err := j.publicKey(); err == nil {
		t.Fatal("a point not on the curve must be refused")
	}
	small, _ := rsa.GenerateKey(rand.Reader, 1024)
	r := jwk{Kty: "RSA", N: base64.RawURLEncoding.EncodeToString(small.N.Bytes()), E: "AQAB"}
	if _, err := r.publicKey(); err == nil {
		t.Fatal("an RSA key under 2048 bits must be refused")
	}
}

// The Msg hook sees every Msg a request dispatches (the console sets it to
// audit each action), with the request, and never a __sky sentinel.
func TestLiveUserMsgHookSeesEveryDispatchedMsg(t *testing.T) {
	f := newDsFixture(t, nil)
	var seen []string
	f.app.userMsgHook = func(r *http.Request, msg any) bool {
		if r == nil {
			t.Error("the hook must get the request")
		}
		seen = append(seen, msgCtorName(msg))
		return true
	}
	f.post(t, `{"sessionId":"sid-ds","seq":1,"msg":"Clicked","args":[],"handlerId":"`+f.hid+`"}`)
	f.post(t, `{"sessionId":"sid-ds","seq":2,"msg":"__skySessionPing","args":[]}`)
	f.post(t, `{"sessionId":"sid-ds","seq":3,"batch":[{"seq":3,"msg":"Clicked","args":[],"handlerId":"`+f.hid+`"}]}`)
	if strings.Join(seen, ",") != "Clicked,Clicked" {
		t.Fatalf("hook saw %v, want [Clicked Clicked] (one event, one batched)", seen)
	}
}

// A Msg whose audit event cannot be written does not reach update.
func TestLiveUserMsgHookRefusalStopsTheMsg(t *testing.T) {
	f := newDsFixture(t, nil)
	f.app.userMsgHook = func(*http.Request, any) bool { return false }
	rr := f.post(t, `{"sessionId":"sid-ds","seq":1,"msg":"Clicked","args":[],"handlerId":"`+f.hid+`"}`)
	if rr.Code != http.StatusServiceUnavailable || len(f.seen()) != 0 {
		t.Fatalf("a refused Msg must answer 503 and not run: %d %v", rr.Code, f.seen())
	}
	// The session is still usable (the lock was released).
	f.app.userMsgHook = nil
	if rr := f.post(t, `{"sessionId":"sid-ds","seq":2,"msg":"Clicked","args":[],"handlerId":"`+f.hid+`"}`); rr.Code != http.StatusOK {
		t.Fatalf("the next Msg must run: %d", rr.Code)
	}
}
