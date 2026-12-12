//go:build !js

// data_tls.go — TLS on the network paths to PostgreSQL and Redis (#415: PCI
// DSS 4.2, SOC 2 CC6.7, encryption in transit on every network path).
//
// # The connection URL decides, and the runtime shows the result
//
// There is no builder and no environment switch, and the runtime never
// refuses a connection on TLS grounds. One codebase runs on every host: a
// laptop, docker-compose, a Kubernetes cluster where a service mesh adds mTLS
// between sidecars (the app itself reaches `db:5432` in plaintext), or a
// managed database over the internet. The URL the operator gives says what
// transport to use, as libpq and twelve-factor apps do. The runtime makes the
// security state of each connection visible.
//
// The rules (every connect site: Db.connect, the PostgreSQL and Redis session
// stores, the Redis broker, the Std.Jobs queue, the analytics and telemetry
// stores through dbshare):
//
//   - A loopback host (localhost, 127.0.0.0/8, ::1), a unix socket and the
//     embedded cluster, or any host outside production (productionFromEnv):
//     the URL is used as written, and nothing is reported.
//   - Production, a PostgreSQL host that is not loopback:
//   - no sslmode (in the URL, else PGSSLMODE): connect as written (libpq's
//     default, prefer). The runtime then opens one probe connection and
//     finds out what the connection is. Plaintext, or TLS with no
//     certificate check, gives one WARN and a posture finding (severity
//     "warning"). The URL did not say what it wants, and the result is not
//     verified TLS.
//   - sslmode=disable, allow, prefer or require: a declared choice. One INFO
//     line and an informational posture finding ("declared: <mode>").
//   - sslmode=verify-ca or verify-full: as written (system roots, or the CA
//     the URL names with sslrootcert=). Nothing is reported. A failed
//     verification fails the connection, and the error names the host and
//     the sslrootcert= fix (pgTlsFailure).
//   - Production, a Redis host that is not loopback:
//   - rediss://: TLS with the certificate and the host name verified (system
//     roots, or the CA file the URL names with sslrootcert=). Nothing is
//     reported.
//   - rediss://…?skip_verify=true, redis:// or a bare host:port: a declared
//     choice. One INFO line and an informational posture finding.
//
// A finding names the host and port only, never the URL: a URL can hold a
// password. The posture findings go into the start-up report
// (startup_warnings.go), which is where an operator reads the security state
// of a running app, and dataTlsPosture returns them.
package rt

import (
	"context"
	"crypto/tls"
	"crypto/x509"
	"errors"
	"fmt"
	"net"
	"net/url"
	"os"
	"regexp"
	"sky-app/rt/dbshare"
	"sky-app/rt/procenv"
	"strings"
	"sync"
	"time"

	"github.com/jackc/pgx/v5/pgconn"
	"github.com/redis/go-redis/v9"
)

func init() {
	dbshare.PrepareDSN = func(driver, dsn string) (string, error) {
		if driver == "pgx" {
			pgReportTls(dsn)
		}
		return dsn, nil
	}
}

// dataTlsError is a verified connection that failed (the certificate is not
// trusted, the server does not offer TLS): configuration, not an outage, so
// no retry changes it.
type dataTlsError struct{ msg string }

func (e *dataTlsError) Error() string { return e.msg }

// isDataTlsError reports whether err (or an error it wraps) is a failed
// verified connection.
func isDataTlsError(err error) bool {
	var te *dataTlsError
	return errors.As(err, &te)
}

// isLoopbackHost: localhost or a loopback address.
func isLoopbackHost(h string) bool {
	h = strings.TrimSuffix(strings.Trim(strings.ToLower(h), "[]"), ".")
	if h == "localhost" || strings.HasSuffix(h, ".localhost") {
		return true
	}
	ip := net.ParseIP(h)
	return ip != nil && ip.IsLoopback()
}

// ── Posture findings ────────────────────────────────────────────────────────

// dataTlsSeverity is how loud a finding is.
type dataTlsSeverity string

const (
	// dataTlsWarning: the URL did not say what it wants, and the connection
	// is not verified TLS.
	dataTlsWarning dataTlsSeverity = "warning"
	// dataTlsInfo: the URL declares a transport below verified TLS.
	dataTlsInfo dataTlsSeverity = "info"
)

// dataTlsFindingRec is one posture finding about a data connection.
type dataTlsFindingRec struct {
	Severity dataTlsSeverity
	Kind     string // "PostgreSQL" or "Redis"
	Where    string // host:port, never a URL
	State    string
}

var (
	dataTlsMu       sync.Mutex
	dataTlsFindings []dataTlsFindingRec
	// dataTlsSeen holds the servers already reported or probed, so a pool
	// that reconnects, or a second consumer of one database, does not repeat
	// the report.
	dataTlsSeen = map[string]bool{}
)

// dataTlsClaim records that kind+where is being reported, and says whether
// it was the first claim.
func dataTlsClaim(kind, where string) bool {
	dataTlsMu.Lock()
	defer dataTlsMu.Unlock()
	key := kind + "\x00" + where
	if dataTlsSeen[key] {
		return false
	}
	dataTlsSeen[key] = true
	return true
}

// dataTlsRecord logs a finding (WARN or INFO) and adds it to the posture and
// to the start-up report.
func dataTlsRecord(f dataTlsFindingRec, fix string) {
	StackGuard()
	dataTlsMu.Lock()
	dataTlsFindings = append(dataTlsFindings, f)
	dataTlsMu.Unlock()
	line := fmt.Sprintf("%s at %s: %s. %s", f.Kind, f.Where, f.State, fix)
	if f.Severity == dataTlsWarning {
		logEmit(logLevelWarn, "warn", line, nil)
		addStartupWarning(line)
		return
	}
	logEmit(logLevelInfo, "info", line, nil)
	addStartupNote(line)
}

// dataTlsPosture returns the posture findings recorded so far.
func dataTlsPosture() []dataTlsFindingRec {
	dataTlsMu.Lock()
	defer dataTlsMu.Unlock()
	return append([]dataTlsFindingRec(nil), dataTlsFindings...)
}

// ── PostgreSQL ──────────────────────────────────────────────────────────────

var pgKeywordSslmode = regexp.MustCompile(`(^|\s)sslmode\s*=`)

// pgDsnSslmode returns the sslmode the connection string names, and whether
// it names one.
func pgDsnSslmode(dsn string) (string, bool) {
	low := strings.ToLower(strings.TrimSpace(dsn))
	if strings.HasPrefix(low, "postgres://") || strings.HasPrefix(low, "postgresql://") {
		i := strings.Index(dsn, "?")
		if i < 0 {
			return "", false
		}
		q, err := url.ParseQuery(dsn[i+1:])
		if err != nil {
			return "", false
		}
		if v, ok := q["sslmode"]; ok && len(v) > 0 {
			return v[len(v)-1], true
		}
		return "", false
	}
	loc := pgKeywordSslmode.FindStringIndex(dsn)
	if loc == nil {
		return "", false
	}
	fields := strings.Fields(dsn[loc[1]:])
	if len(fields) == 0 {
		return "", true
	}
	return strings.Trim(fields[0], "'"), true
}

// pgTcpHosts returns the TCP hosts (host:port) a parsed config may reach: the
// main host and every fallback, leaving out unix sockets.
func pgTcpHosts(cfg *pgconn.Config) []string {
	StackGuard()

	var hosts []string
	add := func(h string, port uint16) {
		if h == "" || strings.HasPrefix(h, "/") {
			return
		}
		hp := net.JoinHostPort(h, fmt.Sprint(port))
		for _, x := range hosts {
			if x == hp {
				return
			}
		}
		hosts = append(hosts, hp)
	}
	add(cfg.Host, cfg.Port)
	for _, f := range cfg.Fallbacks {
		add(f.Host, f.Port)
	}
	return hosts
}

// pgRemoteHosts is the subset of pgTcpHosts that is not loopback.
func pgRemoteHosts(cfg *pgconn.Config) []string {
	var out []string
	for _, hp := range pgTcpHosts(cfg) {
		h, _, err := net.SplitHostPort(hp)
		if err != nil {
			h = hp
		}
		if !isLoopbackHost(h) {
			out = append(out, hp)
		}
	}
	return out
}

// pgTlsClass is what a PostgreSQL connection string says about TLS.
type pgTlsClass int

const (
	pgTlsSilent     pgTlsClass = iota // dev, loopback, unix socket, or verified TLS
	pgTlsDeclared                     // an explicit mode below verify-ca
	pgTlsUndeclared                   // no mode: libpq's prefer
)

// pgClassify applies the rules to a connection string. It returns the class,
// the remote hosts (host:port) and the mode as written. Pure apart from the
// production switch and PGSSLMODE, so the rules are testable without a server.
func pgClassify(dsn string) (pgTlsClass, string, string) {
	StackGuard()
	if !productionFromEnv() {
		return pgTlsSilent, "", ""
	}
	cfg, err := pgconn.ParseConfig(dsn)
	if err != nil {
		return pgTlsSilent, "", ""
	}
	remote := pgRemoteHosts(cfg)
	if len(remote) == 0 {
		return pgTlsSilent, "", ""
	}
	where := strings.Join(remote, ",")
	mode, named := pgDsnSslmode(dsn)
	if !named {
		// libpq reads PGSSLMODE when the string names no sslmode: an
		// operator who sets it has declared a mode.
		if env := strings.TrimSpace(os.Getenv("PGSSLMODE")); env != "" {
			mode, named = env, true
		}
	}
	if !named {
		// pgx turns sslrootcert=system into verify-full by itself.
		if cfg.TLSConfig != nil && !cfg.TLSConfig.InsecureSkipVerify {
			return pgTlsSilent, where, ""
		}
		return pgTlsUndeclared, where, ""
	}
	switch strings.ToLower(mode) {
	case "verify-full", "verify-ca":
		return pgTlsSilent, where, mode
	}
	return pgTlsDeclared, where, mode
}

// pgReportTls reports a production connection string to a remote PostgreSQL
// that is not verified TLS, once per server. A declared mode is reported at
// once (INFO). An undeclared one is probed in the background (pgProbeTls) and
// then reported (WARN). It never changes the string and never refuses it.
func pgReportTls(dsn string) {
	StackGuard()
	class, where, mode := pgClassify(dsn)
	switch class {
	case pgTlsDeclared:
		if dataTlsClaim("PostgreSQL", where) {
			dataTlsRecord(dataTlsFindingRec{
				Severity: dataTlsInfo, Kind: "PostgreSQL", Where: where,
				State: "declared: sslmode=" + mode,
			}, "Use sslmode=verify-full to require verified TLS")
		}
	case pgTlsUndeclared:
		if dataTlsClaim("PostgreSQL", where) {
			dataTlsAsync(func() { pgProbeAndReport(dsn, where) })
		}
	}
}

// dataTlsAsync runs the probe off the caller's path, so a connect is never
// slowed by it. pgProbe is the probe. Both are variables for the tests.
var (
	dataTlsAsync = func(f func()) { go f() }
	pgProbe      = pgProbeTls
)

// pgProbeAndReport finds out what an undeclared connection is, and reports
// it unless it is verified TLS.
func pgProbeAndReport(dsn, where string) {
	StackGuard()
	state, ok := pgProbe(dsn)
	if !ok {
		// The server is not reachable now. Report what the string allows:
		// prefer never checks the certificate.
		state = "the URL names no sslmode, so the connection is plaintext or TLS without a certificate check"
	}
	pgReportUndeclared(where, state)
}

// pgReportUndeclared records the WARN finding for an undeclared connection.
func pgReportUndeclared(where, state string) {
	dataTlsRecord(dataTlsFindingRec{
		Severity: dataTlsWarning, Kind: "PostgreSQL", Where: where, State: state,
	}, "Add sslmode=verify-full to the connection URL to require verified TLS "+
		"(with sslrootcert=<ca file> for a private CA), or write sslmode=disable or "+
		"sslmode=require to declare the choice (for example behind a service mesh)")
}

// pgProbeTls opens one connection as the string asks and says what it is:
// "plaintext" or "TLS without a certificate check". ok is false when no
// connection could be made. The connection is closed at once.
func pgProbeTls(dsn string) (string, bool) {
	StackGuard()
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	conn, err := pgconn.Connect(ctx, dsn)
	if err != nil {
		return "", false
	}
	defer conn.Close(context.Background())
	if _, isTLS := conn.Conn().(*tls.Conn); isTLS {
		return "TLS without a certificate check (the URL names no sslmode)", true
	}
	return "plaintext (the URL names no sslmode)", true
}

// pgDsnHosts names the TCP hosts of a connection string for a message, or
// "the server" when the string does not parse or has none.
func pgDsnHosts(dsn string) string {
	if cfg, err := pgconn.ParseConfig(dsn); err == nil {
		if hs := pgTcpHosts(cfg); len(hs) > 0 {
			return strings.Join(hs, ",")
		}
	}
	return "the server"
}

// pgTlsFailure turns a connection error that comes from TLS (the server does
// not offer the TLS the URL asks for, or its certificate is not trusted) into
// a *dataTlsError that names the host and the fix in the URL. Any other error
// is returned as it is. dsn is the string as written (not a registered pgx
// name) and is read only for its host names.
func pgTlsFailure(dsn string, err error) error {
	StackGuard()
	if err == nil {
		return nil
	}
	host := pgDsnHosts(dsn)
	if strings.Contains(err.Error(), "server refused TLS connection") {
		return &dataTlsError{msg: fmt.Sprintf(
			"PostgreSQL at %s does not offer TLS, and the connection URL asks for it. "+
				"Fix: turn TLS on in the server (ssl = on), or, for a private network you trust, "+
				"write sslmode=disable in the connection URL",
			host)}
	}
	if certNotTrusted(err) {
		return &dataTlsError{msg: fmt.Sprintf(
			"PostgreSQL at %s: the server certificate is not trusted (%s). "+
				"Fix the connection URL: add sslrootcert=<ca file> for a private CA, "+
				"or write the mode you intend, for example sslmode=require (encrypted, not verified)",
			host, redactSecretsInDSN(err.Error()))}
	}
	return err
}

// certNotTrusted reports a TLS certificate check that failed: an unknown
// authority, a name that does not match, an expired certificate.
func certNotTrusted(err error) bool {
	var cv *tls.CertificateVerificationError
	var ua x509.UnknownAuthorityError
	var hn x509.HostnameError
	var ci x509.CertificateInvalidError
	if errors.As(err, &cv) || errors.As(err, &ua) || errors.As(err, &hn) || errors.As(err, &ci) {
		return true
	}
	s := err.Error()
	return strings.Contains(s, "failed to verify certificate") || strings.Contains(s, "x509: ")
}

// reportDatabaseTlsAtStartup reports the database the app is configured with
// (DATABASE_URL, else <PREFIX>_DB_PATH when it is a PostgreSQL string) before
// anything connects, so the finding is in the log near the start. Called from
// MaybeStartEmbeddedPostgres, the first runtime call of every generated main
// after ApplyConfig. It never stops the start.
func reportDatabaseTlsAtStartup() {
	StackGuard()
	for _, v := range []string{procenv.Getenv("DATABASE_URL"), skyGetenv("DB_PATH")} {
		if v == "" {
			continue
		}
		if driver, dsn := detectDriver(v); driver == "pgx" {
			pgReportTls(dsn)
		}
	}
}

// ── Redis ───────────────────────────────────────────────────────────────────

// redisOptions parses a Redis URL or a bare host:port, loads a private CA
// named by `sslrootcert=`, and reports a production connection to a server
// that is not loopback without verified TLS. The one parser for the session
// store and the broker. It never refuses a transport the URL declares.
func redisOptions(addr string) (*redis.Options, error) {
	StackGuard()
	var opt *redis.Options
	rootCert := ""
	if strings.Contains(addr, "://") {
		clean, ca, err := redisSplitRootCert(addr)
		if err != nil {
			return nil, err
		}
		rootCert = ca
		parsed, err := redis.ParseURL(clean)
		if err != nil {
			return nil, fmt.Errorf("redis: parse URL: %w", err)
		}
		opt = parsed
	} else {
		opt = &redis.Options{Addr: addr}
	}
	if rootCert != "" {
		if opt.TLSConfig == nil {
			return nil, &dataTlsError{msg: "Redis: sslrootcert is set but the URL is not rediss://, so no TLS is used. Fix: use rediss://, or remove sslrootcert"}
		}
		pem, err := os.ReadFile(rootCert)
		if err != nil {
			return nil, &dataTlsError{msg: fmt.Sprintf("Redis: cannot read the sslrootcert CA file: %v", err)}
		}
		pool := x509.NewCertPool()
		if !pool.AppendCertsFromPEM(pem) {
			return nil, &dataTlsError{msg: fmt.Sprintf("Redis: sslrootcert %s holds no PEM certificate", rootCert)}
		}
		opt.TLSConfig.RootCAs = pool
	}
	redisReportTls(opt)
	return opt, nil
}

// redisReportTls records the declared transport of a production Redis that is
// not loopback, when it is not verified TLS (INFO, once per server).
func redisReportTls(opt *redis.Options) {
	if opt.Network == "unix" || !productionFromEnv() {
		return
	}
	host, _, err := net.SplitHostPort(opt.Addr)
	if err != nil {
		host = opt.Addr
	}
	if isLoopbackHost(host) {
		return
	}
	state := ""
	switch {
	case opt.TLSConfig == nil:
		state = "declared: plaintext (redis://)"
	case opt.TLSConfig.InsecureSkipVerify:
		state = "declared: TLS without a certificate check (skip_verify=true)"
	default:
		return
	}
	if dataTlsClaim("Redis", opt.Addr) {
		dataTlsRecord(dataTlsFindingRec{
			Severity: dataTlsInfo, Kind: "Redis", Where: opt.Addr, State: state,
		}, "Use rediss:// with certificate checks to require verified TLS")
	}
}

// redisSplitRootCert removes `sslrootcert=<path>` from a Redis URL (go-redis
// refuses a query key it does not know) and returns it.
func redisSplitRootCert(addr string) (string, string, error) {
	u, err := url.Parse(addr)
	if err != nil {
		return addr, "", nil
	}
	q := u.Query()
	ca := q.Get("sslrootcert")
	if ca == "" {
		return addr, "", nil
	}
	q.Del("sslrootcert")
	u.RawQuery = q.Encode()
	return u.String(), ca, nil
}

// redisPingError explains a failed first ping over TLS: a server that does
// not offer TLS on the port, or whose certificate is not trusted, is a
// configuration error, not an outage.
func redisPingError(opt *redis.Options, err error) error {
	if opt.TLSConfig == nil {
		return fmt.Errorf("redis: ping: %w", err)
	}
	var rh tls.RecordHeaderError
	switch {
	case certNotTrusted(err):
		return &dataTlsError{msg: fmt.Sprintf(
			"Redis at %s: the server certificate is not trusted (%v). Fix the URL: add "+
				"sslrootcert=<ca file> for a private CA, or skip_verify=true (encrypted, not verified)",
			opt.Addr, err)}
	case errors.As(err, &rh),
		strings.Contains(err.Error(), "first record does not look like a TLS handshake"),
		redisSpeaksPlaintext(opt.Addr):
		return &dataTlsError{msg: fmt.Sprintf(
			"Redis at %s does not offer TLS on this port (%v). Fix: turn TLS on in the server, "+
				"or connect to its TLS port; for a private network you trust, write redis:// in the URL",
			opt.Addr, err)}
	}
	return fmt.Errorf("redis: ping: %w", err)
}

// redisSpeaksPlaintext reports whether the server at addr answers a plaintext
// PING with a RESP reply. A plaintext server reads a TLS ClientHello as a
// broken command and closes the connection, so the TLS client sees only EOF;
// this probe turns that EOF into a clear "the server does not offer TLS".
func redisSpeaksPlaintext(addr string) bool {
	conn, err := net.DialTimeout("tcp", addr, 2*time.Second)
	if err != nil {
		return false
	}
	defer conn.Close()
	_ = conn.SetDeadline(time.Now().Add(2 * time.Second))
	if _, err := conn.Write([]byte("*1\r\n$4\r\nPING\r\n")); err != nil {
		return false
	}
	buf := make([]byte, 1)
	if _, err := conn.Read(buf); err != nil {
		return false
	}
	return buf[0] == '+' || buf[0] == '-'
}
