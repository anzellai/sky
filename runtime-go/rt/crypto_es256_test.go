//go:build !js

package rt

import (
	"crypto/ecdsa"
	"crypto/elliptic"
	cryptorand "crypto/rand"
	"crypto/sha256"
	"crypto/x509"
	"encoding/asn1"
	"encoding/base64"
	"encoding/pem"
	"fmt"
	"math/big"
	"strings"
	"testing"
)

// ── #376: ECDSA P-256 (JWT ES256) ──

// RFC 7515 appendix A.3: the ES256 example key and JWS.
const (
	rfc7515A3Jwk    = `{"kty":"EC","crv":"P-256","x":"f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU","y":"x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0","d":"jpsQnnGQmL-YBIffH1136cspYG6-0iY7X1fCE9-E9LI"}`
	rfc7515A3PubJwk = `{"kty":"EC","crv":"P-256","x":"f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU","y":"x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0"}`
	// The JWS is written in its three parts, so a secret scanner does not read
	// the published RFC example as a live token.
	rfc7515A3Jws          = rfc7515A3JwsHeader + "." + rfc7515A3JwsPayload + "." + rfc7515A3JwsSignature
	rfc7515A3JwsHeader    = "eyJhbGciOiJFUzI1NiJ9"
	rfc7515A3JwsPayload   = "eyJpc3MiOiJqb2UiLA0KICJleHAiOjEzMDA4MTkzODAsDQogImh0dHA6Ly9leGFtcGxlLmNvbS9pc19yb290Ijp0cnVlfQ"
	rfc7515A3JwsSignature = "DtEhU3ljbEg8L38VWAfUAqOyKAM6-Xx-F4GawxaepmXFCgfTjDxw5djxLa8ISlSApmWQxfKTUJqPP3-Kg6NU1Q"
)

func es256Result(t *testing.T, r any) (any, bool) {
	t.Helper()
	res, ok := r.(SkyResult[any, any])
	if !ok {
		t.Fatalf("not a Result: %#v", r)
	}
	if res.Tag != 0 {
		return res.ErrValue, false
	}
	return res.OkValue, true
}

func es256MustBeInvalidInput(t *testing.T, what string, r any) {
	t.Helper()
	e, ok := es256Result(t, r)
	if ok {
		t.Fatalf("%s: want an InvalidInput Err, got Ok %#v", what, e)
	}
	if p3ErrKindTag(e) != errKindInvalidInput {
		t.Fatalf("%s: want InvalidInput, got %s", what, p3ErrMsg(e))
	}
}

func TestEs256Rfc7515A3VectorVerifies(t *testing.T) {
	parts := strings.Split(rfc7515A3Jws, ".")
	sig, err := base64.RawURLEncoding.DecodeString(parts[2])
	if err != nil {
		t.Fatal(err)
	}
	input := parts[0] + "." + parts[1]
	for _, key := range []string{rfc7515A3PubJwk, rfc7515A3Jwk} {
		v, ok := es256Result(t, Crypto_ecdsaP256Verify(key, input, string(sig)))
		if !ok || v != true {
			t.Fatalf("the RFC 7515 A.3 signature must verify with %s: %#v", key, v)
		}
	}
	// One flipped bit in the signing input is a plain mismatch.
	v, ok := es256Result(t, Crypto_ecdsaP256Verify(rfc7515A3PubJwk, input+"x", string(sig)))
	if !ok || v != false {
		t.Fatalf("a changed message must be Ok False: %#v", v)
	}
}

func TestEs256SignVerifiesWithGosOwnVerifier(t *testing.T) {
	priv, err := ecdsa.GenerateKey(elliptic.P256(), cryptorand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	pkcs8, _ := x509.MarshalPKCS8PrivateKey(priv)
	sec1, _ := x509.MarshalECPrivateKey(priv)
	pkix, _ := x509.MarshalPKIXPublicKey(&priv.PublicKey)
	pubPem := string(pem.EncodeToMemory(&pem.Block{Type: "PUBLIC KEY", Bytes: pkix}))
	for name, keyPem := range map[string]string{
		"PKCS#8": string(pem.EncodeToMemory(&pem.Block{Type: "PRIVATE KEY", Bytes: pkcs8})),
		"SEC 1":  string(pem.EncodeToMemory(&pem.Block{Type: "EC PRIVATE KEY", Bytes: sec1})),
		"JWK":    rfc7515A3Jwk,
	} {
		for i := 0; i < 20; i++ {
			msg := fmt.Sprintf("message %d", i)
			out, ok := es256Result(t, Crypto_ecdsaP256Sign(keyPem, msg))
			if !ok {
				t.Fatalf("%s: sign: %v", name, out)
			}
			raw := []byte(out.(string))
			if len(raw) != 64 {
				t.Fatalf("%s: the signature is %d bytes, want the 64-byte r || s", name, len(raw))
			}
			pub := &priv.PublicKey
			checkWith := pubPem
			if name == "JWK" {
				checkWith = rfc7515A3PubJwk
				k, err := es256PublicKey("t", rfc7515A3PubJwk)
				if err != nil {
					t.Fatal(err)
				}
				pub = k
			}
			d := sha256.Sum256([]byte(msg))
			r, s := new(big.Int).SetBytes(raw[:32]), new(big.Int).SetBytes(raw[32:])
			if !ecdsa.Verify(pub, d[:], r, s) {
				t.Fatalf("%s: Go's ecdsa.Verify refuses our signature", name)
			}
			v, ok := es256Result(t, Crypto_ecdsaP256Verify(checkWith, msg, string(raw)))
			if !ok || v != true {
				t.Fatalf("%s: our verifier refuses our signature: %#v", name, v)
			}
		}
	}
}

func TestEs256RefusesWrongShapes(t *testing.T) {
	// A key on another curve.
	p384, _ := ecdsa.GenerateKey(elliptic.P384(), cryptorand.Reader)
	pkix384, _ := x509.MarshalPKIXPublicKey(&p384.PublicKey)
	pkcs8384, _ := x509.MarshalPKCS8PrivateKey(p384)
	pub384 := string(pem.EncodeToMemory(&pem.Block{Type: "PUBLIC KEY", Bytes: pkix384}))
	priv384 := string(pem.EncodeToMemory(&pem.Block{Type: "PRIVATE KEY", Bytes: pkcs8384}))
	sig64 := strings.Repeat("\x01", 64)
	es256MustBeInvalidInput(t, "a P-384 public key", Crypto_ecdsaP256Verify(pub384, "m", sig64))
	es256MustBeInvalidInput(t, "a P-384 private key", Crypto_ecdsaP256Sign(priv384, "m"))
	es256MustBeInvalidInput(t, "a JWK on P-384",
		Crypto_ecdsaP256Verify(strings.Replace(rfc7515A3PubJwk, "P-256", "P-384", 1), "m", sig64))
	es256MustBeInvalidInput(t, "an RSA JWK",
		Crypto_ecdsaP256Verify(`{"kty":"RSA","n":"AQAB","e":"AQAB"}`, "m", sig64))

	// A point not on the curve: y changed by one bit.
	y, _ := base64.RawURLEncoding.DecodeString("x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0")
	y[31] ^= 1
	offCurve := strings.Replace(rfc7515A3PubJwk, "x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0",
		base64.RawURLEncoding.EncodeToString(y), 1)
	es256MustBeInvalidInput(t, "a point not on P-256", Crypto_ecdsaP256Verify(offCurve, "m", sig64))

	// A coordinate of the wrong length.
	short := strings.Replace(rfc7515A3PubJwk, `"x":"f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU"`, `"x":"f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVA"`, 1)
	es256MustBeInvalidInput(t, "a 31-byte x", Crypto_ecdsaP256Verify(short, "m", sig64))

	// A public key cannot sign, and a mismatched x / y / d is refused.
	es256MustBeInvalidInput(t, "a public JWK given to sign", Crypto_ecdsaP256Sign(rfc7515A3PubJwk, "m"))
	other, _ := ecdsa.GenerateKey(elliptic.P256(), cryptorand.Reader)
	otherD := make([]byte, 32)
	other.D.FillBytes(otherD)
	mixed := strings.Replace(rfc7515A3Jwk, "jpsQnnGQmL-YBIffH1136cspYG6-0iY7X1fCE9-E9LI",
		base64.RawURLEncoding.EncodeToString(otherD), 1)
	es256MustBeInvalidInput(t, "a JWK whose d is not its x / y", Crypto_ecdsaP256Sign(mixed, "m"))

	// An ASN.1 DER signature (what crypto/ecdsa.SignASN1 writes), and other
	// lengths, are refused, not read as a mismatch.
	parts := strings.Split(rfc7515A3Jws, ".")
	raw, _ := base64.RawURLEncoding.DecodeString(parts[2])
	der, _ := asn1.Marshal(struct{ R, S *big.Int }{new(big.Int).SetBytes(raw[:32]), new(big.Int).SetBytes(raw[32:])})
	for name, sig := range map[string]string{
		"DER":      string(der),
		"63 bytes": string(raw[:63]),
		"65 bytes": string(raw) + "\x00",
		"empty":    "",
	} {
		es256MustBeInvalidInput(t, "a "+name+" signature",
			Crypto_ecdsaP256Verify(rfc7515A3PubJwk, parts[0]+"."+parts[1], sig))
	}
	es256MustBeInvalidInput(t, "a key that is not a key", Crypto_ecdsaP256Verify("not a key", "m", sig64))
}
