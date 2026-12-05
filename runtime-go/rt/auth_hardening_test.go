//go:build !js

package rt

// Std.Auth hardening (v0.33.0): Argon2id by default with automatic rehash,
// one refusal for unknown / wrong / disabled, a dummy verify on the unknown
// path, sign-in limits, the bcrypt cost floor, and the Argon2id memory gate.

import (
	"database/sql"
	"fmt"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"golang.org/x/crypto/bcrypt"
)

func openFileAuthDbP3(t *testing.T) *SkyDb {
	t.Helper()
	conn, err := sql.Open("sqlite", filepath.Join(t.TempDir(), "auth.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { conn.Close() })
	return &SkyDb{conn: conn, driver: "sqlite"}
}

func p3Run(t *testing.T, task any) SkyResult[any, any] {
	t.Helper()
	return runTaskRes(t, task).(SkyResult[any, any])
}

func p3MustRegister(t *testing.T, d *SkyDb, email, pw string) int {
	t.Helper()
	r := p3Run(t, Auth_register(d, email, pw))
	if r.Tag != 0 {
		t.Fatalf("register %s: %s", email, p3ErrMsg(r.ErrValue))
	}
	return r.OkValue.(int)
}

func p3StoredHash(t *testing.T, d *SkyDb, email string) string {
	t.Helper()
	var h string
	if err := d.conn.QueryRow("SELECT password_hash FROM users WHERE email = ?", email).Scan(&h); err != nil {
		t.Fatal(err)
	}
	return h
}

// countVerifies swaps the verify seam for a counting wrapper.
func countVerifies(t *testing.T) *atomic.Int64 {
	t.Helper()
	var n atomic.Int64
	old := authPasswordVerify
	authPasswordVerify = func(pw, hash string) (bool, bool) {
		n.Add(1)
		return old(pw, hash)
	}
	t.Cleanup(func() { authPasswordVerify = old })
	return &n
}

// ── B1: Argon2id ───────────────────────────────────────────

func TestArgon2idIsTheDefaultHash(t *testing.T) {
	r := p3Result(t, Auth_hashPassword("correct-horse-1"))
	if r.Tag != 0 {
		t.Fatal(p3ErrMsg(r.ErrValue))
	}
	h := r.OkValue.(string)
	if !strings.HasPrefix(h, "$argon2id$v=19$m=19456,t=2,p=1$") {
		t.Fatalf("hashPassword must produce an Argon2id PHC string at the OWASP defaults, got %q", h)
	}
	p, salt, key, ok := parseArgon2PHC(h)
	if !ok || p != argon2Defaults || len(salt) != 16 || len(key) != 32 {
		t.Fatalf("PHC fields wrong: %+v salt=%d key=%d ok=%v", p, len(salt), len(key), ok)
	}
}

func TestArgon2idRoundTrip(t *testing.T) {
	h := p3Result(t, Auth_hashPassword("correct-horse-1")).OkValue.(string)
	if Auth_verifyPassword("correct-horse-1", h) != Ok[any, any](true) {
		t.Fatal("the right password did not verify")
	}
	if Auth_verifyPassword("correct-horse-2", h) != Ok[any, any](false) {
		t.Fatal("a wrong password verified")
	}
	if h2 := p3Result(t, Auth_hashPassword("correct-horse-1")).OkValue.(string); h2 == h {
		t.Fatal("two hashes of one password must differ (random salt)")
	}
}

func TestTamperedArgon2PHCIsRefused(t *testing.T) {
	h := p3Result(t, Auth_hashPassword("correct-horse-1")).OkValue.(string)
	parts := strings.Split(h, "$")
	flip := func(s string) string {
		b := []byte(s)
		if b[0] == 'A' {
			b[0] = 'B'
		} else {
			b[0] = 'A'
		}
		return string(b)
	}
	tampered := map[string]string{
		"key byte":        strings.Join(append(append([]string{}, parts[:5]...), flip(parts[5])), "$"),
		"salt byte":       strings.Join([]string{"", parts[1], parts[2], parts[3], flip(parts[4]), parts[5]}, "$"),
		"memory lowered":  strings.Replace(h, "m=19456", "m=19455", 1),
		"time raised":     strings.Replace(h, "t=2", "t=3", 1),
		"version":         strings.Replace(h, "v=19", "v=16", 1),
		"argon2i":         strings.Replace(h, "$argon2id$", "$argon2i$", 1),
		"huge memory":     strings.Replace(h, "m=19456", "m=4194304", 1),
		"leading zero":    strings.Replace(h, "t=2", "t=02", 1),
		"extra field":     h + "$x",
		"padded base64":   h + "=",
		"empty":           "",
		"unknown prefix":  "$scrypt$" + h,
		"parameter order": strings.Replace(h, "m=19456,t=2,p=1", "t=2,m=19456,p=1", 1),
	}
	for name, bad := range tampered {
		if Auth_verifyPassword("correct-horse-1", bad) != Ok[any, any](false) {
			t.Fatalf("tampered PHC (%s) verified: %q", name, bad)
		}
	}
}

func TestHashPasswordWithOnlyRaisesParameters(t *testing.T) {
	for name, args := range map[string][3]int{
		"memory below the default":      {argon2DefaultMemoryKiB - 1, 2, 1},
		"iterations below the default":  {argon2DefaultMemoryKiB, 1, 1},
		"parallelism below the default": {argon2DefaultMemoryKiB, 2, 0},
		"memory above the cap":          {argon2MaxMemoryKiB + 1, 2, 1},
		"iterations above the cap":      {argon2DefaultMemoryKiB, argon2MaxTime + 1, 1},
	} {
		r := p3Result(t, AuthK_hashPasswordWith(args[0], args[1], args[2], "correct-horse-1"))
		if r.Tag != 1 || p3ErrKindTag(r.ErrValue) != errKindInvalidInput {
			t.Fatalf("%s: want InvalidInput, got %+v", name, r)
		}
	}
	r := p3Result(t, AuthK_hashPasswordWith(32768, 3, 2, "correct-horse-1"))
	if r.Tag != 0 {
		t.Fatal(p3ErrMsg(r.ErrValue))
	}
	h := r.OkValue.(string)
	if !strings.HasPrefix(h, "$argon2id$v=19$m=32768,t=3,p=2$") {
		t.Fatalf("raised parameters not in the PHC string: %q", h)
	}
	if ok, rehash := verifyPasswordHash("correct-horse-1", h); !ok || rehash {
		t.Fatalf("a stronger-than-default hash must verify without a rehash: ok=%v rehash=%v", ok, rehash)
	}
}

func TestOldBcryptHashSignsInAndIsUpgraded(t *testing.T) {
	d := openFileAuthDbP3(t)
	p3MustRegister(t, d, "old@example.com", "correct-horse-1")
	old, err := bcrypt.GenerateFromPassword([]byte("correct-horse-1"), 10)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := d.conn.Exec("UPDATE users SET password_hash = ? WHERE email = ?", string(old), "old@example.com"); err != nil {
		t.Fatal(err)
	}
	if r := p3Run(t, Auth_login(d, "old@example.com", "correct-horse-1")); r.Tag != 0 {
		t.Fatalf("a bcrypt hash must still sign in: %s", p3ErrMsg(r.ErrValue))
	}
	h := p3StoredHash(t, d, "old@example.com")
	if !strings.HasPrefix(h, "$argon2id$v=19$m=19456,t=2,p=1$") {
		t.Fatalf("the bcrypt hash was not upgraded on sign-in: %q", h)
	}
	if r := p3Run(t, Auth_login(d, "old@example.com", "correct-horse-1")); r.Tag != 0 {
		t.Fatalf("the upgraded hash must sign in: %s", p3ErrMsg(r.ErrValue))
	}
	if r := p3Run(t, Auth_login(d, "old@example.com", "wrong-horse-1")); r.Tag != 1 {
		t.Fatal("the upgraded hash accepted a wrong password")
	}
}

func TestWeakArgon2HashIsUpgradedOnSignIn(t *testing.T) {
	d := openFileAuthDbP3(t)
	p3MustRegister(t, d, "weak@example.com", "correct-horse-1")
	weak, err := argon2Hash("correct-horse-1", argon2Params{memoryKiB: 8192, time: 1, threads: 1})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := d.conn.Exec("UPDATE users SET password_hash = ? WHERE email = ?", weak, "weak@example.com"); err != nil {
		t.Fatal(err)
	}
	if r := p3Run(t, Auth_login(d, "weak@example.com", "correct-horse-1")); r.Tag != 0 {
		t.Fatal(p3ErrMsg(r.ErrValue))
	}
	if h := p3StoredHash(t, d, "weak@example.com"); !strings.HasPrefix(h, "$argon2id$v=19$m=19456,t=2,p=1$") {
		t.Fatalf("a below-default Argon2id hash was not upgraded: %q", h)
	}
}

// ── A: one refusal, dummy verify, disabled after verify ────

func TestLoginGivesOneErrorForUnknownWrongAndDisabled(t *testing.T) {
	d := openFileAuthDbP3(t)
	p3MustRegister(t, d, "a@example.com", "correct-horse-1")
	uid := p3MustRegister(t, d, "off@example.com", "correct-horse-1")
	if r := p3Run(t, Auth_disableUser(d, strconv.Itoa(uid))); r.Tag != 0 {
		t.Fatal(p3ErrMsg(r.ErrValue))
	}
	var msgs []string
	for _, c := range [][2]string{
		{"nobody@example.com", "correct-horse-1"},
		{"a@example.com", "wrong-horse-1"},
		{"off@example.com", "correct-horse-1"},
		{"off@example.com", "wrong-horse-1"},
	} {
		r := p3Run(t, Auth_login(d, c[0], c[1]))
		if r.Tag != 1 || p3ErrKindTag(r.ErrValue) != errKindPermissionDenied {
			t.Fatalf("%v: want PermissionDenied, got %+v", c, r)
		}
		msgs = append(msgs, p3ErrMsg(r.ErrValue))
	}
	for _, m := range msgs {
		if m != "auth.login: invalid email or password" {
			t.Fatalf("every refusal must be the same text, got %q", msgs)
		}
	}
}

// Falsifier: remove the dummy verify on the unknown-email path and this
// goes red.
func TestLoginUnknownEmailRunsADummyVerify(t *testing.T) {
	d := openFileAuthDbP3(t)
	p3MustRegister(t, d, "a@example.com", "correct-horse-1")
	n := countVerifies(t)
	p3Run(t, Auth_login(d, "nobody@example.com", "correct-horse-1"))
	if n.Load() != 1 {
		t.Fatalf("the unknown-email path must run one password verify (a dummy), ran %d", n.Load())
	}
}

func TestLoginChecksDisabledAfterTheVerify(t *testing.T) {
	d := openFileAuthDbP3(t)
	uid := p3MustRegister(t, d, "off@example.com", "correct-horse-1")
	p3Run(t, Auth_disableUser(d, strconv.Itoa(uid)))
	n := countVerifies(t)
	p3Run(t, Auth_login(d, "off@example.com", "correct-horse-1"))
	if n.Load() != 1 {
		t.Fatalf("a disabled account must cost one verify like any other, ran %d", n.Load())
	}
}

func TestLoginRunsTheSchemaOncePerHandle(t *testing.T) {
	d := openFileAuthDbP3(t)
	before := authSchemaRuns.Load()
	p3MustRegister(t, d, "a@example.com", "correct-horse-1")
	for i := 0; i < 3; i++ {
		p3Run(t, Auth_login(d, "a@example.com", "correct-horse-1"))
	}
	if got := authSchemaRuns.Load() - before; got != 1 {
		t.Fatalf("auth DDL ran %d times on one handle, want 1", got)
	}
}

// ── A: sign-in limits ──────────────────────────────────────

// fastVerify replaces the verify seam with a plain comparison against a
// fixed hash, so the limit tests run hundreds of attempts quickly.
func fastVerify(t *testing.T) {
	t.Helper()
	old := authPasswordVerify
	authPasswordVerify = func(pw, hash string) (bool, bool) {
		return hash == "fast:"+pw, false
	}
	t.Cleanup(func() { authPasswordVerify = old })
}

func p3SetHash(t *testing.T, d *SkyDb, email, pw string) {
	t.Helper()
	if _, err := d.conn.Exec("UPDATE users SET password_hash = ? WHERE email = ?", "fast:"+pw, email); err != nil {
		t.Fatal(err)
	}
}

func loginFrom(t *testing.T, d *SkyDb, email, pw, ip string, n int) SkyResult[any, any] {
	t.Helper()
	return p3Run(t, AuthK_loginWith(d, email, pw, ip, n, 900))
}

func isTooMany(r SkyResult[any, any]) bool {
	return r.Tag == 1 && strings.Contains(p3ErrMsg(r.ErrValue), "too many failed sign-in attempts")
}

func TestLoginWithLimitsTheEmailAndAddressPair(t *testing.T) {
	d := openFileAuthDbP3(t)
	p3MustRegister(t, d, "v@example.com", "correct-horse-1")
	p3SetHash(t, d, "v@example.com", "correct-horse-1")
	fastVerify(t)
	for i := 0; i < 3; i++ {
		if r := loginFrom(t, d, "v@example.com", "guess", "203.0.113.9", 3); isTooMany(r) {
			t.Fatalf("attempt %d refused early", i+1)
		}
	}
	if r := loginFrom(t, d, "v@example.com", "correct-horse-1", "203.0.113.9", 3); !isTooMany(r) {
		t.Fatalf("the 4th attempt from the same address must be refused, even with the right password: %+v", r)
	}
	// The owner, on another address, still signs in.
	if r := loginFrom(t, d, "v@example.com", "correct-horse-1", "198.51.100.7", 3); r.Tag != 0 {
		t.Fatalf("the owner on another address must still sign in: %s", p3ErrMsg(r.ErrValue))
	}
	// Case changes do not reset the count.
	if r := loginFrom(t, d, "V@Example.com", "guess", "203.0.113.9", 3); !isTooMany(r) {
		t.Fatal("a case variant of the email escaped the pair limit")
	}
}

func TestLoginWithLimitsOneAddressAcrossAccounts(t *testing.T) {
	d := openFileAuthDbP3(t)
	fastVerify(t)
	ip := "203.0.113.50"
	limit := 2 * authIPFactor
	for i := 0; i < limit; i++ {
		if r := loginFrom(t, d, fmt.Sprintf("u%d@example.com", i), "guess", ip, 2); isTooMany(r) {
			t.Fatalf("attempt %d refused before the per-address bucket (%d) was full", i+1, limit)
		}
	}
	if r := loginFrom(t, d, "fresh@example.com", "guess", ip, 2); !isTooMany(r) {
		t.Fatal("one address walked through more accounts than its bucket allows")
	}
}

func TestLoginWithHasALooserPerEmailCeiling(t *testing.T) {
	d := openFileAuthDbP3(t)
	p3MustRegister(t, d, "v@example.com", "correct-horse-1")
	p3SetHash(t, d, "v@example.com", "correct-horse-1")
	fastVerify(t)
	ceiling := 2 * authEmailFactor
	for i := 0; i < ceiling; i++ {
		loginFrom(t, d, "v@example.com", "guess", fmt.Sprintf("192.0.2.%d", i), 2)
	}
	if r := loginFrom(t, d, "v@example.com", "correct-horse-1", "198.51.100.200", 2); !isTooMany(r) {
		t.Fatal("the per-email ceiling did not stop a guesser spread over many addresses")
	}
}

func TestPlainLoginAppliesOnlyThePerEmailCeiling(t *testing.T) {
	d := openFileAuthDbP3(t)
	p3MustRegister(t, d, "v@example.com", "correct-horse-1")
	p3SetHash(t, d, "v@example.com", "correct-horse-1")
	fastVerify(t)
	for i := 0; i < authDefaultAttempts+2; i++ {
		p3Run(t, Auth_login(d, "v@example.com", "guess"))
	}
	if r := p3Run(t, Auth_login(d, "v@example.com", "correct-horse-1")); r.Tag != 0 {
		t.Fatalf("plain login must not apply the pair limit: %s", p3ErrMsg(r.ErrValue))
	}
	for i := 0; i < authDefaultAttempts*authEmailFactor; i++ {
		p3Run(t, Auth_login(d, "v@example.com", "guess"))
	}
	if r := p3Run(t, Auth_login(d, "v@example.com", "correct-horse-1")); !isTooMany(r) {
		t.Fatal("plain login must stop at the per-email ceiling")
	}
}

func TestLoginLimitsPrecedence(t *testing.T) {
	t.Setenv("SKY_AUTH_LOGIN_MAX_ATTEMPTS", "")
	if l := authResolveLimits(0, 0); l.attempts != 5 || l.window != 15*time.Minute {
		t.Fatalf("default: %+v", l)
	}
	t.Setenv("SKY_AUTH_LOGIN_MAX_ATTEMPTS", "2")
	if l := authResolveLimits(0, 0); l.attempts != 2 {
		t.Fatalf("the env var must lower the default: %+v", l)
	}
	t.Setenv("SKY_AUTH_LOGIN_MAX_ATTEMPTS", "50")
	if l := authResolveLimits(0, 0); l.attempts != 5 {
		t.Fatalf("the env var must never raise the default: %+v", l)
	}
	if l := authResolveLimits(8, 60); l.attempts != 8 || l.window != time.Minute {
		t.Fatalf("the builder must win: %+v", l)
	}
}

func TestTooManyAttemptsIsATypedRetryableFailure(t *testing.T) {
	r := authTooManyAttempts(authLimits{attempts: 5, window: 15 * time.Minute}).(SkyResult[any, any])
	if p3ErrKindTag(r.ErrValue) != errKindPermissionDenied {
		t.Fatalf("kind: %d", p3ErrKindTag(r.ErrValue))
	}
	if s := fmt.Sprintf("%+v", r.ErrValue); !strings.Contains(s, "TooManyAttempts") || !strings.Contains(s, "auth") {
		t.Fatalf("the refusal must carry the auth/TooManyAttempts domain failure: %s", s)
	}
}

// ── bcrypt cost floor ──────────────────────────────────────

func TestHashPasswordCostFloor(t *testing.T) {
	old := authTestMode
	t.Cleanup(func() { authTestMode = old })
	authTestMode = func() bool { return false }
	if r := p3Result(t, Auth_hashPasswordCost("correct-horse-1", 9)); r.Tag != 1 || p3ErrKindTag(r.ErrValue) != errKindInvalidInput {
		t.Fatalf("cost 9 must be refused outside test mode: %+v", r)
	}
	if r := p3Result(t, Auth_hashPasswordCost("correct-horse-1", 10)); r.Tag != 0 {
		t.Fatal(p3ErrMsg(r.ErrValue))
	}
	authTestMode = func() bool { return true }
	if r := p3Result(t, Auth_hashPasswordCost("correct-horse-1", 4)); r.Tag != 0 {
		t.Fatalf("test mode may use a low cost: %s", p3ErrMsg(r.ErrValue))
	}
}

// ── Argon2id memory gate ───────────────────────────────────

func TestArgon2HashesShareAMemoryBudget(t *testing.T) {
	oldKey, oldGate := argon2Key, argon2Gate
	t.Cleanup(func() { argon2Key, argon2Gate = oldKey, oldGate })
	argon2Gate = &kibGate{capacity: 3 * argon2DefaultMemoryKiB}
	var cur, peak atomic.Int64
	argon2Key = func(pw, salt []byte, time, memory uint32, threads uint8, keyLen uint32) []byte {
		n := cur.Add(1)
		for {
			p := peak.Load()
			if n <= p || peak.CompareAndSwap(p, n) {
				break
			}
		}
		timeSleep(5)
		cur.Add(-1)
		return make([]byte, keyLen)
	}
	var wg sync.WaitGroup
	for i := 0; i < 12; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			_, _ = argon2Hash("correct-horse-1", argon2Defaults)
		}()
	}
	wg.Wait()
	if peak.Load() > 3 {
		t.Fatalf("%d hashes ran at once inside a 3-hash memory budget", peak.Load())
	}
}

func timeSleep(ms int) { time.Sleep(time.Duration(ms) * time.Millisecond) }

// A request's remoteAddr carries the port, which changes per connection; an
// IPv6 client holds a whole /64. Either would let one guesser look like many.
func TestLoginKeysTheClientAddressWithoutPortAndByIPv6Prefix(t *testing.T) {
	for in, want := range map[string]string{
		"203.0.113.9:51234":          "203.0.113.9",
		"203.0.113.9":                "203.0.113.9",
		"[2001:db8:1:2:aaaa::1]:443": "2001:db8:1:2::/64",
		"2001:db8:1:2:bbbb::7":       "2001:db8:1:2::/64",
		"::ffff:203.0.113.9":         "203.0.113.9",
		" 198.51.100.4 ":             "198.51.100.4",
		"not-an-address":             "not-an-address",
	} {
		if got := authClientKey(in); got != want {
			t.Fatalf("authClientKey(%q) = %q, want %q", in, got, want)
		}
	}
	d := openFileAuthDbP3(t)
	p3MustRegister(t, d, "v@example.com", "correct-horse-1")
	p3SetHash(t, d, "v@example.com", "correct-horse-1")
	fastVerify(t)
	for port := 40000; port < 40003; port++ {
		loginFrom(t, d, "v@example.com", "guess", fmt.Sprintf("203.0.113.9:%d", port), 3)
	}
	if r := loginFrom(t, d, "v@example.com", "guess", "203.0.113.9:40099", 3); !isTooMany(r) {
		t.Fatal("a new source port escaped the pair limit")
	}
}
