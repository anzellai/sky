// crypto_aead.go — v0.15.44 symmetric encryption + Bytes helpers.
//
// AES-256-GCM and ChaCha20-Poly1305 cover the two AEAD ciphers that
// every Sky app encrypting data at rest needs.  Both use a fresh
// random 12-byte nonce per call (drawn from crypto/rand) prepended
// to the ciphertext so the caller only needs to track the key.
//
// Output format: base64( nonce[12] || ciphertext || tag[16] ) — a
// single opaque string safe for Postgres TEXT / cookie / SQLite
// VARCHAR storage.  The decrypt helper splits the nonce back off.
//
// PBKDF2-HMAC-SHA256 with 100 000 iterations for password→key
// derivation (aesKeyFromPassword / chachaKeyFromPassword). That is
// BELOW OWASP's recommendation for PBKDF2-HMAC-SHA256 (600 000 since
// 2023); the count is kept so data encrypted under these keys stays
// readable. New data should use Crypto.keyFromPasswordStrong, which
// enforces at least 600 000 iterations and a 16-byte salt. The salt
// MUST be unique per record — pass 16 bytes from `randomBytes 16`.
package rt

import (
	"crypto/aes"
	"crypto/cipher"
	cryptorand "crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"fmt"
	"log"
	"runtime"
	"sync"
	"unicode/utf8"

	"golang.org/x/crypto/chacha20poly1305"
	"golang.org/x/crypto/pbkdf2"
)

const (
	aeadKeyBytes     = 32 // AES-256 + ChaCha20-Poly1305 both want 32-byte keys
	aeadNonceBytes   = 12 // GCM standard nonce + ChaCha20-Poly1305 standard nonce
	pbkdf2Iterations = 100_000
)

// readKey extracts a 32-byte key from a Sky-side string.  Accepts the
// raw byte string (length must match aeadKeyBytes).  Returns a
// descriptive error for the wrong length so callers can detect the
// "forgot to call aesKeyFromPassword" failure mode.
func readKey(name string, key any) ([]byte, error) {
	// The key is a Sky `Secret` (opaque). secretReveal is the ONE boundary
	// where its bytes are unwrapped — for the cipher, exactly where they must
	// be. A bare string is tolerated transitionally. NEVER fmt.Sprintf a
	// Secret here: it redacts to "[REDACTED]" and silently derives a wrong key.
	k := []byte(secretReveal(key))
	if len(k) != aeadKeyBytes {
		return nil, fmt.Errorf("%s: key must be %d bytes, got %d (derive via Crypto.aesKeyFromPassword if you have a password)", name, aeadKeyBytes, len(k))
	}
	return k, nil
}

// readBytes coerces a Sky string-typed value to []byte without an
// extra fmt.Sprintf when the underlying value is already a Go string.
func readBytes(v any) []byte {
	switch s := v.(type) {
	case string:
		return []byte(s)
	case []byte:
		return s
	default:
		return []byte(fmt.Sprintf("%v", stackShallow(v)))
	}
}

// Crypto.aesGcmEncrypt : Secret -> String -> Task Error String
// (key, plaintext) → base64(nonce || ciphertext || tag). A Task since
// v0.27.0: it draws a random nonce, which is an effect.
func Crypto_aesGcmEncrypt(key any, plaintext any) any {
	return func() any {
		k, err := readKey("Crypto.aesGcmEncrypt", key)
		if err != nil {
			return Err[any, any](ErrInvalidInput(err.Error()))
		}
		block, err := aes.NewCipher(k)
		if err != nil {
			return Err[any, any](ErrFfi("Crypto.aesGcmEncrypt: " + err.Error()))
		}
		gcm, err := cipher.NewGCM(block)
		if err != nil {
			return Err[any, any](ErrFfi("Crypto.aesGcmEncrypt: " + err.Error()))
		}
		nonce := make([]byte, gcm.NonceSize())
		if _, err := cryptorand.Read(nonce); err != nil {
			return Err[any, any](ErrFfi("Crypto.aesGcmEncrypt: nonce read: " + err.Error()))
		}
		ct := gcm.Seal(nil, nonce, readBytes(plaintext), nil)
		out := append(nonce, ct...)
		return Ok[any, any](base64.StdEncoding.EncodeToString(out))
	}
}

// Crypto.aesGcmDecrypt : String -> String -> Result Error String
// (key, encoded) → plaintext.  Err on any tag-validation failure.
func Crypto_aesGcmDecrypt(key any, encoded any) any {
	k, err := readKey("Crypto.aesGcmDecrypt", key)
	if err != nil {
		return Err[any, any](ErrInvalidInput(err.Error()))
	}
	buf, err := base64.StdEncoding.DecodeString(fmt.Sprintf("%v", stackShallow(encoded)))
	if err != nil {
		return Err[any, any](ErrInvalidInput("Crypto.aesGcmDecrypt: invalid base64: " + err.Error()))
	}
	block, err := aes.NewCipher(k)
	if err != nil {
		return Err[any, any](ErrFfi("Crypto.aesGcmDecrypt: " + err.Error()))
	}
	gcm, err := cipher.NewGCM(block)
	if err != nil {
		return Err[any, any](ErrFfi("Crypto.aesGcmDecrypt: " + err.Error()))
	}
	ns := gcm.NonceSize()
	if len(buf) < ns {
		return Err[any, any](ErrInvalidInput("Crypto.aesGcmDecrypt: ciphertext too short"))
	}
	nonce, ct := buf[:ns], buf[ns:]
	pt, err := gcm.Open(nil, nonce, ct, nil)
	if err != nil {
		return Err[any, any](ErrInvalidInput("Crypto.aesGcmDecrypt: " + err.Error()))
	}
	return Ok[any, any](string(pt))
}

// Crypto.chacha20Encrypt : Secret -> String -> Task Error String (a Task since v0.27.0)
// ChaCha20-Poly1305 AEAD.  Same key length + output shape as
// aesGcmEncrypt — preferred when the host CPU lacks AES-NI.
func Crypto_chacha20Encrypt(key any, plaintext any) any {
	return func() any {
		k, err := readKey("Crypto.chacha20Encrypt", key)
		if err != nil {
			return Err[any, any](ErrInvalidInput(err.Error()))
		}
		aead, err := chacha20poly1305.New(k)
		if err != nil {
			return Err[any, any](ErrFfi("Crypto.chacha20Encrypt: " + err.Error()))
		}
		nonce := make([]byte, aead.NonceSize())
		if _, err := cryptorand.Read(nonce); err != nil {
			return Err[any, any](ErrFfi("Crypto.chacha20Encrypt: nonce read: " + err.Error()))
		}
		ct := aead.Seal(nil, nonce, readBytes(plaintext), nil)
		out := append(nonce, ct...)
		return Ok[any, any](base64.StdEncoding.EncodeToString(out))
	}
}

// Crypto.chacha20Decrypt : String -> String -> Result Error String
func Crypto_chacha20Decrypt(key any, encoded any) any {
	k, err := readKey("Crypto.chacha20Decrypt", key)
	if err != nil {
		return Err[any, any](ErrInvalidInput(err.Error()))
	}
	buf, err := base64.StdEncoding.DecodeString(fmt.Sprintf("%v", stackShallow(encoded)))
	if err != nil {
		return Err[any, any](ErrInvalidInput("Crypto.chacha20Decrypt: invalid base64: " + err.Error()))
	}
	aead, err := chacha20poly1305.New(k)
	if err != nil {
		return Err[any, any](ErrFfi("Crypto.chacha20Decrypt: " + err.Error()))
	}
	ns := aead.NonceSize()
	if len(buf) < ns {
		return Err[any, any](ErrInvalidInput("Crypto.chacha20Decrypt: ciphertext too short"))
	}
	nonce, ct := buf[:ns], buf[ns:]
	pt, err := aead.Open(nil, nonce, ct, nil)
	if err != nil {
		return Err[any, any](ErrInvalidInput("Crypto.chacha20Decrypt: " + err.Error()))
	}
	return Ok[any, any](string(pt))
}

// Crypto.aesKeyFromPassword : Secret -> String -> Secret
// PBKDF2-HMAC-SHA256, 100 000 iterations, 32-byte output.  Same
// derivation function for both AES and ChaCha; the alias exists so
// docs / IDE hovers are unambiguous. The password is a Secret (revealed
// at this one boundary); the derived key IS a secret, so it is returned
// wrapped in a Secret — it feeds straight into aesGcmEncrypt's Secret key.
func Crypto_aesKeyFromPassword(password any, salt any) any {
	StackGuard()
	s := readBytes(salt)
	warnLegacyPbkdf()
	warnShortSalt(s)
	return Secret{v: string(pbkdf2.Key([]byte(secretReveal(password)), s, pbkdf2Iterations, aeadKeyBytes, sha256.New))}
}

// Crypto.chachaKeyFromPassword : Secret -> String -> Secret
func Crypto_chachaKeyFromPassword(password any, salt any) any {
	StackGuard()
	s := readBytes(salt)
	warnLegacyPbkdf()
	warnShortSalt(s)
	return Secret{v: string(pbkdf2.Key([]byte(secretReveal(password)), s, pbkdf2Iterations, aeadKeyBytes, sha256.New))}
}

// strongKdfMinIterations and strongKdfMinSalt are the floor
// keyFromPasswordStrong enforces (OWASP, PBKDF2-HMAC-SHA256).
// strongKdfMaxIterations bounds the CPU one call can take.
const (
	strongKdfMinIterations = 600_000
	strongKdfMaxIterations = 10_000_000
	strongKdfMinSalt       = 16
)

// shortSaltWarning makes the short-salt warning once per process.
var shortSaltWarning sync.Once

// warnShortSalt logs once when a password key is derived with a salt under
// 16 bytes: the same password then gives the same key across records.
// legacyPbkdfWarning warns once per process that the fixed-cost PBKDF2
// functions (aesKeyFromPassword / chachaKeyFromPassword, 100 000 iterations)
// are deprecated. They stay so data already encrypted with them can be read.
var legacyPbkdfWarning sync.Once

func warnLegacyPbkdf() {
	StackGuard()
	legacyPbkdfWarning.Do(func() {
		log.Printf("[sky.crypto] WARNING: Crypto.aesKeyFromPassword / chachaKeyFromPassword are deprecated " +
			"(PBKDF2 at a fixed 100 000 iterations, below OWASP's 600 000). Keep them only to read old data; " +
			"use Crypto.keyFromPasswordStrong for new data.")
	})
}

func warnShortSalt(salt []byte) {
	StackGuard()
	if len(salt) >= strongKdfMinSalt {
		return
	}
	shortSaltWarning.Do(func() {
		log.Printf("[sky.crypto] WARNING: a password key was derived with a salt shorter than 16 bytes (%d). "+
			"Use a unique 16-byte salt per record (Crypto.randomBytes 16), and Crypto.keyFromPasswordStrong for new data.", len(salt))
	})
}

// strongKdfSlots bounds concurrent strong derivations to the CPU count, so a
// flood of requests queues instead of taking every core.
var strongKdfSlots = make(chan struct{}, runtime.NumCPU())

// Crypto.keyFromPasswordStrong : { iterations : Int, salt : String } -> Secret -> Task Error Secret
//
// PBKDF2-HMAC-SHA256, 32-byte output, with at least 600 000 iterations and a
// salt of at least 16 bytes (both enforced). A Task, because it takes real
// CPU time: it runs behind a process-wide limit of one derivation per CPU.
func Crypto_keyFromPasswordStrong(opts any, password any) any {
	return func() any {
		StackGuard()
		iters := AsInt(Field(opts, "Iterations"))
		salt := readBytes(Field(opts, "Salt"))
		if iters < strongKdfMinIterations || iters > strongKdfMaxIterations {
			return Err[any, any](ErrInvalidInput(fmt.Sprintf(
				"Crypto.keyFromPasswordStrong: iterations must be between %d and %d, got %d",
				strongKdfMinIterations, strongKdfMaxIterations, iters)))
		}
		if len(salt) < strongKdfMinSalt {
			return Err[any, any](ErrInvalidInput(fmt.Sprintf(
				"Crypto.keyFromPasswordStrong: the salt must be at least %d bytes, got %d (use Crypto.randomBytes 16, stored with the record)",
				strongKdfMinSalt, len(salt))))
		}
		strongKdfSlots <- struct{}{}
		defer func() { <-strongKdfSlots }()
		key := pbkdf2.Key([]byte(secretReveal(password)), salt, iters, aeadKeyBytes, sha256.New)
		return Ok[any, any](Secret{v: string(key)})
	}
}

// ═══════════════════════════════════════════════════════════
// Sky.Core.Bytes helpers
// ═══════════════════════════════════════════════════════════

// Bytes.length : Bytes -> Int
// BYTE count of the buffer — Go's len() over the string, NOT a rune count.
// A Bytes buffer is arbitrary binary (base64/hex-decoded crypto/file/RPC
// payloads), so length must be byte-accurate. String.length is rune-based (the
// correct semantics for a text String), which is why Bytes must not delegate to
// it — `Bytes.length "世界"` is 6 bytes, not 2 runes.
func Bytes_length(b any) any {
	return len(AsString(b))
}

// Bytes.slice : Int -> Int -> Bytes -> Bytes
// BYTE-indexed substring with the same negative-from-end + clamp semantics as
// String.slice, but operating on bytes so it never splits or reinterprets a
// multi-byte sequence (rune-based slicing would corrupt a binary payload).
func Bytes_slice(start any, end any, b any) any {
	s := AsString(b)
	total := len(s)
	st := AsInt(start)
	en := AsInt(end)
	if st < 0 {
		st = total + st
	}
	if en < 0 {
		en = total + en
	}
	if st < 0 {
		st = 0
	}
	if en > total {
		en = total
	}
	if st > en {
		return ""
	}
	return s[st:en]
}

// Bytes.toString : Bytes -> Maybe String
// Returns Nothing if the bytes are not valid UTF-8.
func Bytes_toString(b any) any {
	s := fmt.Sprintf("%v", stackShallow(b))
	if !utf8.ValidString(s) {
		return Nothing[any]()
	}
	return Just[any](s)
}

// Bytes.fromHex : String -> Maybe Bytes
// Case-insensitive; odd-length input returns Nothing.
func Bytes_fromHex(s any) any {
	raw := fmt.Sprintf("%v", stackShallow(s))
	if len(raw)%2 != 0 {
		return Nothing[any]()
	}
	dec, err := hex.DecodeString(raw)
	if err != nil {
		return Nothing[any]()
	}
	return Just[any](string(dec))
}

// Bytes.toHex : Bytes -> String
// Lowercase hex encoding.
func Bytes_toHex(b any) any {
	return hex.EncodeToString(readBytes(b))
}

// Bytes.fromBase64 : String -> Maybe Bytes
func Bytes_fromBase64(s any) any {
	dec, err := base64.StdEncoding.DecodeString(fmt.Sprintf("%v", stackShallow(s)))
	if err != nil {
		return Nothing[any]()
	}
	return Just[any](string(dec))
}

// Bytes.toBase64 : Bytes -> String
func Bytes_toBase64(b any) any {
	return base64.StdEncoding.EncodeToString(readBytes(b))
}

// errAEADKeyLen is the user-facing wrong-key-length message
// constant kept module-local so tests can assert on it without a
// magic string.
var errAEADKeyLen = errors.New("key must be 32 bytes")

// _ silences errAEADKeyLen unused warnings if AEAD ever loses the
// guarded path; kept for documentation parity.
var _ = errAEADKeyLen
