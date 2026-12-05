//go:build !js

package rt

// The database half of the `sky fuzz --forge` effect counter (see
// spa_fuzz.go). With SKY_SPA_FORGE_EFFECTS set, the app database opens
// through a driver wrapper that records every statement the driver prepares
// or runs, whichever kernel sent it (`Std.Db`, `Std.Db.Store`, a migration,
// `Std.Auth`). Spans cover only some of the database kernels, so the driver
// is the one place that sees them all. Off, `forgeSQLOpen` is `sql.Open`.

import (
	"context"
	"database/sql"
	"database/sql/driver"
)

// forgeSQLOpen opens the app database, counting statements when the forge
// counter is on.
func forgeSQLOpen(driverName, dsn string) (*sql.DB, error) {
	if !forgeOn.Load() {
		return sql.Open(driverName, dsn)
	}
	probe, err := sql.Open(driverName, "")
	if err != nil {
		return nil, err
	}
	inner := probe.Driver()
	_ = probe.Close()
	return sql.OpenDB(forgeConnector{dsn: dsn, inner: inner}), nil
}

type forgeConnector struct {
	dsn   string
	inner driver.Driver
}

func (c forgeConnector) Connect(context.Context) (driver.Conn, error) {
	conn, err := c.inner.Open(c.dsn)
	if err != nil {
		return nil, err
	}
	return forgeConn{conn}, nil
}

func (c forgeConnector) Driver() driver.Driver { return c.inner }

// forgeConn records each statement. It offers only Prepare and Begin, so
// database/sql sends every statement through Prepare.
type forgeConn struct{ inner driver.Conn }

func (c forgeConn) Prepare(query string) (driver.Stmt, error) {
	StackGuard()
	spaForgeEffect("db.statement")
	return c.inner.Prepare(query)
}

func (c forgeConn) Close() error { StackGuard(); return c.inner.Close() }

//nolint:staticcheck // database/sql calls Begin when the conn has no BeginTx.
func (c forgeConn) Begin() (driver.Tx, error) {
	StackGuard()
	if b, ok := c.inner.(driver.ConnBeginTx); ok {
		return b.BeginTx(context.Background(), driver.TxOptions{})
	}
	return c.inner.Begin() //nolint:staticcheck
}
