//go:build !js

package rt

// data_tls_test.go — the TLS policy for PostgreSQL and Redis (#415). The
// policy unit tests run everywhere. The live tests at the end run a real
// PostgreSQL with TLS (PostgreSQL binaries required, as for every live
// PostgreSQL gate) and an in-process TLS Redis (miniredis), each with a
// throwaway CA made in the test.

import (
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"database/sql"
	"encoding/pem"
	"fmt"
	"math/big"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/alicebob/miniredis/v2"
)

// tlsPolicyEnv clears the TLS policy and the production switch for one test.
func tlsPolicyEnv(t *testing.T) {
	t.Helper()
	resetEnvFor(t, "DB_TLS")
	resetEnvFor(t, "REDIS_TLS")
	resetEnvFor(t, "ENV")
	t.Setenv("ENV", "")
}

func mustRefuse(t *testing.T, err error, wants ...string) {
	t.Helper()
	if err == nil {
		t.Fatal("expected a refusal, got none")
	}
	if !isDataTlsError(err) {
		t.Fatalf("refusal must be a TLS policy error, got %T: %v", err, err)
	}
	for _, w := range wants {
		if !strings.Contains(err.Error(), w) {
			t.Fatalf("refusal must name %q; got: %v", w, err)
		}
	}
}

func TestDataTls_DevLeavesTheConnectionStringAlone(t *testing.T) {
	tlsPolicyEnv(t)
	dsn := "postgres://app@db.internal:5432/app?sslmode=disable"
	got, err := pgEnforceTls(dsn)
	if err != nil || got != dsn {
		t.Fatalf("dev: got (%q, %v), want the string unchanged", got, err)
	}
}

func TestDataTls_ProductionUpgradesANonLocalHostToVerifyFull(t *testing.T) {
	tlsPolicyEnv(t)
	t.Setenv("ENV", "production")
	for in, want := range map[string]string{
		"postgres://app@db.internal:5432/app":                "postgres://app@db.internal:5432/app?sslmode=verify-full",
		"postgres://app@db.internal/app?connect_timeout=5":   "postgres://app@db.internal/app?connect_timeout=5&sslmode=verify-full",
		"host=db.internal user=app dbname=app":               "host=db.internal user=app dbname=app sslmode=verify-full",
		"postgres://app@db.internal/app?sslmode=verify-full": "postgres://app@db.internal/app?sslmode=verify-full",
	} {
		got, err := pgEnforceTls(in)
		if err != nil || got != want {
			t.Fatalf("%q: got (%q, %v), want %q", in, got, err, want)
		}
	}
}

func TestDataTls_ProductionRefusesAWeakerSslmode(t *testing.T) {
	tlsPolicyEnv(t)
	t.Setenv("ENV", "production")
	for _, mode := range []string{"disable", "allow", "prefer", "require", "verify-ca"} {
		_, err := pgEnforceTls("postgres://app:secretpw@db.internal/app?sslmode=" + mode)
		mustRefuse(t, err, "Sky.Config.withDatabaseTls", "sslmode=verify-full", "sslmode="+mode, "db.internal")
		if strings.Contains(err.Error(), "secretpw") {
			t.Fatalf("the refusal must not print the password: %v", err)
		}
	}
	_, err := pgEnforceTls("host=db.internal user=app sslmode=require")
	mustRefuse(t, err, "sslmode=require")
}

func TestDataTls_ProductionExemptsLoopbackAndUnixSockets(t *testing.T) {
	tlsPolicyEnv(t)
	t.Setenv("ENV", "production")
	for _, dsn := range []string{
		"postgres://app@localhost/app?sslmode=disable",
		"postgres://app@127.0.0.1:5432/app?sslmode=disable",
		"postgres://app@[::1]:5432/app?sslmode=disable",
		"host=/tmp user=app dbname=app",
		"postgres:///app?host=/var/run/postgresql",
	} {
		got, err := pgEnforceTls(dsn)
		if err != nil || got != dsn {
			t.Fatalf("%q: got (%q, %v), want it unchanged", dsn, got, err)
		}
	}
}

func TestDataTls_CodeMayAllowPlaintextInProduction(t *testing.T) {
	tlsPolicyEnv(t)
	t.Setenv("ENV", "production")
	ApplyConfig(Config_withDatabaseTls("off", Config_withRedisTls("off", Config_default())))
	dsn := "postgres://app@db.internal/app?sslmode=disable"
	if got, err := pgEnforceTls(dsn); err != nil || got != dsn {
		t.Fatalf("TlsNotRequired: got (%q, %v), want the string unchanged", got, err)
	}
	if _, err := redisOptions("redis://cache.internal:6379/0"); err != nil {
		t.Fatalf("TlsNotRequired: redis:// must be allowed, got %v", err)
	}
}

func TestDataTls_OperatorMayOnlyStrengthen(t *testing.T) {
	tlsPolicyEnv(t)
	// Dev, loopback: the operator asks for verified TLS everywhere.
	_ = os.Setenv(skyEnvName("DB_TLS"), "verify-full")
	got, err := pgEnforceTls("postgres://app@localhost/app")
	if err != nil || !strings.HasSuffix(got, "sslmode=verify-full") {
		t.Fatalf("SKY_DB_TLS=verify-full: got (%q, %v)", got, err)
	}
	_, err = pgEnforceTls("postgres://app@localhost/app?sslmode=disable")
	mustRefuse(t, err, "SKY_DB_TLS=verify-full")

	// Only the one documented spelling counts: another value is ignored, so
	// a loopback plaintext DSN in development stays allowed.
	for _, v := range []string{"always", "on", "true", "1", "verify_full"} {
		_ = os.Setenv(skyEnvName("DB_TLS"), v)
		if _, err := pgEnforceTls("postgres://app@localhost/app?sslmode=disable"); err != nil {
			t.Fatalf("SKY_DB_TLS=%s must be ignored (only verify-full counts), got %v", v, err)
		}
	}

	// The operator cannot weaken the code value, nor the production default.
	_ = os.Setenv(skyEnvName("DB_TLS"), "off")
	t.Setenv("ENV", "production")
	_, err = pgEnforceTls("postgres://app@db.internal/app?sslmode=disable")
	mustRefuse(t, err, "Sky.Config.withDatabaseTls")
	ApplyConfig(Config_withDatabaseTls("always", Config_default()))
	_, err = pgEnforceTls("postgres://app@localhost/app?sslmode=disable")
	mustRefuse(t, err, "TlsAlways")
}

func TestDataTls_CodeAlwaysRequiresItForLoopbackInDev(t *testing.T) {
	tlsPolicyEnv(t)
	ApplyConfig(Config_withDatabaseTls("always", Config_withRedisTls("always", Config_default())))
	got, err := pgEnforceTls("postgres://app@localhost/app")
	if err != nil || !strings.HasSuffix(got, "?sslmode=verify-full") {
		t.Fatalf("TlsAlways: got (%q, %v)", got, err)
	}
	_, err = redisOptions("localhost:6379")
	mustRefuse(t, err, "Sky.Config.withRedisTls", "rediss://")
	// A unix socket is not a network path.
	if _, err := redisOptions("unix:///tmp/redis.sock"); err != nil {
		t.Fatalf("a unix socket is never refused, got %v", err)
	}
}

func TestDataTls_RedisInProduction(t *testing.T) {
	tlsPolicyEnv(t)
	t.Setenv("ENV", "production")
	_, err := redisOptions("redis://:pw@cache.internal:6379/0")
	mustRefuse(t, err, "Sky.Config.withRedisTls", "rediss://", "cache.internal")
	_, err = redisOptions("cache.internal:6379")
	mustRefuse(t, err, "rediss://")
	_, err = redisOptions("rediss://cache.internal:6379/0?skip_verify=true")
	mustRefuse(t, err, "skip_verify")
	opt, err := redisOptions("rediss://cache.internal:6379/0")
	if err != nil || opt.TLSConfig == nil || opt.TLSConfig.InsecureSkipVerify {
		t.Fatalf("rediss:// must pass with verification on: (%v, %v)", opt, err)
	}
	if _, err := redisOptions("localhost:6379"); err != nil {
		t.Fatalf("a loopback Redis is not a network path to protect: %v", err)
	}
}

func TestDataTls_StartupCheckRefusesTheConfiguredDatabase(t *testing.T) {
	tlsPolicyEnv(t)
	t.Setenv("ENV", "production")
	t.Setenv("DATABASE_URL", "postgres://app@db.internal/app?sslmode=disable")
	mustRefuse(t, checkDatabaseTlsAtStartup(), "Sky.Config.withDatabaseTls")
	t.Setenv("DATABASE_URL", "postgres://app@db.internal/app")
	if err := checkDatabaseTlsAtStartup(); err != nil {
		t.Fatalf("a DSN with no sslmode is upgraded, not refused: %v", err)
	}
}

func TestDataTls_SessionStoreRefusalIsFatalWithoutRetries(t *testing.T) {
	tlsPolicyEnv(t)
	ApplyConfig(Config_withRedisTls("always", Config_default()))
	var fatalMsg string
	oldFatalf, oldSleep := storeFatalf, storeSleep
	slept := 0
	storeFatalf = func(format string, args ...any) { fatalMsg = fmt.Sprintf(format, args...) }
	storeSleep = func(time.Duration) { slept++ }
	t.Cleanup(func() { storeFatalf, storeSleep = oldFatalf, oldSleep })
	// Dev mode: an explicit requirement still refuses to start.
	_ = chooseStore("redis", "redis://127.0.0.1:1", time.Minute, 0)
	if !strings.Contains(fatalMsg, "Sky.Config.withRedisTls") {
		t.Fatalf("the store must refuse to start naming the builder; got %q", fatalMsg)
	}
	if slept != 0 {
		t.Fatalf("a policy refusal is not retried; slept %d times", slept)
	}
}

// ── live: a real TLS PostgreSQL and a TLS Redis ─────────────────────────────

type testPKI struct {
	caPEM, certPEM, keyPEM []byte
	caFile                 string
	pair                   tls.Certificate
}

// newTestPKI makes a throwaway CA and a server certificate for localhost and
// 127.0.0.1, signed by it.
func newTestPKI(t *testing.T) testPKI {
	t.Helper()
	caKey, _ := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	caTmpl := &x509.Certificate{
		SerialNumber:          big.NewInt(1),
		Subject:               pkix.Name{CommonName: "sky test CA"},
		NotBefore:             time.Now().Add(-time.Hour),
		NotAfter:              time.Now().Add(24 * time.Hour),
		IsCA:                  true,
		KeyUsage:              x509.KeyUsageCertSign | x509.KeyUsageDigitalSignature,
		BasicConstraintsValid: true,
	}
	caDER, err := x509.CreateCertificate(rand.Reader, caTmpl, caTmpl, &caKey.PublicKey, caKey)
	if err != nil {
		t.Fatal(err)
	}
	ca, _ := x509.ParseCertificate(caDER)
	key, _ := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	tmpl := &x509.Certificate{
		SerialNumber: big.NewInt(2),
		Subject:      pkix.Name{CommonName: "localhost"},
		DNSNames:     []string{"localhost"},
		IPAddresses:  []net.IP{net.ParseIP("127.0.0.1")},
		NotBefore:    time.Now().Add(-time.Hour),
		NotAfter:     time.Now().Add(24 * time.Hour),
		KeyUsage:     x509.KeyUsageDigitalSignature,
		ExtKeyUsage:  []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
	}
	der, err := x509.CreateCertificate(rand.Reader, tmpl, ca, &key.PublicKey, caKey)
	if err != nil {
		t.Fatal(err)
	}
	keyDER, _ := x509.MarshalECPrivateKey(key)
	p := testPKI{
		caPEM:   pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: caDER}),
		certPEM: pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der}),
		keyPEM:  pem.EncodeToMemory(&pem.Block{Type: "EC PRIVATE KEY", Bytes: keyDER}),
	}
	p.caFile = filepath.Join(t.TempDir(), "ca.pem")
	if err := os.WriteFile(p.caFile, p.caPEM, 0o600); err != nil {
		t.Fatal(err)
	}
	p.pair, err = tls.X509KeyPair(p.certPEM, p.keyPEM)
	if err != nil {
		t.Fatal(err)
	}
	return p
}

func freeTCPPort(t *testing.T) int {
	t.Helper()
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer l.Close()
	return l.Addr().(*net.TCPAddr).Port
}

// tlsPostgres starts a PostgreSQL cluster that listens on 127.0.0.1 with TLS
// on (the PKI's server certificate) and returns its port and a superuser DSN
// over the unix socket (for turning TLS off mid-test).
func tlsPostgres(t *testing.T, pki testPKI) (int, string) {
	t.Helper()
	bin := requirePgBinDir(t)
	root := durableTestDir(t, "tls-pg")
	data := filepath.Join(root, "d")
	sock := filepath.Join(root, "s")
	if err := os.MkdirAll(sock, 0o700); err != nil {
		t.Fatal(err)
	}
	run := func(name string, args ...string) {
		t.Helper()
		cmd := exec.Command(filepath.Join(bin, name), args...)
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("%s %v: %v\n%s", name, args, err, out)
		}
	}
	run("initdb", "-D", data, "-U", "sky", "--auth=trust", "-E", "UTF8", "--no-locale")
	if err := os.WriteFile(filepath.Join(data, "server.crt"), pki.certPEM, 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(data, "server.key"), pki.keyPEM, 0o600); err != nil {
		t.Fatal(err)
	}
	port := freeTCPPort(t)
	conf := fmt.Sprintf("\nlisten_addresses = '127.0.0.1'\nport = %d\nunix_socket_directories = '%s'\nssl = on\nmax_connections = 20\nshared_buffers = 16MB\n", port, sock)
	f, err := os.OpenFile(filepath.Join(data, "postgresql.conf"), os.O_APPEND|os.O_WRONLY, 0o600)
	if err != nil {
		t.Fatal(err)
	}
	_, _ = f.WriteString(conf)
	_ = f.Close()
	run("pg_ctl", "-D", data, "-w", "-t", "60", "-l", filepath.Join(root, "log"), "start")
	t.Cleanup(func() {
		_ = exec.Command(filepath.Join(bin, "pg_ctl"), "-D", data, "-m", "immediate", "-w", "stop").Run()
	})
	return port, fmt.Sprintf("host=%s port=%d user=sky dbname=postgres sslmode=disable", sock, port)
}

func connectResult(t *testing.T, dsn string) SkyResult[any, any] {
	t.Helper()
	fn, ok := Db_connect(dsn).(func() any)
	if !ok {
		t.Fatal("Db_connect must return a Task thunk")
	}
	got, ok := fn().(SkyResult[any, any])
	if !ok {
		t.Fatalf("Db_connect result shape: %T", got)
	}
	return got
}

func TestLiveDataTls_PostgresVerifyFull(t *testing.T) {
	tlsPolicyEnv(t)
	pki := newTestPKI(t)
	port, admin := tlsPostgres(t, pki)
	_ = os.Setenv(skyEnvName("DB_TLS"), "verify-full")

	// 1. Verified TLS: the string names no sslmode, so it is upgraded to
	// verify-full; the private CA comes from sslrootcert.
	dsn := fmt.Sprintf("postgres://sky@localhost:%d/postgres?sslrootcert=%s", port, pki.caFile)
	got := connectResult(t, dsn)
	if got.Tag != 0 {
		t.Fatalf("Db.connect over verified TLS: %v", got.ErrValue)
	}
	db := got.OkValue.(*SkyDb)
	var ssl bool
	if err := db.conn.QueryRow(`SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()`).Scan(&ssl); err != nil || !ssl {
		t.Fatalf("the connection must use TLS: ssl=%v err=%v", ssl, err)
	}

	// The session store's pool goes through the same policy.
	store, err := newPostgresStore(fmt.Sprintf("postgres://sky@localhost:%d/postgres?sslrootcert=%s&application_name=tls-store", port, pki.caFile), time.Minute, 0)
	if err != nil {
		t.Fatalf("session store over verified TLS: %v", err)
	}
	_ = store.Close()

	// 2. An untrusted certificate (no sslrootcert, system roots only) fails.
	bad := connectResult(t, fmt.Sprintf("postgres://sky@localhost:%d/postgres?application_name=untrusted", port))
	if bad.Tag == 0 {
		if err := bad.OkValue.(*SkyDb).conn.Ping(); err == nil {
			t.Fatal("a certificate from an unknown CA must not verify")
		}
	}

	// 3. A string that asks for less is refused before any connection.
	weak := connectResult(t, fmt.Sprintf("postgres://sky@localhost:%d/postgres?sslmode=disable", port))
	if weak.Tag == 0 || !strings.Contains(fmt.Sprint(weak.ErrValue), "Sky.Config.withDatabaseTls") {
		t.Fatalf("sslmode=disable must be refused naming the builder; got %+v", weak)
	}

	// 4. The server stops offering TLS: Db.connect refuses (not a transient
	// outage to self-heal from) and the session store refuses to start.
	adm, err := sql.Open("pgx", admin)
	if err != nil {
		t.Fatal(err)
	}
	defer adm.Close()
	for _, q := range []string{`ALTER SYSTEM SET ssl = off`, `SELECT pg_reload_conf()`} {
		if _, err := adm.Exec(q); err != nil {
			t.Fatalf("%s: %v", q, err)
		}
	}
	time.Sleep(500 * time.Millisecond)
	off := connectResult(t, fmt.Sprintf("postgres://sky@localhost:%d/postgres?sslrootcert=%s&application_name=no-tls", port, pki.caFile))
	if off.Tag == 0 || !strings.Contains(fmt.Sprint(off.ErrValue), "does not offer TLS") {
		t.Fatalf("a server without TLS must be refused; got %+v", off)
	}
	_, err = newPostgresStore(fmt.Sprintf("postgres://sky@localhost:%d/postgres?sslrootcert=%s&application_name=no-tls-store", port, pki.caFile), time.Minute, 0)
	mustRefuse(t, err, "does not offer TLS", "Sky.Config.withDatabaseTls")
}

func TestLiveDataTls_RedisVerified(t *testing.T) {
	tlsPolicyEnv(t)
	pki := newTestPKI(t)
	ApplyConfig(Config_withRedisTls("always", Config_default()))

	mr, err := miniredis.RunTLS(&tls.Config{Certificates: []tls.Certificate{pki.pair}})
	if err != nil {
		t.Fatalf("miniredis TLS: %v", err)
	}
	defer mr.Close()
	_, port, _ := net.SplitHostPort(mr.Addr())

	// 1. Verified TLS with the private CA: the store connects and works.
	url := fmt.Sprintf("rediss://localhost:%s/0?sslrootcert=%s", port, pki.caFile)
	s, err := newRedisStore(url, time.Minute, 0)
	if err != nil {
		t.Fatalf("redis store over verified TLS: %v", err)
	}
	if err := s.Ping(); err != nil {
		t.Fatalf("ping over TLS: %v", err)
	}
	_ = s.Close()
	// The broker shares the parser.
	c, err := dialRedis(url)
	if err != nil {
		t.Fatalf("broker over verified TLS: %v", err)
	}
	_ = c.Close()

	// 2. An untrusted certificate is refused.
	_, err = newRedisStore(fmt.Sprintf("rediss://localhost:%s/0", port), time.Minute, 0)
	mustRefuse(t, err, "not trusted")

	// 3. A plaintext address is refused by the policy, before any dial.
	_, err = newRedisStore(fmt.Sprintf("redis://localhost:%s/0", port), time.Minute, 0)
	mustRefuse(t, err, "Sky.Config.withRedisTls")

	// 4. A server that does not offer TLS fails the handshake: refused.
	plain := miniredis.RunT(t)
	_, pport, _ := net.SplitHostPort(plain.Addr())
	_, err = newRedisStore(fmt.Sprintf("rediss://localhost:%s/0?sslrootcert=%s", pport, pki.caFile), time.Minute, 0)
	mustRefuse(t, err, "does not offer TLS", "Sky.Config.withRedisTls")
}
