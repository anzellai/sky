//go:build !js

package rt

// Minimum key sizes (v0.33.0): RS256 signing and verification need an RSA
// key of at least 2048 bits (GitHub App and service account keys are 2048), and the public exponent must be odd
// and at least 3. HS256 secrets shorter than 32 bytes are refused (the Std.Auth
// side is auth_secret_test.go; the Sky.Core.Jwt side is tests/jwt).

import (
	"crypto"
	cryptorand "crypto/rand"
	"crypto/rsa"
	"crypto/sha256"
	"crypto/x509"
	"encoding/base64"
	"encoding/pem"
	"log"
	"math/big"
	"strings"
	"sync"
	"testing"
)

func rsaKeyOf(t *testing.T, bits int) *rsa.PrivateKey {
	t.Helper()
	k, err := rsa.GenerateKey(cryptorand.Reader, bits)
	if err != nil {
		t.Fatal(err)
	}
	return k
}

func privPEM(k *rsa.PrivateKey) string {
	return string(pem.EncodeToMemory(&pem.Block{Type: "RSA PRIVATE KEY", Bytes: x509.MarshalPKCS1PrivateKey(k)}))
}

func pubPEM(t *testing.T, k *rsa.PublicKey) string {
	t.Helper()
	der, err := x509.MarshalPKIXPublicKey(k)
	if err != nil {
		t.Fatal(err)
	}
	return string(pem.EncodeToMemory(&pem.Block{Type: "PUBLIC KEY", Bytes: der}))
}

func rawSign(t *testing.T, k *rsa.PrivateKey, msg string) string {
	t.Helper()
	d := sha256.Sum256([]byte(msg))
	sig, err := rsa.SignPKCS1v15(cryptorand.Reader, k, crypto.SHA256, d[:])
	if err != nil {
		t.Fatal(err)
	}
	return base64.StdEncoding.EncodeToString(sig)
}

func TestRsaSigningNeedsA2048BitKey(t *testing.T) {
	r := p3Result(t, Crypto_rsaSha256Sign(privPEM(rsaKeyOf(t, 1024)), "m"))
	if r.Tag != 1 || p3ErrKindTag(r.ErrValue) != errKindInvalidInput || !strings.Contains(p3ErrMsg(r.ErrValue), "2048") {
		t.Fatalf("a 1024-bit signing key must be refused naming the rule: %+v", r)
	}
	// A GitHub App or service account key is 2048-bit: it must sign.
	k := rsaKeyOf(t, 2048)
	r = p3Result(t, Crypto_rsaSha256Sign(privPEM(k), "m"))
	if r.Tag != 0 {
		t.Fatalf("a 2048-bit key must sign: %s", p3ErrMsg(r.ErrValue))
	}
	if Crypto_rsaSha256Verify(pubPEM(t, &k.PublicKey), "m", r.OkValue) != true {
		t.Fatal("the 2048-bit signature did not verify")
	}
}

func TestRsaVerificationNeedsA2048BitKey(t *testing.T) {
	k2048 := rsaKeyOf(t, 2048)
	if Crypto_rsaSha256Verify(pubPEM(t, &k2048.PublicKey), "m", rawSign(t, k2048, "m")) != true {
		t.Fatal("a 2048-bit key must still verify (existing issuers)")
	}
	k1024 := rsaKeyOf(t, 1024)
	if Crypto_rsaSha256Verify(pubPEM(t, &k1024.PublicKey), "m", rawSign(t, k1024, "m")) != false {
		t.Fatal("a 1024-bit key must not verify")
	}
}

func TestRsaPublicExponentPolicy(t *testing.T) {
	n := rsaKeyOf(t, 2048).N
	for e, ok := range map[int]bool{65537: true, 3: true, 17: true, 1: false, 2: false, 65536: false} {
		err := rsaKeyPolicy(&rsa.PublicKey{N: n, E: e}, 2048)
		if (err == nil) != ok {
			t.Fatalf("exponent %d: accepted=%v, want %v (%v)", e, err == nil, ok, err)
		}
	}
	small := new(big.Int).Lsh(big.NewInt(1), 2046)
	if rsaKeyPolicy(&rsa.PublicKey{N: small, E: 65537}, 2048) == nil {
		t.Fatal("a 2047-bit modulus passed a 2048-bit floor")
	}
}

// v0.33.0: a signing key under 3072 bits still signs (GitHub App and service
// account keys are 2048 bits), but the runtime warns once that a new key
// should be 3072 bits or Ed25519. Verifying with a 2048-bit key never warns.
func TestRsaSigningKeyUnder3072WarnsOnce(t *testing.T) {
	var buf strings.Builder
	old := log.Writer()
	log.SetOutput(&buf)
	t.Cleanup(func() { log.SetOutput(old) })
	rsaSmallSignKeyWarning = sync.Once{}

	k2048 := rsaKeyOf(t, 2048)
	sig := p3Result(t, Crypto_rsaSha256Sign(privPEM(k2048), "m"))
	if sig.Tag != 0 {
		t.Fatalf("a 2048-bit key must still sign: %+v", sig)
	}
	if !strings.Contains(buf.String(), "2048 bits") || !strings.Contains(buf.String(), "3072") {
		t.Fatalf("signing with a 2048-bit key must warn that new keys are 3072 bits, logged %q", buf.String())
	}
	buf.Reset()
	p3Result(t, Crypto_rsaSha256Sign(privPEM(k2048), "m2"))
	if strings.Contains(buf.String(), "3072") {
		t.Fatalf("the warning must be once per process, warned again: %q", buf.String())
	}
	if ok, _ := Crypto_rsaSha256Verify(pubPEM(t, &k2048.PublicKey), "m", sig.OkValue).(bool); !ok {
		t.Fatalf("a 2048-bit key must still verify")
	}

	buf.Reset()
	rsaSmallSignKeyWarning = sync.Once{}
	p3Result(t, Crypto_rsaSha256Sign(privPEM(rsaKeyOf(t, 3072)), "m"))
	if strings.Contains(buf.String(), "3072") {
		t.Fatalf("a 3072-bit signing key must not warn, logged %q", buf.String())
	}
}
