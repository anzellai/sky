// crypto_xwing.go — Std.Crypto.Kx.Hybrid: the X-Wing hybrid KEM
// (draft-connolly-cfrg-xwing-kem-11), ML-KEM-768 + X25519 combined with
// SHA3-256 (v0.32.6).
//
// Every primitive is Go's standard library: crypto/mlkem (FIPS 203),
// crypto/ecdh (X25519, RFC 7748) and crypto/sha3 (FIPS 202). This file only
// composes them as the draft specifies; it is the same composition as Go's
// own crypto/hpke MLKEM768-X25519, and the tests check it against the
// draft's vectors and against crypto/hpke. Pure Go, no cgo: it builds for
// the server and for the wasm client (App.withClientCrypto).
//
// The secret key is the draft's 32-byte decapsulation seed. It is expanded
// with SHAKE256 to 96 bytes on each use: 64 bytes for ML-KEM-768
// (d || z) and 32 for the X25519 scalar.
//
// One deliberate strictness beyond the draft: an X25519 part that is a
// low-order point (the classical shared secret would be all zeros) is
// refused, on both sides, as Std.Crypto.Kx and Go's crypto/hpke refuse it.
// The check reads only public bytes (the peer's key or the ciphertext), so
// it gives an attacker no information about the secret key. Only malformed
// or malicious inputs are affected; every honest X-Wing peer interoperates.
package rt

import (
	"crypto/ecdh"
	"crypto/mlkem"
	cryptorand "crypto/rand"
	"crypto/sha3"
	"encoding/base64"
	"errors"
	"fmt"
	"io"
)

const (
	xwingSeedLen       = 32
	xwingPublicKeyLen  = mlkem.EncapsulationKeySize768 + 32 // 1184 + 32 = 1216
	xwingCiphertextLen = mlkem.CiphertextSize768 + 32       // 1088 + 32 = 1120
)

// xwingLabel is the draft's XWingLabel, the 6 bytes `\./` `/^\`.
var xwingLabel = []byte{0x5c, 0x2e, 0x2f, 0x2f, 0x5e, 0x5c}

var errXWingLowOrder = errors.New("the X25519 part is a low-order point (the classical shared secret would be all zeros)")

// xwingKeys is an expanded decapsulation key.
type xwingKeys struct {
	dkM *mlkem.DecapsulationKey768
	skX *ecdh.PrivateKey
}

// xwingExpand is the draft's expandDecapsulationKey.
func xwingExpand(seed []byte) (xwingKeys, error) {
	if len(seed) != xwingSeedLen {
		return xwingKeys{}, fmt.Errorf("the secret key must be %d bytes, got %d", xwingSeedLen, len(seed))
	}
	expanded := make([]byte, 96)
	h := sha3.NewSHAKE256()
	_, _ = h.Write(seed)
	_, _ = h.Read(expanded)
	dkM, err := mlkem.NewDecapsulationKey768(expanded[0:64])
	if err != nil {
		return xwingKeys{}, err
	}
	skX, err := ecdh.X25519().NewPrivateKey(expanded[64:96])
	if err != nil {
		return xwingKeys{}, err
	}
	return xwingKeys{dkM: dkM, skX: skX}, nil
}

// publicKey is pk_M || pk_X (1216 bytes).
func (k xwingKeys) publicKey() []byte {
	out := make([]byte, 0, xwingPublicKeyLen)
	out = append(out, k.dkM.EncapsulationKey().Bytes()...)
	return append(out, k.skX.PublicKey().Bytes()...)
}

// xwingCombine is the draft's Combiner:
// SHA3-256(ss_M || ss_X || ct_X || pk_X || XWingLabel).
func xwingCombine(ssM, ssX, ctX, pkX []byte) []byte {
	h := sha3.New256()
	_, _ = h.Write(ssM)
	_, _ = h.Write(ssX)
	_, _ = h.Write(ctX)
	_, _ = h.Write(pkX)
	_, _ = h.Write(xwingLabel)
	return h.Sum(nil)
}

// xwingParsePublic splits and validates a 1216-byte public key. ML-KEM's
// own check refuses an encapsulation key whose coefficients are not reduced
// modulo q (FIPS 203 §7.2).
func xwingParsePublic(pk []byte) (*mlkem.EncapsulationKey768, *ecdh.PublicKey, error) {
	ekM, err := mlkem.NewEncapsulationKey768(pk[:mlkem.EncapsulationKeySize768])
	if err != nil {
		return nil, nil, err
	}
	pkX, err := ecdh.X25519().NewPublicKey(pk[mlkem.EncapsulationKeySize768:])
	if err != nil {
		return nil, nil, err
	}
	return ekM, pkX, nil
}

// xwingEncapsulateWith is the draft's Encapsulate, with the two random
// choices supplied: the ephemeral X25519 key and the ML-KEM encapsulation.
// The kernel passes fresh randomness; only the tests pass fixed values (the
// draft's EncapsulateDerand).
func xwingEncapsulateWith(pk []byte, ekX *ecdh.PrivateKey,
	encapM func(*mlkem.EncapsulationKey768) (ss, ct []byte, err error)) (ss, ct []byte, err error) {
	if len(pk) != xwingPublicKeyLen {
		return nil, nil, fmt.Errorf("the public key must be %d bytes, got %d", xwingPublicKeyLen, len(pk))
	}
	ekM, pkX, err := xwingParsePublic(pk)
	if err != nil {
		return nil, nil, err
	}
	ssX, err := ekX.ECDH(pkX)
	if err != nil {
		return nil, nil, errXWingLowOrder
	}
	ctX := ekX.PublicKey().Bytes()
	ssM, ctM, err := encapM(ekM)
	if err != nil {
		return nil, nil, err
	}
	ss = xwingCombine(ssM, ssX, ctX, pkX.Bytes())
	ct = make([]byte, 0, xwingCiphertextLen)
	ct = append(append(ct, ctM...), ctX...)
	return ss, ct, nil
}

// xwingEncapsulate draws fresh randomness from crypto/rand (in the wasm
// client, crypto.getRandomValues).
func xwingEncapsulate(pk []byte) (ss, ct []byte, err error) {
	StackGuard()
	ekX, err := ecdh.X25519().GenerateKey(cryptorand.Reader)
	if err != nil {
		return nil, nil, err
	}
	return xwingEncapsulateWith(pk, ekX, func(ek *mlkem.EncapsulationKey768) ([]byte, []byte, error) {
		s, c := ek.Encapsulate()
		return s, c, nil
	})
}

// xwingDecapsulate is the draft's Decapsulate. A modified ML-KEM ciphertext
// is rejected implicitly (FIPS 203): the result is an unrelated secret, not
// an error.
func xwingDecapsulate(seed, ct []byte) ([]byte, error) {
	if len(ct) != xwingCiphertextLen {
		return nil, fmt.Errorf("the ciphertext must be %d bytes, got %d", xwingCiphertextLen, len(ct))
	}
	keys, err := xwingExpand(seed)
	if err != nil {
		return nil, err
	}
	ctM, ctX := ct[:mlkem.CiphertextSize768], ct[mlkem.CiphertextSize768:]
	ssM, err := keys.dkM.Decapsulate(ctM)
	if err != nil {
		return nil, err
	}
	peer, err := ecdh.X25519().NewPublicKey(ctX)
	if err != nil {
		return nil, err
	}
	ssX, err := keys.skX.ECDH(peer)
	if err != nil {
		return nil, errXWingLowOrder
	}
	return xwingCombine(ssM, ssX, ctX, keys.skX.PublicKey().Bytes()), nil
}

// ─── Key types ─────────────────────────────────────────────────────

// KxHybridSecretKey is an X-Wing decapsulation key (the 32-byte seed).
// Opaque and self-redacting, like KxSecretKey.
type KxHybridSecretKey struct{ k string }

func (KxHybridSecretKey) String() string   { return "XWingSecretKey([REDACTED])" }
func (KxHybridSecretKey) GoString() string { return "XWingSecretKey([REDACTED])" }
func (KxHybridSecretKey) Format(f fmt.State, _ rune) {
	_, _ = io.WriteString(f, "XWingSecretKey([REDACTED])")
}
func (KxHybridSecretKey) MarshalJSON() ([]byte, error) { return []byte(`"[REDACTED]"`), nil }
func (KxHybridSecretKey) GobEncode() ([]byte, error)   { return nil, errKeyNotStorable }
func (*KxHybridSecretKey) GobDecode([]byte) error      { return errKeyNotStorable }

// KxHybridPublicKey is an X-Wing encapsulation key (1216 bytes, validated).
type KxHybridPublicKey struct{ k string }

func (p KxHybridPublicKey) String() string {
	return "XWingPublicKey(" + base64.StdEncoding.EncodeToString([]byte(p.k)) + ")"
}
func (p KxHybridPublicKey) MarshalJSON() ([]byte, error) {
	return []byte(`"` + base64.StdEncoding.EncodeToString([]byte(p.k)) + `"`), nil
}
func (p KxHybridPublicKey) GobEncode() ([]byte, error) { return []byte(p.k), nil }
func (p *KxHybridPublicKey) GobDecode(b []byte) error {
	if len(b) != xwingPublicKeyLen {
		return errors.New("X-Wing public key: wrong length")
	}
	if _, _, err := xwingParsePublic(b); err != nil {
		return errors.New("X-Wing public key: " + err.Error())
	}
	p.k = string(b)
	return nil
}

func asKxHybridSecret(v any) KxHybridSecretKey {
	if k, ok := v.(KxHybridSecretKey); ok {
		return k
	}
	panic(fmt.Sprintf("rt: expected an X-Wing SecretKey, got %T", stackShallow(v)))
}

func asKxHybridPublic(v any) KxHybridPublicKey {
	if k, ok := v.(KxHybridPublicKey); ok {
		return k
	}
	panic(fmt.Sprintf("rt: expected an X-Wing PublicKey, got %T", stackShallow(v)))
}

// hybridErr is an InvalidInput error in the "crypto" domain.
func hybridErr(name, code, msg string) any {
	return Err[any, any](ErrDomain(errKindInvalidInput, name+": "+msg, DomainFailure{
		Domain: "crypto", Code: code, RetryAfterMs: -1,
	}))
}

// ─── Kernels ───────────────────────────────────────────────────────

// Hybrid.generateWith : () -> Task Error SecretKey (keypair builds on it).
func Kx_hybridGenerate(_ any) any {
	return func() any {
		seed := make([]byte, xwingSeedLen)
		if _, err := cryptorand.Read(seed); err != nil {
			return Err[any, any](ErrFfi("Hybrid.keypair: " + err.Error()))
		}
		return Ok[any, any](KxHybridSecretKey{k: string(seed)})
	}
}

// Hybrid.publicKey : SecretKey -> PublicKey.
func Kx_hybridPublicKey(sk any) any {
	keys, err := xwingExpand([]byte(asKxHybridSecret(sk).k))
	if err != nil {
		// A KxHybridSecretKey is only built from 32 bytes, and any 32
		// bytes expand to a valid key pair; this path is unreachable.
		panic("rt: X-Wing key expansion failed: " + err.Error())
	}
	return KxHybridPublicKey{k: string(keys.publicKey())}
}

// Hybrid.secretKeyFromBytes : Secret -> Result Error SecretKey (32 bytes).
func Kx_hybridSecretKeyFromBytes(b any) any {
	raw := secretReveal(b)
	if len(raw) != xwingSeedLen {
		return hybridErr("Hybrid.secretKeyFromBytes", "WrongLength",
			fmt.Sprintf("an X-Wing secret key must be %d bytes, got %d", xwingSeedLen, len(raw)))
	}
	return Ok[any, any](KxHybridSecretKey{k: raw})
}

// Hybrid.secretKeyToBytes : SecretKey -> Secret (the 32-byte seed).
func Kx_hybridSecretKeyToBytes(sk any) any { return Secret{v: asKxHybridSecret(sk).k} }

// Hybrid.publicKeyFromBytes : Bytes -> Result Error PublicKey (1216 bytes,
// the ML-KEM-768 part checked per FIPS 203).
func Kx_hybridPublicKeyFromBytes(b any) any {
	raw := AsString(b)
	if len(raw) != xwingPublicKeyLen {
		return hybridErr("Hybrid.publicKeyFromBytes", "WrongLength",
			fmt.Sprintf("an X-Wing public key must be %d bytes, got %d", xwingPublicKeyLen, len(raw)))
	}
	if _, _, err := xwingParsePublic([]byte(raw)); err != nil {
		return hybridErr("Hybrid.publicKeyFromBytes", "InvalidPublicKey",
			"the bytes are not a valid X-Wing public key ("+err.Error()+")")
	}
	return Ok[any, any](KxHybridPublicKey{k: raw})
}

// Hybrid.publicKeyToBytes : PublicKey -> Bytes.
func Kx_hybridPublicKeyToBytes(pk any) any { return asKxHybridPublic(pk).k }

// Hybrid.encapsulateWith : PublicKey -> Task Error ( Bytes, Secret ).
// The Sky side turns the pair into { ciphertext, shared }.
func Kx_hybridEncapsulate(pk any) any {
	raw := []byte(asKxHybridPublic(pk).k)
	return func() any {
		ss, ct, err := xwingEncapsulate(raw)
		if errors.Is(err, errXWingLowOrder) {
			return hybridErr("Hybrid.encapsulate", "LowOrderPoint", err.Error())
		}
		if err != nil {
			return hybridErr("Hybrid.encapsulate", "InvalidPublicKey", err.Error())
		}
		return Ok[any, any](SkyTuple2{V0: string(ct), V1: Secret{v: string(ss)}})
	}
}

// Hybrid.decapsulate : SecretKey -> Bytes -> Result Error Secret.
func Kx_hybridDecapsulate(sk any, ct any) any {
	raw := AsString(ct)
	if len(raw) != xwingCiphertextLen {
		return hybridErr("Hybrid.decapsulate", "WrongLength",
			fmt.Sprintf("an X-Wing ciphertext must be %d bytes, got %d", xwingCiphertextLen, len(raw)))
	}
	ss, err := xwingDecapsulate([]byte(asKxHybridSecret(sk).k), []byte(raw))
	if errors.Is(err, errXWingLowOrder) {
		return hybridErr("Hybrid.decapsulate", "LowOrderPoint", err.Error())
	}
	if err != nil {
		return hybridErr("Hybrid.decapsulate", "InvalidCiphertext", err.Error())
	}
	return Ok[any, any](Secret{v: string(ss)})
}
