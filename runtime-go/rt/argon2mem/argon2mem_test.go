package argon2mem

import (
	"bytes"
	"encoding/hex"
	"math/rand"
	"os"
	"regexp"
	"testing"

	"golang.org/x/crypto/argon2"
)

// Every output equals x/crypto's IDKey, for many parameter sets, in memory
// that still holds an earlier hash (the reuse rt makes).
func TestIDKeyIntoEqualsXCrypto(t *testing.T) {
	r := rand.New(rand.NewSource(558))
	mem := make([]byte, MemoryBlocks(4096, 4)*1024)
	for i := 0; i < 60; i++ {
		pw := make([]byte, r.Intn(72))
		salt := make([]byte, 8+r.Intn(24))
		r.Read(pw)
		r.Read(salt)
		time := uint32(1 + r.Intn(3))
		threads := uint8(1 + r.Intn(4))
		memory := uint32(8*int(threads) + r.Intn(4096-8*int(threads)))
		keyLen := uint32(16 + r.Intn(48))
		want := argon2.IDKey(pw, salt, time, memory, threads, keyLen)
		got := IDKeyInto(mem, pw, salt, time, memory, threads, keyLen)
		if !bytes.Equal(got, want) {
			t.Fatalf("case %d (t=%d m=%d p=%d len=%d): got %x want %x", i, time, memory, threads, keyLen, got, want)
		}
	}
}

// The Sky default (m=19456 KiB, t=2, p=1), and a fixed vector so a change
// in x/crypto and here at once cannot pass unseen.
func TestIDKeyIntoSkyDefault(t *testing.T) {
	mem := make([]byte, MemoryBlocks(19*1024, 1)*1024)
	for i := range mem {
		mem[i] = 0xa5 // an earlier hash's leftovers
	}
	pw, salt := []byte("correct horse battery"), []byte("0123456789abcdef")
	got := IDKeyInto(mem, pw, salt, 2, 19*1024, 1, 32)
	if want := argon2.IDKey(pw, salt, 2, 19*1024, 1, 32); !bytes.Equal(got, want) {
		t.Fatalf("got %x want %x", got, want)
	}
	// RFC 9106 has no vector without secret and data; this one is
	// x/crypto v0.62.0's output, pinned.
	const pinned = "ebd23ba828c34ec430850a85be94098aa108d25190bf10bce1f5c4d0ab7171ae"
	if hex.EncodeToString(got) != pinned {
		t.Fatalf("pinned vector changed: %x", got)
	}
}

func TestIDKeyIntoRefusesSmallMemory(t *testing.T) {
	defer func() {
		if recover() == nil {
			t.Fatal("memory smaller than MemoryBlocks must panic")
		}
	}()
	IDKeyInto(make([]byte, 1024), []byte("p"), []byte("saltsalt"), 1, 64, 1, 32)
}

// forkedFrom is the golang.org/x/crypto version this package is a copy of.
const forkedFrom = "v0.62.0"

// A bump of x/crypto in go.mod must come with a look at its argon2 package
// (a security fix that keeps the output would pass the equality test): this
// fails until the copy is updated and forkedFrom with it.
func TestForkMatchesTheXCryptoInGoMod(t *testing.T) {
	b, err := os.ReadFile("../../go.mod")
	if err != nil {
		t.Fatal(err)
	}
	m := regexp.MustCompile(`(?m)^\s*golang\.org/x/crypto\s+(v\S+)`).FindSubmatch(b)
	if m == nil {
		t.Fatal("go.mod requires no golang.org/x/crypto")
	}
	if got := string(m[1]); got != forkedFrom {
		t.Fatalf("go.mod has golang.org/x/crypto %s, and rt/argon2mem is a copy of %s's argon2: diff its argon2 package, copy the change, and set forkedFrom", got, forkedFrom)
	}
}
