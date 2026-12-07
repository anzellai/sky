package rt

// Std.Crypto.Noise hybrid mode (#375): Noise_IKhfs_25519+XWing_ChaChaPoly_*.
// The pinned transcript vectors, a kernel round trip on both suites, tamper
// refusal in every field of both messages, refusal of a classical peer and of
// a peer on the other suite, a transcript that differs from the classical one,
// and the X-Wing refusals (a malformed or low-order KEM part).

import (
	"bytes"
	"crypto/ecdh"
	"crypto/mlkem"
	"crypto/mlkem/mlkemtest"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"os"
	"strings"
	"testing"
)

// A change to the vector file is a change to the evidence, so it is pinned.
const noiseHfsVectorFileSHA256 = "8d2f38ac8ea430f6e7d5f774c9683c3db1e9361ab491dc35d17563521515a4a0"

type noiseHfsVector struct {
	Suite          string `json:"suite"`
	Protocol       string `json:"protocol"`
	InitStatic     string `json:"init_static"`
	RespStatic     string `json:"resp_static"`
	InitEphemeral  string `json:"init_ephemeral"`
	RespEphemeral  string `json:"resp_ephemeral"`
	InitE1Seed     string `json:"init_e1_seed"`
	RespKemEseed   string `json:"resp_kem_eseed"`
	Prologue       string `json:"prologue"`
	Payload0       string `json:"payload_0"`
	Payload1       string `json:"payload_1"`
	Transport0     string `json:"transport_0"`
	Msg0           string `json:"msg_0"`
	Msg1           string `json:"msg_1"`
	TransportCt0   string `json:"transport_ct_0"`
	HandshakeHashX string `json:"handshake_hash"`
}

func loadNoiseHfsVectors(t *testing.T) []noiseHfsVector {
	t.Helper()
	raw, err := os.ReadFile("testdata/noise/ikhfs-xwing.json")
	if err != nil {
		t.Fatalf("read the IKhfs vectors: %v", err)
	}
	sum := sha256.Sum256(raw)
	if hex.EncodeToString(sum[:]) != noiseHfsVectorFileSHA256 {
		t.Fatalf("testdata/noise/ikhfs-xwing.json changed (sha256 %x); the transcript is pinned", sum)
	}
	var vs []noiseHfsVector
	if err := json.Unmarshal(raw, &vs); err != nil {
		t.Fatalf("parse the IKhfs vectors: %v", err)
	}
	if len(vs) != 2 {
		t.Fatalf("expected 2 IKhfs vectors (SHA256, BLAKE2s), read %d", len(vs))
	}
	return vs
}

// derandEncap is the responder's GENERATE_KEM_CIPHERTEXT with fixed
// randomness: eseed[0:32] for ML-KEM, eseed[32:64] the X25519 scalar.
func derandEncap(t *testing.T, eseed []byte) func(pk []byte) ([]byte, []byte, error) {
	return func(pk []byte) ([]byte, []byte, error) {
		ekX, err := ecdh.X25519().NewPrivateKey(eseed[32:64])
		if err != nil {
			t.Fatalf("ephemeral X25519 key: %v", err)
		}
		return xwingEncapsulateWith(pk, ekX, func(ek *mlkem.EncapsulationKey768) ([]byte, []byte, error) {
			return mlkemtest.Encapsulate768(ek, eseed[:32])
		})
	}
}

func hfsVectorPair(t *testing.T, v noiseHfsVector) (NoiseHandshake, NoiseHandshake) {
	t.Helper()
	st, err := noiseSuiteByName(v.Suite)
	if err != nil {
		t.Fatal(err)
	}
	if st.hybridName != v.Protocol {
		t.Fatalf("protocol name %q, the vector says %q", st.hybridName, v.Protocol)
	}
	is, rs := unhex(t, v.InitStatic), unhex(t, v.RespStatic)
	pro := unhex(t, v.Prologue)
	ini := noiseNewHybrid(st, true, is, kxPublic(rs), pro, unhex(t, v.InitEphemeral), unhex(t, v.InitE1Seed))
	res := noiseNewHybrid(st, false, rs, "", pro, unhex(t, v.RespEphemeral), "")
	res.kemEncap = derandEncap(t, []byte(unhex(t, v.RespKemEseed)))
	return ini, res
}

func TestNoiseHybridVectors(t *testing.T) {
	for _, v := range loadNoiseHfsVectors(t) {
		ini, res := hfsVectorPair(t, v)
		ini, m0, err := ini.writeMessage([]byte(unhex(t, v.Payload0)))
		if err != nil || hex.EncodeToString(m0) != v.Msg0 {
			t.Fatalf("%s msg_0: %v", v.Suite, err)
		}
		// e (32) + EncryptAndHash(e1) (1216+16) + EncryptAndHash(s) (32+16) + payload+16.
		if want := 32 + xwingPublicKeyLen + 16 + 48 + 2 + 16; len(m0) != want {
			t.Fatalf("%s msg_0 is %d bytes, want %d", v.Suite, len(m0), want)
		}
		res, p0, err := res.readMessage(m0)
		if err != nil || p0 == nil || string(p0) != unhex(t, v.Payload0) {
			t.Fatalf("%s: responder could not read msg_0: %v", v.Suite, err)
		}
		res, m1, err := res.writeMessage([]byte(unhex(t, v.Payload1)))
		if err != nil || hex.EncodeToString(m1) != v.Msg1 {
			t.Fatalf("%s msg_1: %v", v.Suite, err)
		}
		// e (32) + EncryptAndHash(ct) (1120+16) + payload+16.
		if want := 32 + xwingCiphertextLen + 16 + 2 + 16; len(m1) != want {
			t.Fatalf("%s msg_1 is %d bytes, want %d", v.Suite, len(m1), want)
		}
		ini, p1, err := ini.readMessage(m1)
		if err != nil || string(p1) != unhex(t, v.Payload1) {
			t.Fatalf("%s: initiator could not read msg_1: %v", v.Suite, err)
		}
		it, err := ini.split()
		if err != nil {
			t.Fatal(err)
		}
		rt_, err := res.split()
		if err != nil {
			t.Fatal(err)
		}
		if hex.EncodeToString(it.hash[:]) != v.HandshakeHashX || it.hash != rt_.hash {
			t.Fatalf("%s handshake hash differs from the vector", v.Suite)
		}
		_, c, err := it.encrypt([]byte(unhex(t, v.Transport0)))
		if err != nil || hex.EncodeToString(c) != v.TransportCt0 {
			t.Fatalf("%s transport_0: %v", v.Suite, err)
		}
		if _, pt, err := rt_.decrypt(c); err != nil || string(pt) != unhex(t, v.Transport0) {
			t.Fatalf("%s: responder could not decrypt transport_0: %v", v.Suite, err)
		}
	}
}

// The hybrid transcript is not the classical one: same keys and ephemerals,
// a different protocol name, a longer message 1 and a different hash.
func TestNoiseHybridTranscriptDiffersFromClassical(t *testing.T) {
	v := loadNoiseHfsVectors(t)[0]
	hi, hr := hfsVectorPair(t, v)
	ci, cr := noiseVectorPair(t, unhex(t, v.Prologue))
	hi, hm0, _ := hi.writeMessage(nil)
	ci, cm0, _ := ci.writeMessage(nil)
	if !bytes.Equal(hm0[:32], cm0[:32]) {
		t.Fatal("the ephemeral key should be the same bytes")
	}
	if len(hm0) == len(cm0) || bytes.Equal(hm0[32:80], cm0[32:80]) {
		t.Fatal("hybrid message 1 looks like the classical one")
	}
	hr, _, err := hr.readMessage(hm0)
	if err != nil {
		t.Fatal(err)
	}
	cr, _, err = cr.readMessage(cm0)
	if err != nil {
		t.Fatal(err)
	}
	hr, hm1, _ := hr.writeMessage(nil)
	cr, cm1, _ := cr.writeMessage(nil)
	hi, _, _ = hi.readMessage(hm1)
	ci, _, _ = ci.readMessage(cm1)
	ht, _ := hi.split()
	ct, _ := ci.split()
	if ht.hash == ct.hash {
		t.Fatal("hybrid and classical handshakes have the same hash")
	}
	_, _ = hr, cr
}

func hybridKernelPair(t *testing.T, suite string) (ini, res, iS any) {
	iS = cryOk(t, runCryptoTaskAny(t, Kx_generate(nil)))
	rS := cryOk(t, runCryptoTaskAny(t, Kx_generate(nil)))
	ini = cryOk(t, runCryptoTaskAny(t, Noise_initiatorHybrid(suite, iS, Kx_publicKey(rS), "app v1")))
	res = cryOk(t, runCryptoTaskAny(t, Noise_responderHybrid(suite, rS, "app v1")))
	return ini, res, iS
}

func TestNoiseHybridKernelRoundTrip(t *testing.T) {
	for _, suite := range []string{"SHA256", "BLAKE2s"} {
		ini, res, iS := hybridKernelPair(t, suite)
		ini, m0 := tuple(t, Noise_writeMessage("hello", ini))
		res, p0 := tuple(t, Noise_readMessage(m0, res))
		if p0 != "hello" {
			t.Fatalf("%s payload 0 = %q", suite, p0)
		}
		if Noise_peer(res).(SkyMaybe[any]).JustValue.(KxPublicKey) != Kx_publicKey(iS).(KxPublicKey) {
			t.Fatalf("%s: responder did not learn the initiator's key", suite)
		}
		res, m1 := tuple(t, Noise_writeMessage("welcome", res))
		ini, p1 := tuple(t, Noise_readMessage(m1, ini))
		if p1 != "welcome" || Noise_isComplete(ini) != true || Noise_isComplete(res) != true {
			t.Fatalf("%s payload 1 = %q", suite, p1)
		}
		it := cryOk(t, Noise_transport(ini))
		rt_ := cryOk(t, Noise_transport(res))
		if Noise_handshakeHash(it) != Noise_handshakeHash(rt_) {
			t.Fatalf("%s handshake hashes differ", suite)
		}
		it, c := tuple(t, Noise_encrypt("ping", it))
		rt_, pt := tuple(t, Noise_decrypt(c, rt_))
		if pt != "ping" {
			t.Fatalf("%s transport payload = %q", suite, pt)
		}
		_, c = tuple(t, Noise_encrypt("pong", rt_))
		if _, pt = tuple(t, Noise_decrypt(c, it)); pt != "pong" {
			t.Fatalf("%s reverse transport payload = %q", suite, pt)
		}
		// The handshake value redacts itself like the classical one.
		if s := (asNoiseHs(ini)).String(); !strings.Contains(s, "REDACTED") {
			t.Fatalf("hybrid handshake prints %q", s)
		}
	}
}

// Every byte of both messages is authenticated: flipping one in any field
// (the clear ephemeral, the encrypted X-Wing key, the encrypted static key,
// the payload, the encrypted KEM ciphertext) fails the read.
func TestNoiseHybridRefusesTampering(t *testing.T) {
	ini, res, _ := hybridKernelPair(t, "SHA256")
	_, m0 := tuple(t, Noise_writeMessage("hello", ini))
	for _, at := range []int{0, 31, 32, 600, 32 + xwingPublicKeyLen + 15, 32 + xwingPublicKeyLen + 20, len(m0) - 1} {
		bad := []byte(m0)
		bad[at] ^= 0x01
		if tag, _, _ := anyResultView(Noise_readMessage(string(bad), freshResponder(res))); tag == 0 {
			t.Fatalf("message 1 with byte %d changed was accepted", at)
		}
	}
	// The untouched message still reads on a fresh state.
	if tag, _, _ := anyResultView(Noise_readMessage(m0, freshResponder(res))); tag != 0 {
		t.Fatal("the genuine message 1 was refused")
	}
	// A truncated message is refused, not read out of range.
	if tag, _, _ := anyResultView(Noise_readMessage(m0[:200], freshResponder(res))); tag == 0 {
		t.Fatal("a truncated hybrid message 1 was accepted")
	}
}

// freshResponder is a new responder state with the same static key and
// ephemeral as res, so a tampered copy of message 1 meets a clean state.
func freshResponder(res any) any {
	h := asNoiseHs(res)
	return noiseNewHybrid(h.sym.suite, false, h.s, "", "app v1", h.e, "")
}

// Message 2 tampering, each byte on a fresh session (the loop above stops at
// the first, because a failed read spends the initiator).
func TestNoiseHybridRefusesTamperedMessage2(t *testing.T) {
	for _, at := range []int{0, 31, 32, 500, 32 + xwingCiphertextLen + 15, 32 + xwingCiphertextLen + 16} {
		ini, res, _ := hybridKernelPair(t, "BLAKE2s")
		ini, m0 := tuple(t, Noise_writeMessage("", ini))
		res, _ = tuple(t, Noise_readMessage(m0, res))
		_, m1 := tuple(t, Noise_writeMessage("x", res))
		bad := []byte(m1)
		bad[at] ^= 0x80
		if tag, _, _ := anyResultView(Noise_readMessage(string(bad), ini)); tag == 0 {
			t.Fatalf("message 2 with byte %d changed was accepted", at)
		}
	}
}

// A hybrid side and a classical side never complete a handshake, in either
// direction, and the hybrid suites must match.
func TestNoiseHybridRefusesMismatchedModes(t *testing.T) {
	iS := cryOk(t, runCryptoTaskAny(t, Kx_generate(nil)))
	rS := cryOk(t, runCryptoTaskAny(t, Kx_generate(nil)))
	cases := []struct {
		name     string
		ini, res any
	}{
		{"hybrid initiator, classical responder",
			Noise_initiatorHybrid("SHA256", iS, Kx_publicKey(rS), "p"), Noise_responderSuite("SHA256", rS, "p")},
		{"classical initiator, hybrid responder",
			Noise_initiatorSuite("SHA256", iS, Kx_publicKey(rS), "p"), Noise_responderHybrid("SHA256", rS, "p")},
		{"hybrid SHA256 initiator, hybrid BLAKE2s responder",
			Noise_initiatorHybrid("SHA256", iS, Kx_publicKey(rS), "p"), Noise_responderHybrid("BLAKE2s", rS, "p")},
		{"hybrid initiator, hybrid responder, different prologue",
			Noise_initiatorHybrid("SHA256", iS, Kx_publicKey(rS), "p"), Noise_responderHybrid("SHA256", rS, "q")},
	}
	for _, c := range cases {
		ini := cryOk(t, runCryptoTaskAny(t, c.ini))
		res := cryOk(t, runCryptoTaskAny(t, c.res))
		_, m0 := tuple(t, Noise_writeMessage("hello", ini))
		if tag, _, _ := anyResultView(Noise_readMessage(m0, res)); tag == 0 {
			t.Fatalf("%s: message 1 was accepted", c.name)
		}
	}
	if tag, _, _ := anyResultView(runCryptoTaskAny(t, Noise_initiatorHybrid("MD5", iS, Kx_publicKey(rS), ""))); tag == 0 {
		t.Fatal("an unknown suite was accepted")
	}
}

// The X-Wing refusals reach the handshake: a KEM ciphertext whose X25519
// part is a low-order point fails the initiator's read, and the responder
// refuses an X-Wing public key FIPS 203 rejects.
func TestNoiseHybridKemRefusals(t *testing.T) {
	v := loadNoiseHfsVectors(t)[0]
	ini, res := hfsVectorPair(t, v)
	res.kemEncap = func(pk []byte) ([]byte, []byte, error) {
		ss, ct, err := xwingEncapsulate(pk)
		if err != nil {
			return nil, nil, err
		}
		copy(ct[mlkem.CiphertextSize768:], make([]byte, 32)) // the zero point is low order
		return ss, ct, nil
	}
	ini, m0, err := ini.writeMessage(nil)
	if err != nil {
		t.Fatal(err)
	}
	res, _, err = res.readMessage(m0)
	if err != nil {
		t.Fatal(err)
	}
	_, m1, err := res.writeMessage(nil)
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := ini.readMessage(m1); err == nil || !strings.Contains(err.Error(), "X-Wing") {
		t.Fatalf("a low-order KEM ciphertext was accepted: %v", err)
	}

	// A responder that read an ML-KEM key with unreduced coefficients refuses
	// to encapsulate to it.
	_, res2 := hfsVectorPair(t, v)
	res2.step = 1
	res2.re = kxPublic(unhex(t, v.InitEphemeral))
	res2.rs = kxPublic(unhex(t, v.InitStatic))
	bad := bytes.Repeat([]byte{0xff}, xwingPublicKeyLen)
	res2.re1 = string(bad)
	res2.guard.at.Store(1)
	if _, _, err := res2.writeMessage(nil); err == nil || !strings.Contains(err.Error(), "X-Wing") {
		t.Fatalf("an invalid X-Wing public key was accepted: %v", err)
	}
}
