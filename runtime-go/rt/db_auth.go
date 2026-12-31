//go:build !js

package rt

import (
	"context"
	cryptorand "crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"database/sql"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"net/url"
	"os"
	"reflect"
	"runtime"
	"sky-app/rt/procenv"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"unicode"

	"github.com/golang-jwt/jwt/v5"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/stdlib" // Postgres driver registered as "pgx"
	"golang.org/x/crypto/argon2"
	"golang.org/x/crypto/bcrypt"
	_ "modernc.org/sqlite"
)

// ═══════════════════════════════════════════════════════════
// Std.Db — SQLite (pure Go, no CGO)
// ═══════════════════════════════════════════════════════════

// SkyDb is an opaque handle over a *sql.DB.
type SkyDb struct {
	conn   *sql.DB
	name   string
	driver string // "sqlite" or "pgx"
	// tx is non-nil only for the tx-scoped handle Db_withTransaction hands
	// to a transaction body. When set, every data op (exec/query/execRaw/
	// insertRow/getById/updateById/deleteById/find*) runs on THIS *sql.Tx
	// instead of the pool, so the body's writes are actually inside the
	// BEGIN…COMMIT. nil for the ordinary pool handle.
	tx *sql.Tx
	// txCfg is the isolation level + retry budget Db_withTransaction
	// begins with, resolved once at connect. Zero value = the driver
	// default with no retries, which is the historical `conn.Begin()`
	// behaviour. See db_pool.go.
	txCfg dbTxConfig
	// txRetryFlag is set on a tx-scoped handle ONLY when a retry budget
	// is configured. The wrapped executor stores true into it when a
	// statement fails with a retryable SQLSTATE, so the attempt loop can
	// classify by code rather than by error text. nil otherwise.
	txRetryFlag *atomic.Bool
}

// dbExecutor is the intersection of *sql.DB and *sql.Tx — both expose the
// same Exec/Query/QueryRow surface, so a data op can run on either without
// knowing which it holds.
type dbExecutor interface {
	Exec(query string, args ...any) (sql.Result, error)
	Query(query string, args ...any) (*sql.Rows, error)
	QueryRow(query string, args ...any) *sql.Row
}

// executor returns the tx handle when this SkyDb is transaction-scoped, else
// the connection pool. Data ops call d.executor() rather than d.conn directly
// so they transparently participate in an open transaction.
func (d *SkyDb) executor() dbExecutor {
	ex := d.rawExecutor()
	if d.driver == "pgx" {
		// An int, float or bool also binds into a TEXT column (db_pgx_args.go).
		return pgArgExecutor{inner: ex, pool: d.conn}
	}
	// A nullable Float or Bool written into a v0.28 TEXT column binds the
	// text v0.28 wrote (db_sqlite_legacy.go).
	return sqliteArgExecutor{inner: ex, pool: d.conn}
}

func (d *SkyDb) rawExecutor() dbExecutor {
	// In a latest-wins RPC (App.withLatestRpc) each statement runs with the
	// call's context, so a superseded call's query stops.
	return dbWithSupersede(d.rawExecutorPlain())
}

func (d *SkyDb) rawExecutorPlain() dbExecutor {
	if d.tx != nil {
		// Retry configured → hand back the wrapper that records a
		// retryable SQLSTATE while the typed driver error is still in
		// hand (see txExecutor in db_pool.go). Otherwise the bare *sql.Tx,
		// so the default path is exactly what it was.
		if d.txRetryFlag != nil {
			return txExecutor{tx: d.tx, retryable: d.txRetryFlag}
		}
		return d.tx
	}
	return d.conn
}

// placeholder returns "?" for SQLite, "$N" for Postgres.
func (d *SkyDb) placeholder(i int) string {
	if d.driver == "pgx" {
		return fmt.Sprintf("$%d", i)
	}
	return "?"
}

// rebind rewrites `?` placeholders in a query to `$1,$2,…` for Postgres
// (pgx wants `$n`, not `?`), skipping `?` inside single-quoted string literals.
// SQLite keeps `?`.
//
// EVERY statement handed to Exec/Query must pass through here. Some Std.Db
// builders emit `$n` directly via placeholder() (dbInsertRowBody,
// Db_updateById, Db_deleteById) and are idempotent under rebind because they
// contain no `?`; others compose with literal `?` (dbBuildInsertFields, the
// updateFields WHERE/SET clauses, db_codec.go's object writers) and depend on
// this rewrite for Postgres correctness.
//
// An earlier version of this comment asserted that Std.Db-BUILT queries always
// emit `$n` and therefore never need rebinding. That was false for the three
// field-builder kernels, which called Exec/Query directly — the `?` reached pgx
// and Postgres rejected the statement. Do not reintroduce that assumption; the
// gate is db_pgx_placeholder_test.go.
func (d *SkyDb) rebind(query string) string {
	if d.driver != "pgx" || !strings.Contains(query, "?") {
		return query
	}
	var b strings.Builder
	n := 0
	inStr := false
	for i := 0; i < len(query); i++ {
		c := query[i]
		switch {
		case c == '\'':
			inStr = !inStr
			b.WriteByte(c)
		case c == '?' && !inStr:
			n++
			b.WriteByte('$')
			b.WriteString(strconv.Itoa(n))
		default:
			b.WriteByte(c)
		}
	}
	return b.String()
}

// placeholders produces a joined list of placeholders "$1,$2,$3" or "?,?,?"
func (d *SkyDb) placeholders(n int) string {
	out := make([]string, n)
	for i := 0; i < n; i++ {
		out[i] = d.placeholder(i + 1)
	}
	return strings.Join(out, ",")
}

// quoteIdent returns a safely-quoted SQL identifier (table or column name).
// Rejects anything that isn't a plain ASCII identifier to prevent SQL injection
// via table/column name strings. Returns "" if invalid — callers should
// short-circuit with an Err in that case.
// Both SQLite and Postgres support ANSI-standard double-quoted identifiers.
func quoteIdent(s string) string {
	if !isSafeIdent(s) {
		return ""
	}
	return "\"" + s + "\""
}

// isSafeIdent: first rune must be a Unicode letter or '_'; remainder must be
// letters, digits, or '_'. Bounded to 63 bytes (Postgres identifier limit).
// Rejects whitespace, quotes, semicolons, control chars, punctuation — anything
// that could break out of the identifier context when quoted. Embedded double
// quotes are also rejected (we do not try to escape them; reject instead).
func isSafeIdent(s string) bool {
	if s == "" || len(s) > 63 {
		return false
	}
	for i, c := range s {
		switch {
		case c == '_':
			// always OK
		case unicode.IsLetter(c):
			// Unicode letter OK (pL)
		case i > 0 && unicode.IsDigit(c):
			// Unicode digit OK after first rune
		default:
			return false
		}
	}
	return true
}

// safeTable wraps a table identifier after validation; returns "" if invalid.
func safeTable(v any) string {
	return quoteIdent(mustStringDisplay(v))
}

// Audit P3-4: every `fmt.Sprintf("%v", x)` in the hot paths
// (passwords, SQL queries, table/column identifiers) was a silent
// coercion waiting to happen. A non-string caller — nil, Maybe,
// Dict, Int — would stringify deterministically and feed garbage
// into bcrypt or the SQL driver. `mustStringTyped` returns a typed
// Err SkyResult on non-string input so boundary bugs surface
// immediately instead of hashing "<nil>" or queuing a syntax-error
// SQL call. `mustStringDisplay` is the explicit display-only path,
// reserved for identifier wrappers where the value is statically a
// string at the Sky type level.
//
// v0.15.12 P5 (Gap A6): the user-visible error message is now a
// FIXED `expected String` string. The Go runtime type of the
// offending value is logged via `logAuthBoundaryLeak` for the
// server-side audit trail instead of being interpolated into the
// API response. Pre-P5, `%T` of the value leaked into the response
// — letting a probe of e.g. `Auth.signToken nil claims exp` see
// `secret must be a String, got <nil>` and infer the upstream
// binding's runtime shape.
func mustStringTyped(v any, callerTag string) (string, any) {
	if s, ok := v.(string); ok {
		return s, nil
	}
	logAuthBoundaryLeak(callerTag, v)
	return "", Err[any, any](ErrInvalidInput(
		callerTag + ": expected String"))
}

// credentialText reads a credential argument of a Std.Auth kernel (a
// password or a token). Its Sky type is `Secret` since v0.33.0, so the value
// is unwrapped here, inside the kernel, and nowhere in the caller. A Go
// string still passes for the runtime's own callers (the sliding middleware,
// tests). Anything else is a boundary leak, refused with a fixed text.
func credentialText(v any, callerTag string) (string, any) {
	switch x := v.(type) {
	case Secret:
		return x.v, nil
	case string:
		return x, nil
	}
	logAuthBoundaryLeak(callerTag, v)
	return "", Err[any, any](ErrInvalidInput(callerTag + ": expected Secret"))
}

func mustStringDisplay(v any) string {
	if s, ok := v.(string); ok {
		return s
	}
	return fmt.Sprintf("%v", stackShallow(v))
}

var (
	dbRegistry   = map[string]*SkyDb{}
	dbRegistryMu sync.Mutex
)

// Db.connect : (String | ()) -> Result Error Db
// Accepts:
//
//	":memory:"             — in-memory SQLite
//	"/path/file.db"        — file-backed SQLite
//	"postgres://user:pw@host:5432/dbname?sslmode=disable"
//	"postgresql://..."     — equivalent
//	"host=... user=... ..." — libpq-style keyword connection string
//	()                     — read <PREFIX>_DB_PATH (set from
//	                         sky.toml's [database].path at program
//	                         startup).
//
// The unit-arg form is the idiomatic "use the project default"
// convenience. If <PREFIX>_DB_PATH is unset, it returns Err so the
// caller sees a clear "no path configured" message rather than
// silently opening a file named `{}` in cwd (the pre-P3-4 bug).
func Db_connect(path any) any {
	// Returns a Task thunk so the actual sql.Open is deferred until
	// Cmd.perform / Task.run forces it. Eager evaluation here would
	// block Sky.Live's update() call instead of running in the
	// goroutine spawned by Cmd.perform.
	return func() any {
		// Unit (Sky `()`) → look up <PREFIX>_DB_PATH. `nil` gets the
		// same treatment for codegen tolerance.
		if _, isUnit := path.(struct{}); isUnit || path == nil {
			env := skyGetenv("DB_PATH")
			// One-DB-for-everything: fall back to a shared DATABASE_URL (same var
			// sessions + analytics use) so a single Postgres connection string
			// configures the whole app. DB_PATH still wins when set explicitly.
			if env == "" {
				env = procenv.Getenv("DATABASE_URL")
			}
			if env == "" {
				return Err[any, any](ErrInvalidInput(
					"db.connect: no path given and " + skyEnvName("DB_PATH") +
						" / DATABASE_URL are unset (set the database in code with " +
						"Config.withDatabase, or set " + skyEnvName("DB_PATH") + ")"))
			}
			path = env
		}
		p, errRes := mustStringTyped(path, "db.connect")
		if errRes != nil {
			return errRes
		}
		dbRegistryMu.Lock()
		defer dbRegistryMu.Unlock()
		if existing, ok := dbRegistry[p]; ok {
			return Ok[any, any](existing)
		}
		driver, dsn := detectDriver(p)
		written := dsn
		if driver == "pgx" {
			// TLS on the network path (#415): the URL decides; a production
			// connection to a remote server that is not verified TLS is
			// reported (data_tls.go), never refused.
			pgReportTls(dsn)
		}
		readOnly := dbReadOnly()
		if readOnly && driver == "sqlite" {
			roDsn, roMsg := dbSqliteReadOnlyDSN(dsn)
			if roMsg != "" {
				return Err[any, any](ErrInvalidInput(roMsg))
			}
			dsn = roDsn
		}
		if driver == "pgx" {
			// Use pgx's SIMPLE protocol for the app DB so string-bound params
			// inline as unknown-type literals that Postgres casts per column —
			// mirroring SQLite's lenient typing. This lets SQLite-era apps (which
			// stringify ints for `?` params, e.g. `String.fromInt n`) run on
			// Postgres UNCHANGED. Typed SqlValue params still bind precisely.
			// (Sessions / analytics / telemetry bind already-typed Go args, so
			// they keep the extended protocol + prepared statements.)
			if cfg, cfgErr := pgx.ParseConfig(dsn); cfgErr == nil {
				cfg.DefaultQueryExecMode = pgx.QueryExecModeSimpleProtocol
				if readOnly {
					// Every transaction of the session is read-only: a
					// write fails in PostgreSQL itself.
					cfg.RuntimeParams["default_transaction_read_only"] = "on"
				}
				dsn = stdlib.RegisterConnConfig(cfg)
			}
		}
		conn, err := forgeSQLOpen(driver, dsn)
		if err != nil {
			return Err[any, any](ErrIo("db connect: " + redactSecretsInDSN(err.Error())))
		}
		if err := conn.Ping(); driver == "pgx" && isDataTlsError(pgTlsFailure(written, err)) {
			// The TLS the URL asks for failed (the server does not offer it,
			// or its certificate is not trusted): a configuration error that
			// no retry fixes, so it is not the transient boot race below.
			_ = conn.Close()
			return Err[any, any](ErrInvalidInput("db.connect: " + pgTlsFailure(written, err).Error()))
		} else if err != nil {
			// Do NOT freeze the memoised `db` handle to Err on a transient
			// failure. `database/sql` is a self-healing lazy pool that (re)dials
			// on demand; the eager Ping failing here used to return Err, which
			// the compiler's LazyCaf then cached for the WHOLE process life →
			// every query returned that Err → broken pages until a manual
			// restart. That is a permanent outage from a transient boot race
			// (systemd `After=postgresql` waits for the unit to START, not to
			// ACCEPT connections). Instead: keep the live pool and warn — the
			// next query after the database comes up connects transparently, and
			// /_sky/readyz reports the outage window via the probe below.
			rtWarn(redactSecretsInDSN(fmt.Sprintf("db.connect: %s not reachable at boot (%v); connection pool "+
				"is live and will (re)connect on demand once the database is available", driver, err)))
		}
		if readOnly && driver == "pgx" {
			if msg := dbPgReadOnlyCheck(conn); msg != "" {
				_ = conn.Close()
				return Err[any, any](ErrInvalidInput(msg))
			}
		}
		// v0.17.10 — SQLite concurrency defaults. Without these, any
		// Sky.Live app whose update() loop runs multiple Cmd.perform
		// Task goroutines against the same DB hits SQLITE_BUSY under
		// even mild contention (a background TTL prune racing a user
		// click, two visitors clicking within the same second). The
		// runtime already applies the same three-part config to its
		// own SQLite files (`live_store.go` for the session store,
		// `exporter_spool.go` for the telemetry spool) — extending
		// it to user-facing Db.connect closes the gap.
		//
		//   MaxOpenConns=1 — SQLite has a global writer lock. Go's
		//   database/sql pool serializes on a single conn without
		//   the multi-conn contention that fires SQLITE_BUSY.
		//   Readers still get fine-grained concurrency inside SQLite
		//   under WAL — see the PRAGMA below.
		//
		//   journal_mode=WAL — writers don't block readers. Commits
		//   are ~10× cheaper than rollback-journal mode. Safe with
		//   local-disk sqlite; unsafe on network-mounted FS (NFS,
		//   SMB) where WAL semantics are undefined. Set via PRAGMA,
		//   which returns the applied mode; check that WAL took to
		//   surface unsupported-FS setups as an early error rather
		//   than silent write corruption.
		//
		//   busy_timeout=5000 — even with MaxOpenConns=1 a background
		//   goroutine can hold a transaction open; busy_timeout lets
		//   the next writer wait up to 5s for the lock instead of
		//   returning SQLITE_BUSY immediately. Human-click cadence
		//   never comes close to 5s of contention.
		//
		//   synchronous=NORMAL — safe under WAL per SQLite docs.
		//   Skips one fsync per commit; big write-perf win on the
		//   Sky.Live update-per-msg path.
		//
		// The pool sizing for BOTH drivers is resolved in db_pool.go.
		//
		// An earlier version of this comment said Postgres "falls through
		// the switch — their connection pool defaults are already sane".
		// That was false and it was load-bearing: Go's database/sql
		// defaults are MaxOpenConns=0 (unlimited), MaxIdleConns=2 and no
		// connection lifetime, which under burst opens unbounded backends
		// against a server whose own max_connections default is 100, and
		// below that threshold churns connections because only two stay
		// idle. resolveDbPoolConfig now picks deployment-aware defaults
		// (see db_pool.go) and the SQLite branch below keeps only what is
		// genuinely SQLite-specific: the PRAGMAs.
		resolveDbPoolConfig(driver).applyTo(conn)
		if driver == "sqlite" && !readOnly {
			for _, pragma := range []string{
				"PRAGMA journal_mode=WAL",
				"PRAGMA busy_timeout=5000",
				"PRAGMA synchronous=NORMAL",
			} {
				if _, pErr := conn.Exec(pragma); pErr != nil {
					// PRAGMA failures shouldn't abort connect (e.g.
					// :memory: DB rejects some PRAGMAs, and NFS-mounted
					// paths reject WAL). Emit a warn via Std.Log —
					// visible in dev + prod but doesn't break.
					rtWarn("db.connect: " + pragma + " failed: " + pErr.Error())
				}
			}
		}
		db := &SkyDb{conn: conn, name: p, driver: driver, txCfg: resolveDbTxConfig(driver)}
		dbRegistry[p] = db
		// Wire the app DB into /_sky/readyz so the endpoint reports 503 during
		// any window the database is unreachable (including the boot self-heal
		// window above) instead of lying with 200. One probe per unique DB path
		// — the registry dedup above guarantees single registration.
		RegisterReadinessProbe("db", func() error {
			StackGuard()
			ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
			defer cancel()
			return conn.PingContext(ctx)
		})
		return Ok[any, any](db)
	}
}

// dbSqliteReadOnlyDSN is the read-only form of a SQLite DSN: a `file:` URI
// with mode=ro and the query_only PRAGMA, so a write fails in SQLite itself
// twice over. A missing file is refused here, for every spelling (a plain
// path, a `file:` URI with or without parameters), because SQLite would
// report only "unable to open database file".
//
// The DSN's own `mode` is replaced, never kept: `file:app.db?mode=rwc` used
// to keep its rwc, so `sky db status` and `sky db check` created the file and
// wrote to it (v0.29.2 fourth Judge). An in-memory database (`:memory:`,
// `file::memory:`, `mode=memory`) has no file to protect; it keeps its mode
// and gets query_only.
//
// The write PRAGMAs Db.connect runs (journal_mode=WAL, synchronous) are
// skipped in read-only mode, but busy_timeout is kept: it changes nothing on
// disk, and without it a read while another process writes fails at once
// with "database is locked" instead of waiting (v0.29.2). It is set in the
// URI (`_pragma`), so every connection of the pool has it.
func dbSqliteReadOnlyDSN(dsn string) (string, string) {
	const guards = "_pragma=query_only(1)&_pragma=busy_timeout(5000)"
	if dsn == ":memory:" {
		return "file::memory:?" + guards, ""
	}
	if !strings.HasPrefix(dsn, "file:") {
		// A plain path takes its parameters after the first `?`, as the
		// driver reads it (modernc.org/sqlite newConn): `w/x.db?_pragma=…`
		// opens `w/x.db`. The whole string used to be stat'ed as the file
		// name, so a DSN the app opens was refused here (v0.29.2 fifth Judge).
		path, query := dsn, ""
		if i := strings.IndexByte(dsn, '?'); i >= 1 {
			path, query = dsn[:i], dsn[i+1:]
		}
		if msg := dbSqliteMustExist(path, dsn); msg != "" {
			return "", msg
		}
		if msg := dbSqliteWalWithoutShm(path); msg != "" {
			return "", msg
		}
		params := dbSqliteReadOnlyParams(query, path)
		esc := strings.NewReplacer("%", "%25", "?", "%3F", "#", "%23").Replace(path)
		return "file:" + esc + "?" + strings.Join(append(params, guards), "&"), ""
	}
	rest := strings.TrimPrefix(dsn, "file:")
	// A fragment is ignored by SQLite and not read by the driver: dropped.
	if i := strings.IndexByte(rest, '#'); i >= 0 {
		rest = rest[:i]
	}
	path, query, _ := strings.Cut(rest, "?")
	memory := path == ":memory:"
	for _, p := range strings.Split(query, "&") {
		k, v, _ := strings.Cut(p, "=")
		if strings.EqualFold(k, "mode") && strings.EqualFold(v, "memory") {
			memory = true
		}
	}
	if memory {
		params := []string{}
		for _, p := range strings.Split(query, "&") {
			if p != "" {
				params = append(params, p)
			}
		}
		return "file:" + path + "?" + strings.Join(append(params, guards), "&"), ""
	}
	file := dbSqliteURIPath(path)
	if msg := dbSqliteMustExist(file, dsn); msg != "" {
		return "", msg
	}
	if msg := dbSqliteWalWithoutShm(file); msg != "" {
		return "", msg
	}
	params := dbSqliteReadOnlyParams(query, file)
	return "file:" + path + "?" + strings.Join(append(params, guards), "&"), ""
}

// dbSqliteReadOnlyParams is the query of a read-only open of the database
// `file`: the DSN's own parameters with any `mode` or `immutable` dropped,
// then `mode=ro`, and `immutable=1` when the database is in WAL mode with no
// `-wal` file beside it (v0.29.2 fifth Judge).
//
// Why: a read-only connection to a WAL database needs the `-shm` index, and
// SQLite creates `-wal` and `-shm` when they are missing (sqlite.org/wal.html,
// "Read-Only Databases"). `Db.connect` puts every Sky database in WAL mode, so
// `sky db check` and `sky db status` created both files beside the database,
// and in a read-only directory failed with "attempt to write a readonly
// database (1544)". The `-wal` file is there while any connection has the
// database open, and the last connection to close checkpoints it into the
// main file and deletes it. So:
//
//   - no `-wal` file: every committed page is in the main file, and no other
//     process is using the database. `immutable=1` reads that file alone, with
//     no locks and no `-shm`, and creates nothing. If a writer opens the
//     database during the read, it writes its own `-wal` first and changes the
//     main file only at a checkpoint, so the one-shot read of a check sees the
//     database as it was when it started.
//   - a `-wal` file: a live process (or one that did not close cleanly) holds
//     pages the main file does not have yet, so `immutable` would read stale
//     data. `mode=ro` reads through the `-wal` and the `-shm` that are already
//     there, takes shared locks like any reader, and creates nothing.
//   - not WAL (rollback journal): `mode=ro`, which never creates a file for a
//     read.
func dbSqliteReadOnlyParams(query, file string) []string {
	params := []string{}
	for _, p := range strings.Split(query, "&") {
		if p == "" {
			continue
		}
		k, _, _ := strings.Cut(p, "=")
		if strings.EqualFold(k, "mode") || strings.EqualFold(k, "immutable") {
			continue
		}
		params = append(params, p)
	}
	params = append(params, "mode=ro")
	if dbSqliteIsWAL(file) {
		if _, err := os.Stat(file + "-wal"); os.IsNotExist(err) {
			params = append(params, "immutable=1")
		}
	}
	return params
}

// dbSqliteWalWithoutShm refuses a WAL database that has a `-wal` file but no
// `-shm` file, as a backup tool leaves it when it copies the database and
// its `-wal` only (v0.29.2 sixth Judge). The `-wal` holds committed
// transactions the main file does not have yet, and SQLite reads a `-wal`
// only through the `-shm` index: `mode=ro` creates the `-shm` (a 32 KB file
// written beside the database, or "unable to open database file" in a
// read-only directory), `immutable=1` would ignore the `-wal` and read stale
// data, and an exclusive-lock read without the index is refused by a
// read-only open. No live process holds the database (a live connection
// keeps the `-shm`), so the fix the message names is safe: fold the `-wal`
// into the database once, or copy the `-shm` with it.
func dbSqliteWalWithoutShm(file string) string {
	if !dbSqliteIsWAL(file) {
		return ""
	}
	if _, err := os.Stat(file + "-wal"); err != nil {
		return ""
	}
	if _, err := os.Stat(file + "-shm"); !os.IsNotExist(err) {
		return ""
	}
	return fmt.Sprintf("db.connect: %s has a -wal file but no -shm file, and this process opens databases "+
		"read-only (SKY_READ_ONLY_DB is set), so it writes no file. The -wal holds committed transactions "+
		"the database file does not have yet, and SQLite reads it only through the -shm index, which a "+
		"read-only open would have to create. Fold the -wal into the database once "+
		"(`sqlite3 %s 'PRAGMA wal_checkpoint(TRUNCATE)'`, with no app running), or copy the -shm file "+
		"with the database and its -wal, then run this again", file, file)
}

// dbSqliteIsWAL reports whether the SQLite database `file` is in WAL mode:
// bytes 18 and 19 of its header (the file format read and write versions) are
// 2 for WAL and 1 for a rollback journal (sqlite.org/fileformat.html, 1.3.3).
func dbSqliteIsWAL(file string) bool {
	f, err := os.Open(file) // #nosec G304 -- a migration file under the project migrations directory
	if err != nil {
		return false
	}
	defer f.Close()
	var head [20]byte
	if n, err := f.Read(head[:]); err != nil || n < 20 {
		return false
	}
	return string(head[:16]) == "SQLite format 3\x00" && head[18] == 2 && head[19] == 2
}

// dbSqliteURIPath is the file a `file:` URI's path part names: the authority
// of `file://host/path` dropped (SQLite accepts only an empty one or
// localhost), and %XX escapes decoded.
func dbSqliteURIPath(path string) string {
	if strings.HasPrefix(path, "//") {
		rest := path[2:]
		if i := strings.IndexByte(rest, '/'); i >= 0 {
			path = rest[i:]
		} else {
			path = ""
		}
	}
	if dec, err := url.PathUnescape(path); err == nil {
		return dec
	}
	return path
}

// dbSqliteMustExist refuses a SQLite database file that does not exist: a
// read-only process never creates one.
func dbSqliteMustExist(file, dsn string) string {
	if file == "" {
		return fmt.Sprintf("db.connect: the SQLite DSN %s names no file, "+
			"and this process opens databases read-only (SKY_READ_ONLY_DB is set), so no database is created", dsn)
	}
	if _, err := os.Stat(file); err != nil {
		if os.IsNotExist(err) {
			return fmt.Sprintf("db.connect: the SQLite database %s does not exist, "+
				"and this process opens databases read-only (SKY_READ_ONLY_DB is set), so it is not created. "+
				"Check the path, or create the database first (sky db migrate)", file)
		}
		return "db.connect: " + err.Error()
	}
	return ""
}

// detectDriver returns the (driverName, dsn) pair for a connection string.
func detectDriver(s string) (string, string) {
	ss := strings.TrimSpace(s)
	low := strings.ToLower(ss)
	switch {
	case strings.HasPrefix(low, "postgres://"),
		strings.HasPrefix(low, "postgresql://"):
		return "pgx", ss
	case strings.Contains(low, "host=") && strings.Contains(low, "user="):
		// libpq keyword form — treat as Postgres
		return "pgx", ss
	default:
		return "sqlite", ss
	}
}

// Db.open — alias of connect. Accepts either:
//
//	Db.open path               (1 arg)
//	Db.open driver path        (2 args; driver arg informational, path is used)
func Db_open(args ...any) any {
	switch len(args) {
	case 1:
		return Db_connect(args[0])
	case 2:
		return Db_connect(args[1])
	default:
		return Err[any, any](ErrInvalidInput("Db.open: expected 1 or 2 args"))
	}
}

// Db.execRaw : Db -> String -> Result String Int
// Raw SQL without parameter binding. For DDL like CREATE TABLE.
func Db_execRaw(db any, query any) any {
	return Db_exec(db, query, []any{})
}

// Db.close : Db -> Task Error ()
// Task-shaped per the Task-everywhere doctrine. Body wrapped in
// `func() any` thunk so the .Close() call defers to the
// Cmd.perform / Task.run boundary like the rest of Db.*.
func Db_close(db any) any {
	captured := db
	return func() any {
		d, ok := captured.(*SkyDb)
		if !ok {
			return Err[any, any](ErrInvalidInput("db.close: not a Db"))
		}
		if err := d.conn.Close(); err != nil {
			return Err[any, any](ErrFfi(err.Error()))
		}
		return Ok[any, any](struct{}{})
	}
}

// dbBindArg unwraps a Sky-Maybe-shaped arg for database/sql binding
// (#574 / task #574). The Go sql package's argument converter
// rejects `rt.SkyMaybe[T]` because it sees a struct it doesn't
// recognise — leaving Sky users unable to write any nullable
// column. We pre-marshal each arg here:
//
//	Nothing (Tag=1)            → nil   (binds as SQL NULL)
//	Just v  (Tag=0)            → v     (unwrapped, recurses once)
//	anything else              → as-is
//
// Reflect-based because SkyMaybe[T] is a generic struct and the
// concrete T varies per call site (mirrors MaybeCoerce's approach
// at rt.go:359). Costs one reflect.ValueOf per arg per call;
// negligible vs the round-trip latency of the underlying SQL
// driver. The recursive unwrap covers `Just (Just v)` cases that
// arise from nested decoders, and stops at the first non-Maybe
// value so non-nullable args pass through unchanged.
func dbBindArg(a any) any {
	StackGuard()
	if a == nil {
		return nil
	}
	// SqlValue ADT — Sky multi-variant ADTs lower to rt.SkyADT
	// (Tag + SkyName + Fields []any). v0.16.26 (#582) typed-binding
	// surface: every variant maps 1:1 to a database/sql.Valuer-friendly
	// Go type. Recognised by SkyName starting with "Sql" — narrow enough
	// to not collide with user ADTs that happen to share the SkyADT
	// shape.
	if adt, ok := a.(SkyADT); ok {
		if v, recognised := sqlValueToGo(adt); recognised {
			return v
		}
	}
	rv := reflect.ValueOf(a)
	// Reach inside *T when a is a pointer to a struct (rare for Sky
	// values but cheap to handle).
	if rv.Kind() == reflect.Ptr {
		if rv.IsNil() {
			return nil
		}
		rv = rv.Elem()
	}
	if !isSkyMaybeType(rv.Type()) {
		return a
	}
	tagField := rv.FieldByName("Tag")
	justField := rv.FieldByName("JustValue")
	// Nominal identity was checked above. Ordinary records may use these
	// field names too, and must reach the driver without being unwrapped.
	if !tagField.IsValid() || !justField.IsValid() || tagField.Kind() != reflect.Int {
		return a
	}
	switch int(tagField.Int()) {
	case 0: // Just
		return dbBindArg(justField.Interface())
	case 1: // Nothing
		return nil
	default:
		return a
	}
}

// sqlValueToGo recognises the Std.Db.SqlValue ADT and decodes each
// variant to a database/sql-friendly Go value. Returns (nil, false)
// when the ADT isn't a SqlValue so dbBindArg can fall through to
// the Maybe-shape check.
//
// Variant ↔ Go type mapping (v0.16.26 #582):
//
//	SqlString s   → string
//	SqlInt i      → int64
//	SqlFloat f    → float64
//	SqlBool b     → bool
//	SqlBytes s    → []byte
//	SqlDecimal d  → string (Decimal.toString — driver-portable)
//	SqlTime t     → time.Time (from Unix millis)
//	SqlMoney m    → string ("ISO_CODE AMOUNT" — lossless round-trip)
//	SqlNull w     → nil (wrapped value's data is ignored; type-witness
//	                only matters at the schema-design level)
func sqlValueToGo(adt SkyADT) (any, bool) {
	switch adt.SkyName {
	case "SqlString":
		if len(adt.Fields) >= 1 {
			return AsString(adt.Fields[0]), true
		}
	case "SqlInt":
		if len(adt.Fields) >= 1 {
			return int64(AsInt(adt.Fields[0])), true
		}
	case "SqlFloat":
		if len(adt.Fields) >= 1 {
			return AsFloat(adt.Fields[0]), true
		}
	case "SqlBool":
		if len(adt.Fields) >= 1 {
			return AsBool(adt.Fields[0]), true
		}
	case "SqlBytes":
		if len(adt.Fields) >= 1 {
			return []byte(AsString(adt.Fields[0])), true
		}
	case "SqlDecimal":
		if len(adt.Fields) >= 1 {
			return sqlDecimalToString(adt.Fields[0]), true
		}
	case "SqlTime":
		if len(adt.Fields) >= 1 {
			millis := int64(AsInt(adt.Fields[0]))
			return time.UnixMilli(millis).UTC(), true
		}
	case "SqlMoney":
		if len(adt.Fields) >= 1 {
			return sqlMoneyToString(adt.Fields[0]), true
		}
	case "SqlNull":
		// Type-witness ignored; the wrapped variant tag tells the
		// driver what column type to bind NULL as, but database/sql
		// at this layer just needs nil.
		return nil, true
	}
	return nil, false
}

// sqlDecimalToString renders a Decimal value. Decimal is opaque
// via decimalBox/decimalUnbox; if the value is already a string
// (raw input) we pass through, otherwise unbox via the registered
// helper. Lossless for the shopspring/decimal backend used today.
func sqlDecimalToString(v any) string {
	if s, ok := v.(string); ok {
		return s
	}
	return decimalUnbox(v).String()
}

// sqlMoneyToString renders Money as "ISO_CODE AMOUNT" for
// driver-portable single-TEXT-column storage. Money is the
// Sky ADT `Money Decimal Currency` — a single-constructor ADT
// so the SkyADT carries Fields = [decimalBox, currencyADT].
// Currency is a sum-type: every named code (USD/EUR/.../USDC)
// has SkyName matching the ISO code, while CurrencyRaw carries
// the raw string in Fields[0].
func sqlMoneyToString(v any) string {
	adt, ok := v.(SkyADT)
	if !ok || adt.SkyName != "Money" || len(adt.Fields) < 2 {
		// Defensive fallback — render whatever it is via %v rather
		// than panic, but this shouldn't trigger in practice.
		return fmt.Sprintf("%v", stackShallow(v))
	}
	amount := sqlDecimalToString(adt.Fields[0])
	currency := sqlCurrencyToCode(adt.Fields[1])
	return currency + " " + amount
}

// sqlCurrencyToCode extracts the 3-letter ISO 4217 code from a
// Currency ADT value. Named variants (USD, EUR, JPY, ..., USDC)
// use SkyName directly; CurrencyRaw carries the raw code in
// Fields[0].
func sqlCurrencyToCode(v any) string {
	adt, ok := v.(SkyADT)
	if !ok {
		return fmt.Sprintf("%v", stackShallow(v))
	}
	if adt.SkyName == "CurrencyRaw" && len(adt.Fields) >= 1 {
		return AsString(adt.Fields[0])
	}
	return adt.SkyName
}

// Db_updateFields : Db -> String -> List (String, SqlValue) -> List (String, SqlField) -> Task Error Int
// Builds a dynamic UPDATE statement that includes only the columns
// whose SqlField is `SetField v`. `OmitField` columns are dropped
// from the SET clause so the database keeps their existing value.
// WHERE clause is composed from `whereCols`; column names are
// identifier-validated (alphanum + underscore + dot) so they can't
// inject SQL.
func Db_updateFields(db any, table any, whereCols any, setFields any) any {
	return func() any {
		if r := ssrSuppressedWrite("db.updateFields"); r != nil {
			return r
		}
		return WithDbSpan(dbSystemOf(db), "updateFields", stmtAttr(table), func() any {
			d, ok := db.(*SkyDb)
			if !ok {
				return Err[any, any](ErrInvalidInput("db.updateFields: not a Db"))
			}
			tbl, errRes := mustStringTyped(table, "db.updateFields:table")
			if errRes != nil {
				return errRes
			}
			if !validSqlIdent(tbl) {
				return Err[any, any](ErrInvalidInput(
					"db.updateFields: invalid table name " + tbl))
			}
			whereList := asList(whereCols)
			setList := asList(setFields)
			if len(setList) == 0 {
				return Err[any, any](ErrInvalidInput(
					"db.updateFields: no SET fields"))
			}

			// Build SET clause + args. SetField → "col = ?", bind value;
			// OmitField → skip entirely.
			var setClauses []string
			var goArgs []any
			for _, pair := range setList {
				col, fld, ok := unpackPair(pair)
				if !ok {
					return Err[any, any](ErrInvalidInput(
						"db.updateFields: SET entry not a (String, SqlField) tuple"))
				}
				if !validSqlIdent(col) {
					return Err[any, any](ErrInvalidInput(
						"db.updateFields: invalid SET column name " + col))
				}
				// fld is a SqlField ADT: SetField SqlValue | OmitField
				adt, isAdt := fld.(SkyADT)
				if !isAdt {
					return Err[any, any](ErrInvalidInput(
						"db.updateFields: SET entry value not a SqlField"))
				}
				switch adt.SkyName {
				case "SetField":
					if len(adt.Fields) < 1 {
						return Err[any, any](ErrInvalidInput(
							"db.updateFields: SetField missing value"))
					}
					setClauses = append(setClauses, col+" = ?")
					goArgs = append(goArgs, dbBindArg(adt.Fields[0]))
				case "OmitField":
					// column dropped from SQL — database keeps existing value
					continue
				default:
					return Err[any, any](ErrInvalidInput(
						"db.updateFields: unknown SqlField variant " + adt.SkyName))
				}
			}
			if len(setClauses) == 0 {
				// Every column was OmitField — nothing to update.
				return Ok[any, any](0)
			}

			// Build WHERE clause + args. Each (col, value) becomes
			// "col = ?" AND-joined. Empty whereCols → no WHERE clause
			// (acceptable for full-table updates).
			var whereClauses []string
			for _, pair := range whereList {
				col, val, ok := unpackPair(pair)
				if !ok {
					return Err[any, any](ErrInvalidInput(
						"db.updateFields: WHERE entry not a (String, SqlValue) tuple"))
				}
				if !validSqlIdent(col) {
					return Err[any, any](ErrInvalidInput(
						"db.updateFields: invalid WHERE column name " + col))
				}
				whereClauses = append(whereClauses, col+" = ?")
				goArgs = append(goArgs, dbBindArg(val))
			}

			sql := "UPDATE " + tbl + " SET " + strings.Join(setClauses, ", ")
			if len(whereClauses) > 0 {
				sql += " WHERE " + strings.Join(whereClauses, " AND ")
			}
			res, err := d.executor().Exec(d.rebind(sql), goArgs...)
			if err != nil {
				return Err[any, any](ErrIo("db.updateFields: " + err.Error()))
			}
			n, err := res.RowsAffected()
			if err != nil {
				return Err[any, any](ErrIo("db.updateFields rows: " + err.Error()))
			}
			return Ok[any, any](int(n))
		})
	}
}

// Db_insertFields : Db -> String -> List (String, SqlField) -> Task Error Int
// Builds a dynamic INSERT that includes only the columns whose
// SqlField is `SetField v`. `OmitField` columns are dropped from
// the column list + VALUES clause so the database applies their
// DEFAULT.  When every column is OmitField the runtime emits
// `INSERT INTO <table> DEFAULT VALUES` so callers can write one
// builder for "row with all defaults" too.
//
// Mirror of Db_updateFields without a WHERE clause.  Reuses the
// same identifier validation + dbBindArg / SqlValue normalisation
// (SqlNull → nil, SqlMoney/SqlDecimal → TEXT, etc.) so behaviour
// matches Db.exec / Db.updateFields end-to-end.  #585.
func Db_insertFields(db any, table any, setFields any) any {
	return func() any {
		if r := ssrSuppressedWrite("db.insertFields"); r != nil {
			return r
		}
		return WithDbSpan(dbSystemOf(db), "insertFields", stmtAttr(table), func() any {
			d, ok := db.(*SkyDb)
			if !ok {
				return Err[any, any](ErrInvalidInput("db.insertFields: not a Db"))
			}
			tbl, errRes := mustStringTyped(table, "db.insertFields:table")
			if errRes != nil {
				return errRes
			}
			sql, goArgs, buildErr := dbBuildInsertFields("db.insertFields", tbl, asList(setFields))
			if buildErr != nil {
				return buildErr
			}
			res, err := d.executor().Exec(d.rebind(sql), goArgs...)
			if err != nil {
				return Err[any, any](ErrIo("db.insertFields: " + err.Error()))
			}
			n, err := res.RowsAffected()
			if err != nil {
				return Err[any, any](ErrIo("db.insertFields rows: " + err.Error()))
			}
			return Ok[any, any](int(n))
		})
	}
}

// dbBuildInsertFields composes the INSERT SQL + bound-arg slice from
// a validated table name + the SqlField pair list.  Shared between
// `Db_insertFields` (Exec) and `Db_insertFieldsReturning` (Query+
// decode, #586) so the SetField/OmitField semantics and identifier
// validation are single-sourced.
//
// Returns the composed SQL (no RETURNING clause), the args slice,
// and a non-nil error value (already a `SkyResult Err`) the kernel
// caller should propagate verbatim on failure.
func dbBuildInsertFields(kernelName, table string, setList []any) (string, []any, any) {
	if !validSqlIdent(table) {
		return "", nil, Err[any, any](ErrInvalidInput(
			kernelName + ": invalid table name " + table))
	}
	var cols []string
	var placeholders []string
	var goArgs []any
	for _, pair := range setList {
		col, fld, ok := unpackPair(pair)
		if !ok {
			return "", nil, Err[any, any](ErrInvalidInput(
				kernelName + ": entry not a (String, SqlField) tuple"))
		}
		if !validSqlIdent(col) {
			return "", nil, Err[any, any](ErrInvalidInput(
				kernelName + ": invalid column name " + col))
		}
		adt, isAdt := fld.(SkyADT)
		if !isAdt {
			return "", nil, Err[any, any](ErrInvalidInput(
				kernelName + ": entry value not a SqlField"))
		}
		switch adt.SkyName {
		case "SetField":
			if len(adt.Fields) < 1 {
				return "", nil, Err[any, any](ErrInvalidInput(
					kernelName + ": SetField missing value"))
			}
			cols = append(cols, col)
			placeholders = append(placeholders, "?")
			goArgs = append(goArgs, dbBindArg(adt.Fields[0]))
		case "OmitField":
			continue
		default:
			return "", nil, Err[any, any](ErrInvalidInput(
				kernelName + ": unknown SqlField variant " + adt.SkyName))
		}
	}
	if len(cols) == 0 {
		// Every column was OmitField — insert a row entirely composed
		// of column defaults.  Both SQLite and PostgreSQL honour this
		// form, and DEFAULT VALUES + RETURNING is valid on both.
		return "INSERT INTO " + table + " DEFAULT VALUES", goArgs, nil
	}
	return "INSERT INTO " + table + " (" + strings.Join(cols, ", ") +
		") VALUES (" + strings.Join(placeholders, ", ") + ")", goArgs, nil
}

// Db_insertFieldsReturning : Db -> String -> List (String, SqlField) -> String -> Decoder a -> Task Error (List a)
// The decoding counterpart of `Db_insertFields`.  Builds the same
// DEFAULT-omittable INSERT, appends `RETURNING <projection>`, runs
// it through `Query` (not Exec — RETURNING produces rows), and
// decodes each row via the same DbDecoder path as `Db_queryDecode`.
//
// The projection string is caller-controlled (matches the
// `queryDecode` trust model) so `RETURNING *` / aliases / SQL
// expressions all work without a second grammar.  sky-sqlgen emits
// schema-derived literals; the kernel does NOT validate or rewrite
// the text.
//
// Requires SQLite ≥ 3.35 (Mar 2021) or PostgreSQL — same as every
// other RETURNING use already in Std.Db.  #586.
func Db_insertFieldsReturning(db any, table any, setFields any, projection any, decoder any) any {
	return func() any {
		if r := ssrSuppressedWrite("db.insertFieldsReturning"); r != nil {
			return r
		}
		return WithDbSpan(dbSystemOf(db), "insertFieldsReturning", stmtAttr(table), func() any {
			StackGuard()
			d, ok := db.(*SkyDb)
			if !ok {
				return Err[any, any](ErrInvalidInput("db.insertFieldsReturning: not a Db"))
			}
			tbl, errRes := mustStringTyped(table, "db.insertFieldsReturning:table")
			if errRes != nil {
				return errRes
			}
			proj, errRes := mustStringTyped(projection, "db.insertFieldsReturning:projection")
			if errRes != nil {
				return errRes
			}
			if proj == "" {
				return Err[any, any](ErrInvalidInput(
					"db.insertFieldsReturning: empty RETURNING projection"))
			}
			sql, goArgs, buildErr := dbBuildInsertFields(
				"db.insertFieldsReturning", tbl, asList(setFields))
			if buildErr != nil {
				return buildErr
			}
			sql += " RETURNING " + proj

			rows, err := d.executor().Query(d.rebind(sql), goArgs...)
			if err != nil {
				return Err[any, any](ErrIo("db.insertFieldsReturning: " + err.Error()))
			}
			defer rows.Close()

			rowDicts, scanErr := dbScanRowDicts(rows, d.driver, "db.insertFieldsReturning")
			if scanErr != nil {
				return scanErr
			}
			if err := rows.Err(); err != nil {
				return Err[any, any](ErrIo(
					"db.insertFieldsReturning iter: " + err.Error()))
			}

			// Decode each row through the same DbDecoder path as
			// Db_queryDecode (typed Std.Db.Decode pipeline).  Legacy
			// JsonDecoder isn't supported on the RETURNING surface —
			// it's a v0.16.29+ entry point and there are no legacy
			// callers to keep working.
			d2, isDec := decoder.(DbDecoder)
			if !isDec {
				return Err[any, any](ErrDecode(
					"db.insertFieldsReturning: decoder is not a Std.Db.Decode Decoder"))
			}
			out := make([]any, 0, len(rowDicts))
			for _, row := range rowDicts {
				result := d2.run(row)
				sr, ok := result.(SkyResult[any, any])
				if !ok {
					return Err[any, any](ErrDecode(
						"db.insertFieldsReturning: decoder returned non-Result"))
				}
				if sr.Tag != 0 {
					return result
				}
				out = append(out, sr.OkValue)
			}
			return Ok[any, any](out)
		})
	}
}

// unpackPair pulls (String, V) out of a Sky 2-tuple. Sky tuples
// lower as SkyTuple2{V0, V1}. Returns ("", nil, false) if the
// input isn't a 2-tuple with String first.
func unpackPair(p any) (string, any, bool) {
	// Typed-tuple codegen (v0.17+) emits a distinct nominal `rt.T2[string,
	// SqlValue]` for `(String, SqlValue)` pairs; the prior `.(SkyTuple2)`
	// assertion silently dropped those (column omitted from the dynamic SQL).
	// Route through AsTuple2 (fast-paths SkyTuple2, else reflect-reboxes a
	// typed T2). A genuine non-tuple yields V0==nil → false, same as before.
	t2 := AsTuple2(p)
	if t2.V0 == nil {
		return "", nil, false
	}
	col, sok := t2.V0.(string)
	if !sok {
		return "", nil, false
	}
	return col, t2.V1, true
}

// validSqlIdent — alphanumeric + underscore + dot only. Rejects
// SQL injection vectors via column names. SQLite + PostgreSQL
// identifiers allow more, but for stdlib-built dynamic SQL we
// stick to the safe-everywhere subset.
func validSqlIdent(s string) bool {
	if s == "" || len(s) > 128 {
		return false
	}
	for i := 0; i < len(s); i++ {
		c := s[i]
		if (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
			(c >= '0' && c <= '9') || c == '_' || c == '.' {
			continue
		}
		return false
	}
	return true
}

// Db.exec : Db -> String -> List any -> Task Error Int
// Runs a statement that doesn't return rows. Returns rows affected.
// Returns a Task thunk so the actual write defers to the
// Cmd.perform / Task.run boundary.
func Db_exec(db any, query any, args any) any {
	return func() any {
		if r := ssrSuppressedWrite("db.exec"); r != nil {
			return r
		}
		return WithDbSpan(dbSystemOf(db), "exec", stmtAttr(query), func() any {
			d, ok := db.(*SkyDb)
			if !ok {
				return Err[any, any](ErrInvalidInput("db.exec: not a Db"))
			}
			argList := asList(args)
			goArgs := make([]any, len(argList))
			for i, a := range argList {
				goArgs[i] = dbBindArg(a)
			}
			q, errRes := mustStringTyped(query, "db.exec")
			if errRes != nil {
				return errRes
			}
			res, err := d.executor().Exec(d.rebind(q), goArgs...)
			if err != nil {
				return Err[any, any](ErrIo("db.exec: " + err.Error()))
			}
			n, _ := res.RowsAffected()
			return Ok[any, any](int(n))
		})
	}
}

// dbSystemOf maps a Sky Db value to its OTEL db.system attribute.
func dbSystemOf(db any) string {
	if d, ok := db.(*SkyDb); ok {
		if d.driver == "pgx" {
			return "postgresql"
		}
		return d.driver
	}
	return "unknown"
}

// stmtAttr extracts the parameterised SQL for the db.statement span
// attribute. The query string already carries placeholders; bind
// values are separate and never captured.
func stmtAttr(query any) string {
	if s, ok := query.(string); ok {
		return s
	}
	return ""
}

// Db.query : Db -> String -> List any -> Task Error (List (Dict String String))
// Returns each row as a Dict of column name → String. A SQL NULL reads as
// "" (the documented "absent" value of the String readers), never as the
// Go text of an internal Maybe. Typed consumers (Std.Db.Decode, Codec,
// Table) read the raw rows from dbQueryRows instead.
func Db_query(db any, query any, args any) any {
	inner := dbQueryRows(db, query, args)
	return func() any {
		resp := AnyTaskRun(inner)
		r, ok := resp.(SkyResult[any, any])
		if !ok || r.Tag != 0 {
			return resp
		}
		rows := AsList(r.OkValue)
		out := make([]any, 0, len(rows))
		for _, row := range rows {
			m, isMap := row.(map[string]any)
			if !isMap {
				out = append(out, row)
				continue
			}
			srow := make(map[string]any, len(m))
			for k, v := range m {
				srow[k] = sqlValueAsRowString(v)
			}
			out = append(out, srow)
		}
		return Ok[any, any](out)
	}
}

// dbQueryRows runs a SELECT and returns each row as column name → typed
// value (string, int, float64, bool, time.Time, ...; a SQL NULL is
// Nothing). The typed decoders consume this shape.
func dbQueryRows(db any, query any, args any) any {
	return func() any {
		return WithDbSpan(dbSystemOf(db), "query", stmtAttr(query), func() any {
			d, ok := db.(*SkyDb)
			if !ok {
				return Err[any, any](ErrInvalidInput("db.query: not a Db"))
			}
			argList := asList(args)
			goArgs := make([]any, len(argList))
			for i, a := range argList {
				goArgs[i] = dbBindArg(a)
			}
			q, errRes := mustStringTyped(query, "db.query")
			if errRes != nil {
				return errRes
			}
			rows, err := d.executor().Query(d.rebind(q), goArgs...)
			if err != nil {
				return Err[any, any](ErrIo("db.query: " + err.Error()))
			}
			defer rows.Close()

			rowDicts, scanErr := dbScanRowDicts(rows, d.driver, "db.query")
			if scanErr != nil {
				return scanErr
			}
			var out []any
			for _, rowDict := range rowDicts {
				out = append(out, rowDict)
			}
			// An error that surfaces after the first row ends the loop with
			// Next() == false. modernc runs sqlite3_step inside Next, and pgx
			// preloads only row 1, so without this check a malformed JSON
			// value in row 2 (or a SQLITE_BUSY, or a constraint failure in an
			// UPDATE … RETURNING) came back as Ok with a short list.
			if err := rows.Err(); err != nil {
				return Err[any, any](ErrIo("db.query: " + err.Error()))
			}
			return Ok[any, any](out)
		})
	}
}

// Db.queryDecode : Db -> String -> List any -> JsonDecoder a -> Task Error (List a)
// Runs a query then decodes each row as a JSON-ish object. Task-shaped
// per the Task-everywhere doctrine; forces the inner Db_query thunk
// inside the outer thunk so the SELECT and the decode happen
// together at the Cmd.perform / Task.run boundary.
func Db_queryDecode(db any, query any, args any, decoder any) any {
	capDb, capQ, capArgs, capDec := db, query, args, decoder
	return func() any {
		StackGuard()
		resp := AnyTaskRun(dbQueryRows(capDb, capQ, capArgs))
		r, ok := resp.(SkyResult[any, any])
		if !ok || r.Tag != 0 {
			return resp
		}
		rows := AsList(r.OkValue)
		// v0.15.45 — recognise typed Std.Db.Decode decoders first.
		if d, isDec := capDec.(DbDecoder); isDec {
			out := make([]any, 0, len(rows))
			for _, row := range rows {
				m, ok := dbRowAsMap(row)
				if !ok {
					return Err[any, any](ErrDecode("queryDecode: row is not a Dict"))
				}
				result := d.run(m)
				sr, ok := result.(SkyResult[any, any])
				if !ok {
					return Err[any, any](ErrDecode("queryDecode: decoder returned non-Result"))
				}
				if sr.Tag != 0 {
					return result
				}
				out = append(out, sr.OkValue)
			}
			return Ok[any, any](out)
		}
		// Legacy JsonDecoder path (pre-v0.15.45 callers).
		d, isDec := capDec.(JsonDecoder)
		if !isDec {
			return Ok[any, any](rows)
		}
		out := make([]any, 0, len(rows))
		for _, row := range rows {
			result := d.run(row)
			sr, ok := result.(SkyResult[any, any])
			if !ok {
				return Err[any, any](ErrDecode("decode error"))
			}
			if sr.Tag != 0 {
				return result
			}
			out = append(out, sr.OkValue)
		}
		return Ok[any, any](out)
	}
}

// dbAnyToStringMap normalises a Sky Dict argument to map[string]any.
// The typed codegen represents `Dict String String` as Go
// map[string]string (and `Dict String V` as map[string]V), while the
// untyped Dict rep is map[string]any — the Db kernels must accept all.
func dbAnyToStringMap(v any) (map[string]any, bool) {
	if m, ok := v.(map[string]any); ok {
		return m, true
	}
	if d, ok := v.(skyDictAny); ok {
		return dictToMapAny(d), true
	}
	rv := reflect.ValueOf(v)
	if rv.Kind() != reflect.Map || rv.Type().Key().Kind() != reflect.String {
		return nil, false
	}
	out := make(map[string]any, rv.Len())
	iter := rv.MapRange()
	for iter.Next() {
		out[iter.Key().String()] = iter.Value().Interface()
	}
	return out, true
}

// Db.insertRow : Db -> String -> Dict String any -> Task Error Int
// Returns the last-insert id. Task-shaped per the Task-everywhere
// doctrine; thunk defers the INSERT to Cmd.perform / Task.run.
// Table and column names are validated as plain identifiers then quoted;
// values go through parameter placeholders. No unvalidated string interpolation.
func Db_insertRow(db any, table any, row any) any {
	capDb, capTable, capRow := db, table, row
	return func() any {
		if r := ssrSuppressedWrite("db.insertRow"); r != nil {
			return r
		}
		return WithDbSpan(dbSystemOf(capDb), "insertRow",
			"INSERT INTO "+safeTable(capTable),
			func() any { return dbInsertRowBody(capDb, capTable, capRow) })
	}
}

func dbInsertRowBody(capDb, capTable, capRow any) any {
	{
		d, ok := capDb.(*SkyDb)
		if !ok {
			return Err[any, any](ErrInvalidInput("db.insertRow: not a Db"))
		}
		m, ok := dbAnyToStringMap(capRow)
		if !ok {
			return Err[any, any](ErrInvalidInput("db.insertRow: row must be a Dict"))
		}
		qTable := safeTable(capTable)
		if qTable == "" {
			return Err[any, any](ErrInvalidInput("db.insertRow: invalid table name"))
		}
		var cols []string
		var vals []any
		for k, v := range m {
			qc := quoteIdent(k)
			if qc == "" {
				return Err[any, any](ErrInvalidInput("db.insertRow: invalid column name: " + k))
			}
			cols = append(cols, qc)
			vals = append(vals, v)
		}
		q := fmt.Sprintf("INSERT INTO %s (%s) VALUES (%s)",
			qTable, strings.Join(cols, ","), d.placeholders(len(cols)))
		if d.driver == "pgx" {
			// Postgres doesn't support LastInsertId — use RETURNING id
			q += " RETURNING id"
			var id int64
			if err := d.executor().QueryRow(q, vals...).Scan(&id); err != nil {
				return Err[any, any](ErrIo("db.insertRow: " + err.Error()))
			}
			return Ok[any, any](int(id))
		}
		res, err := d.executor().Exec(q, vals...)
		if err != nil {
			return Err[any, any](ErrIo("db.insertRow: " + err.Error()))
		}
		id, _ := res.LastInsertId()
		return Ok[any, any](int(id))
	}
}

// dbBindId normalises a by-id key for parameter binding.
//
// The Std.Db by-id signatures (`getById` / `updateById` / `deleteById`) take
// the id as a `String` on purpose — a large integer id or an OAuth subject
// both key exactly that way, and an Int id passed as a String avoids the JWT
// float64 precision floor at 2^53 (same rationale as `Auth.revokeUser`). But
// an INTEGER primary key must be bound as an integer on PostgreSQL, whose
// `integer = text` comparison has no implicit cast and would error. So a
// string that is a base-10 integer binds as `int64`; anything else — an
// already-numeric id (Go-side callers like `Auth.setRole` pass an `int`), or a
// genuinely non-numeric text key — binds unchanged. `AsInt` is wrong here: it
// panics on the String the signature mandates (rt.AsInt: expected numeric
// value, got string), which is the defect this replaced.
func dbBindId(id any) any {
	if s, ok := id.(string); ok {
		if n, err := strconv.ParseInt(strings.TrimSpace(s), 10, 64); err == nil {
			return n
		}
		return s
	}
	return id
}

// Db.getById : Db -> String -> String -> Task Error (Maybe (Dict String String))
// Task-shaped; thunk wraps the SELECT + the inner Db_query forcing. Returns
// `Nothing` when the row is absent (NOT an Err) and `Just row` when present,
// matching the declared Sky signature — a bare Dict / ErrNotFound was the
// pre-fix shape and does not match the type the caller pattern-matches on.
func Db_getById(db any, table any, id any) any {
	capDb, capTable, capId := db, table, id
	return func() any {
		d, ok := capDb.(*SkyDb)
		if !ok {
			return Err[any, any](ErrInvalidInput("db.getById: not a Db"))
		}
		qTable := safeTable(capTable)
		if qTable == "" {
			return Err[any, any](ErrInvalidInput("db.getById: invalid table name"))
		}
		q := fmt.Sprintf("SELECT * FROM %s WHERE id = %s LIMIT 1", qTable, d.placeholder(1))
		result := AnyTaskRun(Db_query(capDb, q, []any{dbBindId(capId)}))
		r, ok := result.(SkyResult[any, any])
		if !ok || r.Tag != 0 {
			return result
		}
		rows := AsList(r.OkValue)
		if len(rows) == 0 {
			return Ok[any, any](Nothing[any]())
		}
		return Ok[any, any](Just[any](rows[0]))
	}
}

// Db.updateById : Db -> String -> String -> Dict String String -> Task Error Int
// Task-shaped; thunk defers the UPDATE to the Cmd.perform boundary. The id is
// bound via dbBindId (a String — see that helper), not AsInt, which panicked on
// the String the signature mandates.
func Db_updateById(db any, table any, id any, row any) any {
	capDb, capTable, capId, capRow := db, table, id, row
	return func() any {
		if r := ssrSuppressedWrite("db.updateById"); r != nil {
			return r
		}
		d, ok := capDb.(*SkyDb)
		if !ok {
			return Err[any, any](ErrInvalidInput("db.updateById: not a Db"))
		}
		m, ok := dbAnyToStringMap(capRow)
		if !ok {
			return Err[any, any](ErrInvalidInput("db.updateById: row must be a Dict"))
		}
		qTable := safeTable(capTable)
		if qTable == "" {
			return Err[any, any](ErrInvalidInput("db.updateById: invalid table name"))
		}
		// An empty Dict has nothing to write. Refuse it here, before any
		// SQL, instead of sending "UPDATE t SET  WHERE ..." and passing the
		// driver's syntax error on as an Io error.
		if len(m) == 0 {
			return Err[any, any](ErrInvalidInput("db.updateById: the fields Dict is empty, so there is nothing to update"))
		}
		var sets []string
		var vals []any
		i := 1
		for k, v := range m {
			qc := quoteIdent(k)
			if qc == "" {
				return Err[any, any](ErrInvalidInput("db.updateById: invalid column name: " + k))
			}
			sets = append(sets, qc+" = "+d.placeholder(i))
			vals = append(vals, v)
			i++
		}
		vals = append(vals, dbBindId(capId))
		q := fmt.Sprintf("UPDATE %s SET %s WHERE id = %s", qTable, strings.Join(sets, ","), d.placeholder(i))
		res, err := d.executor().Exec(q, vals...)
		if err != nil {
			return Err[any, any](ErrIo("db.updateById: " + err.Error()))
		}
		n, _ := res.RowsAffected()
		return Ok[any, any](int(n))
	}
}

// Db.deleteById : Db -> String -> String -> Task Error Int
// Task-shaped; thunk defers the DELETE to the Cmd.perform boundary. The id is
// bound via dbBindId (a String — see that helper), not AsInt, which panicked on
// the String the signature mandates.
func Db_deleteById(db any, table any, id any) any {
	capDb, capTable, capId := db, table, id
	return func() any {
		if r := ssrSuppressedWrite("db.deleteById"); r != nil {
			return r
		}
		d, ok := capDb.(*SkyDb)
		if !ok {
			return Err[any, any](ErrInvalidInput("db.deleteById: not a Db"))
		}
		qTable := safeTable(capTable)
		if qTable == "" {
			return Err[any, any](ErrInvalidInput("db.deleteById: invalid table name"))
		}
		q := fmt.Sprintf("DELETE FROM %s WHERE id = %s", qTable, d.placeholder(1))
		res, err := d.executor().Exec(q, dbBindId(capId))
		if err != nil {
			return Err[any, any](ErrIo("db.deleteById: " + err.Error()))
		}
		n, _ := res.RowsAffected()
		return Ok[any, any](int(n))
	}
}

// Db.findWhere — audit P1-3: renamed to Db_unsafeFindWhere at the Sky
// level. The old name remains as a thin alias for compiled binaries
// in sky-out/* dirs that haven't been regenerated yet. All new code
// must use Db.findOneByField / Db.findManyByField / Db.findByConditions
// (parameterised, table + column names validated) or explicit
// Db.unsafeFindWhere with an injection-risk comment.
func Db_findWhere(db any, table any, whereClause any, args any) any {
	return Db_unsafeFindWhere(db, table, whereClause, args)
}

// Db.unsafeFindWhere : Db -> String -> String -> List any -> Result Error (List Row)
// Raw-SQL WHERE clause. Table is validated and quoted; arguments go
// through parameter placeholders; the WHERE clause text itself is
// NOT escaped. NEVER build the clause from untrusted input. Use
// Db.findOneByField / Db.findManyByField / Db.findByConditions when
// the predicate is a field/value comparison — those are parameterised
// end-to-end and safe with any input.
func Db_unsafeFindWhere(db any, table any, whereClause any, args any) any {
	qTable := safeTable(table)
	if qTable == "" {
		return Err[any, any](ErrInvalidInput("db.unsafeFindWhere: invalid table name"))
	}
	q := fmt.Sprintf("SELECT * FROM %s WHERE %v", qTable, stackShallow(whereClause))
	return Db_query(db, q, args)
}

// Db.findOneByField : Db -> String -> String -> any -> Task Error (Maybe Row)
// Returns the first row where `field = value`. Table and column names
// go through safeTable / quoteIdent — unsafe characters reject; the
// value is always bound as a SQL parameter. Audit P1-3.
// Task-shaped per the Task-everywhere doctrine; thunk wraps the
// SELECT + the inner Db_query forcing.
func Db_findOneByField(db any, table any, field any, value any) any {
	capDb, capTable, capField, capValue := db, table, field, value
	return func() any {
		d, ok := capDb.(*SkyDb)
		if !ok {
			return Err[any, any](ErrInvalidInput("db.findOneByField: not a Db"))
		}
		qTable := safeTable(capTable)
		if qTable == "" {
			return Err[any, any](ErrInvalidInput("db.findOneByField: invalid table name"))
		}
		qField := quoteIdent(fmt.Sprintf("%v", stackShallow(capField)))
		if qField == "" {
			return Err[any, any](ErrInvalidInput("db.findOneByField: invalid column name"))
		}
		q := fmt.Sprintf("SELECT * FROM %s WHERE %s = %s LIMIT 1", qTable, qField, d.placeholder(1))
		res := AnyTaskRun(Db_query(capDb, q, []any{capValue}))
		sr, ok := res.(SkyResult[any, any])
		if !ok || sr.Tag != 0 {
			return res
		}
		rows, ok := sr.OkValue.([]any)
		if !ok {
			return Err[any, any](ErrIo("db.findOneByField: unexpected result shape"))
		}
		if len(rows) == 0 {
			return Ok[any, any](Nothing[any]())
		}
		return Ok[any, any](Just[any](rows[0]))
	}
}

// Db.findManyByField : Db -> String -> String -> any -> Result Error (List Row)
// Returns all rows where `field = value`. Same safety properties as
// findOneByField — identifiers validated, value bound as a parameter.
func Db_findManyByField(db any, table any, field any, value any) any {
	d, ok := db.(*SkyDb)
	if !ok {
		return Err[any, any](ErrInvalidInput("db.findManyByField: not a Db"))
	}
	qTable := safeTable(table)
	if qTable == "" {
		return Err[any, any](ErrInvalidInput("db.findManyByField: invalid table name"))
	}
	qField := quoteIdent(fmt.Sprintf("%v", stackShallow(field)))
	if qField == "" {
		return Err[any, any](ErrInvalidInput("db.findManyByField: invalid column name"))
	}
	q := fmt.Sprintf("SELECT * FROM %s WHERE %s = %s", qTable, qField, d.placeholder(1))
	return Db_query(db, q, []any{value})
}

// Db.findByConditions : Db -> String -> Dict String any -> Result Error (List Row)
// Returns all rows matching every column = value in the conditions
// map (AND across entries). Column names validated; all values bound
// as parameters. The condition map's iteration order is Go-random
// but deterministic for any given map, so the emitted SQL is
// consistent across rows — no ordering surprises.
func Db_findByConditions(db any, table any, conditions any) any {
	d, ok := db.(*SkyDb)
	if !ok {
		return Err[any, any](ErrInvalidInput("db.findByConditions: not a Db"))
	}
	qTable := safeTable(table)
	if qTable == "" {
		return Err[any, any](ErrInvalidInput("db.findByConditions: invalid table name"))
	}
	m, ok := dbAnyToStringMap(conditions)
	if !ok {
		return Err[any, any](ErrInvalidInput("db.findByConditions: conditions must be a Dict String any"))
	}
	if len(m) == 0 {
		q := fmt.Sprintf("SELECT * FROM %s", qTable)
		return Db_query(db, q, []any{})
	}
	clauses := make([]string, 0, len(m))
	args := make([]any, 0, len(m))
	i := 1
	for col, val := range m {
		qc := quoteIdent(col)
		if qc == "" {
			return Err[any, any](ErrInvalidInput("db.findByConditions: invalid column name: " + col))
		}
		clauses = append(clauses, fmt.Sprintf("%s = %s", qc, d.placeholder(i)))
		args = append(args, val)
		i++
	}
	q := fmt.Sprintf("SELECT * FROM %s WHERE %s", qTable, strings.Join(clauses, " AND "))
	return Db_query(db, q, args)
}

// Db.withTransaction : Db -> (Db -> Task Error a) -> Task Error a
// Task-shaped per the Task-everywhere doctrine. The body callback
// is now Task-typed (was Result-typed pre-migration); we force its
// thunk inside the outer thunk via AnyTaskRun, then commit on Ok or
// roll back on Err.
func Db_withTransaction(db any, body any) any {
	capDb, capBody := db, body
	return func() any {
		return WithDbSpan(dbSystemOf(capDb), "transaction", "BEGIN",
			func() any { return dbWithTransactionBody(capDb, capBody) })
	}
}

func dbWithTransactionBody(capDb, capBody any) any {
	d, ok := capDb.(*SkyDb)
	if !ok {
		return Err[any, any](ErrInvalidInput("db.withTransaction: not a Db"))
	}
	// One attempt unless a retry budget was opted into. `Retries` is 0
	// by default, so this loop runs exactly once and behaves identically
	// to the pre-v0.20.3 single-shot code. See resolveDbTxConfig in
	// db_pool.go for the replayability requirement retries impose on the
	// body — the runtime cannot verify it, so it is off unless asked for.
	attempts := d.txCfg.Retries + 1
	var result any
	for attempt := 0; attempt < attempts; attempt++ {
		var retryable bool
		result, retryable = dbTransactionAttempt(d, capBody)
		if !retryable || attempt == attempts-1 {
			return result
		}
		time.Sleep(dbTxRetryBackoff(attempt))
	}
	return result
}

// dbTransactionAttempt runs the body once inside one BEGIN…COMMIT.
// Returns the body's result and whether the failure was a PostgreSQL
// transaction conflict (40001 / 40P01) that a replayable body may retry.
func dbTransactionAttempt(d *SkyDb, capBody any) (any, bool) {
	// BeginTx with the resolved options. d.txCfg.Opts is nil unless
	// isolation was explicitly requested, and a nil *sql.TxOptions makes
	// BeginTx equivalent to the Begin() this replaced — the default
	// isolation level is unchanged.
	tx, err := d.conn.BeginTx(context.Background(), d.txCfg.Opts)
	if err != nil {
		return Err[any, any](ErrFfi("tx begin: " + err.Error())), false
	}
	// Hand the body a tx-SCOPED Db: same pool + name + driver, but with
	// `tx` set so its exec/query/execRaw run on THIS transaction, not the
	// pool. This is the fix for the historical "the body wrote outside the
	// tx" defect — a rollback now actually rolls back the body's writes.
	txDb := &SkyDb{conn: d.conn, name: d.name, driver: d.driver, tx: tx}
	if d.txCfg.Retries > 0 {
		txDb.txRetryFlag = &atomic.Bool{}
	}
	// Apply the body via sky_call — compiled Sky closures are adapter-
	// wrapped values, NOT plain `func(any) any`, so a raw type assertion
	// always failed ("body is not a function"). sky_call is the same
	// adapter-aware apply List.map / Task.andThen use. A panic inside the
	// body (e.g. a bad Coerce) must roll back too, so we recover.
	var result any
	panicked := false
	var loud any
	func() {
		defer func() {
			if r := recover(); r != nil {
				panicked = true
				if isLoudByDesignPanic(r) {
					loud = r
				}
				result = Err[any, any](ErrUnexpected(fmt.Sprintf("withTransaction: body panicked: %v", stackShallow(r))))
			}
		}()
		result = AnyTaskRun(sky_call(capBody, txDb))
	}()
	// Commit only on a clean Ok. Roll back on panic, on an Err result, or
	// on a non-Result body (there's no success signal to trust).
	sr, isResult := result.(SkyResult[any, any])
	if panicked || !isResult || sr.Tag != 0 {
		tx.Rollback()
		// The body may have read a column type its own schema change made:
		// forget what it read (db_sqlite_legacy.go).
		dbColumnCacheReset(d.conn)
		// A classified loud panic (NumericOverflow, DivisionByZero, …) rolls
		// back and then goes on to the panic net (a 500, or exit 1): it is
		// never an `Err` (see isLoudByDesignPanic).
		if loud != nil {
			panic(loud)
		}
		// A panic is never retried: it is a defect in the body, not a
		// conflict, and replaying it just panics again.
		return result, !panicked && txDb.sawRetryableTxError()
	}
	if err := tx.Commit(); err != nil {
		// PostgreSQL reports a serialization failure the statements did
		// not hit (the read-only anomaly, and any conflict detected at
		// commit time) here rather than at the statement.
		return Err[any, any](ErrFfi("tx commit: " + err.Error())), dbIsRetryableTxError(err)
	}
	return result, false
}

// sawRetryableTxError reports whether a statement on this tx-scoped
// handle failed with a retryable SQLSTATE. Always false when no retry
// budget is configured — the flag is only installed then.
func (d *SkyDb) sawRetryableTxError() bool {
	return d.txRetryFlag != nil && d.txRetryFlag.Load()
}

// Db_migrateApply — kernel behind Std.Db.migrate.
//
// Applies pending schema migrations. `pairsA` is a Sky
// List (name, sql); each migration whose name is not yet recorded
// in `_sky_migrations` runs in its OWN transaction and is then
// recorded with a checksum of its SQL. Already-applied migrations
// are checksum-verified — a migration whose text changed after it
// was applied aborts loudly rather than silently diverging.
// Forward-only: there are no down migrations.
//
// Returns Ok (List String) — the names applied this run (empty
// when the schema was already up to date).
//
// DB-ops mode: when the SKY_DB_OP env var is set, migrate doubles as
// the entry point for `sky db status` / `sky db migrate` — it prints
// a human report and exits the process instead of returning, so the
// surrounding app never starts serving.
//
//	SKY_DB_OP=status   print applied / pending / drifted, exit 0
//	SKY_DB_OP=migrate  apply pending, print summary, exit 0 (1 on error)
//	unset              normal Task behaviour (apply, return Ok/Err)
//
// Tenant-gate bypass (by design): Db_migrateApply INTENTIONALLY
// runs UNSCOPED — it does NOT route through the v0.16.6
// HubStoreReaderWithTenant tenant-prefix WHERE gate. Schema
// changes (CREATE TABLE / ALTER TABLE / index DDL) are GLOBAL by
// design: they alter the shared physical schema all tenants read
// from, so they cannot be scoped to one tenant prefix.
//
// Operational contract:
//
//   - Only call Std.Db.migrate from a SINGLE deployment-time entry
//     point (server startup main / one-shot `sky db migrate` CLI).
//   - NEVER call from a per-tenant runtime path (request handler,
//     Sky.Live update, scheduled per-tenant fan-out job).
//   - The tenant-prefix gate stays enforced for every other Db.*
//     kernel (exec / query / queryDecode / findOneByField /
//     findManyByField / findByConditions / unsafeFindWhere) —
//     only this one kernel is exempt.
func Db_migrateApply(dbA, pairsA any) any {
	pairs := asList(pairsA)
	return dbMigrateTask(dbA, func(*SkyDb) ([]migEntry, error) {
		entries := make([]migEntry, 0, len(pairs))
		for _, p := range pairs {
			entries = append(entries, migEntry{name: AsString(tupleFirst(p)), sql: AsString(tupleSecond(p))})
		}
		return entries, nil
	})
}

// dbMigrateTask is the Task shared by Db_migrateApply (hand-written SQL) and
// Db_migrateOps (op files): it reads the DB-ops mode, builds the entries for
// the connection and runs dbMigrateCore.
func dbMigrateTask(dbA any, build func(*SkyDb) ([]migEntry, error)) any {
	return func() any {
		return WithDbSpan(dbSystemOf(dbA), "migrate", "schema migration", func() any {
			StackGuard()
			op := strings.ToLower(strings.TrimSpace(skyGetenv("DB_OP")))

			// fail routes an error value: in `migrate` ops mode it
			// prints to stderr and exits non-zero; otherwise it is
			// returned as a Task Err for the caller to handle.
			fail := func(msg string, e any) any {
				if op == "migrate" {
					fmt.Fprintln(os.Stderr, "db: "+msg)
					ExitProcess(1)
				}
				return e
			}

			d, ok := dbA.(*SkyDb)
			if !ok {
				return fail("not a Db handle", Err[any, any](ErrInvalidInput("db.migrate: not a Db")))
			}
			entries, err := build(d)
			if err != nil {
				return fail(err.Error(), Err[any, any](ErrInvalidInput("db.migrate: "+err.Error())))
			}
			return dbMigrateCore(d, entries, op, fail)
		})
	}
}

// appliedMigration is a row of the _sky_migrations ledger. kind is "ops"
// (checksum = migOpsChecksum of an op file), "sql" (checksum = sha256 of
// hand-written SQL), or "" for a row that v0.28 or earlier wrote (checksum =
// sha256 of the SQL text that v0.28 ran).
type appliedMigration struct {
	checksum  string
	appliedAt string
	kind      string
}

// migLedgerVerdict is how one migration stands against the ledger.
type migLedgerVerdict int

const (
	migPending  migLedgerVerdict = iota
	migVerified                  // applied, checksum matches
	migRestamp                   // applied by v0.28: re-stamp with the ops checksum
	migDrifted                   // applied, then changed: checksum mismatch
)

// migLedgerCheck is the ONE ledger rule, shared by apply and status:
//
//   - a row with kind "ops" or "sql" matches the checksum of its kind, strictly;
//   - a row with no kind (written by v0.28 or earlier) of hand-written SQL
//     matches the sha256 of the SQL text, as before;
//   - a row with no kind of an op file is re-stamped once with the ops
//     checksum. v0.28 took the checksum over the SQL that its renderer gave,
//     and this renderer gives different SQL for some ops, so that checksum
//     cannot be checked again here.
func migLedgerCheck(e migEntry, prev appliedMigration, seen bool) migLedgerVerdict {
	switch {
	case !seen:
		return migPending
	case prev.kind == "":
		if e.isOps() {
			return migRestamp
		}
		if prev.checksum == migSQLChecksum(e.sql) {
			return migVerified
		}
		return migDrifted
	case e.isOps():
		if prev.kind == "ops" && prev.checksum == e.opsSum {
			return migVerified
		}
		return migDrifted
	default:
		if prev.kind == "sql" && prev.checksum == migSQLChecksum(e.sql) {
			return migVerified
		}
		return migDrifted
	}
}

// migEnsureLedger creates `_sky_migrations` if it is absent, and adds the
// `kind` column to a ledger that v0.28 or earlier created. Both steps are
// idempotent, so two processes that migrate at the same time both succeed.
func migEnsureLedger(d *SkyDb) error {
	StackGuard()
	if _, err := d.conn.Exec(
		`CREATE TABLE IF NOT EXISTS _sky_migrations (` +
			`name TEXT PRIMARY KEY, checksum TEXT NOT NULL, applied_at TEXT NOT NULL, kind TEXT)`,
	); err != nil {
		return fmt.Errorf("create _sky_migrations: %v", err)
	}
	hasKind := func() bool {
		rows, err := d.conn.Query(`SELECT kind FROM _sky_migrations WHERE 1 = 0`)
		if err != nil {
			return false
		}
		rows.Close()
		return true
	}
	if hasKind() {
		return nil
	}
	alter := `ALTER TABLE _sky_migrations ADD COLUMN kind TEXT`
	if d.driver == "pgx" {
		alter = `ALTER TABLE _sky_migrations ADD COLUMN IF NOT EXISTS kind TEXT`
	}
	if _, err := d.conn.Exec(alter); err != nil && !hasKind() {
		return fmt.Errorf("add _sky_migrations.kind: %v", err)
	}
	return nil
}

// dbMigrateCore applies migrations through the `_sky_migrations` ledger: each
// pending migration in its own transaction, an applied one checked by
// migLedgerCheck and skipped. `op` is the DB-ops mode (`status`, `migrate`,
// or "" for an ordinary call); `fail` routes an error the way the caller
// wants it. Db.migrate passes the ops mode it read, so `sky db migrate` exits
// after the app's own list. A stdlib module that owns tables (Std.Ai, through
// Ai_migrate) passes "" and a fail that returns the error, so its migrations
// land in the same ledger and never end the process.
func dbMigrateCore(d *SkyDb, entries []migEntry, op string, fail func(msg string, e any) any) any {
	// status writes nothing (v0.29.2): it neither creates the ledger nor
	// adds its `kind` column, it reads what is there.
	if op == "status" {
		applied := map[string]appliedMigration{}
		if dbTableExists(d, "_sky_migrations") {
			rows, err := d.conn.Query(`SELECT name, checksum, applied_at, kind FROM _sky_migrations`)
			withKind := err == nil
			if !withKind {
				rows, err = d.conn.Query(`SELECT name, checksum, applied_at FROM _sky_migrations`)
			}
			if err != nil {
				return fail("read _sky_migrations: "+err.Error(),
					Err[any, any](ErrIo("db.migrate: read _sky_migrations: "+err.Error())))
			}
			for rows.Next() {
				var n, c, at string
				var kind sql.NullString
				var scanErr error
				if withKind {
					scanErr = rows.Scan(&n, &c, &at, &kind)
				} else {
					scanErr = rows.Scan(&n, &c, &at)
				}
				if scanErr != nil {
					rows.Close()
					return fail("scan _sky_migrations: "+scanErr.Error(),
						Err[any, any](ErrIo("db.migrate: scan _sky_migrations: "+scanErr.Error())))
				}
				applied[n] = appliedMigration{checksum: c, appliedAt: at, kind: kind.String}
			}
			rows.Close()
		}
		dbPrintMigrationStatus(applied, entries)
		ExitProcess(0)
	}
	if err := migEnsureLedger(d); err != nil {
		return fail(err.Error(), Err[any, any](ErrIo("db.migrate: "+err.Error())))
	}
	// Existing applied migrations: name → {checksum, applied_at, kind}.
	applied := map[string]appliedMigration{}
	rows, err := d.conn.Query(`SELECT name, checksum, applied_at, kind FROM _sky_migrations`)
	if err != nil {
		return fail("read _sky_migrations: "+err.Error(),
			Err[any, any](ErrIo("db.migrate: read _sky_migrations: "+err.Error())))
	}
	for rows.Next() {
		var n, c, at string
		var kind sql.NullString
		if err := rows.Scan(&n, &c, &at, &kind); err != nil {
			rows.Close()
			return fail("scan _sky_migrations: "+err.Error(),
				Err[any, any](ErrIo("db.migrate: scan _sky_migrations: "+err.Error())))
		}
		applied[n] = appliedMigration{checksum: c, appliedAt: at, kind: kind.String}
	}
	rows.Close()

	out := []any{}
	for _, e := range entries {
		name := e.name
		prev, seen := applied[name]
		switch migLedgerCheck(e, prev, seen) {
		case migVerified:
			continue // already up to date
		case migDrifted:
			return fail("migration '"+name+"' changed after it was applied — checksum mismatch",
				Err[any, any](ErrUnexpected(
					"db.migrate: migration '"+name+
						"' changed after it was applied — checksum mismatch")))
		case migRestamp:
			if _, err := d.conn.Exec(
				"UPDATE _sky_migrations SET checksum = "+d.placeholder(1)+", kind = 'ops' WHERE name = "+ // #nosec G202 -- only dialect placeholders and fixed identifiers are formatted; values are bound parameters
					d.placeholder(2)+" AND kind IS NULL",
				e.opsSum, name,
			); err != nil {
				return fail("re-stamp '"+name+"': "+err.Error(),
					Err[any, any](ErrIo("db.migrate: re-stamp '"+name+"': "+err.Error())))
			}
			rtInfo("db.migrate: migration '" + name + "' re-stamped from the v0.28 checksum to its ops checksum")
			continue
		}
		// Pending. Each migration in its own transaction: a failure rolls
		// back only that migration; earlier ones stay applied, so re-running
		// resumes from the failure.
		sum, kind := migSQLChecksum(e.sql), "sql"
		run := e.sql
		applyAt := time.Now().UTC()
		if e.isOps() {
			// The SQLite `defaultNow` token of an op file is swapped for the
			// apply time here. The ledger keeps the ops checksum, so the
			// stamp never changes it. Hand-written SQL runs as given.
			sum, kind, run = e.opsSum, "ops", migApplyTextAt(e.sql, applyAt)
		}
		tx, err := d.conn.Begin()
		if err != nil {
			return fail("begin: "+err.Error(), Err[any, any](ErrIo("db.migrate: begin: "+err.Error())))
		}
		if err := migExecuteEntry(tx, d.driver, e, run, applyAt); err != nil {
			tx.Rollback()
			// A required unique column that an op file adds to a table
			// with rows fails on its unique index, and a required column
			// with no zero value fails on its NOT NULL: name the table,
			// the column and the fix instead of the raw database error.
			if e.isOps() {
				hint := migRequiredUniqueHint(d, e.sql, err)
				if hint == "" {
					hint = migRequiredNoZeroHint(d, e.sql, err)
				}
				if hint != "" {
					return fail("migration '"+name+"': "+hint,
						Err[any, any](ErrInvalidInput("db.migrate: migration '"+name+"': "+hint)))
				}
			}
			return fail("migration '"+name+"': "+err.Error(),
				Err[any, any](ErrIo("db.migrate: migration '"+name+"': "+err.Error())))
		}
		// A partial index that compares a v0.28 TEXT column with a number
		// or TRUE / FALSE is refused, and the migration rolls back. The
		// check reads the schema inside the transaction, after the whole
		// file ran, so a file that converts the column first passes.
		if d.driver != "pgx" {
			for _, op := range e.partial {
				if err := sqliteIndexPredicateLegacyErr(tx, op.Table, op.Name, op.Where); err != nil {
					tx.Rollback()
					dbColumnCacheReset(d.conn)
					msg := "migration '" + name + "': " + err.Error()
					if _, refused := err.(sqliteLegacyIndexError); refused {
						return fail(msg, Err[any, any](ErrInvalidInput("db.migrate: "+msg)))
					}
					return fail(msg, Err[any, any](ErrIo("db.migrate: "+msg)))
				}
			}
		}
		if _, err := tx.Exec(
			"INSERT INTO _sky_migrations (name, checksum, applied_at, kind) VALUES ("+ // #nosec G202 -- only dialect placeholders and fixed identifiers are formatted; values are bound parameters
				d.placeholder(1)+", "+d.placeholder(2)+", "+d.placeholder(3)+", "+d.placeholder(4)+")",
			name, sum, time.Now().UTC().Format(time.RFC3339), kind,
		); err != nil {
			tx.Rollback()
			return fail("record '"+name+"': "+err.Error(),
				Err[any, any](ErrIo("db.migrate: record '"+name+"': "+err.Error())))
		}
		if err := tx.Commit(); err != nil {
			return fail("commit '"+name+"': "+err.Error(),
				Err[any, any](ErrIo("db.migrate: commit '"+name+"': "+err.Error())))
		}
		dbColumnCacheReset(d.conn)
		out = append(out, name)
	}

	if op == "migrate" {
		if len(out) == 0 {
			fmt.Println("db: schema already up to date — 0 migrations applied")
		} else {
			names := make([]string, len(out))
			for i, n := range out {
				names[i] = AsString(n)
			}
			fmt.Printf("db: applied %d migration(s): %s\n", len(out), strings.Join(names, ", "))
		}
		ExitProcess(0)
	}
	return Ok[any, any](out)
}

// dbPrintMigrationStatus renders the `sky db status` report: every
// migration in the app's list tagged applied / pending / drifted, by the
// same rule as apply (migLedgerCheck).
func dbPrintMigrationStatus(applied map[string]appliedMigration, entries []migEntry) {
	appliedN, pendingN, driftN := 0, 0, 0
	type line struct{ mark, name, detail string }
	lines := make([]line, 0, len(entries))
	for _, e := range entries {
		rec, seen := applied[e.name]
		switch migLedgerCheck(e, rec, seen) {
		case migDrifted:
			driftN++
			lines = append(lines, line{"✗", e.name, "DRIFT — changed since applied " + rec.appliedAt})
		case migVerified:
			appliedN++
			lines = append(lines, line{"✓", e.name, "applied " + rec.appliedAt})
		case migRestamp:
			appliedN++
			lines = append(lines, line{"✓", e.name, "applied " + rec.appliedAt +
				" (v0.28 checksum, re-stamped on the next migrate)"})
		default:
			pendingN++
			lines = append(lines, line{"•", e.name, "pending"})
		}
	}
	fmt.Printf("db: %d migration(s) — %d applied, %d pending", len(entries), appliedN, pendingN)
	if driftN > 0 {
		fmt.Printf(", %d DRIFTED", driftN)
	}
	fmt.Print("\n\n")
	width := 0
	for _, l := range lines {
		if len(l.name) > width {
			width = len(l.name)
		}
	}
	for _, l := range lines {
		fmt.Printf("  %s  %-*s  %s\n", l.mark, width, l.name, l.detail)
	}
	if len(lines) == 0 {
		fmt.Println("  (no migrations declared)")
	}
	if driftN > 0 {
		fmt.Fprintln(os.Stderr,
			"\ndb: drift detected — an applied migration was edited. "+
				"Restore its original text, or ship a new compensating migration.")
		ExitProcess(1)
	}
}

// sqlValueAsRowString renders one column of a `Dict String String` row.
// A SQL NULL (nil, or the Nothing normaliseSqlValue makes of it) is "".
func sqlValueAsRowString(v any) string {
	StackGuard()
	switch x := v.(type) {
	case nil:
		return ""
	case string:
		return x
	case []byte:
		return string(x)
	case SkyMaybe[any]:
		if x.Tag != 0 {
			return ""
		}
		return sqlValueAsRowString(x.JustValue)
	case time.Time:
		// dbScanRowDicts already renders a scanned time column. This
		// keeps any other time value off the host-zone time.String().
		return dbTimeText(x, "")
	default:
		return fmt.Sprintf("%v", stackShallow(v))
	}
}

// normaliseSqlValue unwraps driver values like []byte → string, etc.
func normaliseSqlValue(v any) any {
	switch x := v.(type) {
	case []byte:
		return string(x)
	case int64:
		return int(x)
	case nil:
		return Nothing[any]()
	default:
		return v
	}
}

// ═══════════════════════════════════════════════════════════
// Std.Auth — bcrypt password hashing + JWT tokens
// ═══════════════════════════════════════════════════════════

// ─── Password hashing ──────────────────────────────────────
//
// New hashes are Argon2id (RFC 9106), the OWASP-recommended password KDF:
// memory-hard, so a GPU or ASIC farm gains far less over a server than it does
// against bcrypt. The stored form is the PHC string
//
//	$argon2id$v=19$m=19456,t=2,p=1$<salt>$<key>
//
// (unpadded standard base64, 16-byte random salt, 32-byte key). The defaults
// are the OWASP minimum: 19 MiB, 2 passes, 1 lane. Auth.hashPasswordWith
// raises them; nothing lowers them.
//
// Verification accepts Argon2id AND bcrypt by prefix, forever: every hash a
// Sky app stored before v0.33.0 is bcrypt. Auth.login re-hashes a bcrypt hash
// (or an Argon2id hash below the current defaults) with the current
// parameters on the next successful sign-in (needsRehash).
//
// Memory: one Argon2id hash holds m KiB while it runs. argon2Gate caps the
// memory all concurrent hashes may hold at argon2MemoryBudgetKiB (128 MiB,
// six default hashes at once) and at one default hash per CPU (v0.35.7); a
// login burst waits rather than exhausting the host. A hash bigger than the
// whole budget runs alone. When the last hash of a burst finishes, the
// freed memory goes back to the OS (auth_argon2_release.go).

const (
	argon2DefaultMemoryKiB = 19 * 1024
	argon2DefaultTime      = 2
	argon2DefaultThreads   = 1
	argon2SaltLen          = 16
	argon2KeyLen           = 32
	// Upper bounds, for a hash we make and for a stored hash we verify: a
	// tampered `m=` must not make one verify allocate gigabytes.
	argon2MaxMemoryKiB = 256 * 1024
	argon2MaxTime      = 16
	argon2MaxThreads   = 16
	// argon2MemoryBudgetKiB caps the memory held by concurrent hashes.
	argon2MemoryBudgetKiB = 128 * 1024
	// passwordMaxBytes keeps the bcrypt-era 72-byte ceiling, so a password
	// that registered on one algorithm also verifies on the other.
	passwordMaxBytes = 72
	// bcryptMinCost is the lowest cost hashPasswordCost accepts outside
	// test mode.
	bcryptMinCost = 10
)

type argon2Params struct {
	memoryKiB uint32
	time      uint32
	threads   uint8
}

var argon2Defaults = argon2Params{argon2DefaultMemoryKiB, argon2DefaultTime, argon2DefaultThreads}

// argon2KDF is the KDF seam (tests swap it to observe concurrency).
var argon2KDF = argon2.IDKey

// argon2Gate is a weighted semaphore over KiB.
var argon2Gate = &kibGate{capacity: argon2GateCapacityKiB(runtime.GOMAXPROCS(0))}

// argon2GateCapacityKiB is the memory concurrent hashes may hold: the
// budget, and no more default hashes at once than the process has CPUs to
// run them (an Argon2id hash with one lane is one CPU's work; more at once
// only wait for a CPU while they hold their memory). At least one hash.
func argon2GateCapacityKiB(procs int) int {
	c := procs * argon2DefaultMemoryKiB
	if c > argon2MemoryBudgetKiB {
		c = argon2MemoryBudgetKiB
	}
	if c < argon2DefaultMemoryKiB {
		c = argon2DefaultMemoryKiB
	}
	return c
}

type kibGate struct {
	mu       sync.Mutex
	cond     *sync.Cond
	used     int
	capacity int
}

func (g *kibGate) acquire(kib int) int {
	g.mu.Lock()
	defer g.mu.Unlock()
	if g.cond == nil {
		g.cond = sync.NewCond(&g.mu)
	}
	if kib > g.capacity {
		kib = g.capacity
	}
	for g.used+kib > g.capacity {
		g.cond.Wait()
	}
	g.used += kib
	return kib
}

func (g *kibGate) release(kib int) {
	g.mu.Lock()
	g.used -= kib
	empty := g.used == 0
	g.mu.Unlock()
	g.cond.Broadcast()
	if empty {
		argon2GateEmptied(g)
	}
}

func (g *kibGate) inUse() int {
	g.mu.Lock()
	defer g.mu.Unlock()
	return g.used
}

func argon2Derive(pw, salt []byte, p argon2Params) []byte {
	return argon2DeriveLen(pw, salt, p, argon2KeyLen)
}

func argon2Hash(pw string, p argon2Params) (string, error) {
	salt := make([]byte, argon2SaltLen)
	if _, err := io.ReadFull(cryptorand.Reader, salt); err != nil {
		return "", err
	}
	key := argon2Derive([]byte(pw), salt, p)
	return fmt.Sprintf("$argon2id$v=%d$m=%d,t=%d,p=%d$%s$%s",
		argon2.Version, p.memoryKiB, p.time, p.threads,
		base64.RawStdEncoding.EncodeToString(salt),
		base64.RawStdEncoding.EncodeToString(key)), nil
}

// parseArgon2PHC reads a stored Argon2id PHC string strictly: the exact
// field layout, version 19, parameters inside the bounds, canonical base64.
func parseArgon2PHC(h string) (argon2Params, []byte, []byte, bool) {
	parts := strings.Split(h, "$")
	if len(parts) != 6 || parts[0] != "" || parts[1] != "argon2id" || parts[2] != "v=19" {
		return argon2Params{}, nil, nil, false
	}
	var m, t, p uint64
	fields := strings.Split(parts[3], ",")
	if len(fields) != 3 {
		return argon2Params{}, nil, nil, false
	}
	for i, want := range []string{"m=", "t=", "p="} {
		if !strings.HasPrefix(fields[i], want) {
			return argon2Params{}, nil, nil, false
		}
		v := strings.TrimPrefix(fields[i], want)
		n, err := strconv.ParseUint(v, 10, 32)
		if err != nil || strconv.FormatUint(n, 10) != v {
			return argon2Params{}, nil, nil, false
		}
		switch i {
		case 0:
			m = n
		case 1:
			t = n
		case 2:
			p = n
		}
	}
	if t < 1 || t > argon2MaxTime || p < 1 || p > argon2MaxThreads ||
		m < 8*p || m > argon2MaxMemoryKiB {
		return argon2Params{}, nil, nil, false
	}
	salt, err1 := base64.RawStdEncoding.Strict().DecodeString(parts[4])
	key, err2 := base64.RawStdEncoding.Strict().DecodeString(parts[5])
	if err1 != nil || err2 != nil || len(salt) < 8 || len(key) < 16 || len(key) > 64 {
		return argon2Params{}, nil, nil, false
	}
	return argon2Params{uint32(m), uint32(t), uint8(p)}, salt, key, true
}

func isBcryptHash(h string) bool {
	return strings.HasPrefix(h, "$2a$") || strings.HasPrefix(h, "$2b$") || strings.HasPrefix(h, "$2y$")
}

// verifyPasswordHash checks pw against a stored Argon2id or bcrypt hash.
// needsRehash is true when the hash matched but is not current-default
// Argon2id.
func verifyPasswordHash(pw, hash string) (ok bool, needsRehash bool) {
	switch {
	case strings.HasPrefix(hash, "$argon2id$"):
		p, salt, key, valid := parseArgon2PHC(hash)
		if !valid {
			return false, false
		}
		got := argon2DeriveLen([]byte(pw), salt, p, uint32(len(key)))
		if subtle.ConstantTimeCompare(got, key) != 1 {
			return false, false
		}
		return true, p.memoryKiB < argon2Defaults.memoryKiB || p.time < argon2Defaults.time ||
			len(key) < argon2KeyLen
	case isBcryptHash(hash):
		if bcrypt.CompareHashAndPassword([]byte(hash), []byte(pw)) != nil {
			return false, false
		}
		return true, true
	default:
		return false, false
	}
}

func argon2DeriveLen(pw, salt []byte, p argon2Params, keyLen uint32) []byte {
	StackGuard()
	held := argon2Gate.acquire(int(p.memoryKiB))
	defer argon2Gate.release(held)
	return argon2KDF(pw, salt, p.time, p.memoryKiB, p.threads, keyLen)
}

// authPasswordVerify is the verify seam Auth.login calls (tests count it).
var authPasswordVerify = verifyPasswordHash

// authDummyHash is an Argon2id hash of a password nobody has, verified on the
// unknown-email path so that path costs what a real verify costs.
var authDummyHash = sync.OnceValue(func() string {
	h, err := argon2Hash("sky-auth-dummy-password-never-valid", argon2Defaults)
	if err != nil {
		return "$argon2id$v=19$m=19456,t=2,p=1$c2t5LWR1bW15LXNhbHQ$c2t5LWR1bW15LWtleS1zMzItYnl0ZXMtbG9uZw"
	}
	return h
})

// authTestMode is the test-mode seam for the bcrypt cost floor.
var authTestMode = testModeActive

func checkPasswordLength(where, s string) any {
	if len(s) < 8 {
		return Err[any, any](ErrInvalidInput(where + ": password must be at least 8 characters"))
	}
	if len(s) > passwordMaxBytes {
		return Err[any, any](ErrInvalidInput(where + ": password longer than 72 bytes"))
	}
	return nil
}

// Auth.hashPassword : Secret -> Result Error String
// Argon2id with the default parameters (see above).
func Auth_hashPassword(pw any) any {
	s, errRes := credentialText(pw, "hashPassword")
	if errRes != nil {
		return errRes
	}
	if e := checkPasswordLength("hashPassword", s); e != nil {
		return e
	}
	h, err := argon2Hash(s, argon2Defaults)
	if err != nil {
		return Err[any, any](ErrFfi("hashPassword: " + err.Error()))
	}
	return Ok[any, any](h)
}

// AuthK_hashPasswordWith backs Auth.hashPasswordWith: Argon2id with the
// hasher's parameters. Each must be at least the default and at most the cap.
func AuthK_hashPasswordWith(memoryKiB any, iterations any, parallelism any, pw any) any {
	s, errRes := credentialText(pw, "hashPasswordWith")
	if errRes != nil {
		return errRes
	}
	m, t, p := AsInt(memoryKiB), AsInt(iterations), AsInt(parallelism)
	switch {
	case m < argon2DefaultMemoryKiB || m > argon2MaxMemoryKiB:
		return Err[any, any](ErrInvalidInput(fmt.Sprintf(
			"hashPasswordWith: memory must be %d to %d KiB, got %d (parameters may only go up from the defaults)",
			argon2DefaultMemoryKiB, argon2MaxMemoryKiB, m)))
	case t < argon2DefaultTime || t > argon2MaxTime:
		return Err[any, any](ErrInvalidInput(fmt.Sprintf(
			"hashPasswordWith: iterations must be %d to %d, got %d (parameters may only go up from the defaults)",
			argon2DefaultTime, argon2MaxTime, t)))
	case p < argon2DefaultThreads || p > argon2MaxThreads || m < 8*p:
		return Err[any, any](ErrInvalidInput(fmt.Sprintf(
			"hashPasswordWith: parallelism must be %d to %d, got %d",
			argon2DefaultThreads, argon2MaxThreads, p)))
	}
	if e := checkPasswordLength("hashPasswordWith", s); e != nil {
		return e
	}
	h, err := argon2Hash(s, argon2Params{uint32(m), uint32(t), uint8(p)})
	if err != nil {
		return Err[any, any](ErrFfi("hashPasswordWith: " + err.Error()))
	}
	return Ok[any, any](h)
}

// Auth.hashPasswordCost : Secret -> Int -> Result Error String
// bcrypt at an explicit cost. A cost below 10 is refused outside test mode
// (a test suite may use 4 for speed).
func Auth_hashPasswordCost(pw any, cost any) any {
	StackGuard()
	s, errRes := credentialText(pw, "hashPassword")
	if errRes != nil {
		return errRes
	}
	c := AsInt(cost)
	if c < bcryptMinCost && !authTestMode() {
		return Err[any, any](ErrInvalidInput(fmt.Sprintf(
			"hashPasswordCost: bcrypt cost %d is below the minimum %d (lower costs are allowed in test mode only)",
			c, bcryptMinCost)))
	}
	if c < bcrypt.MinCost {
		c = bcrypt.MinCost
	}
	if c > bcrypt.MaxCost {
		c = bcrypt.MaxCost
	}
	if e := checkPasswordLength("hashPassword", s); e != nil {
		return e
	}
	hash, err := bcrypt.GenerateFromPassword([]byte(s), c)
	if err != nil {
		return Err[any, any](ErrFfi("hashPassword: " + err.Error()))
	}
	return Ok[any, any](string(hash))
}

// Auth.passwordStrength : Secret -> Result Error String
// Enforces a safe baseline: ≥8 chars, ≤72 bytes, at least one letter + one digit.
// Returns Ok () if strong enough, Err describing what's missing otherwise.
func Auth_passwordStrength(pw any) any {
	s, errRes := credentialText(pw, "passwordStrength")
	if errRes != nil {
		return errRes
	}
	if len(s) < 8 {
		return Err[any, any](ErrInvalidInput("password must be at least 8 characters"))
	}
	if len(s) > 72 {
		return Err[any, any](ErrInvalidInput("password longer than 72 bytes (bcrypt limit)"))
	}
	hasLower := false
	hasUpper := false
	hasDigit := false
	hasSymbol := false
	for _, r := range s {
		switch {
		case r >= '0' && r <= '9':
			hasDigit = true
		case r >= 'a' && r <= 'z':
			hasLower = true
		case r >= 'A' && r <= 'Z':
			hasUpper = true
		default:
			hasSymbol = true
		}
	}
	if !hasLower && !hasUpper {
		return Err[any, any](ErrInvalidInput("password must contain a letter"))
	}
	if !hasDigit {
		return Err[any, any](ErrInvalidInput("password must contain a digit"))
	}
	// Categorical strength for a password that clears the minimum gate above.
	// `passwordStrength : String -> Result Error String` documents a
	// "weak"/"fair"/"strong" category — the kernel previously returned
	// Ok(struct{}{}) (unit), which the typed Result Error String codegen then
	// tried to coerce unit->string and PANICKED on the success path. Score by
	// distinct character classes (lower/upper/digit/symbol) + length.
	classes := 0
	for _, present := range []bool{hasLower, hasUpper, hasDigit, hasSymbol} {
		if present {
			classes++
		}
	}
	n := len(s)
	category := "weak"
	switch {
	case n >= 12 && classes >= 3:
		category = "strong"
	case n >= 10 && classes >= 2:
		category = "fair"
	}
	return Ok[any, any](category)
}

// Auth.verifyPassword : Secret -> String -> Result Error Bool
// (password, hash) — True when the password matches a stored Argon2id or
// bcrypt hash (constant time in the hash comparison).
//
// It returns `Result Error Bool`, as its Sky annotation says (v0.33.0 P14:
// it returned a bare bool, which the call site's ResultCoerceOk wrapped in
// Ok only because that narrowing tolerates a bare value).
func Auth_verifyPassword(pw any, hashed any) any {
	p, notCredential := credentialText(pw, "verifyPassword")
	h, ok2 := hashed.(string)
	if notCredential != nil || !ok2 {
		// Audit P3-4: non-string caller can't have signed this hash;
		// deterministic False is safer than comparing "<nil>" bytes.
		return Ok[any, any](false)
	}
	ok, _ := verifyPasswordHash(p, h)
	return Ok[any, any](ok)
}

// Audit P1-4: Auth secret policy.
//
// Pre-fix, signToken/verifyToken accepted `secret any` and did
// `fmt.Sprintf("%v", secret)` to coerce. That silently stringified
// any value — passing a nil, Maybe, or Dict produced a wrong but
// deterministic secret ("<nil>", "map[...:...]") that signed and
// verified against itself, hiding the bug. Now the secret must be
// a String at the Sky type level and a `string` at the Go runtime
// layer; len < 32 bytes is rejected up front so no caller can sign
// with an insecure key by accident.
//
// authSecretMinBytes is the lower bound. 32 bytes matches HMAC-SHA256's
// block size and is the conservative minimum for JWT HS256 per RFC 7518
// §3.2 ("a key of the same size as the hash output (for HS256, 256
// bits) or larger MUST be used").
const authSecretMinBytes = 32

// coerceAuthSecret enforces the typed-secret invariant. Returns the
// secret bytes on success; an Err SkyResult on any policy violation.
//
// v0.15.12 P5 (Gap A6): the user-visible error message on a non-
// String secret is the fixed `expected String` blurb shared with
// `mustStringTyped`. The actual Go type is logged via
// `logAuthBoundaryLeak` for the server-side audit trail. The
// secret-too-short variant still reports the byte count + minimum
// because that information is intentional security UX (telling
// the operator their secret needs to be larger) and reveals
// nothing about the surrounding Sky binding's runtime shape.
func coerceAuthSecret(v any, callerTag string) ([]byte, any) {
	// The typed surface now passes a Secret (Sky.Core.Secret); a bare string is
	// still accepted during the migration (a not-yet-updated caller). Anything
	// else is a boundary leak — reject it loudly rather than coerce.
	var s string
	switch x := v.(type) {
	case Secret:
		s = x.v
	case string:
		s = x
	default:
		logAuthBoundaryLeak(callerTag, v)
		return nil, Err[any, any](ErrInvalidInput(
			callerTag + ": expected Secret"))
	}
	if len(s) < authSecretMinBytes {
		return nil, Err[any, any](ErrInvalidInput(fmt.Sprintf(
			"%s: secret too short (%d bytes, minimum %d)",
			callerTag, len(s), authSecretMinBytes)))
	}
	return []byte(s), nil
}

// logAuthBoundaryLeak records a structured Log.warn entry whenever an
// Auth kernel sees a non-String argument at runtime. The Go type is
// intentionally captured ONLY here (NOT in the caller-visible error
// message). Ops can grep these entries when triaging — operators get
// the visibility they need without exposing the runtime shape to
// untrusted callers.
//
// The format matches the structured-log `Log.warnWith` shape:
//
//	[WARN] auth.boundary kernel=<tag> goType=<%T> reason=non-string-arg
//
// Lives next to the kernels (not in log.go) so the audit trail can
// never be turned off accidentally — there is no env-var disable
// path. The warning costs one allocation per boundary failure,
// which is negligible against the bcrypt / JWT cost on the happy
// path and the typed-Err return is the immediate next step on the
// unhappy path.
func logAuthBoundaryLeak(callerTag string, v any) {
	fmt.Fprintf(os.Stderr,
		"[WARN] auth.boundary kernel=%s goType=%T reason=non-string-arg\n",
		callerTag, stackShallow(v))
}

// authClaimsToMap normalises the `claims` argument of the Auth sign kernels
// into a plain map[string]any. It accepts BOTH shapes typed codegen can hand
// us: a Dict (map — handled by dbAnyToStringMap, the pre-existing path) AND a
// RECORD literal, which lowers to a Go STRUCT (`{ sub = uid }` →
// `struct{ Sub string }`). Before this, a struct claims value fell through
// dbAnyToStringMap's map-only test and EVERY field was silently dropped — the
// JWT shipped with only exp/iat and no `sub`, which the sliding middleware's
// revocation hook needs to identify the user. Struct field names are mapped
// back to Sky's lowerCamelCase source convention with lowerFirst, so `Sub`
// becomes the `sub` claim. Purely additive: a map claims value takes the
// dbAnyToStringMap path unchanged.
func authClaimsToMap(v any) map[string]any {
	if m, ok := dbAnyToStringMap(v); ok {
		// COPY: dbAnyToStringMap may return the caller's own map, and the sign
		// kernels stamp exp/iat/aexp/w onto the result — never mutate the
		// caller's claims.
		out := make(map[string]any, len(m)+4)
		for k, val := range m {
			out[k] = val
		}
		return out
	}
	rv := reflect.ValueOf(v)
	if rv.Kind() == reflect.Ptr && !rv.IsNil() {
		rv = rv.Elem()
	}
	if rv.Kind() != reflect.Struct {
		return map[string]any{}
	}
	out := make(map[string]any, rv.NumField())
	t := rv.Type()
	for i := 0; i < t.NumField(); i++ {
		f := t.Field(i)
		if f.PkgPath != "" || f.Tag.Get("json") == "-" {
			continue // unexported or explicitly excluded runtime metadata
		}
		out[lowerFirst(f.Name)] = rv.Field(i).Interface()
	}
	return out
}

// Auth.signToken : String -> Dict String any -> Int -> Result Error String
// (secret, claims, expirySeconds)
func Auth_signToken(secret any, claims any, expirySeconds any) any {
	keyBytes, errRes := coerceAuthSecret(secret, "signToken")
	if errRes != nil {
		return errRes
	}
	// Typed codegen represents `Dict String String` as Go
	// map[string]string (and Dict String V as map[string]V); the
	// untyped Dict rep is map[string]any. Use the same normaliser
	// the Db.* kernels already use so callers can pass either shape.
	// Pre-2026-06-10 fix: a bare `claims.(map[string]any)` silently
	// dropped every claim when the caller passed a typed Dict —
	// the JWT shipped with only `exp` / `iat` and downstream
	// claim-based gates (e.g. a private deploy platform's #552 console handshake's
	// `slug` claim) saw empty strings, breaking signature-valid
	// tokens at the application layer.
	m := authClaimsToMap(claims)
	exp := AsInt(expirySeconds)
	m["exp"] = time.Now().Add(time.Duration(exp) * time.Second).Unix()
	m["iat"] = time.Now().Unix()

	return signHS256Claims(keyBytes, m, "signToken")
}

// signHS256Claims is the ONE HMAC-SHA256 JWT signing site shared by
// Auth_signToken and Auth_signSlidingToken (and the sliding-token
// re-issue in auth_sliding.go). It builds the jwt.MapClaims, signs with
// the caller's key bytes, and returns a Sky `Result Error String`.
// `callerTag` prefixes any signing error so the source kernel is legible.
// Factored out so the sliding-token path REUSES the proven JWT emit
// (db_auth.go:1911-1916) rather than re-implementing it.
func signHS256Claims(keyBytes []byte, m map[string]any, callerTag string) any {
	mc := jwt.MapClaims{}
	for k, v := range m {
		mc[k] = v
	}
	token := jwt.NewWithClaims(jwt.SigningMethodHS256, mc)
	signed, err := token.SignedString(keyBytes)
	if err != nil {
		return Err[any, any](ErrFfi(callerTag + ": " + err.Error()))
	}
	return Ok[any, any](signed)
}

// Auth.signSlidingToken : Secret -> a -> { windowSeconds : Int, maxLifetimeSeconds : Int } -> Result Error String
// (secret, claims, { windowSeconds, maxLifetimeSeconds })
//
// Stamps a rolling-session JWT: `iat = now`, `exp = now + windowSeconds`
// (the idle-timeout window the AuthSlidingMiddleware re-issues against),
// `aexp = now + maxLifetimeSeconds` (the ABSOLUTE lifetime cap — immutable,
// carried verbatim through every re-issue), and `w = windowSeconds` as its
// OWN signed claim. `w` is signed rather than derived from `exp - iat` at
// re-issue time because after the token has slid to the cap (`exp = aexp`)
// the `exp - iat` gap SHRINKS below the intended window, which would
// silently tighten the idle timeout near the cap; a standalone `w` claim
// keeps the window constant for the token's whole life.
//
// GATE: `windowSeconds > maxLifetimeSeconds` is rejected HERE, at issue,
// because it would stamp `exp > aexp` on a brand-new token and break the
// `exp <= aexp` invariant the middleware and the cap rely on.
//
// Signs exactly as Auth_signToken (shared signHS256Claims). Returns
// `Result Error String` like signToken. Auth_signToken / Auth_verifyToken
// stay UNTOUCHED (backward-compat).
func Auth_signSlidingToken(secret any, claims any, opts any) any {
	keyBytes, errRes := coerceAuthSecret(secret, "signSlidingToken")
	if errRes != nil {
		return errRes
	}
	window := AsInt(fieldOrNil(opts, "WindowSeconds"))
	maxLife := AsInt(fieldOrNil(opts, "MaxLifetimeSeconds"))
	// GATE: window must not exceed the absolute cap — else exp>aexp at issue.
	if window > maxLife {
		return Err[any, any](ErrInvalidInput(
			"signSlidingToken: windowSeconds (" + strconv.Itoa(window) +
				") must be <= maxLifetimeSeconds (" + strconv.Itoa(maxLife) + ")"))
	}
	m := authClaimsToMap(claims)
	now := time.Now().Unix()
	m["iat"] = now
	m["exp"] = now + int64(window)
	m["aexp"] = now + int64(maxLife)
	m["w"] = int64(window)
	return signHS256Claims(keyBytes, m, "signSlidingToken")
}

// Auth.verifyToken : Secret -> Secret -> Result Error Value (the raw claims map here)
//
// The strict HS256 parser (jwt_strict.go): alg HS256 only, exp required, iat
// not in the future, 30 s leeway. Every refusal is the same PermissionDenied
// text; the parser's reason goes to the server log only.
func Auth_verifyToken(secret any, token any) any {
	return authVerifyTokenChecked(secret, token, jwtStrictChecks{}, "verifyToken")
}

// AuthK_verifyTokenChecked backs Std.Auth.verifyTokenWith: verifyToken plus an
// `aud` and an `iss` check (an empty string skips that check). It answers the
// claims as a Json.Value, as Auth_verifyTokenT does.
//
// The `AuthK_` prefix keeps it off the `Auth` kernel pseudo-module's member
// table: it is reached only through the Sky function in Std/Auth.sky.
func AuthK_verifyTokenChecked(secret any, audience any, issuer any, token any) any {
	aud, _ := audience.(string)
	iss, _ := issuer.(string)
	res := authVerifyTokenChecked(secret, token, jwtStrictChecks{audience: aud, issuer: iss}, "verifyTokenWith")
	r, ok := res.(SkyResult[any, any])
	if !ok || r.Tag != 0 {
		return res
	}
	return Ok[any, any](JsonValue{raw: r.OkValue})
}

func authVerifyTokenChecked(secret any, token any, checks jwtStrictChecks, site string) any {
	keyBytes, errRes := coerceAuthSecret(secret, "verifyToken")
	if errRes != nil {
		return errRes
	}
	// The token is a Secret since v0.33.0 (a Go string from the runtime's own
	// callers). A wrong type gets a fixed text; credentialText logs the type.
	tokStr, errTok := credentialText(token, "verifyToken")
	if errTok != nil {
		return errTok
	}
	claims, err := parseHS256Strict(tokStr, keyBytes, checks)
	if err != nil {
		logTokenRefused(site, err)
		return Err[any, any](ErrPermissionDenied("verifyToken: invalid token"))
	}
	out := map[string]any{}
	for k, v := range claims {
		out[k] = v
	}
	return Ok[any, any](out)
}

// Auth.register : Db -> String -> Secret -> Task Error Int
// Creates a users table if missing, hashes password, inserts user.
// Returns new user id. Task-shaped per the Task-everywhere doctrine
// — wraps the whole "schema + hash + insert" atomic operation in
// a thunk for Cmd.perform / Task.run dispatch.
func Auth_register(db any, email any, password any) any {
	capDb, capEmail, capPw := db, email, password
	return func() any {
		StackGuard()

		return authAudited(capDb, "auth.register", func() any {
			return WithAuthSpan("register", func() any {
				return authRegisterBody(capDb, capEmail, capPw)
			})
		}, func(res any) auditFields {
			_, id, _ := anyResultView(res)
			return auditFields{actor: AsString(capEmail), target: authUserTarget(id), outcome: auditOutcomeOf(res)}
		})
	}
}

// authSchemaReady records the Db handles whose auth tables are in place, so
// the DDL runs once per handle, not on every register and login.
var (
	authSchemaMu    sync.Mutex
	authSchemaReady = map[*sql.DB]bool{}
	// authSchemaRuns counts DDL runs (a test reads it).
	authSchemaRuns atomic.Int64
)

// authEnsureSchema creates the users table, adds users.disabled_at to an
// older table, and creates the sign-in attempts table, once per handle.
func authEnsureSchema(d *SkyDb) error {
	authSchemaMu.Lock()
	defer authSchemaMu.Unlock()
	if authSchemaReady[d.conn] {
		return nil
	}
	authSchemaRuns.Add(1)
	// Portable schema: `SERIAL` / `AUTOINCREMENT` varies by dialect.
	stmts := []string{
		`CREATE TABLE IF NOT EXISTS users (
			id ` + autoIdColumn(d.driver) + `,
			email TEXT UNIQUE NOT NULL,
			password_hash TEXT NOT NULL,
			role TEXT DEFAULT 'user',
			created_at BIGINT NOT NULL,
			disabled_at BIGINT
		)`,
	}
	for _, q := range stmts {
		if _, err := d.conn.Exec(q); err != nil {
			return err
		}
	}
	// Migrate users.disabled_at in idempotently on a pre-feature table.
	if err := ensureUsersDisabledColumn(d); err != nil {
		return err
	}
	for _, q := range []string{
		`CREATE TABLE IF NOT EXISTS sky_auth_attempts (k TEXT NOT NULL, at BIGINT NOT NULL)`,
		`CREATE INDEX IF NOT EXISTS sky_auth_attempts_k_at ON sky_auth_attempts (k, at)`,
		`CREATE INDEX IF NOT EXISTS sky_auth_attempts_at ON sky_auth_attempts (at)`,
	} {
		if _, err := d.conn.Exec(q); err != nil {
			return err
		}
	}
	authSchemaReady[d.conn] = true
	return nil
}

// authEmailTaken is the Conflict message of a register on an email that has
// an account. It names no table, column or SQL.
const authEmailTaken = "an account with this email already exists"

func authRegisterBody(capDb, capEmail, capPw any) any {
	{
		d, ok := capDb.(*SkyDb)
		if !ok {
			return Err[any, any](ErrInvalidInput("auth.register: not a Db"))
		}
		if err := authEnsureSchema(d); err != nil {
			return Err[any, any](ErrFfi("auth.register create: " + err.Error()))
		}
		hashResult := Auth_hashPassword(capPw)
		hr, ok := hashResult.(SkyResult[any, any])
		if !ok || hr.Tag != 0 {
			return hashResult
		}
		q := fmt.Sprintf( // #nosec G201 -- only dialect placeholders and fixed identifiers are formatted; values are bound parameters
			"INSERT INTO users (email, password_hash, created_at) VALUES (%s, %s, %s)",
			d.placeholder(1), d.placeholder(2), d.placeholder(3),
		)
		if d.driver == "pgx" {
			q += " RETURNING id"
			var id int64
			if err := d.conn.QueryRow(q,
				fmt.Sprintf("%v", stackShallow(capEmail)),
				hr.OkValue,
				time.Now().Unix(),
			).Scan(&id); err != nil {
				return Err[any, any](authWriteError("auth.register", err, authEmailTaken))
			}
			return Ok[any, any](int(id))
		}
		res, err := d.conn.Exec(q,
			fmt.Sprintf("%v", stackShallow(capEmail)),
			hr.OkValue,
			time.Now().Unix(),
		)
		if err != nil {
			return Err[any, any](authWriteError("auth.register", err, authEmailTaken))
		}
		id, _ := res.LastInsertId()
		return Ok[any, any](int(id))
	}
}

func autoIdColumn(driver string) string {
	if driver == "pgx" {
		return "SERIAL PRIMARY KEY"
	}
	return "INTEGER PRIMARY KEY AUTOINCREMENT"
}

// ─── Sign-in limits ────────────────────────────────────────
//
// Failed sign-ins are counted in the app's own database (sky_auth_attempts,
// shared by every replica on that database), one row per failure per key,
// under hashed keys so the table holds no address or email in clear:
//
//   - pair   (email, client IP): `attempts` failures per window. Set by
//     Auth.withAttemptLimit; Auth.loginWith only (it needs Auth.fromClient).
//   - ip     (client IP):        20 × attempts, so one address cannot walk
//     through many accounts. Auth.loginWith only.
//   - email  (email):            10 × attempts, a looser ceiling over every
//     address, so a guesser spread over many addresses is slowed while the
//     owner, on an address of their own, still signs in until it is reached.
//
// Plain Auth.login knows no client address, so it applies only the per-email
// ceiling. A success clears the pair's count. Over a limit, login answers a
// PermissionDenied with the domain failure auth/TooManyAttempts (retryable,
// retryAfter = the window) and runs no password check.
//
// Precedence: Auth.withAttemptLimit in code > SKY_AUTH_LOGIN_MAX_ATTEMPTS
// (which may only LOWER the default) > the default (5 per 15 minutes).

const (
	authDefaultAttempts      = 5
	authDefaultWindowSeconds = 15 * 60
	authMaxAttempts          = 1000
	authMaxWindowSeconds     = 24 * 60 * 60
	authIPFactor             = 20
	authEmailFactor          = 10
)

type authLimits struct {
	attempts int
	window   time.Duration
}

// authResolveLimits applies the precedence: a builder value (> 0) wins, else
// the env var may lower the default, else the default.
func authResolveLimits(attempts, windowSeconds int) authLimits {
	n := authDefaultAttempts
	if attempts > 0 {
		n = attempts
		if n > authMaxAttempts {
			n = authMaxAttempts
		}
	} else if v, err := strconv.Atoi(strings.TrimSpace(skyGetenv("AUTH_LOGIN_MAX_ATTEMPTS"))); err == nil && v > 0 && v < n {
		n = v
	}
	w := authDefaultWindowSeconds
	if windowSeconds > 0 {
		w = windowSeconds
		if w > authMaxWindowSeconds {
			w = authMaxWindowSeconds
		}
	}
	return authLimits{attempts: n, window: time.Duration(w) * time.Second}
}

type authAttemptKey struct {
	key   string
	limit int
	pair  bool
}

func authKeyHash(parts ...string) string {
	h := sha256.Sum256([]byte(strings.Join(parts, "\x00")))
	return hex.EncodeToString(h[:])
}

func authAttemptKeys(email, ip string, lim authLimits) []authAttemptKey {
	e := strings.ToLower(strings.TrimSpace(email))
	keys := []authAttemptKey{{authKeyHash("email", e), lim.attempts * authEmailFactor, false}}
	if ip != "" {
		keys = append(keys,
			authAttemptKey{authKeyHash("pair", e, ip), lim.attempts, true},
			authAttemptKey{authKeyHash("ip", ip), lim.attempts * authIPFactor, false})
	}
	return keys
}

// authAttemptsExceeded reports whether any key is at or over its limit.
func authAttemptsExceeded(d *SkyDb, keys []authAttemptKey, lim authLimits, now time.Time) (bool, error) {
	over, _, err := authAttemptsCounted(d, keys, lim, now)
	return over, err
}

// authAttemptsCounted reports whether any key is at or over its limit, and
// the failure count of the first key (a sign-in's email key: authAttemptKeys
// puts it first, so it is always read, for a known and an unknown email).
func authAttemptsCounted(d *SkyDb, keys []authAttemptKey, lim authLimits, now time.Time) (bool, int, error) {
	since := now.Add(-lim.window).Unix()
	q := fmt.Sprintf("SELECT COUNT(*) FROM sky_auth_attempts WHERE k = %s AND at > %s", d.placeholder(1), d.placeholder(2)) // #nosec G201 -- only dialect placeholders and fixed identifiers are formatted; values are bound parameters
	first := 0
	for i, k := range keys {
		var n int
		if err := d.conn.QueryRow(q, k.key, since).Scan(&n); err != nil {
			return false, first, err
		}
		if i == 0 {
			first = n
		}
		if n >= k.limit {
			return true, first, nil
		}
	}
	return false, first, nil
}

// authLastPrune spaces out the deletion of expired attempt rows.
var authLastPrune atomic.Int64

func authRecordFailure(d *SkyDb, keys []authAttemptKey, now time.Time) {
	q := fmt.Sprintf("INSERT INTO sky_auth_attempts (k, at) VALUES (%s, %s)", d.placeholder(1), d.placeholder(2)) // #nosec G201 -- only dialect placeholders and fixed identifiers are formatted; values are bound parameters
	for _, k := range keys {
		if _, err := d.conn.Exec(q, k.key, now.Unix()); err != nil {
			logStructured("error", "auth.login.attempt-record-failed", "error", err.Error())
		}
	}
	if last := authLastPrune.Load(); now.Unix()-last >= 60 && authLastPrune.CompareAndSwap(last, now.Unix()) {
		cutoff := now.Add(-authMaxWindowSeconds * time.Second).Unix()
		if _, err := d.conn.Exec(fmt.Sprintf("DELETE FROM sky_auth_attempts WHERE at < %s", d.placeholder(1)), cutoff); err != nil {
			logStructured("error", "auth.login.attempt-prune-failed", "error", err.Error())
		}
	}
}

func authClearPair(d *SkyDb, keys []authAttemptKey) {
	for _, k := range keys {
		if k.pair {
			if _, err := d.conn.Exec(fmt.Sprintf("DELETE FROM sky_auth_attempts WHERE k = %s", d.placeholder(1)), k.key); err != nil {
				logStructured("error", "auth.login.attempt-clear-failed", "error", err.Error())
			}
		}
	}
}

// authInvalidCredentials is the ONE refusal for an unknown email, a wrong
// password and a disabled account, so the answer tells a guesser nothing.
func authInvalidCredentials() any {
	return Err[any, any](ErrPermissionDenied("auth.login: invalid email or password"))
}

func authTooManyAttempts(lim authLimits) any {
	f := DomainFailure{
		Domain:       "auth",
		Code:         "TooManyAttempts",
		Retryable:    true,
		RetryAfterMs: int(lim.window / time.Millisecond),
	}
	return Err[any, any](ErrDomain(errKindPermissionDenied,
		"auth.login: too many failed sign-in attempts; try again later", f))
}

// Auth.login : Db -> String -> Secret -> Task Error Int
// Returns the user id on success. Applies the per-email ceiling only.
func Auth_login(db any, email any, password any) any {
	return authLoginTask(db, email, password, "", "", 0, 0)
}

// AuthK_loginWith backs Auth.loginWith (the LoginOptions builder): the
// per-(email, IP), per-IP and per-email limits. attempts / windowSeconds of 0
// mean "not set in code".
func AuthK_loginWith(db any, email any, password any, clientIp any, attempts any, windowSeconds any) any {
	ip, _ := clientIp.(string)
	return authLoginTask(db, email, password, authClientKey(ip), ip, AsInt(attempts), AsInt(windowSeconds))
}

// authClientKey turns a client address into the key the limits count. It is
// clientBucketKey (client_ip.go), the key the per-IP rate limiters use too:
// an IPv6 address counts by its /64.
func authClientKey(addr string) string { return clientBucketKey(addr) }

func authLoginTask(db, email, password any, ip, rawIP string, attempts, windowSeconds int) any {
	capDb, capEmail, capPw := db, email, password
	return func() any {
		StackGuard()

		var facts authLoginFacts
		return authAudited(capDb, "auth.signIn", func() any {
			return authLoginBody(capDb, capEmail, capPw, ip, attempts, windowSeconds, &facts)
		}, func(res any) auditFields {
			_, id, _ := anyResultView(res)
			return auditFields{actor: fmt.Sprintf("%v", stackShallow(capEmail)), target: authUserTarget(id),
				outcome: auditOutcomeOf(res), source: rawIP, exists: facts.exists, failures: facts.failures}
		})
	}
}

// authLoginFacts is what a sign-in tells its audit event: whether the email
// names an account (a refusal writes the typed id as text only then;
// auditLoginActor), and the email's failed sign-ins in the limit window,
// this one included (a refusal past auditNamedFailures is its own named
// event). The count is the one the limit check reads, for a known and an
// unknown email alike.
type authLoginFacts struct {
	exists   bool
	failures int
}

func authLoginBody(capDb, capEmail, capPw any, ip string, attempts, windowSeconds int, facts *authLoginFacts) any {
	{
		return WithAuthSpan("login", func() any {
			StackGuard()
			d, ok := capDb.(*SkyDb)
			if !ok {
				return Err[any, any](ErrInvalidInput("auth.login: not a Db"))
			}
			if err := authEnsureSchema(d); err != nil {
				return Err[any, any](ErrFfi("auth.login migrate: " + err.Error()))
			}
			em := fmt.Sprintf("%v", stackShallow(capEmail))
			pw, _ := credentialText(capPw, "login")
			lim := authResolveLimits(attempts, windowSeconds)
			keys := authAttemptKeys(em, ip, lim)
			now := time.Now()
			over, emailFailures, err := authAttemptsCounted(d, keys, lim, now)
			if err != nil {
				return Err[any, any](ErrFfi("auth.login: " + err.Error()))
			}
			// A refusal from here on is one more failure for this email.
			facts.failures = emailFailures + 1
			if over {
				// The limit refuses before the account is read: one lookup,
				// the same for a known and an unknown email, so the audit
				// event names an existing account by the same text as its
				// other refusals (auditLoginActor).
				var one int
				facts.exists = d.conn.QueryRow(
					fmt.Sprintf("SELECT 1 FROM users WHERE email = %s", d.placeholder(1)), em,
				).Scan(&one) == nil
				return authTooManyAttempts(lim)
			}
			row := d.conn.QueryRow(
				fmt.Sprintf("SELECT id, password_hash, disabled_at FROM users WHERE email = %s", d.placeholder(1)),
				em,
			)
			var id int
			var hash string
			var disabledAt sql.NullInt64
			if err := row.Scan(&id, &hash, &disabledAt); err != nil {
				if !errors.Is(err, sql.ErrNoRows) {
					return Err[any, any](ErrFfi("auth.login: " + err.Error()))
				}
				// Unknown email: verify against a dummy hash, so this path
				// costs what a wrong password costs.
				authPasswordVerify(pw, authDummyHash())
				authRecordFailure(d, keys, now)
				return authInvalidCredentials()
			}
			facts.exists = true
			matched, needsRehash := authPasswordVerify(pw, hash)
			if !matched {
				authRecordFailure(d, keys, now)
				return authInvalidCredentials()
			}
			// Lock-out (disableUser), checked AFTER the verify so a disabled
			// account answers exactly as a wrong password does, in the same
			// time. A disabled user cannot sign in even with the right password.
			if disabledAt.Valid && disabledAt.Int64 > 0 {
				return authInvalidCredentials()
			}
			authClearPair(d, keys)
			if needsRehash {
				authRehash(d, id, pw)
			}
			// Contract: `login : Db -> String -> String -> Task Error Int`
			// returns the user id (#3).
			return Ok[any, any](id)
		})
	}
}

// authRehash replaces a matched bcrypt (or below-default Argon2id) hash with
// a current Argon2id hash. A failure is logged; the sign-in still succeeds.
func authRehash(d *SkyDb, id int, pw string) {
	h, err := argon2Hash(pw, argon2Defaults)
	if err == nil {
		_, err = d.conn.Exec(fmt.Sprintf("UPDATE users SET password_hash = %s WHERE id = %s",
			d.placeholder(1), d.placeholder(2)), h, id)
	}
	if err != nil {
		logStructured("error", "auth.login.rehash-failed", "error", err.Error())
	}
}

// Auth.setRole : Db -> Int -> String -> Task Error ()
// Delegates to the now-thunked Db_updateById, then maps its affected-row
// count to unit — the declared Sky return type is `()`, and returning the
// raw Int (as this did before) made a well-typed caller CoerceFailure
// ("source int cannot be cast to target struct {}") at the Task boundary.
func Auth_setRole(db any, userId any, role any) any {
	capDb, capUid, capRole := db, userId, role
	roleText := fmt.Sprintf("%v", stackShallow(capRole))
	return func() any {
		StackGuard()

		return authAudited(capDb, "auth.roleChange", func() any {
			res := AnyTaskRun(Db_updateById(capDb, "users", capUid, map[string]any{"role": roleText}))
			r, ok := res.(SkyResult[any, any])
			if !ok || r.Tag != 0 {
				return res
			}
			return Ok[any, any](struct{}{})
		}, authAccountChange(capUid, [][2]string{{"role", roleText}}))
	}
}

// Db.getField : String -> Dict String a -> String
// Sky convention: returns the field value as a string (stringified),
// empty string when the key is missing or the row is not a dict.
// This mirrors Dict.get "key" row |> Maybe.withDefault "", which is
// the shape every Sky user expects from a row-field accessor.
// NOTE: earlier versions wrapped the result in a Result — every
// caller then had to unwrap (unnecessarily), and typed-codegen
// paths with `.(string)` assertions panicked when the wrapper leaked
// through. If you need distinguishable "missing" behaviour, use
// Db.getFieldOr with a sentinel default, or the dedicated
// getString/getInt/getBool helpers (which still return Result).
func Db_getField(fname any, row any) string {
	row = dbRowOfDict(row)
	key := fmt.Sprintf("%v", stackShallow(fname))
	// Typed codegen passes map[string]string when the Sky-side row
	// type is Dict String String (the Db.query kernel sig). Runtime
	// still produces map[string]any inside Db_query before coercion,
	// but at this call site the argument may already be the typed
	// variant — handle both.
	if m, ok := row.(map[string]string); ok {
		if v, exists := m[key]; exists {
			return v
		}
		return ""
	}
	if m, ok := row.(map[string]any); ok {
		if v, exists := m[key]; exists {
			return sqlValueAsRowString(v)
		}
	}
	return ""
}

// Db.getFieldOr : default -> row -> fieldName -> any
func Db_getFieldOr(defaultVal any, row any, fname any) any {
	row = dbRowOfDict(row)
	if m, ok := row.(map[string]any); ok {
		if v, exists := m[fmt.Sprintf("%v", stackShallow(fname))]; exists {
			return v
		}
	}
	return defaultVal
}

// Sky type: Db.getString : String -> row -> String
// Returns "" when the field is missing. Matches Db_getField semantics
// so the Sky-side type signature (String, not Result) holds.
func Db_getString(fname any, row any) string {
	row = dbRowOfDict(row)
	key := fmt.Sprintf("%v", stackShallow(fname))
	if m, ok := row.(map[string]string); ok {
		if v, exists := m[key]; exists {
			return v
		}
		return ""
	}
	if m, ok := row.(map[string]any); ok {
		if v, exists := m[key]; exists {
			return sqlValueAsRowString(v)
		}
	}
	return ""
}

// Sky type: Db.getInt : String -> row -> Int
// Returns 0 when the field is missing or not numeric. String-map values
// go through strconv; any-map values through AsIntOrZero.
func Db_getInt(fname any, row any) int {
	row = dbRowOfDict(row)
	key := fmt.Sprintf("%v", stackShallow(fname))
	if m, ok := row.(map[string]string); ok {
		if v, exists := m[key]; exists {
			n, err := strconv.Atoi(v)
			if err != nil {
				return 0
			}
			return n
		}
		return 0
	}
	if m, ok := row.(map[string]any); ok {
		if v, exists := m[key]; exists {
			if s, isStr := v.(string); isStr {
				n, err := strconv.Atoi(s)
				if err != nil {
					return 0
				}
				return n
			}
			return AsIntOrZero(v)
		}
	}
	return 0
}

// Sky type: Db.getFloat : String -> row -> Float
// Returns 0.0 when the field is missing or not numeric. Mirrors
// Db_getInt's shape — strconv on string-map values, AsFloatOrZero
// on any-map values.
func Db_getFloat(fname any, row any) float64 {
	row = dbRowOfDict(row)
	key := fmt.Sprintf("%v", stackShallow(fname))
	if m, ok := row.(map[string]string); ok {
		if v, exists := m[key]; exists {
			f, err := strconv.ParseFloat(v, 64)
			if err != nil {
				return 0.0
			}
			return f
		}
		return 0.0
	}
	if m, ok := row.(map[string]any); ok {
		if v, exists := m[key]; exists {
			if s, isStr := v.(string); isStr {
				f, err := strconv.ParseFloat(s, 64)
				if err != nil {
					return 0.0
				}
				return f
			}
			return AsFloatOrZero(v)
		}
	}
	return 0.0
}

// Sky type: Db.getBool : String -> row -> Bool
// Returns false when the field is missing. SQLite stores booleans as
// 0/1; Postgres BOOLEAN reads back as "t"/"f" (or "true"/"false"). Accept
// all of them so a bool column reads the same on both backends.
func dbTruthy(s string) bool {
	switch s {
	case "1", "true", "TRUE", "True", "t", "T":
		return true
	}
	return false
}

func Db_getBool(fname any, row any) bool {
	row = dbRowOfDict(row)
	key := fmt.Sprintf("%v", stackShallow(fname))
	if m, ok := row.(map[string]string); ok {
		if v, exists := m[key]; exists {
			return dbTruthy(v)
		}
		return false
	}
	if m, ok := row.(map[string]any); ok {
		if v, exists := m[key]; exists {
			if s, isStr := v.(string); isStr {
				return dbTruthy(s)
			}
			if b, isBool := v.(bool); isBool {
				return b
			}
			return AsIntOrZero(v) != 0
		}
	}
	return false
}

// dbRowOfDict reads a row that arrives as a Dict (a `Dict String String` row
// from Db.query, after the typed slot narrowed it) as the map the getters
// read. Rows are a handful of columns, so the copy is small.
func dbRowOfDict(row any) any {
	if d, ok := row.(skyDictAny); ok {
		return dictToMapAny(d)
	}
	return row
}

// dbPgReadOnlyCheck reads back the setting read-only mode gave the session.
// The startup parameter default_transaction_read_only=on is applied after the
// DSN's `options=-c ...` switches, so a DSN cannot turn it off (v0.29.2 fourth
// Judge, measured by TestReadOnlyPostgresDsnCannotTurnTheGuardOff). This
// check keeps that true if a server or pooler ever orders them otherwise: a
// session that is not read-only is refused, never used. An unreachable
// server is not refused here (Db.connect keeps its pool, see above).
func dbPgReadOnlyCheck(conn *sql.DB) string {
	var v string
	if err := conn.QueryRow("SHOW default_transaction_read_only").Scan(&v); err != nil {
		return ""
	}
	if !strings.EqualFold(strings.TrimSpace(v), "on") {
		return "db.connect: this process opens databases read-only (SKY_READ_ONLY_DB is set), " +
			"and the PostgreSQL session has default_transaction_read_only=" + v +
			" (set by the DSN, the role or a pooler), so the connection is refused. " +
			"Remove the setting from the DSN"
	}
	return ""
}
