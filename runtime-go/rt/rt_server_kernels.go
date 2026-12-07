//go:build !js

package rt

// rt_server_kernels.go — kernels split out of rt.go so the Sky.Spa CLIENT
// target (GOOS=js GOARCH=wasm, TinyGo) does not import server-only stdlib
// packages that TinyGo cannot compile: os/exec (subprocess), crypto/rsa +
// crypto/x509 + encoding/pem (RSA/JWT). These are genuine server effects — a
// browser client runs no subprocess and holds no RSA signing key — so their
// ABSENCE from the client build is correct, not a stub. The SERVER build
// (//go:build !js) compiles them here byte-for-byte as before; moving a
// function between files in the same package changes nothing the server emits.

import (
	"crypto"
	cryptorand "crypto/rand"
	"crypto/rsa"
	"crypto/sha256"
	"crypto/x509"
	"encoding/base64"
	"encoding/pem"
	"fmt"
	"log"
	"os/exec"
	"sync"
)

// ═══════════════════════════════════════════════════════════
// Process (subprocess execution — server only)
// ═══════════════════════════════════════════════════════════

func Process_run(cmd any, args any) any {
	spaForgeKernel("Process_run")
	return func() any {
		cmdStr := fmt.Sprintf("%v", stackShallow(cmd))
		argList := AsList(args)
		strArgs := make([]string, len(argList))
		for i, a := range argList {
			strArgs[i] = fmt.Sprintf("%v", stackShallow(a))
		}
		c := exec.Command(cmdStr, strArgs...) // #nosec G204 -- Process.run / spawn: the program and arguments the Sky program chose, no shell
		out, err := c.CombinedOutput()
		if err != nil {
			return Err[any, any](ErrIo(fmt.Sprintf("%s: %v", string(out), err)))
		}
		return Ok[any, any](string(out))
	}
}

// ═══════════════════════════════════════════════════════════
// Crypto — RSA/PKCS (PEM key parsing + RSASSA-PKCS1-v1_5, server only)
// ═══════════════════════════════════════════════════════════

// RSA key floor (v0.33.0). Signing and verifying keys must be at least 2048
// bits (NIST SP 800-57: acceptable to 2030). 2048 is the floor, not 3072,
// because the keys RS256 exists for (GitHub App private keys, Google service
// account keys) are 2048-bit and the caller cannot choose their size; new
// keys should be 3072 bits or Ed25519 (Jwt.eddsa). A signing key under
// rsaRecommendedSignBits still signs, with a warning once per process
// (warnSmallRsaSignKey). Sky itself never generates an RSA key. The public
// exponent must be odd and at least 3 (65537 is the usual value).
const (
	rsaMinSignBits         = 2048
	rsaMinVerifyBits       = 2048
	rsaRecommendedSignBits = 3072
)

// rsaSmallSignKeyWarning makes the small-signing-key warning once per process.
var rsaSmallSignKeyWarning sync.Once

// warnSmallRsaSignKey logs once when a key under rsaRecommendedSignBits signs.
func warnSmallRsaSignKey(bits int) {
	StackGuard()

	if bits >= rsaRecommendedSignBits {
		return
	}
	rsaSmallSignKeyWarning.Do(func() {
		log.Printf("[sky.crypto] WARNING: an RSA signing key of %d bits is in use (Jwt.rs256 / Crypto.rsaSha256Sign). "+
			"It still signs, but a new key should be %d bits or more "+
			"(openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:3072), or use Jwt.eddsa (Ed25519).", bits, rsaRecommendedSignBits)
	})
}

// rsaKeyPolicy refuses a key under minBits or with a bad public exponent.
func rsaKeyPolicy(pub *rsa.PublicKey, minBits int) error {
	if pub == nil || pub.N == nil {
		return fmt.Errorf("no RSA key")
	}
	if bits := pub.N.BitLen(); bits < minBits {
		return fmt.Errorf("the RSA key is %d bits; at least %d bits are required", bits, minBits)
	}
	if pub.E < 3 || pub.E%2 == 0 {
		return fmt.Errorf("the RSA public exponent %d is not allowed; it must be odd and at least 3 (65537 is usual)", pub.E)
	}
	return nil
}

// Crypto.rsaSha256Sign : String -> String -> Result Error String
// (PEM private key, message) → standard-base64 RSASSA-PKCS1-v1_5
// signature over the SHA-256 digest. Accepts PKCS#1 and PKCS#8 PEM
// keys. The signing key never leaves this process. A key under 2048 bits or
// with a bad public exponent is InvalidInput (rsaKeyPolicy).
func Crypto_rsaSha256Sign(pemKey any, msg any) any {
	block, _ := pem.Decode([]byte(fmt.Sprintf("%v", stackShallow(pemKey))))
	if block == nil {
		return Err[any, any](ErrFfi("Crypto.rsaSha256Sign: not a PEM-encoded key"))
	}
	var priv *rsa.PrivateKey
	if k, err := x509.ParsePKCS1PrivateKey(block.Bytes); err == nil {
		priv = k
	} else if k, err := x509.ParsePKCS8PrivateKey(block.Bytes); err == nil {
		rk, ok := k.(*rsa.PrivateKey)
		if !ok {
			return Err[any, any](ErrFfi("Crypto.rsaSha256Sign: PEM key is not RSA"))
		}
		priv = rk
	} else {
		return Err[any, any](ErrFfi("Crypto.rsaSha256Sign: could not parse the private key"))
	}
	if err := rsaKeyPolicy(&priv.PublicKey, rsaMinSignBits); err != nil {
		return Err[any, any](ErrInvalidInput("Crypto.rsaSha256Sign: " + err.Error() + " for signing"))
	}
	warnSmallRsaSignKey(priv.N.BitLen())
	digest := sha256.Sum256([]byte(fmt.Sprintf("%v", stackShallow(msg))))
	sig, err := rsa.SignPKCS1v15(cryptorand.Reader, priv, crypto.SHA256, digest[:])
	if err != nil {
		return Err[any, any](ErrFfi("Crypto.rsaSha256Sign: " + err.Error()))
	}
	return Ok[any, any](base64.StdEncoding.EncodeToString(sig))
}

// Crypto.rsaSha256Verify : String -> String -> String -> Bool
// (PEM public key, message, standard-base64 signature) → valid?
// False on any parse or verification failure, and for a key under 2048 bits
// or with a bad public exponent (rsaKeyPolicy).
func Crypto_rsaSha256Verify(pemKey any, msg any, sigB64 any) any {
	block, _ := pem.Decode([]byte(fmt.Sprintf("%v", stackShallow(pemKey))))
	if block == nil {
		return false
	}
	var pub *rsa.PublicKey
	if k, err := x509.ParsePKIXPublicKey(block.Bytes); err == nil {
		rk, ok := k.(*rsa.PublicKey)
		if !ok {
			return false
		}
		pub = rk
	} else if k, err := x509.ParsePKCS1PublicKey(block.Bytes); err == nil {
		pub = k
	} else {
		return false
	}
	if rsaKeyPolicy(pub, rsaMinVerifyBits) != nil {
		return false
	}
	sig, err := base64.StdEncoding.DecodeString(fmt.Sprintf("%v", stackShallow(sigB64)))
	if err != nil {
		return false
	}
	digest := sha256.Sum256([]byte(fmt.Sprintf("%v", stackShallow(msg))))
	return rsa.VerifyPKCS1v15(pub, crypto.SHA256, digest[:], sig) == nil
}
