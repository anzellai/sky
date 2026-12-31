//go:build !js

package rt

// auth_totp.go — Std.Auth.Totp: time-based one-time passwords (#411).
//
// THE CODE. RFC 6238 over RFC 4226: HMAC (SHA-1, SHA-256 or SHA-512) of the
// time step (Unix seconds / step, 8 bytes big-endian), dynamic truncation,
// modulo 10^digits. totpCode is the only hand-written part; the HMAC and the
// hashes are Go's.
//
// THE FACTOR. A user's secret is 20 random bytes (160 bits, RFC 4226 §4),
// shown once as base32 in an otpauth:// URI for an authenticator app. The
// server keeps it sealed with XChaCha20-Poly1305 under a key derived (HKDF-
// SHA256) from the app's key, with the user id as associated data, in
// sky_auth_totp. A factor is pending until the user confirms one code; only
// a confirmed factor verifies.
//
// VERIFY. A code is checked for the current step and `window` steps either
// side (default 1: 30 seconds of clock drift). A step at or before the last
// accepted one is refused (replay), and the update that records the step is
// a compare-and-set, so two requests with one code cannot both pass.
//
// RECOVERY CODES. Ten single-use codes of 10 base32 characters (50 bits)
// each, made at confirm and by recoveryCodes, shown once and stored only as
// SHA-256 hashes in sky_auth_recovery. A new set replaces the old one.
//
// LIMITS AND AUDIT. Every failed code (verify, confirm, recovery) counts
// against the user in sky_auth_attempts: 5 per 15 minutes, then
// "auth" / "TooManyAttempts". Every factor change and every use writes a
// Std.Audit event (auth.totp.*, auth.recovery.*).

import (
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha1" // #nosec G505 -- RFC 6238 / RFC 4226 HMAC-SHA-1, which every authenticator app uses; HMAC-SHA-1 is not broken
	"crypto/sha256"
	"crypto/sha512"
	"crypto/subtle"
	"database/sql"
	"encoding/base32"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"fmt"
	"hash"
	"io"
	"net/url"
	"strconv"
	"strings"
	"time"

	"golang.org/x/crypto/chacha20poly1305"
	"golang.org/x/crypto/hkdf"
)

// totpNow is the TOTP clock (the test clock in test mode). A var for tests.
var totpNow = func() time.Time {
	if testClockActive() {
		return time.UnixMilli(testNowMillis())
	}
	return time.Now()
}

const (
	totpStepSeconds    = 30
	totpDigits         = 6
	totpSecretBytes    = 20
	totpMaxWindow      = 3
	totpRecoveryCount  = 10
	totpRecoveryChars  = 10
	mfaAttempts        = 5
	mfaWindow          = 15 * time.Minute
	totpPendingTimeout = 15 * time.Minute
)

var totpB32 = base32.StdEncoding.WithPadding(base32.NoPadding)

// totpCode is RFC 6238 TOTP (RFC 4226 HOTP of the time step).
func totpCode(newHash func() hash.Hash, key []byte, counter uint64, digits int) string {
	StackGuard()

	var msg [8]byte
	binary.BigEndian.PutUint64(msg[:], counter)
	m := hmac.New(newHash, key)
	m.Write(msg[:])
	sum := m.Sum(nil)
	off := sum[len(sum)-1] & 0x0f
	bin := (uint32(sum[off])&0x7f)<<24 | uint32(sum[off+1])<<16 | uint32(sum[off+2])<<8 | uint32(sum[off+3])
	mod := uint32(1)
	for i := 0; i < digits; i++ {
		mod *= 10
	}
	s := strconv.FormatUint(uint64(bin%mod), 10)
	return strings.Repeat("0", digits-len(s)) + s
}

func totpHashOf(tag int) (func() hash.Hash, bool) {
	switch tag {
	case 0:
		return sha1.New, true
	case 1:
		return sha256.New, true
	case 2:
		return sha512.New, true
	}
	return nil, false
}

// Totp_code : Int -> Int -> Int -> Secret -> Int -> Result Error String
// (algorithm tag, digits, step seconds, raw key, Unix seconds). Pure.
func Totp_code(algArg, digitsArg, stepArg, keyArg, timeArg any) any {
	spaForgeKernel("Totp_code")
	h, ok := totpHashOf(AsInt(algArg))
	if !ok {
		return Err[any, any](ErrInvalidInput("Totp.code: unknown algorithm"))
	}
	digits, step, now := AsInt(digitsArg), AsInt(stepArg), AsInt(timeArg)
	if digits < 6 || digits > 8 {
		return Err[any, any](ErrInvalidInput("Totp.code: digits must be 6, 7 or 8"))
	}
	if step < 1 || now < 0 {
		return Err[any, any](ErrInvalidInput("Totp.code: the step must be 1 second or more and the time 0 or more"))
	}
	key := []byte(secretReveal(keyArg))
	if len(key) == 0 {
		return Err[any, any](ErrInvalidInput("Totp.code: the key is empty"))
	}
	return Ok[any, any](totpCode(h, key, uint64(now/step), digits))
}

// ── Storage ──────────────────────────────────────────────────────────

func ensureTotpTables(d *SkyDb) error {
	StackGuard()

	if err := authEnsureSchema(d); err != nil {
		return err
	}
	return runDDLOnce(d.conn, "sky_auth_totp", func() error {
		for _, q := range []string{
			`CREATE TABLE IF NOT EXISTS sky_auth_totp (
				user_id TEXT PRIMARY KEY,
				sealed TEXT NOT NULL,
				created_at BIGINT NOT NULL,
				confirmed_at BIGINT,
				last_step BIGINT NOT NULL
			)`,
			`CREATE TABLE IF NOT EXISTS sky_auth_recovery (
				user_id TEXT NOT NULL,
				code_hash TEXT NOT NULL,
				used_at BIGINT,
				PRIMARY KEY (user_id, code_hash)
			)`,
		} {
			if _, err := d.conn.Exec(q); err != nil {
				return err
			}
		}
		return nil
	})
}

// totpAEAD derives the sealing key from the app's key.
func totpAEAD(appKey []byte) (cipherAEAD, error) {
	StackGuard()

	if len(appKey) < 32 {
		return nil, errors.New("the key must be 32 bytes or more")
	}
	k := make([]byte, chacha20poly1305.KeySize)
	if _, err := io.ReadFull(hkdf.New(sha256.New, appKey, []byte("sky-auth-totp-v1"), []byte("seal")), k); err != nil {
		return nil, err
	}
	return chacha20poly1305.NewX(k)
}

type cipherAEAD interface {
	NonceSize() int
	Seal(dst, nonce, plaintext, additionalData []byte) []byte
	Open(dst, nonce, ciphertext, additionalData []byte) ([]byte, error)
}

func totpSeal(appKey []byte, uid string, secret []byte) (string, error) {
	a, err := totpAEAD(appKey)
	if err != nil {
		return "", err
	}
	nonce := make([]byte, a.NonceSize())
	if _, err := rand.Read(nonce); err != nil {
		return "", err
	}
	out := a.Seal(nonce, nonce, secret, []byte("sky-totp:"+uid))
	return hex.EncodeToString(out), nil
}

func totpOpen(appKey []byte, uid, sealed string) ([]byte, error) {
	a, err := totpAEAD(appKey)
	if err != nil {
		return nil, err
	}
	raw, err := hex.DecodeString(sealed)
	if err != nil || len(raw) < a.NonceSize() {
		return nil, errors.New("the stored secret does not read")
	}
	return a.Open(nil, raw[:a.NonceSize()], raw[a.NonceSize():], []byte("sky-totp:"+uid))
}

// mfaKeys are the attempt-limit keys of one user's second factors.
func mfaKeys(uid string) []authAttemptKey {
	return []authAttemptKey{{key: authKeyHash("mfa", uid), limit: mfaAttempts}}
}

func mfaTooMany() any {
	f := DomainFailure{Domain: "auth", Code: "TooManyAttempts", Retryable: true, RetryAfterMs: int(mfaWindow / time.Millisecond)}
	return Err[any, any](ErrDomain(errKindPermissionDenied, "auth: too many failed second-factor attempts; try again later", f))
}

// mfaLimited runs check unless the user is over the limit; a check that
// answers PermissionDenied counts one failure.
func mfaLimited(d *SkyDb, uid string, check func() any) any {
	StackGuard()

	now := totpNow()
	lim := authLimits{attempts: mfaAttempts, window: mfaWindow}
	if over, err := authAttemptsExceeded(d, mfaKeys(uid), lim, now); err != nil {
		return Err[any, any](ErrFfi("auth.mfa: " + err.Error()))
	} else if over {
		return mfaTooMany()
	}
	res := check()
	if tag, _, e := anyResultView(res); tag != 0 {
		if k, ok := errorKindTagOf(e); ok && k == errKindPermissionDenied {
			authRecordFailure(d, mfaKeys(uid), now)
		}
	}
	return res
}

// totpArgs reads the common arguments: the Db, the app key and the user id.
func totpArgs(op string, dbArg, keyArg, uidArg any) (*SkyDb, []byte, string, any) {
	d, ok := dbArg.(*SkyDb)
	if !ok || d == nil {
		return nil, nil, "", ErrInvalidInput("Totp." + op + ": not a Db")
	}
	uid := canonicalSub(uidArg)
	if strings.TrimSpace(uid) == "" {
		return nil, nil, "", ErrInvalidInput("Totp." + op + ": empty user id")
	}
	key := []byte(secretReveal(keyArg))
	if len(key) < 32 {
		return nil, nil, "", ErrInvalidInput("Totp." + op + ": the key must be 32 bytes or more")
	}
	if err := ensureTotpTables(d); err != nil {
		return nil, nil, "", ErrFfi("Totp." + op + ": " + err.Error())
	}
	return d, key, uid, nil
}

// mfaAudit wraps a factor operation with its audit event; the actor and the
// target are the user.
func mfaAudit(d *SkyDb, uid, action string, run func() any) any {
	StackGuard()

	return auditAround(d, action, run, func(res any) auditFields {
		return auditFields{actor: "user:" + uid, target: "user:" + uid, outcome: auditOutcomeOf(res)}
	})
}

// totpCodeMatches checks a code against the steps around now. It returns the
// matching step, or -1.
func totpCodeMatches(secret []byte, code string, window int, now time.Time) int64 {
	code = strings.TrimSpace(strings.ReplaceAll(code, " ", ""))
	if len(code) != totpDigits {
		return -1
	}
	cur := now.Unix() / totpStepSeconds
	found := int64(-1)
	for d := -window; d <= window; d++ {
		step := cur + int64(d)
		if step < 0 {
			continue
		}
		want := totpCode(sha1.New, secret, uint64(step), totpDigits)
		// Check every step in the same time, whichever matches.
		if subtle.ConstantTimeCompare([]byte(want), []byte(code)) == 1 && found < 0 {
			found = step
		}
	}
	return found
}

// ── Kernels ──────────────────────────────────────────────────────────

// Totp_enrol : Db -> Secret -> String -> String -> String -> Task Error ( Secret, Secret )
// (db, app key, user id, issuer, account name) → (base32 secret, otpauth URI).
func Totp_enrol(dbArg, keyArg, uidArg, issuerArg, accountArg any) any {
	spaForgeKernel("Totp_enrol")
	return func() any {
		d, key, uid, e := totpArgs("enrol", dbArg, keyArg, uidArg)
		if e != nil {
			return Err[any, any](e)
		}
		issuer, account := AsString(issuerArg), AsString(accountArg)
		if strings.TrimSpace(issuer) == "" || strings.ContainsAny(issuer, ":") || strings.TrimSpace(account) == "" {
			return Err[any, any](ErrInvalidInput("Totp.enrol: the issuer and the account name must not be empty, and the issuer has no ':'"))
		}
		return mfaAudit(d, uid, "auth.totp.enrolStart", func() any {
			StackGuard()

			var confirmed sql.NullInt64
			err := d.conn.QueryRow(fmt.Sprintf("SELECT confirmed_at FROM sky_auth_totp WHERE user_id = %s", d.placeholder(1)), uid).Scan(&confirmed)
			if err == nil && confirmed.Valid {
				return Err[any, any](ErrConflict("Totp.enrol: the user already has a confirmed authenticator; remove it first"))
			}
			if err != nil && !errors.Is(err, sql.ErrNoRows) {
				return Err[any, any](ErrFfi("Totp.enrol: " + err.Error()))
			}
			secret := make([]byte, totpSecretBytes)
			if _, err := rand.Read(secret); err != nil {
				return Err[any, any](ErrFfi("Totp.enrol: system RNG: " + err.Error()))
			}
			sealed, err := totpSeal(key, uid, secret)
			if err != nil {
				return Err[any, any](ErrFfi("Totp.enrol: " + err.Error()))
			}
			now := totpNow().Unix()
			if _, err := d.conn.Exec(fmt.Sprintf("DELETE FROM sky_auth_totp WHERE user_id = %s", d.placeholder(1)), uid); err != nil {
				return Err[any, any](ErrFfi("Totp.enrol: " + err.Error()))
			}
			if _, err := d.conn.Exec(fmt.Sprintf("INSERT INTO sky_auth_totp (user_id, sealed, created_at, confirmed_at, last_step) VALUES (%s, %s, %s, NULL, -1)", // #nosec G201 -- dialect placeholders only
				d.placeholder(1), d.placeholder(2), d.placeholder(3)), uid, sealed, now); err != nil {
				return Err[any, any](authWriteError("Totp.enrol", err, "another enrolment for this user is in progress"))
			}
			b32 := totpB32.EncodeToString(secret)
			label := url.PathEscape(issuer) + ":" + url.PathEscape(account)
			q := url.Values{}
			q.Set("secret", b32)
			q.Set("issuer", issuer)
			q.Set("algorithm", "SHA1")
			q.Set("digits", strconv.Itoa(totpDigits))
			q.Set("period", strconv.Itoa(totpStepSeconds))
			uri := "otpauth://totp/" + label + "?" + q.Encode()
			return Ok[any, any](SkyTuple2{V0: Secret{v: b32}, V1: Secret{v: uri}})
		})
	}
}

// totpCheck verifies a code for a factor and records the step.
// pending=true checks an unconfirmed factor (confirm), else a confirmed one.
func totpCheck(d *SkyDb, key []byte, uid, code string, window int, pending bool) any {
	StackGuard()

	var sealed string
	var confirmed sql.NullInt64
	var created, last int64
	err := d.conn.QueryRow(fmt.Sprintf("SELECT sealed, confirmed_at, created_at, last_step FROM sky_auth_totp WHERE user_id = %s", d.placeholder(1)), uid).
		Scan(&sealed, &confirmed, &created, &last)
	if errors.Is(err, sql.ErrNoRows) || (err == nil && confirmed.Valid == pending) {
		// No factor of the asked kind: the same answer as a wrong code.
		return Err[any, any](ErrPermissionDenied("Totp: the code is not valid"))
	}
	if err != nil {
		return Err[any, any](ErrFfi("Totp: " + err.Error()))
	}
	now := totpNow()
	if pending && now.Unix()-created > int64(totpPendingTimeout.Seconds()) {
		return Err[any, any](ErrPermissionDenied("Totp: the enrolment expired; start it again"))
	}
	secret, err := totpOpen(key, uid, sealed)
	if err != nil {
		return Err[any, any](ErrFfi("Totp: the stored secret does not open with this key"))
	}
	step := totpCodeMatches(secret, code, window, now)
	if step < 0 {
		return Err[any, any](ErrPermissionDenied("Totp: the code is not valid"))
	}
	if step <= last {
		return Err[any, any](ErrPermissionDenied("Totp: the code was already used"))
	}
	set := "last_step = %s"
	args := []any{step, uid, step}
	if pending {
		set = "last_step = %s, confirmed_at = " + strconv.FormatInt(now.Unix(), 10)
	}
	res, err := d.conn.Exec(fmt.Sprintf("UPDATE sky_auth_totp SET "+set+" WHERE user_id = %s AND last_step < %s", // #nosec G201 -- dialect placeholders and an integer only
		d.placeholder(1), d.placeholder(2), d.placeholder(3)), args...)
	if err != nil {
		return Err[any, any](ErrFfi("Totp: " + err.Error()))
	}
	if n, _ := res.RowsAffected(); n != 1 {
		// Another request used this step first.
		return Err[any, any](ErrPermissionDenied("Totp: the code was already used"))
	}
	return Ok[any, any](struct{}{})
}

// Totp_confirm : Db -> Secret -> String -> String -> Int -> Task Error (List Secret)
// Confirms a pending factor with one code and returns new recovery codes.
func Totp_confirm(dbArg, keyArg, uidArg, codeArg, windowArg any) any {
	spaForgeKernel("Totp_confirm")
	return func() any {
		d, key, uid, e := totpArgs("confirm", dbArg, keyArg, uidArg)
		if e != nil {
			return Err[any, any](e)
		}
		window, e := totpWindow(windowArg)
		if e != nil {
			return Err[any, any](e)
		}
		return mfaAudit(d, uid, "auth.totp.enrol", func() any {
			return mfaLimited(d, uid, func() any {
				if r := totpCheck(d, key, uid, AsString(codeArg), window, true); totpIsErr(r) {
					return r
				}
				return newRecoveryCodes(d, uid)
			})
		})
	}
}

func totpWindow(v any) (int, any) {
	w := AsInt(v)
	if w < 0 || w > totpMaxWindow {
		return 0, ErrInvalidInput(fmt.Sprintf("Totp.withWindow: 0 to %d steps, not %d", totpMaxWindow, w))
	}
	return w, nil
}

func totpIsErr(r any) bool {
	tag, _, _ := anyResultView(r)
	return tag != 0
}

// Totp_verify : Db -> Secret -> String -> String -> Int -> Task Error ()
func Totp_verify(dbArg, keyArg, uidArg, codeArg, windowArg any) any {
	spaForgeKernel("Totp_verify")
	return func() any {
		d, key, uid, e := totpArgs("verify", dbArg, keyArg, uidArg)
		if e != nil {
			return Err[any, any](e)
		}
		window, e := totpWindow(windowArg)
		if e != nil {
			return Err[any, any](e)
		}
		return mfaAudit(d, uid, "auth.totp.verify", func() any {
			return mfaLimited(d, uid, func() any {
				return totpCheck(d, key, uid, AsString(codeArg), window, false)
			})
		})
	}
}

// Totp_remove : Db -> Secret -> String -> Task Error ()
// Removes the authenticator and the recovery codes.
func Totp_remove(dbArg, keyArg, uidArg any) any {
	spaForgeKernel("Totp_remove")
	return func() any {
		d, _, uid, e := totpArgs("remove", dbArg, keyArg, uidArg)
		if e != nil {
			return Err[any, any](e)
		}
		return mfaAudit(d, uid, "auth.totp.remove", func() any {
			for _, q := range []string{"DELETE FROM sky_auth_totp WHERE user_id = %s", "DELETE FROM sky_auth_recovery WHERE user_id = %s"} {
				if _, err := d.conn.Exec(fmt.Sprintf(q, d.placeholder(1)), uid); err != nil {
					return Err[any, any](ErrFfi("Totp.remove: " + err.Error()))
				}
			}
			return Ok[any, any](struct{}{})
		})
	}
}

// Totp_isEnrolled : Db -> Secret -> String -> Task Error Bool
// True when the user has a confirmed authenticator.
func Totp_isEnrolled(dbArg, keyArg, uidArg any) any {
	spaForgeKernel("Totp_isEnrolled")
	return func() any {
		d, _, uid, e := totpArgs("isEnrolled", dbArg, keyArg, uidArg)
		if e != nil {
			return Err[any, any](e)
		}
		var confirmed sql.NullInt64
		err := d.conn.QueryRow(fmt.Sprintf("SELECT confirmed_at FROM sky_auth_totp WHERE user_id = %s", d.placeholder(1)), uid).Scan(&confirmed)
		if errors.Is(err, sql.ErrNoRows) {
			return Ok[any, any](false)
		}
		if err != nil {
			return Err[any, any](ErrFfi("Totp.isEnrolled: " + err.Error()))
		}
		return Ok[any, any](confirmed.Valid)
	}
}

// ── Recovery codes ───────────────────────────────────────────────────

func recoveryHash(uid, code string) string {
	norm := strings.ToUpper(strings.NewReplacer("-", "", " ", "").Replace(code))
	h := sha256.Sum256([]byte("sky-recovery-v1\x00" + uid + "\x00" + norm))
	return hex.EncodeToString(h[:])
}

// newRecoveryCodes replaces the user's recovery codes with a new set and
// returns them (the only time they are readable).
func newRecoveryCodes(d *SkyDb, uid string) any {
	codes := make([]any, 0, totpRecoveryCount)
	hashes := make([]string, 0, totpRecoveryCount)
	for i := 0; i < totpRecoveryCount; i++ {
		b := make([]byte, 7)
		if _, err := rand.Read(b); err != nil {
			return Err[any, any](ErrFfi("recovery codes: system RNG: " + err.Error()))
		}
		c := totpB32.EncodeToString(b)[:totpRecoveryChars]
		shown := c[:5] + "-" + c[5:]
		codes = append(codes, Secret{v: shown})
		hashes = append(hashes, recoveryHash(uid, shown))
	}
	tx, err := d.conn.Begin()
	if err != nil {
		return Err[any, any](ErrFfi("recovery codes: " + err.Error()))
	}
	defer func() { _ = tx.Rollback() }()
	if _, err := tx.Exec(fmt.Sprintf("DELETE FROM sky_auth_recovery WHERE user_id = %s", d.placeholder(1)), uid); err != nil {
		return Err[any, any](ErrFfi("recovery codes: " + err.Error()))
	}
	ins := fmt.Sprintf("INSERT INTO sky_auth_recovery (user_id, code_hash, used_at) VALUES (%s, %s, NULL)", d.placeholder(1), d.placeholder(2)) // #nosec G201 -- only dialect placeholders are formatted; values are bound parameters
	for _, h := range hashes {
		if _, err := tx.Exec(ins, uid, h); err != nil {
			return Err[any, any](authWriteError("recovery codes", err, "the codes changed at the same time; ask for new codes"))
		}
	}
	if err := tx.Commit(); err != nil {
		return Err[any, any](ErrFfi("recovery codes: " + err.Error()))
	}
	return Ok[any, any](codes)
}

// Totp_recoveryCodes : Db -> Secret -> String -> Task Error (List Secret)
// A new set of recovery codes for a user with a confirmed authenticator.
func Totp_recoveryCodes(dbArg, keyArg, uidArg any) any {
	spaForgeKernel("Totp_recoveryCodes")
	return func() any {
		d, _, uid, e := totpArgs("recoveryCodes", dbArg, keyArg, uidArg)
		if e != nil {
			return Err[any, any](e)
		}
		return mfaAudit(d, uid, "auth.recovery.regenerate", func() any {
			var confirmed sql.NullInt64
			err := d.conn.QueryRow(fmt.Sprintf("SELECT confirmed_at FROM sky_auth_totp WHERE user_id = %s", d.placeholder(1)), uid).Scan(&confirmed)
			if errors.Is(err, sql.ErrNoRows) || (err == nil && !confirmed.Valid) {
				return Err[any, any](ErrNotFound())
			}
			if err != nil {
				return Err[any, any](ErrFfi("Totp.recoveryCodes: " + err.Error()))
			}
			return newRecoveryCodes(d, uid)
		})
	}
}

// Totp_useRecoveryCode : Db -> Secret -> String -> Secret -> Task Error ()
// Uses one recovery code (once).
func Totp_useRecoveryCode(dbArg, keyArg, uidArg, codeArg any) any {
	spaForgeKernel("Totp_useRecoveryCode")
	return func() any {
		d, _, uid, e := totpArgs("useRecoveryCode", dbArg, keyArg, uidArg)
		if e != nil {
			return Err[any, any](e)
		}
		return mfaAudit(d, uid, "auth.recovery.use", func() any {
			return mfaLimited(d, uid, func() any {
				StackGuard()

				h := recoveryHash(uid, secretReveal(codeArg))
				res, err := d.conn.Exec(fmt.Sprintf("UPDATE sky_auth_recovery SET used_at = %s WHERE user_id = %s AND code_hash = %s AND used_at IS NULL", // #nosec G201 -- dialect placeholders only
					d.placeholder(1), d.placeholder(2), d.placeholder(3)), totpNow().Unix(), uid, h)
				if err != nil {
					return Err[any, any](ErrFfi("Totp.useRecoveryCode: " + err.Error()))
				}
				if n, _ := res.RowsAffected(); n != 1 {
					return Err[any, any](ErrPermissionDenied("the recovery code is not valid"))
				}
				return Ok[any, any](struct{}{})
			})
		})
	}
}
