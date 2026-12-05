package rt

// Std.Crypto.Kx.Hybrid — the X-Wing KEM (draft-connolly-cfrg-xwing-kem-11):
// the draft's own vectors byte for byte, a cross-check of the key derivation
// against Go's crypto/hpke X-Wing, the round trip, implicit rejection of a
// tampered ciphertext, length / low-order / malformed-key refusals and the
// redaction of the secret key type.

import (
	"bytes"
	"crypto/ecdh"
	"crypto/hpke"
	"crypto/mlkem"
	"crypto/mlkem/mlkemtest"
	"crypto/sha256"
	"encoding/gob"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"strings"
	"testing"
)

// The vendored vector file (testdata/xwing/SOURCE.txt names its source). A
// change to the file is a change to the evidence, so it is pinned.
const xwingVectorFileSHA256 = "409efe197550b22985b4a0419418a0c5f2c2b193426c55bd998399ec8d3e614d"

type xwingVector struct {
	Seed, Sk, Pk, Eseed, Ct, Ss string
}

func loadXWingVectors(t *testing.T) []xwingVector {
	t.Helper()
	raw, err := os.ReadFile("testdata/xwing/test-vectors.json")
	if err != nil {
		t.Fatalf("read the X-Wing vectors: %v", err)
	}
	var vs []xwingVector
	if err := json.Unmarshal(raw, &vs); err != nil {
		t.Fatalf("parse the X-Wing vectors: %v", err)
	}
	if len(vs) != 3 {
		t.Fatalf("expected the draft's 3 X-Wing vectors, read %d", len(vs))
	}
	return vs
}

func mustUnhex(t *testing.T, s string) []byte {
	t.Helper()
	b, err := hex.DecodeString(s)
	if err != nil {
		t.Fatalf("bad hex in an X-Wing vector: %v", err)
	}
	return b
}

// xwingEncapsulateDerand is the draft's EncapsulateDerand: eseed[0:32] is the
// ML-KEM encapsulation randomness, eseed[32:64] the ephemeral X25519 scalar.
// It goes through the same core as the kernel, with the two random choices
// supplied (crypto/mlkem/mlkemtest is the stdlib's derandomised ML-KEM).
func xwingEncapsulateDerand(t *testing.T, pk, eseed []byte) (ss, ct []byte, err error) {
	t.Helper()
	ekX, kerr := ecdh.X25519().NewPrivateKey(eseed[32:64])
	if kerr != nil {
		t.Fatalf("ephemeral X25519 key: %v", kerr)
	}
	m := eseed[0:32]
	return xwingEncapsulateWith(pk, ekX, func(ek *mlkem.EncapsulationKey768) ([]byte, []byte, error) {
		return mlkemtest.Encapsulate768(ek, m)
	})
}

func TestXWingVectorFileIsPinned(t *testing.T) {
	raw, err := os.ReadFile("testdata/xwing/test-vectors.json")
	if err != nil {
		t.Fatal(err)
	}
	if got := fmt.Sprintf("%x", sha256.Sum256(raw)); got != xwingVectorFileSHA256 {
		t.Fatalf("testdata/xwing/test-vectors.json changed: sha256 %s, pinned %s", got, xwingVectorFileSHA256)
	}
}

// Every field of every draft vector, byte for byte: the public key derived
// from the seed, the derandomised encapsulation (ciphertext and shared
// secret), and decapsulation, both through the core and through the kernels.
// 11 assertions per vector, 33 in all. The harness gate `xwing-vectors` runs
// this test; its mutation reorders the combiner's inputs.
func TestXWingDraftVectors(t *testing.T) {
	c := &counter{t: t}
	for i, v := range loadXWingVectors(t) {
		seed, sk := mustUnhex(t, v.Seed), mustUnhex(t, v.Sk)
		pk, eseed := mustUnhex(t, v.Pk), mustUnhex(t, v.Eseed)
		wantCt, wantSs := mustUnhex(t, v.Ct), mustUnhex(t, v.Ss)
		c.check(len(pk) == xwingPublicKeyLen && len(wantCt) == xwingCiphertextLen && len(wantSs) == 32 && len(eseed) == 64,
			"vector %d: sizes pk=%d ct=%d ss=%d eseed=%d", i, len(pk), len(wantCt), len(wantSs), len(eseed))
		// The draft's decapsulation key IS the 32-byte seed.
		c.check(bytes.Equal(seed, sk), "vector %d: sk differs from seed", i)
		keys, err := xwingExpand(sk)
		if err != nil {
			t.Fatalf("vector %d: expand: %v", i, err)
		}
		got := keys.publicKey()
		c.check(bytes.Equal(got, pk), "vector %d: public key differs at byte %d", i, firstDiff(got, pk))
		ss, ct, err := xwingEncapsulateDerand(t, pk, eseed)
		if err != nil {
			t.Fatalf("vector %d: encapsulate: %v", i, err)
		}
		c.check(bytes.Equal(ct, wantCt), "vector %d: ciphertext differs at byte %d", i, firstDiff(ct, wantCt))
		c.check(bytes.Equal(ss, wantSs), "vector %d: encapsulated shared secret %x, want %x", i, ss, wantSs)
		dec, err := xwingDecapsulate(sk, wantCt)
		if err != nil {
			t.Fatalf("vector %d: decapsulate: %v", i, err)
		}
		c.check(bytes.Equal(dec, wantSs), "vector %d: decapsulated shared secret %x, want %x", i, dec, wantSs)

		// The same through the Sky kernels.
		skv := cryOk(t, Kx_hybridSecretKeyFromBytes(Secret{v: string(sk)}))
		pkv := Kx_hybridPublicKey(skv)
		c.check(Kx_hybridPublicKeyToBytes(pkv).(string) == string(pk), "vector %d: kernel public key differs", i)
		pkFromBytes := cryOk(t, Kx_hybridPublicKeyFromBytes(string(pk)))
		c.check(Kx_hybridPublicKeyToBytes(pkFromBytes).(string) == string(pk), "vector %d: publicKeyFromBytes changed the key", i)
		shared := cryOk(t, Kx_hybridDecapsulate(skv, string(wantCt)))
		_, isSecret := shared.(Secret)
		c.check(isSecret, "vector %d: decapsulate must return a Secret, got %T", i, shared)
		c.check(secretReveal(shared) == string(wantSs), "vector %d: kernel shared secret differs", i)
		c.check(secretReveal(Kx_hybridSecretKeyToBytes(skv)) == string(sk), "vector %d: secretKeyToBytes is not the 32-byte seed", i)
	}
	c.done()
}

// An independent derivation: Go's crypto/hpke implements the same X-Wing KEM
// (MLKEM768-X25519, draft-ietf-hpke-pq). The public key of a seed must match.
func TestXWingPublicKeyMatchesGoHPKE(t *testing.T) {
	for i := 0; i < 16; i++ {
		seed := bytes.Repeat([]byte{byte(i * 17)}, 32)
		seed[0] = byte(i)
		priv, err := hpke.MLKEM768X25519().NewPrivateKey(seed)
		if err != nil {
			t.Fatal(err)
		}
		keys, err := xwingExpand(seed)
		if err != nil {
			t.Fatal(err)
		}
		if !bytes.Equal(priv.PublicKey().Bytes(), keys.publicKey()) {
			t.Fatalf("seed %d: public key differs from crypto/hpke X-Wing", i)
		}
	}
}

func hybridPair(t *testing.T) (sk, pk any) {
	t.Helper()
	r := runCryptoTaskAny(t, Kx_hybridGenerate(struct{}{}))
	sk = cryOk(t, r)
	return sk, Kx_hybridPublicKey(sk)
}

func hybridEncap(t *testing.T, pk any) (ct string, shared any) {
	t.Helper()
	pair := cryOk(t, runCryptoTaskAny(t, Kx_hybridEncapsulate(pk))).(SkyTuple2)
	return pair.V0.(string), pair.V1
}

func TestHybridRoundTrip(t *testing.T) {
	sk, pk := hybridPair(t)
	if n := len(Kx_hybridPublicKeyToBytes(pk).(string)); n != 1216 {
		t.Fatalf("public key is %d bytes, want 1216", n)
	}
	if n := len(secretReveal(Kx_hybridSecretKeyToBytes(sk))); n != 32 {
		t.Fatalf("secret key is %d bytes, want 32", n)
	}
	ct, shared := hybridEncap(t, pk)
	if len(ct) != 1120 {
		t.Fatalf("ciphertext is %d bytes, want 1120", len(ct))
	}
	if _, ok := shared.(Secret); !ok {
		t.Fatalf("the encapsulated shared secret must be a Secret, got %T", shared)
	}
	if len(secretReveal(shared)) != 32 {
		t.Fatalf("shared secret is %d bytes", len(secretReveal(shared)))
	}
	got := cryOk(t, Kx_hybridDecapsulate(sk, ct))
	if secretReveal(got) != secretReveal(shared) {
		t.Fatalf("decapsulate did not recover the shared secret")
	}
	// Two encapsulations to one key give different ciphertexts and secrets.
	ct2, shared2 := hybridEncap(t, pk)
	if ct2 == ct || secretReveal(shared2) == secretReveal(shared) {
		t.Fatalf("encapsulation is not randomised")
	}
	// The shared secret is usable as an HKDF input and an XChaCha key.
	okm := cryOk(t, Kdf_expand(Kdf_extract("salt", shared), "sky hybrid test", 32))
	if len(secretReveal(okm)) != 32 {
		t.Fatalf("Kdf over the shared secret failed")
	}
	if _, err := xchachaSealRaw([]byte(secretReveal(shared)), make([]byte, 24), nil, []byte("hi")); err != nil {
		t.Fatalf("the shared secret is not a 32-byte AEAD key: %v", err)
	}
	// Another key pair does not recover it.
	other, _ := hybridPair(t)
	if secretReveal(cryOk(t, Kx_hybridDecapsulate(other, ct))) == secretReveal(shared) {
		t.Fatalf("a different secret key recovered the shared secret")
	}
}

// ML-KEM rejects a modified ciphertext implicitly: decapsulation succeeds and
// returns an unrelated secret, never an error a caller could use as an oracle.
func TestHybridTamperedCiphertextImplicitRejection(t *testing.T) {
	sk, pk := hybridPair(t)
	ct, shared := hybridEncap(t, pk)
	for _, pos := range []int{0, 500, 1087, 1088, 1100} {
		b := []byte(ct)
		b[pos] ^= 0x01
		got := cryOk(t, Kx_hybridDecapsulate(sk, string(b)))
		if secretReveal(got) == secretReveal(shared) {
			t.Fatalf("flipping byte %d kept the shared secret", pos)
		}
		if len(secretReveal(got)) != 32 {
			t.Fatalf("flipping byte %d gave a %d-byte secret", pos, len(secretReveal(got)))
		}
	}
	// Random bytes of the right length: no panic, an Ok of 32 bytes.
	junk := bytes.Repeat([]byte{0xA5}, 1120)
	junk[1119] = 0x42
	if got := cryOk(t, Kx_hybridDecapsulate(sk, string(junk))); len(secretReveal(got)) != 32 {
		t.Fatalf("junk ciphertext gave a %d-byte secret", len(secretReveal(got)))
	}
}

func hybridDomainCode(t *testing.T, v any) string {
	t.Helper()
	r, ok := v.(SkyResult[any, any])
	if !ok || r.Tag != 1 {
		t.Fatalf("expected Err, got %#v", v)
	}
	f, ok := DomainOf(r.ErrValue)
	if !ok {
		t.Fatalf("the error carries no domain failure: %v", r.ErrValue)
	}
	if f.Domain != "crypto" {
		t.Fatalf("domain %q, want crypto", f.Domain)
	}
	if tag, ok := errorKindTagOf(r.ErrValue); !ok || tag != errKindInvalidInput {
		t.Fatalf("expected an InvalidInput error, got kind %d: %v", tag, r.ErrValue)
	}
	return f.Code
}

func TestHybridWrongLengthsRefused(t *testing.T) {
	sk, pk := hybridPair(t)
	pkBytes := Kx_hybridPublicKeyToBytes(pk).(string)
	for _, n := range []int{0, 32, 1184, 1215, 1217} {
		raw := strings.Repeat("\x01", n)
		if n <= len(pkBytes) {
			raw = pkBytes[:n]
		}
		if code := hybridDomainCode(t, Kx_hybridPublicKeyFromBytes(raw)); code != "WrongLength" {
			t.Fatalf("public key of %d bytes: code %q", n, code)
		}
	}
	ct, _ := hybridEncap(t, pk)
	for _, s := range []string{"", ct[:1119], ct + "x", ct[:1088]} {
		if code := hybridDomainCode(t, Kx_hybridDecapsulate(sk, s)); code != "WrongLength" {
			t.Fatalf("ciphertext of %d bytes: code %q", len(s), code)
		}
	}
	for _, n := range []int{0, 31, 33, 64} {
		if code := hybridDomainCode(t, Kx_hybridSecretKeyFromBytes(Secret{v: strings.Repeat("k", n)})); code != "WrongLength" {
			t.Fatalf("secret key of %d bytes: code %q", n, code)
		}
	}
}

// A low-order X25519 part would make the classical half of the shared secret
// a constant. Both sides refuse it (the check reads only public bytes).
func TestHybridLowOrderRefused(t *testing.T) {
	sk, pk := hybridPair(t)
	pkBytes := []byte(Kx_hybridPublicKeyToBytes(pk).(string))
	lowOrder := [][]byte{
		make([]byte, 32),                       // u = 0
		append([]byte{1}, make([]byte, 31)...), // u = 1
		mustUnhex(t, "e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800"), // order 8
	}
	for i, lo := range lowOrder {
		bad := append(append([]byte{}, pkBytes[:1184]...), lo...)
		badPk := cryOk(t, Kx_hybridPublicKeyFromBytes(string(bad)))
		if code := hybridDomainCode(t, runCryptoTaskAny(t, Kx_hybridEncapsulate(badPk))); code != "LowOrderPoint" {
			t.Fatalf("low-order public key %d: code %q", i, code)
		}
	}
	ct, _ := hybridEncap(t, pk)
	for i, lo := range lowOrder {
		bad := append([]byte(ct[:1088]), lo...)
		if code := hybridDomainCode(t, Kx_hybridDecapsulate(sk, string(bad))); code != "LowOrderPoint" {
			t.Fatalf("low-order ciphertext %d: code %q", i, code)
		}
	}
}

// FIPS 203 §7.2: an encapsulation key whose coefficients are not reduced
// modulo q is refused.
func TestHybridMalformedMLKEMKeyRefused(t *testing.T) {
	_, pk := hybridPair(t)
	b := []byte(Kx_hybridPublicKeyToBytes(pk).(string))
	b[0], b[1] = 0xff, 0x0f // first coefficient = 4095 >= q (3329)
	if code := hybridDomainCode(t, Kx_hybridPublicKeyFromBytes(string(b))); code != "InvalidPublicKey" {
		t.Fatalf("unreduced ML-KEM key: code %q", code)
	}
}

func TestHybridSecretKeyRedacts(t *testing.T) {
	sk := cryOk(t, Kx_hybridSecretKeyFromBytes(Secret{v: strings.Repeat("k", 32)}))
	for _, verb := range []string{"%v", "%s", "%+v", "%#v", "%x", "%q", "%d"} {
		if out := fmt.Sprintf(verb, sk); strings.Contains(out, "kkkk") || strings.Contains(out, "6b6b") || !strings.Contains(out, "REDACTED") {
			t.Fatalf("%s leaked: %q", verb, out)
		}
	}
	j, err := json.Marshal(map[string]any{"k": sk})
	if err != nil || !strings.Contains(string(j), "REDACTED") || strings.Contains(string(j), "kkkk") {
		t.Fatalf("JSON leaked: %s %v", j, err)
	}
	if out := AsString(sk); strings.Contains(out, "kkkk") {
		t.Fatalf("AsString leaked: %q", out)
	}
	var buf bytes.Buffer
	if err := gob.NewEncoder(&buf).Encode(&sk); err == nil {
		t.Fatalf("a hybrid secret key was gob-encoded")
	}
	// The shared secret is a Secret and redacts as one.
	_, pk := hybridPair(t)
	_, shared := hybridEncap(t, pk)
	if out := fmt.Sprintf("%v %#v", shared, shared); strings.Contains(out, hex.EncodeToString([]byte(secretReveal(shared)))) || !strings.Contains(out, "REDACTED") {
		t.Fatalf("shared secret leaked: %q", out)
	}
	// The public key is not secret: it prints as base64 and gob round-trips.
	if out := fmt.Sprintf("%v", pk); !strings.HasPrefix(out, "XWingPublicKey(") {
		t.Fatalf("public key print: %q", out[:40])
	}
	buf.Reset()
	if err := gob.NewEncoder(&buf).Encode(pk.(KxHybridPublicKey)); err != nil {
		t.Fatal(err)
	}
	var back KxHybridPublicKey
	if err := gob.NewDecoder(&buf).Decode(&back); err != nil || back.k != pk.(KxHybridPublicKey).k {
		t.Fatalf("public key gob round trip: %v", err)
	}
}

func firstDiff(a, b []byte) int {
	for i := range a {
		if i >= len(b) || a[i] != b[i] {
			return i
		}
	}
	return len(a)
}
