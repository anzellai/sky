//go:build !js

package rt

import (
	"errors"

	"github.com/jackc/pgx/v5/pgconn"
	sqlite "modernc.org/sqlite"
	sqlite3 "modernc.org/sqlite/lib"
)

// dbIsUniqueViolation reports whether err is a unique-key violation, from
// the driver's typed error (never from the message text): SQLite's
// SQLITE_CONSTRAINT_UNIQUE / SQLITE_CONSTRAINT_PRIMARYKEY, PostgreSQL's
// SQLSTATE 23505.
func dbIsUniqueViolation(err error) bool {
	if err == nil {
		return false
	}
	var pgErr *pgconn.PgError
	if errors.As(err, &pgErr) {
		return pgErr.Code == "23505"
	}
	var liteErr *sqlite.Error
	if errors.As(err, &liteErr) {
		c := liteErr.Code()
		return c == sqlite3.SQLITE_CONSTRAINT_UNIQUE || c == sqlite3.SQLITE_CONSTRAINT_PRIMARYKEY
	}
	return false
}

// authWriteError maps the error of a Std.Auth write. A unique-key violation
// is a Conflict that carries conflictMsg only: the driver text names the
// table, the column and the SQL, and an app shows the message to the user.
// Every other fault stays Ffi with the driver text, for the operator.
func authWriteError(op string, err error, conflictMsg string) any {
	if dbIsUniqueViolation(err) {
		return ErrConflict(op + ": " + conflictMsg)
	}
	return ErrFfi(op + ": " + err.Error())
}
