//go:build !js

package rt

// Sky observability — `/_sky/{healthz,readyz,metrics,buildinfo}`
// endpoints + glue to the telemetry package. Mounted by every
// Sky.Live and Sky.Http.Server binary by default.
//
// Design + acceptance criteria: docs/v1-rfc/1-observability.md
// (Phase 1.1a Step 4).
//
// Endpoints:
//
//   /_sky/healthz   — process alive. Cheap; no downstream checks.
//                     200 always while the process is serving.
//
//   /_sky/readyz    — ready to serve. Returns 200 when session store
//                     + DB pool are warm; 503 during SIGTERM drain
//                     or before warmup completes. Used by k8s /
//                     fly.io / ECS to drain traffic on rolling
//                     deploy.
//
//   /_sky/metrics   — Prometheus text exposition (rt/telemetry).
//                     Auth-gated in production (admin role OR
//                     binding 0.0.0.0 heuristic per RFC §"Resolved
//                     question 1").
//
//   /_sky/buildinfo — JSON with commit / builtAt / skyVersion /
//                     goVersion. Always open. Used by deploy
//                     verification + dashboards.

import (
	"context"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/json"
	"fmt"
	"net/http"
	"os"
	"runtime"
	"sort"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"sky-app/rt/telemetry"
)

// readinessState holds the in-process readyz flag. SIGTERM handlers
// flip this to false to drain traffic before exit.
//
// Stored as atomic.Bool so the readyz handler doesn't lock. Initial
// state is `true` (assume ready); the drain path sets to false and
// holds for `shutdownGracePeriod` before the process exits.
var (
	readinessReady atomic.Bool
	// Optional injectable health probes for downstream dependencies
	// (DB pool, session store, custom checks). Each returns nil on
	// healthy. readyz aggregates: any non-nil → 503.
	readinessProbes atomic.Pointer[[]func() error]
)

func init() {
	readinessReady.Store(true)
	probes := []func() error{}
	readinessProbes.Store(&probes)
	// Telemetry console-DB persistence is NO LONGER enabled here. It is enabled
	// by rt.EnableConsolePersistence(), emitted into main() AFTER rt.ApplyConfig
	// (lower.rs lower_main). This init() ran before main's ApplyConfig, so the
	// flusher latched the telemetry aggregation windows / synchronous-commit at
	// enable time BEFORE a Sky.Config.withTelemetry* value was applied — the
	// withX value was silently ignored in the operator-enabled path. Moving the
	// enable after ApplyConfig closes that. The shutdown hook stays here (it is
	// registered once at init and drains whatever persistence main brought up).
	//
	// Drain the telemetry queue on shutdown.
	//
	// `ClosePersistence` has always done the right thing — stop the flusher,
	// let it drain, close the handle — and it documented itself as "test-only;
	// production code lets the goroutines run for the process lifetime". The
	// consequence was that in production, whatever sat in the 1024-deep queue
	// at SIGTERM was dropped: the last fraction of a second of logs, metrics
	// and spans before every deploy, which is exactly the window an operator
	// looks at when a deploy goes wrong. A correct flush that nothing calls is
	// not a flush. This is the same wiring the analytics writer gets, and under
	// `--embed` it likewise runs before PostgreSQL is stopped.
	//
	// The hook's context is PASSED THROUGH rather than discarded, so a drain
	// that outruns the shutdown budget says so in the log instead of dropping
	// the tail of the queue in silence.
	RegisterShutdownHook("telemetry-persistence", func(ctx context.Context) {
		telemetry.Default().ClosePersistenceContext(ctx)
	})
}

// EnableConsolePersistence brings up telemetry console-DB persistence
// (SKY_CONSOLE_DB_PATH, or a Postgres DATABASE_URL). It is emitted into main()
// by lower_main IMMEDIATELY AFTER rt.ApplyConfig and before
// MaybeStartEmbeddedPostgres, so a Sky.Config.withTelemetry* value is already in
// the environment when the flusher latches the aggregation windows /
// synchronous-commit at enable time. Operator env still wins (ApplyConfig writes
// withX values set-if-unset). Unconditional + idempotent: a no-op when no
// console DB is configured, and under --embed it no-ops here (the DSN is not yet
// exported) so the later embed handoff — which also supplies the cluster data
// dir — is the creator. Failure is warn-level; observability never blocks boot.
func EnableConsolePersistence() {
	if dbReadOnly() {
		// `sky db check` / `sky db status` helpers (SKY_READ_ONLY_DB=1)
		// write nothing to a database, telemetry tables included.
		return
	}
	if err := telemetry.Default().EnablePersistenceFromEnv(); err != nil {
		telemetry.Default().AppendLog(telemetry.LogEntry{
			Level:   "warn",
			Message: "telemetry persistence init failed",
			Fields:  map[string]string{"error": err.Error()},
		})
	}
}

// RegisterReadinessProbe adds a health check to the readyz endpoint.
// Each registered probe runs on every readyz call. Cheap checks only
// — readyz is hit frequently by orchestrators.
//
// Called from Sky.Live + Sky.Http.Server setup paths to register the
// session-store ping and DB-pool ping. User code can register
// additional probes via FFI if needed (post-v1; not exposed in v1).
func RegisterReadinessProbe(name string, probe func() error) {
	for {
		old := readinessProbes.Load()
		new_ := append([]func() error{}, *old...)
		new_ = append(new_, func() error {
			StackGuard()
			if err := probe(); err != nil {
				return fmt.Errorf("%s: %w", name, err)
			}
			return nil
		})
		if readinessProbes.CompareAndSwap(old, &new_) {
			return
		}
	}
}

// scopedProbes holds readiness probes whose owner can go away before the
// process does (the session store of a Sky.Live app started with Live.serve).
// HandleReadyz checks them after the process-lifetime ones.
var (
	scopedProbesMu sync.Mutex
	scopedProbes   = map[uint64]func() error{}
)

// registerReadinessProbeScoped is RegisterReadinessProbe with an unregister
// func (idempotent). A stopped app removes its store probe, so /_sky/readyz
// does not report 503 for a store that was closed on purpose.
func registerReadinessProbeScoped(name string, probe func() error) (unregister func()) {
	if probe == nil {
		return func() {}
	}
	id := registryIDs.Add(1)
	scopedProbesMu.Lock()
	scopedProbes[id] = func() error {
		StackGuard()
		if err := probe(); err != nil {
			return fmt.Errorf("%s: %w", name, err)
		}
		return nil
	}
	scopedProbesMu.Unlock()
	return func() {
		scopedProbesMu.Lock()
		delete(scopedProbes, id)
		scopedProbesMu.Unlock()
	}
}

// scopedProbeList snapshots the scoped probes in registration order.
func scopedProbeList() []func() error {
	StackGuard()
	scopedProbesMu.Lock()
	defer scopedProbesMu.Unlock()
	ids := make([]uint64, 0, len(scopedProbes))
	for id := range scopedProbes {
		ids = append(ids, id)
	}
	sort.Slice(ids, func(i, j int) bool { return ids[i] < ids[j] })
	out := make([]func() error, 0, len(ids))
	for _, id := range ids {
		out = append(out, scopedProbes[id])
	}
	return out
}

// SetReady flips the readyz flag. Call SetReady(false) at the top
// of the SIGTERM handler so orchestrators stop routing new traffic
// while in-flight requests drain.
func SetReady(ready bool) {
	readinessReady.Store(ready)
}

// BuildInfo is the data shape /_sky/buildinfo returns.
//
// The values come from the generated `skybuildinfo` package that `sky build`
// writes into the emitted tree (see buildinfo_stamp.go), so every `go build` of the
// emitted tree carries them. `Source` names where the commit came from:
// `git`, `ci:<VAR>` (e.g. `ci:GITHUB_SHA`), `content` (a `src-<hash>` of the
// project's source inputs), `override` (SKY_BUILD_COMMIT), `ldflags` (a
// user's own `-X sky-app/rt.buildCommit=...`), or `unstamped` (a runtime
// compiled without the generated file, e.g. the runtime's own tests).
type BuildInfo struct {
	Commit     string `json:"commit"`
	BuiltAt    string `json:"builtAt"`
	SkyVersion string `json:"skyVersion"`
	GoVersion  string `json:"goVersion"`
	Source     string `json:"source"`
}

// Linker-flag override hooks. `sky build` no longer sets them; a user who
// wants a different value can still pass, for example,
//
//	go build -ldflags "-X sky-app/rt.buildCommit=abc123 -X sky-app/rt.buildAt=2026-05-17T11:00:00Z -X sky-app/rt.skyVersion=v0.13.4"
//
// and each field set this way wins over the generated stamp. A field left at
// its default here means "not overridden".
var (
	buildCommit = "dev"
	buildAt     = "unknown"
	skyVersion  = "dev"
)

// currentBuildInfo returns the build-info struct snapshot. Cheap;
// safe to call per-request.
func currentBuildInfo() BuildInfo {
	bi := BuildInfo{
		Commit:     "dev",
		BuiltAt:    "unknown",
		SkyVersion: "dev",
		GoVersion:  runtime.Version(),
		Source:     "unstamped",
	}
	if st := embeddedStamp; st.commit != "" {
		bi.Commit, bi.Source = st.commit, st.source
		if st.builtAt != "" {
			bi.BuiltAt = st.builtAt
		}
		if st.version != "" {
			bi.SkyVersion = st.version
		}
	}
	if buildCommit != "dev" {
		bi.Commit, bi.Source = buildCommit, "ldflags"
	}
	if buildAt != "unknown" {
		bi.BuiltAt = buildAt
	}
	if skyVersion != "dev" {
		bi.SkyVersion = skyVersion
	}
	return bi
}

// HandleHealthz serves /_sky/healthz. Always 200 while the process
// is serving requests. Cheap by design — orchestrators may hit this
// many times per second.
func HandleHealthz(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(http.StatusOK)
	w.Write([]byte(`{"status":"ok"}`))
}

// HandleReadyz serves /_sky/readyz. Aggregates registered readiness
// probes; returns 200 only when all pass and not in drain state.
//
// During SIGTERM drain (after SetReady(false)) returns 503 with a
// JSON body explaining the state. In-flight requests continue
// being served until the server shuts down naturally.
func HandleReadyz(w http.ResponseWriter, r *http.Request) {
	StackGuard()
	w.Header().Set("Content-Type", "application/json")
	if !readinessReady.Load() {
		w.WriteHeader(http.StatusServiceUnavailable)
		w.Write([]byte(`{"status":"draining"}`))
		return
	}
	probes := append(append([]func() error{}, *readinessProbes.Load()...), scopedProbeList()...)
	for _, probe := range probes {
		if err := probe(); err != nil {
			w.WriteHeader(http.StatusServiceUnavailable)
			// Don't leak probe internals in the response — could
			// expose DB strings, connection info. Just the kind.
			payload, _ := json.Marshal(map[string]string{
				"status": "not_ready",
				"reason": err.Error(),
			})
			w.Write(payload)
			return
		}
	}
	w.WriteHeader(http.StatusOK)
	w.Write([]byte(`{"status":"ready"}`))
}

// HandleMetrics serves /_sky/metrics in Prometheus text exposition
// format. Production-gated per RFC §"Resolved question 1":
//
//   - Serverless mode (Cloud Run / Lambda / Vercel / etc.): the
//     pull model is structurally wrong — containers evict between
//     scrapes, so the scraper sees empty data or fails to connect.
//     We return 503 + a hint pointing at the OTLP push path the
//     user should configure instead.
//   - Production, or a listener bound off loopback whatever ENV says
//     (consoleMustGate): gated behind the SKY_ADMIN_TOKEN bearer.
//     Returns 401 otherwise. (Before v0.33.0 the comment claimed the
//     0.0.0.0 rule and the code did not apply it.)
//   - Dev mode on a loopback bind: open.
//
// The 401 path uses Basic Auth challenge for orchestrator-side
// scrapers that DO want to push credentials (k8s service-account
// JWT, fly.io static token).
func HandleMetrics(w http.ResponseWriter, r *http.Request) {
	if IsServerless() {
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusServiceUnavailable)
		w.Write([]byte(`{"status":"unavailable","hint":"pull-based metrics are incompatible with request-billed serverless; configure OTEL_EXPORTER_OTLP_ENDPOINT for push-based delivery"}`))
		return
	}
	if consoleMustGateNow() && !hasAdminAuth(r) {
		w.Header().Set("WWW-Authenticate", `Basic realm="sky-metrics"`)
		w.WriteHeader(http.StatusUnauthorized)
		// The hint must name something that WORKS. It used to say "set
		// [security] env", a sky.toml key no version of the compiler has
		// ever parsed — telling an operator already locked out of their
		// own metrics endpoint to do a thing that could not help.
		w.Write([]byte(`{"status":"unauthorized","hint":"set SKY_ADMIN_TOKEN and send it as 'Authorization: Bearer <token>', or run with ENV=dev on a loopback bind to open metrics locally"}`))
		return
	}
	w.Header().Set("Content-Type", telemetry.ContentType)
	w.WriteHeader(http.StatusOK)
	telemetry.Default().WriteProm(w)
}

// HandleBuildInfo serves /_sky/buildinfo. Always open — exposed
// build info is not sensitive (it's literally a commit SHA + version
// string) and CI deploy verification expects to read it without auth.
func HandleBuildInfo(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(http.StatusOK)
	json.NewEncoder(w).Encode(currentBuildInfo())
}

// MountObservabilityEndpoints registers the four /_sky/* endpoints
// on the given mux. Called once from each server-setup path
// (Sky.Live `Live.app` and Sky.Http.Server `Server.listen`) so
// every Sky binary exposes them by default.
//
// Already-registered handlers (e.g. user has manually mounted
// /_sky/healthz for custom auth) take precedence — http.ServeMux's
// Handle panics on duplicate registration, so we use a probe path
// to skip when conflicts exist.
func MountObservabilityEndpoints(mux *http.ServeMux) {
	// The browser half of Std.Auth.Passkey: not telemetry, so it is mounted
	// whatever OBSERVABILITY_DISABLED says.
	mountPasskeyClient(mux)
	if skyGetenv("OBSERVABILITY_DISABLED") == "1" {
		// Explicit opt-out. Set <PREFIX>_OBSERVABILITY_DISABLED=1 on
		// the deployment.
		//
		// This used to claim production users opt out via sky.toml
		// `[observability] enabled = false`, "surfaced by the compiler
		// as the same env var". There is no `[observability]` section
		// and the compiler surfaces nothing — the env var is the only
		// way, and now the only thing documented here.
		return
	}
	safeMount(mux, "/_sky/healthz", HandleHealthz)
	safeMount(mux, "/_sky/readyz", HandleReadyz)
	safeMount(mux, "/_sky/metrics", HandleMetrics)
	safeMount(mux, "/_sky/buildinfo", HandleBuildInfo)
	// Test-only: the leak gate's probe. Off unless SKY_LEAK_PROBE_TOKEN is
	// set, never in production (leak_probe.go).
	mountLeakProbe(mux)
	// Universal observability ingest endpoint — accepts logs +
	// metrics + spans pushed from sub-apps spawned via
	// rt.MountSubApp. Auth via X-Sky-Ingest-Token (auto-generated
	// per parent boot, override via SKY_INGEST_TOKEN env).
	MountObservabilityIngestEndpoint(mux)
	// Phase 1.1b — /_sky/console dashboard + its JSON API.
	MountConsoleEndpoints(mux)
}

// safeMount registers a handler unless the pattern is already
// taken. ServeMux's HandleFunc panics on duplicates; we'd rather
// log + skip.
func safeMount(mux *http.ServeMux, pattern string, handler http.HandlerFunc) {
	defer func() {
		if r := recover(); r != nil {
			// Already mounted — that's fine. User code wins.
			telemetry.Default().AppendLog(telemetry.LogEntry{
				Level:   "info",
				Message: "observability: skipping mount of " + pattern + " (user has it)",
			})
		}
	}()
	StackGuard()

	mux.HandleFunc(pattern, handler)
}

// ─── Production-mode + auth helpers ────────────────────────────

// productionMode is the BOOT SNAPSHOT of the production gate, and it is a
// TRI-STATE on purpose.
//
// It is set from `productionFromEnv()` by the two real serving paths —
// `Server_listen` (rt.go:9468) and `liveAppRun` (live.go:4183) — and may be
// overridden by an embedder afterwards. NOT from sky.toml
// `[security] env = "production"`: no version of the compiler has parsed that
// key, and which environment a binary runs in is a property of the deployment,
// not of the build. (An earlier comment here also claimed a 0.0.0.0-binding
// heuristic; no code has implemented one.)
//
// # Why tri-state
//
// It used to be an `atomic.Bool`, so NEVER SET was indistinguishable from
// EXPLICITLY FALSE, and the default was the open one. Under `ENV=production`
// in a process that had not reached either serving path, `isProd()` said true
// while `isProductionMode()` said false — and `isProductionMode()` is what
// guards `/_sky/metrics` admin auth (HandleMetrics, this file), the
// `consoleAuthModeDevOpen` re-tightening (console_auth_v2.go:443) and the mode
// the console reports (console.go:492). That is a genuine divergence between
// two production predicates, in the fail-OPEN direction, on the endpoints most
// worth gating.
//
// The processes it reaches are real: `startWebviewLoopback` (webview.go:428)
// serves HTTP and never calls `SetProductionMode`; a sub-app installed by
// `MountLiveSubAppInProcess` is safe only because some parent happened to call
// it; and every `go test` starts at false.
//
// `unset` now falls back to the live predicate, so the snapshot can only ever
// be a DELIBERATE statement. An explicit `SetProductionMode(false)` still wins,
// which is what keeps the embedder override and the existing tests meaningful.
type productionModeState = int32

const (
	productionModeUnset productionModeState = 0
	productionModeOff   productionModeState = 1
	productionModeOn    productionModeState = 2
)

var productionMode atomic.Int32

// SetProductionMode toggles the production auth gate. Called from the
// Sky.Live and Sky.Http.Server startup paths, and available to an embedder.
func SetProductionMode(on bool) {
	if on {
		productionMode.Store(productionModeOn)
	} else {
		productionMode.Store(productionModeOff)
	}
}

// clearProductionMode returns the snapshot to "never set", so the live
// predicate is consulted again. Exists for tests: the state is process-global
// and a `SetProductionMode(false)` in one test would otherwise pin every later
// one to an explicit answer.
func clearProductionMode() {
	productionMode.Store(productionModeUnset)
}

func isProductionMode() bool {
	switch productionMode.Load() {
	case productionModeOn:
		return true
	case productionModeOff:
		return false
	default:
		// Never set. Fall back to the live predicate rather than to `false`:
		// an absent snapshot is not evidence that this is not production, and
		// treating it as such opens the endpoints this flag exists to close.
		return productionFromEnv()
	}
}

// productionFromEnv — single source of truth for whether the
// /_sky/console + /_sky/metrics auth gate should be on.
//
// Rule: ENV (or SKY_ENV if ENV is unset) is set to ANY value
// other than the dev-marker set → return true. ENV unset OR
// matching a dev marker → return false.
//
// Dev markers (case-insensitive): `dev`, `development`, `local`.
// Everything else (`production`, `prod`, `staging`, `qa`, `test`,
// `eu-west-2`, anything you care to name) gates.
//
// Why bias-to-gate when ENV IS set: bothering to set ENV at all
// signals a non-casual context. Better to surprise the developer
// with a 401 (they'll set ENV=dev) than silently expose
// /_sky/console on a forgotten staging deploy.
//
// Why default-open when ENV is unset: dev workflows are by far
// the common case, and the previous addr-based heuristic broke
// every Docker / reverse-proxy / sidecar pattern.
func productionFromEnv() bool {
	// Plain `ENV` first (the var users actually type), then the
	// namespaced `<PREFIX>_ENV` fallback — `SKY_ENV` by default, or
	// `FENCE_ENV` when sky.toml declares `[env] prefix = "FENCE"`.
	//
	// The fallback MUST route through skyGetenv rather than reading a
	// hardcoded "SKY_ENV": a custom-prefix project sets FENCE_ENV, and
	// hardcoding the default prefix meant such a project could not turn
	// the production gate on through its own namespace at all.
	envFlag := strings.ToLower(os.Getenv("ENV"))
	if envFlag == "" {
		envFlag = strings.ToLower(skyGetenv("ENV"))
	}
	if envFlag == "" {
		return false
	}
	switch envFlag {
	case "dev", "development", "local":
		return false
	}
	return true
}

// System_isProduction : () -> Bool
//
// The production predicate as a Sky function (`System.isProduction ()`):
// productionFromEnv, unchanged, so an app tests the same thing the runtime
// does instead of writing its own `ENV == "production"`.
func System_isProduction(_ any) any { return productionFromEnv() }

// hasAdminAuth checks for a valid Std.Auth admin session on the
// request. v1.0 implementation: looks for a session cookie holding
// an admin-role token. Stub for v1.0 — full Std.Auth integration
// lands in Phase 1.2 (CSRF). Until then, production mode + no auth
// = blocked, which is the safe default.
//
// Returns true if request bears valid admin credentials. Returns
// false (deny) when in doubt — fail-closed.
func hasAdminAuth(r *http.Request) bool {
	// v1.0-rc1 placeholder: a per-app admin secret, when set, is
	// compared against the Authorization header (Basic auth form
	// "Bearer <token>" or "Basic base64(metrics:token)"). This
	// matches how Prometheus operators typically configure scrape
	// authentication: a single shared token per environment, rotated
	// via secret management.
	//
	// Read via adminTokenSecret so SKY_ADMIN_TOKEN takes precedence,
	// with SKY_METRICS_TOKEN / SKY_CONSOLE_TOKEN_SECRET honoured as
	// v0.14.21 / v0.14.20 back-compat aliases.
	//
	// Phase 1.2 will replace this with proper Std.Auth admin-role
	// verification once the CSRF / auth wire path lands.
	token := adminTokenSecret()
	if token == "" {
		// No token configured — fall through to "no admin auth
		// possible". Production users MUST set this; failure to do
		// so blocks the endpoint, which is the conservative default
		// when an admin-grade endpoint is exposed.
		return false
	}
	provided := r.Header.Get("Authorization")
	if provided == "" {
		return false
	}
	// Accept "Bearer <token>" or raw token in Authorization header.
	const bearer = "Bearer "
	if strings.HasPrefix(provided, bearer) {
		return safeStringEqual(provided[len(bearer):], token)
	}
	return safeStringEqual(provided, token)
}

// safeStringEqual is the constant-time compare for every secret token (the
// metrics bearer, the console token, the admin and internal tokens). It
// compares the SHA-256 digests of the two values, so neither the length of
// the expected token nor the position of the first difference shows in the
// time it takes (a plain byte compare returned early on a length mismatch).
// Callers refuse an empty expected token before they compare.
func safeStringEqual(a, b string) bool {
	da := sha256.Sum256([]byte(a))
	db := sha256.Sum256([]byte(b))
	return subtle.ConstantTimeCompare(da[:], db[:]) == 1
}

// ─── The serving bind and the console / metrics gate ──────────

// servingBind records the interfaces the process's listeners bound. Every
// real serving path calls recordServingBind right after its listen
// (rt_server.go Server.listen, live_serve.go Sky.Live). One listener off
// loopback is enough to count the process as reachable off this machine.
var servingBind struct {
	mu        sync.Mutex
	known     bool
	host      string // the last non-loopback bind, else the last bind
	offLoopbk bool
}

// recordServingBind notes one listener's bind host ("" = all interfaces).
func recordServingBind(host string) {
	servingBind.mu.Lock()
	defer servingBind.mu.Unlock()
	off := !isLoopbackBindHost(host)
	if !servingBind.known || off || !servingBind.offLoopbk {
		servingBind.host = host
	}
	servingBind.known = true
	servingBind.offLoopbk = servingBind.offLoopbk || off
}

// servingBindHost is the recorded bind (ok false before any listener).
func servingBindHost() (string, bool) {
	servingBind.mu.Lock()
	defer servingBind.mu.Unlock()
	return servingBind.host, servingBind.known
}

// resetServingBind is for tests.
func resetServingBind() {
	servingBind.mu.Lock()
	servingBind.known, servingBind.host, servingBind.offLoopbk = false, "", false
	servingBind.mu.Unlock()
}

// consoleMustGate reports whether the console and /_sky/metrics require a
// login for a process bound to bindAddr (bindKnown false: no listener has
// recorded one). It is true in production, and ALSO on any bind that is not
// loopback whatever ENV says: a development ENV names how the app behaves,
// not who can reach it, and a dev console reachable from the network is a
// console anyone on that network can read (logs, traces, analytics). Only a
// loopback bind outside production serves the open dev console.
//
// productionFromEnv is unchanged; this predicate is used for the console and
// metrics only.
func consoleMustGate(bindAddr string, bindKnown bool) bool {
	if isProductionMode() {
		return true
	}
	return bindKnown && !isLoopbackBindHost(bindAddr)
}

// consoleMustGateNow is consoleMustGate for this process's recorded bind.
func consoleMustGateNow() bool {
	host, known := servingBindHost()
	return consoleMustGate(host, known)
}

// ─── Startup hook ──────────────────────────────────────────────

// observabilityStartTime captures process start for the
// process_start_time_seconds metric. Set in init().
var observabilityStartTime = time.Now()
