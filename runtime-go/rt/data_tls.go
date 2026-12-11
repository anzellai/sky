//go:build !js

// data_tls.go — verified TLS on the network paths to PostgreSQL and Redis
// (#415: PCI DSS 4.2, SOC 2 CC6.7 — encryption in transit on every network
// path).
//
// # The policy
//
// One policy per kind of server, set in code with a builder and made stricter
// (never weaker) by the operator:
//
//	Sky.Config.withDatabaseTls  (SKY_DB_TLS)     PostgreSQL: Std.Db, the session
//	                                             store, Std.Jobs, analytics,
//	                                             telemetry
//	Sky.Config.withRedisTls     (SKY_REDIS_TLS)  Redis: the session store and the
//	                                             cross-instance broker
//
// The values (the Sky constructors normalise to these strings):
//
//	"production"  TlsInProduction (the default): verified TLS is required in
//	              production for a host that is not loopback.
//	"always"      TlsAlways: verified TLS is required for every TCP host, in
//	              every mode, loopback included.
//	"off"         TlsNotRequired: the runtime requires nothing; the connection
//	              string decides. Code only.
//
// The operator's SKY_DB_TLS / SKY_REDIS_TLS may only make it stricter:
// `verify-full` (or `always`) requires verified TLS for every TCP host. Any
// other operator value is ignored with one warning: a weaker transport is a
// decision the code records, as `withCsrf False` is (csrfOffInCode).
//
// A unix-socket connection (the embedded PostgreSQL cluster, `unix://` Redis)
// is not a network path and is never refused.
//
// # What "verified TLS" is
//
// PostgreSQL: `sslmode=verify-full` — encrypted, the server certificate chains
// to a trusted root (the system roots, or `sslrootcert=`), and its name matches
// the host. A connection string that names no sslmode is upgraded to
// verify-full. One that names a weaker mode (disable, allow, prefer, require,
// verify-ca) is refused: the string asks for less than the policy, and only
// the code may lower the policy.
//
// Redis: a `rediss://` URL with certificate verification on. `sslrootcert=` in
// the URL names a private CA (the libpq name, so one spelling serves both).
// `redis://`, a bare `host:port`, or `skip_verify=true` is refused.
//
// A server that does not offer TLS fails the handshake. That is a permanent
// configuration error, not a transient outage, so the session store refuses
// to start at once (no retries) and Db.connect returns Err.
package rt

import (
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

// dataTlsTarget names one kind of server the policy covers.
type dataTlsTarget struct {
	env     func() string // the prefixed variable: SKY_DB_TLS / SKY_REDIS_TLS
	builder string        // the Sky.Config builder that sets it
	warned  *sync.Once
}

var (
	dbTls = dataTlsTarget{
		env:     func() string { return skyEnvName("DB_TLS") },
		builder: "Sky.Config.withDatabaseTls", warned: &sync.Once{},
	}
	redisTls = dataTlsTarget{
		env:     func() string { return skyEnvName("REDIS_TLS") },
		builder: "Sky.Config.withRedisTls", warned: &sync.Once{},
	}
)

// The policy values the Sky constructors normalise to.
const (
	tlsPolicyInProduction = "production"
	tlsPolicyAlways       = "always"
	tlsPolicyOff          = "off"
)

func init() {
	dbshare.PrepareDSN = func(driver, dsn string) (string, error) {
		if driver != "pgx" {
			return dsn, nil
		}
		return pgEnforceTls(dsn)
	}
}

// dataTlsError is a refusal by the policy: permanent, never retried.
type dataTlsError struct{ msg string }

func (e *dataTlsError) Error() string { return e.msg }

// isDataTlsError reports whether err (or an error it wraps) is a refusal by
// the TLS policy.
func isDataTlsError(err error) bool {
	var te *dataTlsError
	return errors.As(err, &te)
}

// operatorStrict reports whether the operator's own variable asks for
// verified TLS everywhere. A value the program set itself (a builder) is not
// the operator's.
func (t dataTlsTarget) operatorStrict() bool {
	StackGuard()

	name := t.env()
	v, ok := procenv.Lookup(name)
	if !ok {
		return false
	}
	if _, own := procenv.SourceOf(name); own {
		return false
	}
	v = strings.ToLower(strings.TrimSpace(v))
	switch v {
	case "":
		return false
	case "verify-full", "always", "on", "true", "1":
		return true
	}
	t.warned.Do(func() {
		logEmit(logLevelWarn, "warn",
			name+"="+v+" is ignored: the environment may only require verified TLS ("+
				name+"=verify-full). A weaker transport is set in code only ("+t.builder+")",
			nil)
	})
	return false
}

// codePolicy is the value the builder recorded, else the default.
func (t dataTlsTarget) codePolicy() string {
	StackGuard()

	if v, ok := procenv.AppliedValue(t.env()); ok {
		switch v {
		case tlsPolicyAlways, tlsPolicyOff, tlsPolicyInProduction:
			return v
		}
	}
	return tlsPolicyInProduction
}

// requirement says whether verified TLS is required for a connection to
// hosts, and why (for the error). hosts are the TCP hosts the connection may
// reach; a unix socket is left out by the caller.
func (t dataTlsTarget) requirement(hosts []string) (bool, string) {
	StackGuard()

	if len(hosts) == 0 {
		return false, ""
	}
	if t.operatorStrict() {
		return true, t.env() + "=verify-full"
	}
	switch t.codePolicy() {
	case tlsPolicyAlways:
		return true, t.builder + " TlsAlways"
	case tlsPolicyOff:
		return false, ""
	}
	if !productionFromEnv() {
		return false, ""
	}
	for _, h := range hosts {
		if !isLoopbackHost(h) {
			return true, "production, and " + h + " is not a loopback host"
		}
	}
	return false, ""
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

// pgWithVerifyFull appends sslmode=verify-full to a connection string that
// names no sslmode.
func pgWithVerifyFull(dsn string) string {
	low := strings.ToLower(strings.TrimSpace(dsn))
	if strings.HasPrefix(low, "postgres://") || strings.HasPrefix(low, "postgresql://") {
		if strings.Contains(dsn, "?") {
			return dsn + "&sslmode=verify-full"
		}
		return dsn + "?sslmode=verify-full"
	}
	return strings.TrimSpace(dsn) + " sslmode=verify-full"
}

// pgTcpHosts returns the TCP hosts a parsed config may reach (the main host
// and every fallback), leaving out unix sockets.
func pgTcpHosts(cfg *pgconn.Config) []string {
	StackGuard()

	var hosts []string
	add := func(h string) {
		if h == "" || strings.HasPrefix(h, "/") {
			return
		}
		for _, x := range hosts {
			if x == h {
				return
			}
		}
		hosts = append(hosts, h)
	}
	add(cfg.Host)
	for _, f := range cfg.Fallbacks {
		add(f.Host)
	}
	return hosts
}

// pgVerified reports whether every path of a parsed config uses TLS with the
// certificate and the host name verified (sslmode=verify-full).
func pgVerified(cfg *pgconn.Config) bool {
	StackGuard()

	ok := func(c *tls.Config, host string) bool {
		if strings.HasPrefix(host, "/") {
			return true
		}
		return c != nil && !c.InsecureSkipVerify && c.ServerName != ""
	}
	if !ok(cfg.TLSConfig, cfg.Host) {
		return false
	}
	for _, f := range cfg.Fallbacks {
		if !ok(f.TLSConfig, f.Host) {
			return false
		}
	}
	return true
}

// pgEnforceTls applies the PostgreSQL TLS policy to a connection string. It
// returns the string to open (upgraded to sslmode=verify-full when it named
// no sslmode and the policy requires TLS), or a *dataTlsError when the policy
// requires verified TLS and the string asks for less. A string pgconn cannot
// parse is returned unchanged: opening it reports the parse error.
func pgEnforceTls(dsn string) (string, error) {
	StackGuard()
	cfg, err := pgconn.ParseConfig(dsn)
	if err != nil {
		return dsn, nil
	}
	hosts := pgTcpHosts(cfg)
	required, why := dbTls.requirement(hosts)
	if !required {
		return dsn, nil
	}
	mode, named := pgDsnSslmode(dsn)
	out := dsn
	if !named {
		out = pgWithVerifyFull(dsn)
		if cfg, err = pgconn.ParseConfig(out); err != nil {
			return dsn, nil
		}
	}
	if pgVerified(cfg) {
		return out, nil
	}
	if mode == "" {
		mode = "a mode below verify-full"
	} else {
		mode = "sslmode=" + mode
	}
	return dsn, &dataTlsError{msg: fmt.Sprintf(
		"PostgreSQL at %s: verified TLS is required (%s), but the connection string asks for %s. "+
			"Fix: use sslmode=verify-full in the connection string (add sslrootcert=/path/to/ca.pem "+
			"when the server certificate comes from a private CA). For a database on a private "+
			"network you trust, allow plaintext in code: %s TlsNotRequired",
		strings.Join(hosts, ","), why, mode, dbTls.builder)}
}

// pgTlsNotOffered reports a connection error that says the server does not
// offer TLS (pgconn's answer to an SSLRequest the server declined).
func pgTlsNotOffered(err error) bool {
	return err != nil && strings.Contains(err.Error(), "server refused TLS connection")
}

// pgTlsNotOfferedError is the refusal for a server that does not offer TLS
// when the policy requires it.
func pgTlsNotOfferedError(dsn string, err error) error {
	host := "the server"
	if cfg, perr := pgconn.ParseConfig(dsn); perr == nil {
		host = strings.Join(pgTcpHosts(cfg), ",")
	}
	return &dataTlsError{msg: fmt.Sprintf(
		"PostgreSQL at %s does not offer TLS, and this connection requires it (%s). "+
			"Fix: turn TLS on in the server (ssl = on, with a certificate for this host name), "+
			"or, for a database on a private network you trust, allow plaintext in code: "+
			"%s TlsNotRequired",
		host, redactSecretsInDSN(err.Error()), dbTls.builder)}
}

// checkDatabaseTlsAtStartup applies the PostgreSQL policy to the database the
// app is configured with (DATABASE_URL, else <PREFIX>_DB_PATH when it is a
// PostgreSQL string) before anything connects, so an app that the policy
// refuses does not start. Called from MaybeStartEmbeddedPostgres, the first
// runtime call of every generated main after ApplyConfig.
func checkDatabaseTlsAtStartup() error {
	StackGuard()
	for _, v := range []string{procenv.Getenv("DATABASE_URL"), skyGetenv("DB_PATH")} {
		if v == "" {
			continue
		}
		if driver, dsn := detectDriver(v); driver == "pgx" {
			if _, err := pgEnforceTls(dsn); err != nil {
				return err
			}
		}
	}
	return nil
}

// ── Redis ───────────────────────────────────────────────────────────────────

// redisOptions parses a Redis URL or a bare host:port, loads a private CA
// named by `sslrootcert=`, and applies the Redis TLS policy. The one parser
// for the session store and the broker.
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
			return nil, &dataTlsError{msg: "Redis: sslrootcert is set but the URL is not rediss://, so no TLS is used. Fix: use rediss://"}
		}
		pem, err := os.ReadFile(rootCert)
		if err != nil {
			return nil, fmt.Errorf("redis: read sslrootcert: %w", err)
		}
		pool := x509.NewCertPool()
		if !pool.AppendCertsFromPEM(pem) {
			return nil, fmt.Errorf("redis: sslrootcert %s holds no PEM certificate", rootCert)
		}
		opt.TLSConfig.RootCAs = pool
	}
	if opt.Network == "unix" {
		return opt, nil
	}
	host, _, err := net.SplitHostPort(opt.Addr)
	if err != nil {
		host = opt.Addr
	}
	required, why := redisTls.requirement([]string{host})
	if !required {
		return opt, nil
	}
	if opt.TLSConfig == nil {
		return nil, &dataTlsError{msg: fmt.Sprintf(
			"Redis at %s: verified TLS is required (%s), but the address uses plaintext "+
				"(redis:// or a bare host:port). Fix: use rediss://host:port (add "+
				"?sslrootcert=/path/to/ca.pem when the server certificate comes from a private CA). "+
				"For a Redis on a private network you trust, allow plaintext in code: "+
				"%s TlsNotRequired",
			host, why, redisTls.builder)}
	}
	if opt.TLSConfig.InsecureSkipVerify {
		return nil, &dataTlsError{msg: fmt.Sprintf(
			"Redis at %s: verified TLS is required (%s), but the URL turns certificate "+
				"verification off (skip_verify). Fix: remove skip_verify and name the CA with "+
				"sslrootcert=/path/to/ca.pem, or allow it in code: %s TlsNotRequired",
			host, why, redisTls.builder)}
	}
	return opt, nil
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
// not offer TLS on the port fails the handshake, which is a configuration
// error, not an outage.
func redisPingError(opt *redis.Options, err error) error {
	if opt.TLSConfig == nil {
		return fmt.Errorf("redis: ping: %w", err)
	}
	var rh tls.RecordHeaderError
	var cv *tls.CertificateVerificationError
	switch {
	case errors.As(err, &rh),
		strings.Contains(err.Error(), "first record does not look like a TLS handshake"),
		redisSpeaksPlaintext(opt.Addr):
		return &dataTlsError{msg: fmt.Sprintf(
			"Redis at %s does not offer TLS on this port (%v). Fix: turn TLS on in the server, "+
				"or connect to its TLS port; for a Redis on a private network you trust, use redis:// "+
				"and allow plaintext in code: %s TlsNotRequired",
			opt.Addr, err, redisTls.builder)}
	case errors.As(err, &cv):
		return &dataTlsError{msg: fmt.Sprintf(
			"Redis at %s: the server certificate is not trusted (%v). Fix: name the CA with "+
				"sslrootcert=/path/to/ca.pem in the URL, or use a certificate for this host name",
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
