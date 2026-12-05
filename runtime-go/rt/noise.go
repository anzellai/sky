// noise.go — Std.Crypto.Noise: the Noise_IK_25519_ChaChaPoly_SHA256 and
// Noise_IK_25519_ChaChaPoly_BLAKE2s handshakes (The Noise Protocol Framework,
// revision 34), v0.27.0. The two suites differ only in HASH (and so HMAC and
// HKDF); both have HASHLEN 32 and BLOCKLEN 64, so the state layout is shared.
//
//	IK:
//	  <- s
//	  ...
//	  -> e, es, s, ss
//	  <- e, ee, se
//
// The initiator knows the responder's static public key in advance; the
// responder learns the initiator's static key from the first message. After
// the two messages both sides hold a Transport: one CipherState per direction
// with a 64-bit counter nonce, and Rekey (§11.3).
//
// # Hybrid mode (v0.32.6, #375)
//
// Noise.initiatorHybrid / responderHybrid speak IKhfs: the "hfs" modifier of
// "KEM-based Hybrid Forward Secrecy for Noise" (Trevor Perrin, revision 1,
// github.com/noiseprotocol/noise_hfs_spec), with X-Wing
// (draft-connolly-cfrg-xwing-kem-11, crypto_xwing.go) as the KEM:
//
//	IKhfs:
//	  <- s
//	  ...
//	  -> e, es, e1, s, ss
//	  <- e, ee, ekem1, se
//
// e1 is a fresh X-Wing key pair whose public key travels EncryptAndHash'd;
// ekem1 is the X-Wing ciphertext to it, EncryptAndHash'd, followed by
// MixKey(shared secret). The protocol name is
// Noise_IKhfs_25519+XWing_ChaChaPoly_<HASH> (the KEM name after the DH name,
// joined by "+", as the hfs spec requires), so a hybrid and a classical side
// never agree on h and the first read fails. The session keys depend on every
// X25519 DH and on the X-Wing secret: a recording stays secret while X25519
// or ML-KEM-768 holds. Authentication stays X25519 (the static keys). The
// classical path is unchanged byte for byte (the cacophony vectors).
//
// # State values are single-use
//
// Sky values are immutable, so every step returns a new Handshake or
// Transport. Reusing an OLD value would reuse a ChaCha20-Poly1305 nonce (or
// an ephemeral key) — the one mistake this construction cannot survive. Each
// value therefore carries its position in the session, and a shared guard
// records the position the session has reached: an operation on any value
// other than the latest one returns an Err instead of encrypting. The guard is
// the only mutable part, it is updated with a compare-and-swap, and it is
// never observable except as that Err.
package rt

import (
	"crypto/hmac"
	cryptorand "crypto/rand"
	"crypto/sha256"
	"encoding/binary"
	"errors"
	"fmt"
	"hash"
	"io"
	"sync/atomic"

	"golang.org/x/crypto/blake2s"
	"golang.org/x/crypto/chacha20poly1305"
)

// noiseSuite is the hash half of a Noise protocol name. The DH (25519) and
// the cipher (ChaChaPoly) are fixed. name is the classical IK protocol name,
// hybridName the IKhfs one (see the hybrid section below).
type noiseSuite struct {
	name       string
	hybridName string
	newHash    func() hash.Hash
}

var (
	noiseSuiteSHA256 = &noiseSuite{
		name:       "Noise_IK_25519_ChaChaPoly_SHA256",
		hybridName: "Noise_IKhfs_25519+XWing_ChaChaPoly_SHA256",
		newHash:    sha256.New,
	}
	// BLAKE2s-256 unkeyed. New256(nil) cannot fail (it only rejects a key
	// longer than 32 bytes).
	noiseSuiteBLAKE2s = &noiseSuite{
		name:       "Noise_IK_25519_ChaChaPoly_BLAKE2s",
		hybridName: "Noise_IKhfs_25519+XWing_ChaChaPoly_BLAKE2s",
		newHash: func() hash.Hash {
			h, _ := blake2s.New256(nil)
			return h
		}}
)

// noiseSuiteByName maps the Sky `Noise.Suite` (sent as its name by the Sky
// wrapper) to its suite. An unknown name is an Err, never a default.
func noiseSuiteByName(name string) (*noiseSuite, error) {
	switch name {
	case "SHA256":
		return noiseSuiteSHA256, nil
	case "BLAKE2s":
		return noiseSuiteBLAKE2s, nil
	}
	return nil, fmt.Errorf("unknown Noise suite %q", name)
}

const (
	noiseMaxMsg   = 65535
	noiseTagLen   = 16
	noiseMaxNonce = ^uint64(0) // reserved for rekey (§5.1)
)

var errNoiseStale = errors.New("this state value was already used (a newer one exists); " +
	"use the value the last step returned — reusing an old one would reuse a nonce")

type noiseCipher struct {
	k    [32]byte
	hasK bool
	n    uint64
}

func (c *noiseCipher) nonce(n uint64) []byte {
	var iv [12]byte
	binary.LittleEndian.PutUint64(iv[4:], n)
	return iv[:]
}

func (c *noiseCipher) encrypt(ad, pt []byte) ([]byte, error) {
	if !c.hasK {
		return append([]byte(nil), pt...), nil
	}
	if c.n == noiseMaxNonce {
		return nil, errors.New("the nonce counter is exhausted; rekey or start a new session")
	}
	aead, _ := chacha20poly1305.New(c.k[:])
	out := aead.Seal(nil, c.nonce(c.n), pt, ad)
	c.n++
	return out, nil
}

func (c *noiseCipher) decrypt(ad, ct []byte) ([]byte, error) {
	if !c.hasK {
		return append([]byte(nil), ct...), nil
	}
	if c.n == noiseMaxNonce {
		return nil, errors.New("the nonce counter is exhausted; rekey or start a new session")
	}
	aead, _ := chacha20poly1305.New(c.k[:])
	pt, err := aead.Open(nil, c.nonce(c.n), ct, ad)
	if err != nil {
		return nil, errors.New("authentication failed (wrong key or a tampered message)")
	}
	c.n++
	return pt, nil
}

// rekey implements REKEY(k) = ENCRYPT(k, maxnonce, zerolen, zeros[32]) (§4.2).
func (c *noiseCipher) rekey() {
	aead, _ := chacha20poly1305.New(c.k[:])
	var zeros [32]byte
	out := aead.Seal(nil, c.nonce(noiseMaxNonce), zeros[:], nil)
	copy(c.k[:], out[:32])
}

type noiseSymmetric struct {
	suite *noiseSuite
	cs    noiseCipher
	ck    [32]byte
	h     [32]byte
}

// noiseHmac is HMAC-HASH of §4.3 for the suite's HASH.
func noiseHmac(suite *noiseSuite, key []byte, parts ...[]byte) []byte {
	StackGuard()
	m := hmac.New(suite.newHash, key)
	for _, p := range parts {
		m.Write(p)
	}
	return m.Sum(nil)
}

// noiseHkdf2 is HKDF(chaining_key, ikm, 2) of §4.3.
func noiseHkdf2(suite *noiseSuite, ck, ikm []byte) (o1, o2 []byte) {
	tmp := noiseHmac(suite, ck, ikm)
	o1 = noiseHmac(suite, tmp, []byte{1})
	o2 = noiseHmac(suite, tmp, o1, []byte{2})
	return
}

func (s *noiseSymmetric) mixHash(data []byte) {
	StackGuard()
	h := s.suite.newHash()
	h.Write(s.h[:])
	h.Write(data)
	copy(s.h[:], h.Sum(nil))
}

func (s *noiseSymmetric) mixKey(ikm []byte) {
	ck, k := noiseHkdf2(s.suite, s.ck[:], ikm)
	copy(s.ck[:], ck)
	copy(s.cs.k[:], k)
	s.cs.hasK = true
	s.cs.n = 0
}

func (s *noiseSymmetric) encryptAndHash(pt []byte) ([]byte, error) {
	ct, err := s.cs.encrypt(s.h[:], pt)
	if err != nil {
		return nil, err
	}
	s.mixHash(ct)
	return ct, nil
}

func (s *noiseSymmetric) decryptAndHash(ct []byte) ([]byte, error) {
	pt, err := s.cs.decrypt(s.h[:], ct)
	if err != nil {
		return nil, err
	}
	s.mixHash(ct)
	return pt, nil
}

// noiseGuard records the latest position of one session (or one direction of
// a transport); see the file header.
type noiseGuard struct{ at atomic.Uint64 }

func (g *noiseGuard) claim(pos uint64) bool { return g.at.CompareAndSwap(pos, pos+1) }

// NoiseHandshake is the Go value of `Std.Crypto.Noise.Handshake`. It holds
// secret keys, so it redacts itself like a Secret.
type NoiseHandshake struct {
	initiator bool
	step      uint64 // 0: before message 1, 1: before message 2, 2: complete, 3: split
	sym       noiseSymmetric
	s         string // static secret scalar
	sPub      string
	e         string // ephemeral secret scalar (drawn at construction)
	ePub      string
	rs        string // remote static (initiator: known; responder: learned)
	re        string
	guard     *noiseGuard
	// The hfs fields (zero in a classical handshake). e1 is the initiator's
	// ephemeral X-Wing seed (drawn at construction), re1 the X-Wing public
	// key the responder read from message 1. kemEncap is the responder's
	// GENERATE_KEM_CIPHERTEXT; nil means xwingEncapsulate (fresh
	// randomness). Only the Go tests set it, to pin a vector.
	hybrid   bool
	e1       string
	re1      string
	kemEncap func(pk []byte) (ss, ct []byte, err error)
}

func (NoiseHandshake) String() string   { return "Noise.Handshake([REDACTED])" }
func (NoiseHandshake) GoString() string { return "Noise.Handshake([REDACTED])" }
func (NoiseHandshake) Format(f fmt.State, _ rune) {
	_, _ = io.WriteString(f, "Noise.Handshake([REDACTED])")
}
func (NoiseHandshake) MarshalJSON() ([]byte, error) { return []byte(`"[REDACTED]"`), nil }
func (NoiseHandshake) GobEncode() ([]byte, error)   { return nil, errKeyNotStorable }
func (*NoiseHandshake) GobDecode([]byte) error      { return errKeyNotStorable }

// NoiseTransport is the Go value of `Std.Crypto.Noise.Transport`.
type NoiseTransport struct {
	send, recv       noiseCipher
	sendAt, recvAt   uint64
	sendGrd, recvGrd *noiseGuard
	hash             [32]byte
	peer             string
}

func (NoiseTransport) String() string   { return "Noise.Transport([REDACTED])" }
func (NoiseTransport) GoString() string { return "Noise.Transport([REDACTED])" }
func (NoiseTransport) Format(f fmt.State, _ rune) {
	_, _ = io.WriteString(f, "Noise.Transport([REDACTED])")
}
func (NoiseTransport) MarshalJSON() ([]byte, error) { return []byte(`"[REDACTED]"`), nil }
func (NoiseTransport) GobEncode() ([]byte, error)   { return nil, errKeyNotStorable }
func (*NoiseTransport) GobDecode([]byte) error      { return errKeyNotStorable }

// noiseNew builds a handshake with a given ephemeral scalar. The kernels draw
// the ephemeral from crypto/rand; the Go tests pass the vectors' fixed ones.
func noiseNew(initiator bool, s, rs, prologue, e string) NoiseHandshake {
	return noiseNewSuite(noiseSuiteSHA256, initiator, s, rs, prologue, e)
}

func noiseNewSuite(suite *noiseSuite, initiator bool, s, rs, prologue, e string) NoiseHandshake {
	return noiseInit(suite, suite.name, initiator, s, rs, prologue, e)
}

// noiseNewHybrid builds an IKhfs handshake. e1 is the initiator's X-Wing
// seed (32 bytes); the responder passes "".
func noiseNewHybrid(suite *noiseSuite, initiator bool, s, rs, prologue, e, e1 string) NoiseHandshake {
	hs := noiseInit(suite, suite.hybridName, initiator, s, rs, prologue, e)
	hs.hybrid = true
	hs.e1 = e1
	return hs
}

func noiseInit(suite *noiseSuite, name string, initiator bool, s, rs, prologue, e string) NoiseHandshake {
	StackGuard()
	hs := NoiseHandshake{initiator: initiator, s: s, sPub: kxPublic(s), e: e, ePub: kxPublic(e), rs: rs, guard: &noiseGuard{}}
	hs.sym.suite = suite
	// InitializeSymmetric (§5.2): a name of at most HASHLEN bytes is used as
	// is, zero-padded; a longer one is hashed. The SHA256 name is exactly 32
	// bytes, the BLAKE2s name 33, the hybrid names longer still.
	if len(name) <= len(hs.sym.h) {
		copy(hs.sym.h[:], name)
	} else {
		h := suite.newHash()
		h.Write([]byte(name))
		copy(hs.sym.h[:], h.Sum(nil))
	}
	hs.sym.ck = hs.sym.h
	hs.sym.mixHash([]byte(prologue))
	if initiator {
		hs.sym.mixHash([]byte(rs)) // pre-message "<- s"
	} else {
		hs.sym.mixHash([]byte(hs.sPub))
	}
	return hs
}

func noiseDH(sk, pk string) ([]byte, error) {
	out, err := kxShared([]byte(sk), []byte(pk))
	if err != nil {
		return nil, errors.New("the peer sent a low-order public key (the shared secret would be all zeros)")
	}
	return out, nil
}

// writeMessage produces the next handshake message. The receiver of hs is a
// copy; the caller gets the advanced copy back.
func (hs NoiseHandshake) writeMessage(payload []byte) (NoiseHandshake, []byte, error) {
	StackGuard()
	if !hs.guard.claim(hs.step) {
		return hs, nil, errNoiseStale
	}
	var out []byte
	fail := func(err error) (NoiseHandshake, []byte, error) {
		hs.guard.at.Store(^uint64(0)) // a failed step poisons the session
		return hs, nil, err
	}
	switch {
	case hs.initiator && hs.step == 0: // -> e, es, [e1,] s, ss
		out = append(out, hs.ePub...)
		hs.sym.mixHash([]byte(hs.ePub))
		dh, err := noiseDH(hs.e, hs.rs)
		if err != nil {
			return fail(err)
		}
		hs.sym.mixKey(dh)
		if hs.hybrid { // e1: the KEM public key, encrypted (hfs §4)
			keys, err := xwingExpand([]byte(hs.e1))
			if err != nil {
				return fail(err)
			}
			ct, err := hs.sym.encryptAndHash(keys.publicKey())
			if err != nil {
				return fail(err)
			}
			out = append(out, ct...)
		}
		ct, err := hs.sym.encryptAndHash([]byte(hs.sPub))
		if err != nil {
			return fail(err)
		}
		out = append(out, ct...)
		if dh, err = noiseDH(hs.s, hs.rs); err != nil {
			return fail(err)
		}
		hs.sym.mixKey(dh)
	case !hs.initiator && hs.step == 1: // <- e, ee, [ekem1,] se
		out = append(out, hs.ePub...)
		hs.sym.mixHash([]byte(hs.ePub))
		dh, err := noiseDH(hs.e, hs.re)
		if err != nil {
			return fail(err)
		}
		hs.sym.mixKey(dh)
		if hs.hybrid { // ekem1: encapsulate to re1, send the ciphertext, MixKey
			encap := hs.kemEncap
			if encap == nil {
				encap = xwingEncapsulate
			}
			ss, kct, err := encap([]byte(hs.re1))
			if err != nil {
				return fail(noiseKemErr(err))
			}
			ct, err := hs.sym.encryptAndHash(kct)
			if err != nil {
				return fail(err)
			}
			out = append(out, ct...)
			hs.sym.mixKey(ss)
		}
		if dh, err = noiseDH(hs.e, hs.rs); err != nil {
			return fail(err)
		}
		hs.sym.mixKey(dh)
	default:
		hs.guard.at.Store(hs.step) // not our turn: release the claim unchanged
		return hs, nil, errors.New("it is not this side's turn to write a handshake message")
	}
	ct, err := hs.sym.encryptAndHash(payload)
	if err != nil {
		return fail(err)
	}
	out = append(out, ct...)
	if len(out) > noiseMaxMsg {
		return fail(errors.New("the handshake message is longer than 65535 bytes"))
	}
	hs.step++
	return hs, out, nil
}

// readMessage consumes the peer's next handshake message.
func (hs NoiseHandshake) readMessage(msg []byte) (NoiseHandshake, []byte, error) {
	StackGuard()
	if !hs.guard.claim(hs.step) {
		return hs, nil, errNoiseStale
	}
	fail := func(err error) (NoiseHandshake, []byte, error) {
		hs.guard.at.Store(^uint64(0))
		return hs, nil, err
	}
	if len(msg) > noiseMaxMsg {
		return fail(errors.New("the handshake message is longer than 65535 bytes"))
	}
	switch {
	case !hs.initiator && hs.step == 0: // -> e, es, [e1,] s, ss
		need := 32 + 32 + noiseTagLen + noiseTagLen
		if hs.hybrid {
			need += xwingPublicKeyLen + noiseTagLen
		}
		if len(msg) < need {
			return fail(errors.New("the first handshake message is too short"))
		}
		hs.re = string(msg[:32])
		hs.sym.mixHash(msg[:32])
		dh, err := noiseDH(hs.s, hs.re)
		if err != nil {
			return fail(err)
		}
		hs.sym.mixKey(dh)
		msg = msg[32:]
		if hs.hybrid {
			re1, err := hs.sym.decryptAndHash(msg[:xwingPublicKeyLen+noiseTagLen])
			if err != nil {
				return fail(err)
			}
			hs.re1 = string(re1)
			msg = msg[xwingPublicKeyLen+noiseTagLen:]
		}
		rs, err := hs.sym.decryptAndHash(msg[:32+noiseTagLen])
		if err != nil {
			return fail(err)
		}
		hs.rs = string(rs)
		if dh, err = noiseDH(hs.s, hs.rs); err != nil {
			return fail(err)
		}
		hs.sym.mixKey(dh)
		msg = msg[32+noiseTagLen:]
	case hs.initiator && hs.step == 1: // <- e, ee, [ekem1,] se
		need := 32 + noiseTagLen
		if hs.hybrid {
			need += xwingCiphertextLen + noiseTagLen
		}
		if len(msg) < need {
			return fail(errors.New("the second handshake message is too short"))
		}
		hs.re = string(msg[:32])
		hs.sym.mixHash(msg[:32])
		dh, err := noiseDH(hs.e, hs.re)
		if err != nil {
			return fail(err)
		}
		hs.sym.mixKey(dh)
		msg = msg[32:]
		if hs.hybrid {
			kct, err := hs.sym.decryptAndHash(msg[:xwingCiphertextLen+noiseTagLen])
			if err != nil {
				return fail(err)
			}
			ss, err := xwingDecapsulate([]byte(hs.e1), kct)
			if err != nil {
				return fail(noiseKemErr(err))
			}
			hs.sym.mixKey(ss)
			msg = msg[xwingCiphertextLen+noiseTagLen:]
		}
		if dh, err = noiseDH(hs.s, hs.re); err != nil {
			return fail(err)
		}
		hs.sym.mixKey(dh)
	default:
		hs.guard.at.Store(hs.step)
		return hs, nil, errors.New("it is not this side's turn to read a handshake message")
	}
	pt, err := hs.sym.decryptAndHash(msg)
	if err != nil {
		return fail(err)
	}
	hs.step++
	return hs, pt, nil
}

// split turns a completed handshake into a Transport (§5.2 Split()).
func (hs NoiseHandshake) split() (NoiseTransport, error) {
	if hs.step != 2 {
		return NoiseTransport{}, errors.New("the handshake is not complete (two messages are needed)")
	}
	if !hs.guard.claim(2) {
		return NoiseTransport{}, errNoiseStale
	}
	k1, k2 := noiseHkdf2(hs.sym.suite, hs.sym.ck[:], nil)
	var c1, c2 noiseCipher
	copy(c1.k[:], k1)
	copy(c2.k[:], k2)
	c1.hasK, c2.hasK = true, true
	t := NoiseTransport{hash: hs.sym.h, peer: hs.rs, sendGrd: &noiseGuard{}, recvGrd: &noiseGuard{}}
	if hs.initiator {
		t.send, t.recv = c1, c2
	} else {
		t.send, t.recv = c2, c1
	}
	return t, nil
}

func (t NoiseTransport) encrypt(pt []byte) (NoiseTransport, []byte, error) {
	if len(pt)+noiseTagLen > noiseMaxMsg {
		return t, nil, errors.New("the message is longer than 65535 bytes with its tag")
	}
	if !t.sendGrd.claim(t.sendAt) {
		return t, nil, errNoiseStale
	}
	ct, err := t.send.encrypt(nil, pt)
	if err != nil {
		t.sendGrd.at.Store(^uint64(0))
		return t, nil, err
	}
	t.sendAt++
	return t, ct, nil
}

func (t NoiseTransport) decrypt(ct []byte) (NoiseTransport, []byte, error) {
	if len(ct) > noiseMaxMsg {
		return t, nil, errors.New("the message is longer than 65535 bytes")
	}
	if !t.recvGrd.claim(t.recvAt) {
		return t, nil, errNoiseStale
	}
	pt, err := t.recv.decrypt(nil, ct)
	if err != nil {
		// A failed decrypt does not advance the nonce (the message was not
		// accepted), so the same value may try the next message.
		t.recvGrd.at.Store(t.recvAt)
		return t, nil, err
	}
	t.recvAt++
	return t, pt, nil
}

// noiseKemErr names a refused X-Wing step of a hybrid handshake.
func noiseKemErr(err error) error {
	return errors.New("the hybrid (X-Wing) key exchange failed: " + err.Error())
}

// ─── Kernels ───────────────────────────────────────────────────────

func asNoiseHs(v any) NoiseHandshake {
	if h, ok := v.(NoiseHandshake); ok {
		return h
	}
	panic("rt: expected a Noise Handshake")
}

func asNoiseT(v any) NoiseTransport {
	if t, ok := v.(NoiseTransport); ok {
		return t
	}
	panic("rt: expected a Noise Transport")
}

func noiseEphemeral() (string, error) {
	StackGuard()
	r := Kx_generate(nil).(func() any)().(SkyResult[any, any])
	if r.Tag != 0 {
		return "", errors.New("could not draw an ephemeral key")
	}
	return r.OkValue.(KxSecretKey).k, nil
}

// Noise.initiator : Kx.SecretKey -> Kx.PublicKey -> Bytes -> Task Error Handshake
// (own static key, the responder's static public key, prologue). The SHA256
// suite.
func Noise_initiator(s any, rs any, prologue any) any {
	return Noise_initiatorSuite("SHA256", s, rs, prologue)
}

// Noise.responder : Kx.SecretKey -> Bytes -> Task Error Handshake. The SHA256
// suite.
func Noise_responder(s any, prologue any) any {
	return Noise_responderSuite("SHA256", s, prologue)
}

// Noise_initiatorSuite is `Noise.initiatorWith`: the Sky wrapper passes the
// typed `Suite` as its name ("SHA256" / "BLAKE2s").
func Noise_initiatorSuite(suite any, s any, rs any, prologue any) any {
	return func() any {
		st, err := noiseSuiteByName(AsString(suite))
		if err != nil {
			return Err[any, any](ErrInvalidInput("Noise.initiatorWith: " + err.Error()))
		}
		e, err := noiseEphemeral()
		if err != nil {
			return Err[any, any](ErrFfi("Noise.initiator: " + err.Error()))
		}
		return Ok[any, any](noiseNewSuite(st, true, asKxSecret(s).k, asKxPublic(rs).k, AsString(prologue), e))
	}
}

// Noise_responderSuite is `Noise.responderWith`.
func Noise_responderSuite(suite any, s any, prologue any) any {
	return func() any {
		st, err := noiseSuiteByName(AsString(suite))
		if err != nil {
			return Err[any, any](ErrInvalidInput("Noise.responderWith: " + err.Error()))
		}
		e, err := noiseEphemeral()
		if err != nil {
			return Err[any, any](ErrFfi("Noise.responder: " + err.Error()))
		}
		return Ok[any, any](noiseNewSuite(st, false, asKxSecret(s).k, "", AsString(prologue), e))
	}
}

// noiseHybridSeed draws the initiator's ephemeral X-Wing seed.
func noiseHybridSeed() (string, error) {
	seed := make([]byte, xwingSeedLen)
	if _, err := cryptorand.Read(seed); err != nil {
		return "", err
	}
	return string(seed), nil
}

// Noise_initiatorHybrid is `Noise.initiatorHybrid`: the IKhfs handshake
// (Noise_IKhfs_25519+XWing_ChaChaPoly_<HASH>).
func Noise_initiatorHybrid(suite any, s any, rs any, prologue any) any {
	return func() any {
		st, err := noiseSuiteByName(AsString(suite))
		if err != nil {
			return Err[any, any](ErrInvalidInput("Noise.initiatorHybrid: " + err.Error()))
		}
		e, err := noiseEphemeral()
		if err != nil {
			return Err[any, any](ErrFfi("Noise.initiatorHybrid: " + err.Error()))
		}
		e1, err := noiseHybridSeed()
		if err != nil {
			return Err[any, any](ErrFfi("Noise.initiatorHybrid: could not draw the X-Wing key: " + err.Error()))
		}
		return Ok[any, any](noiseNewHybrid(st, true, asKxSecret(s).k, asKxPublic(rs).k, AsString(prologue), e, e1))
	}
}

// Noise_responderHybrid is `Noise.responderHybrid`.
func Noise_responderHybrid(suite any, s any, prologue any) any {
	return func() any {
		st, err := noiseSuiteByName(AsString(suite))
		if err != nil {
			return Err[any, any](ErrInvalidInput("Noise.responderHybrid: " + err.Error()))
		}
		e, err := noiseEphemeral()
		if err != nil {
			return Err[any, any](ErrFfi("Noise.responderHybrid: " + err.Error()))
		}
		return Ok[any, any](noiseNewHybrid(st, false, asKxSecret(s).k, "", AsString(prologue), e, ""))
	}
}

// Noise.writeMessage : Bytes -> Handshake -> Result Error ( Handshake, Bytes ).
func Noise_writeMessage(payload any, hs any) any {
	next, msg, err := asNoiseHs(hs).writeMessage([]byte(AsString(payload)))
	if err != nil {
		return Err[any, any](ErrInvalidInput("Noise.writeMessage: " + err.Error()))
	}
	return Ok[any, any](SkyTuple2{V0: next, V1: string(msg)})
}

// Noise.readMessage : Bytes -> Handshake -> Result Error ( Handshake, Bytes ).
func Noise_readMessage(msg any, hs any) any {
	next, pt, err := asNoiseHs(hs).readMessage([]byte(AsString(msg)))
	if err != nil {
		return Err[any, any](ErrInvalidInput("Noise.readMessage: " + err.Error()))
	}
	return Ok[any, any](SkyTuple2{V0: next, V1: string(pt)})
}

// Noise.isComplete : Handshake -> Bool.
func Noise_isComplete(hs any) any { return asNoiseHs(hs).step >= 2 }

// Noise.peer : Handshake -> Maybe Kx.PublicKey — the remote static key, once
// it is known (the initiator knows it from the start; the responder after it
// reads the first message).
func Noise_peer(hs any) any {
	h := asNoiseHs(hs)
	if h.rs == "" {
		return Nothing[any]()
	}
	return Just[any](KxPublicKey{k: h.rs})
}

// Noise.transport : Handshake -> Result Error Transport.
func Noise_transport(hs any) any {
	t, err := asNoiseHs(hs).split()
	if err != nil {
		return Err[any, any](ErrInvalidInput("Noise.transport: " + err.Error()))
	}
	return Ok[any, any](t)
}

// Noise.transportPeer : Transport -> Kx.PublicKey.
func Noise_transportPeer(t any) any { return KxPublicKey{k: asNoiseT(t).peer} }

// Noise.handshakeHash : Transport -> Bytes — the handshake hash h, for
// channel binding (§11.2).
func Noise_handshakeHash(t any) any {
	h := asNoiseT(t).hash
	return string(h[:])
}

// Noise.encrypt : Bytes -> Transport -> Result Error ( Transport, Bytes ).
func Noise_encrypt(pt any, t any) any {
	next, ct, err := asNoiseT(t).encrypt([]byte(AsString(pt)))
	if err != nil {
		return Err[any, any](ErrInvalidInput("Noise.encrypt: " + err.Error()))
	}
	return Ok[any, any](SkyTuple2{V0: next, V1: string(ct)})
}

// Noise.decrypt : Bytes -> Transport -> Result Error ( Transport, Bytes ).
func Noise_decrypt(ct any, t any) any {
	next, pt, err := asNoiseT(t).decrypt([]byte(AsString(ct)))
	if err != nil {
		return Err[any, any](ErrInvalidInput("Noise.decrypt: " + err.Error()))
	}
	return Ok[any, any](SkyTuple2{V0: next, V1: string(pt)})
}

// Noise.rekeySend : Transport -> Result Error Transport — Rekey() of the
// sending CipherState (§11.3). Both sides must rekey at the same point.
func Noise_rekeySend(t any) any {
	tr := asNoiseT(t)
	if !tr.sendGrd.claim(tr.sendAt) {
		return Err[any, any](ErrInvalidInput("Noise.rekeySend: " + errNoiseStale.Error()))
	}
	tr.send.rekey()
	tr.sendAt++
	return Ok[any, any](tr)
}

// Noise.rekeyReceive : Transport -> Result Error Transport.
func Noise_rekeyReceive(t any) any {
	tr := asNoiseT(t)
	if !tr.recvGrd.claim(tr.recvAt) {
		return Err[any, any](ErrInvalidInput("Noise.rekeyReceive: " + errNoiseStale.Error()))
	}
	tr.recv.rekey()
	tr.recvAt++
	return Ok[any, any](tr)
}
