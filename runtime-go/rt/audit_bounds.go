//go:build !js

package rt

// audit_bounds.go — the bounds on audit events (v0.34.1).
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
//   - Refused sign-ins from one address are merged into at most one event per
//     minute (with a count), and console page views, API reads and the
//     console's own polling into one per session per five minutes, before
//     any sink sees them. The merge maps are bounded LRUs.

import (
	"container/list"
	"crypto/hmac"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"strconv"
	"strings"
	"sync"
	"time"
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
}

func (s *auditStdoutSink) describe() string { return "stdout" }

func (s *auditStdoutSink) write(evs []auditEvent) error {
	StackGuard()
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.prev == "" {
		s.prev = auditGenesis
	}
	var buf strings.Builder
	seq, prev := s.seq, s.prev
	for _, ev := range evs {
		seq++
		body := ev.body(seq, prev)
		h, err := auditHash(nil, body)
		if err != nil {
			return err
		}
		b, err := json.Marshal(auditStdoutLine{Level: "info", Msg: "audit", Event: "audit",
			auditLine: auditLine{auditBody: body, Hash: h}})
		if err != nil {
			return err
		}
		buf.Write(b)
		buf.WriteByte('\n')
		prev = h
	}
	if _, err := io.WriteString(auditStdout, buf.String()); err != nil {
		return err
	}
	s.seq, s.prev = seq, prev
	return nil
}

// ── The process default log ──────────────────────────────────────────

var (
	auditDefaultMu  sync.Mutex
	auditDefaultLog *auditLog
)

// auditDefault is the log of the runtime's own events in a process with no
// installed log: a rotated file when SKY_AUDIT_PATH names one, else stdout.
func auditDefault() *auditLog {
	auditDefaultMu.Lock()
	defer auditDefaultMu.Unlock()
	if auditDefaultLog != nil {
		return auditDefaultLog
	}
	l := newAuditLog(0)
	if p := strings.TrimSpace(os.Getenv("SKY_AUDIT_PATH")); p != "" {
		maxBytes, keep := auditFileLimits(0, -1)
		s, err := openAuditFileWith(p, nil, maxBytes, keep)
		if err != nil {
			// The operator asked for a file: an event that cannot reach it
			// fails its action, naming the fix. Not cached, so a fixed path
			// is picked up.
			l.sinks = []auditSink{auditBrokenSink{err: err}}
			return l
		}
		l.sinks = []auditSink{s}
	} else {
		l.sinks = []auditSink{&auditStdoutSink{}}
	}
	auditDefaultLog = l
	return l
}

// auditResetDefaultLog forgets the default log (tests).
func auditResetDefaultLog() {
	auditDefaultMu.Lock()
	auditDefaultLog = nil
	auditDefaultMu.Unlock()
}

// ── File rotation ────────────────────────────────────────────────────

const (
	auditDefaultMaxMB = 64
	auditDefaultKeep  = 5
)

// auditFileLimits resolves a file sink's cap and kept-file count: the
// code's value (withRotation) when it is set, else SKY_AUDIT_MAX_MB /
// SKY_AUDIT_KEEP, else 64 MB and 5 files. maxMB 0 and keep -1 mean "not set
// in code".
func auditFileLimits(maxMB, keep int) (int64, int) {
	if maxMB <= 0 {
		maxMB = auditDefaultMaxMB
		if v, err := strconv.Atoi(strings.TrimSpace(os.Getenv("SKY_AUDIT_MAX_MB"))); err == nil && v > 0 {
			maxMB = v
		}
	}
	if keep < 0 {
		keep = auditDefaultKeep
		if v, err := strconv.Atoi(strings.TrimSpace(os.Getenv("SKY_AUDIT_KEEP"))); err == nil && v >= 1 {
			keep = v
		}
	}
	return int64(maxMB) << 20, keep
}

// auditRotatedPath is the n-th older file of path (path.1 is the newest).
func auditRotatedPath(path string, n int) string { return path + "." + strconv.Itoa(n) }

// rotate moves the full file to path.1 (older files up by one, the oldest
// beyond keep removed) and starts an empty file. The chain goes on: the new
// file's first event links the last event of path.1. Called with s.mu held.
func (s *auditFileSink) rotate() error {
	if err := s.f.Sync(); err != nil {
		return err
	}
	_ = s.f.Close()
	s.f = nil
	if s.keep <= 0 {
		if err := os.Remove(s.path); err != nil && !os.IsNotExist(err) {
			return err
		}
	} else {
		_ = os.Remove(auditRotatedPath(s.path, s.keep))
		for i := s.keep - 1; i >= 1; i-- {
			if err := os.Rename(auditRotatedPath(s.path, i), auditRotatedPath(s.path, i+1)); err != nil && !os.IsNotExist(err) {
				return err
			}
		}
		if err := os.Rename(s.path, auditRotatedPath(s.path, 1)); err != nil {
			return err
		}
	}
	f, err := os.OpenFile(s.path, os.O_RDWR|os.O_CREATE|os.O_TRUNC, 0o600) // #nosec G304 -- the audit file the app names
	if err != nil {
		return err
	}
	s.f, s.size = f, 0
	logStructured("info", "audit.sink", "event", "audit.file_rotated", "path", s.path, "seq", s.seq)
	return nil
}

// auditRotatedFiles lists path's rotated files, oldest first, then path.
func auditRotatedFiles(path string) []string {
	n := 0
	for {
		if _, err := os.Stat(auditRotatedPath(path, n+1)); err != nil {
			break
		}
		n++
	}
	out := make([]string, 0, n+1)
	for i := n; i >= 1; i-- {
		out = append(out, auditRotatedPath(path, i))
	}
	return append(out, path)
}

// ── Store retention ──────────────────────────────────────────────────

const (
	auditDefaultRetentionDays = 400
	auditCheckpointTable      = "sky_audit_checkpoint"
	auditPruneBatch           = 500
)

// auditRetention resolves a store's retention: days > 0 from the code
// (withRetention), -1 for keepForever (no pruning), 0 for "not set in code":
// then SKY_AUDIT_RETENTION_DAYS, else 400 days. 0 means keep forever.
func auditRetention(days int) time.Duration {
	switch {
	case days > 0:
		return time.Duration(days) * 24 * time.Hour
	case days < 0:
		return 0
	}
	if v, err := strconv.Atoi(strings.TrimSpace(os.Getenv("SKY_AUDIT_RETENTION_DAYS"))); err == nil && v > 0 {
		return time.Duration(v) * 24 * time.Hour
	}
	return auditDefaultRetentionDays * 24 * time.Hour
}

func ensureAuditCheckpointTable(d *SkyDb) error {
	return runDDLOnce(d.conn, auditCheckpointTable, func() error {
		_, err := d.conn.Exec(`CREATE TABLE IF NOT EXISTS ` + auditCheckpointTable + ` (
		id INTEGER PRIMARY KEY,
		seq BIGINT NOT NULL,
		hash TEXT NOT NULL,
		sig TEXT NOT NULL
	)`)
		return err
	})
}

// auditCheckpointSig signs a checkpoint as the chain is signed: HMAC-SHA256
// under the sink's key, else SHA-256.
func auditCheckpointSig(key []byte, seq int64, hash string) string {
	msg := "sky-audit-checkpoint|" + strconv.FormatInt(seq, 10) + "|" + hash
	if len(key) > 0 {
		m := hmac.New(sha256.New, key)
		m.Write([]byte(msg))
		return hex.EncodeToString(m.Sum(nil))
	}
	sum := sha256.Sum256([]byte(msg))
	return hex.EncodeToString(sum[:])
}

// auditCheckpoint reads the checkpoint row, if any. A missing table is no
// checkpoint.
func auditCheckpoint(q interface {
	QueryRow(string, ...any) *sql.Row
}) (seq int64, hash, sig string, ok bool, err error) {
	row := q.QueryRow(`SELECT seq, hash, sig FROM ` + auditCheckpointTable + ` WHERE id = 1`)
	if e := row.Scan(&seq, &hash, &sig); e != nil {
		if errors.Is(e, sql.ErrNoRows) || strings.Contains(strings.ToLower(e.Error()), "no such table") ||
			strings.Contains(strings.ToLower(e.Error()), "does not exist") {
			return 0, "", "", false, nil
		}
		return 0, "", "", false, e
	}
	return seq, hash, sig, true, nil
}

// pruneAuditStore deletes at most batch of the oldest events written before
// cutoffMs, in one short transaction, and moves the checkpoint to the last
// deleted event. It never deletes the newest event, so the head of the chain
// stays in the table. It returns the number of rows deleted.
func pruneAuditStore(d *SkyDb, key []byte, cutoffMs int64, batch int) (n int, err error) {
	StackGuard()
	if err := ensureAuditCheckpointTable(d); err != nil {
		var denied ddlDenied
		if !errors.As(err, &denied) {
			return 0, err
		}
	}
	tx, err := d.conn.Begin()
	if err != nil {
		return 0, err
	}
	defer func() {
		if err != nil {
			_ = tx.Rollback()
		}
	}()
	if d.driver == "pgx" {
		if _, err = tx.Exec(`SELECT pg_advisory_xact_lock($1)`, int64(auditPgLockKey)); err != nil {
			return 0, err
		}
	}
	var head int64
	if e := tx.QueryRow(`SELECT seq FROM ` + auditTable + ` ORDER BY seq DESC LIMIT 1`).Scan(&head); e != nil {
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
	if _, err = tx.Exec(`DELETE FROM `+auditTable+` WHERE seq <= `+d.placeholders(1), lastSeq); err != nil {
		return 0, err
	}
	if _, err = tx.Exec(`DELETE FROM ` + auditCheckpointTable); err != nil {
		return 0, err
	}
	if _, err = tx.Exec(`INSERT INTO `+auditCheckpointTable+` (id, seq, hash, sig) VALUES (`+d.placeholders(4)+`)`,
		1, lastSeq, lastHash, auditCheckpointSig(key, lastSeq, lastHash)); err != nil {
		return 0, err
	}
	return n, tx.Commit()
}

// auditPruners runs one background pruner per database.
var auditPruners = struct {
	mu sync.Mutex
	m  map[*sql.DB]bool
}{m: map[*sql.DB]bool{}}

// auditPruneEvery is how often a pruner looks for expired rows.
var auditPruneEvery = time.Hour

// startAuditPruner starts the background pruner of a store sink with a
// retention. Each pass deletes batches of auditPruneBatch rows, with a short
// pause between them, so it never holds a long lock.
func startAuditPruner(s *auditStoreSink) {
	if s.retention <= 0 {
		return
	}
	auditPruners.mu.Lock()
	defer auditPruners.mu.Unlock()
	if auditPruners.m[s.db.conn] {
		return
	}
	auditPruners.m[s.db.conn] = true
	go func() {
		defer recoverGoroutine("audit pruner")
		t := time.NewTimer(30 * time.Second)
		defer t.Stop()
		for range t.C {
			cutoff := time.Now().Add(-s.retention).UnixMilli()
			total := 0
			for {
				n, err := pruneAuditStore(s.db, s.key, cutoff, auditPruneBatch)
				if err != nil {
					logStructured("warn", "audit.sink", "event", "audit.prune_failed", "error", redactSecretsInDSN(err.Error()))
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
			t.Reset(auditPruneEvery)
		}
	}()
}

// ── Merging floods ───────────────────────────────────────────────────

var (
	// auditFloodWindow: refused sign-ins from one address make at most one
	// event per window. 0 turns merging off (tests).
	auditFloodWindow = time.Minute
	// auditReadWindow: console reads by one session make one event per window.
	auditReadWindow = 5 * time.Minute
	// auditMergeCap bounds each merge map.
	auditMergeCap = 4096
)

// auditCoalescer merges repeated events per key: the first in a window is
// written, the rest are counted and written as one event (with the count)
// when the window ends. It is a bounded LRU.
type auditCoalescer struct {
	mu     sync.Mutex
	window time.Duration
	cap    int
	m      map[string]*list.Element
	lru    *list.List
	stop   chan struct{}
}

type auditMergeEntry struct {
	key     string
	last    time.Time
	pending int
	flush   func(n int)
}

func newAuditCoalescer(window time.Duration, capacity int) *auditCoalescer {
	if capacity <= 0 {
		capacity = 1
	}
	return &auditCoalescer{window: window, cap: capacity, m: map[string]*list.Element{}, lru: list.New()}
}

// admit says whether an event for key is written now. carried is the count
// of earlier merged events not yet written (written with this one). flush
// writes a merged count later.
func (c *auditCoalescer) admit(key string, flush func(n int)) (write bool, carried int) {
	if c.window <= 0 {
		return true, 0
	}
	now := time.Now()
	var evict []func()
	c.mu.Lock()
	if el, ok := c.m[key]; ok {
		e := el.Value.(*auditMergeEntry)
		c.lru.MoveToFront(el)
		e.flush = flush
		if now.Sub(e.last) >= c.window {
			carried, e.pending, e.last = e.pending, 0, now
			c.mu.Unlock()
			return true, carried
		}
		e.pending++
		c.startLocked()
		c.mu.Unlock()
		return false, 0
	}
	c.m[key] = c.lru.PushFront(&auditMergeEntry{key: key, last: now, flush: flush})
	for c.lru.Len() > c.cap {
		el := c.lru.Back()
		e := el.Value.(*auditMergeEntry)
		c.lru.Remove(el)
		delete(c.m, e.key)
		if e.pending > 0 {
			f, n := e.flush, e.pending
			evict = append(evict, func() { f(n) })
		}
	}
	c.mu.Unlock()
	for _, f := range evict {
		f()
	}
	return true, 0
}

// startLocked starts the flusher once (c.mu held).
func (c *auditCoalescer) startLocked() {
	if c.stop != nil {
		return
	}
	c.stop = make(chan struct{})
	stop := c.stop
	tick := c.window / 4
	if tick < 10*time.Millisecond {
		tick = 10 * time.Millisecond
	}
	go func() {
		defer recoverGoroutine("audit merge")
		t := time.NewTicker(tick)
		defer t.Stop()
		for {
			select {
			case <-stop:
				return
			case <-t.C:
				c.flushDue()
			}
		}
	}()
}

// flushDue writes the merged count of every key whose window has ended.
func (c *auditCoalescer) flushDue() {
	now := time.Now()
	var due []func()
	c.mu.Lock()
	for el := c.lru.Front(); el != nil; el = el.Next() {
		e := el.Value.(*auditMergeEntry)
		if e.pending > 0 && now.Sub(e.last) >= c.window {
			f, n := e.flush, e.pending
			e.pending, e.last = 0, now
			due = append(due, func() { f(n) })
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

var (
	auditMergeMu  sync.Mutex
	auditSignInMC *auditCoalescer
	auditReadMC   *auditCoalescer
)

func auditSignInMerge() *auditCoalescer {
	auditMergeMu.Lock()
	defer auditMergeMu.Unlock()
	if auditSignInMC == nil {
		auditSignInMC = newAuditCoalescer(auditFloodWindow, auditMergeCap)
	}
	return auditSignInMC
}

func auditReadMerge() *auditCoalescer {
	auditMergeMu.Lock()
	defer auditMergeMu.Unlock()
	if auditReadMC == nil {
		auditReadMC = newAuditCoalescer(auditReadWindow, auditMergeCap)
	}
	return auditReadMC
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
	auditSignInMC, auditReadMC = nil, nil
}

// auditSignInActions are the actions an anonymous client can repeat: their
// refusals are merged per client address.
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

// auditWithCount adds the count of the events one event stands for.
func auditWithCount(detail [][2]string, n int) [][2]string {
	out := make([][2]string, 0, len(detail)+1)
	for _, kv := range detail {
		if kv[0] != "count" {
			out = append(out, kv)
		}
	}
	return append(out, [2]string{"count", strconv.Itoa(n)})
}

// auditMerged decides whether a runtime event is written now. It returns
// write=false when the event is merged into a later one, and otherwise the
// detail to write (with a count when earlier events were merged into it).
// emit writes a merged count when the window ends.
func auditMerged(action, outcome, sessionKey, source string, detail [][2]string, emit func(detail [][2]string)) (bool, [][2]string) {
	var c *auditCoalescer
	var key string
	switch {
	case auditSignInActions[action] && outcome != "success":
		c, key = auditSignInMerge(), action+"|"+source
	case auditConsoleReads[action] && outcome == "success" && sessionKey != "":
		c, key = auditReadMerge(), action+"|"+sessionKey
	default:
		return true, detail
	}
	base := append([][2]string(nil), detail...)
	write, carried := c.admit(key, func(n int) {
		emit(append(auditWithCount(base, n), [2]string{"merged", "true"}))
	})
	if !write {
		return false, nil
	}
	if carried > 0 {
		return true, auditWithCount(detail, carried+1)
	}
	return true, detail
}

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
	return "a:" + actor + "|" + clientIPOf(r)
}
