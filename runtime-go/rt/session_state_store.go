//go:build !js

// session_state_store.go — the store half of explicit per-session server
// state (Std.Session, #374).
//
// A Sky.Spa app that declares `App.withSessionState` keeps one record per
// signed session id: a version and an opaque body (the codec's JSON). The
// record lives in the session store the app already has (memory, sqlite,
// postgres, redis), beside the sign-out records, so every replica that shares
// the store reads the same record.
//
// The interface is SEPARATE from SessionStore and found by type assertion, so
// SessionStore (live_store.go) does not grow and a store that never sees a
// Session call is unchanged: the sqlite and postgres table is created on the
// first state call, not at open, and the reap of the table runs only once
// it exists.
//
// The contract (session_state_store_test.go proves it on every backend):
//
//   - No record exists until a write. loadState of an absent, expired or
//     signed-out id reports "not found".
//   - casState(sid, prev, body, exp) is an atomic compare and swap. prev 0
//     inserts (and replaces a record past its expiry); prev > 0 updates the
//     record at exactly that version and makes it prev+1. body nil deletes
//     the record at version prev. ok false: another write won, reload and
//     retry.
//   - A signed-out session id (the ended alias "spa-sid:<sid>" in the alias
//     table, spa_session_revocation.go) reads no record and cannot write
//     one: casState returns errSessionStateEnded. So a copy of a cookie
//     taken before sign-out cannot recreate a record.
//   - The record expires with the signed token (exp), is reaped by the
//     store's cleanup loop (sqlite, postgres, memory) or by a native key
//     expiry (redis).

package rt

import (
	"database/sql"
	"errors"
	"strconv"
	"sync"
	"sync/atomic"
	"time"

	"github.com/redis/go-redis/v9"
)

// sessionStateRow is one stored record.
type sessionStateRow struct {
	version int64
	body    []byte
}

// sessionStateStore is the optional per-session state interface of a
// SessionStore (see the file comment).
type sessionStateStore interface {
	loadState(sid string) (sessionStateRow, bool, error)
	casState(sid string, prev int64, body []byte, exp time.Time) (bool, error)
	deleteState(sid string) error
}

// errSessionStateEnded: the session id was signed out; no record may be read
// or written for it.
var errSessionStateEnded = errors.New("session state: the session id was signed out")

// sessionStateEndedKey is the alias-table key of a signed-out Sky.Spa
// session id.
func sessionStateEndedKey(sid string) string { return spaRevocationKeyPrefix + sid }

// stateTable creates the SQL state table once, on first use. A failed create
// is retried on the next call.
type stateTable struct {
	mu    sync.Mutex
	ready atomic.Bool
}

func (t *stateTable) ensure(db *sql.DB, ddl string) error {
	if t.ready.Load() {
		return nil
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.ready.Load() {
		return nil
	}
	if _, err := db.Exec(ddl); err != nil {
		return err
	}
	t.ready.Store(true)
	return nil
}

// ── SQL statements ──────────────────────────────────────────────────

const (
	qSqliteCreateState = `CREATE TABLE IF NOT EXISTS sky_session_state (
		sid        TEXT PRIMARY KEY,
		version    INTEGER NOT NULL,
		body       BLOB NOT NULL,
		expires_at INTEGER NOT NULL
	)`
	qPostgresCreateState = `CREATE TABLE IF NOT EXISTS sky_session_state (
		sid        TEXT PRIMARY KEY,
		version    BIGINT NOT NULL,
		body       BYTEA NOT NULL,
		expires_at BIGINT NOT NULL
	)`

	// Read: the record, unless expired or its id was signed out.
	qSqliteLoadState = `SELECT version, body FROM sky_session_state
		WHERE sid = ? AND expires_at >= ?
		AND NOT EXISTS (SELECT 1 FROM sky_session_aliases WHERE old_sid = ? AND expires_at >= ?)`
	qPostgresLoadState = `SELECT version, body FROM sky_session_state
		WHERE sid = $1 AND expires_at >= $2
		AND NOT EXISTS (SELECT 1 FROM sky_session_aliases WHERE old_sid = $3 AND expires_at >= $2)`

	// First write: insert unless the id was signed out; a record past its
	// expiry (not yet reaped) is replaced, a live one wins.
	qSqliteInsertState = `INSERT INTO sky_session_state (sid, version, body, expires_at)
		SELECT ?, 1, ?, ?
		WHERE NOT EXISTS (SELECT 1 FROM sky_session_aliases WHERE old_sid = ? AND expires_at >= ?)
		ON CONFLICT(sid) DO UPDATE SET version = 1, body = excluded.body, expires_at = excluded.expires_at
		WHERE sky_session_state.expires_at < ?`
	qPostgresInsertState = `INSERT INTO sky_session_state (sid, version, body, expires_at)
		SELECT $1::text, 1, $2::bytea, $3::bigint
		WHERE NOT EXISTS (SELECT 1 FROM sky_session_aliases WHERE old_sid = $4 AND expires_at >= $5)
		ON CONFLICT (sid) DO UPDATE SET version = 1, body = EXCLUDED.body, expires_at = EXCLUDED.expires_at
		WHERE sky_session_state.expires_at < $5`

	// Later write: at exactly the version read.
	qSqliteUpdateState = `UPDATE sky_session_state SET version = version + 1, body = ?, expires_at = ?
		WHERE sid = ? AND version = ? AND expires_at >= ?
		AND NOT EXISTS (SELECT 1 FROM sky_session_aliases WHERE old_sid = ? AND expires_at >= ?)`
	qPostgresUpdateState = `UPDATE sky_session_state SET version = version + 1, body = $1, expires_at = $2
		WHERE sid = $3 AND version = $4 AND expires_at >= $5
		AND NOT EXISTS (SELECT 1 FROM sky_session_aliases WHERE old_sid = $6 AND expires_at >= $5)`

	// Delete at a version (an update back to the fresh value).
	qSqliteDeleteStateAt   = `DELETE FROM sky_session_state WHERE sid = ? AND version = ?`
	qPostgresDeleteStateAt = `DELETE FROM sky_session_state WHERE sid = $1 AND version = $2`
	qSqliteDeleteState     = `DELETE FROM sky_session_state WHERE sid = ?`
	qPostgresDeleteState   = `DELETE FROM sky_session_state WHERE sid = $1`

	qSqliteEndedState   = `SELECT 1 FROM sky_session_aliases WHERE old_sid = ? AND expires_at >= ?`
	qPostgresEndedState = `SELECT 1 FROM sky_session_aliases WHERE old_sid = $1 AND expires_at >= $2`

	qSqliteReapState   = `DELETE FROM sky_session_state WHERE expires_at < ?`
	qPostgresReapState = `DELETE FROM sky_session_state WHERE expires_at < $1`
)

// sqlStateDialect holds one SQL backend's statements.
type sqlStateDialect struct {
	create, load, insert, update, deleteAt, deleteAll, ended string
	pg                                                       bool
}

var (
	sqliteStateDialect = sqlStateDialect{
		create: qSqliteCreateState, load: qSqliteLoadState, insert: qSqliteInsertState,
		update: qSqliteUpdateState, deleteAt: qSqliteDeleteStateAt, deleteAll: qSqliteDeleteState,
		ended: qSqliteEndedState,
	}
	postgresStateDialect = sqlStateDialect{
		create: qPostgresCreateState, load: qPostgresLoadState, insert: qPostgresInsertState,
		update: qPostgresUpdateState, deleteAt: qPostgresDeleteStateAt, deleteAll: qPostgresDeleteState,
		ended: qPostgresEndedState, pg: true,
	}
)

func sqlLoadState(db *sql.DB, t *stateTable, d sqlStateDialect, sid string) (sessionStateRow, bool, error) {
	StackGuard()
	if err := t.ensure(db, d.create); err != nil {
		return sessionStateRow{}, false, err
	}
	now := time.Now().Unix()
	key := sessionStateEndedKey(sid)
	var row *sql.Row
	if d.pg {
		row = db.QueryRow(d.load, sid, now, key)
	} else {
		row = db.QueryRow(d.load, sid, now, key, now)
	}
	var r sessionStateRow
	if err := row.Scan(&r.version, &r.body); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return sessionStateRow{}, false, nil
		}
		return sessionStateRow{}, false, err
	}
	return r, true, nil
}

func sqlCasState(db *sql.DB, t *stateTable, d sqlStateDialect, sid string, prev int64, body []byte, exp time.Time) (bool, error) {
	StackGuard()
	if err := t.ensure(db, d.create); err != nil {
		return false, err
	}
	now := time.Now().Unix()
	key := sessionStateEndedKey(sid)
	var res sql.Result
	var err error
	switch {
	case body == nil && prev == 0:
		return true, nil // nothing stored, nothing to delete
	case body == nil:
		res, err = db.Exec(d.deleteAt, sid, prev)
	case prev == 0:
		if d.pg {
			res, err = db.Exec(d.insert, sid, body, exp.Unix(), key, now)
		} else {
			res, err = db.Exec(d.insert, sid, body, exp.Unix(), key, now, now)
		}
	default:
		if d.pg {
			res, err = db.Exec(d.update, body, exp.Unix(), sid, prev, now, key)
		} else {
			res, err = db.Exec(d.update, body, exp.Unix(), sid, prev, now, key, now)
		}
	}
	if err != nil {
		return false, err
	}
	n, err := res.RowsAffected()
	if err != nil {
		return false, err
	}
	if n > 0 {
		return true, nil
	}
	if body == nil {
		return false, nil
	}
	// Lost: another write won, or the id was signed out. Only this slow path
	// asks which.
	var one int
	switch err := db.QueryRow(d.ended, key, now).Scan(&one); {
	case err == nil:
		return false, errSessionStateEnded
	case errors.Is(err, sql.ErrNoRows):
		return false, nil
	default:
		return false, err
	}
}

func sqlDeleteState(db *sql.DB, t *stateTable, d sqlStateDialect, sid string) error {
	if !t.ready.Load() {
		// No state call in this process yet: create the table so a record
		// another replica wrote is still deleted.
		if err := t.ensure(db, d.create); err != nil {
			return err
		}
	}
	return execIgnoringRows(db, d.deleteAll, sid)
}

// ── sqlite / postgres ───────────────────────────────────────────────

func (s *sqliteStore) loadState(sid string) (sessionStateRow, bool, error) {
	return sqlLoadState(s.db, &s.state, sqliteStateDialect, sid)
}

func (s *sqliteStore) casState(sid string, prev int64, body []byte, exp time.Time) (bool, error) {
	return sqlCasState(s.db, &s.state, sqliteStateDialect, sid, prev, body, exp)
}

func (s *sqliteStore) deleteState(sid string) error {
	return sqlDeleteState(s.db, &s.state, sqliteStateDialect, sid)
}

func (s *postgresStore) loadState(sid string) (sessionStateRow, bool, error) {
	return sqlLoadState(s.db, &s.state, postgresStateDialect, sid)
}

func (s *postgresStore) casState(sid string, prev int64, body []byte, exp time.Time) (bool, error) {
	return sqlCasState(s.db, &s.state, postgresStateDialect, sid, prev, body, exp)
}

func (s *postgresStore) deleteState(sid string) error {
	return sqlDeleteState(s.db, &s.state, postgresStateDialect, sid)
}

// reapState deletes expired records, once the table exists in this process.
func (t *stateTable) reap(db liveStoreExecer, query string, now time.Time) error {
	if !t.ready.Load() {
		return nil
	}
	return execIgnoringRows(db, query, now.Unix())
}

// ── memory ──────────────────────────────────────────────────────────

type memState struct {
	row sessionStateRow
	exp time.Time
}

// memEndedLocked reports whether sid was signed out. Caller holds s.mu.
func (s *memoryStore) memEndedLocked(sid string, now time.Time) bool {
	e, ok := s.aliases[sessionStateEndedKey(sid)]
	return ok && !now.After(e.exp)
}

func (s *memoryStore) loadState(sid string) (sessionStateRow, bool, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	now := time.Now()
	e, ok := s.states[sid]
	if !ok || now.After(e.exp) || s.memEndedLocked(sid, now) {
		return sessionStateRow{}, false, nil
	}
	return sessionStateRow{version: e.row.version, body: append([]byte(nil), e.row.body...)}, true, nil
}

func (s *memoryStore) casState(sid string, prev int64, body []byte, exp time.Time) (bool, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	now := time.Now()
	e, ok := s.states[sid]
	if ok && now.After(e.exp) {
		ok = false
	}
	var cur int64
	if ok {
		cur = e.row.version
	}
	if body == nil {
		if prev == 0 && !ok {
			return true, nil
		}
		if cur != prev {
			return false, nil
		}
		delete(s.states, sid)
		return true, nil
	}
	if s.memEndedLocked(sid, now) {
		return false, errSessionStateEnded
	}
	if cur != prev {
		return false, nil
	}
	if s.states == nil {
		s.states = map[string]memState{}
	}
	s.states[sid] = memState{row: sessionStateRow{version: cur + 1, body: append([]byte(nil), body...)}, exp: exp}
	return true, nil
}

func (s *memoryStore) deleteState(sid string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	delete(s.states, sid)
	return nil
}

// reapStatesLocked drops expired records. Caller holds s.mu.
func (s *memoryStore) reapStatesLocked(now time.Time) {
	for k, e := range s.states {
		if now.After(e.exp) {
			delete(s.states, k)
		}
	}
}

// ── redis ───────────────────────────────────────────────────────────

const redisStateKeyPrefix = "sky:state:"

func redisStateKey(sid string) string { return redisStateKeyPrefix + sid }

// KEYS[1] the record (a hash: v, b), KEYS[2] the ended alias.
var redisLoadStateScript = redis.NewScript(`
if redis.call('EXISTS', KEYS[2]) == 1 then return false end
return redis.call('HMGET', KEYS[1], 'v', 'b')
`)

// ARGV[1] prev version, ARGV[2] body, ARGV[3] expiry (unix ms), ARGV[4] "1"
// to delete. Returns 1 written, 0 lost, -1 signed out.
var redisCasStateScript = redis.NewScript(`
local cur = redis.call('HGET', KEYS[1], 'v')
local curv = 0
if cur then curv = tonumber(cur) end
if ARGV[4] == '1' then
  if curv == 0 and tonumber(ARGV[1]) == 0 then return 1 end
  if curv ~= tonumber(ARGV[1]) then return 0 end
  redis.call('DEL', KEYS[1])
  return 1
end
if redis.call('EXISTS', KEYS[2]) == 1 then return -1 end
if curv ~= tonumber(ARGV[1]) then return 0 end
redis.call('HSET', KEYS[1], 'v', curv + 1, 'b', ARGV[2])
redis.call('PEXPIREAT', KEYS[1], ARGV[3])
return 1
`)

func (s *redisStore) loadState(sid string) (sessionStateRow, bool, error) {
	StackGuard()
	res, err := redisLoadStateScript.Run(s.ctx, s.client,
		[]string{redisStateKey(sid), redisAliasKey(sessionStateEndedKey(sid))}).Result()
	if err != nil {
		if errors.Is(err, redis.Nil) {
			return sessionStateRow{}, false, nil // signed out
		}
		return sessionStateRow{}, false, err
	}
	vals, ok := res.([]any)
	if !ok || len(vals) != 2 || vals[0] == nil || vals[1] == nil {
		return sessionStateRow{}, false, nil
	}
	vs, _ := vals[0].(string)
	body, _ := vals[1].(string)
	v, err := strconv.ParseInt(vs, 10, 64)
	if err != nil {
		return sessionStateRow{}, false, errors.New("session state: undecodable record version")
	}
	return sessionStateRow{version: v, body: []byte(body)}, true, nil
}

func (s *redisStore) casState(sid string, prev int64, body []byte, exp time.Time) (bool, error) {
	StackGuard()
	del := "0"
	if body == nil {
		del = "1"
	}
	n, err := redisCasStateScript.Run(s.ctx, s.client,
		[]string{redisStateKey(sid), redisAliasKey(sessionStateEndedKey(sid))},
		prev, string(body), exp.UnixMilli(), del).Int64()
	if err != nil {
		return false, err
	}
	switch n {
	case 1:
		return true, nil
	case -1:
		return false, errSessionStateEnded
	default:
		return false, nil
	}
}

func (s *redisStore) deleteState(sid string) error {
	return s.client.Del(s.ctx, redisStateKey(sid)).Err()
}
