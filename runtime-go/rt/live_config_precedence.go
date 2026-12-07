//go:build !js

package rt

// Where the precedence of a Sky.Live setting is decided — for all of them, in
// one place.
//
// ## Why one place
//
// Four settings in this package resolved through three different orders, and
// the divergence was measured rather than argued (docs/coverage/config-matrix.json):
//
//	live.port       env -> builder -> toml -> 8000
//	live.storePath  BUILDER -> env -> toml
//	live.ttl        env -> toml -> BUILDER NEVER WINS
//	live.idleEvict  env -> builder
//
// `live.storePath` inverted `live.ttl` exactly, one module apart. Nobody chose
// that; it accumulated, because the ordering lived in `resolveLivePort`,
// `selectStore` and `parseTTL` and nothing forced those three to agree. Adding
// a fourth hand-written order would have been the same mistake with a better
// intention, so the settings now share a resolver: they agree because there is
// only one of it.

import (
	"sync/atomic"
	"time"

	"sky-app/rt/procenv"
)

// configLayers returns the candidate raw values for a setting, in precedence
// order, skipping layers that supplied nothing.
//
// Operator-first holds for the settings that are deployment facts, not
// security settings: the port (live.go resolveLivePort), the store kind and
// its path or DSN, the input-report mode, and the Std.Ai slot and training
// settings. A security setting (the session TTL, the idle window) reads its
// ceiling from codeLayers and lets the operator only shorten it (resolveTTL,
// resolveIdleEvict).
//
//  1. the environment, set by the OPERATOR (shell or .env)
//  2. an explicit `withX` builder call in the app's own code
//  3. the environment, SEEDED by the generated prologue from sky.toml
//     (or from the compiler's hardcoded fallback)
//
// Layers 1 and 3 are the same variable, which is why this used to be wrong.
// `<PREFIX>_LIVE_TTL` set by an operator and the same name seeded by
// `rt.SetSkyDefault("LIVE_TTL", "1800")` — which `lower.rs:822` emits into
// EVERY program — are indistinguishable in os.Environ(). `SetEnvDefault`
// records which ones it seeded (dotenv.go:34-66) and `setEnvRaw` clears the
// mark, so a `.env` value counts as operator-set and a sky.toml value does
// not. That provenance already existed and already worked; until now
// `resolveLivePort` was its only consumer, which is precisely why `withPort`
// was the only builder of the four that could win.
//
// A LIST rather than a single winner, because a value that is present but
// unparseable must fall through to the next layer instead of collapsing to the
// hardcoded fallback — the behaviour `parseTTL` and `resolveLivePort` already
// had, and the reason `SKY_LIVE_PORT=not-a-port` does not bind port 0.
func configLayers(suffix, builderVal string) []string {
	name := skyEnvName(suffix)
	envVal, envSet := lookupEnvRaw(name)
	// A value written into this env by `rt.ApplyConfig` (a `Sky.Config.withX`
	// value) is the BUILDER layer, not an operator override — the same layer as
	// the explicit `builderVal` a `Live.withX` passes. Distinguishing it keeps
	// ONE precedence: Sky.Config.withX and Live.withX resolve identically and
	// cannot disagree.
	cfgApplied := envSet && envVal != "" && isConfigApplied(name)
	operatorSet := envSet && envVal != "" && !isSeededDefault(name) && !cfgApplied

	out := make([]string, 0, 3)
	if operatorSet {
		out = append(out, envVal)
	}
	// The builder layer. An explicit `Live.withX` argument is more specific than
	// a `Sky.Config.withX`-applied env value, so it comes first; they are the
	// same layer, and when a caller sets both the app-shape builder wins.
	if builderVal != "" {
		out = append(out, builderVal)
	} else if cfgApplied {
		out = append(out, envVal)
	}
	// The seeded layer, only when it was not already emitted as layer 1 or 2.
	if envSet && envVal != "" && !operatorSet && !cfgApplied {
		out = append(out, envVal)
	}
	return out
}

// firstNonEmpty picks the winning layer for a setting whose value needs no
// parsing, so it cannot fall through.
func firstNonEmpty(vals []string) string {
	for _, v := range vals {
		if v != "" {
			return v
		}
	}
	return ""
}

// defaultSessionTTL is the ONE default for a resolved Sky.Live session TTL — the
// value used when neither an operator env, a `withX` builder, nor a seeded
// sky.toml default supplies one. Both the sliding session (live.go /
// subapp_inprocess.go) and the CSRF cookie that guards it (csrf_middleware.go)
// derive their sliding window from a session TTL resolved with THIS default, so
// the two cannot key to two different defaults. It replaces the 30-minute /
// 30-day split §1.7 recorded: the session resolved LIVE_TTL with a 30-minute
// default while the CSRF cookie re-resolved the SAME variable with an
// independent 30-day default. The long cookie window is now purely a property of
// slidingCookieMaxAgeSeconds's floor, not of a second TTL default.
const defaultSessionTTL = 30 * time.Minute

// resolveTTL — the session TTL, resolved across all layers.
//
// `builderVal` is `Live.withTtl`'s value, absent as "". Each layer accepts
// either a Go-duration string ("30m", "24h", "1h30m") or a bare integer read
// as seconds; empty or unparseable values fall through to the next layer.
//
// v0.33.0: the operator's `<PREFIX>_LIVE_TTL` may only SHORTEN it. The code's
// value (`Live.withTtl`, the `WebConfig` `ttl` of `App.withConfig`, a `Sky.Config` value, the seeded
// sky.toml or compiler default), else `def`, is the ceiling: a longer
// operator value, or one that is not a positive duration, is refused, logged
// once, and the code's value stays. A longer session is a weaker one (a
// stolen cookie and its CSRF token work for longer); before v0.33.0
// SKY_LIVE_TTL=8760h gave a one-year session. The rule mirrors
// SKY_SPA_SESSION_LIFETIME (spa_session_revocation.go).
func resolveTTL(builderVal string, def time.Duration) time.Duration {
	StackGuard()
	code := parseTTL(codeLayers("LIVE_TTL", builderVal), def)
	name := skyEnvName("LIVE_TTL")
	raw, ok := operatorLimit(name)
	if !ok {
		return code
	}
	if env := parseTTL([]string{raw}, 0); env > 0 && env <= code {
		return env
	}
	logOnce("env-raise-"+name+"="+raw, func() {
		logEmit(logLevelWarn, "warn", name+"="+raw+" is ignored: an operator variable may only "+
			"shorten the session TTL, and the app's is "+code.String()+" (a positive duration no "+
			"longer than that is taken). Lengthen it in code with Live.withTtl or the ttl field of App.withConfig (WebConfig …)", nil)
	})
	return code
}

// codeLayers is configLayers without the operator layer: the values the
// app's code and project files supply (the builder, a Sky.Config value, the
// seeded sky.toml or compiler default), in precedence order. A setting the
// operator may only make stricter resolves its ceiling from these.
//
// It reads the Sky.Config value and the seeded default from procenv directly,
// because an operator value under the same name hides them from Lookup (and
// so from configLayers): the code's ceiling must not fall to the hardcoded
// default just because the operator also set the variable.
func codeLayers(suffix, builderVal string) []string {
	name := skyEnvName(suffix)
	out := make([]string, 0, 3)
	if builderVal != "" {
		out = append(out, builderVal)
	}
	// A web:app backend's code value (the WebConfig ttl / idleEvict of App.withConfig, through
	// Spa_applyServerSettings), recorded even when an operator value is set.
	if v := serverSettingCode(name); v != "" {
		out = append(out, v)
	}
	if v, ok := procenv.AppliedValue(name); ok && v != "" {
		out = append(out, v)
	}
	if v, ok := procenv.SeededValue(name); ok && v != "" {
		out = append(out, v)
	}
	return out
}

// hostSessionTTLBuilder is the host Sky.Live app's `Live.withTtl` value (the
// `WebConfig` `ttl` of `App.withConfig`), recorded when the app is built
// (resolveHostSessionTTL). The last app to start wins, as for the
// process-wide security settings.
var hostSessionTTLBuilder atomic.Pointer[string]

// recordHostSessionTTLBuilder records the host app's TTL builder value.
func recordHostSessionTTLBuilder(builderVal string) { hostSessionTTLBuilder.Store(&builderVal) }

// resolveHostSessionTTL is the host app's session TTL, resolved from its
// builder value and the env, and records the builder so every other consumer
// (resolveSessionTTL) resolves the SAME inputs to the same value.
func resolveHostSessionTTL(builderVal string) time.Duration {
	recordHostSessionTTLBuilder(builderVal)
	return resolveTTL(builderVal, defaultSessionTTL)
}

// resolveSessionTTL is THE session TTL every consumer reads: the session
// store (live_serve.go, via resolveHostSessionTTL), the CSRF cookie
// (csrf_middleware.go), the sliding-auth cookie (auth_sliding.go) and the
// Sky.Spa stores. It resolves the host app's recorded builder value with the
// env, so the session and its cookies cannot disagree. Before v0.33.0's fix
// the cookie paths resolved with no builder: `Live.withTtl "24h"` with
// SKY_LIVE_TTL=2h used 2h for the session but keyed the cookies to 30m and
// logged that 2h was ignored. With no host Sky.Live app (a Server.listen or
// Sky.Spa backend) the builder value is empty and the code layers (a web:app
// server setting, a Sky.Config value, sky.toml) supply the ceiling.
func resolveSessionTTL() time.Duration {
	b := ""
	if p := hostSessionTTLBuilder.Load(); p != nil {
		b = *p
	}
	return resolveTTL(b, defaultSessionTTL)
}

// subAppSessionTTL is an in-process sub-app's (the Sky Console's) session
// TTL: its own configured TTL (`own`, else the default), never longer than
// the app's resolved one. It reads no env of its own, so it logs nothing:
// the operator's SKY_LIVE_TTL reaches it through resolveSessionTTL, and may
// only shorten it there.
func subAppSessionTTL(own string) time.Duration {
	d := parseTTL([]string{own}, defaultSubAppSessionTTL())
	if h := resolveSessionTTL(); h < d {
		return h
	}
	return d
}

// resolveIdleEvict — the tiered-session-cache idle-evict window.
//
// v0.33.0: the operator's `<PREFIX>_LIVE_IDLE_EVICT` may only SHORTEN the
// window (how long an idle session stays in memory). `0` / `off` (keep every
// idle session in memory until its TTL) and a longer window are refused,
// logged once, and the code's value stays: turning the cache off is code
// only (`Live.withIdleEvict "off"`). Under a code value of off, any positive
// operator window is shorter and is taken.
func resolveIdleEvict(builderVal string, def time.Duration) time.Duration {
	StackGuard()
	code := parseIdleEvict(codeLayers("LIVE_IDLE_EVICT", builderVal), def)
	name := skyEnvName("LIVE_IDLE_EVICT")
	raw, ok := operatorLimit(name)
	if !ok {
		return code
	}
	if env := parseIdleEvict([]string{raw}, -1); env > 0 && (code == 0 || env <= code) {
		return env
	}
	logOnce("env-raise-"+name+"="+raw, func() {
		logEmit(logLevelWarn, "warn", name+"="+raw+" is ignored: an operator variable may only "+
			"shorten the idle window, and the app's is "+idleEvictText(code)+". Turn it off or "+
			"lengthen it in code with Live.withIdleEvict", nil)
	})
	return code
}

// idleEvictText renders an idle window for a log line ("off" for 0).
func idleEvictText(d time.Duration) string {
	if d == 0 {
		return "off"
	}
	return d.String()
}

// resolveStoreKind — the session store backend name ("memory" / "sqlite" /
// "postgres" / "redis"). `builderVal` is `Live.withStore`'s value.
func resolveStoreKind(builderVal string) string {
	return firstNonEmpty(configLayers("LIVE_STORE", builderVal))
}

// resolveStoreKindSource is resolveStoreKind("") plus WHERE the value came
// from, in words an operator can search for. With no builder argument
// configLayers yields at most one value: the env variable, which one of three
// writers put there. Each is told apart by the same provenance configLayers
// ranks on:
//
//   - `rt.ApplyConfig` (a `Sky.Config.withSessions` in the app's own top-level
//     `config` binding) marks it config-applied;
//   - the generated prologue (`[live] store` in sky.toml) marks it seeded;
//   - anything else is the operator's (the shell, the service manager, or a
//     `.env` file in the working directory).
//
// A boot line that names a store must name its source. One that printed
// "[live] store / SKY_LIVE_STORE" for all three sent an operator to search
// sky.toml and the process environment for a value the app's own code set.
// Returns ("", "") when nothing configured a store.
func resolveStoreKindSource() (kind, source string) {
	name := skyEnvName("LIVE_STORE")
	v, set := lookupEnvRaw(name)
	if !set || v == "" {
		return "", ""
	}
	switch {
	case isConfigApplied(name) && serverSettingSource(name) != "":
		return v, serverSettingSource(name) + " in the app's code"
	case isConfigApplied(name):
		return v, configKeyToBuilder["LiveStore"] + " in the app's `config`"
	case isSeededDefault(name):
		return v, "`[live] store` in sky.toml"
	default:
		return v, name + " in the environment"
	}
}

// resolveStorePath — the session store path or DSN. `builderVal` is
// `Live.withStorePath`'s value.
func resolveStorePath(builderVal string) string {
	return firstNonEmpty(configLayers("LIVE_STORE_PATH", builderVal))
}

// `resolveLivePortLayers` USED TO LIVE HERE and it was a decoy: a one-line
// wrapper around `configLayers("LIVE_PORT", …)` with ZERO callers in
// production and in tests, while `resolveLivePort` (live.go:3866) called
// `configLayers` directly. Every other resolver in this file has at least one
// production call site; this one existed only to be read.
//
// It was found because inverting ITS precedence left `config-matrix --check:
// OK` — the file that exists to hold "one precedence rule" contained a second,
// unreachable copy of the rule that a reader would reasonably edit. Deleted
// rather than wired: wiring it would add indirection to reach the same
// `configLayers` call, and a decoy in this file is worse than no file.
