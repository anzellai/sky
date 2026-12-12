//go:build !js

package rt

// jwt_strict.go — the ONE place the runtime parses a JWT.
//
// Every runtime path that accepts an HS256 token goes through
// parseHS256Strict: Std.Auth.verifyToken / verifyTokenWith (and through them
// the sliding-auth middleware and the Sky.Spa session cookie) and the Sky
// Console's deploy-platform handshake (verifyConsoleJwt). gate_jwt_parse_test.go
// fails the build when a `jwt.Parse` / `jwt.ParseWithClaims` / `jwt.NewParser`
// appears in any other runtime file, so a new verify site cannot quietly
// accept a weaker token.
//
// The rules, all enforced by golang-jwt's own validator:
//
//   - The header `alg` must be exactly HS256 (WithValidMethods). HS384, HS512,
//     `none` and every asymmetric algorithm are refused, so a token can never
//     pick its own verification method.
//   - `exp` is REQUIRED (WithExpirationRequired). A token with no expiry is a
//     credential that never ends; the runtime does not accept one.
//   - `iat`, when present, may not be in the future (WithIssuedAt).
//   - `exp` / `nbf` / `iat` are compared with a 30 s leeway, for clock skew
//     between the host that signed and the host that verifies.
//   - `aud` / `iss` are checked when the caller names them
//     (Auth.verifyTokenWith).
//
// Callers turn every failure into ONE fixed PermissionDenied text and write
// the parser's own reason to the server log only: the reason ("token is
// expired", "signature is invalid") tells an attacker which check they hit.

import (
	"strings"
	"time"

	"github.com/golang-jwt/jwt/v5"
)

// jwtStrictLeeway is the clock-skew allowance on exp / nbf / iat.
const jwtStrictLeeway = 30 * time.Second

// jwtStrictChecks names the optional claim checks. Empty means "not checked".
type jwtStrictChecks struct {
	audience string
	issuer   string
}

// parseHS256Strict verifies an HS256 token with key and returns its claims.
func parseHS256Strict(tok string, key []byte, checks jwtStrictChecks) (jwt.MapClaims, error) {
	StackGuard()
	opts := []jwt.ParserOption{
		jwt.WithValidMethods([]string{jwt.SigningMethodHS256.Alg()}),
		jwt.WithExpirationRequired(),
		jwt.WithIssuedAt(),
		jwt.WithLeeway(jwtStrictLeeway),
	}
	if checks.audience != "" {
		opts = append(opts, jwt.WithAudience(checks.audience))
	}
	if checks.issuer != "" {
		opts = append(opts, jwt.WithIssuer(checks.issuer))
	}
	claims := jwt.MapClaims{}
	parsed, err := jwt.NewParser(opts...).ParseWithClaims(tok, claims, func(t *jwt.Token) (any, error) {
		// WithValidMethods already refused every other alg; this is the
		// second lock, so a future option change cannot hand an HMAC key to
		// an asymmetric verifier.
		if t.Method != jwt.SigningMethodHS256 {
			return nil, jwt.ErrTokenSignatureInvalid
		}
		return key, nil
	})
	if err != nil {
		return nil, err
	}
	if !parsed.Valid {
		return nil, jwt.ErrTokenSignatureInvalid
	}
	return claims, nil
}

// logTokenRefused writes the parser's reason for a refused token to the
// server log. The caller's error text stays fixed.
func logTokenRefused(site string, err error) {
	reason := "invalid"
	if err != nil {
		reason = err.Error()
	}
	logStructured("warn", "auth.token-refused", "site", site, "reason", reason)
}

// oidcStrictLeeway is the clock-skew allowance on an OpenID Connect ID
// token's exp / nbf / iat (the console's OIDC sign-in, #412).
const oidcStrictLeeway = 60 * time.Second

// oidcStrictChecks names the checks on an OpenID Connect ID token. Every
// field is required: an empty issuer, audience or algorithm list refuses.
type oidcStrictChecks struct {
	issuer   string
	audience string
	algs     []string
}

// parseOIDCStrict verifies an asymmetric ID token (console_oidc.go) and
// returns its claims. The header `alg` must be one of checks.algs, and an
// HMAC or `none` is refused even when listed, so a public JWKS key can never
// be used as an HMAC secret. iss, aud and exp are required.
func parseOIDCStrict(tok string, checks oidcStrictChecks, keyFor func(kid string) (any, error)) (jwt.MapClaims, error) {
	StackGuard()
	var algs []string
	for _, a := range checks.algs {
		if a == "" || a == "none" || strings.HasPrefix(a, "HS") {
			continue
		}
		algs = append(algs, a)
	}
	if len(algs) == 0 || checks.issuer == "" || checks.audience == "" {
		return nil, jwt.ErrTokenUnverifiable
	}
	claims := jwt.MapClaims{}
	parsed, err := jwt.NewParser(
		jwt.WithValidMethods(algs),
		jwt.WithIssuer(checks.issuer),
		jwt.WithAudience(checks.audience),
		jwt.WithExpirationRequired(),
		jwt.WithIssuedAt(),
		jwt.WithLeeway(oidcStrictLeeway),
	).ParseWithClaims(tok, claims, func(t *jwt.Token) (any, error) {
		StackGuard()

		// The second lock: never hand a key to a symmetric verifier.
		if _, ok := t.Method.(*jwt.SigningMethodHMAC); ok {
			return nil, jwt.ErrTokenSignatureInvalid
		}
		kid, _ := t.Header["kid"].(string)
		return keyFor(kid)
	})
	if err != nil {
		return nil, err
	}
	if !parsed.Valid {
		return nil, jwt.ErrTokenSignatureInvalid
	}
	return claims, nil
}
