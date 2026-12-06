//go:build !js

// spa_version_record.go — the per-page version record of Sky.Spa signed
// values (v0.33.0, docs/skyspa/auto-split.md §30).
//
// A tag (spa_tags.go) carries the version of its value. The server keeps the
// current version of each signed source per page, so a value the server has
// since replaced is refused as stale (409) even though its tag is genuine.
//
// The record:
//
//   - key "spa-pv:<sid|anon>:<pageId hex>"; one record per (signed session,
//     page). Two tabs are two pages: they never see each other's versions;
//   - V, the record's own compare-and-swap counter, and per source: the
//     version and the first 16 bytes of the current root. A tag at an older
//     version still passes when its value is the current one (the root is
//     equal), so an in-flight request that carries an unchanged value is not
//     refused for a write to another value;
//   - created on the first RPC that changes a tracked source, never on a GET
//     (the SSR seed tags at version 0 and writes nothing);
//   - lives 24 hours after its last write, and never past the signed
//     session's own expiry;
//   - kept in the session store the app already has (memory, sqlite,
//     postgres, redis), beside the sign-out records, in its own table or key
//     space. The interface is separate from SessionStore (as the session
//     state is, session_state_store.go), found by type assertion.
//
// The load reads the record AND whether the session id was signed out in ONE
// store round trip (one SELECT, one Lua script).
//
// At-most-once (v0.33.0 P3). Format 2 adds a request section after the
// sources: the request ids (`?rid=`) of the RPCs that changed a tracked
// source on this page. A pending id is claimed before the arm's effect runs;
// the commit turns it into a done id with the answer it gave. At most
// spaRidPendingMax pending and spaRidDoneMax done ids are kept. An answer is
// kept only when it is small (spaRidAnswerMax) and sets no cookie; a done id
// without its answer makes a retry reload the page instead of running the
// effect again. The whole body never passes spaPageRecordMax: the oldest
// saved answers are dropped first.

package rt

import (
	"database/sql"
	"encoding/binary"
	"errors"
	"fmt"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/redis/go-redis/v9"
)

// spaPageRecordTTL is how long a version record lives after its last write.
const spaPageRecordTTL = 24 * time.Hour

// spaPagesPerSid bounds the version records of one signed session. A new
// record past it drops the session's least recently written ones: an old
// page whose record is gone reloads on its next change (its tags past
// version 0 read as stale), and nothing else breaks. Anonymous records have
// no session to count by; their bound is the expiry and, in memory,
// spaMemPageRecordsMax.
const spaPagesPerSid = 64

// spaMemPageRecordsMax bounds the version records a process keeps in memory.
var spaMemPageRecordsMax = 100_000

// spaSidOfKey is the session id of a record key, "" for an anonymous one.
func spaSidOfKey(key string) string {
	rest, ok := strings.CutPrefix(key, "spa-pv:")
	if !ok {
		return ""
	}
	i := strings.LastIndexByte(rest, ':')
	if i <= 0 || rest[:i] == "anon" {
		return ""
	}
	return rest[:i]
}

// spaPageRecordFormat is the body's format byte: 1 = the sources only, 2 =
// the sources and the request section.
const spaPageRecordFormat = 2

const (
	// spaRidDoneMax is how many done request ids a record keeps.
	spaRidDoneMax = 4
	// spaRidPendingMax is how many claimed, not yet done, ids a record keeps.
	spaRidPendingMax = 4
	// spaRidAnswerMax bounds one saved answer (body and headers).
	spaRidAnswerMax = 4 << 10
	// spaPageRecordMax bounds the whole record body.
	spaPageRecordMax = 24 << 10
	// spaRidMaxLen bounds a request id.
	spaRidMaxLen = 64
)

// Request id states.
const (
	spaRidPending      = 1
	spaRidDone         = 2 // done, its answer saved
	spaRidDoneNoAnswer = 3 // done (or abandoned), no answer to give again
)

// spaSavedAnswer is the answer a done request gave, given again to a retry.
type spaSavedAnswer struct {
	status      int
	contentType string
	headers     [][2]string // sorted by name
	body        string
}

func (a *spaSavedAnswer) size() int {
	n := 8 + len(a.contentType) + len(a.body)
	for _, h := range a.headers {
		n += 3 + len(h[0]) + len(h[1])
	}
	return n
}

// spaRidSlot is one request id of a record.
type spaRidSlot struct {
	rid    string
	state  uint8
	at     uint32 // unix seconds of the claim or the commit
	answer *spaSavedAnswer
}

// spaSourceVersion is one source's entry in a version record.
type spaSourceVersion struct {
	version uint64
	root    [16]byte // the first 16 bytes of the current root
}

// spaPageRecord is a decoded version record.
type spaPageRecord struct {
	cas     int64 // the store's compare-and-swap counter (0: no record)
	v       uint64
	sources map[uint16]spaSourceVersion
	rids    []spaRidSlot // oldest first
}

// rid returns the slot of a request id, or nil.
func (r *spaPageRecord) rid(id string) *spaRidSlot {
	for i := range r.rids {
		if r.rids[i].rid == id {
			return &r.rids[i]
		}
	}
	return nil
}

// encode is the body: format (1 byte), V (u64), count (u16), then per source
// id (u16), version (u64) and root (16 bytes), sorted by id; then the
// request section (format 2): count (u8), and per id its state (u8), time
// (u32), length (u8) and bytes, and for a done id with an answer: status
// (u16), content type (u16 length + bytes), header count (u8), per header
// name (u8 length + bytes) and value (u16 length + bytes), body (u32 length +
// bytes). Saved answers are dropped, oldest first, until the body fits
// spaPageRecordMax.
func (r spaPageRecord) encode() []byte {
	for {
		b := r.encodeOnce()
		if len(b) <= spaPageRecordMax {
			return b
		}
		dropped := false
		for i := range r.rids {
			if r.rids[i].answer != nil {
				r.rids = append([]spaRidSlot(nil), r.rids...)
				r.rids[i].answer = nil
				r.rids[i].state = spaRidDoneNoAnswer
				dropped = true
				break
			}
		}
		if !dropped {
			return b
		}
	}
}

func (r spaPageRecord) encodeOnce() []byte {
	ids := make([]int, 0, len(r.sources))
	for id := range r.sources {
		ids = append(ids, int(id))
	}
	sortInts(ids)
	out := make([]byte, 0, 11+len(ids)*26)
	out = append(out, spaPageRecordFormat)
	out = binary.BigEndian.AppendUint64(out, r.v)
	out = binary.BigEndian.AppendUint16(out, uint16(len(ids)))
	for _, id := range ids {
		s := r.sources[uint16(id)]
		out = binary.BigEndian.AppendUint16(out, uint16(id))
		out = binary.BigEndian.AppendUint64(out, s.version)
		out = append(out, s.root[:]...)
	}
	out = append(out, byte(len(r.rids)))
	for _, x := range r.rids {
		out = append(out, x.state)
		out = binary.BigEndian.AppendUint32(out, x.at)
		out = append(out, byte(len(x.rid)))
		out = append(out, x.rid...)
		if x.state != spaRidDone || x.answer == nil {
			continue
		}
		a := x.answer
		out = binary.BigEndian.AppendUint16(out, uint16(a.status))
		out = binary.BigEndian.AppendUint16(out, uint16(len(a.contentType)))
		out = append(out, a.contentType...)
		out = append(out, byte(len(a.headers)))
		for _, h := range a.headers {
			out = append(out, byte(len(h[0])))
			out = append(out, h[0]...)
			out = binary.BigEndian.AppendUint16(out, uint16(len(h[1])))
			out = append(out, h[1]...)
		}
		out = binary.BigEndian.AppendUint32(out, uint32(len(a.body)))
		out = append(out, a.body...)
	}
	return out
}

func sortInts(a []int) {
	for i := 1; i < len(a); i++ {
		for j := i; j > 0 && a[j] < a[j-1]; j-- {
			a[j], a[j-1] = a[j-1], a[j]
		}
	}
}

var errSpaPageRecordBody = errors.New("spa version record: undecodable body")

func decodeSpaPageRecord(cas int64, b []byte) (spaPageRecord, error) {
	r := spaPageRecord{cas: cas, sources: map[uint16]spaSourceVersion{}}
	if len(b) < 11 || (b[0] != 1 && b[0] != spaPageRecordFormat) {
		return r, errSpaPageRecordBody
	}
	format := b[0]
	r.v = binary.BigEndian.Uint64(b[1:9])
	n := int(binary.BigEndian.Uint16(b[9:11]))
	b = b[11:]
	if len(b) < n*26 {
		return r, errSpaPageRecordBody
	}
	for i := 0; i < n; i++ {
		e := b[i*26 : (i+1)*26]
		var s spaSourceVersion
		s.version = binary.BigEndian.Uint64(e[2:10])
		copy(s.root[:], e[10:26])
		r.sources[binary.BigEndian.Uint16(e[:2])] = s
	}
	if format == 1 {
		return r, nil
	}
	d := spaRecReader{b: b[n*26:], ok: true}
	count := int(d.u8())
	for i := 0; i < count && d.ok; i++ {
		x := spaRidSlot{state: d.u8(), at: d.u32()}
		x.rid = string(d.bytes(int(d.u8())))
		if x.state == spaRidDone {
			a := &spaSavedAnswer{status: int(d.u16())}
			a.contentType = string(d.bytes(int(d.u16())))
			nh := int(d.u8())
			for j := 0; j < nh && d.ok; j++ {
				name := string(d.bytes(int(d.u8())))
				val := string(d.bytes(int(d.u16())))
				a.headers = append(a.headers, [2]string{name, val})
			}
			a.body = string(d.bytes(int(d.u32())))
			x.answer = a
		}
		if x.state < spaRidPending || x.state > spaRidDoneNoAnswer {
			d.ok = false
		}
		r.rids = append(r.rids, x)
	}
	if !d.ok {
		return r, errSpaPageRecordBody
	}
	return r, nil
}

// spaRecReader reads a record body; ok turns false past its end.
type spaRecReader struct {
	b  []byte
	ok bool
}

func (d *spaRecReader) take(n int) []byte {
	if !d.ok {
		return nil
	}
	if n < 0 || len(d.b) < n {
		d.ok = false
		return nil
	}
	out := d.b[:n]
	d.b = d.b[n:]
	return out
}

func (d *spaRecReader) u8() uint8 {
	if b := d.take(1); b != nil {
		return b[0]
	}
	return 0
}

func (d *spaRecReader) u16() uint16 {
	if b := d.take(2); b != nil {
		return binary.BigEndian.Uint16(b)
	}
	return 0
}

func (d *spaRecReader) u32() uint32 {
	if b := d.take(4); b != nil {
		return binary.BigEndian.Uint32(b)
	}
	return 0
}

func (d *spaRecReader) bytes(n int) []byte { return d.take(n) }

// spaPageRecordKey is the record's key.
func spaPageRecordKey(sid string, pageID [16]byte) string {
	who := sid
	if who == "" {
		who = "anon"
	}
	return "spa-pv:" + who + ":" + hexLower(pageID[:])
}

// spaPageVersionStore is the optional version-record interface of a
// SessionStore (see the file comment).
//
//   - loadPageVersion reads the record (found false: none, or expired) and,
//     when sid is not empty, whether that session id was signed out, in one
//     round trip.
//   - casPageVersion writes body when the record's counter is prev (0: no
//     record yet; a record past its expiry counts as none) and makes it
//     prev+1. ok false: another write won; reload and retry.
type spaPageVersionStore interface {
	loadPageVersion(key, endedKey string) (row sessionStateRow, found, ended bool, err error)
	casPageVersion(key string, prev int64, body []byte, exp time.Time) (bool, error)
}

// ── SQL ─────────────────────────────────────────────────────────────

const (
	qSqliteCreatePageVersions = `CREATE TABLE IF NOT EXISTS sky_spa_page_versions (
		key        TEXT PRIMARY KEY,
		version    INTEGER NOT NULL,
		body       BLOB NOT NULL,
		expires_at INTEGER NOT NULL
	)`
	qPostgresCreatePageVersions = `CREATE TABLE IF NOT EXISTS sky_spa_page_versions (
		key        TEXT PRIMARY KEY,
		version    BIGINT NOT NULL,
		body       BYTEA NOT NULL,
		expires_at BIGINT NOT NULL
	)`

	// One row always: the record (or NULLs) and whether the id ended.
	qSqliteLoadPageVersion = `SELECT v.version, v.body,
		EXISTS (SELECT 1 FROM sky_session_aliases WHERE old_sid = ? AND expires_at >= ?)
		FROM (SELECT 1) AS one
		LEFT JOIN sky_spa_page_versions AS v ON v.key = ? AND v.expires_at >= ?`
	qPostgresLoadPageVersion = `SELECT v.version, v.body,
		EXISTS (SELECT 1 FROM sky_session_aliases WHERE old_sid = $1 AND expires_at >= $2)
		FROM (SELECT 1) AS one
		LEFT JOIN sky_spa_page_versions AS v ON v.key = $3 AND v.expires_at >= $2`

	qSqliteInsertPageVersion = `INSERT INTO sky_spa_page_versions (key, version, body, expires_at)
		VALUES (?, 1, ?, ?)
		ON CONFLICT(key) DO UPDATE SET version = 1, body = excluded.body, expires_at = excluded.expires_at
		WHERE sky_spa_page_versions.expires_at < ?`
	qPostgresInsertPageVersion = `INSERT INTO sky_spa_page_versions (key, version, body, expires_at)
		VALUES ($1, 1, $2, $3)
		ON CONFLICT (key) DO UPDATE SET version = 1, body = EXCLUDED.body, expires_at = EXCLUDED.expires_at
		WHERE sky_spa_page_versions.expires_at < $4`

	qSqliteUpdatePageVersion = `UPDATE sky_spa_page_versions SET version = version + 1, body = ?, expires_at = ?
		WHERE key = ? AND version = ? AND expires_at >= ?`
	qPostgresUpdatePageVersion = `UPDATE sky_spa_page_versions SET version = version + 1, body = $1, expires_at = $2
		WHERE key = $3 AND version = $4 AND expires_at >= $5`

	// The per-session bound: keep a session's newest spaPagesPerSid records.
	qSqliteTrimPageVersions = `DELETE FROM sky_spa_page_versions WHERE key IN (
		SELECT key FROM sky_spa_page_versions WHERE key >= ? AND key < ?
		ORDER BY expires_at DESC, key LIMIT -1 OFFSET ?)`
	qPostgresTrimPageVersions = `DELETE FROM sky_spa_page_versions WHERE key IN (
		SELECT key FROM sky_spa_page_versions WHERE key >= $1 AND key < $2
		ORDER BY expires_at DESC, key OFFSET $3)`

	qSqliteReapPageVersions   = `DELETE FROM sky_spa_page_versions WHERE expires_at < ?`
	qPostgresReapPageVersions = `DELETE FROM sky_spa_page_versions WHERE expires_at < $1`
)

type sqlPageDialect struct {
	create, load, insert, update, trim string
	pg                                 bool
}

var (
	sqlitePageDialect = sqlPageDialect{
		create: qSqliteCreatePageVersions, load: qSqliteLoadPageVersion,
		insert: qSqliteInsertPageVersion, update: qSqliteUpdatePageVersion,
		trim: qSqliteTrimPageVersions,
	}
	postgresPageDialect = sqlPageDialect{
		create: qPostgresCreatePageVersions, load: qPostgresLoadPageVersion,
		insert: qPostgresInsertPageVersion, update: qPostgresUpdatePageVersion,
		trim: qPostgresTrimPageVersions, pg: true,
	}
)

func sqlLoadPageVersion(db *sql.DB, t *stateTable, d sqlPageDialect, key, endedKey string) (sessionStateRow, bool, bool, error) {
	StackGuard()
	if err := t.ensure(db, d.create); err != nil {
		return sessionStateRow{}, false, false, err
	}
	now := time.Now().Unix()
	var row *sql.Row
	if d.pg {
		row = db.QueryRow(d.load, endedKey, now, key)
	} else {
		row = db.QueryRow(d.load, endedKey, now, key, now)
	}
	var version sql.NullInt64
	var body []byte
	var ended bool
	if err := row.Scan(&version, &body, &ended); err != nil {
		return sessionStateRow{}, false, false, err
	}
	if endedKey == "" {
		ended = false
	}
	if !version.Valid {
		return sessionStateRow{}, false, ended, nil
	}
	return sessionStateRow{version: version.Int64, body: body}, true, ended, nil
}

func sqlCasPageVersion(db *sql.DB, t *stateTable, d sqlPageDialect, key string, prev int64, body []byte, exp time.Time) (bool, error) {
	StackGuard()
	if err := t.ensure(db, d.create); err != nil {
		return false, err
	}
	now := time.Now().Unix()
	var res sql.Result
	var err error
	if prev == 0 {
		res, err = db.Exec(d.insert, key, body, exp.Unix(), now)
	} else if d.pg {
		res, err = db.Exec(d.update, body, exp.Unix(), key, prev, now)
	} else {
		res, err = db.Exec(d.update, body, exp.Unix(), key, prev, now)
	}
	if err != nil {
		return false, err
	}
	n, err := res.RowsAffected()
	if err != nil {
		return false, err
	}
	if n > 0 && prev == 0 {
		if sid := spaSidOfKey(key); sid != "" {
			// A new page of a signed session: keep its newest records only.
			lo := "spa-pv:" + sid + ":"
			if _, err := db.Exec(d.trim, lo, "spa-pv:"+sid+";", spaPagesPerSid); err != nil {
				return true, err
			}
		}
	}
	return n > 0, nil
}

func (s *sqliteStore) loadPageVersion(key, endedKey string) (sessionStateRow, bool, bool, error) {
	return sqlLoadPageVersion(s.db, &s.pageV, sqlitePageDialect, key, endedKey)
}

func (s *sqliteStore) casPageVersion(key string, prev int64, body []byte, exp time.Time) (bool, error) {
	return sqlCasPageVersion(s.db, &s.pageV, sqlitePageDialect, key, prev, body, exp)
}

func (s *postgresStore) loadPageVersion(key, endedKey string) (sessionStateRow, bool, bool, error) {
	return sqlLoadPageVersion(s.db, &s.pageV, postgresPageDialect, key, endedKey)
}

func (s *postgresStore) casPageVersion(key string, prev int64, body []byte, exp time.Time) (bool, error) {
	return sqlCasPageVersion(s.db, &s.pageV, postgresPageDialect, key, prev, body, exp)
}

// ── memory ──────────────────────────────────────────────────────────

func (s *memoryStore) loadPageVersion(key, endedKey string) (sessionStateRow, bool, bool, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	now := time.Now()
	ended := false
	if endedKey != "" {
		e, ok := s.aliases[endedKey]
		ended = ok && !now.After(e.exp)
	}
	e, ok := s.pageVersions[key]
	if !ok || now.After(e.exp) {
		return sessionStateRow{}, false, ended, nil
	}
	return sessionStateRow{version: e.row.version, body: append([]byte(nil), e.row.body...)}, true, ended, nil
}

func (s *memoryStore) casPageVersion(key string, prev int64, body []byte, exp time.Time) (bool, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	now := time.Now()
	e, ok := s.pageVersions[key]
	var cur int64
	if ok && !now.After(e.exp) {
		cur = e.row.version
	}
	if cur != prev {
		return false, nil
	}
	if s.pageVersions == nil {
		s.pageVersions = map[string]memState{}
	}
	if !ok && len(s.pageVersions) >= spaMemPageRecordsMax {
		s.reapPageVersionsLocked(now)
		for len(s.pageVersions) >= spaMemPageRecordsMax {
			s.dropOldestPageVersionLocked(nil)
		}
	}
	s.pageVersions[key] = memState{row: sessionStateRow{version: cur + 1, body: append([]byte(nil), body...)}, exp: exp}
	if sid := spaSidOfKey(key); sid != "" && prev == 0 {
		if s.pageSids == nil {
			s.pageSids = map[string]map[string]struct{}{}
		}
		keys := s.pageSids[sid]
		if keys == nil {
			keys = map[string]struct{}{}
			s.pageSids[sid] = keys
		}
		keys[key] = struct{}{}
		for len(keys) > spaPagesPerSid {
			s.dropOldestPageVersionLocked(keys)
		}
	}
	return true, nil
}

// dropOldestPageVersionLocked drops the record with the earliest expiry,
// among keys (nil: all records). Caller holds s.mu.
func (s *memoryStore) dropOldestPageVersionLocked(keys map[string]struct{}) {
	StackGuard()
	oldest, first := "", true
	var at time.Time
	visit := func(k string) {
		e, ok := s.pageVersions[k]
		if !ok {
			oldest, first, at = k, false, time.Time{}
			return
		}
		if first || e.exp.Before(at) {
			oldest, first, at = k, false, e.exp
		}
	}
	if keys != nil {
		for k := range keys {
			visit(k)
		}
	} else {
		for k := range s.pageVersions {
			visit(k)
		}
	}
	if first {
		return
	}
	s.deletePageVersionLocked(oldest)
}

func (s *memoryStore) deletePageVersionLocked(key string) {
	delete(s.pageVersions, key)
	if sid := spaSidOfKey(key); sid != "" {
		if keys := s.pageSids[sid]; keys != nil {
			delete(keys, key)
			if len(keys) == 0 {
				delete(s.pageSids, sid)
			}
		}
	}
}

// reapPageVersionsLocked drops expired records. Caller holds s.mu.
func (s *memoryStore) reapPageVersionsLocked(now time.Time) {
	for k, e := range s.pageVersions {
		if now.After(e.exp) {
			s.deletePageVersionLocked(k)
		}
	}
}

// ── redis ───────────────────────────────────────────────────────────

const redisPageVersionPrefix = "sky:spapv:"

// KEYS[1] the record (a hash: v, b), KEYS[2] the ended alias ("" key: none).
// Returns { ended (0/1), v or false, b or false }.
var redisLoadPageVersionScript = redis.NewScript(`
local ended = 0
if KEYS[2] ~= '' and redis.call('EXISTS', KEYS[2]) == 1 then ended = 1 end
local r = redis.call('HMGET', KEYS[1], 'v', 'b')
return { ended, r[1], r[2] }
`)

// KEYS[1] the record, KEYS[2] the session's index of records ("": an
// anonymous record). ARGV[1] prev, ARGV[2] body, ARGV[3] expiry (unix ms),
// ARGV[4] now (unix ms), ARGV[5] spaPagesPerSid. 1 written, 0 lost. A new
// record of a session past the bound drops the session's oldest records.
var redisCasPageVersionScript = redis.NewScript(`
local cur = redis.call('HGET', KEYS[1], 'v')
local curv = 0
if cur then curv = tonumber(cur) end
if curv ~= tonumber(ARGV[1]) then return 0 end
redis.call('HSET', KEYS[1], 'v', curv + 1, 'b', ARGV[2])
redis.call('PEXPIREAT', KEYS[1], ARGV[3])
if KEYS[2] ~= '' then
  redis.call('ZADD', KEYS[2], ARGV[3], KEYS[1])
  redis.call('ZREMRANGEBYSCORE', KEYS[2], '-inf', ARGV[4])
  local n = redis.call('ZCARD', KEYS[2])
  local over = n - tonumber(ARGV[5])
  if over > 0 then
    local old = redis.call('ZRANGE', KEYS[2], 0, over - 1)
    for _, k in ipairs(old) do
      redis.call('DEL', k)
      redis.call('ZREM', KEYS[2], k)
    end
  end
  redis.call('PEXPIREAT', KEYS[2], redis.call('ZRANGE', KEYS[2], -1, -1, 'WITHSCORES')[2])
end
return 1
`)

const redisPageSidPrefix = "sky:spapvs:"

func (s *redisStore) loadPageVersion(key, endedKey string) (sessionStateRow, bool, bool, error) {
	StackGuard()
	ek := ""
	if endedKey != "" {
		ek = redisAliasKey(endedKey)
	}
	res, err := redisLoadPageVersionScript.Run(s.ctx, s.client,
		[]string{redisPageVersionPrefix + key, ek}).Result()
	if err != nil {
		return sessionStateRow{}, false, false, err
	}
	vals, ok := res.([]any)
	if !ok || len(vals) < 1 {
		return sessionStateRow{}, false, false, errors.New("spa version record: unexpected redis reply")
	}
	n, _ := vals[0].(int64)
	ended := n == 1
	if len(vals) < 3 || vals[1] == nil || vals[2] == nil {
		return sessionStateRow{}, false, ended, nil
	}
	vs, _ := vals[1].(string)
	body, _ := vals[2].(string)
	v, err := strconv.ParseInt(vs, 10, 64)
	if err != nil {
		return sessionStateRow{}, false, ended, errors.New("spa version record: undecodable version")
	}
	return sessionStateRow{version: v, body: []byte(body)}, true, ended, nil
}

func (s *redisStore) casPageVersion(key string, prev int64, body []byte, exp time.Time) (bool, error) {
	StackGuard()
	idx := ""
	if sid := spaSidOfKey(key); sid != "" {
		idx = redisPageSidPrefix + sid
	}
	n, err := redisCasPageVersionScript.Run(s.ctx, s.client,
		[]string{redisPageVersionPrefix + key, idx}, prev, string(body), exp.UnixMilli(),
		time.Now().UnixMilli(), spaPagesPerSid).Int64()
	if err != nil {
		return false, err
	}
	return n == 1, nil
}

// ── which store ─────────────────────────────────────────────────────

// spaPageStoreState holds the version-record store of an app with no
// signed session: the configured session store, else process memory.
var (
	spaPageStoreMu  sync.Mutex
	spaPageStoreVal spaPageVersionStore
	spaPageStoreErr error
)

// spaPageVersions returns the version-record store. An app with a signed
// session keeps records in its sign-out record store (fail closed when that
// store is down, like the sign-out check). An app without one uses the
// configured session store, else process memory: a record a replica does not
// hold then reads as a miss, and a miss accepts any version the page was sent.
func spaPageVersions(withSession bool) (spaPageVersionStore, error) {
	StackGuard()
	if withSession {
		st, err := spaRevocationStore()
		if err != nil {
			return nil, err
		}
		pv, ok := st.(spaPageVersionStore)
		if !ok {
			return nil, errors.New("spa version record: the session store keeps no version records")
		}
		return pv, nil
	}
	spaPageStoreMu.Lock()
	defer spaPageStoreMu.Unlock()
	if spaPageStoreVal != nil || spaPageStoreErr != nil {
		return spaPageStoreVal, spaPageStoreErr
	}
	kind := resolveStoreKind("")
	if kind == "" || kind == "memory" {
		spaPageStoreVal = newSpaMemoryPageStore()
		return spaPageStoreVal, nil
	}
	var refusal error
	st := selectStoreAs("[sky.spa] session store (signed value versions): ", kind, resolveStorePath(""),
		resolveSessionTTL(), 0, func(format string, args ...any) {
			if refusal == nil {
				refusal = fmt.Errorf(format, stackShallowAll(args)...)
			}
		})
	if refusal != nil {
		_ = st.Close()
		spaPageStoreErr = refusal
		return nil, refusal
	}
	pv, ok := st.(spaPageVersionStore)
	if !ok {
		_ = st.Close()
		spaPageStoreVal = newSpaMemoryPageStore()
		return spaPageStoreVal, nil
	}
	RegisterResourceCloser("spa.pageVersions", func() { _ = st.Close() })
	spaPageStoreVal = pv
	return pv, nil
}

// newSpaMemoryPageStore is a process-memory record store (no session store).
func newSpaMemoryPageStore() spaPageVersionStore {
	return newMemoryStore(resolveSessionTTL())
}

// setSpaPageStoreForTest installs a store (anon apps) and returns a restore
// func. Tests only.
func setSpaPageStoreForTest(st spaPageVersionStore) func() {
	spaPageStoreMu.Lock()
	prev, prevErr := spaPageStoreVal, spaPageStoreErr
	spaPageStoreVal, spaPageStoreErr = st, nil
	spaPageStoreMu.Unlock()
	return func() {
		spaPageStoreMu.Lock()
		spaPageStoreVal, spaPageStoreErr = prev, prevErr
		spaPageStoreMu.Unlock()
	}
}
