//go:build !js

package rt

// console_oidc.go — Sky Console sign-in through an OpenID Connect provider
// (#412).
//
// Mode: SKY_CONSOLE_AUTH=oidc, or App.withConsoleOidc in code with
// SKY_CONSOLE_AUTH unset. The provider is any OpenID Connect issuer with
// discovery (/.well-known/openid-configuration): the authorization code
// flow with PKCE (S256), a random state and nonce kept in a signed,
// short-lived __Host-sky_console_oidc cookie, and the ID token checked
// before a console cookie is issued:
//
//   - the signature, with a key from the issuer's JWKS (RS256, RS384,
//     RS512, PS256, ES256, ES384), the algorithm the token names must be
//     one the issuer lists and never "none" or an HMAC;
//   - iss equals the issuer exactly, aud holds the client id (and azp is
//     the client id when aud holds more than one), exp is required, iat is
//     not in the future (60 s of skew);
//   - nonce equals the nonce of this sign-in.
//
// The identity is the verified email (else the subject), and its role is
// operator when the subject or the email is in App.withConsoleOperators
// (SKY_CONSOLE_OPERATORS when the code names none), else read-only. MFA is
// the identity provider's: require it there.
//
// Settings: App.withConsoleOidc { issuer, clientId } (code), else
// SKY_CONSOLE_OIDC_ISSUER and SKY_CONSOLE_OIDC_CLIENT_ID (for the hub,
// which has no code). SKY_CONSOLE_OIDC_CLIENT_SECRET is the client secret
// of a confidential client (optional: a public client with PKCE needs
// none). In production the issuer must be https.

import (
	"context"
	"crypto"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/hmac"
	"crypto/rand"
	"crypto/rsa"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math/big"
	"net/http"
	"net/url"
	"os"
	"strings"
	"sync"
	"time"

	"github.com/golang-jwt/jwt/v5"
)

const (
	consoleOidcCallbackPath = "/_sky/console/_oidc/callback"
	consoleOidcCookie       = "__Host-sky_console_oidc"
	consoleOidcPendingTTL   = 10 * time.Minute
	consoleOidcHTTPTimeout  = 10 * time.Second
	consoleOidcMaxBody      = 1 << 20
)

// consoleOidcAlgs are the ID token algorithms the console accepts.
var consoleOidcAlgs = []string{"RS256", "RS384", "RS512", "PS256", "PS384", "PS512", "ES256", "ES384"}

type consoleOidcConf struct {
	issuer    string
	clientID  string
	secret    string
	operators []string
}

// consoleOidcConfig reads the settings (code first, then the environment).
func consoleOidcConfig() (consoleOidcConf, bool) {
	s := AppSecurityConfig()
	c := consoleOidcConf{secret: strings.TrimSpace(os.Getenv("SKY_CONSOLE_OIDC_CLIENT_SECRET"))}
	if s.ConsoleOidcSet {
		c.issuer, c.clientID = s.ConsoleOidcIssuer, s.ConsoleOidcClientID
	} else {
		c.issuer = strings.TrimSpace(os.Getenv("SKY_CONSOLE_OIDC_ISSUER"))
		c.clientID = strings.TrimSpace(os.Getenv("SKY_CONSOLE_OIDC_CLIENT_ID"))
	}
	if s.ConsoleOperatorsSet {
		c.operators = s.ConsoleOperators
	} else if raw := strings.TrimSpace(os.Getenv("SKY_CONSOLE_OPERATORS")); raw != "" {
		for _, o := range strings.Split(raw, ",") {
			if o = strings.TrimSpace(o); o != "" {
				c.operators = append(c.operators, o)
			}
		}
	}
	c.issuer = strings.TrimRight(c.issuer, "/")
	return c, c.issuer != "" && c.clientID != ""
}

// consoleOidcCodeConfigured: App.withConsoleOidc is in the code.
func consoleOidcCodeConfigured() bool { return AppSecurityConfig().ConsoleOidcSet }

// ── Discovery and keys ───────────────────────────────────────────────

type oidcProvider struct {
	Issuer        string   `json:"issuer"`
	AuthEndpoint  string   `json:"authorization_endpoint"`
	TokenEndpoint string   `json:"token_endpoint"`
	JwksURI       string   `json:"jwks_uri"`
	Algs          []string `json:"id_token_signing_alg_values_supported"`
	fetched       time.Time
	keys          map[string]crypto.PublicKey
	keysAt        time.Time
}

var (
	oidcProvidersMu sync.Mutex
	oidcProviders   = map[string]*oidcProvider{}
)

// consoleOidcHTTP is the client for the provider: an operator-configured
// target (private addresses allowed, cloud metadata refused), no redirects
// followed (a redirect answer is an error).
var consoleOidcHTTP = newSkyClient(skyClientOptions{
	Timeout:     consoleOidcHTTPTimeout,
	Transport:   newSkyFixedTransport(egressRuleOperator, nil),
	NoRedirects: true,
})

func oidcGetJSON(ctx context.Context, u string, out any) error {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, u, nil)
	if err != nil {
		return err
	}
	req.Header.Set("Accept", "application/json")
	resp, err := consoleOidcHTTP.Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return fmt.Errorf("%s answered %d", u, resp.StatusCode)
	}
	return json.NewDecoder(io.LimitReader(resp.Body, consoleOidcMaxBody)).Decode(out)
}

// oidcCheckURL: https, or http to a loopback host outside production.
func oidcCheckURL(raw string) error {
	u, err := url.Parse(raw)
	if err != nil || u.Host == "" {
		return fmt.Errorf("%q is not an absolute URL", raw)
	}
	if u.Scheme == "https" {
		return nil
	}
	if u.Scheme == "http" && !productionFromEnv() && isLoopbackHost(u.Hostname()) {
		return nil
	}
	return fmt.Errorf("%q must be https", raw)
}

// oidcProviderFor reads (and caches for an hour) the issuer's discovery.
func oidcProviderFor(ctx context.Context, issuer string) (*oidcProvider, error) {
	oidcProvidersMu.Lock()
	p := oidcProviders[issuer]
	oidcProvidersMu.Unlock()
	if p != nil && time.Since(p.fetched) < time.Hour {
		return p, nil
	}
	if err := oidcCheckURL(issuer); err != nil {
		return nil, fmt.Errorf("the issuer %v", err)
	}
	var d oidcProvider
	if err := oidcGetJSON(ctx, issuer+"/.well-known/openid-configuration", &d); err != nil {
		return nil, fmt.Errorf("discovery: %v", err)
	}
	if d.Issuer != issuer {
		return nil, fmt.Errorf("discovery names the issuer %q, not %q", d.Issuer, issuer)
	}
	for _, u := range []string{d.AuthEndpoint, d.TokenEndpoint, d.JwksURI} {
		if err := oidcCheckURL(u); err != nil {
			return nil, fmt.Errorf("discovery: %v", err)
		}
	}
	d.fetched = time.Now()
	oidcProvidersMu.Lock()
	oidcProviders[issuer] = &d
	oidcProvidersMu.Unlock()
	return &d, nil
}

type jwk struct {
	Kty string `json:"kty"`
	Kid string `json:"kid"`
	Use string `json:"use"`
	N   string `json:"n"`
	E   string `json:"e"`
	Crv string `json:"crv"`
	X   string `json:"x"`
	Y   string `json:"y"`
}

func (k jwk) publicKey() (crypto.PublicKey, error) {
	d := base64.RawURLEncoding
	switch k.Kty {
	case "RSA":
		n, err1 := d.DecodeString(k.N)
		e, err2 := d.DecodeString(k.E)
		if err1 != nil || err2 != nil || len(e) > 4 {
			return nil, errors.New("bad RSA key")
		}
		pub := &rsa.PublicKey{N: new(big.Int).SetBytes(n), E: int(new(big.Int).SetBytes(e).Int64())}
		if pub.N.BitLen() < 2048 {
			return nil, errors.New("an RSA key under 2048 bits")
		}
		return pub, nil
	case "EC":
		var c elliptic.Curve
		switch k.Crv {
		case "P-256":
			c = elliptic.P256()
		case "P-384":
			c = elliptic.P384()
		default:
			return nil, errors.New("unsupported curve " + k.Crv)
		}
		x, err1 := d.DecodeString(k.X)
		y, err2 := d.DecodeString(k.Y)
		if err1 != nil || err2 != nil {
			return nil, errors.New("bad EC key")
		}
		pub := &ecdsa.PublicKey{Curve: c, X: new(big.Int).SetBytes(x), Y: new(big.Int).SetBytes(y)}
		if !c.IsOnCurve(pub.X, pub.Y) { //nolint:staticcheck // the point is checked before use
			return nil, errors.New("an EC point not on its curve")
		}
		return pub, nil
	}
	return nil, errors.New("unsupported key type " + k.Kty)
}

// oidcKey finds a signing key by kid, reading the JWKS again (at most once
// a minute) when the kid is new: providers rotate keys.
func oidcKey(ctx context.Context, p *oidcProvider, kid string) (crypto.PublicKey, error) {
	oidcProvidersMu.Lock()
	k, ok := p.keys[kid]
	fresh := time.Since(p.keysAt) < time.Minute
	oidcProvidersMu.Unlock()
	if ok {
		return k, nil
	}
	if fresh {
		return nil, fmt.Errorf("no key %q in the issuer's JWKS", kid)
	}
	var set struct {
		Keys []jwk `json:"keys"`
	}
	if err := oidcGetJSON(ctx, p.JwksURI, &set); err != nil {
		return nil, fmt.Errorf("JWKS: %v", err)
	}
	keys := map[string]crypto.PublicKey{}
	for _, j := range set.Keys {
		if j.Use != "" && j.Use != "sig" {
			continue
		}
		if pub, err := j.publicKey(); err == nil {
			keys[j.Kid] = pub
		}
	}
	oidcProvidersMu.Lock()
	p.keys, p.keysAt = keys, time.Now()
	oidcProvidersMu.Unlock()
	if k, ok := keys[kid]; ok {
		return k, nil
	}
	return nil, fmt.Errorf("no key %q in the issuer's JWKS", kid)
}

// oidcIdentity is what a checked ID token says.
type oidcIdentity struct {
	subject string
	email   string
}

// oidcVerifyIDToken checks an ID token (see the file header).
func oidcVerifyIDToken(ctx context.Context, p *oidcProvider, conf consoleOidcConf, raw, nonce string) (oidcIdentity, error) {
	allowed := consoleOidcAlgs
	if len(p.Algs) > 0 {
		allowed = nil
		for _, a := range p.Algs {
			for _, ok := range consoleOidcAlgs {
				if a == ok {
					allowed = append(allowed, a)
				}
			}
		}
	}
	tok, err := jwt.Parse(raw, func(t *jwt.Token) (any, error) {
		kid, _ := t.Header["kid"].(string)
		return oidcKey(ctx, p, kid)
	},
		jwt.WithValidMethods(allowed),
		jwt.WithIssuer(conf.issuer),
		jwt.WithAudience(conf.clientID),
		jwt.WithExpirationRequired(),
		jwt.WithIssuedAt(),
		jwt.WithLeeway(60*time.Second),
	)
	if err != nil {
		return oidcIdentity{}, err
	}
	claims, ok := tok.Claims.(jwt.MapClaims)
	if !ok {
		return oidcIdentity{}, errors.New("the claims do not read")
	}
	got, _ := claims["nonce"].(string)
	if nonce == "" || !hmac.Equal([]byte(got), []byte(nonce)) {
		return oidcIdentity{}, errors.New("the nonce does not match this sign-in")
	}
	if aud, _ := claims.GetAudience(); len(aud) > 1 {
		if azp, _ := claims["azp"].(string); azp != conf.clientID {
			return oidcIdentity{}, errors.New("the token is for several audiences and azp is not this client")
		}
	}
	sub, _ := claims["sub"].(string)
	if strings.TrimSpace(sub) == "" {
		return oidcIdentity{}, errors.New("the token has no subject")
	}
	id := oidcIdentity{subject: sub}
	if email, _ := claims["email"].(string); email != "" {
		if verified, present := claims["email_verified"].(bool); !present || verified {
			id.email = email
		}
	}
	return id, nil
}

// role: operator when the subject or the email is listed.
func (c consoleOidcConf) roleOf(id oidcIdentity) string {
	for _, o := range c.operators {
		if o == id.subject || (id.email != "" && strings.EqualFold(o, id.email)) {
			return consoleRoleOperator
		}
	}
	return consoleRoleReadOnly
}

// ── The flow ─────────────────────────────────────────────────────────

type oidcPending struct {
	State    string `json:"s"`
	Nonce    string `json:"n"`
	Verifier string `json:"v"`
	Redirect string `json:"u"`
	Return   string `json:"r"`
	Exp      int64  `json:"e"`
}

func oidcRandom() string {
	b := make([]byte, 32)
	if _, err := rand.Read(b); err != nil {
		panic("console oidc: system RNG failed: " + err.Error())
	}
	return base64.RawURLEncoding.EncodeToString(b)
}

func oidcSignPending(key []byte, p oidcPending) string {
	b, _ := json.Marshal(p)
	body := base64.RawURLEncoding.EncodeToString(b)
	m := hmac.New(sha256.New, key)
	m.Write([]byte("console-oidc:" + body))
	return body + "." + base64.RawURLEncoding.EncodeToString(m.Sum(nil))
}

func oidcReadPending(key []byte, v string) (oidcPending, bool) {
	parts := strings.Split(v, ".")
	if len(parts) != 2 {
		return oidcPending{}, false
	}
	m := hmac.New(sha256.New, key)
	m.Write([]byte("console-oidc:" + parts[0]))
	if !hmac.Equal([]byte(base64.RawURLEncoding.EncodeToString(m.Sum(nil))), []byte(parts[1])) {
		return oidcPending{}, false
	}
	b, err := base64.RawURLEncoding.DecodeString(parts[0])
	if err != nil {
		return oidcPending{}, false
	}
	var p oidcPending
	if json.Unmarshal(b, &p) != nil || consoleNow().Unix() > p.Exp {
		return oidcPending{}, false
	}
	return p, true
}

// consoleOidcRedirectURI is the callback URL the provider sends the
// browser back to: SKY_PUBLIC_URL's origin when set, else this request's.
func consoleOidcRedirectURI(r *http.Request) string {
	if origin, ok := publicOrigin(); ok {
		return origin + consoleOidcCallbackPath
	}
	scheme := "http"
	if r.TLS != nil || (productionFromEnv() && !isLoopbackHost(hostOnly(r.Host))) {
		scheme = "https"
	}
	return scheme + "://" + r.Host + consoleOidcCallbackPath
}

func hostOnly(h string) string {
	if i := strings.LastIndex(h, ":"); i > 0 && !strings.Contains(h[i:], "]") {
		return h[:i]
	}
	return h
}

func setOidcCookie(w http.ResponseWriter, value string, maxAge int) {
	// Lax: the provider sends the browser back with a top-level
	// cross-site navigation, which a Strict cookie would not join.
	http.SetCookie(w, &http.Cookie{
		Name:     consoleOidcCookie,
		Value:    value,
		Path:     "/",
		HttpOnly: true,
		Secure:   cookieSecureFor(nil, consoleOidcCookie, http.SameSiteLaxMode),
		SameSite: http.SameSiteLaxMode,
		MaxAge:   maxAge,
	})
}

// evaluateOidcMode is the gate in oidc mode: a console cookie admits; a
// page view without one starts a sign-in at the provider.
func evaluateOidcMode(w http.ResponseWriter, r *http.Request, st *consoleAuthState) bool {
	if c, err := r.Cookie(consoleAuthCookieV2Name); err == nil {
		if _, ok := verifyConsoleCookie(st.signKey, c.Value); ok {
			return true
		}
	}
	if !consoleIsPage(r) {
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusUnauthorized)
		_, _ = io.WriteString(w, `{"status":"unauthorized","hint":"sign in to the console (OpenID Connect)"}`)
		return false
	}
	conf, ok := consoleOidcConfig()
	if !ok {
		writeConsoleOidcProblem(w, http.StatusServiceUnavailable, "OpenID Connect is not set up: App.withConsoleOidc { issuer, clientId }, or SKY_CONSOLE_OIDC_ISSUER and SKY_CONSOLE_OIDC_CLIENT_ID.")
		return false
	}
	ctx, cancel := context.WithTimeout(r.Context(), consoleOidcHTTPTimeout)
	defer cancel()
	p, err := oidcProviderFor(ctx, conf.issuer)
	if err != nil {
		logStructured("error", "console.oidc", "event", "console.oidc.discovery_failed", "error", err.Error())
		writeConsoleOidcProblem(w, http.StatusServiceUnavailable, "The identity provider cannot be reached: "+err.Error())
		return false
	}
	pend := oidcPending{
		State: oidcRandom(), Nonce: oidcRandom(), Verifier: oidcRandom(),
		Redirect: consoleOidcRedirectURI(r), Return: consoleReturnTo(r),
		Exp: consoleNow().Add(consoleOidcPendingTTL).Unix(),
	}
	sum := sha256.Sum256([]byte(pend.Verifier))
	q := url.Values{}
	q.Set("response_type", "code")
	q.Set("client_id", conf.clientID)
	q.Set("redirect_uri", pend.Redirect)
	q.Set("scope", "openid email profile")
	q.Set("state", pend.State)
	q.Set("nonce", pend.Nonce)
	q.Set("code_challenge", base64.RawURLEncoding.EncodeToString(sum[:]))
	q.Set("code_challenge_method", "S256")
	sep := "?"
	if strings.Contains(p.AuthEndpoint, "?") {
		sep = "&"
	}
	setOidcCookie(w, oidcSignPending(st.signKey, pend), int(consoleOidcPendingTTL.Seconds()))
	w.Header().Set("Cache-Control", "no-store")
	http.Redirect(w, r, p.AuthEndpoint+sep+q.Encode(), http.StatusFound)
	return false
}

func writeConsoleOidcProblem(w http.ResponseWriter, code int, msg string) {
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(code)
	_, _ = io.WriteString(w, consolePage("Sky Console — Sign-in", `<h1>Sky Console</h1><p>`+htmlEscape(msg)+`</p><p><a href="/_sky/console/">Try again</a></p>`))
}

// oidcExchange trades the code for tokens and returns the ID token.
func oidcExchange(ctx context.Context, p *oidcProvider, conf consoleOidcConf, code string, pend oidcPending) (string, error) {
	form := url.Values{}
	form.Set("grant_type", "authorization_code")
	form.Set("code", code)
	form.Set("redirect_uri", pend.Redirect)
	form.Set("client_id", conf.clientID)
	form.Set("code_verifier", pend.Verifier)
	if conf.secret != "" {
		form.Set("client_secret", conf.secret)
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, p.TokenEndpoint, strings.NewReader(form.Encode()))
	if err != nil {
		return "", err
	}
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	req.Header.Set("Accept", "application/json")
	resp, err := consoleOidcHTTP.Do(req)
	if err != nil {
		return "", err
	}
	defer resp.Body.Close()
	var out struct {
		IDToken string `json:"id_token"`
		Error   string `json:"error"`
	}
	if err := json.NewDecoder(io.LimitReader(resp.Body, consoleOidcMaxBody)).Decode(&out); err != nil {
		return "", fmt.Errorf("the token answer does not read (%d)", resp.StatusCode)
	}
	if resp.StatusCode != http.StatusOK || out.IDToken == "" {
		return "", fmt.Errorf("the token endpoint refused the code (%d %s)", resp.StatusCode, out.Error)
	}
	return out.IDToken, nil
}

// handleConsoleOidcCallback finishes the sign-in.
func handleConsoleOidcCallback(w http.ResponseWriter, r *http.Request) {
	st := loadConsoleAuthState()
	if st.mode != consoleAuthModeOidc {
		http.NotFound(w, r)
		return
	}
	deny := func(why string) {
		consoleAudit(r, "console.signIn", "", "denied", [][2]string{{"method", "oidc"}, {"reason", why}})
		recordConsoleAuthEvent(r, "denied", "")
		writeConsoleOidcProblem(w, http.StatusUnauthorized, "The sign-in was refused: "+why+".")
	}
	c, err := r.Cookie(consoleOidcCookie)
	setOidcCookie(w, "", -1) // one use
	if err != nil {
		deny("the sign-in was not started here, or it expired")
		return
	}
	pend, ok := oidcReadPending(st.signKey, c.Value)
	if !ok {
		deny("the sign-in was not started here, or it expired")
		return
	}
	q := r.URL.Query()
	if e := q.Get("error"); e != "" {
		deny("the identity provider answered " + truncateLogName(e, 64))
		return
	}
	if !hmac.Equal([]byte(q.Get("state")), []byte(pend.State)) {
		deny("the state does not match")
		return
	}
	conf, ok := consoleOidcConfig()
	if !ok {
		deny("OpenID Connect is not set up")
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 2*consoleOidcHTTPTimeout)
	defer cancel()
	p, err := oidcProviderFor(ctx, conf.issuer)
	if err != nil {
		deny("the identity provider cannot be reached")
		return
	}
	raw, err := oidcExchange(ctx, p, conf, q.Get("code"), pend)
	if err != nil {
		deny(err.Error())
		return
	}
	id, err := oidcVerifyIDToken(ctx, p, conf, raw, pend.Nonce)
	if err != nil {
		deny("the ID token does not verify: " + err.Error())
		return
	}
	subject := id.subject
	if id.email != "" {
		subject = id.email
	}
	role := conf.roleOf(id)
	if !consoleAudit(r, "console.signIn", subject, "success", [][2]string{{"method", "oidc"}, {"role", role}, {"sub", id.subject}}) {
		writeConsoleAuditUnavailable(w)
		return
	}
	setConsoleCookieRole(w, st.signKey, subject, role)
	recordConsoleAuthEvent(r, "allowed", subject)
	http.Redirect(w, r, consoleLoginDest(pend.Return), http.StatusSeeOther)
}
