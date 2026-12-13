//! A project with `[env] prefix` must be able to reach every Sky-internal
//! setting.
//!
//! `docs/sky-toml.md` promises that all Sky-internal namespaces — `LIVE_*`,
//! `LOG_*`, `DB_*`, `ENV`, `STATIC_DIR` — move with the configured
//! prefix, so `[env] prefix = "FENCE"` makes the runtime read
//! `FENCE_LIVE_PORT`. The runtime reads them through `skyGetenv`
//! (`runtime-go/rt/env_prefix.go`), which prepends the prefix.
//!
//! Several sites did not. `crossOriginIframeMode()` read raw
//! `os.Getenv("SKY_LIVE_FRAME_ANCESTORS")` — and that switch is what puts
//! `SameSite=None; Secure` on BOTH the session and CSRF cookies, so a project
//! with a custom prefix could not turn cross-origin embedding on AT ALL. The
//! same defect had already been found and fixed for `SKY_ENV`, in the same
//! functions; the adjacent switch was left raw.
//!
//! The failure mode is why this is a gate and not a review note: nothing
//! errors. The variable is simply never found, the feature silently stays off,
//! and the operator who set `FENCE_LIVE_FRAME_ANCESTORS` has no way to tell
//! that from "the feature does not work".
//!
//! The gate classifies EVERY `os.Getenv("SKY_…")` / `os.LookupEnv("SKY_…")` in
//! the runtime, so a newly-added read is a conscious decision rather than
//! something a later grill discovers:
//!
//!   * a read in a prefix-affected namespace must go through `skyGetenv` —
//!     there is no allowlist for these;
//!   * every other read must appear in `FIXED_NAME_READS` below with a stated
//!     reason. Adding a variable without classifying it fails the build.
//!
//! # The `weakens` column (v0.33.0)
//!
//! The config rule is code builder > env var > safe default, and an env var
//! may only LOWER a limit, NARROW a trust list or turn security ON. A switch
//! that weakens a security default is code only. So every env read — the
//! fixed-name reads in `FIXED_NAME_READS` and the prefix-aware
//! `skyGetenv("…")` / `skyLookupEnv("…")` reads in `PREFIXED_READS` — states
//! whether it can weaken a default:
//!
//!   * `Weakens::No` — it cannot (a path, a tuning knob, a switch that only
//!     turns protection on, a secret the deploy supplies);
//!   * `Weakens::Refused("rt/<file>.go::<func>")` — it could, and the named
//!     function refuses the weakening values (a production refusal, a parse
//!     that accepts only the narrow form, a code-only read). The gate checks
//!     that the function exists;
//!   * `Weakens::Pending("<owner>")` — it can, and a named phase of the
//!     current release removes it. The entry is a dated exception: it is
//!     listed in the test output, and the release lead clears it;
//!   * `Weakens::Unrefused` — it can and nothing refuses it: the gate fails.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    let mut d = Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf();
    while !d.join("examples").is_dir() {
        d = d.parent().expect("repo root not found").to_path_buf();
    }
    d
}

/// Namespaces `docs/sky-toml.md` says the `[env] prefix` moves. A raw read of
/// one of these is unreachable for any project that sets a prefix.
const PREFIXED_NAMESPACES: &[&str] = &["LIVE_", "LOG_", "DB_", "STATIC_DIR"];

/// `ENV` is prefix-affected as a whole name, not a namespace prefix.
const PREFIXED_EXACT: &[&str] = &["ENV"];

/// Whether an env read can weaken a security default (see the module doc).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
enum Weakens {
    No,
    Refused(&'static str),
    Pending(&'static str),
    Unrefused,
}

const NO: Weakens = Weakens::No;

/// The prefix-aware reads (`skyGetenv("X")` / `skyLookupEnv("X")`, read as
/// `<PREFIX>_X`), each classified with the `weakens` column and a reason.
const PREFIXED_READS: &[(&str, Weakens, &str)] = &[
    ("ADMIN_TOKEN", NO, "the metrics / console bearer secret; setting it only adds a credential check"),
    ("ADMISSION_API_LIMIT", Weakens::Refused("rt/admission.go::admissionEnvLimit"), "Std.Admission limit for App.api; the env may only lower the code's limit or set one where none is; 0, off and a higher value are logged and ignored"),
    ("ADMISSION_RPC_LIMIT", Weakens::Refused("rt/admission.go::admissionEnvLimit"), "Std.Admission limit for /_rpc; the env may only lower the code's limit or set one where none is; 0, off and a higher value are logged and ignored"),
    ("AI_HOME", NO, "Std.Ai provision cache location; Std.Ai endpoint env is env-first by design (docs/ai/local.md)"),
    ("AI_LLAMA_BIN", NO, "operator's llama-server binary override; a path, not a security default"),
    ("AI_TRAINER_BIN", NO, "operator's sky-trainer binary override; a path, not a security default"),
    ("ALLOWED_HOSTS", Weakens::Refused("rt/host_guard.go::allowedHostsStarRefusedOnce"), "names the loopback Host guard admits; `*` (guard off) is refused, named hosts stay env"),
    ("ANALYTICS_DB_PATH", NO, "analytics store location"),
    ("ANALYTICS_RETENTION", NO, "analytics retention window; storage tuning"),
    ("AUTH_LOGIN_MAX_ATTEMPTS", NO, "Std.Auth lockout threshold; the env may only lower the code's value (db_auth.go `v < n`)"),
    ("CONSOLE_DISABLED", NO, "turns the console off"),
    ("CSP", Weakens::Refused("rt/csp.go::cspEnvValue"), "the strict policy is the default; SKY_CSP=strict is accepted, off / none / false / 0 are logged and ignored (Csp.off is code only)"),
    ("CSRF", Weakens::Refused("rt/csrf_middleware.go::csrfOffInCode"), "CSRF off only from Sky.Config.withCsrf False (procenv Applied, kept under an operator value); an env off is logged and ignored, an env on wins"),
    ("DB_ISOLATION", NO, "transaction isolation level; database tuning"),
    ("DB_OP", NO, "the `sky db` verb a helper process runs; set by the CLI"),
    ("DB_PATH", NO, "the database DSN"),
    ("ENV", NO, "names the environment; production only adds checks, and a dev value no longer opens the console off loopback (consoleMustGate)"),
    ("HOST", NO, "bind address, a deployment fact; an off-loopback bind locks the console and metrics (consoleMustGate)"),
    ("HSTS", Weakens::Refused("rt/hsts.go::hstsValue"), "may only add includeSubDomains; any other value (off) is ignored"),
    ("JOBS_STORE", NO, "Std.Jobs store kind"),
    ("JOBS_STORE_PATH", NO, "Std.Jobs store location"),
    ("LIVE_BANNER", NO, "dev banner toggle"),
    ("LIVE_BASE_PATH", NO, "sub-app mount path"),
    ("LIVE_BROKER", NO, "pub/sub broker kind"),
    ("LIVE_BROKER_URL", NO, "pub/sub broker URL"),
    ("LIVE_FRAME_ANCESTORS", Weakens::Refused("rt/security_headers.go::frameAncestorsEnvIgnored"), "who may frame the app; code only (App.withFrameAncestors), the env value is logged and ignored"),
    ("LIVE_HEARTBEAT_TTL_MS", NO, "Sky.Live client heartbeat tuning"),
    ("LIVE_HELLO_TIMEOUT_MS", NO, "Sky.Live client hello tuning"),
    ("LIVE_NAMESPACE", NO, "session namespace"),
    ("LIVE_QUEUE_MAX", NO, "the Sky.Live client's own offline queue length (client config)"),
    ("LIVE_RETRY_BASE_MS", NO, "client retry tuning"),
    ("LIVE_RETRY_MAX_ATTEMPTS", NO, "client retry tuning"),
    ("LIVE_RETRY_MAX_MS", NO, "client retry tuning"),
    ("LIVE_REVOCATION_CACHE_TTL", Weakens::Refused("rt/auth_revocation.go::revocationCacheTTLLowerOnly"), "revocation read cache; the env may only lower the window (default 0), a higher value is logged and ignored"),
    ("LIVE_SSE_BUFFER", NO, "SSE buffer tuning"),
    ("LIVE_STATIC_DIR", NO, "static directory"),
    ("LIVE_VIEW_DETERMINISM_CHECK", NO, "dev diagnostic"),
    ("LOG_FORMAT", NO, "log format"),
    ("MAX_BODY_BYTES", Weakens::Refused("rt/body_limits.go::envLowerLimit"), "lowers every request body limit (min(code, env)); 0, a negative or a non-number is logged and ignored, so it cannot turn a limit off or raise it"),
    ("MAX_UPLOAD_BYTES", Weakens::Refused("rt/body_limits.go::envLowerLimit"), "lowers every upload limit (min(code, env)); 0, a negative or a non-number is logged and ignored"),
    ("LOG_LEVEL", NO, "log level"),
    ("OBSERVABILITY_DISABLED", NO, "turns the observability endpoints off"),
    ("RECURSION_LIMIT", Weakens::Refused("rt/rec_depth.go::recursionEnvLimit"), "the recursion depth limit; the env may only lower the default or the code's App.withRecursionLimit; a higher value, 0 or a non-number is logged and ignored"),
    ("PUBLIC_URL", Weakens::Refused("rt/host_guard.go::parsePublicOrigin"), "the public origin; one exact https origin only, a list, http or a wildcard is refused"),
    ("SPA_SESSION_LIFETIME", Weakens::Refused("rt/spa_session_revocation.go::spaSessionLifetimeLowerOnly"), "Sky.Spa session token and cookie lifetime; the env may only shorten App.withSessionLifetime (or the 30-day default), a longer or unparsable value is logged and ignored"),
    ("STATIC_DIR", NO, "static directory"),
    ("TELEMETRY_CLIENT_IP", Weakens::Refused("rt/telemetry_url.go::telemetryCodeSetting"), "full client IPs in telemetry; code only (Sky.Config.withTelemetryClientIp), the env value may only narrow it"),
    ("TELEMETRY_QUERY_KEYS", Weakens::Refused("rt/telemetry_url.go::telemetryCodeSetting"), "query values kept in telemetry; code only (Sky.Config.withTelemetryQueryKeys), the env value narrows it to the intersection"),
    ("TELEMETRY_URL", Weakens::Refused("rt/telemetry_url.go::telemetryCodeSetting"), "raw paths / queries in telemetry; code only (Sky.Config.withTelemetryUrl), the env value may only narrow it"),
    ("TRUSTED_PROXIES", Weakens::Refused("rt/client_ip.go::parseTrustEntry"), "trusted proxies; refused unless the code opens trust, then it may only narrow; a range wider than /8 (IPv4) or /16 (IPv6) is refused"),
    ("TRUSTED_PROXY_HOPS", Weakens::Refused("rt/client_ip.go::resolveProxyTrust"), "proxy hop count; 1 up to App.withTrustedProxyHops (above 0), else refused"),
];

/// Reads that are deliberately fixed-name, each with the reason.
///
/// The common thread: these are set by something OUTSIDE the app — `sky run`,
/// a console hub, a control plane, a container orchestrator — which cannot
/// know the app's `[env] prefix`, because the prefix is declared inside the
/// app's own `sky.toml`. Namespacing them would break the injector that sets
/// them. `docs/sky-toml.md` enumerates the prefix-affected namespaces and
/// deliberately does not include these.
const FIXED_NAME_READS: &[(&str, Weakens, &str)] = &[
    ("SKY_RT_MEMSTATS_ON_EXIT", NO, "set by `xtask perf-gate` on the program it measures; a diagnostic switch from outside the app, never app config"),
    ("SKY_APP_URL", NO, "the native-shell backend address; `sky build` and the desktop shell read it unprefixed, so the Host guard reads the same name"),
    ("SKY_ADMIN_TOKEN", NO, "operator-set bearer for /_sky/metrics; set by the deploy, not the app"),
    ("SKY_METRICS_TOKEN", NO, "back-compat alias for SKY_ADMIN_TOKEN"),
    ("SKY_CONSOLE_AUTH", NO, "console gate mode; set by the deploy"),
    // v0.34.0 (#412): the console's OIDC provider, operators, second factor
    // and idle timeout. The console has the same names in every app and in
    // the hub (which has no prefix), as SKY_CONSOLE_TOKEN does.
    ("SKY_CONSOLE_OIDC_ISSUER", NO, "console OIDC provider; set by the deploy, the hub has no code"),
    ("SKY_CONSOLE_OIDC_CLIENT_ID", NO, "console OIDC client id; set by the deploy"),
    ("SKY_CONSOLE_OIDC_CLIENT_SECRET", NO, "a secret the deploy supplies"),
    ("SKY_CONSOLE_OPERATORS", NO, "used only when the code names no operators; set by the deploy"),
    ("SKY_CONSOLE_TOTP_SECRET", NO, "a secret the deploy supplies; turns a second factor on"),
    ("SKY_CONSOLE_IDLE_TIMEOUT", NO, "may only shorten the idle timeout (consoleIdleTimeout)"),
    // v0.34.0 (#410): the console's default audit file; v0.34.1: opt-in,
    // rotated, and the store retention when the code sets none.
    ("SKY_AUDIT_PATH", NO, "a file path; opts the runtime's own audit events into a rotated file when no log is installed"),
    ("SKY_AUDIT_MAX_MB", NO, "used only when the code sets no withRotation; set by the deploy"),
    ("SKY_AUDIT_KEEP", NO, "used only when the code sets no withRotation; set by the deploy"),
    ("SKY_AUDIT_RETENTION_DAYS", NO, "used only when the code sets no withRetention / keepForever; set by the deploy"),
    ("SKY_CONSOLE_DB_PATH", NO, "console store location; set by the host"),
    ("SKY_CONSOLE_EMBED", NO, "console embed toggle; set by the deploy"),
    ("SKY_CONSOLE_HUB_DB", NO, "hub daemon setting; the hub is not a Sky app"),
    ("SKY_CONSOLE_HUB_MAX_PAYLOAD", NO, "hub daemon setting"),
    ("SKY_CONSOLE_HUB_PRUNE_INTERVAL_SECONDS", NO, "hub daemon setting"),
    ("SKY_CONSOLE_HUB_QUIET", NO, "hub daemon setting"),
    ("SKY_CONSOLE_HUB_RETENTION_HOURS", NO, "hub daemon setting"),
    ("SKY_CONSOLE_HUB_TOKEN", NO, "hub daemon setting"),
    ("SKY_CONSOLE_INTERNAL_TOKEN", NO, "console handshake secret; injected by the control plane"),
    ("SKY_CONSOLE_TOKEN", NO, "console bearer; set by the deploy"),
    ("SKY_CONSOLE_TOKEN_SECRET", NO, "back-compat alias for SKY_ADMIN_TOKEN"),
    ("SKY_CONSOLE_URL", NO, "dev-banner link target; set by the launcher"),
    // SKY_CSRF is deliberately ABSENT: the CSRF kill switch moved to
    // `skyGetenv("CSRF")` (csrf_middleware.go), so it is prefix-aware and no
    // longer a raw read. The stale-entry check below is what noticed.
    ("SKY_READ_ONLY_DB", NO, "tool switch set by `sky db check` / `sky db status` for their helper, not an app setting",
    ),
    ("SKY_DATA_DIR", NO, "durable data directory (where --embed puts its cluster and the Sky.Spa \
         session-secret file); set by the deploy/CLI, host storage not per-app",
    ),
    ("SKY_DEV_BANNER", NO, "startup-banner toggle; set by the launcher"),
    ("SKY_EMAIL_DRY_RUN", Weakens::Refused("rt/prod_refusals.go::refuseTestSeamsInProduction"), "test-harness switch; set by the runner"),
    ("SKY_SPA_FORGE_EFFECTS", Weakens::Refused("rt/prod_refusals.go::refuseTestSeamsInProduction"), "`sky fuzz --forge` effect log; set by the fuzz runner, refused in production"),
    ("SKY_TEST_MODE", Weakens::Refused("rt/prod_refusals.go::refuseTestSeamsInProduction"), "auto-testing: activates offline mock-by-default HTTP; set by `sky test` / `sky fuzz`, not the app"),
    ("SKY_TEST_SEED", Weakens::Refused("rt/prod_refusals.go::refuseTestSeamsInProduction"), "auto-testing: seeds Random/Uuid for reproducibility; set by the test runner"),
    ("SKY_TEST_CLOCK_MS", Weakens::Refused("rt/prod_refusals.go::refuseTestSeamsInProduction"), "auto-testing: pins Time.now; set by the test runner"),
    ("SKY_TEST_LOG_CAPTURE", Weakens::Refused("rt/prod_refusals.go::refuseTestSeamsInProduction"), "auto-testing: log-capture file a scenario reads back; set by the test runner"),
    ("SKY_TEST_MOCKS_DIR", Weakens::Refused("rt/prod_refusals.go::refuseTestSeamsInProduction"), "auto-testing: outbound-HTTP fixture dir; set by the test runner"),
    ("SKY_FUZZ_COV_OUT", NO, "coverage-guided fuzzing: the file the fuzz harness writes the reached arm ids to; set by `sky fuzz` on the program it runs, not the app"),
    ("SKY_GC_QUIET", NO, "startup-report verbosity; set by the launcher"),
    ("SKY_HTTP_EGRESS", NO, "outbound egress policy (`public` refuses private addresses); a host \
         network property the operator sets for every app on the host, in the \
         same unprefixed `SKY_HTTP_*` family as SKY_HTTP_CLIENT_TIMEOUT. It can \
         only turn the check on: `Http.allowPrivate` (code) is the only way out",
    ),
    ("SKY_HOME", NO, "location of the shared ~/.sky provision cache — one per USER, not one \
         per app, so a per-app prefix would defeat the sharing it exists for",
    ),
    ("SKY_INGEST_TOKEN", NO, "OTLP ingest bearer; shared between app and collector"),
    ("SKY_OBSERVABILITY_BUFFER", NO, "push-exporter tuning; set by the collector deploy"),
    ("SKY_TELEMETRY_AGGREGATION_WINDOW", NO, "telemetry counter-coalescing window; an operator/deploy storage setting, \
         same for every app on the host, so a per-app prefix would defeat it",
    ),
    ("SKY_TELEMETRY_HISTOGRAM_AGGREGATION_WINDOW", NO, "telemetry histogram-coalescing window; same operator/deploy storage \
         setting class as the counter window, host-wide not per-app",
    ),
    ("SKY_TELEMETRY_DB_CAPACITY", NO, "operator-declared DB capacity for the size-report danger flag; a \
         deploy/host storage setting, not per-app",
    ),
    ("SKY_OBSERVABILITY_PUSH_INTERVAL_MS", NO, "push-exporter tuning"),
    ("SKY_PARENT_URL", NO, "control-plane callback URL; injected by the plane"),
    ("SKY_POSTGRES_BIN", NO, "operator's explicit PostgreSQL binary override for `--embed`; set by \
         the host or the CI job, which does not read the app's sky.toml",
    ),
    ("SKY_PROFILE_DIR", NO, "`sky run --profile` output dir; set by the CLI"),
    ("SKY_PROFILE_TIMEOUT", NO, "`sky run --profile` bound; set by the CLI"),
    ("SKY_RUNTIME_MODE", NO, "serverless/VM hint; set by the platform"),
    ("SKY_SERVICE_NAME", NO, "OTel resource attribute; peer of OTEL_SERVICE_NAME"),
    ("SKY_SPA_SESSION_SECRET", NO, "operator-set Sky.Spa session-signing secret; set by the deploy and \
         shared across replicas, so a per-app prefix would break verification",
    ),
    ("SKY_STREAM_DEBUG", NO, "developer trace switch"),
    ("SKY_TELEMETRY_SYNCHRONOUS_COMMIT", NO, "telemetry durability knob, read in rt/telemetry which CANNOT import rt \
         (import cycle) and so has no access to skyGetenv",
    ),
    ("SKY_TUI_LOG", NO, "developer trace switch"),
    ("SKY_TUI_QUIET", NO, "developer trace switch"),
    ("SKY_WEBVIEW_DEBUG", Weakens::Refused("rt/webview.go::webviewInspectorOnFor"), "developer switch for the web inspector; on only when exactly 1 and not in production"),
];

fn walk_go(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk_go(&p, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("go")
            && !p
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with("_test.go"))
        {
            out.push(p);
        }
    }
}

fn is_comment(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("//") || t.starts_with('*') || t.starts_with("/*")
}

/// Every `SKY_…` name read through os.Getenv / os.LookupEnv on this line, or
/// through `procenv.Getenv` / `procenv.Lookup` — the in-process read that also
/// sees the program's own seeded / applied values (runtime-go/rt/procenv,
/// v0.27.7). A literal read through either is the same read for this gate.
fn env_names(line: &str) -> Vec<String> {
    let mut found = Vec::new();
    for call in [
        "os.Getenv(\"",
        "os.LookupEnv(\"",
        "procenv.Getenv(\"",
        "procenv.Lookup(\"",
    ] {
        let mut rest = line;
        while let Some(i) = rest.find(call) {
            let after = &rest[i + call.len()..];
            if let Some(end) = after.find('"') {
                let name = &after[..end];
                if name.starts_with("SKY_") || name == "ENV" {
                    found.push(name.to_string());
                }
                rest = &after[end..];
            } else {
                break;
            }
        }
    }
    found
}

fn is_prefix_affected(name: &str) -> bool {
    // Bare `ENV` is the unprefixed name a user types; it is the documented
    // first lookup and stays raw. `SKY_ENV` is the namespaced one.
    let Some(suffix) = name.strip_prefix("SKY_") else {
        return false;
    };
    PREFIXED_EXACT.contains(&suffix) || PREFIXED_NAMESPACES.iter().any(|ns| suffix.starts_with(ns))
}

#[test]
fn prefix_affected_env_reads_go_through_sky_getenv() {
    let root = repo_root();
    let runtime = root.join("runtime-go");
    assert!(
        runtime.is_dir(),
        "runtime-go/ not found under {} — the gate cannot establish a verdict",
        root.display()
    );

    let mut files = Vec::new();
    walk_go(&runtime, &mut files);
    assert!(
        files.len() > 20,
        "expected to scan the Go runtime, found only {} files",
        files.len()
    );

    let mut unreachable_under_prefix: Vec<String> = Vec::new();
    let mut unclassified: BTreeSet<String> = BTreeSet::new();
    let allowed: BTreeSet<&str> = FIXED_NAME_READS.iter().map(|(n, _, _)| *n).collect();

    for f in &files {
        let Ok(src) = fs::read_to_string(f) else {
            continue;
        };
        for (i, line) in src.lines().enumerate() {
            if is_comment(line) {
                continue;
            }
            for name in env_names(line) {
                if name == "ENV" {
                    continue; // documented unprefixed first lookup
                }
                let rel = f.strip_prefix(&root).unwrap_or(f);
                if is_prefix_affected(&name) {
                    unreachable_under_prefix.push(format!(
                        "{}:{}: {} — use skyGetenv(\"{}\")",
                        rel.display(),
                        i + 1,
                        name,
                        name.trim_start_matches("SKY_")
                    ));
                } else if !allowed.contains(name.as_str()) {
                    unclassified.insert(format!("{} ({}:{})", name, rel.display(), i + 1));
                }
            }
        }
    }

    assert!(
        unreachable_under_prefix.is_empty(),
        "these reads are in a prefix-affected namespace but bypass skyGetenv, so a \
         project with `[env] prefix` cannot reach them at all — the setting silently \
         stays at its default and nothing reports it:\n  {}",
        unreachable_under_prefix.join("\n  ")
    );

    assert!(
        unclassified.is_empty(),
        "these SKY_* reads are neither prefix-affected nor listed in FIXED_NAME_READS:\n  {}\n\n\
         Classify each one: route it through skyGetenv if `[env] prefix` should move it, \
         or add it to FIXED_NAME_READS with the reason it is set from outside the app.",
        unclassified.into_iter().collect::<Vec<_>>().join("\n  ")
    );

    // A stale allowlist hides the next defect: an entry for a variable nobody
    // reads any more looks like coverage and is not.
    let mut read_names: BTreeSet<String> = BTreeSet::new();
    for f in &files {
        let Ok(src) = fs::read_to_string(f) else {
            continue;
        };
        for line in src.lines() {
            if !is_comment(line) {
                read_names.extend(env_names(line));
            }
        }
    }
    let stale: Vec<&str> = FIXED_NAME_READS
        .iter()
        .map(|(n, _, _)| *n)
        .filter(|n| !read_names.contains(*n))
        .collect();
    assert!(
        stale.is_empty(),
        "FIXED_NAME_READS lists variables the runtime no longer reads: {stale:?}"
    );
}

/// Every `skyGetenv("X")` / `skyLookupEnv("X")` name on a non-comment line.
fn prefixed_names(line: &str) -> Vec<String> {
    let mut found = Vec::new();
    for call in ["skyGetenv(\"", "skyLookupEnv(\""] {
        let mut rest = line;
        while let Some(i) = rest.find(call) {
            let after = &rest[i + call.len()..];
            if let Some(end) = after.find('"') {
                found.push(after[..end].to_string());
                rest = &after[end..];
            } else {
                break;
            }
        }
    }
    found
}

/// The weakening check over a classification table. Returns the failures.
fn weakening_failures(root: &Path, rows: &[(&str, Weakens, &str)]) -> Vec<String> {
    let mut out = Vec::new();
    for (name, w, _) in rows {
        match w {
            Weakens::No | Weakens::Pending(_) => {}
            Weakens::Unrefused => out.push(format!(
                "{name} can weaken a security default and nothing refuses it: make it code only, \
                 or refuse the weakening values in a named function (Weakens::Refused)"
            )),
            Weakens::Refused(loc) => {
                let Some((file, func)) = loc.split_once("::") else {
                    out.push(format!(
                        "{name}: refusal {loc:?} is not `rt/<file>.go::<func>`"
                    ));
                    continue;
                };
                let path = root.join("runtime-go").join(file);
                let src = fs::read_to_string(&path).unwrap_or_default();
                if !src.contains(&format!("func {func}(")) {
                    out.push(format!(
                        "{name}: its refusal {func} is not defined in {} — the weakening is no longer refused",
                        path.display()
                    ));
                }
            }
        }
    }
    out
}

#[test]
fn every_env_read_states_whether_it_weakens_a_default() {
    let root = repo_root();
    let mut files = Vec::new();
    walk_go(&root.join("runtime-go"), &mut files);
    assert!(files.len() > 20, "expected to scan the Go runtime");

    let classified: BTreeSet<&str> = PREFIXED_READS.iter().map(|(n, _, _)| *n).collect();
    let mut read: BTreeSet<String> = BTreeSet::new();
    let mut unclassified: BTreeSet<String> = BTreeSet::new();
    for f in &files {
        let Ok(src) = fs::read_to_string(f) else {
            continue;
        };
        for (i, line) in src.lines().enumerate() {
            if is_comment(line) {
                continue;
            }
            for name in prefixed_names(line) {
                if !classified.contains(name.as_str()) {
                    let rel = f.strip_prefix(&root).unwrap_or(f);
                    unclassified.insert(format!("{} ({}:{})", name, rel.display(), i + 1));
                }
                read.insert(name);
            }
        }
    }
    assert!(
        unclassified.is_empty(),
        "these prefix-aware env reads are not in PREFIXED_READS:\n  {}\n\n\
         Add each with its `weakens` classification: can the variable weaken a security default?",
        unclassified.into_iter().collect::<Vec<_>>().join("\n  ")
    );
    let stale: Vec<&str> = PREFIXED_READS
        .iter()
        .map(|(n, _, _)| *n)
        .filter(|n| !read.contains(*n))
        .collect();
    assert!(
        stale.is_empty(),
        "PREFIXED_READS lists variables the runtime no longer reads: {stale:?}"
    );

    let mut failures = weakening_failures(&root, PREFIXED_READS);
    failures.extend(weakening_failures(&root, FIXED_NAME_READS));
    assert!(
        failures.is_empty(),
        "env reads that weaken a security default without a refusal:\n  {}",
        failures.join("\n  ")
    );
    for (name, w, _) in PREFIXED_READS.iter().chain(FIXED_NAME_READS.iter()) {
        if let Weakens::Pending(owner) = w {
            eprintln!("weakening env read pending removal: {name} — {owner}");
        }
    }
}

/// The falsifier: a weakening read with no refusal row fails the check, and a
/// refusal that names a function that does not exist fails it too.
#[test]
fn a_weakening_read_without_a_refusal_fails() {
    let root = repo_root();
    let planted: &[(&str, Weakens, &str)] = &[
        ("PLANTED_WEAKENING", Weakens::Unrefused, "planted"),
        (
            "PLANTED_GONE",
            Weakens::Refused("rt/client_ip.go::noSuchRefusal"),
            "planted",
        ),
        (
            "PLANTED_OK",
            Weakens::Refused("rt/client_ip.go::parseTrustEntry"),
            "planted",
        ),
    ];
    let f = weakening_failures(&root, planted);
    assert_eq!(
        f.len(),
        2,
        "want exactly the two planted failures, got {f:?}"
    );
    assert!(
        f[0].contains("PLANTED_WEAKENING") && f[1].contains("PLANTED_GONE"),
        "{f:?}"
    );
}
