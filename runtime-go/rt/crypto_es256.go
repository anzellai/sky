//go:build !js

package rt

// crypto_es256.go — ECDSA over P-256 with SHA-256 (JWT "ES256", RFC 7518
// §3.4), for Sky.Core.Crypto.ecdsaP256Sign / ecdsaP256Verify and the
// Jwt.es256 / Jwt.es256Verify algorithms (#376).
//
// Only Go's own crypto/ecdsa and crypto/elliptic are used. A signature is the
// JOSE form: the 32-byte big-endian r then the 32-byte s (64 bytes), never
// ASN.1 DER. A key is PEM (PKIX "PUBLIC KEY"; PKCS#8 "PRIVATE KEY" or SEC 1
// "EC PRIVATE KEY") or a JWK ({"kty":"EC","crv":"P-256","x","y"} and "d" for
// a private key). A key on another curve, a point not on the curve, a JWK
// coordinate that is not 32 bytes and a signature that is not 64 bytes are
// InvalidInput, never a silent false. A high-S signature is accepted, as RFC
// 7518 and every issuer that signs ES256 expect.

import (
	"crypto/ecdsa"
	"crypto/elliptic"
	cryptorand "crypto/rand"
	"crypto/sha256"
	"crypto/x509"
	"encoding/base64"
	"encoding/json"
	"encoding/pem"
	"fmt"
	"math/big"
	"strings"
)

const es256CoordBytes = 32

type es256Jwk struct {
	Kty string `json:"kty"`
	Crv string `json:"crv"`
	X   string `json:"x"`
	Y   string `json:"y"`
	D   string `json:"d"`
}

func es256JwkCoord(name, field, v string) ([]byte, error) {
	b, err := base64.RawURLEncoding.DecodeString(strings.TrimRight(v, "="))
	if err != nil {
		return nil, fmt.Errorf("%s: the JWK %q is not base64url", name, field)
	}
	if len(b) != es256CoordBytes {
		return nil, fmt.Errorf("%s: the JWK %q is %d bytes; P-256 needs %d", name, field, len(b), es256CoordBytes)
	}
	return b, nil
}

func es256ParseJwk(name, text string, private bool) (*ecdsa.PrivateKey, *ecdsa.PublicKey, error) {
	var k es256Jwk
	if err := json.Unmarshal([]byte(text), &k); err != nil {
		return nil, nil, fmt.Errorf("%s: the key is not a PEM block or a JWK object", name)
	}
	if k.Kty != "EC" {
		return nil, nil, fmt.Errorf("%s: the JWK kty is %q; ES256 needs \"EC\"", name, k.Kty)
	}
	if k.Crv != "P-256" {
		return nil, nil, fmt.Errorf("%s: the JWK curve is %q; ES256 needs \"P-256\"", name, k.Crv)
	}
	x, err := es256JwkCoord(name, "x", k.X)
	if err != nil {
		return nil, nil, err
	}
	y, err := es256JwkCoord(name, "y", k.Y)
	if err != nil {
		return nil, nil, err
	}
	pub, err := ecdsa.ParseUncompressedPublicKey(elliptic.P256(), append(append([]byte{4}, x...), y...))
	if err != nil {
		return nil, nil, fmt.Errorf("%s: the JWK point is not on P-256", name)
	}
	if !private {
		return nil, pub, nil
	}
	if k.D == "" {
		return nil, nil, fmt.Errorf("%s: the JWK has no \"d\": a public key cannot sign", name)
	}
	d, err := es256JwkCoord(name, "d", k.D)
	if err != nil {
		return nil, nil, err
	}
	priv, err := ecdsa.ParseRawPrivateKey(elliptic.P256(), d)
	if err != nil {
		return nil, nil, fmt.Errorf("%s: the JWK \"d\" is not a P-256 private key", name)
	}
	if !priv.PublicKey.Equal(pub) {
		return nil, nil, fmt.Errorf("%s: the JWK \"x\" / \"y\" are not the public key of its \"d\"", name)
	}
	return priv, pub, nil
}

func es256Curve(name string, c elliptic.Curve) error {
	if c != elliptic.P256() {
		return fmt.Errorf("%s: the key is on %s; ES256 needs P-256", name, c.Params().Name)
	}
	return nil
}

// es256PrivateKey reads a P-256 private key from PEM or a JWK.
func es256PrivateKey(name, text string) (*ecdsa.PrivateKey, error) {
	t := strings.TrimSpace(text)
	if strings.HasPrefix(t, "{") {
		priv, _, err := es256ParseJwk(name, t, true)
		return priv, err
	}
	block, _ := pem.Decode([]byte(t))
	if block == nil {
		return nil, fmt.Errorf("%s: the key is not a PEM block or a JWK object", name)
	}
	var priv *ecdsa.PrivateKey
	if k, err := x509.ParsePKCS8PrivateKey(block.Bytes); err == nil {
		ek, ok := k.(*ecdsa.PrivateKey)
		if !ok {
			return nil, fmt.Errorf("%s: the PEM key is not an EC key", name)
		}
		priv = ek
	} else if k, err := x509.ParseECPrivateKey(block.Bytes); err == nil {
		priv = k
	} else {
		return nil, fmt.Errorf("%s: could not parse the EC private key", name)
	}
	if err := es256Curve(name, priv.Curve); err != nil {
		return nil, err
	}
	return priv, nil
}

// es256PublicKey reads a P-256 public key from PEM or a JWK.
func es256PublicKey(name, text string) (*ecdsa.PublicKey, error) {
	t := strings.TrimSpace(text)
	if strings.HasPrefix(t, "{") {
		_, pub, err := es256ParseJwk(name, t, false)
		return pub, err
	}
	block, _ := pem.Decode([]byte(t))
	if block == nil {
		return nil, fmt.Errorf("%s: the key is not a PEM block or a JWK object", name)
	}
	k, err := x509.ParsePKIXPublicKey(block.Bytes)
	if err != nil {
		return nil, fmt.Errorf("%s: could not parse the public key (a point not on its curve is refused)", name)
	}
	pub, ok := k.(*ecdsa.PublicKey)
	if !ok {
		return nil, fmt.Errorf("%s: the PEM key is not an EC public key", name)
	}
	if err := es256Curve(name, pub.Curve); err != nil {
		return nil, err
	}
	return pub, nil
}

// Crypto.ecdsaP256Sign : String -> String -> Result Error String
// (PEM or JWK private key, message) → the 64-byte JOSE signature r || s
// over SHA-256(message), as raw bytes. A key that is not P-256 is
// InvalidInput.
func Crypto_ecdsaP256Sign(key any, msg any) any {
	const name = "Crypto.ecdsaP256Sign"
	priv, err := es256PrivateKey(name, AsString(key))
	if err != nil {
		return Err[any, any](ErrInvalidInput(err.Error()))
	}
	digest := sha256.Sum256([]byte(AsString(msg)))
	r, s, err := ecdsa.Sign(cryptorand.Reader, priv, digest[:])
	if err != nil {
		return Err[any, any](ErrFfi(name + ": " + err.Error()))
	}
	out := make([]byte, 2*es256CoordBytes)
	r.FillBytes(out[:es256CoordBytes])
	s.FillBytes(out[es256CoordBytes:])
	return Ok[any, any](string(out))
}

// Crypto.ecdsaP256Verify : String -> String -> String -> Result Error Bool
// (PEM or JWK public key, message, 64-byte JOSE signature) → Ok True when
// the signature is valid, Ok False when it is not. A key that is not a
// P-256 public key, a point not on the curve and a signature that is not
// 64 bytes (an ASN.1 DER signature) are InvalidInput.
func Crypto_ecdsaP256Verify(key any, msg any, sig any) any {
	const name = "Crypto.ecdsaP256Verify"
	pub, err := es256PublicKey(name, AsString(key))
	if err != nil {
		return Err[any, any](ErrInvalidInput(err.Error()))
	}
	raw := []byte(AsString(sig))
	if len(raw) != 2*es256CoordBytes {
		return Err[any, any](ErrInvalidInput(fmt.Sprintf(
			"%s: the signature is %d bytes; ES256 needs the 64-byte JOSE form r || s (RFC 7518 section 3.4), not ASN.1 DER",
			name, len(raw))))
	}
	r := new(big.Int).SetBytes(raw[:es256CoordBytes])
	s := new(big.Int).SetBytes(raw[es256CoordBytes:])
	digest := sha256.Sum256([]byte(AsString(msg)))
	return Ok[any, any](ecdsa.Verify(pub, digest[:], r, s))
}
