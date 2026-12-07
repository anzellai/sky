//go:build !js

package rt

// The strict HS256 parser (jwt_strict.go) behind Auth.verifyToken,
// Auth.verifyTokenWith, the Sky.Spa session cookie and the Sky Console
// handshake. Each test signs a token with golang-jwt directly, so the token
// can carry exactly the header and claims under test.

import (
	"strings"
	"testing"
	"time"

	"github.com/golang-jwt/jwt/v5"
)

func p3ErrKindTag(e any) int {
	adt, ok := e.(skyErrorAdt)
	if !ok || len(adt.Fields) == 0 {
		return -1
	}
	tag, _ := adt.Fields[0].(int)
	return tag
}

func p3ErrMsg(e any) string {
	adt, ok := e.(skyErrorAdt)
	if !ok || len(adt.Fields) < 2 {
		return ""
	}
	if info, ok := adt.Fields[1].(skyErrorInfo); ok {
		return info.Message
	}
	return ""
}

func p3Sign(t *testing.T, m jwt.SigningMethod, claims jwt.MapClaims, key []byte) string {
	t.Helper()
	s, err := jwt.NewWithClaims(m, claims).SignedString(key)
	if err != nil {
		t.Fatal(err)
	}
	return s
}

func p3Result(t *testing.T, v any) SkyResult[any, any] {
	t.Helper()
	r, ok := v.(SkyResult[any, any])
	if !ok {
		t.Fatalf("want a SkyResult, got %T", v)
	}
	return r
}

// assertRefused checks the one fixed refusal: PermissionDenied with the
// fixed text, never the parser's reason.
func assertRefused(t *testing.T, what string, v any) {
	t.Helper()
	r := p3Result(t, v)
	if r.Tag != 1 {
		t.Fatalf("%s: the token was accepted", what)
	}
	if p3ErrKindTag(r.ErrValue) != errKindPermissionDenied {
		t.Fatalf("%s: want PermissionDenied, got kind %d (%s)", what, p3ErrKindTag(r.ErrValue), p3ErrMsg(r.ErrValue))
	}
	if msg := p3ErrMsg(r.ErrValue); msg != "verifyToken: invalid token" {
		t.Fatalf("%s: the refusal text must be fixed, got %q", what, msg)
	}
}

func TestVerifyTokenRefusesWeakTokens(t *testing.T) {
	key := []byte(goodSecret)
	now := time.Now()
	future := now.Add(time.Hour).Unix()
	cases := []struct {
		name string
		tok  string
	}{
		{"no exp", p3Sign(t, jwt.SigningMethodHS256, jwt.MapClaims{"sub": "u1"}, key)},
		{"HS384", p3Sign(t, jwt.SigningMethodHS384, jwt.MapClaims{"sub": "u1", "exp": future}, key)},
		{"HS512", p3Sign(t, jwt.SigningMethodHS512, jwt.MapClaims{"sub": "u1", "exp": future}, key)},
		{"expired past the leeway", p3Sign(t, jwt.SigningMethodHS256, jwt.MapClaims{"exp": now.Add(-time.Minute).Unix()}, key)},
		{"iat in the future", p3Sign(t, jwt.SigningMethodHS256, jwt.MapClaims{"exp": future, "iat": now.Add(10 * time.Minute).Unix()}, key)},
		{"alg none", "eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0.eyJzdWIiOiJ1MSIsImV4cCI6OTk5OTk5OTk5OX0."},
		{"wrong key", p3Sign(t, jwt.SigningMethodHS256, jwt.MapClaims{"exp": future}, []byte(strings.Repeat("x", 32)))},
		{"garbage", "a.b.c"},
	}
	for _, c := range cases {
		assertRefused(t, c.name, Auth_verifyToken(goodSecret, c.tok))
	}
}

func TestVerifyTokenAllowsThirtySecondsOfClockSkew(t *testing.T) {
	tok := p3Sign(t, jwt.SigningMethodHS256, jwt.MapClaims{"sub": "u1", "exp": time.Now().Add(-10 * time.Second).Unix()}, []byte(goodSecret))
	if r := p3Result(t, Auth_verifyToken(goodSecret, tok)); r.Tag != 0 {
		t.Fatalf("a token 10 s past exp is inside the 30 s leeway: %s", p3ErrMsg(r.ErrValue))
	}
}

func TestVerifyTokenAcceptsASignTokenToken(t *testing.T) {
	signed := p3Result(t, Auth_signToken(goodSecret, map[string]any{"sub": "u1"}, 3600))
	if signed.Tag != 0 {
		t.Fatal("signToken failed")
	}
	r := p3Result(t, Auth_verifyToken(goodSecret, signed.OkValue.(string)))
	if r.Tag != 0 {
		t.Fatalf("a signToken token must verify: %s", p3ErrMsg(r.ErrValue))
	}
	if r.OkValue.(map[string]any)["sub"] != "u1" {
		t.Fatalf("claims lost: %v", r.OkValue)
	}
}

func TestVerifyTokenWithChecksAudienceAndIssuer(t *testing.T) {
	future := time.Now().Add(time.Hour).Unix()
	tok := p3Sign(t, jwt.SigningMethodHS256, jwt.MapClaims{"exp": future, "aud": "app-a", "iss": "issuer-a"}, []byte(goodSecret))
	if r := p3Result(t, AuthK_verifyTokenChecked(goodSecret, "app-a", "issuer-a", tok)); r.Tag != 0 {
		t.Fatalf("matching aud/iss must verify: %s", p3ErrMsg(r.ErrValue))
	}
	if r := p3Result(t, AuthK_verifyTokenChecked(goodSecret, "", "", tok)); r.Tag != 0 {
		t.Fatalf("empty checks must not check: %s", p3ErrMsg(r.ErrValue))
	}
	assertRefused(t, "wrong audience", AuthK_verifyTokenChecked(goodSecret, "app-b", "", tok))
	assertRefused(t, "wrong issuer", AuthK_verifyTokenChecked(goodSecret, "", "issuer-b", tok))
	noAud := p3Sign(t, jwt.SigningMethodHS256, jwt.MapClaims{"exp": future}, []byte(goodSecret))
	assertRefused(t, "missing audience", AuthK_verifyTokenChecked(goodSecret, "app-a", "", noAud))
	// The JSON-value twin returns the same refusal.
	assertRefused(t, "typed twin", AuthK_verifyTokenChecked(goodSecret, "app-b", "", tok))
}

func TestConsoleJwtIsStrict(t *testing.T) {
	key := []byte(goodSecret)
	future := time.Now().Add(time.Hour).Unix()
	if _, ok := verifyConsoleJwt(p3Sign(t, jwt.SigningMethodHS256, jwt.MapClaims{"jti": "j", "exp": future}, key), key); !ok {
		t.Fatal("a good console token was refused")
	}
	if _, ok := verifyConsoleJwt(p3Sign(t, jwt.SigningMethodHS256, jwt.MapClaims{"jti": "j"}, key), key); ok {
		t.Fatal("a console token without exp was accepted")
	}
	if _, ok := verifyConsoleJwt(p3Sign(t, jwt.SigningMethodHS512, jwt.MapClaims{"jti": "j", "exp": future}, key), key); ok {
		t.Fatal("an HS512 console token was accepted")
	}
}
