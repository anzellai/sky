//go:build !js

package rt

// data_tls_test.go — the connection URL decides TLS for PostgreSQL and Redis
// (#415). The runtime never refuses a connection on TLS grounds. In
// production, for a server that is not loopback, it reports a connection that
// is not verified TLS: a WARN when the URL did not say what it wants, an INFO
// when the URL declares the choice. The unit tests run everywhere. The live
// tests at the end run a real PostgreSQL with TLS (PostgreSQL binaries
// required, as for every live PostgreSQL gate) and an in-process TLS Redis
// (miniredis), each with a throwaway CA made in the test.

import (
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"database/sql"
	"encoding/pem"
	"errors"
	"fmt"
	"math/big"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"sky-app/rt/dbshare"
	"sky-app/rt/telemetry"

	"github.com/alicebob/miniredis/v2"
)

const tlsTestPassword = "s3cret-pw-415"

// tlsTestEnv clears the production switch, PGSSLMODE and the recorded
// findings for one test. prod turns production on.
func tlsTestEnv(t *testing.T, prod bool) {
	t.Helper()
	resetEnvFor(t, "ENV")
	t.Setenv("ENV", "")
	t.Setenv("PGSSLMODE", "")
	t.Setenv("PGSSLROOTCERT", "")
	if prod {
		t.Setenv("ENV", "production")
	}
	resetDataTls := func() {
		dataTlsMu.Lock()
		dataTlsFindings = nil
		dataTlsSeen = map[string]bool{}
		dataTlsMu.Unlock()
		startupWarningsMu.Lock()
		startupWarnings = nil
		startupWarningsMu.Unlock()
	}
	resetDataTls()
	t.Cleanup(resetDataTls)
	// The probe runs in the test's own goroutine, and reaches no server:
	// a finding never lands in the next test.
	oldAsync, oldProbe := dataTlsAsync, pgProbe
	dataTlsAsync = func(f func()) { f() }
	pgProbe = func(string) (string, bool) { return "", false }
	t.Cleanup(func() { dataTlsAsync, pgProbe = oldAsync, oldProbe })
}

// tlsLogs returns the log entries emitted since the call.
func tlsLogs(t *testing.T) func() []telemetry.LogEntry {
	t.Helper()
	start := time.Now()
	return func() []telemetry.LogEntry {
		var out []telemetry.LogEntry
		for _, e := range telemetry.Default().RecentLogs(100000) {
			if !e.TS.Before(start) {
				out = append(out, e)
			}
		}
		return out
	}
}

func onlyFinding(t *testing.T) dataTlsFindingRec {
	t.Helper()
	fs := dataTlsPosture()
	if len(fs) != 1 {
		t.Fatalf("want exactly one posture finding, got %+v", fs)
	}
	return fs[0]
}

func noFinding(t *testing.T, what string) {
	t.Helper()
	if fs := dataTlsPosture(); len(fs) != 0 {
		t.Fatalf("%s: want no posture finding, got %+v", what, fs)
	}
	if ls := startupWarningLines(); len(ls) != 0 {
		t.Fatalf("%s: want no start-up report line, got %q", what, ls)
	}
}

func noPasswordIn(t *testing.T, logs []telemetry.LogEntry) {
	t.Helper()
	for _, e := range logs {
		if strings.Contains(e.Message, tlsTestPassword) {
			t.Fatalf("a log line holds the password: %q", e.Message)
		}
	}
	for _, l := range startupWarningLines() {
		if strings.Contains(l, tlsTestPassword) {
			t.Fatalf("a start-up report line holds the password: %q", l)
		}
	}
	for _, f := range dataTlsPosture() {
		if strings.Contains(f.Where+f.State, tlsTestPassword) {
			t.Fatalf("a posture finding holds the password: %+v", f)
		}
	}
}

func levelsOf(logs []telemetry.LogEntry, sub string) []string {
	var out []string
	for _, e := range logs {
		if strings.Contains(e.Message, sub) {
			out = append(out, e.Level)
		}
	}
	return out
}

// ── PostgreSQL: the rules ───────────────────────────────────────────────────

func TestDataTls_PostgresClassifyInProduction(t *testing.T) {
	tlsTestEnv(t, true)
	pw := "postgres://app:" + tlsTestPassword + "@db.internal:5432/app"
	for _, c := range []struct {
		dsn  string
		want pgTlsClass
	}{
		{pw, pgTlsUndeclared},
		{pw + "?connect_timeout=5", pgTlsUndeclared},
		{"host=db.internal user=app dbname=app", pgTlsUndeclared},
		{pw + "?sslmode=disable", pgTlsDeclared},
		{pw + "?sslmode=allow", pgTlsDeclared},
		{pw + "?sslmode=prefer", pgTlsDeclared},
		{pw + "?sslmode=require", pgTlsDeclared},
		{"host=db.internal user=app sslmode=require", pgTlsDeclared},
		{pw + "?sslmode=verify-ca", pgTlsSilent},
		{pw + "?sslmode=verify-full", pgTlsSilent},
		{pw + "?sslrootcert=system", pgTlsSilent},
		// Loopback and unix sockets are never reported.
		{"postgres://app:" + tlsTestPassword + "@localhost/app?sslmode=disable", pgTlsSilent},
		{"postgres://app@127.0.0.2/app", pgTlsSilent},
		{"postgres://app@[::1]:5432/app", pgTlsSilent},
		{"host=/tmp user=app dbname=app", pgTlsSilent},
	} {
		if got, _, _ := pgClassify(c.dsn); got != c.want {
			t.Errorf("%q: class %d, want %d", redactSecretsInDSN(c.dsn), got, c.want)
		}
	}
	// PGSSLMODE is the mode a string with none falls back to: declared.
	t.Setenv("PGSSLMODE", "require")
	if got, _, mode := pgClassify(pw); got != pgTlsDeclared || mode != "require" {
		t.Fatalf("PGSSLMODE=require: class %d mode %q, want declared require", got, mode)
	}
}

func TestDataTls_DevIsSilent(t *testing.T) {
	tlsTestEnv(t, false)
	logs := tlsLogs(t)
	for _, dsn := range []string{
		"postgres://app@db.internal/app",
		"postgres://app@db.internal/app?sslmode=disable",
		"postgres://app@db.internal/app?sslmode=require",
	} {
		if got, _, _ := pgClassify(dsn); got != pgTlsSilent {
			t.Fatalf("dev: %q class %d, want silent", dsn, got)
		}
		pgReportTls(dsn)
	}
	for _, addr := range []string{"redis://cache.internal:6379", "rediss://cache.internal:6379?skip_verify=true", "cache.internal:6379"} {
		if _, err := redisOptions(addr); err != nil {
			t.Fatalf("dev: %q: %v", addr, err)
		}
	}
	noFinding(t, "dev")
	if l := levelsOf(logs(), "at "); len(l) != 0 {
		t.Fatalf("dev must log nothing about TLS, got %v", l)
	}
}

func TestDataTls_LoopbackIsSilentInProduction(t *testing.T) {
	tlsTestEnv(t, true)
	for _, dsn := range []string{
		"postgres://app@localhost/app",
		"postgres://app@127.0.0.1/app?sslmode=disable",
		"host=/var/run/postgresql user=app",
	} {
		pgReportTls(dsn)
	}
	for _, addr := range []string{"redis://localhost:6379", "127.0.0.1:6379", "unix:///tmp/redis.sock"} {
		if _, err := redisOptions(addr); err != nil {
			t.Fatalf("%q: %v", addr, err)
		}
	}
	noFinding(t, "loopback")
}

func TestDataTls_NeverRewritesOrRefuses(t *testing.T) {
	for _, prod := range []bool{false, true} {
		tlsTestEnv(t, prod)
		for _, dsn := range []string{
			"postgres://app@db.internal/app",
			"postgres://app@db.internal/app?sslmode=disable",
			"postgres://app@db.internal/app?sslmode=allow",
			"postgres://app@db.internal/app?sslmode=prefer",
			"postgres://app@db.internal/app?sslmode=require",
			"postgres://app@db.internal/app?sslmode=verify-ca",
			"postgres://app@db.internal/app?sslmode=verify-full",
			"host=db.internal user=app",
		} {
			got, err := dbshare.PrepareDSN("pgx", dsn)
			if err != nil || got != dsn {
				t.Fatalf("prod=%v %q: got (%q, %v), want the string unchanged", prod, dsn, got, err)
			}
		}
		for _, addr := range []string{
			"redis://cache.internal:6379",
			"cache.internal:6379",
			"rediss://cache.internal:6379",
			"rediss://cache.internal:6379?skip_verify=true",
		} {
			if _, err := redisOptions(addr); err != nil {
				t.Fatalf("prod=%v %q refused: %v", prod, addr, err)
			}
		}
	}
}

func TestDataTls_PostgresDeclaredModeIsInfo(t *testing.T) {
	for _, mode := range []string{"disable", "allow", "prefer", "require"} {
		t.Run(mode, func(t *testing.T) {
			tlsTestEnv(t, true)
			logs := tlsLogs(t)
			pgReportTls("postgres://app:" + tlsTestPassword + "@db.internal:5432/app?sslmode=" + mode)
			f := onlyFinding(t)
			if f.Severity != dataTlsInfo || f.Kind != "PostgreSQL" || f.Where != "db.internal:5432" ||
				f.State != "declared: sslmode="+mode {
				t.Fatalf("finding: %+v", f)
			}
			got := logs()
			if l := levelsOf(got, "db.internal:5432"); len(l) != 1 || l[0] != "info" {
				t.Fatalf("a declared mode logs one INFO line and no WARN, got levels %v", l)
			}
			if ls := startupWarningLines(); len(ls) != 1 || !strings.HasPrefix(ls[0], "  note ") {
				t.Fatalf("start-up report: want one note line, got %q", ls)
			}
			noPasswordIn(t, got)
			// The same server is reported once.
			pgReportTls("postgres://app:" + tlsTestPassword + "@db.internal:5432/app?sslmode=" + mode)
			onlyFinding(t)
		})
	}
}

func TestDataTls_PostgresVerifiedModeIsSilent(t *testing.T) {
	tlsTestEnv(t, true)
	pgReportTls("postgres://app@db.internal/app?sslmode=verify-full")
	pgReportTls("postgres://app@db2.internal/app?sslmode=verify-ca")
	time.Sleep(50 * time.Millisecond)
	noFinding(t, "verify-full / verify-ca")
}

func TestDataTls_PostgresUndeclaredUnverifiedWarns(t *testing.T) {
	tlsTestEnv(t, true)
	logs := tlsLogs(t)
	// The probe (stubbed by tlsTestEnv) cannot reach this server, so the
	// finding states what the URL allows.
	dsn := "postgres://app:" + tlsTestPassword + "@db.invalid:5432/app"
	if got, where, _ := pgClassify(dsn); got != pgTlsUndeclared || where != "db.invalid:5432" {
		t.Fatalf("class %d where %q", got, where)
	}
	pgReportTls(dsn)
	f := onlyFinding(t)
	if f.Severity != dataTlsWarning || f.Where != "db.invalid:5432" || !strings.Contains(f.State, "no sslmode") {
		t.Fatalf("finding: %+v", f)
	}
	got := logs()
	l := levelsOf(got, "db.invalid:5432")
	if len(l) != 1 || l[0] != "warn" {
		t.Fatalf("an undeclared unverified connection logs one WARN, got %v", l)
	}
	for _, e := range got {
		if strings.Contains(e.Message, "db.invalid") {
			for _, w := range []string{"sslmode=verify-full", "sslrootcert=", "sslmode=disable"} {
				if !strings.Contains(e.Message, w) {
					t.Fatalf("the WARN must give the fix %q: %q", w, e.Message)
				}
			}
		}
	}
	if ls := startupWarningLines(); len(ls) != 1 || !strings.HasPrefix(ls[0], "  warning ") {
		t.Fatalf("start-up report: want one warning line, got %q", ls)
	}
	noPasswordIn(t, got)
}

func TestDataTls_PostgresUndeclaredStatesWhatTheProbeFound(t *testing.T) {
	tlsTestEnv(t, true)
	pgProbe = func(string) (string, bool) { return "plaintext (the URL names no sslmode)", true }
	pgReportTls("postgres://app@db.internal/app")
	if f := onlyFinding(t); f.Severity != dataTlsWarning || !strings.HasPrefix(f.State, "plaintext") {
		t.Fatalf("finding: %+v", f)
	}
}

func TestDataTls_StartupReportsTheConfiguredDatabase(t *testing.T) {
	tlsTestEnv(t, true)
	t.Setenv("DATABASE_URL", "postgres://app:"+tlsTestPassword+"@db.internal/app?sslmode=disable")
	reportDatabaseTlsAtStartup()
	if f := onlyFinding(t); f.Severity != dataTlsInfo {
		t.Fatalf("finding: %+v", f)
	}
	noPasswordIn(t, nil)
}

func TestDataTls_PostgresFailureNamesHostAndFix(t *testing.T) {
	dsn := "postgres://app:" + tlsTestPassword + "@db.internal:5432/app?sslmode=verify-full"
	err := pgTlsFailure(dsn, fmt.Errorf("failed to connect: tls: failed to verify certificate: x509: certificate signed by unknown authority"))
	if !isDataTlsError(err) {
		t.Fatalf("an untrusted certificate is a TLS error, got %T", err)
	}
	for _, w := range []string{"db.internal:5432", "not trusted", "sslrootcert=<ca file>", "sslmode=require"} {
		if !strings.Contains(err.Error(), w) {
			t.Fatalf("the error must name %q: %v", w, err)
		}
	}
	if strings.Contains(err.Error(), tlsTestPassword) {
		t.Fatalf("the error holds the password: %v", err)
	}
	err = pgTlsFailure(dsn, errors.New("server refused TLS connection"))
	if !isDataTlsError(err) || !strings.Contains(err.Error(), "does not offer TLS") || !strings.Contains(err.Error(), "sslmode=disable") {
		t.Fatalf("no TLS on the server: %v", err)
	}
	other := errors.New("connection refused")
	if got := pgTlsFailure(dsn, other); got != other {
		t.Fatalf("a non-TLS error passes through, got %v", got)
	}
}

// ── Redis: the rules ────────────────────────────────────────────────────────

func TestDataTls_RedisDeclaredChoicesAreInfo(t *testing.T) {
	for _, c := range []struct{ addr, state string }{
		{"redis://:" + tlsTestPassword + "@cache.internal:6379/0", "declared: plaintext (redis://)"},
		{"cache.internal:6379", "declared: plaintext (redis://)"},
		{"rediss://:" + tlsTestPassword + "@cache.internal:6379/0?skip_verify=true", "declared: TLS without a certificate check (skip_verify=true)"},
	} {
		t.Run(c.state, func(t *testing.T) {
			tlsTestEnv(t, true)
			logs := tlsLogs(t)
			if _, err := redisOptions(c.addr); err != nil {
				t.Fatalf("refused: %v", err)
			}
			f := onlyFinding(t)
			if f.Severity != dataTlsInfo || f.Kind != "Redis" || f.Where != "cache.internal:6379" || f.State != c.state {
				t.Fatalf("finding: %+v", f)
			}
			got := logs()
			if l := levelsOf(got, "cache.internal:6379"); len(l) != 1 || l[0] != "info" {
				t.Fatalf("a declared choice logs one INFO and no WARN, got %v", l)
			}
			noPasswordIn(t, got)
		})
	}
}

func TestDataTls_RedissIsVerifiedAndSilent(t *testing.T) {
	tlsTestEnv(t, true)
	opt, err := redisOptions("rediss://cache.internal:6380/0")
	if err != nil {
		t.Fatal(err)
	}
	if opt.TLSConfig == nil || opt.TLSConfig.InsecureSkipVerify || opt.TLSConfig.ServerName != "cache.internal" {
		t.Fatalf("rediss:// must verify the certificate and the host name: %+v", opt.TLSConfig)
	}
	noFinding(t, "rediss://")
}

func TestDataTls_RedisCaFromTheUrl(t *testing.T) {
	tlsTestEnv(t, true)
	pki := newTestPKI(t)
	opt, err := redisOptions("rediss://cache.internal:6380/0?sslrootcert=" + pki.caFile)
	if err != nil {
		t.Fatal(err)
	}
	if opt.TLSConfig == nil || opt.TLSConfig.RootCAs == nil || opt.TLSConfig.InsecureSkipVerify {
		t.Fatalf("sslrootcert= must set the trust roots: %+v", opt.TLSConfig)
	}
	noFinding(t, "rediss:// with a CA")
	// A CA with a plaintext scheme is a mistake in the URL, said at once.
	if _, err := redisOptions("redis://cache.internal:6379/0?sslrootcert=" + pki.caFile); !isDataTlsError(err) ||
		!strings.Contains(err.Error(), "rediss://") {
		t.Fatalf("sslrootcert with redis://: %v", err)
	}
	if _, err := redisOptions("rediss://cache.internal:6380/0?sslrootcert=/no/such/ca.pem"); !isDataTlsError(err) {
		t.Fatalf("a missing CA file: %v", err)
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

func TestLiveDataTls_Postgres(t *testing.T) {
	tlsTestEnv(t, false)
	pki := newTestPKI(t)
	port, admin := tlsPostgres(t, pki)

	// 1. verify-full with the private CA from the URL: verified TLS.
	dsn := fmt.Sprintf("postgres://sky@localhost:%d/postgres?sslmode=verify-full&sslrootcert=%s", port, pki.caFile)
	got := connectResult(t, dsn)
	if got.Tag != 0 {
		t.Fatalf("Db.connect over verified TLS: %v", got.ErrValue)
	}
	db := got.OkValue.(*SkyDb)
	var ssl bool
	if err := db.conn.QueryRow(`SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()`).Scan(&ssl); err != nil || !ssl {
		t.Fatalf("the connection must use TLS: ssl=%v err=%v", ssl, err)
	}
	store, err := newPostgresStore(fmt.Sprintf("postgres://sky@localhost:%d/postgres?sslmode=verify-full&sslrootcert=%s&application_name=tls-store", port, pki.caFile), time.Minute, 0)
	if err != nil {
		t.Fatalf("session store over verified TLS: %v", err)
	}
	_ = store.Close()

	// 2. verify-full with no CA (system roots only): the certificate is not
	// trusted, and the error names the host and the sslrootcert= fix.
	bad := connectResult(t, fmt.Sprintf("postgres://sky@localhost:%d/postgres?sslmode=verify-full&application_name=untrusted", port))
	if bad.Tag == 0 || !strings.Contains(fmt.Sprint(bad.ErrValue), "sslrootcert=") ||
		!strings.Contains(fmt.Sprint(bad.ErrValue), fmt.Sprintf("localhost:%d", port)) {
		t.Fatalf("an untrusted certificate must fail naming the host and sslrootcert=; got %+v", bad)
	}
	_, err = newPostgresStore(fmt.Sprintf("postgres://sky@localhost:%d/postgres?sslmode=verify-full&application_name=untrusted-store", port), time.Minute, 0)
	if !isDataTlsError(err) || !strings.Contains(err.Error(), "sslrootcert=") {
		t.Fatalf("session store, untrusted certificate: %v", err)
	}

	// 3. sslmode=disable and no sslmode both connect: no refusal.
	for _, q := range []string{"sslmode=disable&application_name=plain", "application_name=nomode"} {
		r := connectResult(t, fmt.Sprintf("postgres://sky@localhost:%d/postgres?%s", port, q))
		if r.Tag != 0 {
			t.Fatalf("%s must connect: %v", q, r.ErrValue)
		}
	}

	// 4. The probe tells TLS from plaintext for a URL with no sslmode.
	nomode := fmt.Sprintf("postgres://sky@localhost:%d/postgres?application_name=probe", port)
	if state, ok := pgProbeTls(nomode); !ok || !strings.HasPrefix(state, "TLS without a certificate check") {
		t.Fatalf("probe over TLS: %q %v", state, ok)
	}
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
	if state, ok := pgProbeTls(nomode); !ok || !strings.HasPrefix(state, "plaintext") {
		t.Fatalf("probe over plaintext: %q %v", state, ok)
	}
	// verify-full against a server with no TLS fails naming the fix.
	off := connectResult(t, fmt.Sprintf("postgres://sky@localhost:%d/postgres?sslmode=verify-full&sslrootcert=%s&application_name=no-tls", port, pki.caFile))
	if off.Tag == 0 || !strings.Contains(fmt.Sprint(off.ErrValue), "does not offer TLS") {
		t.Fatalf("a server without TLS must fail naming it; got %+v", off)
	}
}

func TestLiveDataTls_Redis(t *testing.T) {
	tlsTestEnv(t, false)
	pki := newTestPKI(t)
	mr, err := miniredis.RunTLS(&tls.Config{Certificates: []tls.Certificate{pki.pair}})
	if err != nil {
		t.Fatalf("miniredis TLS: %v", err)
	}
	defer mr.Close()
	_, port, _ := net.SplitHostPort(mr.Addr())

	// 1. Verified TLS with the private CA: the store and the broker work.
	url := fmt.Sprintf("rediss://localhost:%s/0?sslrootcert=%s", port, pki.caFile)
	s, err := newRedisStore(url, time.Minute, 0)
	if err != nil {
		t.Fatalf("redis store over verified TLS: %v", err)
	}
	if err := s.Ping(); err != nil {
		t.Fatalf("ping over TLS: %v", err)
	}
	_ = s.Close()
	c, err := dialRedis(url)
	if err != nil {
		t.Fatalf("broker over verified TLS: %v", err)
	}
	_ = c.Close()

	// 2. An untrusted certificate fails, naming the sslrootcert= fix.
	_, err = newRedisStore(fmt.Sprintf("rediss://localhost:%s/0", port), time.Minute, 0)
	if !isDataTlsError(err) || !strings.Contains(err.Error(), "not trusted") || !strings.Contains(err.Error(), "sslrootcert=") {
		t.Fatalf("untrusted certificate: %v", err)
	}

	// 3. skip_verify=true is a declared choice: it connects.
	s, err = newRedisStore(fmt.Sprintf("rediss://localhost:%s/0?skip_verify=true", port), time.Minute, 0)
	if err != nil {
		t.Fatalf("skip_verify must connect: %v", err)
	}
	_ = s.Close()

	// 4. A server that does not offer TLS fails the handshake, named.
	plain := miniredis.RunT(t)
	_, pport, _ := net.SplitHostPort(plain.Addr())
	_, err = newRedisStore(fmt.Sprintf("rediss://localhost:%s/0?sslrootcert=%s", pport, pki.caFile), time.Minute, 0)
	if !isDataTlsError(err) || !strings.Contains(err.Error(), "does not offer TLS") {
		t.Fatalf("plaintext server: %v", err)
	}
	// And redis:// to it connects: plaintext is declared.
	s, err = newRedisStore(fmt.Sprintf("redis://localhost:%s/0", pport), time.Minute, 0)
	if err != nil {
		t.Fatalf("redis:// must connect: %v", err)
	}
	_ = s.Close()
}
