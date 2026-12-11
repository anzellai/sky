//go:build !js

package rt

import (
	"crypto/sha1" // #nosec G505 -- RFC 6238 test vectors
	"net/url"
	"strings"
	"testing"
	"time"
)

// RFC 6238 Appendix B: every vector, for SHA-1, SHA-256 and SHA-512, 8 digits.
func TestTotpRFC6238Vectors(t *testing.T) {
	seeds := []string{
		"12345678901234567890",
		"12345678901234567890123456789012",
		"1234567890123456789012345678901234567890123456789012345678901234",
	}
	vectors := []struct {
		t    int
		want [3]string
	}{
		{59, [3]string{"94287082", "46119246", "90693936"}},
		{1111111109, [3]string{"07081804", "68084774", "25091201"}},
		{1111111111, [3]string{"14050471", "67062674", "99943326"}},
		{1234567890, [3]string{"89005924", "91819424", "93441116"}},
		{2000000000, [3]string{"69279037", "90698825", "38618901"}},
		{20000000000, [3]string{"65353130", "77737706", "47863826"}},
	}
	for _, v := range vectors {
		for alg := 0; alg < 3; alg++ {
			res := Totp_code(alg, 8, 30, Secret{v: seeds[alg]}, v.t)
			r, ok := res.(SkyResult[any, any])
			if !ok || r.Tag != 0 || r.OkValue != v.want[alg] {
				t.Errorf("T=%d alg=%d: got %v, want %s", v.t, alg, res, v.want[alg])
			}
		}
	}
}

// RFC 4226 Appendix D: HOTP for counters 0 to 9.
func TestHotpRFC4226Vectors(t *testing.T) {
	want := []string{"755224", "287082", "359152", "969429", "338314", "254676", "287922", "162583", "399871", "520489"}
	for c, w := range want {
		if got := totpCode(sha1.New, []byte("12345678901234567890"), uint64(c), 6); got != w {
			t.Errorf("counter %d: got %s, want %s", c, got, w)
		}
	}
}

// totpTestClock pins the TOTP clock and returns a setter.
func totpTestClock(t *testing.T, start time.Time) func(time.Time) {
	t.Helper()
	now := start
	old := totpNow
	totpNow = func() time.Time { return now }
	t.Cleanup(func() { totpNow = old })
	return func(n time.Time) { now = n }
}

func totpCurrent(t *testing.T, b32 string, at time.Time) string {
	t.Helper()
	key, err := totpB32.DecodeString(b32)
	if err != nil {
		t.Fatal(err)
	}
	return totpCode(sha1.New, key, uint64(at.Unix()/30), 6)
}

func resultErrCode(res any) string {
	_, _, e := anyResultView(res)
	if f, ok := DomainOf(e); ok {
		return f.Code
	}
	if k, ok := errorKindTagOf(e); ok {
		return errorKindCtors[k]
	}
	return ""
}

func TestTotpEnrolConfirmVerifyReplayAndRecovery(t *testing.T) {
	auditInstalled.Store(nil)
	d := auditOpenSqliteFile(t)
	key := Secret{v: strings.Repeat("k", 32)}
	t0 := time.Unix(1_900_000_000, 0)
	set := totpTestClock(t, t0)

	pair := mustOk(t, runTaskRes(t, Totp_enrol(d, key, "7", "Acme", "ada@example.com")), "enrol").(SkyTuple2)
	b32, uri := secretReveal(pair.V0), secretReveal(pair.V1)
	u, err := url.Parse(uri)
	if err != nil || u.Scheme != "otpauth" || u.Host != "totp" || u.Query().Get("secret") != b32 || u.Query().Get("issuer") != "Acme" {
		t.Fatalf("otpauth URI: %s", uri)
	}
	// A pending factor does not verify.
	mustErr(t, runTaskRes(t, Totp_verify(d, key, "7", totpCurrent(t, b32, t0), 1)), "verify before confirm")
	// Confirm with the current code: recovery codes come back.
	codes := mustOk(t, runTaskRes(t, Totp_confirm(d, key, "7", totpCurrent(t, b32, t0), 1)), "confirm").([]any)
	if len(codes) != 10 {
		t.Fatalf("want 10 recovery codes, got %d", len(codes))
	}
	if ok := mustOk(t, runTaskRes(t, Totp_isEnrolled(d, key, "7")), "isEnrolled"); ok != true {
		t.Fatal("a confirmed factor must be enrolled")
	}
	// The code used at confirm cannot be used again (replay).
	res := runTaskRes(t, Totp_verify(d, key, "7", totpCurrent(t, b32, t0), 1))
	if resultErrCode(res) != "PermissionDenied" {
		t.Fatalf("a replayed code must be refused, got %v", res)
	}
	// The next step verifies; one step of drift either side is accepted.
	t1 := t0.Add(30 * time.Second)
	set(t1)
	mustOk(t, runTaskRes(t, Totp_verify(d, key, "7", totpCurrent(t, b32, t1.Add(30*time.Second)), 1)), "verify +1 step")
	// Two steps ahead is outside the window.
	mustErr(t, runTaskRes(t, Totp_verify(d, key, "7", totpCurrent(t, b32, t1.Add(120*time.Second)), 1)), "verify +4 steps")
	// A code under another key does not open the secret.
	mustErr(t, runTaskRes(t, Totp_verify(d, Secret{v: strings.Repeat("x", 32)}, "7", totpCurrent(t, b32, t1), 1)), "other key")

	// A recovery code works once.
	first := codes[0]
	mustOk(t, runTaskRes(t, Totp_useRecoveryCode(d, key, "7", first)), "recovery code")
	mustErr(t, runTaskRes(t, Totp_useRecoveryCode(d, key, "7", first)), "recovery code twice")
	// A new set replaces the old one.
	mustOk(t, runTaskRes(t, Totp_recoveryCodes(d, key, "7")), "regenerate")
	mustErr(t, runTaskRes(t, Totp_useRecoveryCode(d, key, "7", codes[1])), "old set")

	// Codes are stored only as hashes.
	var stored int
	d.conn.QueryRow(`SELECT COUNT(*) FROM sky_auth_recovery WHERE code_hash = ?`, secretReveal(codes[2])).Scan(&stored)
	if stored != 0 {
		t.Fatal("a recovery code must not be stored in clear")
	}
	var sealed string
	d.conn.QueryRow(`SELECT sealed FROM sky_auth_totp WHERE user_id = '7'`).Scan(&sealed)
	if strings.Contains(sealed, b32) {
		t.Fatal("the TOTP secret must be stored sealed")
	}

	mustOk(t, runTaskRes(t, Totp_remove(d, key, "7")), "remove")
	if ok := mustOk(t, runTaskRes(t, Totp_isEnrolled(d, key, "7")), "isEnrolled"); ok != false {
		t.Fatal("a removed factor must not be enrolled")
	}

	// Every factor change and use is in the audit trail.
	got := strings.Join(auditRows(t, d), "\n")
	for _, want := range []string{
		"auth.totp.enrolStart success user:7 user:7",
		"auth.totp.verify denied user:7 user:7",
		"auth.totp.enrol success user:7 user:7",
		"auth.totp.verify success user:7 user:7",
		"auth.recovery.use success user:7 user:7",
		"auth.recovery.use denied user:7 user:7",
		"auth.recovery.regenerate success user:7 user:7",
		"auth.totp.remove success user:7 user:7",
	} {
		if !strings.Contains(got, want) {
			t.Errorf("audit trail lacks %q:\n%s", want, got)
		}
	}
	if v, _ := verifyAuditStore(d, nil); !v.ok {
		t.Fatalf("the audit chain must verify: %+v", v)
	}
	auditDbLogs.mu.Lock()
	delete(auditDbLogs.m, d.conn)
	auditDbLogs.mu.Unlock()
}

// Five failed codes in 15 minutes lock the factor with TooManyAttempts, even
// for the right code; the lock ends after the window.
func TestTotpRateLimit(t *testing.T) {
	auditInstalled.Store(nil)
	d := auditOpenSqliteFile(t)
	key := Secret{v: strings.Repeat("k", 32)}
	t0 := time.Unix(1_900_000_000, 0)
	set := totpTestClock(t, t0)
	pair := mustOk(t, runTaskRes(t, Totp_enrol(d, key, "9", "Acme", "bo")), "enrol").(SkyTuple2)
	b32 := secretReveal(pair.V0)
	mustOk(t, runTaskRes(t, Totp_confirm(d, key, "9", totpCurrent(t, b32, t0), 1)), "confirm")
	for i := 0; i < 5; i++ {
		mustErr(t, runTaskRes(t, Totp_verify(d, key, "9", "000000", 0)), "bad code")
	}
	t1 := t0.Add(60 * time.Second)
	set(t1)
	res := runTaskRes(t, Totp_verify(d, key, "9", totpCurrent(t, b32, t1), 0))
	if resultErrCode(res) != "TooManyAttempts" {
		t.Fatalf("the sixth try must be TooManyAttempts, got %v", res)
	}
	t2 := t0.Add(16 * time.Minute)
	set(t2)
	mustOk(t, runTaskRes(t, Totp_verify(d, key, "9", totpCurrent(t, b32, t2), 0)), "after the window")
	auditDbLogs.mu.Lock()
	delete(auditDbLogs.m, d.conn)
	auditDbLogs.mu.Unlock()
}
