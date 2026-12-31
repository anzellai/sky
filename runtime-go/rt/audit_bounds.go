//go:build !js

package rt

// audit_bounds.go — the bounds on audit events (v0.34.2).
//
// v0.34.0 wrote the runtime's own events, with no log installed, to a file
// (.sky/audit/audit.jsonl, no cap) and to a table (sky_audit_events, no
// retention), and an anonymous client could add a line per refused sign-in.
// Disk use had no bound. Now:
//
//   - With no Audit.install and no SKY_AUDIT_PATH the runtime's own events go
//     to stdout, one JSON line each, in one hash chain per process. No file,
//     no table. A platform that keeps stdout keeps them.
//   - A file is opt-in (SKY_AUDIT_PATH, or Audit.jsonLines in an installed
//     log) and rotates at a size cap, keeping a fixed number of old files.
//     The chain runs on across the files and verify walks them.
//   - A table is opt-in (Audit.store in an installed log) and keeps 400 days
//     by default. Older rows are deleted in small batches in the background,
//     with a checkpoint (the seq and hash of the last deleted event, keyed as
//     the chain is) that verify starts from.
//   - Repeated refused sign-ins and console reads are merged before any sink
//     sees them (see "Merging floods" below). The merge maps are bounded.

import (
	"container/list"
	"context"
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"sky-app/rt/periodic"
)

// ── The default sink: stdout ─────────────────────────────────────────

// auditStdout is where the default sink writes (a test swaps it).
var auditStdout io.Writer = os.Stdout

// auditStdoutLine is one audit event as a structured log line.
type auditStdoutLine struct {
	Level string `json:"level"`
	Msg   string `json:"msg"`
	Event string `json:"event"`
	auditLine
}

// auditStdoutSink writes each event as one JSON line on stdout, in one
// SHA-256 chain per process (seq 1 at start).
type auditStdoutSink struct {
	mu   sync.Mutex
	seq  int64
	prev string
	// w, when set, is the writer in place of stdout (the stderr sink of a
	// terminal loop, auditTerminalSinkIfActive). It never diverts again.
	w io.Writer
}

func (s *auditStdoutSink) out() io.Writer {
	if s.w != nil {
		return s.w
	}
	return auditStdout
}

func (s *auditStdoutSink) describe() string {
	StackGuard()

	if s.w != nil {
		return "stderr"
	}
	if t := auditTerminalSinkIfActive(); t != nil {
		return t.describe()
	}
	return "stdout"
}

func (s *auditStdoutSink) write(evs []auditEvent) error {
	StackGuard()
	// A terminal loop (Sky.Tui, Sky.Cli) owns the screen: a line on stdout
	// would draw over it (#556). Its events go to the terminal sink.
	if s.w == nil {
		if t := auditTerminalSinkIfActive(); t != nil {
			return t.write(evs)
		}
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.prev == "" {
		s.prev = auditGenesis
	}
	// One line per event under the log's line lock (log_out.go), so no
	// audit line interleaves with an app log line. The chain head moves past
	// each line once it is written.
	for _, ev := range evs {
		body := ev.body(s.seq+1, s.prev)
		h, err := auditHash(nil, body)
		if err != nil {
			return err
		}
		b, err := json.Marshal(auditStdoutLine{Level: "info", Msg: "audit", Event: "audit",
			auditLine: auditLine{auditBody: body, Hash: h}})
		if err != nil {
			return err
		}
		if err := logWriteLine(s.out(), string(b)); err != nil {
			return err
		}
		s.seq, s.prev = s.seq+1, h
	}
	return nil
}

// ── The process default log ──────────────────────────────────────────

var (
	auditDefaultMu       sync.Mutex
	auditDefaultLog      *auditLog
	auditDefaultBroken   *auditLog
	auditDefaultBrokenAt time.Time
)

// auditBrokenRetry is how long a SKY_AUDIT_PATH that could not open is
// reported as broken before the next try.
var auditBrokenRetry = 5 * time.Second

// auditDefault is the log of the runtime's own events in a process with no
// installed log: a rotated file when SKY_AUDIT_PATH names one, else stdout.
func auditDefault() *auditLog {
	auditDefaultMu.Lock()
	defer auditDefaultMu.Unlock()
	if auditDefaultLog != nil {
		return auditDefaultLog
	}
	p := strings.TrimSpace(os.Getenv("SKY_AUDIT_PATH"))
	if p == "" {
		l := newAuditLog(0)
		l.sinks = []auditSink{&auditStdoutSink{}}
		auditDefaultLog = l
		return l
	}
	// The operator asked for a file: an event that cannot reach it fails
	// its action, naming the fix. A broken log is kept for auditBrokenRetry
	// (one log, one writer), then opening is tried again.
	if auditDefaultBroken != nil && time.Since(auditDefaultBrokenAt) < auditBrokenRetry {
		return auditDefaultBroken
	}
	maxBytes, keep, err := auditFileLimits(0, 0)
	var s *auditFileSink
	if err == nil {
		s, err = openAuditFileWith(p, nil, maxBytes, keep)
	}
	if err != nil {
		if auditDefaultBroken == nil {
			auditDefaultBroken = newAuditLog(0)
		}
		auditDefaultBroken.sinks = []auditSink{auditBrokenSink{err: err}}
		auditDefaultBrokenAt = time.Now()
		return auditDefaultBroken
	}
	l := newAuditLog(0)
	l.sinks = []auditSink{s}
	auditDefaultLog = l
	auditDefaultBroken = nil
	return l
}

// auditResetDefaultLog forgets the default log (tests).
func auditResetDefaultLog() {
	auditDefaultMu.Lock()
	auditDefaultLog, auditDefaultBroken = nil, nil
	auditDefaultMu.Unlock()
}

// ── File rotation ────────────────────────────────────────────────────

const (
	auditDefaultMaxMB = 64
	auditDefaultKeep  = 5
)

// The bounds of a file sink's rotation, in code and in the environment.
const (
	auditMaxRotationMB    = 1 << 20
	auditMaxRotationFiles = 1000
)

// auditFileLimits resolves a file sink's cap and kept-file count: the
// code's value (withRotation, already checked) when maxMB > 0 and keep > 0,
// else SKY_AUDIT_MAX_MB / SKY_AUDIT_KEEP, else 64 MB and 5 files. A set
// variable outside the bounds withRotation has is an error naming it.
func auditFileLimits(maxMB, keep int) (int64, int, error) {
	StackGuard()

	// Each variable is read by a literal os.Getenv, so the config census
	// sees it (xtask config-surface).
	setting := func(name, raw string, def, max int) (int, error) {
		raw = strings.TrimSpace(raw)
		if raw == "" {
			return def, nil
		}
		v, err := strconv.Atoi(raw)
		if err != nil || v < 1 || v > max {
			return 0, fmt.Errorf("%s must be a whole number from 1 to %d", name, max)
		}
		return v, nil
	}
	var err error
	if maxMB <= 0 {
		if maxMB, err = setting("SKY_AUDIT_MAX_MB", os.Getenv("SKY_AUDIT_MAX_MB"), auditDefaultMaxMB, auditMaxRotationMB); err != nil {
			return 0, 0, err
		}
	}
	if keep <= 0 {
		if keep, err = setting("SKY_AUDIT_KEEP", os.Getenv("SKY_AUDIT_KEEP"), auditDefaultKeep, auditMaxRotationFiles); err != nil {
			return 0, 0, err
		}
	}
	return int64(maxMB) << 20, keep, nil
}

// auditRotatedPath is the n-th older file of path (path.1 is the newest).
func auditRotatedPath(path string, n int) string { return path + "." + strconv.Itoa(n) }

// auditRename is os.Rename (a test injects a failure).
var auditRename = os.Rename

// rotate moves the full file to path.1 (older files up by one, the oldest
// beyond keep removed) and starts an empty file. The chain goes on: the new
// file's first event links the last event of path.1. Called with s.mu held.
// On a failure the sink keeps a usable file: before the move it keeps the
// current one (the caller writes on and tries again later), after the move
// it keeps the moved file until a new one opens (reopenIfMoved).
func (s *auditFileSink) rotate() error {
	StackGuard()

	if err := s.f.Sync(); err != nil {
		return err
	}
	// Shift first, and only below the lowest missing index: a gap left by a
	// partial failure (4->5 and 3->4 done, 2->3 refused) is filled from
	// below, so a retry never renames onto a kept file again. With no gap,
	// renaming path.(keep-1) onto path.keep replaces the oldest kept file.
	top := s.keep - 1
	for i := 1; i < s.keep; i++ {
		if _, err := os.Stat(auditRotatedPath(s.path, i)); os.IsNotExist(err) {
			top = i - 1
			break
		}
	}
	for i := top; i >= 1; i-- {
		if err := auditRename(auditRotatedPath(s.path, i), auditRotatedPath(s.path, i+1)); err != nil && !os.IsNotExist(err) {
			return err
		}
	}
	if err := auditRename(s.path, auditRotatedPath(s.path, 1)); err != nil {
		return err
	}
	f, err := os.OpenFile(s.path, os.O_RDWR|os.O_CREATE|os.O_TRUNC, 0o600) // #nosec G304 -- the audit file the app names
	if err != nil {
		return err // s.f is path.1 now; reopenIfMoved opens path on a later write
	}
	_ = s.f.Close()
	s.f, s.size = f, 0
	logStructured("info", "audit.sink", "event", "audit.file_rotated", "path", s.path, "seq", s.seq)
	return nil
}

// auditRotatedFiles lists path's rotated files, oldest first, then path.
// A gap in the numbers (a rotation that failed part way) does not end the
// list: every path.N that exists is listed, so verify reads them all (and
// reports the events a gap lost).
func auditRotatedFiles(path string) []string {
	// The directory is read and names matched by prefix (not a glob), so a
	// path with [ * ? in it lists the right files.
	prefix := filepath.Base(path) + "."
	entries, _ := os.ReadDir(filepath.Dir(path))
	var nums []int
	for _, de := range entries {
		name := de.Name()
		if !strings.HasPrefix(name, prefix) {
			continue
		}
		if n, err := strconv.Atoi(name[len(prefix):]); err == nil && n >= 1 {
			nums = append(nums, n)
		}
	}
	sort.Sort(sort.Reverse(sort.IntSlice(nums)))
	out := make([]string, 0, len(nums)+1)
	for _, n := range nums {
		out = append(out, auditRotatedPath(path, n))
	}
	return append(out, path)
}

// ── Store retention ──────────────────────────────────────────────────

const (
	auditDefaultRetentionDays = 400
	auditCheckpointTable      = "sky_audit_checkpoint"
	auditPruneBatch           = 500
)

// Retention settings as the runtime holds them (the Sky API cannot pass
// these: it passes a mode and a day count, see Audit_addStore).
const (
	auditRetentionUnset   = -2
	auditRetentionForever = -1
)

// auditRetention resolves a store's retention: days > 0 from the code
// (withRetention), auditRetentionForever for keepForever (no pruning, 0),
// auditRetentionUnset: SKY_AUDIT_RETENTION_DAYS, else 400 days. The
// variable has the bounds withRetention has (1 to auditMaxRetentionDays);
// any other value is an error naming it, never a silent default (and never
// a number of hours that overflows a time.Duration).
func auditRetention(days int) (time.Duration, error) {
	switch {
	case days > 0:
		return time.Duration(days) * 24 * time.Hour, nil
	case days == auditRetentionForever:
		return 0, nil
	}
	raw := strings.TrimSpace(os.Getenv("SKY_AUDIT_RETENTION_DAYS"))
	if raw == "" {
		return auditDefaultRetentionDays * 24 * time.Hour, nil
	}
	v, err := strconv.Atoi(raw)
	if err != nil || v < 1 || v > auditMaxRetentionDays {
		return 0, fmt.Errorf("SKY_AUDIT_RETENTION_DAYS must be a whole number from 1 to %d", auditMaxRetentionDays)
	}
	return time.Duration(v) * 24 * time.Hour, nil
}

// auditMaxRetentionDays is the longest retention, in code and in the
// environment (100 years).
const auditMaxRetentionDays = 365 * 100

func ensureAuditCheckpointTable(d *SkyDb) error {
	StackGuard()

	return runDDLOnce(d.conn, auditCheckpointTable, func() error {
		_, err := d.conn.Exec(auditCpCreate)
		return err
	})
}

// auditCheckpointSig signs a checkpoint as the chain is signed: HMAC-SHA256
// under the sink's key, else SHA-256.
func auditCheckpointSig(key []byte, seq int64, hash string) string {
	StackGuard()

	msg := "sky-audit-checkpoint|" + strconv.FormatInt(seq, 10) + "|" + hash
	if len(key) > 0 {
		m := hmac.New(sha256.New, key)
		m.Write([]byte(msg))
		return hex.EncodeToString(m.Sum(nil))
	}
	sum := sha256.Sum256([]byte(msg))
	return hex.EncodeToString(sum[:])
}

// The fixed statements on the checkpoint table.
const (
	auditCpExistsPg     = `SELECT to_regclass('sky_audit_checkpoint') IS NOT NULL`
	auditCpExistsSqlite = `SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'sky_audit_checkpoint'`
	auditCpCreate       = `CREATE TABLE IF NOT EXISTS sky_audit_checkpoint (id INTEGER PRIMARY KEY, seq BIGINT NOT NULL, hash TEXT NOT NULL, sig TEXT NOT NULL)`
	auditCpSelect       = `SELECT seq, hash, sig FROM sky_audit_checkpoint WHERE id = 1`
	auditCpDelete       = `DELETE FROM sky_audit_checkpoint`
	auditCpInsertPg     = `INSERT INTO sky_audit_checkpoint (id, seq, hash, sig) VALUES ($1, $2, $3, $4)`
	auditCpInsertSqlite = `INSERT INTO sky_audit_checkpoint (id, seq, hash, sig) VALUES (?, ?, ?, ?)`
	auditPruneHead      = `SELECT seq FROM sky_audit_events ORDER BY seq DESC LIMIT 1`
	auditPruneDeletePg  = `DELETE FROM sky_audit_events WHERE seq <= $1`
	auditPruneDeleteSql = `DELETE FROM sky_audit_events WHERE seq <= ?`
)

// auditCheckpointExists asks the catalogue, so on PostgreSQL a missing table
// never aborts the transaction the question runs in.
func auditCheckpointExists(q interface {
	QueryRow(string, ...any) *sql.Row
}, driver string) (bool, error) {
	if driver == "pgx" {
		var exists bool
		err := q.QueryRow(auditCpExistsPg).Scan(&exists)
		return exists, err
	}
	var n int
	err := q.QueryRow(auditCpExistsSqlite).Scan(&n)
	return n > 0, err
}

// auditCheckpoint reads the checkpoint row, if any. A missing table is no
// checkpoint (a role that may not CREATE, with the events table made by an
// owner, writes inside a transaction this read must not abort).
func auditCheckpoint(q interface {
	QueryRow(string, ...any) *sql.Row
}, driver string) (seq int64, hash, sig string, ok bool, err error) {
	exists, err := auditCheckpointExists(q, driver)
	if err != nil || !exists {
		return 0, "", "", false, err
	}
	if e := q.QueryRow(auditCpSelect).Scan(&seq, &hash, &sig); e != nil {
		if errors.Is(e, sql.ErrNoRows) {
			return 0, "", "", false, nil
		}
		return 0, "", "", false, e
	}
	return seq, hash, sig, true, nil
}

// errAuditNoCheckpointTable: the checkpoint table is missing and this role
// may not create it, so nothing is pruned (pruning without a checkpoint
// would break verify).
var errAuditNoCheckpointTable = errors.New("the table sky_audit_checkpoint is missing and this database role may not create it: " +
	"create it once as an owner role (CREATE TABLE sky_audit_checkpoint (id INTEGER PRIMARY KEY, seq BIGINT NOT NULL, hash TEXT NOT NULL, sig TEXT NOT NULL)), " +
	"or keep every event with Audit.keepForever")

// pruneAuditStore deletes at most batch of the oldest events written before
// cutoffMs, in one short transaction, and moves the checkpoint to the last
// deleted event. It never deletes the newest event, so the head of the chain
// stays in the table. It returns the number of rows deleted. A lost race
// with a writer (SQLite busy, PostgreSQL serialisation) is tried again.
func pruneAuditStore(d *SkyDb, key []byte, cutoffMs int64, batch int) (int, error) {
	StackGuard()
	if err := ensureAuditCheckpointTable(d); err != nil {
		var denied ddlDenied
		if !errors.As(err, &denied) {
			return 0, err
		}
		if ok, e := auditCheckpointExists(d.conn, d.driver); e != nil || !ok {
			return 0, errAuditNoCheckpointTable
		}
	}
	var last error
	for attempt := 0; attempt < 50; attempt++ {
		n, err := pruneAuditStoreOnce(d, key, cutoffMs, batch)
		if err == nil || !auditRetryable(err) {
			return n, err
		}
		last = err
		time.Sleep(time.Duration(attempt+1) * 10 * time.Millisecond)
	}
	return 0, last
}

func pruneAuditStoreOnce(d *SkyDb, key []byte, cutoffMs int64, batch int) (n int, err error) {
	tx, err := d.conn.Begin()
	if err != nil {
		return 0, err
	}
	defer func() {
		if err != nil {
			_ = tx.Rollback()
		}
	}()
	pg := d.driver == "pgx"
	if pg {
		if _, err = tx.Exec(`SELECT pg_advisory_xact_lock($1)`, int64(auditPgLockKey)); err != nil {
			return 0, err
		}
	} else {
		// Take SQLite's write lock now, so the reads below and the delete
		// are one step (the writers retry on busy).
		if _, err = tx.Exec(auditCpDelete + ` WHERE 0`); err != nil {
			return 0, err
		}
	}
	var head int64
	if e := tx.QueryRow(auditPruneHead).Scan(&head); e != nil {
		if errors.Is(e, sql.ErrNoRows) {
			return 0, tx.Commit()
		}
		return 0, e
	}
	rows, err := tx.Query(fmt.Sprintf(`SELECT seq, at_ms, hash FROM %s ORDER BY seq LIMIT %d`, auditTable, batch)) // #nosec G201 -- a fixed table name and an int
	if err != nil {
		return 0, err
	}
	var lastSeq int64
	var lastHash string
	for rows.Next() {
		var seq, at int64
		var h string
		if err = rows.Scan(&seq, &at, &h); err != nil {
			rows.Close()
			return 0, err
		}
		if at >= cutoffMs || seq >= head {
			break
		}
		lastSeq, lastHash = seq, h
		n++
	}
	rows.Close()
	if err = rows.Err(); err != nil {
		return 0, err
	}
	if n == 0 {
		return 0, tx.Commit()
	}
	del, ins := auditPruneDeleteSql, auditCpInsertSqlite
	if pg {
		del, ins = auditPruneDeletePg, auditCpInsertPg
	}
	if _, err = tx.Exec(del, lastSeq); err != nil {
		return 0, err
	}
	if _, err = tx.Exec(auditCpDelete); err != nil {
		return 0, err
	}
	if _, err = tx.Exec(ins, 1, lastSeq, lastHash, auditCheckpointSig(key, lastSeq, lastHash)); err != nil {
		return 0, err
	}
	return n, tx.Commit()
}

// auditStores holds, per database, the retention and key of the store sink
// that owns its pruner: two store sinks on one database must agree, since
// one pruner and one checkpoint serve the table.
var auditStores = struct {
	mu sync.Mutex
	m  map[*sql.DB]auditStoreSettings
}{m: map[*sql.DB]auditStoreSettings{}}

type auditStoreSettings struct {
	retention time.Duration
	keyHash   [32]byte
}

// auditRegisterStore records a store sink's settings and starts its
// database's pruner once. A second sink on the same database with another
// retention or key is an InvalidSetting.
func auditRegisterStore(s *auditStoreSink) error {
	set := auditStoreSettings{retention: s.retention, keyHash: sha256.Sum256(s.key)}
	auditStores.mu.Lock()
	defer auditStores.mu.Unlock()
	if old, ok := auditStores.m[s.db.conn]; ok {
		if old != set {
			return errors.New("another store log on this database has a different retention or key " +
				"(one table keeps one chain, one checkpoint and one pruner): give every Audit.store on one database the same withRetention / keepForever and withKey")
		}
		return nil
	}
	auditStores.m[s.db.conn] = set
	startAuditPruner(s)
	return nil
}

// auditPruneEvery is how often a pruner looks for expired rows.
var auditPruneEvery = time.Hour

// startAuditPruner starts the background pruner of a store sink with a
// retention. Each pass deletes batches of auditPruneBatch rows, with a short
// pause between them, so it never holds a long lock.
func startAuditPruner(s *auditStoreSink) {
	StackGuard()

	if s.retention <= 0 {
		return
	}
	warned := false
	cycle := func() error {
		cutoff := time.Now().Add(-s.retention).UnixMilli()
		total := 0
		for {
			n, err := pruneAuditStore(s.db, s.key, cutoff, auditPruneBatch)
			if err != nil {
				// A missing checkpoint table is said once; any other failure
				// every pass, so a pruner that never works is visible.
				if !warned || !errors.Is(err, errAuditNoCheckpointTable) {
					logStructured("warn", "audit.sink", "event", "audit.prune_failed", "error", redactSecretsInDSN(err.Error()))
				}
				warned = warned || errors.Is(err, errAuditNoCheckpointTable)
				break
			}
			total += n
			if n < auditPruneBatch {
				break
			}
			time.Sleep(50 * time.Millisecond)
		}
		if total > 0 {
			logStructured("info", "audit.sink", "event", "audit.pruned", "rows", total)
		}
		return nil
	}
	goRecovered("audit pruner", func() {
		StackGuard()

		t := time.NewTimer(30 * time.Second)
		defer t.Stop()
		for range t.C {
			// One pass's panic must not end the pruner.
			periodic.Guard("audit.prune", periodicReport, cycle)
			t.Reset(auditPruneEvery)
		}
	})
}

// ── Merging floods ───────────────────────────────────────────────────
//
// What is merged, and on what key:
//
//   - A refused sign-in (auditSignInActions, outcome not success) WITH a
//     client address: key action | account | clientBucketKey(address) (an
//     IPv6 client is its /64). The first in a minute is written; the rest are
//     counted and written as one event, with the account and target and a
//     `count`, when the minute ends. One address writes events for at most
//     auditSignInActorsPerAddress accounts a minute; its refusals for further
//     accounts are counted into one event with the actor "multiple", the
//     details accounts and count, and a sample of the first ten accounts.
//     A refusal with no client address is never merged (one event each).
//   - A refused Std.Auth sign-in (auth.signIn) whose account has more than
//     auditNamedFailures failed sign-ins in Std.Auth's limit window (its own
//     exact count, in sky_auth_attempts, shared by every replica) is its own
//     named event, merged per account per minute: never part of
//     "multiple", and not subject to the per-address limit. So Std.Auth
//     names every account past the threshold; the console, which has no
//     account table, keeps only the per-address rule.
//   - A console page view, API read or poll (auditConsoleReads) by one
//     session: key action | session, one event per five minutes.
//
// Fail closed: a merged event counts as written only when the key's last
// write was confirmed and the log's last write succeeded. Until then every
// event is written (so refused when the log cannot write). A failed write
// puts its window and its count back.
//
// After shutdown starts nothing is merged, and the counts not yet written
// are written by the shutdown hook and again just before the resources close.

var (
	// auditFloodWindow: refusals of one key make at most one event per
	// window. 0 turns merging off (tests).
	auditFloodWindow = time.Minute
	// auditReadWindow: console reads by one session make one event per window.
	auditReadWindow = 5 * time.Minute
	// auditMergeCap bounds each merge map.
	auditMergeCap = 4096
	// auditSignInActorsPerAddress: accounts one address writes refusal
	// events for per window before the rest are merged into one.
	auditSignInActorsPerAddress = 5
	// auditNamedFailures: a refused auth.signIn whose account has more
	// failed sign-ins than this in the limit window is its own named event.
	auditNamedFailures = 5
	// auditOverflowTable: accounts counted in an address's merged event.
	auditOverflowTable = 64
	// auditOverflowSample: accounts named in the merged event.
	auditOverflowSample = 10
	// auditMergeOff: shutdown has started; every event is written unmerged.
	auditMergeOff atomic.Bool
)

// auditCoalescer merges repeated events per key: the first in a window is
// written, the rest are counted and written as one event (with the count)
// when the window ends. It is a bounded LRU. Merged counts are written by its
// own goroutine, never on the request path.
type auditCoalescer struct {
	mu      sync.Mutex
	window  time.Duration
	cap     int
	m       map[string]*list.Element
	lru     *list.List
	stop    chan struct{}
	evicted []func()
}

type auditMergeEntry struct {
	key      string
	last     time.Time
	pending  int
	inflight int // admitted writes not yet confirmed
	failures int // failed writes of the merged count in a row (kept when flush is replaced)
	// sources: the distinct client addresses of the merged events (up to
	// auditMergedSources), and how many others.
	sources     []string
	sourcesMore int
	flush       func(n int)
}

func newAuditCoalescer(window time.Duration, capacity int) *auditCoalescer {
	if capacity <= 0 {
		capacity = 1
	}
	return &auditCoalescer{window: window, cap: capacity, m: map[string]*list.Element{}, lru: list.New()}
}

// admit says whether an event for key is written now. carried is the count
// of earlier merged events written with this one. A written event must be
// confirmed (done) or rolled back (undo) by the caller.
func (c *auditCoalescer) admit(key string, flush func(n int)) (write bool, carried int) {
	if c.window <= 0 {
		return true, 0
	}
	now := auditNow()
	c.mu.Lock()
	defer c.mu.Unlock()
	if el, ok := c.m[key]; ok {
		e := el.Value.(*auditMergeEntry)
		c.lru.MoveToFront(el)
		e.flush = flush
		if now.Sub(e.last) >= c.window {
			carried, e.pending, e.last = e.pending, 0, now
			e.inflight++
			return true, carried
		}
		if e.inflight > 0 {
			// The key's last write is not confirmed yet: write this one too.
			e.inflight++
			return true, 0
		}
		e.pending++
		c.startLocked()
		return false, 0
	}
	c.insertLocked(&auditMergeEntry{key: key, last: now, inflight: 1, flush: flush})
	return true, 0
}

// claim turns the event admit just merged into one that is written now (the
// log's last write failed): it takes back the count admit added, restarts the
// window and returns the earlier count to write with it.
func (c *auditCoalescer) claim(key string) (carried int) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if el, ok := c.m[key]; ok {
		e := el.Value.(*auditMergeEntry)
		if e.pending > 0 {
			e.pending--
		}
		carried, e.pending, e.last = e.pending, 0, auditNow()
		e.inflight++
	}
	return carried
}

// done confirms a written event of key.
func (c *auditCoalescer) done(key string) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if el, ok := c.m[key]; ok {
		if e := el.Value.(*auditMergeEntry); e.inflight > 0 {
			e.inflight--
		}
	}
}

// undo rolls back a written event of key whose write failed: its earlier
// count goes back (into a new entry if the key was dropped meanwhile), and
// the next event for key is written.
func (c *auditCoalescer) undo(key string, carried int, flush func(n int)) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if el, ok := c.m[key]; ok {
		e := el.Value.(*auditMergeEntry)
		if e.inflight > 0 {
			e.inflight--
		}
		e.pending += carried
		e.last = time.Time{}
		return
	}
	if carried > 0 {
		c.insertLocked(&auditMergeEntry{key: key, pending: carried, flush: flush})
		c.startLocked()
	}
}

// countN adds n merged events for key without writing one now: they are
// written, with the count, when the window ends.
func (c *auditCoalescer) countN(key string, n int, flush func(n int)) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if el, ok := c.m[key]; ok {
		e := el.Value.(*auditMergeEntry)
		c.lru.MoveToFront(el)
		e.flush = flush
		e.pending += n
	} else {
		c.insertLocked(&auditMergeEntry{key: key, last: auditNow(), pending: n, flush: flush})
	}
	c.startLocked()
}

// abandon withdraws an admitted event that will not be written (its count
// went elsewhere): the key is dropped once no write of it is in flight.
func (c *auditCoalescer) abandon(key string) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if el, ok := c.m[key]; ok {
		e := el.Value.(*auditMergeEntry)
		if e.inflight > 0 {
			e.inflight--
		}
		if e.inflight == 0 {
			c.dropLocked(el)
		}
	}
}

// insertLocked adds an entry and evicts the least recently used entries
// over the cap. An entry with a write in flight is never evicted (its undo
// must find its count); the map may then exceed the cap until it settles.
func (c *auditCoalescer) insertLocked(e *auditMergeEntry) {
	c.m[e.key] = c.lru.PushFront(e)
	for el := c.lru.Back(); c.lru.Len() > c.cap && el != nil; {
		prev := el.Prev()
		if el.Value.(*auditMergeEntry).inflight == 0 {
			c.dropLocked(el)
		}
		el = prev
	}
}

func (c *auditCoalescer) dropLocked(el *list.Element) {
	e := el.Value.(*auditMergeEntry)
	c.lru.Remove(el)
	delete(c.m, e.key)
	if e.pending > 0 {
		f, n := e.flush, e.pending
		c.evicted = append(c.evicted, func() { StackGuard(); f(n) })
		c.startLocked()
	}
}

// startLocked starts the merge goroutine once (c.mu held).
func (c *auditCoalescer) startLocked() {
	if c.stop != nil {
		return
	}
	c.stop = make(chan struct{})
	auditTicker(c.stop, c.window, func() { c.flush(false) })
}

// auditTicker runs f every quarter window (10 ms to 5 s) until stop closes.
func auditTicker(stop chan struct{}, window time.Duration, f func()) {
	StackGuard()

	tick := window / 4
	if tick < 10*time.Millisecond {
		tick = 10 * time.Millisecond
	}
	if tick > 5*time.Second {
		tick = 5 * time.Second
	}
	goRecovered("audit merge", func() {
		StackGuard()

		t := time.NewTicker(tick)
		defer t.Stop()
		for {
			select {
			case <-stop:
				return
			case <-t.C:
				// One cycle's panic must not end the merge loop.
				periodic.Guard("audit.merge", periodicReport, func() error { StackGuard(); f(); return nil })
			}
		}
	})
}

// flush writes the merged count of every key whose window has ended (every
// key with a count, when all), and every evicted count.
func (c *auditCoalescer) flush(all bool) {
	StackGuard()

	now := auditNow()
	c.mu.Lock()
	due := c.evicted
	c.evicted = nil
	for el := c.lru.Front(); el != nil; el = el.Next() {
		e := el.Value.(*auditMergeEntry)
		if e.pending > 0 && (all || now.Sub(e.last) >= c.window) {
			f, n := e.flush, e.pending
			e.pending, e.last = 0, now
			due = append(due, func() { StackGuard(); f(n) })
		}
	}
	c.mu.Unlock()
	for _, f := range due {
		f()
	}
}

func (c *auditCoalescer) size() int {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.lru.Len()
}

func (c *auditCoalescer) close() {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.stop != nil {
		close(c.stop)
		c.stop = nil
	}
}

// retryFailed records a failed write of key's merged count. It puts the
// count back for a later tick and reports true, or reports false once the
// count has failed auditMergedRetries times in a row, or shutdown has
// started (the caller then logs it as not written). The failure count lives
// in the entry, so an admit that replaces the flush does not reset it.
func (c *auditCoalescer) retryFailed(key string, n int, flush func(n int)) bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	el, ok := c.m[key]
	if !ok {
		c.insertLocked(&auditMergeEntry{key: key, last: auditNow(), flush: flush})
		if el, ok = c.m[key]; !ok {
			// The map was full of entries with writes in flight and dropped
			// this one at once: the caller logs the count as not written.
			return false
		}
	}
	e := el.Value.(*auditMergeEntry)
	e.failures++
	if e.failures > auditMergedRetries || auditMergeOff.Load() {
		e.failures = 0
		return false
	}
	e.pending += n
	e.flush = flush
	c.startLocked()
	return true
}

// writeOK clears key's failure count after a successful write.
func (c *auditCoalescer) writeOK(key string) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if el, ok := c.m[key]; ok {
		el.Value.(*auditMergeEntry).failures = 0
	}
}

// auditRate allows limit events per key per window, in a bounded LRU.
type auditRate struct {
	mu     sync.Mutex
	window time.Duration
	limit  int
	cap    int
	m      map[string]*list.Element
	lru    *list.List
}

type auditRateEntry struct {
	key   string
	start time.Time
	n     int
}

func newAuditRate(window time.Duration, limit, capacity int) *auditRate {
	return &auditRate{window: window, limit: limit, cap: capacity, m: map[string]*list.Element{}, lru: list.New()}
}

func (r *auditRate) allow(key string) bool {
	now := auditNow()
	r.mu.Lock()
	defer r.mu.Unlock()
	if el, ok := r.m[key]; ok {
		e := el.Value.(*auditRateEntry)
		r.lru.MoveToFront(el)
		if now.Sub(e.start) >= r.window {
			e.start, e.n = now, 1
			return true
		}
		if e.n < r.limit {
			e.n++
			return true
		}
		return false
	}
	r.m[key] = r.lru.PushFront(&auditRateEntry{key: key, start: now, n: 1})
	for r.lru.Len() > r.cap {
		back := r.lru.Back()
		r.lru.Remove(back)
		delete(r.m, back.Value.(*auditRateEntry).key)
	}
	return true
}

// undo gives back one allowed event (its write failed).
func (r *auditRate) undo(key string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if el, ok := r.m[key]; ok {
		if e := el.Value.(*auditRateEntry); e.n > 0 {
			e.n--
		}
	}
}

// auditOverflow holds, per address and action, the refusals for accounts
// past the per-address limit: one event per window with the count, the
// number of accounts (up to auditOverflowTable, then ">=") and a sample of
// them. It names no account: a Std.Auth account past auditNamedFailures is
// named by its own event before it reaches here (auditMerged).
type auditOverflow struct {
	mu     sync.Mutex
	window time.Duration
	cap    int
	m      map[string]*list.Element
	lru    *list.List
	stop   chan struct{}
	due    []func()
}

type auditOverflowEntry struct {
	bucket     string
	start      time.Time
	count      int
	failures   int
	seen       map[string]struct{}
	overflowed bool
	sample     []string
	emit       func(sample []string, accounts string, count int)
}

func newAuditOverflow(window time.Duration, capacity int) *auditOverflow {
	return &auditOverflow{window: window, cap: capacity, m: map[string]*list.Element{}, lru: list.New()}
}

// entryLocked finds or makes bucket's entry, retiring an ended window.
func (o *auditOverflow) entryLocked(bucket string, now time.Time) *auditOverflowEntry {
	if el, ok := o.m[bucket]; ok {
		o.lru.MoveToFront(el)
		e := el.Value.(*auditOverflowEntry)
		if now.Sub(e.start) >= o.window {
			o.retireLocked(e)
			e.start, e.seen, e.sample, e.overflowed = now, map[string]struct{}{}, nil, false
		}
		return e
	}
	e := &auditOverflowEntry{bucket: bucket, start: now, seen: map[string]struct{}{}}
	o.m[bucket] = o.lru.PushFront(e)
	for o.lru.Len() > o.cap {
		back := o.lru.Back()
		o.lru.Remove(back)
		old := back.Value.(*auditOverflowEntry)
		delete(o.m, old.bucket)
		o.retireLocked(old)
	}
	return e
}

// add counts n refusals for account from bucket.
func (o *auditOverflow) add(bucket, account string, n int, emit func(sample []string, accounts string, count int)) {
	StackGuard()
	o.mu.Lock()
	defer o.mu.Unlock()
	e := o.entryLocked(bucket, auditNow())
	e.emit = emit
	if _, known := e.seen[account]; !known {
		if len(e.sample) < auditOverflowSample {
			e.sample = append(e.sample, account)
		}
		if len(e.seen) < auditOverflowTable {
			e.seen[account] = struct{}{}
		} else {
			e.overflowed = true
		}
	}
	e.count += n
	o.startLocked()
}

// retryFailed records a failed write of bucket's merged event. It puts the
// count back for a later tick and reports true, or reports false once the
// event has failed auditMergedRetries times in a row, or shutdown has
// started (the caller then logs the count as not written).
func (o *auditOverflow) retryFailed(bucket string, n int, emit func(sample []string, accounts string, count int)) bool {
	o.mu.Lock()
	defer o.mu.Unlock()
	e := o.entryLocked(bucket, auditNow())
	e.failures++
	if e.failures > auditMergedRetries || auditMergeOff.Load() {
		e.failures = 0
		return false
	}
	e.count += n
	e.emit = emit
	o.startLocked()
	return true
}

// writeOK clears bucket's failure count after a successful write.
func (o *auditOverflow) writeOK(bucket string) {
	o.mu.Lock()
	defer o.mu.Unlock()
	if el, ok := o.m[bucket]; ok {
		el.Value.(*auditOverflowEntry).failures = 0
	}
}

// retireLocked schedules the window's event (o.mu held).
func (o *auditOverflow) retireLocked(e *auditOverflowEntry) {
	if e.count <= 0 || e.emit == nil {
		return
	}
	accounts := strconv.Itoa(len(e.seen))
	if e.overflowed {
		accounts = ">=" + accounts
	}
	f, s, n := e.emit, append([]string(nil), e.sample...), e.count
	o.due = append(o.due, func() { StackGuard(); f(s, accounts, n) })
	e.count = 0
}

func (o *auditOverflow) startLocked() {
	if o.stop != nil {
		return
	}
	o.stop = make(chan struct{})
	auditTicker(o.stop, o.window, func() { o.flush(false) })
}

func (o *auditOverflow) flush(all bool) {
	StackGuard()
	now := auditNow()
	o.mu.Lock()
	for el := o.lru.Front(); el != nil; el = el.Next() {
		e := el.Value.(*auditOverflowEntry)
		if all || now.Sub(e.start) >= o.window {
			o.retireLocked(e)
		}
	}
	due := o.due
	o.due = nil
	o.mu.Unlock()
	for _, f := range due {
		f()
	}
}

func (o *auditOverflow) close() {
	o.mu.Lock()
	defer o.mu.Unlock()
	if o.stop != nil {
		close(o.stop)
		o.stop = nil
	}
}

var (
	auditMergeMu    sync.Mutex
	auditSignInMC   *auditCoalescer
	auditSignInRate *auditRate
	auditOverflowMC *auditOverflow
	auditReadMC     *auditCoalescer
)

// auditMergers returns the merge maps, created on first use (with the
// windows of that moment), and registers their shutdown flush.
func auditMergers() (signIn *auditCoalescer, overflow *auditOverflow, read *auditCoalescer, rate *auditRate) {
	auditMergeMu.Lock()
	defer auditMergeMu.Unlock()
	if auditSignInMC == nil {
		// Once per set of maps (one per process outside tests).
		RegisterShutdownHook("audit merged events", func(ctx context.Context) {
			auditMergeOff.Store(true)
			d := 2 * time.Second
			if dl, ok := ctx.Deadline(); ok {
				d = time.Until(dl)
			}
			auditFlushMergedWithin(d)
		})
		auditSignInMC = newAuditCoalescer(auditFloodWindow, auditMergeCap)
		auditOverflowMC = newAuditOverflow(auditFloodWindow, auditMergeCap)
		auditSignInRate = newAuditRate(auditFloodWindow, auditSignInActorsPerAddress, auditMergeCap)
		auditReadMC = newAuditCoalescer(auditReadWindow, auditMergeCap)
	}
	return auditSignInMC, auditOverflowMC, auditReadMC, auditSignInRate
}

// auditFlushMerged writes every merged count now (shutdown).
func auditFlushMerged() {
	auditMergeMu.Lock()
	cs := []*auditCoalescer{auditSignInMC, auditReadMC}
	o := auditOverflowMC
	auditMergeMu.Unlock()
	for _, c := range cs {
		if c != nil {
			c.flush(true)
		}
	}
	if o != nil {
		o.flush(true)
	}
}

// auditResetCoalescers drops the merge maps (tests).
func auditResetCoalescers() {
	auditMergeMu.Lock()
	defer auditMergeMu.Unlock()
	for _, c := range []*auditCoalescer{auditSignInMC, auditReadMC} {
		if c != nil {
			c.close()
		}
	}
	if auditOverflowMC != nil {
		auditOverflowMC.close()
	}
	auditSignInMC, auditOverflowMC, auditReadMC, auditSignInRate = nil, nil, nil, nil
	auditMergeOff.Store(false)
}

// auditSignInActions are the actions an anonymous client can repeat: their
// refusals are merged per account and client address.
var auditSignInActions = map[string]bool{
	"console.signIn":       true,
	"auth.signIn":          true,
	"auth.passkey.signIn":  true,
	"auth.totp.verify":     true,
	"auth.recovery.use":    true,
	"console.sessionEnded": true,
}

// auditConsoleReads are console reads merged per session.
var auditConsoleReads = map[string]bool{
	"console.view":     true,
	"console.api.read": true,
	"console.Tick":     true,
}

// auditWithCount adds the count of the events one event stands for. The
// detail is cut to the event limit first, so the size never overflows.
func auditWithCount(detail [][2]string, n int) [][2]string {
	if len(detail) > auditMaxDetail {
		detail = detail[:auditMaxDetail]
	}
	out := make([][2]string, 0, auditMaxDetail+1)
	for _, kv := range detail {
		if kv[0] != "count" {
			out = append(out, kv)
		}
	}
	return append(out, [2]string{"count", strconv.Itoa(n)})
}

// auditMergedRetries is how often a merged event whose write failed is tried
// again (on later ticks) before its count is logged as not written.
var auditMergedRetries = 3

// auditMergedLost logs a merged count that could not be written: the
// action, actor, source and count, nothing else.
// auditMergedLostTotal counts the merged counts logged as not written.
var auditMergedLostTotal atomic.Int64

func auditMergedLost(action, actor, source string, n int, e any) {
	auditMergedLostTotal.Add(1)
	logStructured("error", "audit.sink", "event", "audit.merged_not_written", "action", action,
		"actor", actor, "source", source, "count", n, "error", fmt.Sprintf("%v", stackShallow(e)))
}

// auditMerged decides whether a runtime event is written now. It returns
// write=false when the event is merged into a later one; otherwise the
// detail to write (with a count when earlier events were merged into it)
// and done, which the caller runs with the write's result. A merged event
// is written to the log installed when it is written; when that write
// fails its count is put back and tried again on a later tick, at most
// auditMergedRetries times, then logged as not written.
// accountKey is what the merge keys use for the account (auditAccountKey for
// a sign-in; the actor otherwise).
func auditMerged(l *auditLog, action, outcome, actor, accountKey, target, sessionKey, source string, named bool, detail [][2]string) (bool, [][2]string, func(ok bool)) {
	StackGuard()

	noop := func(bool) {}
	if auditMergeOff.Load() {
		return true, detail, noop
	}
	failed := l != nil && l.failed.Load()
	base := append([][2]string(nil), detail...)
	// merged makes the flush of key's merged count. A failed write is put
	// back for a later tick (the failure count is kept in the entry) and,
	// after auditMergedRetries failures in a row or once shutdown has
	// started, logged as not written.
	var merged func(c *auditCoalescer, key, a, t string) func(int)
	merged = func(c *auditCoalescer, key, a, t string) func(int) {
		return func(n int) {
			StackGuard()

			d := append(auditWithCount(base, n), [2]string{"merged", "true"})
			// The client addresses merged into this event (a named account
			// refused from many addresses), bounded.
			if srcs, more := c.takeSources(key); len(srcs) > 0 {
				d = append(d, [2]string{"sources", strings.Join(srcs, ", ")})
				if more > 0 {
					d = append(d, [2]string{"other_sources", strconv.Itoa(more)})
				}
			}
			if e := auditEmitMerged(auditLogFor(nil), a, action, t, outcome, source, "", d); e != nil {
				if !c.retryFailed(key, n, merged(c, key, a, t)) {
					auditMergedLost(action, a, source, n, e)
				}
				return
			}
			c.writeOK(key)
		}
	}
	withCarried := func(carried int) [][2]string {
		if carried > 0 {
			return auditWithCount(detail, carried+1)
		}
		return detail
	}
	switch {
	case named:
		// A Std.Auth account past auditNamedFailures: its own event, merged
		// per account per minute, never part of "multiple" and not subject
		// to the per-address limit.
		signIn, _, _, _ := auditMergers()
		key := action + "|" + accountKey + "|named"
		flush := merged(signIn, key, actor, target)
		write, carried := signIn.admit(key, flush)
		if !write {
			if !failed {
				signIn.noteSource(key, source)
				return false, nil, noop
			}
			carried = signIn.claim(key)
		}
		return true, withCarried(carried), func(ok bool) {
			if ok {
				signIn.done(key)
				return
			}
			signIn.undo(key, carried, flush)
		}
	case auditSignInActions[action] && outcome != "success" && strings.TrimSpace(source) != "":
		signIn, overflow, _, rate := auditMergers()
		bucket := action + "|" + clientBucketKey(source)
		key := action + "|" + accountKey + "|" + clientBucketKey(source)
		flush := merged(signIn, key, actor, target)
		write, carried := signIn.admit(key, flush)
		if !write {
			if !failed {
				return false, nil, noop
			}
			carried = signIn.claim(key)
		}
		if !failed && !rate.allow(bucket) {
			// Too many accounts from this address in this window: count
			// this refusal, and the ones carried with it, into the address's
			// event.
			signIn.abandon(key)
			var emitOverflow func(sample []string, accounts string, count int)
			emitOverflow = func(sample []string, accounts string, count int) {
				StackGuard()

				d := append(auditWithCount(base, count), [2]string{"accounts", accounts},
					[2]string{"sample", strings.Join(sample, ", ")}, [2]string{"merged", "true"})
				if e := auditEmitMerged(auditLogFor(nil), "multiple", action, "", outcome, source, "", d); e != nil {
					if !overflow.retryFailed(bucket, count, emitOverflow) {
						auditMergedLost(action, "multiple", source, count, e)
					}
					return
				}
				overflow.writeOK(bucket)
			}
			overflow.add(bucket, actor, carried+1, emitOverflow)
			return false, nil, noop
		}
		return true, withCarried(carried), func(ok bool) {
			if ok {
				signIn.done(key)
				return
			}
			signIn.undo(key, carried, flush)
			rate.undo(bucket)
		}
	case auditConsoleReads[action] && outcome == "success" && sessionKey != "":
		_, _, read, _ := auditMergers()
		key := action + "|" + sessionKey
		flush := merged(read, key, actor, target)
		write, carried := read.admit(key, flush)
		if !write {
			if !failed {
				return false, nil, noop
			}
			carried = read.claim(key)
		}
		return true, withCarried(carried), func(ok bool) {
			if ok {
				read.done(key)
				return
			}
			read.undo(key, carried, flush)
		}
	}
	return true, detail, noop
}

// ── Account ids in refused sign-ins ──────────────────────────────────

var (
	auditTagKeyOnce sync.Once
	auditTagKey     []byte
)

// auditAccountTag is how a refused sign-in names an account id that matches
// no account: `unknown:` and 16 hex digits of HMAC-SHA256 under a random key
// of this process. The same id gives the same tag within one process, so
// repeats can be counted, and the text (a mistyped password, say) is not
// written. Across restarts the tags differ.
func auditAccountTag(id string) string {
	StackGuard()

	auditTagKeyOnce.Do(func() {
		auditTagKey = make([]byte, 32)
		if _, err := rand.Read(auditTagKey); err != nil {
			panic(fmt.Sprintf("audit: no random key for account tags: %v", err))
		}
	})
	m := hmac.New(sha256.New, auditTagKey)
	m.Write([]byte(id))
	return "unknown:" + hex.EncodeToString(m.Sum(nil))[:16]
}

// auditLoginActor is the actor of a refused Std.Auth sign-in: the typed id
// as text when it names an existing account, else its auditAccountTag.
func auditLoginActor(id string, exists bool) string {
	if exists {
		return id
	}
	return auditAccountTag(auditAccountKey(id))
}

// auditAccountKey is an email as Std.Auth's limit counts it (trimmed, lower
// case: authAttemptKeys), so every spelling of one email is one key and one
// tag.
func auditAccountKey(id string) string { return strings.ToLower(strings.TrimSpace(id)) }

// auditSessionKey names a console session for merging its reads: a digest of
// its console cookie (never the cookie), else the actor and address.
func auditSessionKey(r *http.Request, actor string) string {
	if r == nil {
		return ""
	}
	if c, err := r.Cookie(consoleAuthCookieV2Name); err == nil && c.Value != "" {
		sum := sha256.Sum256([]byte(c.Value))
		return "c:" + hex.EncodeToString(sum[:8])
	}
	return "a:" + actor + "|" + clientBucketKey(clientIPOf(r))
}

// auditPendingCount is one merged count not yet written: what the shutdown
// logs when it cannot wait for the write.
type auditPendingCount struct {
	action, actor, source string
	n                     int
}

// auditPendingCounts lists the merged counts not yet written. A key is
// action|actor|address (a sign-in) or action|session (a console read).
func auditPendingCounts() []auditPendingCount {
	auditMergeMu.Lock()
	cs := []*auditCoalescer{auditSignInMC, auditReadMC}
	o := auditOverflowMC
	auditMergeMu.Unlock()
	var out []auditPendingCount
	for _, c := range cs {
		if c == nil {
			continue
		}
		c.mu.Lock()
		for el := c.lru.Front(); el != nil; el = el.Next() {
			if e := el.Value.(*auditMergeEntry); e.pending > 0 {
				p := strings.SplitN(e.key, "|", 3)
				pc := auditPendingCount{action: p[0], n: e.pending}
				if len(p) == 3 {
					pc.actor, pc.source = p[1], p[2]
				} else if len(p) == 2 {
					pc.actor = p[1]
				}
				out = append(out, pc)
			}
		}
		c.mu.Unlock()
	}
	if o != nil {
		o.mu.Lock()
		for el := o.lru.Front(); el != nil; el = el.Next() {
			if e := el.Value.(*auditOverflowEntry); e.count > 0 {
				p := strings.SplitN(e.bucket, "|", 2)
				pc := auditPendingCount{action: p[0], actor: "multiple", n: e.count}
				if len(p) == 2 {
					pc.source = p[1]
				}
				out = append(out, pc)
			}
		}
		o.mu.Unlock()
	}
	return out
}

// auditFlushMergedWithin writes every merged count, waiting at most d (a
// stalled sink must not hold up the shutdown). When the wait runs out it
// logs each count it could not see written, and reports false.
func auditFlushMergedWithin(d time.Duration) bool {
	StackGuard()

	pending := auditPendingCounts()
	done := make(chan struct{})
	goRecovered("audit shutdown flush", func() {
		defer close(done)
		auditFlushMerged()
	})
	t := time.NewTimer(d)
	defer t.Stop()
	select {
	case <-done:
		return true
	case <-t.C:
		for _, p := range pending {
			logStructured("error", "audit.sink", "event", "audit.merged_not_written", "action", p.action,
				"actor", p.actor, "source", p.source, "count", p.n, "error", "the shutdown did not wait longer for the audit sink")
		}
		return false
	}
}

// auditClockFn is the clock the merge maps read; a test swaps it while
// earlier tests' merge goroutines may still read it, so it is atomic.
var auditClockFn atomic.Value

func init() { StackGuard(); auditClockFn.Store(time.Now) }

// auditNow is the merge maps' time.
func auditNow() time.Time { StackGuard(); return auditClockFn.Load().(func() time.Time)() }

// auditMergedSources is how many distinct client addresses a merged event
// lists (the rest are counted).
const auditMergedSources = 10

// noteSource records the client address (its bucket) of an event merged
// into key.
func (c *auditCoalescer) noteSource(key, source string) {
	if strings.TrimSpace(source) == "" {
		return
	}
	b := clientBucketKey(source)
	c.mu.Lock()
	defer c.mu.Unlock()
	el, ok := c.m[key]
	if !ok {
		return
	}
	e := el.Value.(*auditMergeEntry)
	for _, s := range e.sources {
		if s == b {
			return
		}
	}
	if len(e.sources) < auditMergedSources {
		e.sources = append(e.sources, b)
	} else {
		e.sourcesMore++
	}
}

// takeSources returns and clears the addresses recorded for key.
func (c *auditCoalescer) takeSources(key string) ([]string, int) {
	c.mu.Lock()
	defer c.mu.Unlock()
	el, ok := c.m[key]
	if !ok {
		return nil, 0
	}
	e := el.Value.(*auditMergeEntry)
	s, n := e.sources, e.sourcesMore
	e.sources, e.sourcesMore = nil, 0
	return s, n
}
