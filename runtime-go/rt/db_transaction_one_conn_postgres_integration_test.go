//go:build integration
// +build integration

package rt

import (
	"fmt"
	"testing"
)

// TestStoreTransactionRunsOnOneConnectionPostgres: every statement of a
// Store.transaction body reports the same pg_backend_pid(), so the body ran
// on one connection (the transaction's), never on another pooled one.
func TestStoreTransactionRunsOnOneConnectionPostgres(t *testing.T) {
	dsn := requirePostgresDSN(t)
	res := Db_connect(dsn).(func() any)()
	r := res.(SkyResult[any, any])
	if r.Tag != 0 {
		t.Fatalf("connect: %s", errorMessage(r.ErrValue))
	}
	db := r.OkValue.(*SkyDb)
	db.conn.SetMaxOpenConns(8)
	pids := []string{}
	body := func(txdb any) any {
		return func() any {
			for i := 0; i < 5; i++ {
				q, ok := AnyTaskRun(Db_query(txdb, "SELECT pg_backend_pid() AS pid", []any{})).(SkyResult[any, any])
				if !ok || q.Tag != 0 {
					return Err[any, any](ErrUnexpected("pid query failed"))
				}
				rows := AsList(q.OkValue)
				if m, ok := rows[0].(map[string]any); ok {
					pids = append(pids, fmt.Sprint(m["pid"]))
				}
			}
			return Ok[any, any](struct{}{})
		}
	}
	out, _ := AnyTaskRun(Db_withTransaction(db, body)).(SkyResult[any, any])
	if out.Tag != 0 {
		t.Fatalf("transaction: %s", errorMessage(out.ErrValue))
	}
	if len(pids) != 5 {
		t.Fatalf("got %d pids", len(pids))
	}
	for _, p := range pids[1:] {
		if p != pids[0] {
			t.Fatalf("the transaction body ran on several connections: %v", pids)
		}
	}
}
