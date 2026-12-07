//go:build !js

// Package hub implements `sky console-serve` — the Sky Console Hub
// daemon. v0.16.4 Chunks 2+3 land the OTLP/HTTP receiver and the
// SQLite hot store. The UI ships in Chunks 4-6.
//
// Entry point: Run(cfg). The Haskell CLI (`runConsoleServe` in
// app/Main.hs) materialises the embedded runtime-go tree to a cache
// dir, `go build`s runtime-go/cmd/sky-hub, then execs the resulting
// binary with the resolved flag values forwarded as `--port`,
// `--data-dir`, `--auth`, `--tls-cert`, `--tls-key`.
//
// Design notes:
//
//   - HTTP server lives on a single net.Listener; close()'d on
//     shutdown.
//   - Receiver pushes parsed records onto a bounded channel
//     (capacity HubBufferCap, default 16384) drained by the Store
//     batcher.
//   - Auth + payload caps gate happen BEFORE the channel send so a
//     pathological caller can't fill the channel with junk.
//   - Every HTTP handler is wrapped in a defer/recover that emits a
//     500 + structured log line; no process panic at the request
//     boundary (CLAUDE.md §6 — synchronous-panic gate).
//   - SIGINT/SIGTERM trigger a 5 s graceful shutdown: stop accepting
//     new requests, drain the channel into the store, close the DB.
package hub

import (
	"context"
	"errors"
	"fmt"
	"log"
	"net"
	"net/http"
	"os"
	"os/signal"
	"path/filepath"
	"sky-app/rt/procenv"
	"sky-app/rt/stackhi"
	"strconv"
	"strings"
	"syscall"
	"time"

	rt "sky-app/rt"

	// v0.16.4 Option B B7: blank import wires console_app's package
	// init() — RegisterInlineConsoleCfgProvider — so InlineConsoleCfg()
	// returns the bundled console's Sky.Live cfg shape. Without this
	// import, the hub would link clean but the console mount below
	// would silently fall through to nil cfg.
	_ "sky-app/rt/console_app"
)

// HubConfig carries the resolved CLI + env config. Constructed by Run
// from os.Args + os.Environ.
type HubConfig struct {
	// Port is the HTTP listen port. 0 = ephemeral (test fixtures).
	Port int
	// DataDir is the directory housing console-hot.db.
	DataDir string
	// AuthMode is "token" | "app" | "off". v0.16.4 implements
	// "token" + "off"; "app" mode lands in Chunk 7.
	AuthMode string
	// TLSCert + TLSKey are file paths. Both empty → HTTP-only.
	TLSCert string
	TLSKey  string
	// Token is the expected bearer (SKY_CONSOLE_HUB_TOKEN). Empty +
	// AuthMode == "token" is rejected at Run().
	Token string
	// MaxPayloadBytes caps each POST body. Default 4 MiB; the
	// `--max-payload` flag sets it, and SKY_CONSOLE_HUB_MAX_PAYLOAD may
	// only lower it (ApplyMaxPayloadEnv, v0.33.0).
	MaxPayloadBytes int64
	// RetentionHours is the SQLite prune window. Default 24 h. Set
	// to 0 to prune everything older than `now` (testing).
	RetentionHours int
	// PruneInterval is how often the pruner runs. Default 1 h.
	PruneInterval time.Duration
}

// DefaultMaxPayloadBytes — 4 MiB. Matches HUB.md §"Receiver
// implementation" + the prompt's spec.
const DefaultMaxPayloadBytes int64 = 4 * 1024 * 1024

// DefaultRetentionHours — 24 h hot-store window. Matches HUB.md.
const DefaultRetentionHours = 24

// DefaultPruneInterval — 1 h pruner cadence.
var DefaultPruneInterval = 1 * time.Hour

// HubBufferCap bounds the in-memory channel between receiver and
// writer. Sized so a brief writer stall (e.g. SQLite checkpoint)
// doesn't drop telemetry on a busy hub. Sustained overflow drops
// at the receiver, never blocks the HTTP goroutine.
const HubBufferCap = 16384

// ConfigFromEnv reads env vars into a HubConfig stamped with CLI
// defaults. The CLI driver in cmd/sky-hub overlays flag values
// AFTER this call so flags win over env (matches the standard
// precedence in CLAUDE.md §"Environment variables").
func ConfigFromEnv() HubConfig {
	cfg := HubConfig{
		Port:            4000,
		DataDir:         "./skyhub-data",
		AuthMode:        "token",
		MaxPayloadBytes: DefaultMaxPayloadBytes,
		RetentionHours:  DefaultRetentionHours,
		PruneInterval:   DefaultPruneInterval,
		Token:           os.Getenv("SKY_CONSOLE_HUB_TOKEN"),
	}
	if v := os.Getenv("SKY_CONSOLE_HUB_RETENTION_HOURS"); v != "" {
		if n, err := strconv.Atoi(v); err == nil && n >= 0 {
			cfg.RetentionHours = n
		}
	}
	if v := os.Getenv("SKY_CONSOLE_HUB_PRUNE_INTERVAL_SECONDS"); v != "" {
		if n, err := strconv.Atoi(v); err == nil && n > 0 {
			cfg.PruneInterval = time.Duration(n) * time.Second
		}
	}
	return cfg
}

// ApplyMaxPayloadEnv applies SKY_CONSOLE_HUB_MAX_PAYLOAD after the flags:
// it may only LOWER the cap the flag (`--max-payload`) or the 4 MiB default
// set. A larger value, 0, a negative value or one that is not a whole number
// is refused (logged) and the cap stays. Before v0.33.0 the variable could
// raise the cap with no flag.
func ApplyMaxPayloadEnv(cfg *HubConfig) {
	v := strings.TrimSpace(os.Getenv("SKY_CONSOLE_HUB_MAX_PAYLOAD"))
	if v == "" {
		return
	}
	n, err := strconv.ParseInt(v, 10, 64)
	if err == nil && n > 0 && n <= cfg.MaxPayloadBytes {
		cfg.MaxPayloadBytes = n
		return
	}
	fmt.Fprintf(os.Stderr, "[sky-hub] WARNING: SKY_CONSOLE_HUB_MAX_PAYLOAD=%s is refused: it may only "+
		"lower the payload cap of %d bytes to a whole number of 1 or more (raise it with "+
		"--max-payload)\n", v, cfg.MaxPayloadBytes)
}

// hubTokenStrength refuses, in production, a SKY_CONSOLE_HUB_TOKEN under 32
// bytes (v0.33.0; the exporter side already refused one). The message names
// the variable, never the value.
func hubTokenStrength(tok string) error {
	if rt.SharedSecretTooShort(tok) {
		return fmt.Errorf("hub: SKY_CONSOLE_HUB_TOKEN is shorter than 32 bytes; a production hub refuses it " +
			"(set 32 random bytes or more, for example `openssl rand -hex 32`)")
	}
	return nil
}

// Validate checks fundamental config invariants. Called by Run
// before binding the port. Token-mode without a token is rejected
// hard so an operator doesn't accidentally expose a public ingest.
func (c *HubConfig) Validate() error {
	if c.Port < 0 || c.Port > 65535 {
		return fmt.Errorf("hub: invalid port %d", c.Port)
	}
	if c.DataDir == "" {
		return fmt.Errorf("hub: data-dir is required")
	}
	switch c.AuthMode {
	case "token":
		if c.Token == "" {
			return fmt.Errorf("hub: auth=token requires SKY_CONSOLE_HUB_TOKEN")
		}
		if err := hubTokenStrength(c.Token); err != nil {
			return err
		}
	case "off":
		// permitted — operator deliberately disables auth (local
		// dev / behind a trusted reverse proxy).
	case "app":
		// v0.16.4 B8: console UI gated by a Go-side callback
		// (RegisterAppAuthCallback). OTLP receivers continue to
		// require the bearer token — machine-to-machine push is
		// not the surface app-auth is designed for.
		if c.Token == "" {
			return fmt.Errorf("hub: auth=app requires SKY_CONSOLE_HUB_TOKEN for OTLP receivers (app-mode covers the UI; receivers stay bearer)")
		}
		if err := hubTokenStrength(c.Token); err != nil {
			return err
		}
	default:
		return fmt.Errorf("hub: unknown auth mode %q (want token|off|app)", c.AuthMode)
	}
	if c.TLSCert != "" && c.TLSKey == "" {
		return fmt.Errorf("hub: --tls-cert set but --tls-key missing")
	}
	if c.TLSKey != "" && c.TLSCert == "" {
		return fmt.Errorf("hub: --tls-key set but --tls-cert missing")
	}
	if c.MaxPayloadBytes <= 0 {
		c.MaxPayloadBytes = DefaultMaxPayloadBytes
	}
	if c.PruneInterval <= 0 {
		c.PruneInterval = DefaultPruneInterval
	}
	return nil
}

// buildMux constructs the hub's ServeMux: OTLP receiver routes,
// healthz/readyz, and (when console_app's cfg provider is
// registered) the bundled Sky.Live console at /console/ plus a
// `/` → `/console/` redirect.
//
// Factored out of Run for testability — mount/redirect/route
// regressions can exercise the mux via httptest.NewServer without
// needing to bind a port or signal-shutdown.
//
// v0.16.4 Option B B7: mounts the bundled Sky.Live console as a
// sub-app at /console/. The OTLP receiver's specific paths
// (/v1/logs, /v1/metrics, /v1/traces) and health probes
// (/_hub/healthz, /_hub/readyz) win Go's longest-prefix-match, so
// the catch-all under /console/ never shadows them.
//
// When console_app's cfg provider isn't registered (a hand-built
// hub without the blank import above), InlineConsoleCfg returns
// nil — skip the mount + redirect with a stderr breadcrumb so the
// OTLP ingest side still works headlessly.
func buildMux(cfg HubConfig, store *Store) *http.ServeMux {
	stackhi.Guard()
	recv := newReceiver(cfg, store)
	mux := http.NewServeMux()
	recv.attach(mux)

	if consoleCfg := rt.InlineConsoleCfg(); consoleCfg != nil {
		switch cfg.AuthMode {
		case "app":
			// v0.16.4 B8: console gated by registered Go-side callback.
			// Operators (a private deploy platform hub-host, etc.) wire the callback via
			// RegisterAppAuthCallback before Run(). consoleGateApp
			// returns 503 if no callback is registered (fail closed).
			rt.MountLiveSubAppInProcessWithGate(mux, "/console", consoleCfg, consoleGateApp)
		default:
			// "off" and "token" modes mount the console open. Operators
			// running "token" mode are expected to gate the UI behind a
			// reverse proxy or VPN — token-mode covers OTLP only.
			rt.MountLiveSubAppInProcess(mux, "/console", consoleCfg)
		}
		mux.HandleFunc("/", func(w http.ResponseWriter, r *http.Request) {
			if r.URL.Path == "/" {
				http.Redirect(w, r, "/console/", http.StatusSeeOther)
				return
			}
			http.NotFound(w, r)
		})
	} else if os.Getenv("SKY_CONSOLE_HUB_QUIET") == "" {
		fmt.Fprintln(os.Stderr,
			"[sky.hub] console_app cfg provider not registered — UI surface disabled; OTLP ingest remains active")
	}

	return mux
}

// Run starts the hub. Blocks until SIGINT/SIGTERM or a fatal listen
// error. Returns nil on graceful shutdown.
//
// Lifecycle:
//
//  1. Validate cfg.
//  2. Open store (Chunk 3) — fails fast if SQLite open errors.
//  3. Construct receiver mux.
//  4. Bind listener.
//  5. Start http.Server in a goroutine.
//  6. Block on signal channel.
//  7. Graceful shutdown: close listener (Server.Shutdown), close
//     store (which drains its batcher).
func Run(cfg HubConfig) error {
	stackhi.Guard()
	// The runtime's full production check (test seams, short shared
	// secrets), as every Sky server runs it when it starts serving.
	rt.RefuseProductionMisconfig()
	if err := cfg.Validate(); err != nil {
		return err
	}

	store, err := newStore(cfg.DataDir, storeOptions{
		retentionHours: cfg.RetentionHours,
		pruneInterval:  cfg.PruneInterval,
	})
	if err != nil {
		return fmt.Errorf("hub: open store: %w", err)
	}

	// v0.16.4 Option B B4: register the store as the Sky-callable
	// hub-store reader. Once registered, the bundled console's
	// Hub_* kernels (`runtime-go/rt/hub_bridge.go`) read from THIS
	// store instead of issuing HTTP fetches against /_sky/console.
	// Safe to call before HTTP starts — the kernels degrade to
	// empty payloads if no reader is registered yet.
	rt.SetHubStore(store.AsReader())

	// Tell the bundled console_app (Sky source) it's running in hub
	// mode. The Sky-side init reads SKY_CONSOLE_HUB_DB at boot and
	// switches its Store from `httpStore parent` (embedded mode) to
	// `hubStore path` (hub mode — reads via SetHubStore-registered
	// reader). The actual path is ignored by the kernels; any
	// non-empty value flips the mode. Without this, the console UI
	// renders the standalone-mode placeholder ("Run from a host app
	// to see live telemetry") even though OTLP ingest works and the
	// SQLite store is populated.
	storePath := filepath.Join(cfg.DataDir, "console-hot.db")
	// Into the program's own table (procenv), which the in-process console
	// reads; a child process must not inherit it (v0.27.7).
	if existing := procenv.Getenv("SKY_CONSOLE_HUB_DB"); existing == "" {
		procenv.Set("SKY_CONSOLE_HUB_DB", storePath, procenv.Runtime)
	}

	mux := buildMux(cfg, store)

	listener, err := net.Listen("tcp", fmt.Sprintf(":%d", cfg.Port))
	if err != nil {
		_ = store.Close()
		return fmt.Errorf("hub: listen :%d: %w", cfg.Port, err)
	}
	resolvedPort := listener.Addr().(*net.TCPAddr).Port

	srv := &http.Server{
		Handler:           mux,
		ReadHeaderTimeout: 5 * time.Second,
		ReadTimeout:       30 * time.Second,
		WriteTimeout:      30 * time.Second,
		IdleTimeout:       60 * time.Second,
	}

	// Banner — visible only when run interactively, suppressed by
	// the test harness via SKY_CONSOLE_HUB_QUIET.
	if os.Getenv("SKY_CONSOLE_HUB_QUIET") == "" {
		fmt.Fprintf(os.Stderr,
			"[sky.hub] listening on :%d, data-dir=%s, auth=%s\n",
			resolvedPort, cfg.DataDir, cfg.AuthMode)
	}

	serveErr := make(chan error, 1)
	go func() {
		defer func() {
			if r := recover(); r != nil {
				log.Printf("[sky.hub] serve goroutine panicked: %v", r)
				serveErr <- fmt.Errorf("serve goroutine panicked: %v", stackhi.Shallow(r))
				close(serveErr)
			}
		}()
		var e error
		if cfg.TLSCert != "" && cfg.TLSKey != "" {
			e = srv.ServeTLS(listener, cfg.TLSCert, cfg.TLSKey)
		} else {
			e = srv.Serve(listener)
		}
		if e != nil && !errors.Is(e, http.ErrServerClosed) {
			serveErr <- e
		}
		close(serveErr)
	}()

	sigCh := make(chan os.Signal, 1)
	signal.Notify(sigCh, syscall.SIGINT, syscall.SIGTERM)
	defer signal.Stop(sigCh)

	select {
	case <-sigCh:
		// graceful shutdown
	case err := <-serveErr:
		if err != nil {
			_ = store.Close()
			return fmt.Errorf("hub: serve: %w", err)
		}
	}

	shutdownCtx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	if err := srv.Shutdown(shutdownCtx); err != nil {
		log.Printf("[sky.hub] shutdown: %v", err)
	}
	if err := store.Close(); err != nil {
		log.Printf("[sky.hub] store close: %v", err)
	}
	return nil
}
