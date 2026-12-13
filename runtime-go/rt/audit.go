//go:build !js

package rt

// audit.go — Std.Audit: typed, tamper-evident audit events (#410).
//
// An audit event says who did what, to what, when, from where and with what
// outcome. Telemetry is sampled and redacted, so it is not an audit trail.
// These events are never sampled and never dropped.
//
// THE CHAIN. Each sink keeps its own hash chain. An event's body is its
// fields, its sequence number in the sink and the hash of the event before
// it, written as canonical JSON (auditBody: fixed field order, strings made
// valid UTF-8 first, so the body re-reads to the same bytes). Its hash is
// SHA-256 of the body, or HMAC-SHA256 under the sink's key when one is set.
// A changed, removed, reordered or inserted event breaks the chain at that
// point, and auditVerify* names the first sequence number that does not
// verify. A plain SHA-256 chain shows tampering by anyone who cannot rewrite
// every later event as well; a key shows it also against someone who can
// rewrite the table but does not hold the key.
//
// SINKS. A store sink appends to the table sky_audit_events in a database
// (SQLite or PostgreSQL). Each batch is one transaction that reads the head
// of the chain and inserts after it. On PostgreSQL a transaction-scoped
// advisory lock orders the writers of every replica; on SQLite the primary
// key on seq refuses a second writer that read the same head, and the batch
// is retried. A JSON Lines sink appends one line per event to a file and
// syncs it before the event counts as written. One process writes one file.
//
// BACK-PRESSURE. A log has one writer goroutine and a bounded queue.
// Audit.record waits until the event is written to EVERY sink of the log.
// When the queue is full, the action's Pressure decides: FailAfter ms waits
// at most that long for room and then fails the record (and so the action)
// with the domain failure "audit" / "Backpressure"; Wait waits for room
// without a bound. An event is never dropped: it is written, or the caller
// gets an Err. A sink write that fails fails every event of the batch.

import (
	"bufio"
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"hash"
	"io"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

// auditGenesis is the "previous hash" of the first event of a chain.
const auditGenesis = "0000000000000000000000000000000000000000000000000000000000000000"

// auditTable is the store sink's table.
const auditTable = "sky_audit_events"

// Limits on one event. A field past its limit is refused (InvalidInput), not
// cut: a cut field would record something other than what happened.
const (
	auditMaxField      = 4096
	auditMaxDetail     = 64
	auditMaxDetailText = 16384
	auditMaxBatch      = 256
	auditDefaultQueue  = 1024
	auditMaxQueue      = 1 << 20
)

// auditDefaultFailAfter is the default Pressure: FailAfter 2000.
const auditDefaultFailAfter = 2 * time.Second

// auditBody is the hashed part of an event, in its canonical field order.
type auditBody struct {
	Seq       int64       `json:"seq"`
	Time      int64       `json:"time"`
	Actor     string      `json:"actor"`
	Action    string      `json:"action"`
	Target    string      `json:"target"`
	Outcome   string      `json:"outcome"`
	Source    string      `json:"source"`
	RequestID string      `json:"requestId"`
	Detail    [][2]string `json:"detail"`
	Prev      string      `json:"prev"`
}

// auditLine is one JSON Lines record: the body and its hash.
type auditLine struct {
	auditBody
	Hash string `json:"hash"`
}

// auditEvent is an event before a sink places it in its chain.
type auditEvent struct {
	Time      int64
	Actor     string
	Action    string
	Target    string
	Outcome   string
	Source    string
	RequestID string
	Detail    [][2]string
}

// auditOutcomes are the Outcome constructors, in Audit.sky's order.
var auditOutcomes = []string{"success", "failure", "denied"}

func auditFailure(kind int, code, msg string) any {
	retry := code == "Backpressure" || code == "SinkFailed"
	return ErrDomain(kind, msg, DomainFailure{Domain: "audit", Code: code, Retryable: retry, RetryAfterMs: -1})
}

// newAuditEvent checks and normalises an event. The time is set here, by the
// runtime, never by the caller.
func newAuditEvent(actor, action, target, outcome, source, requestID string, detail [][2]string) (auditEvent, any) {
	StackGuard()
	clean := func(s string) string { return strings.ToValidUTF8(s, "�") }
	ev := auditEvent{
		Time:      time.Now().UnixMilli(),
		Actor:     clean(actor),
		Action:    clean(action),
		Target:    clean(target),
		Outcome:   outcome,
		Source:    clean(source),
		RequestID: clean(requestID),
	}
	if strings.TrimSpace(ev.Actor) == "" {
		return ev, auditFailure(errKindInvalidInput, "InvalidEvent", "Audit.record: the actor is empty")
	}
	if strings.TrimSpace(ev.Action) == "" {
		return ev, auditFailure(errKindInvalidInput, "InvalidEvent", "Audit.record: the action is empty")
	}
	for name, v := range map[string]string{"actor": ev.Actor, "action": ev.Action, "target": ev.Target, "source": ev.Source, "requestId": ev.RequestID} {
		if len(v) > auditMaxField {
			return ev, auditFailure(errKindInvalidInput, "InvalidEvent",
				fmt.Sprintf("Audit.record: the %s is %d bytes, the limit is %d", name, len(v), auditMaxField))
		}
	}
	if ev.RequestID == "" {
		ev.RequestID = RequestIDFromContext(CurrentTraceContext())
	}
	if len(detail) > auditMaxDetail {
		return ev, auditFailure(errKindInvalidInput, "InvalidEvent",
			fmt.Sprintf("Audit.record: %d detail entries, the limit is %d", len(detail), auditMaxDetail))
	}
	// One entry per key, the last one wins (as a later withDetail does),
	// sorted by key so the body does not depend on the order of the calls.
	byKey := map[string]string{}
	for _, kv := range detail {
		byKey[clean(kv[0])] = clean(kv[1])
	}
	keys := make([]string, 0, len(byKey))
	for k := range byKey {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	ev.Detail = make([][2]string, 0, len(keys))
	for _, k := range keys {
		if k == "" || len(k) > auditMaxField || len(byKey[k]) > auditMaxDetailText {
			return ev, auditFailure(errKindInvalidInput, "InvalidEvent",
				"Audit.record: a detail key is empty or a detail entry is too long")
		}
		ev.Detail = append(ev.Detail, [2]string{k, byKey[k]})
	}
	return ev, nil
}

// auditHash is the chain hash of a body.
func auditHash(key []byte, body auditBody) (string, error) {
	StackGuard()

	b, err := json.Marshal(body)
	if err != nil {
		return "", err
	}
	var h hash.Hash
	if len(key) > 0 {
		h = hmac.New(sha256.New, key)
	} else {
		h = sha256.New()
	}
	h.Write(b)
	return hex.EncodeToString(h.Sum(nil)), nil
}

func (ev auditEvent) body(seq int64, prev string) auditBody {
	d := ev.Detail
	if d == nil {
		d = [][2]string{}
	}
	return auditBody{Seq: seq, Time: ev.Time, Actor: ev.Actor, Action: ev.Action, Target: ev.Target,
		Outcome: ev.Outcome, Source: ev.Source, RequestID: ev.RequestID, Detail: d, Prev: prev}
}

// ── Sinks ────────────────────────────────────────────────────────────

type auditSink interface {
	write(evs []auditEvent) error
	describe() string
}

// auditStoreSink appends to sky_audit_events in one database.
type auditStoreSink struct {
	db  *SkyDb
	key []byte
	// retention: rows older than this are pruned in the background (0 keeps
	// every row). See audit_bounds.go.
	retention time.Duration
}

func (s *auditStoreSink) describe() string { return "store " + auditTable }

func ensureAuditTable(d *SkyDb) error {
	StackGuard()

	return runDDLOnce(d.conn, auditTable, func() error {
		_, err := d.conn.Exec(`CREATE TABLE IF NOT EXISTS ` + auditTable + ` (
		seq BIGINT PRIMARY KEY,
		at_ms BIGINT NOT NULL,
		actor TEXT NOT NULL,
		action TEXT NOT NULL,
		target TEXT NOT NULL,
		outcome TEXT NOT NULL,
		source TEXT NOT NULL,
		request_id TEXT NOT NULL,
		detail TEXT NOT NULL,
		prev_hash TEXT NOT NULL,
		hash TEXT NOT NULL
	)`)
		return err
	})
}

// auditPgLockKey orders the audit writers of every replica on PostgreSQL.
const auditPgLockKey = 0x736b7961756474 // "skyaudt"

func (s *auditStoreSink) write(evs []auditEvent) error {
	StackGuard()
	if err := ensureAuditTable(s.db); err != nil {
		var denied ddlDenied
		if !errors.As(err, &denied) {
			return err
		}
	}
	var last error
	for attempt := 0; attempt < 50; attempt++ {
		err := s.writeOnce(evs)
		if err == nil {
			return nil
		}
		last = err
		if !auditRetryable(err) {
			return err
		}
		time.Sleep(time.Duration(attempt+1) * 5 * time.Millisecond)
	}
	return last
}

// auditRetryable recognises a lost race for the head of the chain: a second
// writer that inserted the same seq, or SQLite's busy database.
func auditRetryable(err error) bool {
	m := strings.ToLower(err.Error())
	return strings.Contains(m, "unique") || strings.Contains(m, "duplicate key") ||
		strings.Contains(m, "23505") || strings.Contains(m, "database is locked") ||
		strings.Contains(m, "sqlite_busy") || strings.Contains(m, "busy")
}

func (s *auditStoreSink) writeOnce(evs []auditEvent) (err error) {
	tx, err := s.db.conn.Begin()
	if err != nil {
		return err
	}
	defer func() {
		if err != nil {
			_ = tx.Rollback()
		}
	}()
	if s.db.driver == "pgx" {
		if _, err = tx.Exec(`SELECT pg_advisory_xact_lock($1)`, int64(auditPgLockKey)); err != nil {
			return err
		}
	}
	var seq int64
	prev := auditGenesis
	row := tx.QueryRow(`SELECT seq, hash FROM ` + auditTable + ` ORDER BY seq DESC LIMIT 1`)
	if e := row.Scan(&seq, &prev); e != nil {
		if !errors.Is(e, sql.ErrNoRows) {
			return e
		}
		seq, prev = 0, auditGenesis
		// An empty table after a prune continues from its checkpoint.
		cs, ch, _, ok, ce := auditCheckpoint(tx, s.db.driver)
		if ce != nil {
			// Never restart the chain at event 1 over a checkpoint that
			// could not be read.
			return ce
		}
		if ok {
			seq, prev = cs, ch
		}
	}
	q := fmt.Sprintf(`INSERT INTO %s (seq, at_ms, actor, action, target, outcome, source, request_id, detail, prev_hash, hash) VALUES (%s)`, // #nosec G201 -- a fixed table name and dialect placeholders; values are bound parameters
		auditTable, s.db.placeholders(11))
	for _, ev := range evs {
		seq++
		body := ev.body(seq, prev)
		h, e := auditHash(s.key, body)
		if e != nil {
			return e
		}
		detail, e := json.Marshal(body.Detail)
		if e != nil {
			return e
		}
		if _, err = tx.Exec(q, seq, ev.Time, ev.Actor, ev.Action, ev.Target, ev.Outcome, ev.Source,
			ev.RequestID, string(detail), prev, h); err != nil {
			return err
		}
		prev = h
	}
	return tx.Commit()
}

// auditFileSink appends JSON Lines to one file.
type auditFileSink struct {
	path string
	key  []byte
	mu   sync.Mutex
	f    *os.File
	seq  int64
	prev string
	size int64
	// maxBytes is the size at which the file rotates (0: never); keep is
	// the number of rotated files kept (audit_bounds.go).
	maxBytes int64
	keep     int
}

func (s *auditFileSink) describe() string { return "jsonLines " + s.path }

// auditFiles keeps one writer per file in this process: two Logs that name
// the same file share its chain instead of forking it.
var auditFiles = struct {
	mu sync.Mutex
	m  map[string]*auditFileSink
}{m: map[string]*auditFileSink{}}

// openAuditFile opens a file sink with the default rotation (SKY_AUDIT_MAX_MB
// / SKY_AUDIT_KEEP, else 64 MB and 5 files).
func openAuditFile(path string, key []byte) (*auditFileSink, error) {
	maxBytes, keep, err := auditFileLimits(0, 0)
	if err != nil {
		return nil, err
	}
	return openAuditFileWith(path, key, maxBytes, keep)
}

// openAuditFileWith opens a file sink that rotates at maxBytes and keeps
// keep rotated files. The first opener of a path sets its limits.
func openAuditFileWith(path string, key []byte, maxBytes int64, keep int) (*auditFileSink, error) {
	StackGuard()
	if strings.TrimSpace(path) == "" {
		return nil, errors.New("the file path is empty")
	}
	abs, err := filepath.Abs(path)
	if err != nil {
		return nil, err
	}
	auditFiles.mu.Lock()
	defer auditFiles.mu.Unlock()
	if s, ok := auditFiles.m[abs]; ok {
		if !hmac.Equal(s.key, key) {
			return nil, errors.New("the file " + abs + " is already open in this process with another key")
		}
		return s, nil
	}
	if err := os.MkdirAll(filepath.Dir(abs), 0o700); err != nil {
		return nil, err
	}
	f, err := os.OpenFile(abs, os.O_RDWR|os.O_CREATE, 0o600) // #nosec G304 -- the audit file the app names
	if err != nil {
		return nil, err
	}
	seq, prev, size, err := auditFileHead(f)
	if err != nil {
		f.Close()
		return nil, err
	}
	// An empty file next to a rotated one (a restart right after a
	// rotation) continues the chain of the newest rotated file.
	if size == 0 {
		if rf, e := os.OpenFile(auditRotatedPath(abs, 1), os.O_RDWR, 0o600); e == nil { // #nosec G304 -- the audit file the app names
			rs, rp, _, he := auditFileHead(rf)
			rf.Close()
			if he != nil {
				f.Close()
				return nil, he
			}
			seq, prev = rs, rp
		}
	}
	s := &auditFileSink{path: abs, key: key, f: f, seq: seq, prev: prev, size: size, maxBytes: maxBytes, keep: keep}
	auditFiles.m[abs] = s
	return s, nil
}

// auditFileHead reads the last complete line of an audit file. A last line
// with no newline is a write that never finished (its event was never
// acknowledged), so the file is cut back to the end of the last full line.
func auditFileHead(f *os.File) (seq int64, prev string, size int64, err error) {
	st, err := f.Stat()
	if err != nil {
		return 0, "", 0, err
	}
	size = st.Size()
	if size == 0 {
		return 0, auditGenesis, 0, nil
	}
	// Read backwards in blocks until the last two newlines are found.
	const block = 64 << 10
	var tail []byte
	end := size
	for end > 0 {
		start := end - block
		if start < 0 {
			start = 0
		}
		buf := make([]byte, end-start)
		if _, err := f.ReadAt(buf, start); err != nil && err != io.EOF {
			return 0, "", 0, err
		}
		tail = append(buf, tail...)
		end = start
		if strings.Count(string(tail), "\n") >= 2 || end == 0 {
			break
		}
	}
	text := string(tail)
	full := strings.LastIndexByte(text, '\n')
	if full < 0 {
		// No complete line at all: the first write never finished.
		if err := f.Truncate(0); err != nil {
			return 0, "", 0, err
		}
		return 0, auditGenesis, 0, nil
	}
	if full != len(text)-1 {
		cut := size - int64(len(text)-1-full)
		if err := f.Truncate(cut); err != nil {
			return 0, "", 0, err
		}
		size = cut
		text = text[:full+1]
	}
	lines := strings.Split(strings.TrimRight(text, "\n"), "\n")
	var l auditLine
	if err := json.Unmarshal([]byte(lines[len(lines)-1]), &l); err != nil {
		return 0, "", 0, fmt.Errorf("the last line of the audit file does not read: %v", err)
	}
	return l.Seq, l.Hash, size, nil
}

func (s *auditFileSink) write(evs []auditEvent) error {
	StackGuard()
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.f == nil {
		return errors.New("the audit file is closed")
	}
	if err := s.reopenIfMoved(); err != nil {
		return err
	}
	var buf strings.Builder
	seq, prev := s.seq, s.prev
	for _, ev := range evs {
		seq++
		body := ev.body(seq, prev)
		h, err := auditHash(s.key, body)
		if err != nil {
			return err
		}
		b, err := json.Marshal(auditLine{auditBody: body, Hash: h})
		if err != nil {
			return err
		}
		buf.Write(b)
		buf.WriteByte('\n')
		prev = h
	}
	if s.maxBytes > 0 && s.size > 0 && s.size+int64(buf.Len()) > s.maxBytes {
		if err := s.rotate(); err != nil {
			// Keep writing to the file held (a little over the cap) and try
			// again on a later write: a failed rotation must not refuse every
			// audited action until a restart.
			logStructured("warn", "audit.sink", "event", "audit.rotate_failed", "path", s.path, "error", err.Error())
			if e := s.reopenIfMoved(); e != nil {
				return e
			}
		}
	}
	n, err := s.f.WriteAt([]byte(buf.String()), s.size)
	if err == nil {
		err = s.f.Sync()
	}
	if err != nil {
		// Cut a partial write back, so the file still ends on a full line.
		_ = s.f.Truncate(s.size)
		return err
	}
	s.size += int64(n)
	s.seq, s.prev = seq, prev
	return nil
}

// reopenIfMoved opens the path again when the file this sink holds is no
// longer at it (removed, or rotated away by a log rotator). Writing on to
// the old file would put events where no reader looks. When the held file
// was moved to path.1 (a rotator using the built-in names), an empty file at
// the path continues this sink's chain, and verify reads path.1 then path as
// one chain. A removed file starts a new chain at event 1; a file put back at
// the path continues its own chain.
func (s *auditFileSink) reopenIfMoved() error {
	held, err := s.f.Stat()
	if err != nil {
		return err
	}
	if now, err := os.Stat(s.path); err == nil && os.SameFile(held, now) {
		return nil
	}
	rotated := false
	if r1, err := os.Stat(auditRotatedPath(s.path, 1)); err == nil && os.SameFile(held, r1) {
		rotated = true
	}
	f, err := os.OpenFile(s.path, os.O_RDWR|os.O_CREATE, 0o600) // #nosec G304 -- the audit file the app names
	if err != nil {
		return err
	}
	seq, prev, size, err := auditFileHead(f)
	if err != nil {
		f.Close()
		return err
	}
	_ = s.f.Close()
	if size == 0 && rotated {
		seq, prev = s.seq, s.prev
	}
	s.f, s.seq, s.prev, s.size = f, seq, prev, size
	logStructured("warn", "audit.sink", "event", "audit.file_reopened", "path", s.path, "seq", seq)
	return nil
}

// ── The log: queue, writer, pressure ─────────────────────────────────

type auditPressure struct {
	wait      bool
	failAfter time.Duration
}

type auditPending struct {
	ev   auditEvent
	done chan error
}

// auditLog is the runtime value of a Std.Audit `Log`.
type auditLog struct {
	sinks    []auditSink
	queue    chan *auditPending
	slots    chan struct{}
	exact    map[string]auditPressure
	prefixes []auditPrefix
	def      auditPressure
	started  atomic.Bool
	// written counts events written to every sink (tests, the load test).
	written atomic.Int64
	// failed is true while the last write to the sinks failed: a merged
	// event does not count as written then (auditMerged).
	failed atomic.Bool
}

type auditPrefix struct {
	prefix string
	p      auditPressure
}

func newAuditLog(queueCap int) *auditLog {
	if queueCap <= 0 {
		queueCap = auditDefaultQueue
	}
	return &auditLog{
		exact: map[string]auditPressure{},
		def:   auditPressure{failAfter: auditDefaultFailAfter},
		queue: make(chan *auditPending, queueCap),
		slots: make(chan struct{}, queueCap),
	}
}

// pressureFor finds an action's Pressure: an exact name, else the longest
// matching "prefix.*" pattern, else the log's default.
func (l *auditLog) pressureFor(action string) auditPressure {
	if p, ok := l.exact[action]; ok {
		return p
	}
	best, found := auditPressure{}, -1
	for _, pp := range l.prefixes {
		if strings.HasPrefix(action, pp.prefix) && len(pp.prefix) > found {
			best, found = pp.p, len(pp.prefix)
		}
	}
	if found >= 0 {
		return best
	}
	return l.def
}

func (l *auditLog) setPressure(pattern string, p auditPressure) error {
	switch {
	case pattern == "*":
		l.def = p
	case strings.HasSuffix(pattern, ".*"):
		prefix := strings.TrimSuffix(pattern, "*")
		for i := range l.prefixes {
			if l.prefixes[i].prefix == prefix {
				l.prefixes[i].p = p // a later call for the same pattern wins
				return nil
			}
		}
		l.prefixes = append(l.prefixes, auditPrefix{prefix, p})
	case strings.Contains(pattern, "*") || strings.TrimSpace(pattern) == "":
		return fmt.Errorf("the action pattern %q is not an action name, `prefix.*` or `*`", pattern)
	default:
		l.exact[pattern] = p
	}
	return nil
}

func (l *auditLog) start() {
	if !l.started.CompareAndSwap(false, true) {
		return
	}
	go l.run()
}

// run is the log's one writer. It takes the next event, gathers what else is
// queued (up to auditMaxBatch), writes the batch to every sink, and answers
// every waiting record.
func (l *auditLog) run() {
	defer recoverGoroutine("audit writer")
	for first := range l.queue {
		batch := []*auditPending{first}
	gather:
		for len(batch) < auditMaxBatch {
			select {
			case p := <-l.queue:
				batch = append(batch, p)
			default:
				break gather
			}
		}
		evs := make([]auditEvent, len(batch))
		for i, p := range batch {
			evs[i] = p.ev
		}
		var err error
		for _, s := range l.sinks {
			if e := s.write(evs); e != nil {
				err = fmt.Errorf("%s: %v", s.describe(), redactSecretsInDSN(e.Error()))
				break
			}
		}
		l.failed.Store(err != nil)
		if err == nil {
			l.written.Add(int64(len(batch)))
		} else {
			logStructured("error", "audit.sink", "event", "audit.write_failed",
				"events", len(batch), "error", err.Error())
		}
		for _, p := range batch {
			p.done <- err
		}
	}
}

// auditTicket is a reserved place in a log's queue. A caller that must not
// act without its event reserves first, acts, then records with the ticket:
// back-pressure then refuses the action BEFORE it runs, never after.
type auditTicket struct {
	l    *auditLog
	used bool
}

// reserve takes a place in the queue under the action's Pressure. It
// returns a Sky Error value when the queue stays full.
func (l *auditLog) reserve(action string) (*auditTicket, any) {
	StackGuard()
	if len(l.sinks) == 0 {
		return nil, auditFailure(errKindInvalidInput, "NoSink", "Audit.record: the log has no sink")
	}
	l.start()
	pr := l.pressureFor(action)
	if pr.wait {
		l.slots <- struct{}{}
		return &auditTicket{l: l}, nil
	}
	select {
	case l.slots <- struct{}{}:
		return &auditTicket{l: l}, nil
	default:
	}
	if pr.failAfter <= 0 {
		return nil, auditBackpressure(action, 0)
	}
	t := time.NewTimer(pr.failAfter)
	defer t.Stop()
	select {
	case l.slots <- struct{}{}:
		return &auditTicket{l: l}, nil
	case <-t.C:
		return nil, auditBackpressure(action, pr.failAfter)
	}
}

// release gives the place back without an event (the action did not run).
func (t *auditTicket) release() {
	if t == nil || t.used {
		return
	}
	t.used = true
	<-t.l.slots
}

// record writes the event with the reserved place and waits until every
// sink has it. It returns nil, or a Sky Error value.
func (t *auditTicket) record(ev auditEvent) any {
	if t.used {
		return auditFailure(errKindInvalidInput, "InvalidEvent", "Audit.record: the ticket was used")
	}
	t.used = true
	defer func() { <-t.l.slots }()
	p := &auditPending{ev: ev, done: make(chan error, 1)}
	t.l.queue <- p // room is reserved: slots and queue have one capacity
	if err := <-p.done; err != nil {
		return auditFailure(errKindUnavailable, "SinkFailed",
			"Audit.record: the event was not written ("+err.Error()+"); the action must not go ahead")
	}
	return nil
}

// record queues one event and waits until every sink has written it. It
// returns nil, or a Sky Error value.
func (l *auditLog) record(ev auditEvent) any {
	t, e := l.reserve(ev.Action)
	if e != nil {
		return e
	}
	return t.record(ev)
}

func auditBackpressure(action string, waited time.Duration) any {
	f := DomainFailure{Domain: "audit", Code: "Backpressure", Retryable: true, RetryAfterMs: -1}.
		With("action", action).With("waitedMs", strconv.FormatInt(waited.Milliseconds(), 10))
	return ErrDomain(errKindUnavailable,
		"Audit.record: the audit queue is full, so the action "+strconv.Quote(action)+
			" does not go ahead (no event is dropped)", f)
}

// ── The process's built-in log ───────────────────────────────────────

// auditInstalled is the log Audit.install names. The runtime's own events
// (the Sky Console, Std.Auth) go to it.
var auditInstalled atomic.Pointer[auditLog]

// auditDefaultFilePath is the file SKY_AUDIT_PATH names (empty: none).
func auditDefaultFilePath() string {
	return strings.TrimSpace(os.Getenv("SKY_AUDIT_PATH"))
}

// auditBuiltIn writes one of the runtime's own events: to the installed
// log, else to the process default (audit_bounds.go: stdout, or the
// SKY_AUDIT_PATH file). It returns nil or a Sky Error value; the caller
// fails its action on an error.
func auditBuiltIn(db *SkyDb, actor, action, target, outcome, source string, detail [][2]string) any {
	StackGuard()
	if strings.TrimSpace(actor) == "" {
		actor = "anonymous"
	}
	ev, e := newAuditEvent(actor, action, target, outcome, source, "", detail)
	if e != nil {
		return e
	}
	return auditLogFor(db).record(ev)
}

// auditAround runs an action of the runtime's own with its event: a place in
// the queue is reserved first, so back-pressure refuses the action before it
// runs; then the action runs; then describe turns its Result into the event,
// which is written before the action's Result is returned. When the write
// fails the Result is the audit Err (the action's effect, if any, stays, and
// the error says so). A refused sign-in from an address that already has
// one in this minute is merged (auditMerged): it is counted, and written
// with the count when the minute ends.
func auditAround(db *SkyDb, action string, run func() any, describe func(res any) auditFields) any {
	StackGuard()

	l := auditLogFor(db)
	t, e := l.reserve(action)
	if e != nil {
		return Err[any, any](e)
	}
	res := run()
	f := describe(res)
	if strings.TrimSpace(f.actor) == "" {
		f.actor = "anonymous"
	}
	// The merge key of a refused sign-in is the account as Std.Auth's limit
	// counts it (auditAccountKey), so every spelling of one email (case,
	// spaces) is one key and, when it names no account, one tag.
	accountKey := f.actor
	if action == "auth.signIn" && f.outcome != "success" {
		accountKey = auditAccountKey(f.actor)
		f.actor = auditLoginActor(f.actor, f.exists)
	}
	named := action == "auth.signIn" && f.outcome != "success" && f.failures > auditNamedFailures
	write, detail, done := auditMerged(l, action, f.outcome, f.actor, accountKey, f.target, "", f.source, named, f.detail)
	if !write {
		t.release()
		return res
	}
	ev, e := newAuditEvent(f.actor, action, f.target, f.outcome, f.source, "", detail)
	if e != nil {
		done(false)
		t.release()
		return Err[any, any](e)
	}
	if e := t.record(ev); e != nil {
		done(false)
		return Err[any, any](e)
	}
	done(true)
	return res
}

// auditEmitMerged writes the event that stands for a merged run of events.
// It returns nil or a Sky Error value; the caller (the merge goroutine)
// retries a failed one (auditMerged).
func auditEmitMerged(l *auditLog, actor, action, target, outcome, source, requestID string, detail [][2]string) any {
	ev, e := newAuditEvent(actor, action, target, outcome, source, requestID, detail)
	if e == nil {
		e = l.record(ev)
	}
	return e
}

// auditFields is what an action's Result says about its event.
type auditFields struct {
	actor, target, outcome, source string
	detail                         [][2]string
	// exists: the actor names an existing account (a refused auth.signIn
	// writes the typed id as text only then; auditLoginActor).
	exists bool
	// failures: the account's failed sign-ins in the limit window, this one
	// included (Std.Auth's own exact count). A refused auth.signIn past
	// auditNamedFailures is its own named event (auditMerged).
	failures int
}

// auditOutcomeOf maps a Task Result to an outcome: Ok is success, a
// PermissionDenied is denied, any other Err is failure.
func auditOutcomeOf(res any) string {
	tag, _, errVal := anyResultView(res)
	if tag == 0 {
		return "success"
	}
	if k, ok := errorKindTagOf(errVal); ok && k == errKindPermissionDenied {
		return "denied"
	}
	return "failure"
}

// auditLogFor is the log the runtime's own events go to: the installed log,
// else the process default (audit_bounds.go). The database an action was
// given is no longer a sink by default (v0.34.2): a table is written only
// when the app installs a log that names it.
func auditLogFor(_ *SkyDb) *auditLog {
	if l := auditInstalled.Load(); l != nil {
		return l
	}
	return auditDefault()
}

// auditBrokenSink is the SKY_AUDIT_PATH file when it could not open. Every
// write fails, so an action that must be audited does not go ahead.
type auditBrokenSink struct{ err error }

func (b auditBrokenSink) describe() string { return "jsonLines " + auditDefaultFilePath() }
func (b auditBrokenSink) write([]auditEvent) error {
	return fmt.Errorf("cannot open the audit file SKY_AUDIT_PATH names (%v); make it writable, or unset SKY_AUDIT_PATH to write audit events to stdout", b.err)
}

// ── Verification ─────────────────────────────────────────────────────

// auditVerdict is the result of a chain check: ok with the count and head,
// or the first seq that does not verify and why.
type auditVerdict struct {
	ok     bool
	events int64
	head   string
	atSeq  int64
	reason string
}

func (v auditVerdict) sky() any {
	if v.ok {
		return SkyADT{Tag: 0, SkyName: "Intact", Fields: []any{int(v.events), v.head}}
	}
	return SkyADT{Tag: 1, SkyName: "Broken", Fields: []any{int(v.atSeq), v.reason}}
}

// auditChecker walks a chain in order.
type auditChecker struct {
	key  []byte
	seq  int64
	prev string
}

func (c *auditChecker) next(body auditBody, got string) (bool, string) {
	want := c.seq + 1
	switch {
	case body.Seq != want:
		return false, fmt.Sprintf("expected event %d, found event %d (an event is missing or out of order)", want, body.Seq)
	case body.Prev != c.prev:
		return false, "the previous-hash field does not match the event before it"
	}
	if body.Detail == nil {
		body.Detail = [][2]string{}
	}
	h, err := auditHash(c.key, body)
	if err != nil {
		return false, err.Error()
	}
	if !hmac.Equal([]byte(h), []byte(got)) {
		return false, "the hash does not match the event's content (the event was changed)"
	}
	c.seq, c.prev = body.Seq, got
	return true, ""
}

// verifyAuditFile checks a file's chain, and the files it rotated into
// (path.N … path.1, oldest first) before it: the chain runs across them.
// The oldest kept file may start after event 1 (the files before it were
// rotated away); with no rotated file the chain must start at event 1.
func verifyAuditFile(path string, key []byte) (auditVerdict, error) {
	StackGuard()
	if _, err := os.Stat(path); err != nil {
		return auditVerdict{}, err
	}
	files := auditRotatedFiles(path)
	c := &auditChecker{key: key, prev: auditGenesis}
	first := true
	for _, p := range files {
		f, err := os.Open(p) // #nosec G304 -- the audit file the app names
		if err != nil {
			return auditVerdict{}, err
		}
		r := bufio.NewReaderSize(f, 64<<10)
		for {
			line, err := r.ReadString('\n')
			if len(line) > 0 {
				if !strings.HasSuffix(line, "\n") {
					f.Close()
					return auditVerdict{atSeq: c.seq + 1, reason: "the last line of " + p + " is incomplete"}, nil
				}
				var l auditLine
				if e := json.Unmarshal([]byte(line), &l); e != nil {
					f.Close()
					return auditVerdict{atSeq: c.seq + 1, reason: "a line of " + p + " is not an audit event: " + e.Error()}, nil
				}
				if first && len(files) > 1 && l.Seq > 1 {
					// The start of the oldest kept file: its link to the
					// event before it is the rotated-away file's.
					c.seq, c.prev = l.Seq-1, l.Prev
				}
				first = false
				if ok, why := c.next(l.auditBody, l.Hash); !ok {
					f.Close()
					return auditVerdict{atSeq: c.seq + 1, reason: why}, nil
				}
			}
			if err == io.EOF {
				break
			}
			if err != nil {
				f.Close()
				return auditVerdict{}, err
			}
		}
		f.Close()
	}
	return auditVerdict{ok: true, events: c.seq, head: c.prev}, nil
}

// verifyAuditStore checks the table's chain. After a prune it starts from
// the checkpoint (the seq and hash of the last deleted event), whose
// signature must check under the same key.
func verifyAuditStore(d *SkyDb, key []byte) (auditVerdict, error) {
	StackGuard()
	if err := ensureAuditTable(d); err != nil {
		var denied ddlDenied
		if !errors.As(err, &denied) {
			return auditVerdict{}, err
		}
	}
	// The checkpoint and the rows are read in one transaction (REPEATABLE
	// READ on PostgreSQL, one read snapshot on SQLite), so a prune between
	// the two reads cannot make an intact chain look broken.
	opts := &sql.TxOptions{ReadOnly: true}
	if d.driver == "pgx" {
		opts.Isolation = sql.LevelRepeatableRead
	}
	tx, err := d.conn.BeginTx(context.Background(), opts)
	if err != nil && d.driver != "pgx" {
		tx, err = d.conn.Begin() // a driver with no read-only option
	}
	if err != nil {
		return auditVerdict{}, err
	}
	defer func() { _ = tx.Rollback() }()
	c := &auditChecker{key: key, prev: auditGenesis}
	cs, ch, sig, ok, err := auditCheckpoint(tx, d.driver)
	if err != nil {
		return auditVerdict{}, err
	}
	if ok {
		if !hmac.Equal([]byte(sig), []byte(auditCheckpointSig(key, cs, ch))) {
			return auditVerdict{atSeq: cs, reason: "the checkpoint does not verify (it was changed, or another key signed it)"}, nil
		}
		c.seq, c.prev = cs, ch
	}
	rows, err := tx.Query(`SELECT seq, at_ms, actor, action, target, outcome, source, request_id, detail, prev_hash, hash FROM ` +
		auditTable + ` ORDER BY seq`)
	if err != nil {
		return auditVerdict{}, err
	}
	defer rows.Close()
	for rows.Next() {
		var b auditBody
		var detail, h string
		if err := rows.Scan(&b.Seq, &b.Time, &b.Actor, &b.Action, &b.Target, &b.Outcome, &b.Source,
			&b.RequestID, &detail, &b.Prev, &h); err != nil {
			return auditVerdict{}, err
		}
		if e := json.Unmarshal([]byte(detail), &b.Detail); e != nil {
			return auditVerdict{atSeq: c.seq + 1, reason: "the detail column is not a list of pairs"}, nil
		}
		if ok, why := c.next(b, h); !ok {
			return auditVerdict{atSeq: c.seq + 1, reason: why}, nil
		}
	}
	if err := rows.Err(); err != nil {
		return auditVerdict{}, err
	}
	return auditVerdict{ok: true, events: c.seq, head: c.prev}, nil
}

// ── Kernels ──────────────────────────────────────────────────────────

// auditLogName is the constructor of Audit.sky's opaque `Log`.
const auditLogName = "Log__Internal"

func boxAuditLog(l *auditLog) SkyADT {
	return SkyADT{Tag: 0, SkyName: auditLogName, Fields: []any{l}}
}

func asAuditLog(v any) (*auditLog, any) {
	if adt, ok := v.(SkyADT); ok && adt.SkyName == auditLogName && len(adt.Fields) == 1 {
		if l, ok := adt.Fields[0].(*auditLog); ok && l != nil {
			return l, nil
		}
	}
	return nil, ErrInvalidInput(fmt.Sprintf("Std.Audit: expected a Log, got %T", stackShallow(v)))
}

// auditKey reads a sink's optional key (Maybe Secret).
func auditKey(maybeKey any) ([]byte, any) {
	tag, v := anyMaybeView(maybeKey)
	if tag != 0 {
		return nil, nil
	}
	k := secretReveal(v)
	if len(k) < 32 {
		return nil, auditFailure(errKindInvalidInput, "WeakKey",
			"Audit.withKey: the key must be 32 bytes or more")
	}
	return []byte(k), nil
}

// Audit_newLog : Int -> Task Error Log
func Audit_newLog(queueArg any) any {
	spaForgeKernel("Audit_newLog")
	return func() any {
		n := AsInt(queueArg)
		if n < 0 || n > auditMaxQueue {
			return Err[any, any](auditFailure(errKindInvalidInput, "InvalidSetting",
				fmt.Sprintf("Audit.withQueue: the queue holds 1 to %d events, not %d", auditMaxQueue, n)))
		}
		return Ok[any, any](boxAuditLog(newAuditLog(n)))
	}
}

// Audit_addStore : Log -> Db -> Maybe Secret -> Int -> Int -> Task Error Log
// (retention mode: 0 not set (SKY_AUDIT_RETENTION_DAYS, else 400 days),
// 1 withRetention days, 2 keepForever; then the days). The mode keeps the
// runtime's own "not set" and "forever" values out of reach of user code: a
// withRetention of 0 or less is refused.
func Audit_addStore(logArg, dbArg, keyArg, modeArg, daysArg any) any {
	spaForgeKernel("Audit_addStore")
	return func() any {
		l, e := asAuditLog(logArg)
		if e != nil {
			return Err[any, any](e)
		}
		d, ok := dbArg.(*SkyDb)
		if !ok || d == nil {
			return Err[any, any](ErrInvalidInput("Audit.store: not a Db"))
		}
		key, e := auditKey(keyArg)
		if e != nil {
			return Err[any, any](e)
		}
		days := auditRetentionUnset
		switch AsInt(modeArg) {
		case 1:
			days = AsInt(daysArg)
			if days < 1 || days > auditMaxRetentionDays {
				return Err[any, any](auditFailure(errKindInvalidInput, "InvalidSetting",
					fmt.Sprintf("Audit.withRetention: keep 1 to %d days, not %d (keepForever keeps every row)", auditMaxRetentionDays, days)))
			}
		case 2:
			days = auditRetentionForever
		}
		if err := ensureAuditTable(d); err != nil {
			var denied ddlDenied
			if !errors.As(err, &denied) {
				return Err[any, any](auditFailure(errKindUnavailable, "SinkFailed", "Audit.store: "+err.Error()))
			}
		}
		if err := ensureAuditCheckpointTable(d); err != nil {
			var denied ddlDenied
			if !errors.As(err, &denied) {
				return Err[any, any](auditFailure(errKindUnavailable, "SinkFailed", "Audit.store: "+err.Error()))
			}
		}
		retention, err := auditRetention(days)
		if err != nil {
			return Err[any, any](auditFailure(errKindInvalidInput, "InvalidSetting", "Audit.store: "+err.Error()))
		}
		s := &auditStoreSink{db: &SkyDb{conn: d.conn, name: d.name, driver: d.driver}, key: key, retention: retention}
		if err := auditRegisterStore(s); err != nil {
			return Err[any, any](auditFailure(errKindInvalidInput, "InvalidSetting", "Audit.store: "+err.Error()))
		}
		l.sinks = append(l.sinks, s)
		return Ok[any, any](boxAuditLog(l))
	}
}

// Audit_addFile : Log -> String -> Maybe Secret -> Bool -> Int -> Int -> Task Error Log
// (rotation set in code, then the size cap in MB and the rotated files kept;
// not set: SKY_AUDIT_MAX_MB / SKY_AUDIT_KEEP, else 64 MB and 5 files).
func Audit_addFile(logArg, pathArg, keyArg, setArg, maxMbArg, keepArg any) any {
	spaForgeKernel("Audit_addFile")
	return func() any {
		l, e := asAuditLog(logArg)
		if e != nil {
			return Err[any, any](e)
		}
		key, e := auditKey(keyArg)
		if e != nil {
			return Err[any, any](e)
		}
		maxMB, keep := 0, 0
		if AsBool(setArg) {
			maxMB, keep = AsInt(maxMbArg), AsInt(keepArg)
			if maxMB < 1 || maxMB > auditMaxRotationMB || keep < 1 || keep > auditMaxRotationFiles {
				return Err[any, any](auditFailure(errKindInvalidInput, "InvalidSetting",
					fmt.Sprintf("Audit.withRotation: the size cap is 1 MB or more and the kept files 1 to 1000, not %d MB and %d files", maxMB, keep)))
			}
		}
		maxBytes, keepN, err := auditFileLimits(maxMB, keep)
		if err != nil {
			return Err[any, any](auditFailure(errKindInvalidInput, "InvalidSetting", "Audit.jsonLines: "+err.Error()))
		}
		s, err := openAuditFileWith(AsString(pathArg), key, maxBytes, keepN)
		if err != nil {
			return Err[any, any](auditFailure(errKindIo, "SinkFailed", "Audit.jsonLines: "+err.Error()))
		}
		l.sinks = append(l.sinks, s)
		return Ok[any, any](boxAuditLog(l))
	}
}

// Audit_setPressure : Log -> String -> Bool -> Int -> Task Error Log
// (wait, failAfterMs). The pattern "*" sets the default.
func Audit_setPressure(logArg, patternArg, waitArg, msArg any) any {
	spaForgeKernel("Audit_setPressure")
	return func() any {
		l, e := asAuditLog(logArg)
		if e != nil {
			return Err[any, any](e)
		}
		ms := AsInt(msArg)
		if ms < 0 {
			return Err[any, any](auditFailure(errKindInvalidInput, "InvalidSetting",
				"Audit.withPressure: FailAfter takes 0 or more milliseconds"))
		}
		p := auditPressure{wait: AsBool(waitArg), failAfter: time.Duration(ms) * time.Millisecond}
		if err := l.setPressure(AsString(patternArg), p); err != nil {
			return Err[any, any](auditFailure(errKindInvalidInput, "InvalidSetting", "Audit.withPressure: "+err.Error()))
		}
		return Ok[any, any](boxAuditLog(l))
	}
}

// Audit_record : Log -> String -> String -> String -> Int -> String -> String
//
//	-> List ( String, String ) -> Task Error ()
//
// (actor, action, target, outcome tag, source, request id, detail).
func Audit_record(logArg, actorArg, actionArg, targetArg, outcomeArg, sourceArg, reqArg, detailArg any) any {
	spaForgeKernel("Audit_record")
	return func() any {
		l, e := asAuditLog(logArg)
		if e != nil {
			return Err[any, any](e)
		}
		tag := AsInt(outcomeArg)
		if tag < 0 || tag >= len(auditOutcomes) {
			return Err[any, any](ErrInvalidInput("Audit.record: unknown outcome"))
		}
		var detail [][2]string
		for _, it := range AsList(detailArg) {
			t := AsTuple2(it)
			detail = append(detail, [2]string{AsString(t.V0), AsString(t.V1)})
		}
		ev, e := newAuditEvent(AsString(actorArg), AsString(actionArg), AsString(targetArg),
			auditOutcomes[tag], AsString(sourceArg), AsString(reqArg), detail)
		if e != nil {
			return Err[any, any](e)
		}
		if e := l.record(ev); e != nil {
			return Err[any, any](e)
		}
		return Ok[any, any](struct{}{})
	}
}

// Audit_install : Log -> Task Error ()
func Audit_install(logArg any) any {
	spaForgeKernel("Audit_install")
	return func() any {
		l, e := asAuditLog(logArg)
		if e != nil {
			return Err[any, any](e)
		}
		if len(l.sinks) == 0 {
			return Err[any, any](auditFailure(errKindInvalidInput, "NoSink", "Audit.install: the log has no sink"))
		}
		auditInstalled.Store(l)
		return Ok[any, any](struct{}{})
	}
}

// Audit_verifyStore : Db -> Maybe Secret -> Task Error Verification
func Audit_verifyStore(dbArg, keyArg any) any {
	spaForgeKernel("Audit_verifyStore")
	return func() any {
		d, ok := dbArg.(*SkyDb)
		if !ok || d == nil {
			return Err[any, any](ErrInvalidInput("Audit.verify: not a Db"))
		}
		key, e := auditKey(keyArg)
		if e != nil {
			return Err[any, any](e)
		}
		v, err := verifyAuditStore(d, key)
		if err != nil {
			return Err[any, any](auditFailure(errKindUnavailable, "SinkFailed", "Audit.verify: "+err.Error()))
		}
		return Ok[any, any](v.sky())
	}
}

// Audit_verifyFile : String -> Maybe Secret -> Task Error Verification
func Audit_verifyFile(pathArg, keyArg any) any {
	spaForgeKernel("Audit_verifyFile")
	return func() any {
		key, e := auditKey(keyArg)
		if e != nil {
			return Err[any, any](e)
		}
		path := AsString(pathArg)
		// A file this process writes is read after its writer's lock, so
		// the check never sees a half-written batch.
		if abs, err := filepath.Abs(path); err == nil {
			auditFiles.mu.Lock()
			s := auditFiles.m[abs]
			auditFiles.mu.Unlock()
			if s != nil {
				s.mu.Lock()
				defer s.mu.Unlock()
			}
		}
		v, err := verifyAuditFile(path, key)
		if err != nil {
			return Err[any, any](auditFailure(errKindIo, "SinkFailed", "Audit.verify: "+err.Error()))
		}
		return Ok[any, any](v.sky())
	}
}
