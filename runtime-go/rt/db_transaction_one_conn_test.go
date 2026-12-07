package rt

import (
	"database/sql"
	"fmt"
	"path/filepath"
	"testing"
)

// TestStoreTransactionRunsOnOneConnection proves that every statement of a
// `Store.transaction` (= Db.withTransaction) body runs on ONE connection: a
// TEMP table exists only on the connection that made it, so a statement the
// runtime sent to another pooled connection would not see it. The pool is
// allowed several connections, so a leak to the pool is observable.
func TestStoreTransactionRunsOnOneConnection(t *testing.T) {
	conn, err := sql.Open("sqlite", filepath.Join(t.TempDir(), "tx1.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	conn.SetMaxOpenConns(4)
	db := &SkyDb{conn: conn, name: "tx1", driver: "sqlite"}

	seen := "none"
	body := func(txdb any) any {
		return func() any {
			steps := []any{
				Db_execRaw(txdb, "CREATE TEMP TABLE sky_tx_probe (x INTEGER)"),
				Db_exec(txdb, "INSERT INTO sky_tx_probe (x) VALUES (?)", []any{int64(7)}),
			}
			for i, s := range steps {
				if r, ok := AnyTaskRun(s).(SkyResult[any, any]); !ok || r.Tag != 0 {
					return Err[any, any](ErrUnexpected(fmt.Sprintf("step %d failed", i)))
				}
			}
			// The Store's own write path (dbInTransaction) reuses the caller's tx.
			res := dbInTransaction(txdb, "probe", func(ex any) any {
				return Db_exec(ex, "INSERT INTO sky_tx_probe (x) VALUES (?)", []any{int64(8)})
			})
			if f, ok := res.(func() any); ok {
				res = f()
			}
			if r, ok := res.(SkyResult[any, any]); !ok || r.Tag != 0 {
				return Err[any, any](ErrUnexpected("store write path left the transaction"))
			}
			q, ok := AnyTaskRun(Db_query(txdb, "SELECT count(*) AS n FROM sky_tx_probe", []any{})).(SkyResult[any, any])
			if !ok || q.Tag != 0 {
				return Err[any, any](ErrUnexpected("the read did not see the temp table: it ran on another connection"))
			}
			rows := AsList(q.OkValue)
			if len(rows) == 1 {
				if m, ok := rows[0].(map[string]any); ok {
					seen = fmt.Sprint(m["n"])
				}
			}
			return Ok[any, any](struct{}{})
		}
	}
	res, _ := AnyTaskRun(Db_withTransaction(db, body)).(SkyResult[any, any])
	if res.Tag != 0 {
		t.Fatalf("transaction failed: %v", errorMessage(res.ErrValue))
	}
	if seen != "2" {
		t.Fatalf("the transaction body saw %s rows in its temp table, want 2", seen)
	}
}
