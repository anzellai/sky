//go:build !js

package rt

// What the runtime decided, said at startup, where an operator will read it.
//
// # The gap this closes
//
// A Sky.Live app's entire startup output was one line — `Sky.Live listening on
// :8000`. Meanwhile the runtime was making two decisions on the user's behalf
// that neither a first-time user nor a deploying one could see:
//
//   - With `ENV`/`SKY_ENV` unset it mounts the embedded console INSIDE the
//     user's process and injects a dev anchor into every page. That default is
//     deliberate and good — it is what makes a first Sky.Live app show its own
//     telemetry with nothing configured — but a user who was never told they
//     have a console cannot use it, and a user who was never told it is on
//     cannot decide to turn it off before deploying.
//   - It now derives `GOMEMLIMIT` and `GOGC` from detected machine memory
//     (`gc_tuning.go`). Detection can be wrong — a host that reports nothing, a
//     container whose limit is not where the runtime looks — and the only way
//     to find that out from outside the process is to be told what it detected.
//
// Neither is a gate. Nothing here changes behaviour; it reports behaviour that
// was already happening silently. The console line ADVERTISES rather than
// warns, and under `ENV=production` it simply disappears rather than being
// replaced by a scolding.
//
// # Why this is additive and not a reformat
//
// Three consumers parse the existing line and would break on a reshape:
// `apps/fieldbook/verify.sh` greps `Sky.Live listening on :$PORT` literally,
// and both `xtask build_run_gate` and `sky run`'s supervisor lift the port from
// the last `:PORT` of any line whose lowercase form contains "listening". So
// the first line is emitted UNCHANGED, and no line added below may contain the
// substring "listening" — `startupReportLines` is checked for exactly that by
// `TestNoAddedStartupLineLooksLikeAListeningLine`.

import (
	"fmt"
	"net"
	"os"
	"strings"
)

// startupReportLines is the indented block printed under a server's "listening"
// line. Pure, so the wording is testable without starting a server.
//
// `consoleURL` is empty when no console is mounted, which is the honest input:
// the block must not advertise a surface this binary does not serve.
//
// `bind` is the interface the listener actually bound and the rule that chose
// it (resolveBindHost). It drives the bind line, printed in every mode: the
// listening line itself cannot change shape (see above), and it reads `:8000`
// or `http://localhost:8000` whatever the real bind is. The bind line also
// carries the exposure note, which must reflect the real bind — NOT the display
// URL, because a wide bind (SKY_HOST=0.0.0.0) still renders a localhost URL for
// clickability, yet IS reachable off-box.
func startupReportLines(consoleURL string, bind listenerBind, production bool, gc gcTuning, gcQuiet bool) []string {
	dev := consoleURL != "" && !production
	// The dev listener binds loopback (resolveBindHost), so the localhost
	// console URL is TRUE and the open console is reachable only from this
	// host. The one case where it is NOT is an operator who bound wider than
	// loopback while leaving ENV unset — SKY_HOST=0.0.0.0 or a concrete LAN
	// address: the console is still open AND now reachable off-box. The note is
	// folded into the bind line (not a line of its own) to keep the dev block
	// inside its line budget.
	exposed := dev && !isLoopbackBindHost(bind.host)
	out := []string{bindReportLine(bind, exposed)}
	if dev && !exposed {
		// "open — no login" is the accurate description of what a bare run
		// serves: with `SKY_CONSOLE_AUTH` unset and `ENV` unset on a loopback
		// bind the mode is `consoleAuthModeDevOpen` and `evaluateConsoleAuth`
		// returns true outright (console_auth_v2.go).
		out = append(out, fmt.Sprintf("  %-11s  %s  (open — no login in dev)", "dev console", consoleURL))
	} else if dev {
		// v0.33.0: off loopback the dev console is NOT open (consoleMustGate):
		// it asks for the dev token in .sky/console-token.
		out = append(out, fmt.Sprintf("  %-11s  %s  (login: .sky/console-token)", "dev console", consoleURL))
	}
	if !gcQuiet {
		out = append(out, fmt.Sprintf("  %-11s  %s", "GC", gc.reason))
	}
	if dev {
		// A checklist, not a reprimand. Every name here is one the RUNTIME
		// reads — `SKY_CONSOLE_TOKEN` is the console login secret
		// (console_auth_v2.go), NOT the legacy `SKY_CONSOLE_TOKEN_SECRET`,
		// which is only the last fallback of the admin-bearer resolver; and
		// `SKY_ADMIN_TOKEN` is the canonical metrics bearer (console_auth.go),
		// not `SKY_METRICS_TOKEN`, which is its back-compat alias.
		//
		// `SKY_AUTH_TOKEN_SECRET` is deliberately ABSENT. Nothing in the
		// runtime reads it: `Auth.signToken` takes its secret as a Sky-level
		// ARGUMENT, and the env var is a convention in user code that only
		// `sky doctor` knows about. Printing it here would tell every user of
		// every no-auth app to set a variable that changes nothing.
		out = append(out,
			fmt.Sprintf("  %-11s  ENV=production  SKY_CONSOLE_AUTH=token", "to deploy"),
			fmt.Sprintf("  %-11s  SKY_CONSOLE_TOKEN=$(openssl rand -base64 32)  · SKY_ADMIN_TOKEN for /_sky/metrics", ""),
			fmt.Sprintf("  %-11s  SKY_CONSOLE_TOTP_SECRET=$(head -c 20 /dev/urandom | base32)  (optional; or oidc)", ""))
		// Audit events (v0.34.2) need no setting here: with no Audit.install
		// they go to stdout (a terminal loop, which owns the screen, sends
		// them to stderr or a file and names it on exit: audit_terminal.go). Where to keep them is in AGENTS.md's production
		// gate and docs/security/audit-log.md, not in this block, which
		// TestTheDevBlockStaysShort caps at six lines.
	}
	return out
}

// listenerBind is what the bind line reports: the host the listener bound
// ("" = all interfaces), the rule that chose it, and the port.
type listenerBind struct {
	host   string
	source bindSource
	port   int
}

// bindReportLine renders the one bind line. It never contains "listening"
// (TestNoAddedStartupLineLooksLikeAListeningLine).
func bindReportLine(bind listenerBind, exposed bool) string {
	addr := joinBindAddr(bind.host, bind.port)
	if bind.host == "" {
		addr = fmt.Sprintf("0.0.0.0:%d", bind.port)
	}
	hostVar := skyEnvName("HOST")
	var why string
	switch bind.source {
	case bindProductionDefault:
		why = "all interfaces (production default; " + hostVar + " narrows)"
	case bindFromSkyHost:
		why = "from " + hostVar
	default:
		why = "loopback (dev default; other Host names need " + skyEnvName("ALLOWED_HOSTS") + ")"
	}
	if exposed {
		why += " — exposed off-host: console and metrics locked (SKY_CONSOLE_AUTH)"
	}
	return fmt.Sprintf("  %-11s  %s  %s", "bind", addr, why)
}

// isLoopbackBindHost reports whether a bind host reaches ONLY this machine.
// An empty host means all-interfaces (":port"), which is NOT loopback; nor is
// 0.0.0.0 / ::. It decides both the exposure note and whether the listener
// gets the Host guard (host_guard.go).
func isLoopbackBindHost(bindHost string) bool {
	h := strings.TrimSuffix(strings.TrimPrefix(strings.TrimSpace(bindHost), "["), "]")
	if strings.EqualFold(h, "localhost") {
		return true
	}
	ip := net.ParseIP(h)
	return ip != nil && ip.IsLoopback()
}

// consoleDisplayHost maps a bind host to the host shown in the console URL. A
// loopback or all-interfaces bind renders as "localhost" (the address a human
// on the box types), so the dev URL stays the familiar localhost form and is
// TRUE now that dev binds loopback (resolveBindHost). A concrete off-box host
// (an operator's SKY_HOST=1.2.3.4) is shown verbatim, which is exactly what
// makes the "exposed" note in startupReportLines fire.
func consoleDisplayHost(bindHost string) string {
	switch bindHost {
	case "", "0.0.0.0", "::", "[::]", "127.0.0.1", "::1", "[::1]", "localhost":
		return "localhost"
	}
	if strings.Contains(bindHost, ":") && !strings.HasPrefix(bindHost, "[") {
		return "[" + bindHost + "]" // an IPv6 literal in a URL needs brackets
	}
	return bindHost
}

// printStartupReport writes the block after a server's own listening line.
//
// It goes to the same stream as that line (stdout) so the block stays together
// when a user redirects one or the other.
func printStartupReport(port int) {
	printStartupReportConsole(port, InlineConsoleHealthy() || LegacyConsoleHealthy())
}

// printStartupReportConsole is printStartupReport with the console decided by
// the caller: a Sky.Live app that does not own the process's one console
// (live_serve.go) must not print a console URL on its own port.
func printStartupReportConsole(port int, consoleHere bool) {
	StackGuard()
	bindHost, bindSrc := resolveBindHost()
	consoleURL := ""
	if consoleHere {
		consoleURL = fmt.Sprintf("http://%s:%d/_sky/console", consoleDisplayHost(bindHost), port)
	}
	lines := startupReportLines(consoleURL, listenerBind{host: bindHost, source: bindSrc, port: port}, productionFromEnv(), gcStartupDecision, os.Getenv("SKY_GC_QUIET") != "")
	// The legacy-sky.toml → withX migration LIST (design §8.2), appended AFTER
	// the checklist rather than woven into `startupReportLines`: it depends on
	// the process's seeded-default provenance, not on the pure inputs that
	// function takes, and it must surface in production too (a legacy config
	// deployed unmigrated is worth naming, not just in dev). Self-extinguishing
	// — `legacyMigrationNotices` returns nil once the keys are migrated, so a
	// clean app's startup output is byte-identical to before. None of its lines
	// contains "listening" (the substring the supervisor + verify.sh parse).
	lines = append(lines, legacyMigrationNotices()...)
	// One line per Std.Ai slot the source declares (ai_startup.go): its mode,
	// its target and which settings the environment sets. Printed in
	// production too: it is where an operator checks that the deploy's
	// variables reached the slots.
	lines = append(lines, aiStartupLines()...)
	// Who may name the client (client_ip.go) and the public origin
	// (host_guard.go), in every mode: an operator checks here that the
	// deploy's proxy and origin settings were accepted.
	trust := currentProxyTrust()
	lines = append(lines, fmt.Sprintf("  %-11s  %s", "proxies", trust.describe()))
	// A proxy setting that was not accepted (SKY_TRUSTED_PROXIES with no
	// App.withTrustedProxies, an entry outside the code's list, ...), one
	// line each, so the operator sees it beside the set in force.
	for _, r := range trust.refused {
		lines = append(lines, fmt.Sprintf("  %-11s  %s", "refused", r))
	}
	if l := publicOriginReportLine(); l != "" {
		lines = append(lines, fmt.Sprintf("  %-11s  %s", "origin", strings.TrimPrefix(l, "public origin: ")))
	}
	lines = append(lines, retiredEnvLines(os.LookupEnv)...)
	// A production token console with no second factor (#412): optional,
	// so named here rather than refused.
	_, hasTotp, _ := consoleTotpSecret()
	lines = append(lines, consoleSecondFactorLines(productionFromEnv(), consoleHere, resolveConsoleAuthMode(), hasTotp)...)
	// Deployment problems a subsystem found before the listener started
	// (startup_warnings.go). Printed in production too.
	lines = append(lines, startupWarningLines()...)
	if len(lines) == 0 {
		return
	}
	fmt.Println(strings.Join(lines, "\n"))
}

// retiredEnvVars are variables that weakened a security default and are no
// longer read (v0.33.0), each with what replaces it. A deploy that still sets
// one is told so at start-up instead of silently losing the behaviour.
var retiredEnvVars = []struct{ name, instead string }{
	{"SKY_CONSOLE_EMBED_ORIGIN", "App.withConsoleEmbedOrigin (code only)"},
	{"SKY_CONSOLE_HUB_TLS_INSECURE", "nothing: it never disabled TLS checks; use http:// on a private network"},
}

// retiredEnvLines names each retired variable that is set.
func retiredEnvLines(lookup func(string) (string, bool)) []string {
	var out []string
	for _, v := range retiredEnvVars {
		if val, ok := lookup(v.name); ok && strings.TrimSpace(val) != "" {
			out = append(out, fmt.Sprintf("  %-11s  %s is ignored since v0.33.0; use %s", "env", v.name, v.instead))
		}
	}
	return out
}

// consoleSecondFactorLines names a production console whose token sign-in
// has no second factor (#412). The TOTP factor is optional: without
// SKY_CONSOLE_TOTP_SECRET the token alone signs in. This line, and the
// `console_auth` finding of `sky audit --posture`, are where an operator
// learns it. Pure, so the wording is testable.
func consoleSecondFactorLines(production, consoleHere bool, mode consoleAuthMode, hasTotp bool) []string {
	if !production || !consoleHere || mode != consoleAuthModeToken || hasTotp {
		return nil
	}
	return []string{fmt.Sprintf("  %-11s  token sign-in, no second factor: set SKY_CONSOLE_TOTP_SECRET, or SKY_CONSOLE_AUTH=oidc", "console")}
}
