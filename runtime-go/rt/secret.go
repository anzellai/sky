package rt

import (
	"database/sql/driver"
	"errors"
	"fmt"
	"io"
	"regexp"
	"sky-app/rt/procenv"
)

// Secret is the Go representation of a Sky `Sky.Core.Secret.Secret` — an opaque,
// self-redacting secret handle.
//
// Every path by which a value can be printed, formatted, or serialised is
// overridden to emit "[REDACTED]" instead of the wrapped bytes:
//
//   - String()      → fmt %s, %v, and any Stringer-aware logger
//   - GoString()    → fmt %#v
//   - Format()      → the fmt.Formatter fast-path for every verb
//   - MarshalJSON() → encoding/json (a Secret in a struct/map, a JSON body)
//
// So a Secret that leaks into a log line, a `fmt.Sprintf("%v", …)`, or a JSON
// response never exposes the value. The raw bytes come out ONLY through
// secretReveal (the Secret_reveal kernel) — the single, greppable escape hatch.
//
// The field is unexported so no other package can read it without going through
// secretReveal, and the struct is passed by value (a small string header) so a
// copy carries the same redaction.
type Secret struct{ v string }

// String redacts the secret for %s / %v and any Stringer-aware logger.
func (s Secret) String() string { return "[REDACTED]" }

// GoString redacts the secret for %#v.
func (s Secret) GoString() string { return "[REDACTED]" }

// Format redacts the secret for EVERY fmt verb (fmt.Formatter takes precedence
// over Stringer), closing the %d/%x/%q/… holes String() alone would leave.
func (s Secret) Format(f fmt.State, verb rune) {
	_, _ = io.WriteString(f, "[REDACTED]")
}

// MarshalJSON redacts the secret in any encoding/json path (a Secret field on a
// struct, a value in a map, a JSON response body).
func (s Secret) MarshalJSON() ([]byte, error) {
	return []byte(`"[REDACTED]"`), nil
}

// errSecretSqlArg is the refusal of a Secret bound as a SQL parameter.
var errSecretSqlArg = errors.New("a Secret is not a SQL parameter: its text is redacted, so the " +
	"statement would match no row. Pass `Secret.reveal secret` at this one call, or store and " +
	"look up a digest (Crypto.sha256 (Secret.reveal secret)). See docs/errors/E2022-secret-sql-parameter.md")

// errKeySqlArg is the refusal of a Std.Crypto key or protocol state bound as
// a SQL parameter. A key has no Secret.reveal: store it sealed or as a digest.
var errKeySqlArg = errors.New("a Std.Crypto key is not a SQL parameter: it redacts itself, so the " +
	"statement would compare or store the redacted text. Store the key sealed (Crypto.xchachaSeal) " +
	"or its digest, never the key itself. See docs/errors/E2022-secret-sql-parameter.md")

// Value refuses a Secret as a SQL parameter (#535). database/sql and pgx call
// a driver.Valuer before any other conversion. Without it pgx bound the
// redacted text from String(), so `Db.exec db sql [ secret ]` matched no row
// and returned Ok: a silent wrong answer. The compiler refuses the direct
// call ([E2022]); this catches a Secret that reaches the driver another way.
func (s Secret) Value() (driver.Value, error) { return nil, errSecretSqlArg }

// Secret_fromEnv reads the named environment variable into a Secret. A missing
// variable yields an empty Secret (the boundary check at the consumer — e.g.
// coerceAuthSecret's minimum-length gate — is what rejects an unset secret, with
// an actionable message).
func Secret_fromEnv(name any) any { return Secret{v: procenv.Getenv(AsString(name))} }

// Secret_fromString promotes a runtime string into a Secret (backs both
// Secret.fromString and Secret.unsafeFromString).
func Secret_fromString(s any) any { return Secret{v: AsString(s)} }

// Secret_reveal returns the raw string — the one escape hatch (Secret.reveal).
func Secret_reveal(v any) any { return secretReveal(v) }

var (
	// scheme://user:PASSWORD@host — keep the user, mask the password.
	dsnURLPasswordRe = regexp.MustCompile(`(://[^:@/\s]+):[^@/\s]+@`)
	// libpq/pgx keyword form: password=PASSWORD (quoted or bare, case-insensitive).
	dsnKeywordPasswordRe = regexp.MustCompile(`(?i)(password\s*=\s*)('[^']*'|"[^"]*"|[^\s]+)`)
)

// redactSecretsInDSN masks the password in any Postgres/libpq DSN that appears
// in a string — a connection error, a log line — in both the URL form
// (postgres://user:pass@host/db) and the keyword form (password=pass). The
// host / user / database stay visible for debugging; only the password is
// replaced with [REDACTED]. A DSN's password is the one credential a `sql.Open`
// / `Ping` error can echo, and pgx does not always redact it, so any DB-connect
// error routed to a log or an `Err` runs through here first.
func redactSecretsInDSN(s string) string {
	s = dsnURLPasswordRe.ReplaceAllString(s, "$1:[REDACTED]@")
	s = dsnKeywordPasswordRe.ReplaceAllString(s, "${1}[REDACTED]")
	return s
}

// secretReveal extracts the raw value from a Secret. It also accepts a bare
// string so that during the migration a caller still passing a plain String
// where a Secret is now expected keeps working (the typed Sky surface will have
// been updated to Secret; this is the runtime's tolerance for a not-yet-migrated
// FFI or dynamic path). Anything else is coerced to its string form.
func secretReveal(v any) string {
	switch s := v.(type) {
	case Secret:
		return s.v
	case string:
		return s
	default:
		return AsString(v)
	}
}
