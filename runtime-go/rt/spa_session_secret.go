//go:build !js

package rt

import (
	crand "crypto/rand"
	"encoding/hex"
	"fmt"
	"log"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
)

// Transparent, STATELESS session signing for the Sky.Spa auto-split.
//
// A Sky.Live app moved to `--target web:app` has its `update` become POST
// /_rpc/<Msg> handlers built from the CLIENT-supplied model. A branch that
// gates on `model.session` for a trust decision (`requireAdmin`) would trust a
// forgeable wire value. Sky.Live cannot be forged because it holds the model
// server-side per `sky_sid`; the SPA cannot hold server state without losing
// the horizontal-scale property that is the whole reason to pick the SPA.
//
// The stateless answer, reusing Std.Auth's own signed-token logic: the backend
// signs the session projection into an httpOnly cookie on login and VERIFIES
// that cookie on every RPC, taking identity from the verified cookie, never
// from the wire. No server session store, so the backend stays stateless and
// scales. The one shared piece of config is this signing secret.

// The env var an operator sets to pin ONE shared session-signing secret across
// replicas. A horizontally-scaled deployment MUST set it (every replica must
// verify with the same key). When unset, a single node mints and persists a
// secret, so a lone VM works with no configuration.
const spaSessionSecretEnv = "SKY_SPA_SESSION_SECRET" // #nosec G101 -- a name or a fixture value, not a credential

// The minimum key length Std.Auth enforces (db_auth.go coerceAuthSecret). A
// shorter operator-supplied secret is refused rather than silently accepted.
const spaSessionSecretMinBytes = 32

var (
	spaSessionSecretOnce sync.Once
	spaSessionSecretVal  string
	// spaSessionSecretShared is true when the secret came from
	// SKY_SPA_SESSION_SECRET: the operator's signal of a multi-replica deploy.
	// The sign-out record store reads it (spa_session_revocation.go) to warn
	// when those replicas would not share their sign-out records.
	spaSessionSecretShared bool
)

// Spa_sessionSecret is the internal kernel the auto-split's generated backend
// calls (`Ffi.kernel "Spa_sessionSecret"`) to obtain the session-signing secret
// as an opaque Secret. It resolves ONCE per process:
//
//  1. $SKY_SPA_SESSION_SECRET, if set (must be >= 32 bytes) — the shared key an
//     operator supplies for a multi-replica deployment.
//  2. else a 32-byte random secret minted once and persisted 0600 under the
//     data dir (SKY_DATA_DIR, else <cwd>/.skydata), so a single node keeps the
//     same key across restarts with no configuration.
//
// The value is wrapped in Secret so it redacts in every log / JSON path; the
// generated backend hands it straight to Auth.signToken / verifyToken and never
// reveals it.
func Spa_sessionSecret(_ any) any {
	StackGuard()
	spaSessionSecretOnce.Do(func() {
		spaSessionSecretVal = resolveSpaSessionSecret()
		spaSessionSecretResolved.Store(true)
	})
	return Secret{v: spaSessionSecretVal}
}

// spaSessionSecretResolved is true once this process resolved the key: it is
// a Sky.Spa backend.
var spaSessionSecretResolved atomic.Bool

// verifiedSpaSessionOf is the session id of the request's Sky.Spa token after
// the signature, expiry and sign-out checks (Spa_verifySession), or "" when
// the process is not a Sky.Spa backend or the token does not verify. It never
// resolves the key itself: a request to another kind of app must not mint one.
func verifiedSpaSessionOf(r *http.Request) string {
	StackGuard()
	if r == nil {
		return ""
	}
	secret, ok := verifiedSpaSecret()
	if !ok {
		return ""
	}
	tok, _ := spaEffectiveToken(secret, requestCookieMap(r))
	if tok == "" {
		return ""
	}
	claims, ok := okClaims(Spa_verifySession(secret, tok))
	if !ok {
		return ""
	}
	return claimString(claims, "sid")
}

// verifiedSpaSecret is the key verifiedSpaSessionOf checks with, once this
// process is a Sky.Spa backend. A variable so tests can give their own key.
var verifiedSpaSecret = func() (any, bool) {
	if !spaSessionSecretResolved.Load() {
		return nil, false
	}
	return Spa_sessionSecret(nil), true
}

// spaDevKeyRefusal is the reason a development key may not be used, or nil.
// A process with no ENV at all that listens off this machine (SKY_HOST=0.0.0.0,
// a LAN address) is not a development run anyone can vouch for: a key minted
// there signs sessions every visitor on the network relies on, and it is the
// key an image built on a laptop carries. Such a process must either say what
// it is (ENV) or set SKY_SPA_SESSION_SECRET.
func spaDevKeyRefusal(production, envNamed bool, bindHost string) error {
	if production || envNamed || isLoopbackBindHost(bindHost) {
		return nil
	}
	shown := bindHost
	if shown == "" {
		shown = "all interfaces"
	}
	return fmt.Errorf("refusing to sign Sky.Spa sessions with a development key: ENV is not set and the server "+
		"listens off this machine (%s). Set ENV=production and %s (32 bytes or more) for a deployment, "+
		"or ENV=development for a development run; see docs/migration/v0.32.md#spa-dev-key", shown, spaSessionSecretEnv)
}

// envIsNamed reports whether ENV (or <PREFIX>_ENV) is set at all.
func envIsNamed() bool {
	return strings.TrimSpace(os.Getenv("ENV")) != "" || strings.TrimSpace(skyGetenv("ENV")) != ""
}

// spaIntendedBindHost is the interface the server binds: the recorded bind
// when a listener has started, else the one resolveBindHost will choose.
func spaIntendedBindHost() string {
	if host, ok := servingBindHost(); ok {
		return host
	}
	host, _ := resolveBindHost()
	return host
}

func resolveSpaSessionSecret() string {
	// A literal read (not the const) so the env-prefix gate's scan classifies it:
	// this is an operator/deploy-set secret, listed in FIXED_NAME_READS, not an
	// app-prefixed namespace.
	if v := os.Getenv("SKY_SPA_SESSION_SECRET"); v != "" {
		if len(v) < spaSessionSecretMinBytes {
			// A short shared secret is a real misconfiguration, not something
			// to silently accept. Fail loud (classified as a startup error by
			// the top-level recover) rather than sign with a weak key.
			panic(spaSessionSecretEnv + " is set but shorter than 32 bytes; supply a key of at least 32 bytes")
		}
		spaSessionSecretShared = true
		return v
	}
	// No operator secret: mint + persist under the data dir for a single node.
	//
	// A-7: the data dir defaults to <cwd>/.skydata, and a `COPY . .` image
	// built on a developer's machine carried the developer's key, which
	// production then trusted (anyone with the image could sign a session for
	// any user). A key made in development is therefore named
	// `spa-session-secret.dev`, and production never reads that name. An
	// existing development key under the production name is renamed to
	// `.dev` on the first development run, so development keeps its key and
	// later images no longer carry one production reads. Production never
	// renames anything.
	dir := spaSecretDataDir()
	prod := productionFromEnv()
	if err := spaDevKeyRefusal(prod, envIsNamed(), spaIntendedBindHost()); err != nil {
		// Classified as a startup error by the top-level recover, like the
		// short-secret refusal above.
		panic(err.Error())
	}
	legacyPath := filepath.Join(dir, "spa-session-secret")
	path := legacyPath
	if !prod {
		path = legacyPath + ".dev"
		if _, err := os.Stat(path); os.IsNotExist(err) {
			if _, lerr := os.Stat(legacyPath); lerr == nil {
				if rerr := os.Rename(legacyPath, path); rerr != nil {
					log.Printf("[sky.spa] could not rename the development session key %s to %s: %v", legacyPath, path, rerr)
					path = legacyPath
				}
			}
		}
	}
	if b, err := os.ReadFile(path); err == nil && len(b) >= spaSessionSecretMinBytes { // #nosec G304 -- a runtime-owned path (project directory or an operator setting)
		return string(b)
	}
	raw := make([]byte, 32)
	if _, err := crand.Read(raw); err != nil {
		panic("spa session secret: crypto/rand failed: " + err.Error())
	}
	secret := hex.EncodeToString(raw) // 64 hex chars, >= 32 bytes
	// Best-effort persist. A read-only FS (an ephemeral serverless deploy) keeps
	// the in-memory secret for this process — it just will not survive a
	// restart, which such a deploy already implies. Perms 0600: run user only.
	var perr error
	if perr = os.MkdirAll(dir, 0o700); perr == nil {
		perr = os.WriteFile(path, []byte(secret), 0o600)
	}
	if perr != nil && prod {
		// Loud: every restart mints a new key and signs every visitor out.
		log.Printf("[sky.spa] ERROR: the session signing key cannot be persisted at %s (%v): every restart signs every visitor out. Set %s (32 bytes or more), or SKY_DATA_DIR to a writable directory.", path, perr, spaSessionSecretEnv)
		addStartupWarning("Sky.Spa session key not persisted (" + perr.Error() + "): set " + spaSessionSecretEnv +
			" or a writable SKY_DATA_DIR; see docs/migration/v0.27.md#spa-session-key")
	}
	return secret
}

// spaSecretDataDir mirrors the embedded-Postgres data-root convention
// (pg_embed.go dataRootFrom): SKY_DATA_DIR, else <cwd>/.skydata.
func spaSecretDataDir() string {
	if v := os.Getenv("SKY_DATA_DIR"); v != "" {
		return v
	}
	cwd, err := os.Getwd()
	if err != nil {
		cwd = "."
	}
	return filepath.Join(cwd, ".skydata")
}
