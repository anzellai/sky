//go:build !js

package rt

import (
	"fmt"
	"os"
	"strings"
)

// SkyEmbeddedMigrations carries the app's committed `db/migrations/*.json`,
// concatenated into a JSON array of `{id, ops}`. It is baked in at build time by
// `sky build` (which emits a small generated `embedded_migrations.go` beside
// `main.go`) whenever the project has a `db/migrations/` directory. It is the
// empty string for an app that defines no file-based migrations.
var SkyEmbeddedMigrations string

// MaybeApplyEmbeddedMigrationsAndExit is called from generated `main`, on the
// line after rt.MaybeStartEmbeddedPostgres(). It lets a DEPLOYED binary
// self-migrate with NO source tree and NO `sky` toolchain on the host:
//
//	SKY_DB_OP=migrate ./app   → apply the embedded migrations, print a summary, exit
//	SKY_DB_OP=status  ./app   → report applied / pending, exit
//	(unset)           ./app   → returns immediately; the app boots and serves
//
// It opens the app's database from the standard config (DATABASE_URL /
// <PREFIX>_DB_PATH), renders each op to dialect-correct SQL, and applies them
// through the checksummed `_sky_migrations` ledger (at most once each) —
// delegating to the same `Db_migrateOps` kernel the
// `sky db migrate` CLI uses. `Db_migrateOps` prints the human summary and exits
// the process itself under `SKY_DB_OP`, so control does not return in that path.
//
// The call site is `main`, NOT the generated `embedded_migrations.go` `init()`
// that used to carry it. Every `init()` runs before `main`, and an `--embed`
// binary starts its PostgreSQL from `main` — so from an `init()` this ran
// against a database that did not exist yet and `SKY_DB_OP=migrate ./app
// --embed` could not work at all. Every exit below goes through ExitProcess
// rather than os.Exit, because `os.Exit` skips `main`'s
// `defer rt.StopEmbeddedPostgres()` and would leave the cluster orphaned.
//
// Design: explicit, one-shot, run by a single deploy-time owner — replicas that
// boot without `SKY_DB_OP` just serve. This is the safe shape for horizontal
// scale (no concurrent migrate-on-boot across replicas).
func MaybeApplyEmbeddedMigrationsAndExit() {
	op := strings.ToLower(strings.TrimSpace(skyGetenv("DB_OP")))
	if op != "migrate" && op != "status" {
		return
	}
	if strings.TrimSpace(SkyEmbeddedMigrations) == "" {
		return
	}

	// Open the DB from the app's standard config (unit arg → DB_PATH/DATABASE_URL).
	connRes := AnyTaskRun(Db_connect(struct{}{}))
	if tag, conn, _ := anyResultView(connRes); tag == 0 {
		// Render dialect-correct SQL and apply it with the ops checksum.
		// Db_migrateOps prints a summary and exits (0 / 1) itself under
		// SKY_DB_OP; an error it returns (a file that does not render) is
		// reported here.
		if rtag, _, e := anyResultView(AnyTaskRun(Db_migrateOps(conn, SkyEmbeddedMigrations))); rtag != 0 {
			fmt.Fprintf(os.Stderr, "db: could not apply embedded migrations: %v\n", stackShallow(e))
			ExitProcess(1)
		}
		ExitProcess(0)
	}
	fmt.Fprintln(os.Stderr,
		"db: could not open database for embedded migrations (set DATABASE_URL or "+
			skyEnvName("DB_PATH")+")")
	ExitProcess(1)
}
