//go:build sky_passkey && !js

package rt

import (
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/sha256"
	"encoding/binary"
	"encoding/json"
	"math/big"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/fxamacker/cbor/v2"
)

// softAuthenticator is a software WebAuthn authenticator: one P-256 key,
// "none" attestation, user presence and user verification set.
type softAuthenticator struct {
	rpID   string
	origin string
	key    *ecdsa.PrivateKey
	credID []byte
	handle []byte
	count  uint32
}

func newSoftAuthenticator(t *testing.T, rpID, origin string) *softAuthenticator {
	t.Helper()
	k, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	id := make([]byte, 16)
	_, _ = rand.Read(id)
	return &softAuthenticator{rpID: rpID, origin: origin, key: k, credID: id}
}

func pad32(b *big.Int) []byte {
	out := make([]byte, 32)
	b.FillBytes(out)
	return out
}

func (a *softAuthenticator) authData(attested bool) []byte {
	rp := sha256.Sum256([]byte(a.rpID))
	flags := byte(0x01 | 0x04) // UP, UV
	if attested {
		flags |= 0x40 // AT
	}
	a.count++
	out := append([]byte{}, rp[:]...)
	out = append(out, flags)
	var c [4]byte
	binary.BigEndian.PutUint32(c[:], a.count)
	out = append(out, c[:]...)
	if attested {
		out = append(out, make([]byte, 16)...) // AAGUID
		var l [2]byte
		binary.BigEndian.PutUint16(l[:], uint16(len(a.credID)))
		out = append(out, l[:]...)
		out = append(out, a.credID...)
		cose, _ := cbor.Marshal(map[int]any{1: 2, 3: -7, -1: 1, -2: pad32(a.key.X), -3: pad32(a.key.Y)})
		out = append(out, cose...)
	}
	return out
}

func clientData(typ, challenge, origin string) []byte {
	b, _ := json.Marshal(map[string]any{"type": typ, "challenge": challenge, "origin": origin, "crossOrigin": false})
	return b
}

func optionsChallenge(t *testing.T, opts string) (challenge string, userID string) {
	t.Helper()
	var o struct {
		PublicKey struct {
			Challenge string `json:"challenge"`
			User      struct {
				ID string `json:"id"`
			} `json:"user"`
		} `json:"publicKey"`
	}
	if err := json.Unmarshal([]byte(opts), &o); err != nil {
		t.Fatal(err)
	}
	return o.PublicKey.Challenge, o.PublicKey.User.ID
}

// create answers navigator.credentials.create.
func (a *softAuthenticator) create(t *testing.T, opts string) string {
	challenge, uid := optionsChallenge(t, opts)
	h, err := b64u.DecodeString(uid)
	if err != nil {
		t.Fatal(err)
	}
	a.handle = h
	att, _ := cbor.Marshal(map[string]any{"fmt": "none", "attStmt": map[string]any{}, "authData": a.authData(true)})
	resp, _ := json.Marshal(map[string]any{
		"id": b64u.EncodeToString(a.credID), "rawId": b64u.EncodeToString(a.credID), "type": "public-key",
		"clientExtensionResults": map[string]any{},
		"response": map[string]any{
			"clientDataJSON":    b64u.EncodeToString(clientData("webauthn.create", challenge, a.origin)),
			"attestationObject": b64u.EncodeToString(att),
		},
	})
	return string(resp)
}

// get answers navigator.credentials.get.
func (a *softAuthenticator) get(t *testing.T, opts string, origin string) string {
	challenge, _ := optionsChallenge(t, opts)
	ad := a.authData(false)
	cd := clientData("webauthn.get", challenge, origin)
	cdh := sha256.Sum256(cd)
	digest := sha256.Sum256(append(append([]byte{}, ad...), cdh[:]...))
	sig, err := ecdsa.SignASN1(rand.Reader, a.key, digest[:])
	if err != nil {
		t.Fatal(err)
	}
	resp, _ := json.Marshal(map[string]any{
		"id": b64u.EncodeToString(a.credID), "rawId": b64u.EncodeToString(a.credID), "type": "public-key",
		"clientExtensionResults": map[string]any{},
		"response": map[string]any{
			"clientDataJSON":    b64u.EncodeToString(cd),
			"authenticatorData": b64u.EncodeToString(ad),
			"signature":         b64u.EncodeToString(sig),
			"userHandle":        b64u.EncodeToString(a.handle),
		},
	})
	return string(resp)
}

const (
	pkRP     = "app.example.test"
	pkOrigin = "https://app.example.test"
)

func pkOrigins() []any { return []any{pkOrigin} }

func TestPasskeyRegisterAndSignInWithASoftwareAuthenticator(t *testing.T) {
	auditInstalled.Store(nil)
	d := auditOpenSqliteFile(t)
	a := newSoftAuthenticator(t, pkRP, pkOrigin)

	begin := mustOk(t, runTaskRes(t, Passkey_beginRegistration(d, pkRP, "Acme", pkOrigins(), "7", "ada@example.com")), "begin").(SkyTuple2)
	credID := mustOk(t, runTaskRes(t, Passkey_finishRegistration(d, pkRP, "Acme", pkOrigins(), begin.V0, "Laptop", a.create(t, begin.V1.(string)))), "finish").(string)
	if credID != b64u.EncodeToString(a.credID) {
		t.Fatalf("credential id %s", credID)
	}
	// The ceremony is used once.
	mustErr(t, runTaskRes(t, Passkey_finishRegistration(d, pkRP, "Acme", pkOrigins(), begin.V0, "Again", a.create(t, begin.V1.(string)))), "finish twice")

	// Sign in for a named user.
	s := mustOk(t, runTaskRes(t, Passkey_beginSignIn(d, pkRP, "Acme", pkOrigins(), "7")), "beginSignIn").(SkyTuple2)
	if uid := mustOk(t, runTaskRes(t, Passkey_finishSignIn(d, pkRP, "Acme", pkOrigins(), s.V0, a.get(t, s.V1.(string), pkOrigin))), "finishSignIn"); uid != "7" {
		t.Fatalf("sign-in user %v", uid)
	}
	// A discoverable sign-in (no user named) finds the user by its handle.
	s2 := mustOk(t, runTaskRes(t, Passkey_beginSignIn(d, pkRP, "Acme", pkOrigins(), "")), "beginSignIn discoverable").(SkyTuple2)
	if uid := mustOk(t, runTaskRes(t, Passkey_finishSignIn(d, pkRP, "Acme", pkOrigins(), s2.V0, a.get(t, s2.V1.(string), pkOrigin))), "finishSignIn discoverable"); uid != "7" {
		t.Fatalf("discoverable sign-in user %v", uid)
	}
	// Another origin is refused (phishing).
	s3 := mustOk(t, runTaskRes(t, Passkey_beginSignIn(d, pkRP, "Acme", pkOrigins(), "7")), "beginSignIn").(SkyTuple2)
	mustErr(t, runTaskRes(t, Passkey_finishSignIn(d, pkRP, "Acme", pkOrigins(), s3.V0, a.get(t, s3.V1.(string), "https://evil.example"))), "other origin")
	// A replayed sign count (a cloned authenticator) is refused.
	s4 := mustOk(t, runTaskRes(t, Passkey_beginSignIn(d, pkRP, "Acme", pkOrigins(), "7")), "beginSignIn").(SkyTuple2)
	a.count = 1
	mustErr(t, runTaskRes(t, Passkey_finishSignIn(d, pkRP, "Acme", pkOrigins(), s4.V0, a.get(t, s4.V1.(string), pkOrigin))), "sign count backwards")

	list := mustOk(t, runTaskRes(t, Passkey_list(d, "7")), "list").([]any)
	if len(list) != 1 || list[0].(SkyTuple3).V1 != "Laptop" {
		t.Fatalf("list: %v", list)
	}
	mustErr(t, runTaskRes(t, Passkey_remove(d, "8", credID)), "remove by another user")
	mustOk(t, runTaskRes(t, Passkey_remove(d, "7", credID)), "remove")
	mustErr(t, runTaskRes(t, Passkey_beginSignIn(d, pkRP, "Acme", pkOrigins(), "7")), "no passkey left")

	got := strings.Join(auditRows(t, d), "\n")
	for _, want := range []string{
		"auth.passkey.register success user:7 user:7",
		"auth.passkey.register denied",
		"auth.passkey.signIn success user:7 user:7",
		"auth.passkey.signIn denied user:7 user:7",
		"auth.passkey.remove failure user:8 user:8",
		"auth.passkey.remove success user:7 user:7",
	} {
		if !strings.Contains(got, want) {
			t.Errorf("audit trail lacks %q:\n%s", want, got)
		}
	}
	auditDbLogs.mu.Lock()
	delete(auditDbLogs.m, d.conn)
	auditDbLogs.mu.Unlock()
}

// An expired ceremony is refused.
func TestPasskeyCeremonyExpires(t *testing.T) {
	auditInstalled.Store(nil)
	d := auditOpenSqliteFile(t)
	t0 := time.Unix(1_900_000_000, 0)
	set := totpTestClock(t, t0)
	a := newSoftAuthenticator(t, pkRP, pkOrigin)
	begin := mustOk(t, runTaskRes(t, Passkey_beginRegistration(d, pkRP, "Acme", pkOrigins(), "7", "ada")), "begin").(SkyTuple2)
	set(t0.Add(6 * time.Minute))
	mustErr(t, runTaskRes(t, Passkey_finishRegistration(d, pkRP, "Acme", pkOrigins(), begin.V0, "Laptop", a.create(t, begin.V1.(string)))), "expired")
	auditDbLogs.mu.Lock()
	delete(auditDbLogs.m, d.conn)
	auditDbLogs.mu.Unlock()
}

func TestPasskeyClientScriptIsServed(t *testing.T) {
	w := httptest.NewRecorder()
	servePasskeyClient(w, httptest.NewRequest("GET", passkeyClientPath, nil))
	if w.Code != 200 || !strings.Contains(w.Body.String(), `window.Sky.island("sky-passkey"`) ||
		!strings.HasPrefix(w.Header().Get("Content-Type"), "text/javascript") {
		t.Fatalf("passkey.js: %d %s", w.Code, w.Header().Get("Content-Type"))
	}
	if strings.Contains(passkeyClientJS, "eval(") || strings.Contains(passkeyClientJS, "new Function") {
		t.Fatal("the passkey script must run under a strict CSP: no eval")
	}
}
