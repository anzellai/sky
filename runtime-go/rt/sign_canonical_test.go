//go:build !js

package rt

// Std.Crypto.Sign (Ed25519, and Jwt.eddsa on top of it) refuses a signature
// whose S half is not canonical (S >= L, RFC 8032 §5.1.7). Adding the group
// order L to a valid S gives a second encoding of the same signature; a
// verifier that accepted it would make signatures malleable (one message, two
// valid signature strings), which breaks any "seen this signature" check.

import (
	"crypto/ed25519"
	"math/big"
	"testing"
)

// ed25519L is the order of the Ed25519 base point.
var ed25519L, _ = new(big.Int).SetString("7237005577332262213973186563042994240857116359379907606001950938285454250989", 10)

func leBytesToInt(b []byte) *big.Int {
	r := make([]byte, len(b))
	for i := range b {
		r[len(b)-1-i] = b[i]
	}
	return new(big.Int).SetBytes(r)
}

func intToLE32(n *big.Int) []byte {
	be := n.Bytes()
	out := make([]byte, 32)
	for i := range be {
		out[i] = be[len(be)-1-i]
	}
	return out
}

func TestSignRefusesANonCanonicalS(t *testing.T) {
	seed := make([]byte, ed25519.SeedSize)
	for i := range seed {
		seed[i] = byte(i + 1)
	}
	sk := SignSecretKey{k: string(ed25519.NewKeyFromSeed(seed))}
	pk := Sign_publicKey(sk)
	msg := "header.payload"
	sig := []byte(AsString(Sign_sign(sk, msg)))
	if Sign_verify(pk, msg, string(sig)) != true {
		t.Fatal("the canonical signature did not verify")
	}
	s := leBytesToInt(sig[32:])
	sPlusL := new(big.Int).Add(s, ed25519L)
	// A canonical S is below L (about 2^252), so S + L is below 2^254 and
	// always fits 32 bytes. A wider value means the signature was not
	// canonical to begin with.
	if sPlusL.BitLen() > 256 {
		t.Fatalf("S + L has %d bits; a canonical S is below L", sPlusL.BitLen())
	}
	forged := append(append([]byte{}, sig[:32]...), intToLE32(sPlusL)...)
	if Sign_verify(pk, msg, string(forged)) != false {
		t.Fatal("a non-canonical S (S + L) verified: Ed25519 signatures would be malleable")
	}
}
