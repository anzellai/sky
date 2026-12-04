//go:build !js

package rt

import (
	"strings"
	"testing"
)

type strictDbText struct {
	Name     string `sky:"name,string"`
	Nickname string `sky:"nickname,string"`
}

type strictDbTyped struct {
	Id   int    `sky:"id,int"`
	Name string `sky:"name,string"`
}

// A raw Db.query row (SQLite) is a map of column to TEXT (Db.getField reads
// it; a NULL is ""). Narrowed to a record (v0.32.6 P13): String fields read
// as before, and an Int field is a CoerceFailure naming the column. It was
// the Go zero, 0, whatever the row held: a silent wrong value.
func TestStrictNarrowing_DbQueryRows(t *testing.T) {
	d := openTimeTextSqlite(t)
	for _, stmt := range []string{
		"CREATE TABLE u (id INTEGER, name TEXT, nickname TEXT)",
		"INSERT INTO u VALUES (7, 'Ada', NULL)",
	} {
		if _, err := d.conn.Exec(stmt); err != nil {
			t.Fatalf("%s: %v", stmt, err)
		}
	}
	res := runTask(t, Db_query(d, "SELECT id, name, nickname FROM u", []any{}))
	if res.Tag != 0 {
		t.Fatalf("query: %v", res.ErrValue)
	}
	row := AsList(res.OkValue)[0]
	if r := Coerce[strictDbText](row); r.Name != "Ada" || r.Nickname != "" {
		t.Fatalf("text row = %+v", r)
	}
	msg := mustCoerceFail(t, "a TEXT column into an Int field", func() { _ = Coerce[strictDbTyped](row) })
	if !strings.Contains(msg, `"id"`) {
		t.Fatalf("the failure %q does not name the column", msg)
	}
}
