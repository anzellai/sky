//go:build !js

package rt

// console_access.go — Sky Console roles, operator actions, idle timeout,
// the token sign-in's second factor and the per-action audit line (#412).
//
// ROLES. A console identity is `operator` or `read-only`. Every console
// read (a tab, a filter, a search) needs read-only; every operator action
// (POST /_sky/console/_action/<name>) needs operator, checked on the request
// itself, whatever the page showed. Where the role comes from:
//
//   - token sign-in (SKY_CONSOLE_TOKEN): operator; the token is the
//     deployment's admin secret;
//   - SKY_ADMIN_TOKEN as a bearer, and the dev console on loopback: operator;
//   - App.withConsoleAuth: operator when the identity's claims carry
//     role = "operator", else read-only;
//   - OIDC: operator when the subject or the email is in
//     App.withConsoleOperators (SKY_CONSOLE_OPERATORS when the code names
//     none), else read-only.
//
// The role is signed into the console cookie.
//
// AUDIT. Every console action writes a Std.Audit event (consoleAudit):
// sign-in, sign-out, every page view and every Msg a person sends to the
// console (console.<Msg>), every API read by a browser or an admin token,
// and every operator action, allowed or denied. The in-process console's
// own loopback reads are on behalf of the person whose Msgs are audited,
// so they write none. A page view or an operator action whose event cannot
// be written does not go ahead.
//
// IDLE TIMEOUT. A console session with no activity (a page view, a Msg, an
// API read) for 15 minutes ends (PCI DSS 8.2.8). SKY_CONSOLE_IDLE_TIMEOUT
// (minutes) may only shorten it. The activity is kept in process memory
// per cookie id: another replica that has not seen the cookie counts from
// the sign-in, so it fails closed.
//
// SECOND FACTOR. In token mode a TOTP code (RFC 6238, SKY_CONSOLE_TOTP_SECRET
// in base32) follows the token when the secret is set. The factor is
// optional: without the secret the token alone signs in. In production
// the startup report (consoleSecondFactorLines) and `sky audit --posture`
// name a token-mode console with no second factor, and recommend OIDC or
// the TOTP secret.

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/base64"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"reflect"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

const (
	consoleRoleOperator = "operator"
	consoleRoleReadOnly = "read-only"
)

func consoleRoleCode(role string) string {
	if role == consoleRoleOperator {
		return "op"
	}
	return "ro"
}

func consoleRoleFromCode(code string) (string, bool) {
	switch code {
	case "op":
		return consoleRoleOperator, true
	case "ro":
		return consoleRoleReadOnly, true
	}
	return "", false
}

// ── Idle timeout ─────────────────────────────────────────────────────

const consoleIdleDefault = 15 * time.Minute

// consoleIdleTimeout is 15 minutes, or a shorter SKY_CONSOLE_IDLE_TIMEOUT
// (whole minutes, 1 or more). A longer or bad value is ignored and logged.
func consoleIdleTimeout() time.Duration {
	StackGuard()

	raw := strings.TrimSpace(os.Getenv("SKY_CONSOLE_IDLE_TIMEOUT"))
	if raw == "" {
		return consoleIdleDefault
	}
	n, err := strconv.Atoi(raw)
	if err != nil || n < 1 || time.Duration(n)*time.Minute > consoleIdleDefault {
		consoleIdleWarnOnce.Do(func() {
			logStructured("warn", "console.auth", "event", "console.idle.ignored",
				"reason", "SKY_CONSOLE_IDLE_TIMEOUT may only shorten the 15-minute idle timeout (whole minutes, 1 or more)")
		})
		return consoleIdleDefault
	}
	return time.Duration(n) * time.Minute
}

var consoleIdleWarnOnce sync.Once

// consoleActivity: cookie id -> last activity (unix seconds).
var consoleActivity consoleCookieRegistry

func activityExpiry(at int64) int64 { return at + int64(consoleIdleDefault.Seconds()) }

// consoleMarkActive records activity for a cookie.
func consoleMarkActive(c consoleCookieClaims) {
	StackGuard()

	if c.id == "" {
		return
	}
	consoleActivity.put(c.id, consoleNow().Unix(), activityExpiry)
}

// consoleIdleExpired: no activity for the idle timeout. A cookie this
// process has not seen counts from its issue time.
func consoleIdleExpired(c consoleCookieClaims, now time.Time) bool {
	last, ok := consoleActivity.get(c.id)
	if !ok {
		last = c.exp - int64(consoleAuthCookieV2MaxAge.Seconds())
	}
	return now.Unix()-last > int64(consoleIdleTimeout().Seconds())
}

// consoleRevokedBefore: every cookie issued before this unix time is
// refused (the operator action "end every console session").
var consoleRevokedBefore atomic.Int64

// ── Who is asking ────────────────────────────────────────────────────

// consoleIdentityOf names the identity and role of a request that passed
// the gate.
func consoleIdentityOf(r *http.Request) (subject, role string) {
	if c, err := r.Cookie(consoleAuthCookieV2Name); err == nil {
		if claims, ok := verifyConsoleCookie(loadConsoleAuthState().signKey, c.Value); ok {
			role := claims.role
			if role == "" {
				role = consoleRoleReadOnly
			}
			return claims.subject, role
		}
	}
	if consoleAdminBearer(r) {
		return "admin-token", consoleRoleOperator
	}
	st := loadConsoleAuthState()
	if st.mode == consoleAuthModeDevOpen && !isProductionMode() && !consoleMustGateNow() {
		return "dev", consoleRoleOperator
	}
	return "", consoleRoleReadOnly
}

// consoleAdminBearer: the request carries SKY_ADMIN_TOKEN.
func consoleAdminBearer(r *http.Request) bool {
	tok := bearerToken(r)
	if tok == "" {
		return false
	}
	name := skyEnvName("ADMIN_TOKEN")
	admin := skyGetenv("ADMIN_TOKEN")
	return admin != "" && usableSecret(name, admin) && safeStringEqual(tok, admin)
}

// consoleInternalBearer: the in-process console's loopback read.
func consoleInternalBearer(r *http.Request) bool {
	tok := bearerToken(r)
	it := currentConsoleInternalToken()
	return tok != "" && it != "" && usableSecret("SKY_CONSOLE_INTERNAL_TOKEN", it) && safeStringEqual(tok, it)
}

// consoleAppRole maps an App.withConsoleAuth identity to a role.
func consoleAppRole(id ConsoleIdentity) string {
	if strings.EqualFold(strings.TrimSpace(id.Claims["role"]), consoleRoleOperator) {
		return consoleRoleOperator
	}
	return consoleRoleReadOnly
}

// consoleIsPage: a GET of a console page (not the API, not the sub-app's
// own /_sky/ plumbing, not the sign-in routes).
func consoleIsPage(r *http.Request) bool {
	p := r.URL.Path
	return r.Method == http.MethodGet && strings.HasPrefix(p, "/_sky/console") &&
		!strings.HasPrefix(p, "/_sky/console/api/") && !strings.HasPrefix(p, "/_sky/console/_")
}

// consoleAfterGate runs after the gate admitted a request to the inline
// console: a page view is audited and counts as activity.
func consoleAfterGate(w http.ResponseWriter, r *http.Request) bool {
	if !consoleIsPage(r) {
		return true
	}
	sub, role := consoleIdentityOf(r)
	if c, err := r.Cookie(consoleAuthCookieV2Name); err == nil {
		if claims, ok := parseConsoleCookie(c.Value); ok {
			consoleMarkActive(claims)
		}
	}
	detail := [][2]string{{"role", role}}
	if q := r.URL.RawQuery; q != "" {
		detail = append(detail, [2]string{"query", q})
	}
	if !consoleAudit(r, "console.view", sub, "success", detail) {
		writeConsoleAuditUnavailable(w)
		return false
	}
	return true
}

// consoleUserMsg is the inline console's Msg hook: every Msg a person
// sends (a tab, a range, a search, a filter) is an audited action.
func consoleUserMsg(r *http.Request, msg any) bool {
	if r == nil || msg == nil {
		return true
	}
	sub, role := consoleIdentityOf(r)
	if c, err := r.Cookie(consoleAuthCookieV2Name); err == nil {
		if claims, ok := parseConsoleCookie(c.Value); ok {
			consoleMarkActive(claims)
		}
	}
	detail := [][2]string{{"role", role}}
	if args := msgArgsText(msg); args != "" {
		detail = append(detail, [2]string{"args", args})
	}
	return consoleAudit(r, "console."+msgCtorName(msg), sub, "success", detail)
}

// msgCtorName is the constructor name of a Msg value.
func msgCtorName(m any) string {
	if n, ok := m.(interface{ SkyVariantName() string }); ok {
		return n.SkyVariantName()
	}
	if a, ok := m.(SkyADT); ok && a.SkyName != "" {
		return a.SkyName
	}
	rv := reflect.ValueOf(m)
	for rv.IsValid() && (rv.Kind() == reflect.Pointer || rv.Kind() == reflect.Interface) {
		rv = rv.Elem()
	}
	if rv.IsValid() && rv.Kind() == reflect.Struct {
		if f := rv.FieldByName("SkyName"); f.IsValid() && f.Kind() == reflect.String && f.String() != "" {
			return f.String()
		}
	}
	return "Msg"
}

// msgArgsText is a short text form of a Msg's arguments (a tab name, a
// search term), at most 256 bytes.
func msgArgsText(m any) string {
	rv := reflect.ValueOf(m)
	for rv.IsValid() && (rv.Kind() == reflect.Pointer || rv.Kind() == reflect.Interface) {
		rv = rv.Elem()
	}
	if !rv.IsValid() || rv.Kind() != reflect.Struct {
		return ""
	}
	var parts []string
	if f := rv.FieldByName("Fields"); f.IsValid() && f.Kind() == reflect.Slice {
		for i := 0; i < f.Len(); i++ {
			parts = append(parts, fmt.Sprintf("%v", stackShallow(f.Index(i).Interface())))
		}
	} else {
		for i := 0; i < rv.NumField(); i++ {
			if strings.HasPrefix(rv.Type().Field(i).Name, "V") && rv.Field(i).CanInterface() {
				parts = append(parts, fmt.Sprintf("%v", stackShallow(rv.Field(i).Interface())))
			}
		}
	}
	s := strings.Join(parts, " ")
	if len(s) > 256 {
		s = s[:256]
	}
	return s
}

// ── Operator actions ─────────────────────────────────────────────────

// consoleAction is one operator action.
type consoleAction struct {
	name  string
	title string
	help  string
	field string // a form field the action takes ("" for none)
	run   func(r *http.Request, value string) error
}

var (
	consoleActionsMu sync.Mutex
	consoleActions   = map[string]consoleAction{}
)

// registerConsoleAction adds an operator action (the runtime's own, and a
// test's). A later registration of a name replaces it.
func registerConsoleAction(a consoleAction) {
	consoleActionsMu.Lock()
	consoleActions[a.name] = a
	consoleActionsMu.Unlock()
}

func consoleActionList() []consoleAction {
	StackGuard()

	consoleActionsMu.Lock()
	defer consoleActionsMu.Unlock()
	out := make([]consoleAction, 0, len(consoleActions))
	for _, a := range consoleActions {
		out = append(out, a)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].name < out[j].name })
	return out
}

func init() {
	registerConsoleAction(consoleAction{
		name:  "sessions.revokeAll",
		title: "End every console session",
		help:  "Every console cookie issued before now stops working on this replica, yours too.",
		run: func(*http.Request, string) error {
			StackGuard()

			consoleRevokedBefore.Store(consoleNow().Unix() + 1)
			return nil
		},
	})
	registerConsoleAction(consoleAction{
		name:  "ai.train.cancel",
		title: "Cancel a training run",
		help:  "Stops a Std.Ai.Train run: its trainer is told to stop, and the run is marked cancelled.",
		field: "run",
		run: func(_ *http.Request, run string) error {
			if strings.TrimSpace(run) == "" {
				return fmt.Errorf("no run named")
			}
			tag, _, e := anyResultView(AnyTaskRun(Ai_trainCancel(run)))
			if tag != 0 {
				return fmt.Errorf("%v", stackShallow(e))
			}
			return nil
		},
	})
}

// consoleActionToken is the form token of an operator action: an HMAC of
// the console cookie id, so a form from another page or another session
// does not run.
func consoleActionToken(r *http.Request) string {
	StackGuard()

	id := ""
	if c, err := r.Cookie(consoleAuthCookieV2Name); err == nil {
		if claims, ok := parseConsoleCookie(c.Value); ok {
			id = claims.id
		}
	}
	m := hmac.New(sha256.New, loadConsoleAuthState().signKey)
	m.Write([]byte("console-action:" + id))
	return base64.RawURLEncoding.EncodeToString(m.Sum(nil))
}

// consoleSameOrigin: a state-changing request must come from a page of this
// origin (Sec-Fetch-Site, else Origin), as the CSRF defence of the actions.
func consoleSameOrigin(r *http.Request) bool {
	if s := r.Header.Get("Sec-Fetch-Site"); s != "" {
		return s == "same-origin"
	}
	if o := r.Header.Get("Origin"); o != "" {
		u, err := url.Parse(o)
		return err == nil && strings.EqualFold(u.Host, r.Host)
	}
	// No browser signal: a script with a cookie. The form token decides.
	return true
}

// handleConsoleActions serves GET /_sky/console/_actions: the actions,
// the identity and its role.
func handleConsoleActions(w http.ResponseWriter, r *http.Request) {
	if !evaluateConsoleAuth(w, r) {
		return
	}
	sub, role := consoleIdentityOf(r)
	if !consoleAudit(r, "console.view", sub, "success", [][2]string{{"role", role}, {"page", "actions"}}) {
		writeConsoleAuditUnavailable(w)
		return
	}
	if c, err := r.Cookie(consoleAuthCookieV2Name); err == nil {
		if claims, ok := parseConsoleCookie(c.Value); ok {
			consoleMarkActive(claims)
		}
	}
	tok := consoleActionToken(r)
	var b strings.Builder
	for _, a := range consoleActionList() {
		field := ""
		if a.field != "" {
			field = fmt.Sprintf(`<input name="%s" required placeholder="%s">`, htmlEscape(a.field), htmlEscape(a.field))
		}
		disabled := ""
		if role != consoleRoleOperator {
			disabled = " disabled"
		}
		fmt.Fprintf(&b, `<form method="POST" action="/_sky/console/_action/%s"><h2>%s</h2><p>%s</p>%s<input type="hidden" name="token" value="%s"><button type="submit"%s>%s</button></form>`,
			url.PathEscape(a.name), htmlEscape(a.title), htmlEscape(a.help), field, htmlEscape(tok), disabled, htmlEscape(a.title))
	}
	note := ""
	if msg := r.URL.Query().Get("done"); msg != "" {
		note = `<p class="note">` + htmlEscape(msg) + `</p>`
	}
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.Header().Set("Cache-Control", "no-store")
	_, _ = io.WriteString(w, consolePage("Sky Console — Actions", fmt.Sprintf(
		`<h1>Operator actions</h1><p class="who">Signed in as <b>%s</b>, role <b>%s</b>. Every action is checked against your role and written to the audit trail.</p>%s%s<p><a href="/_sky/console/">Back to the console</a></p>`,
		htmlEscape(sub), htmlEscape(role), note, b.String())))
}

// handleConsoleAction serves POST /_sky/console/_action/<name>.
func handleConsoleAction(w http.ResponseWriter, r *http.Request) {
	StackGuard()

	if r.Method != http.MethodPost {
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		return
	}
	if !evaluateConsoleAuth(w, r) {
		return
	}
	name := strings.TrimPrefix(r.URL.Path, "/_sky/console/_action/")
	sub, role := consoleIdentityOf(r)
	consoleActionsMu.Lock()
	a, known := consoleActions[name]
	consoleActionsMu.Unlock()
	action := "console.action." + name
	if !known {
		consoleAudit(r, "console.action", sub, "failure", [][2]string{{"role", role}, {"name", truncateLogName(name, 64)}})
		http.NotFound(w, r)
		return
	}
	raw, ok := readRuntimeBody(w, r, consoleLoginMaxBody)
	if !ok {
		return
	}
	form, _ := url.ParseQuery(string(raw))
	value := form.Get(a.field)
	detail := [][2]string{{"role", role}}
	if a.field != "" {
		detail = append(detail, [2]string{a.field, value})
	}
	deny := func(code int, why string) {
		consoleAudit(r, action, sub, "denied", append(detail, [2]string{"reason", why}))
		w.Header().Set("Content-Type", "text/plain; charset=utf-8")
		w.WriteHeader(code)
		_, _ = io.WriteString(w, "Sky Console: "+why+"\n")
	}
	if role != consoleRoleOperator {
		deny(http.StatusForbidden, "this action needs the operator role; your role is "+role)
		return
	}
	if !consoleSameOrigin(r) || !hmac.Equal([]byte(form.Get("token")), []byte(consoleActionToken(r))) {
		deny(http.StatusForbidden, "the form is not from this console session")
		return
	}
	// The event is written before the action runs: no event, no action.
	t, e := auditLogFor(nil).reserve(action)
	if e != nil {
		writeConsoleAuditUnavailable(w)
		return
	}
	err := a.run(r, value)
	outcome := "success"
	if err != nil {
		outcome = "failure"
		detail = append(detail, [2]string{"error", err.Error()})
	}
	ev, e := newAuditEvent(sub, action, consoleAuditPath(r), outcome, clientIPOf(r), RequestIDFromContext(r.Context()), detail)
	if e == nil {
		e = t.record(ev)
	} else {
		t.release()
	}
	if e != nil {
		writeConsoleAuditUnavailable(w)
		return
	}
	done := a.title + ": done."
	if err != nil {
		done = a.title + ": failed (" + err.Error() + ")."
	}
	http.Redirect(w, r, "/_sky/console/_actions?done="+url.QueryEscape(done), http.StatusSeeOther)
}

// consolePage is the plain page frame of the console's own Go pages.
func consolePage(title, body string) string {
	return `<!DOCTYPE html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>` +
		htmlEscape(title) + `</title><style>
html,body{margin:0;background:#0b0b0f;color:#e8e8ec;font:14px/1.5 -apple-system,Segoe UI,Roboto,sans-serif}
main{max-width:640px;margin:40px auto;padding:0 16px}
h1{font-size:18px}h2{font-size:15px;margin:0 0 4px}
form{border:1px solid #2a2a33;border-radius:10px;background:#15161c;padding:16px;margin:12px 0}
input{background:#0e0e15;border:1px solid #2a2a33;border-radius:6px;padding:8px;color:#e8e8ec;margin-right:8px}
button{background:#3ECF8E;border:none;border-radius:6px;padding:8px 12px;color:#062018;font-weight:600}
button[disabled]{background:#2a2a33;color:#777}
.note{color:#3ECF8E}.who,p{color:#a0a0aa}a{color:#8ab4ff}
</style></head><body><main>` + body + `</main></body></html>`
}

// ── Token mode: the second factor ────────────────────────────────────

// consoleTotpSecret is the console's TOTP key (SKY_CONSOLE_TOTP_SECRET,
// base32). ok is false when unset; err when it does not read.
func consoleTotpSecret() (key []byte, ok bool, err error) {
	raw := strings.ToUpper(strings.ReplaceAll(strings.TrimSpace(os.Getenv("SKY_CONSOLE_TOTP_SECRET")), " ", ""))
	if raw == "" {
		return nil, false, nil
	}
	k, err := totpB32.DecodeString(strings.TrimRight(raw, "="))
	if err != nil || len(k) < 10 {
		return nil, false, fmt.Errorf("SKY_CONSOLE_TOTP_SECRET is not a base32 secret of 16 characters or more")
	}
	return k, true, nil
}

// consolePendingTTL is how long the code form stays valid after the token.
const consolePendingTTL = 5 * time.Minute

var (
	consolePendingUsed consoleCookieRegistry
	consoleTotpMu      sync.Mutex
	consoleTotpLast    int64 = -1
	consoleTotpFails   []int64
)

// consolePendingToken signs "the token was right" for the code form.
func consolePendingToken(key []byte, redirect string) string {
	StackGuard()

	id := newConsoleCookieID()
	exp := consoleNow().Add(consolePendingTTL).Unix()
	payload := id + "." + strconv.FormatInt(exp, 10) + "." + base64.RawURLEncoding.EncodeToString([]byte(redirect))
	m := hmac.New(sha256.New, key)
	m.Write([]byte("console-mfa:" + payload))
	return payload + "." + base64.RawURLEncoding.EncodeToString(m.Sum(nil))
}

// consoleCheckPending verifies a pending token once.
func consoleCheckPending(key []byte, tok string) (redirect string, ok bool) {
	StackGuard()

	parts := strings.Split(tok, ".")
	if len(parts) != 4 {
		return "", false
	}
	m := hmac.New(sha256.New, key)
	m.Write([]byte("console-mfa:" + parts[0] + "." + parts[1] + "." + parts[2]))
	if !hmac.Equal([]byte(base64.RawURLEncoding.EncodeToString(m.Sum(nil))), []byte(parts[3])) {
		return "", false
	}
	exp, err := strconv.ParseInt(parts[1], 10, 64)
	if err != nil || consoleNow().Unix() > exp {
		return "", false
	}
	if _, used := consolePendingUsed.get(parts[0]); used {
		return "", false
	}
	consolePendingUsed.put(parts[0], exp, revokedExpiry)
	r, _ := base64.RawURLEncoding.DecodeString(parts[2])
	return string(r), true
}

// consoleTotpVerify checks a console TOTP code: one step of drift, a step
// used once, 5 failures per 15 minutes per process.
func consoleTotpVerify(key []byte, code string) (bool, string) {
	StackGuard()

	consoleTotpMu.Lock()
	defer consoleTotpMu.Unlock()
	now := consoleNow()
	cut := now.Add(-mfaWindow).Unix()
	kept := consoleTotpFails[:0]
	for _, at := range consoleTotpFails {
		if at > cut {
			kept = append(kept, at)
		}
	}
	consoleTotpFails = kept
	if len(consoleTotpFails) >= mfaAttempts {
		return false, "too many wrong codes; try again later"
	}
	step := totpCodeMatches(key, code, 1, now)
	if step < 0 || step <= consoleTotpLast {
		consoleTotpFails = append(consoleTotpFails, now.Unix())
		if step >= 0 {
			return false, "that code was already used"
		}
		return false, "the code is not valid"
	}
	consoleTotpLast = step
	return true, ""
}

// renderConsoleCodePage is the second step of the token sign-in.
func renderConsoleCodePage(pending, hint string) string {
	h := ""
	if hint != "" {
		h = `<p class="note">` + htmlEscape(hint) + `</p>`
	}
	return consolePage("Sky Console — Code", `<h1>Sky Console</h1><p>Enter the 6-digit code from your authenticator app.</p>`+h+
		`<form method="POST" action="/_sky/console/_login" autocomplete="off"><input name="code" inputmode="numeric" pattern="[0-9 ]*" required autofocus autocomplete="one-time-code"><input type="hidden" name="pending" value="`+
		htmlEscape(pending)+`"><button type="submit">Sign in</button></form>`)
}
