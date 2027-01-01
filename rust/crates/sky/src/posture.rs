//! The production security posture of an app (#401): `sky audit --posture`
//! (the gate, exit 1 on a finding) and `sky doc --evidence posture` (the same
//! report as a file).
//!
//! Sky's secure defaults can be changed in code (`App.withCsp Csp.off`,
//! `Config.withCsrf False`, …) and by the operator's environment. This module
//! reads both, at compile time, without running the app:
//!
//! * the app's builders, from the TYPE-CHECKED program
//!   ([`project::posture_facts`]): every stdlib `with…` builder that sets a
//!   security control and that `main` (or `config`) reaches, through helpers
//!   included, with its argument. A builder in a def nothing reaches, in a
//!   comment or in a string is not read. The PostgreSQL and Redis URL
//!   literals of the reachable code give the TLS facts (their text is never
//!   printed: a literal can hold a password);
//! * `sky.toml` (`[database]` url, path and embedded, `[app] target`);
//! * with `--env-file`, the NAMES in a deploy environment file. The value of
//!   each line is dropped as the line is read (`env_names`), so no value can
//!   reach a report.
//!
//! Each control has a state and a source (default, code, `sky.toml`,
//! environment). A finding has a severity and a fix. A policy file
//! (`[posture]`, `sky audit --policy`) can require a stricter state.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::ExitCode;

use serde_json::json;

// ── Inputs ──────────────────────────────────────────────────────────────────

/// One builder application found in the source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Builder {
    pub name: String,
    /// The argument as written (one atom: a name, a literal, a bracketed
    /// expression), whitespace folded. Empty for a builder with no argument.
    pub arg: String,
}

/// What a PostgreSQL or Redis URL literal says about TLS. The literal itself
/// is not kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UrlFacts {
    pub local: bool,
    /// PostgreSQL: the `sslmode` value (empty when absent). Redis: `tls` for
    /// `rediss://`, `skip_verify` for `rediss://` with `skip_verify=true`,
    /// empty for `redis://`.
    pub tls: String,
}

/// Everything the posture is computed from.
#[derive(Clone, Debug, Default)]
pub struct Inputs {
    pub builders: Vec<Builder>,
    pub postgres: Vec<UrlFacts>,
    pub redis: Vec<UrlFacts>,
    /// `sky.toml` `[database] embedded = true`.
    pub embedded_db: bool,
    /// The app serves HTTP (a web target, `Server.listen`, a Sky.Live app).
    pub web: bool,
    /// The names in `--env-file`, when one was given.
    pub env: Option<BTreeSet<String>>,
    /// `[env] prefix` of `sky.toml` (`SKY` by default).
    pub prefix: String,
}

impl Inputs {
    fn builder(&self, name: &str) -> Option<&Builder> {
        self.builders.iter().rev().find(|b| b.name == name)
    }
    fn has(&self, name: &str) -> bool {
        self.builder(name).is_some()
    }
    /// `Some(true/false)` with an env file, `None` without one.
    fn named(&self, names: &[&str]) -> Option<bool> {
        self.env
            .as_ref()
            .map(|e| names.iter().any(|n| e.contains(*n)))
    }
}

/// The builders that set a security control.
pub const BUILDERS: &[&str] = &[
    "withCsp",
    "withHsts",
    "withFrameAncestors",
    "withSessionTransport",
    "withCsrf",
    "withConsoleAuth",
    "withConsoleAuthModel",
    "withConsoleOidc",
    "withAdmission",
    "withMaxBody",
    "withMaxUpload",
    "withMaxBodyBytes",
    "withEventRate",
    "withServerTimeouts",
    "withMaxSessions",
    "withRecursionLimit",
    "withSessions",
    "withStore",
    "withPublicEgress",
    "withOriginsOnly",
    "withTelemetryUrl",
    "withTelemetryClientIp",
    "withTelemetryQueryKeys",
    "withTelemetryTrustRemoteSampling",
    "withRpcErrorDetail",
    "withTrustedProxies",
    "withTrustedProxyHops",
];

/// The NAMES of a `.env`-style file: `NAME=value`, `export NAME=value`,
/// comments and blank lines. The value is dropped here and never stored.
pub fn env_names(src: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in src.lines() {
        let t = line.trim_start();
        if t.starts_with('#') {
            continue;
        }
        let t = t.strip_prefix("export ").unwrap_or(t).trim_start();
        let Some(eq) = t.find('=') else {
            continue;
        };
        let name = t[..eq].trim();
        let valid = !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !name.starts_with(|c: char| c.is_ascii_digit());
        if valid {
            out.insert(name.to_string());
        }
    }
    out
}

fn url_facts(lit: &str) -> Option<(bool, UrlFacts)> {
    let lower = lit.to_ascii_lowercase();
    for (scheme, tls) in [("rediss://", "tls"), ("redis://", "")] {
        if let Some(r) = lower.strip_prefix(scheme) {
            let skip = r
                .split_once('?')
                .is_some_and(|(_, q)| q.split('&').any(|kv| kv == "skip_verify=true"));
            let facts = UrlFacts {
                local: is_local_host(host_of(r)),
                tls: if skip && !tls.is_empty() {
                    "skip_verify".into()
                } else {
                    tls.into()
                },
            };
            return Some((false, facts));
        }
    }
    let rest = lower
        .strip_prefix("postgres://")
        .or_else(|| lower.strip_prefix("postgresql://"))?;
    let is_pg = true;
    let query = rest.split_once('?').map(|(_, q)| q).unwrap_or("");
    let mut sslmode = String::new();
    let mut host_param = None;
    for kv in query.split('&') {
        if let Some(v) = kv.strip_prefix("sslmode=") {
            sslmode = v.to_string();
        }
        if let Some(v) = kv.strip_prefix("host=") {
            host_param = Some(v.to_string());
        }
    }
    let host = host_of(rest);
    let local = match host_param {
        Some(h) => h.starts_with('/') || h.starts_with("%2f") || is_local_host(&h),
        None => host.is_empty() || is_local_host(host),
    };
    Some((
        is_pg,
        UrlFacts {
            local,
            tls: sslmode,
        },
    ))
}

fn host_of(rest: &str) -> &str {
    let authority = rest.split(['/', '?']).next().unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or("");
    if let Some(h) = hostport.strip_prefix('[') {
        return h.split(']').next().unwrap_or("");
    }
    hostport.split(':').next().unwrap_or("")
}

fn is_local_host(h: &str) -> bool {
    matches!(h, "localhost" | "127.0.0.1" | "::1" | "") || h.starts_with("127.")
}

/// Add what the type-checked program says ([`project::posture_facts`]): the
/// builders it reaches, the TLS facts of its PostgreSQL and Redis URL
/// literals, and whether it serves HTTP.
pub fn add_facts(facts: &project::posture_facts::ProgramFacts, inputs: &mut Inputs) {
    for lit in &facts.strings {
        if let Some((pg, f)) = url_facts(lit) {
            if pg {
                inputs.postgres.push(f);
            } else {
                inputs.redis.push(f);
            }
        }
    }
    for b in &facts.builders {
        inputs.builders.push(Builder {
            name: b.name.clone(),
            arg: b.arg.clone(),
        });
    }
    inputs.web |= facts.web;
}

/// Read the project at `root` (and the names of `env_file`).
pub fn read_inputs(root: &Path, env_file: Option<&str>) -> Result<Inputs, String> {
    let mut inputs = Inputs {
        prefix: project::sky_toml_section_key(root, "env", "prefix")
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| "SKY".into()),
        ..Inputs::default()
    };
    let repo_root = project::assets_root_for(root)
        .ok_or_else(|| "the compiler's stdlib could not be found or unpacked".to_string())?;
    let facts = project::posture_facts::program_facts(&repo_root, root, BUILDERS)?;
    add_facts(&facts, &mut inputs);
    inputs.embedded_db = project::sky_toml_flag(root, "database", "embedded");
    let db_url = project::sky_toml_section_key(root, "database", "url");
    let db_path = project::sky_toml_section_key(root, "database", "path");
    for v in [db_url, db_path].into_iter().flatten() {
        if let Some((true, f)) = url_facts(&v) {
            inputs.postgres.push(f);
        }
    }
    let target = crate::sky_toml_app_target(root).unwrap_or_default();
    if target.starts_with("terminal") {
        inputs.web = false;
    }
    if let Some(p) = env_file {
        let text = std::fs::read_to_string(p).map_err(|e| format!("--env-file {p}: {e}"))?;
        inputs.env = Some(env_names(&text));
    }
    Ok(inputs)
}

// ── The report ──────────────────────────────────────────────────────────────

/// Where a control's state comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Default,
    Code,
    SkyToml,
    Env,
    /// No `--env-file`: the deploy environment is not known.
    NotKnown,
    NotApplicable,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Default => "default",
            Source::Code => "code",
            Source::SkyToml => "sky.toml",
            Source::Env => "environment",
            Source::NotKnown => "not known",
            Source::NotApplicable => "not applicable",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    High,
    Medium,
    Low,
    /// A declared choice the app makes on purpose (an explicit
    /// `sslmode=disable` behind a service mesh, `redis://`). It is reported
    /// and does not fail `sky audit --posture`.
    Info,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Severity::High => "high",
            Severity::Medium => "medium",
            Severity::Low => "low",
            Severity::Info => "info",
        }
    }

    /// Whether the finding fails `sky audit --posture`.
    pub fn blocks(self) -> bool {
        self != Severity::Info
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Control {
    pub id: &'static str,
    pub title: &'static str,
    pub state: String,
    pub source: Source,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub control: &'static str,
    pub severity: Severity,
    pub message: String,
    pub fix: String,
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub controls: Vec<Control>,
    pub findings: Vec<Finding>,
    pub env_file: bool,
}

/// The policy keys of `[posture]` and the values each takes.
pub const POLICY: &[(&str, &[&str])] = &[
    ("console_auth", &["app", "token"]),
    ("session_store", &["shared"]),
    ("egress", &["public", "origins"]),
    ("admission", &["bounded"]),
    ("csp", &["on"]),
    ("hsts", &["on"]),
    ("database_tls", &["required"]),
    ("env", &["required"]),
];

/// The `[posture]` requirements of a policy file.
pub fn requirements(t: Option<&crate::policy::Tables>) -> Result<Vec<(String, String)>, String> {
    let Some(t) = t else {
        return Ok(Vec::new());
    };
    let keys: Vec<&str> = POLICY.iter().map(|(k, _)| *k).collect();
    crate::policy::check_keys(t, "posture", &keys)?;
    let mut out = Vec::new();
    for (k, v) in t.get("posture").map(Vec::as_slice).unwrap_or(&[]) {
        let crate::policy::Value::Str(s) = v else {
            return Err(format!("[posture] {k} must be a string"));
        };
        let allowed = POLICY
            .iter()
            .find(|(p, _)| p == k)
            .map(|(_, a)| *a)
            .unwrap_or(&[]);
        if !allowed.contains(&s.as_str()) {
            return Err(format!(
                "[posture] {k} = \"{s}\": the values are {}",
                allowed
                    .iter()
                    .map(|a| format!("\"{a}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        out.push((k.clone(), s.clone()));
    }
    Ok(out)
}

/// Compute the posture.
pub fn analyse(inp: &Inputs, require: &[(String, String)]) -> Report {
    let mut r = Report {
        env_file: inp.env.is_some(),
        ..Report::default()
    };
    let mut control = |id: &'static str, title: &'static str, state: String, source: Source| {
        r.controls.push(Control {
            id,
            title,
            state,
            source,
        });
    };
    let mut findings: Vec<Finding> = Vec::new();
    let mut find = |control: &'static str, severity: Severity, message: &str, fix: &str| {
        findings.push(Finding {
            control,
            severity,
            message: message.into(),
            fix: fix.into(),
        });
    };
    let na = || {
        (
            "not applicable: the app serves no HTTP".to_string(),
            Source::NotApplicable,
        )
    };
    let required = |k: &str| {
        require
            .iter()
            .find(|(rk, _)| rk == k)
            .map(|(_, v)| v.as_str())
    };
    let env_key = format!("{}_ENV", inp.prefix);

    // ENV, the production gate.
    let (state, src) = match inp.named(&["ENV", &env_key]) {
        None => (
            "not known: pass --env-file to read the deploy environment's names".into(),
            Source::NotKnown,
        ),
        Some(true) => (
            "set (value not read; it must not be dev, development or local)".into(),
            Source::Env,
        ),
        Some(false) => {
            find(
                "env",
                Severity::High,
                "ENV is not set in the deploy environment, so the app runs in development mode: the dev console, the dev banner and open metrics stay on",
                "set ENV=production in the deploy environment",
            );
            (
                "not set: the app runs in development mode".into(),
                Source::Default,
            )
        }
    };
    control("env", "Production gate (ENV)", state, src);
    if required("env").is_some() && inp.named(&["ENV", &env_key]) != Some(true) {
        find(
            "env",
            Severity::High,
            "the policy requires ENV in the deploy environment, and the build cannot show it",
            "pass --env-file with the deploy environment, and set ENV=production in it",
        );
    }

    // CSP.
    let csp = inp.builder("withCsp");
    let (state, src) = if !inp.web {
        na()
    } else {
        match csp {
            Some(b) if b.arg.contains("off") => {
                find(
                    "csp",
                    Severity::Medium,
                    "the app sends no Content-Security-Policy (withCsp Csp.off)",
                    "remove `withCsp Csp.off`, or confirm that the proxy in front of the app sends a policy",
                );
                (
                    "off: no Content-Security-Policy header".into(),
                    Source::Code,
                )
            }
            Some(b) => (format!("a policy from code ({})", b.arg), Source::Code),
            None => (
                "the strict Csp.policy, on every response".into(),
                Source::Default,
            ),
        }
    };
    control("csp", "Content-Security-Policy", state.clone(), src);
    if required("csp").is_some() && state.starts_with("off") {
        find(
            "csp",
            Severity::High,
            "the policy requires a Content-Security-Policy",
            "remove `withCsp Csp.off`",
        );
    }

    // HSTS.
    let (state, src) = if !inp.web {
        na()
    } else {
        match inp.builder("withHsts") {
            Some(b) if b.arg.contains("off") => {
                find(
                    "hsts",
                    Severity::Medium,
                    "the app sends no Strict-Transport-Security header (withHsts Hsts.off)",
                    "remove `withHsts Hsts.off`, or confirm that the proxy sends the header",
                );
                (
                    "off: no Strict-Transport-Security header".into(),
                    Source::Code,
                )
            }
            Some(b) => (format!("from code ({})", b.arg), Source::Code),
            None => (
                "max-age=31536000 on production responses over HTTPS".into(),
                Source::Default,
            ),
        }
    };
    control("hsts", "Strict-Transport-Security", state.clone(), src);
    if required("hsts").is_some() && state.starts_with("off") {
        find(
            "hsts",
            Severity::High,
            "the policy requires Strict-Transport-Security",
            "remove `withHsts Hsts.off`",
        );
    }

    // Frame ancestors and session cookies.
    let header_session = inp.builder("withSessionTransport").is_some_and(|b| {
        b.arg.contains("HeaderToken") || b.arg.to_ascii_lowercase().contains("header")
    });
    let framed_elsewhere = inp
        .builder("withFrameAncestors")
        .is_some_and(|b| b.arg.contains("http"));
    let (state, src) = if !inp.web {
        na()
    } else if let Some(b) = inp.builder("withFrameAncestors") {
        (format!("from code ({})", b.arg), Source::Code)
    } else {
        (
            "only the app's own origin ('self', X-Frame-Options: SAMEORIGIN)".into(),
            Source::Default,
        )
    };
    control("frame_ancestors", "Who may frame the app", state, src);
    let (state, src) = if !inp.web {
        na()
    } else if header_session {
        (
            "no session cookie: the session id travels in the X-Sky-Session header (withSessionTransport HeaderToken)".into(),
            Source::Code,
        )
    } else if framed_elsewhere {
        (
            "sky_sid: HttpOnly, SameSite=None, Secure (another origin may frame the app)".into(),
            Source::Code,
        )
    } else {
        (
            "sky_sid: HttpOnly, SameSite=Lax; __Host- prefix and Secure over HTTPS".into(),
            Source::Default,
        )
    };
    control("cookies", "Session cookie", state, src);

    // CSRF.
    let (state, src) = if !inp.web {
        na()
    } else {
        match inp.builder("withCsrf") {
            Some(b) if b.arg == "False" => {
                find(
                    "csrf",
                    Severity::High,
                    "CSRF protection is off (Config.withCsrf False)",
                    "remove `Config.withCsrf False`",
                );
                ("off".into(), Source::Code)
            }
            _ if header_session => (
                "on: the X-Sky-Session header is the CSRF defence".into(),
                Source::Code,
            ),
            Some(_) => ("on (Config.withCsrf True)".into(), Source::Code),
            None => (
                "on: a token on every form and event".into(),
                Source::Default,
            ),
        }
    };
    control("csrf", "CSRF protection", state, src);

    // Console auth.
    let app_mode = inp.has("withConsoleAuth") || inp.has("withConsoleAuthModel");
    let (state, src) = if !inp.web {
        na()
    } else {
        match (inp.named(&["SKY_CONSOLE_AUTH"]), app_mode) {
            (Some(true), true) => (
                "the mode is set by SKY_CONSOLE_AUTH (value not read); `app` mode uses App.withConsoleAuth".into(),
                Source::Env,
            ),
            (Some(true), false) => {
                if inp.named(&["SKY_CONSOLE_TOKEN"]) == Some(false) {
                    find(
                        "console_auth",
                        Severity::Low,
                        "SKY_CONSOLE_AUTH is set, but neither SKY_CONSOLE_TOKEN nor App.withConsoleAuth is: `token` mode then uses a generated token no operator can read, and `app` mode refuses every request",
                        "set SKY_CONSOLE_TOKEN for `token` mode, or add App.withConsoleAuth for `app` mode",
                    );
                }
                ("the mode is set by SKY_CONSOLE_AUTH (value not read)".into(), Source::Env)
            }
            (Some(false), _) => (
                "not mounted: production needs SKY_CONSOLE_AUTH, and it is not set".into(),
                Source::Default,
            ),
            (None, true) => (
                "App.withConsoleAuth gives `app` mode; the mode itself is SKY_CONSOLE_AUTH (not known)".into(),
                Source::Code,
            ),
            (None, false) => (
                "not mounted in production unless SKY_CONSOLE_AUTH is set (not known)".into(),
                Source::NotKnown,
            ),
        }
    };
    control("console_auth", "Sky Console access", state, src);
    // The second factor of the token sign-in (#412). It is optional: without
    // SKY_CONSOLE_TOTP_SECRET the token alone signs in. A production deploy
    // whose names show token mode (SKY_CONSOLE_TOKEN, no `app` or OIDC
    // evidence in code or names) and no TOTP secret gets a low finding. The
    // value of SKY_CONSOLE_AUTH is never read, so token mode is read from the
    // names around it.
    let oidc = inp.has("withConsoleOidc")
        || inp.named(&["SKY_CONSOLE_OIDC_ISSUER", "SKY_CONSOLE_OIDC_CLIENT_ID"]) == Some(true);
    if inp.web
        && !app_mode
        && !oidc
        && inp.named(&["ENV", &env_key]) == Some(true)
        && inp.named(&["SKY_CONSOLE_AUTH"]) == Some(true)
        && inp.named(&["SKY_CONSOLE_TOKEN"]) == Some(true)
        && inp.named(&["SKY_CONSOLE_TOTP_SECRET"]) == Some(false)
    {
        find(
            "console_auth",
            Severity::Low,
            "the Sky Console signs in with the token alone in production: the token sign-in has no second factor",
            "sign in through your identity provider (SKY_CONSOLE_AUTH=oidc, or App.withConsoleOidc), or set SKY_CONSOLE_TOTP_SECRET to a base32 secret (head -c 20 /dev/urandom | base32) so the sign-in asks for an authenticator code",
        );
    }
    match required("console_auth") {
        Some("app") if !app_mode => find(
            "console_auth",
            Severity::High,
            "the policy requires console auth `app`, and the app has no App.withConsoleAuth",
            "add `App.withConsoleAuth` with a check of the signed-in admin, and set SKY_CONSOLE_AUTH=app",
        ),
        Some("token") if inp.named(&["SKY_CONSOLE_TOKEN"]) != Some(true) => find(
            "console_auth",
            Severity::High,
            "the policy requires console auth `token`, and the build cannot show SKY_CONSOLE_TOKEN",
            "pass --env-file with the deploy environment, and set SKY_CONSOLE_TOKEN in it",
        ),
        _ => {}
    }

    // Metrics token.
    let (state, src) = if !inp.web {
        na()
    } else {
        match inp.named(&[
            "SKY_ADMIN_TOKEN",
            "SKY_METRICS_TOKEN",
            "SKY_CONSOLE_TOKEN_SECRET",
        ]) {
            None => ("not known: pass --env-file".into(), Source::NotKnown),
            Some(true) => (
                "set: /_sky/metrics needs the bearer token (value not read)".into(),
                Source::Env,
            ),
            Some(false) => (
                "not set: /_sky/metrics is closed in production".into(),
                Source::Default,
            ),
        }
    };
    control("metrics_token", "Metrics bearer token", state, src);

    // Admission.
    let env_adm = inp.named(&["SKY_ADMISSION_RPC_LIMIT", "SKY_ADMISSION_API_LIMIT"]) == Some(true);
    let (state, src) = if !inp.web {
        na()
    } else if inp.has("withAdmission") {
        ("bounded (App.withAdmission)".into(), Source::Code)
    } else if env_adm {
        (
            "bounded by SKY_ADMISSION_*_LIMIT (value not read)".into(),
            Source::Env,
        )
    } else {
        (
            "no limit: a burst of requests queues in the process".into(),
            Source::Default,
        )
    };
    control("admission", "Admission limits", state.clone(), src);
    if required("admission").is_some() && state.starts_with("no limit") {
        find(
            "admission",
            Severity::High,
            "the policy requires admission limits, and the app has none",
            "add `App.withAdmission (Admission.policy |> Admission.withLimit Admission.Rpc 64)`",
        );
    }

    // Request limits.
    let limits: Vec<String> = [
        "withMaxBody",
        "withMaxUpload",
        "withMaxBodyBytes",
        "withEventRate",
        "withServerTimeouts",
        "withMaxSessions",
        "withRecursionLimit",
    ]
    .iter()
    .filter_map(|n| {
        inp.builder(n)
            .map(|b| format!("{n} {}", b.arg).trim().to_string())
    })
    .collect();
    let (state, src) = if !inp.web {
        na()
    } else if !limits.is_empty() {
        (format!("from code: {}", limits.join("; ")), Source::Code)
    } else {
        (
            "body 1 MiB (forms, App.api) and 3,000,000 bytes (/_rpc), upload 25 MiB, 300 events/s per session, request headers within 10 s".into(),
            Source::Default,
        )
    };
    control("request_limits", "Request limits", state, src);

    // Session store.
    let code_store: Option<String> =
        inp.builder("withSessions")
            .map(|b| b.arg.clone())
            .or_else(|| {
                inp.builder("withStore")
                    .map(|b| b.arg.trim_matches('"').to_string())
            });
    let kind_of = |s: &str| -> &'static str {
        let l = s.to_ascii_lowercase();
        if l.contains("redis") {
            "redis"
        } else if l.contains("sharedwithdatabase") || l.contains("postgres") {
            "postgres"
        } else if l.contains("sqlite") {
            "sqlite"
        } else if l.contains("memory") {
            "memory"
        } else {
            "other"
        }
    };
    let shared = |k: &str| matches!(k, "redis" | "postgres");
    let env_store = inp.named(&["SKY_LIVE_STORE", &format!("{}_LIVE_STORE", inp.prefix)]);
    let (kind, src): (Option<&'static str>, Source) = if env_store == Some(true) {
        (None, Source::Env)
    } else if let Some(c) = &code_store {
        (Some(kind_of(c)), Source::Code)
    } else {
        (Some("memory"), Source::Default)
    };
    let state = if !inp.web {
        na().0
    } else {
        match kind {
            None => "set by SKY_LIVE_STORE (value not read; the environment wins over code)".into(),
            Some(k) => format!(
                "{k}: {}",
                if shared(k) {
                    "shared, safe for several replicas"
                } else {
                    "one instance only; not shared between replicas"
                }
            ),
        }
    };
    let store_src = if inp.web { src } else { Source::NotApplicable };
    control("session_store", "Session store", state, store_src);
    if inp.web {
        let memory_explicit = kind == Some("memory") && src != Source::Default;
        let memory_in_deploy =
            kind == Some("memory") && src == Source::Default && env_store == Some(false);
        if memory_explicit || memory_in_deploy {
            find(
                "session_store",
                Severity::Medium,
                "sessions live in memory: they are lost on a restart and not shared between replicas",
                "use `Config.withSessions SharedWithDatabase` (or Redis), or set SKY_LIVE_STORE=postgres in the deploy environment",
            );
        }
        if required("session_store").is_some() && !kind.is_some_and(shared) {
            find(
                "session_store",
                Severity::High,
                "the policy requires a shared session store, and the build cannot show one",
                "state the store in code: `Config.withSessions SharedWithDatabase`",
            );
        }
    }

    // TLS to PostgreSQL.
    let env_db = inp.named(&["DATABASE_URL", &format!("{}_DB_PATH", inp.prefix)]) == Some(true);
    let mut db_ok = inp.embedded_db;
    let (state, src) = if inp.embedded_db {
        (
            "embedded PostgreSQL over a local socket".to_string(),
            Source::SkyToml,
        )
    } else if !inp.postgres.is_empty() {
        let mut states: Vec<String> = Vec::new();
        let mut all_verified = true;
        for f in &inp.postgres {
            let s = if f.local {
                "a local server".to_string()
            } else {
                match f.tls.as_str() {
                    "verify-full" | "verify-ca" => "TLS with a verified certificate".to_string(),
                    mode @ ("disable" | "allow" | "prefer" | "require") => {
                        all_verified = false;
                        find(
                            "database_tls",
                            Severity::Info,
                            &format!(
                                "declared: sslmode={mode} (verify it is intended, e.g. a service mesh)"
                            ),
                            "use sslmode=verify-full to require verified TLS",
                        );
                        format!("declared: sslmode={mode}")
                    }
                    other => {
                        all_verified = false;
                        let message = if other.is_empty() {
                            "a PostgreSQL URL in code to a remote server names no sslmode: the connection may be plaintext or TLS without a certificate check".to_string()
                        } else {
                            format!("a PostgreSQL URL in code to a remote server uses sslmode={other}, which does not verify the certificate")
                        };
                        find(
                            "database_tls",
                            Severity::Medium,
                            &message,
                            "add sslmode=verify-full to the URL (with sslrootcert= for a private CA), or declare the mode, e.g. sslmode=disable behind a service mesh",
                        );
                        if other.is_empty() {
                            "TLS not required (no sslmode)".to_string()
                        } else {
                            format!("TLS not required (sslmode={other})")
                        }
                    }
                }
            };
            if !states.contains(&s) {
                states.push(s);
            }
        }
        db_ok = all_verified;
        (
            format!("a URL in code: {}", states.join("; ")),
            Source::Code,
        )
    } else if env_db {
        (
            "a URL from the environment (value not read): the URL decides, sslmode=verify-full requires verified TLS".into(),
            Source::Env,
        )
    } else {
        ("no PostgreSQL URL in code".into(), Source::Default)
    };
    control("database_tls", "TLS to PostgreSQL", state, src);
    if required("database_tls").is_some() && !db_ok {
        find(
            "database_tls",
            Severity::High,
            "the policy requires TLS to the database, and the build cannot show it",
            "write the URL in code with sslmode=verify-full, or use the embedded PostgreSQL",
        );
    }

    // TLS to Redis.
    let (state, src) = if inp.redis.is_empty() {
        if inp.named(&["SKY_LIVE_BROKER_URL", "REDIS_URL"]) == Some(true) {
            (
                "a URL from the environment (value not read): use rediss:// for a remote server"
                    .into(),
                Source::Env,
            )
        } else {
            ("no Redis URL in code".into(), Source::Default)
        }
    } else {
        let mut states: Vec<&str> = Vec::new();
        for f in &inp.redis {
            let s = if f.tls == "tls" {
                "TLS (rediss://)"
            } else if f.local {
                "a local server"
            } else if f.tls == "skip_verify" {
                find(
                    "redis_tls",
                    Severity::Info,
                    "declared: skip_verify=true, TLS without a certificate check (verify it is intended, e.g. a service mesh)",
                    "use rediss:// with certificate checks to require verified TLS",
                );
                "declared: TLS without a certificate check (skip_verify=true)"
            } else {
                find(
                    "redis_tls",
                    Severity::Info,
                    "declared: plaintext redis:// (verify it is intended, e.g. a service mesh)",
                    "use rediss:// to require verified TLS",
                );
                "declared: plaintext (redis://)"
            };
            if !states.contains(&s) {
                states.push(s);
            }
        }
        (
            format!("a URL in code: {}", states.join("; ")),
            Source::Code,
        )
    };
    control("redis_tls", "TLS to Redis", state, src);

    // Outbound HTTP. Strict mode (App.withOriginsOnly, v0.35.8) and the
    // public-only check are separate builders; the state names each one on.
    let (state, src): (String, Source) =
        if inp.has("withPublicEgress") || inp.has("withOriginsOnly") {
            let mut parts: Vec<&str> = Vec::new();
            if inp.has("withOriginsOnly") {
                parts.push("only Http.atOrigin requests (App.withOriginsOnly)");
            }
            if inp.has("withPublicEgress") {
                parts.push("public addresses only (App.withPublicEgress)");
            }
            (
                format!("{}; cloud metadata refused", parts.join("; ")),
                Source::Code,
            )
        } else if inp.named(&["SKY_HTTP_EGRESS"]) == Some(true) {
            (
                "set by SKY_HTTP_EGRESS (value not read); cloud metadata refused".into(),
                Source::Env,
            )
        } else {
            (
                "private addresses allowed; cloud metadata refused".into(),
                Source::Default,
            )
        };
    control("egress", "Outbound HTTP guard", state.clone(), src);
    match required("egress") {
        Some("origins") if !inp.has("withOriginsOnly") => find(
            "egress",
            Severity::High,
            "the policy requires every outbound request to be built with Http.atOrigin",
            "add `App.withOriginsOnly`",
        ),
        Some("public") if !inp.has("withPublicEgress") => find(
            "egress",
            Severity::High,
            "the policy requires outbound HTTP to public addresses only",
            "add `App.withPublicEgress`",
        ),
        _ => {}
    }

    // Telemetry redaction.
    let mut parts: Vec<String> = Vec::new();
    let mut src = Source::Default;
    match inp.builder("withTelemetryUrl").map(|b| b.arg.as_str()) {
        Some(a) if a.contains("UrlFull") => {
            src = Source::Code;
            parts.push("full URLs with the query".into());
            find(
                "telemetry",
                Severity::Low,
                "telemetry records full URLs, query strings included (withTelemetryUrl UrlFull)",
                "use UrlRedacted (the default), or UrlPath when paths hold no data",
            );
        }
        Some(a) if a.contains("UrlPath") => {
            src = Source::Code;
            parts.push("raw paths, no query".into());
        }
        _ => parts.push("route templates, no query".into()),
    }
    match inp.builder("withTelemetryClientIp").map(|b| b.arg.as_str()) {
        Some(a) if a.contains("IpFull") => {
            src = Source::Code;
            parts.push("full client IP".into());
            find(
                "telemetry",
                Severity::Low,
                "telemetry records the full client IP (withTelemetryClientIp IpFull)",
                "use IpAnonymised (the default)",
            );
        }
        _ => parts.push("anonymised client IP".into()),
    }
    if let Some(b) = inp.builder("withTelemetryQueryKeys") {
        src = Source::Code;
        parts.push(format!("query keys kept: {}", b.arg));
    }
    if inp.has("withTelemetryTrustRemoteSampling") {
        src = Source::Code;
        parts.push("an inbound traceparent decides sampling".into());
    }
    control("telemetry", "Telemetry redaction", parts.join("; "), src);

    // Error detail.
    let (state, src) = if !inp.web {
        na()
    } else if inp.has("withRpcErrorDetail") {
        find(
            "error_detail",
            Severity::Medium,
            "server errors are sent to clients in full (App.withRpcErrorDetail)",
            "remove `App.withRpcErrorDetail` before a production deploy",
        );
        ("full error text to clients".into(), Source::Code)
    } else {
        (
            "a short error to clients; the detail stays in the log".into(),
            Source::Default,
        )
    };
    control("error_detail", "Error detail sent to clients", state, src);

    // Trusted proxies.
    let (state, src) = if !inp.web {
        na()
    } else if let Some(b) = inp.builder("withTrustedProxies") {
        (format!("from code ({})", b.arg), Source::Code)
    } else if let Some(b) = inp.builder("withTrustedProxyHops") {
        (format!("{} hop(s) from code", b.arg), Source::Code)
    } else {
        ("none: X-Forwarded-For is ignored".into(), Source::Default)
    };
    control("trusted_proxies", "Trusted proxies", state, src);

    // Health probes.
    let (state, src) = if !inp.web {
        na()
    } else {
        (
            "/_sky/healthz (liveness) and /_sky/readyz (readiness) are served".into(),
            Source::Default,
        )
    };
    control("health", "Health probes", state, src);

    findings.sort_by(|a, b| a.severity.cmp(&b.severity).then(a.control.cmp(b.control)));
    r.findings = findings;
    r
}

// ── Output ──────────────────────────────────────────────────────────────────

pub fn render_text(r: &Report) -> String {
    let mut s = String::new();
    let w = r.controls.iter().map(|c| c.id.len()).max().unwrap_or(0);
    for c in &r.controls {
        s.push_str(&format!(
            "  {:w$}  {} [{}]\n",
            c.id,
            c.state,
            c.source.label()
        ));
    }
    if !r.findings.is_empty() {
        s.push('\n');
    }
    for f in &r.findings {
        s.push_str(&format!(
            "  {} ({}): {}. Fix: {}.\n",
            f.severity.label().to_ascii_uppercase(),
            f.control,
            f.message,
            f.fix
        ));
    }
    s
}

pub fn render_json(r: &Report) -> String {
    let v = json!({
        "version": 1,
        "envFile": r.env_file,
        "controls": r.controls.iter().map(|c| json!({
            "id": c.id, "title": c.title, "state": c.state, "source": c.source.label(),
        })).collect::<Vec<_>>(),
        "findings": r.findings.iter().map(|f| json!({
            "control": f.control, "severity": f.severity.label(),
            "message": f.message, "fix": f.fix,
        })).collect::<Vec<_>>(),
    });
    let mut s = serde_json::to_string_pretty(&v).unwrap_or_default();
    s.push('\n');
    s
}

pub fn render_md(r: &Report, app: &str) -> String {
    let esc = |s: &str| s.replace('|', "\\|");
    let mut s = format!("# Security posture: {app}\n\n");
    s.push_str(if r.env_file {
        "Read from the app's builders in code, `sky.toml`, and the names (never the values) of the deploy environment file.\n\n"
    } else {
        "Read from the app's builders in code and `sky.toml`. No deploy environment file was given, so the controls the environment sets are \"not known\".\n\n"
    });
    s.push_str("| Control | State | Source |\n|---|---|---|\n");
    for c in &r.controls {
        s.push_str(&format!(
            "| {} (`{}`) | {} | {} |\n",
            c.title,
            c.id,
            esc(&c.state),
            c.source.label()
        ));
    }
    s.push_str("\n## Findings\n\n");
    if r.findings.is_empty() {
        s.push_str("None.\n");
    } else {
        s.push_str("| Severity | Control | Finding | Fix |\n|---|---|---|---|\n");
        for f in &r.findings {
            s.push_str(&format!(
                "| {} | `{}` | {} | {} |\n",
                f.severity.label(),
                f.control,
                esc(&f.message),
                esc(&f.fix)
            ));
        }
    }
    s
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    let eq = format!("{flag}=");
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == flag {
            return it.next().cloned();
        } else if let Some(v) = a.strip_prefix(&eq) {
            return Some(v.to_string());
        }
    }
    None
}

fn app_name(root: &Path) -> String {
    let base = root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("app")
        .to_string();
    let n = project::sky_toml_project_key(root, "name", &base);
    if n.is_empty() {
        base
    } else {
        n
    }
}

/// `sky audit --posture`: exit 1 on a finding.
pub fn cmd_audit(
    root: &Path,
    env_file: Option<&str>,
    policy: Option<&crate::policy::Tables>,
) -> ExitCode {
    let require = match requirements(policy) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("sky audit --posture: --policy: {e}");
            return ExitCode::from(2);
        }
    };
    let inputs = match read_inputs(root, env_file) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("sky audit --posture: {e}");
            return ExitCode::from(2);
        }
    };
    let r = analyse(&inputs, &require);
    println!("sky audit --posture — {}", root.display());
    if let Some(p) = env_file {
        println!("  deploy environment: the names in {p} (values are not read)");
    }
    print!("{}", render_text(&r));
    println!();
    let blocking = r.findings.iter().filter(|f| f.severity.blocks()).count();
    let info = r.findings.len() - blocking;
    if blocking == 0 {
        if info == 0 {
            println!("✓ posture: {} control(s), no finding", r.controls.len());
        } else {
            println!(
                "✓ posture: {} control(s), {info} informational finding(s) (declared choices)",
                r.controls.len()
            );
        }
        ExitCode::SUCCESS
    } else {
        println!("✗ posture: {blocking} finding(s)");
        ExitCode::FAILURE
    }
}

/// `sky doc --evidence posture [--format md|json] [--env-file F] [--policy F]
/// [--out F]`: the report as a file, exit 0 whatever it finds.
pub fn cmd_doc(root: &Path, args: &[String], out: Option<&str>) -> ExitCode {
    let json = match flag_value(args, "--format").as_deref() {
        None | Some("md") => false,
        Some("json") => true,
        Some(other) => {
            eprintln!("sky doc --evidence posture --format {other}: use `md` (default) or `json`.");
            return ExitCode::from(2);
        }
    };
    let policy = match crate::policy::load(flag_value(args, "--policy").as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("sky doc --evidence posture: {e}");
            return ExitCode::from(2);
        }
    };
    let require = match requirements(policy.as_ref()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("sky doc --evidence posture: --policy: {e}");
            return ExitCode::from(2);
        }
    };
    let inputs = match read_inputs(root, flag_value(args, "--env-file").as_deref()) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("sky doc --evidence posture: {e}");
            return ExitCode::FAILURE;
        }
    };
    let r = analyse(&inputs, &require);
    let text = if json {
        render_json(&r)
    } else {
        render_md(&r, &app_name(root))
    };
    crate::evidence::emit("sky doc --evidence posture", &text, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The facts of a web app that applies `items`: a builder as its name
    /// and argument (`"withCsp Csp.off"`), a string literal as written (one
    /// word with `://`). Reading them from a program is tested in
    /// tests/posture_flow.rs.
    fn inputs(items: &[&str], env: Option<&str>) -> Inputs {
        let mut facts = project::posture_facts::ProgramFacts {
            web: true,
            ..Default::default()
        };
        for it in items {
            if it.contains("://") && !it.contains(' ') {
                facts.strings.push(it.to_string());
            } else {
                let (name, arg) = it.split_once(' ').unwrap_or((it, ""));
                facts.builders.push(project::posture_facts::BuilderUse {
                    name: name.into(),
                    module: "Std.App".into(),
                    arg: arg.into(),
                });
            }
        }
        let mut i = Inputs {
            prefix: "SKY".into(),
            ..Inputs::default()
        };
        add_facts(&facts, &mut i);
        i.env = env.map(env_names);
        i
    }

    fn report(items: &[&str], env: Option<&str>) -> Report {
        analyse(&inputs(items, env), &[])
    }

    fn state(r: &Report, id: &str) -> (String, Source) {
        let c = r
            .controls
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("no control {id}"));
        (c.state.clone(), c.source)
    }

    fn has_finding(r: &Report, id: &str) -> bool {
        r.findings.iter().any(|f| f.control == id)
    }

    /// A full production env file: every control the environment sets.
    const PROD_ENV: &str = "ENV=production\nSKY_CONSOLE_AUTH=token\nSKY_CONSOLE_TOKEN=x\nSKY_CONSOLE_TOTP_SECRET=z\nSKY_ADMIN_TOKEN=y\nSKY_LIVE_STORE=postgres\nDATABASE_URL=postgres://db/app?sslmode=verify-full\n";

    #[test]
    fn a_default_app_has_no_finding() {
        let r = report(&[], None);
        assert!(r.findings.is_empty(), "{:?}", r.findings);
        let r = report(&[], Some(PROD_ENV));
        assert!(r.findings.is_empty(), "{:?}", r.findings);
        assert_eq!(r.controls.len(), 18);
    }

    // One test per control: each flips the control and sees the report change.

    #[test]
    fn env_gate_flips() {
        assert_eq!(state(&report(&[], None), "env").1, Source::NotKnown);
        assert_eq!(
            state(&report(&[], Some("ENV=production\n")), "env").1,
            Source::Env
        );
        assert_eq!(
            state(&report(&[], Some("SKY_ENV=production\n")), "env").1,
            Source::Env
        );
        let r = report(&[], Some("PORT=8000\n"));
        assert!(has_finding(&r, "env"));
    }

    #[test]
    fn csp_flips() {
        assert_eq!(state(&report(&[], None), "csp").1, Source::Default);
        let r = report(&["withCsp Csp.off"], None);
        assert!(state(&r, "csp").0.starts_with("off"));
        assert!(has_finding(&r, "csp"));
        let r = report(
            &["withCsp (Csp.policy |> Csp.allowImages [ \"https://i.example\" ])"],
            None,
        );
        assert_eq!(state(&r, "csp").1, Source::Code);
        assert!(!has_finding(&r, "csp"));
    }

    #[test]
    fn hsts_flips() {
        assert_eq!(state(&report(&[], None), "hsts").1, Source::Default);
        let r = report(&["withHsts Hsts.off"], None);
        assert!(has_finding(&r, "hsts"));
    }

    #[test]
    fn frame_ancestors_and_cookies_flip() {
        assert_eq!(state(&report(&[], None), "cookies").1, Source::Default);
        let r = report(
            &["withFrameAncestors [ \"'self'\", \"https://portal.example\" ]"],
            None,
        );
        assert_eq!(state(&r, "frame_ancestors").1, Source::Code);
        assert!(state(&r, "cookies").0.contains("SameSite=None"));
        let r = report(&["withSessionTransport HeaderToken"], None);
        assert!(state(&r, "cookies").0.contains("X-Sky-Session"));
        assert!(state(&r, "csrf").0.contains("X-Sky-Session"));
    }

    #[test]
    fn csrf_flips() {
        assert_eq!(state(&report(&[], None), "csrf").1, Source::Default);
        let r = report(&["withCsrf False"], None);
        assert_eq!(state(&r, "csrf").0, "off");
        assert!(has_finding(&r, "csrf"));
    }

    #[test]
    fn console_auth_flips() {
        assert_eq!(
            state(&report(&[], None), "console_auth").1,
            Source::NotKnown
        );
        let r = report(&["withConsoleAuth admins"], None);
        assert_eq!(state(&r, "console_auth").1, Source::Code);
        let r = report(&[], Some("ENV=production\n"));
        assert!(state(&r, "console_auth").0.starts_with("not mounted"));
        let r = report(&[], Some("ENV=production\nSKY_CONSOLE_AUTH=token\n"));
        assert_eq!(state(&r, "console_auth").1, Source::Env);
        assert!(
            has_finding(&r, "console_auth"),
            "token mode without a token"
        );
    }

    /// A production console in token mode with no second factor is a
    /// finding that recommends OIDC or the TOTP secret (#412). The factor is
    /// optional at run time, so the posture report is where it is named.
    #[test]
    fn console_second_factor_flips() {
        let mfa = |r: &Report| {
            r.findings
                .iter()
                .any(|f| f.control == "console_auth" && f.message.contains("second factor"))
        };
        let token = "ENV=production\nSKY_CONSOLE_AUTH=token\nSKY_CONSOLE_TOKEN=x\n";
        let r = report(&[], Some(token));
        assert!(
            mfa(&r),
            "token mode with no second factor: {:?}",
            r.findings
        );
        let f = r
            .findings
            .iter()
            .find(|f| f.message.contains("second factor"))
            .unwrap();
        assert_eq!(f.severity, Severity::Low);
        assert!(f.fix.contains("SKY_CONSOLE_TOTP_SECRET") && f.fix.contains("oidc"));
        // The TOTP secret is the second factor.
        let r = report(&[], Some(&format!("{token}SKY_CONSOLE_TOTP_SECRET=z\n")));
        assert!(!mfa(&r), "{:?}", r.findings);
        // OIDC, in code or in the environment, is not token mode.
        let r = report(&["withConsoleOidc cfg"], Some(token));
        assert!(!mfa(&r), "{:?}", r.findings);
        let r = report(
            &[],
            Some(&format!(
                "{token}SKY_CONSOLE_OIDC_ISSUER=i\nSKY_CONSOLE_OIDC_CLIENT_ID=c\n"
            )),
        );
        assert!(!mfa(&r), "{:?}", r.findings);
        // `app` mode is the app's own sign-in.
        let r = report(&["withConsoleAuth admins"], Some(token));
        assert!(!mfa(&r), "{:?}", r.findings);
        // Not production, or no env file: nothing is known.
        let r = report(&[], Some("SKY_CONSOLE_AUTH=token\nSKY_CONSOLE_TOKEN=x\n"));
        assert!(!mfa(&r), "{:?}", r.findings);
        assert!(!mfa(&report(&[], None)));
    }

    #[test]
    fn metrics_token_flips() {
        assert_eq!(
            state(&report(&[], None), "metrics_token").1,
            Source::NotKnown
        );
        assert_eq!(
            state(&report(&[], Some("ENV=p\n")), "metrics_token").1,
            Source::Default
        );
        assert_eq!(
            state(
                &report(&[], Some("ENV=p\nSKY_ADMIN_TOKEN=t\n")),
                "metrics_token"
            )
            .1,
            Source::Env
        );
    }

    #[test]
    fn admission_flips() {
        assert_eq!(state(&report(&[], None), "admission").1, Source::Default);
        let r = report(&["withAdmission policy"], None);
        assert_eq!(state(&r, "admission").1, Source::Code);
        let r = report(&[], Some("ENV=p\nSKY_ADMISSION_RPC_LIMIT=64\n"));
        assert_eq!(state(&r, "admission").1, Source::Env);
    }

    #[test]
    fn request_limits_flip() {
        assert_eq!(
            state(&report(&[], None), "request_limits").1,
            Source::Default
        );
        let r = report(&["withMaxBody 2048"], None);
        assert!(state(&r, "request_limits").0.contains("withMaxBody 2048"));
    }

    #[test]
    fn session_store_flips() {
        assert!(state(&report(&[], None), "session_store")
            .0
            .starts_with("memory"));
        assert!(
            !has_finding(&report(&[], None), "session_store"),
            "no env file: no finding"
        );
        let r = report(&[], Some("ENV=p\n"));
        assert!(
            has_finding(&r, "session_store"),
            "a deploy env with no store"
        );
        let r = report(&["withSessions SharedWithDatabase"], None);
        assert!(state(&r, "session_store").0.starts_with("postgres: shared"));
        let r = report(&["withSessions Memory"], None);
        assert!(has_finding(&r, "session_store"));
        let r = report(&[], Some("ENV=p\nSKY_LIVE_STORE=redis\n"));
        assert_eq!(state(&r, "session_store").1, Source::Env);
    }

    #[test]
    fn database_tls_flips() {
        assert_eq!(state(&report(&[], None), "database_tls").1, Source::Default);
        let r = report(
            &["postgres://u:pw@db.example.com/app?sslmode=verify-full"],
            None,
        );
        assert!(state(&r, "database_tls").0.contains("verified"));
        assert!(!has_finding(&r, "database_tls"));
        // No sslmode: undeclared, and it may be unverified.
        let r = report(&["postgres://u:pw@db.example.com/app"], None);
        assert!(r
            .findings
            .iter()
            .any(|f| f.control == "database_tls" && f.severity == Severity::Medium));
        // An explicit weaker mode is a declared choice: informational, and it
        // does not fail the gate.
        for mode in ["disable", "allow", "prefer", "require"] {
            let url = format!("postgres://u:pw@db.example.com/app?sslmode={mode}");
            let r = report(&[url.as_str()], None);
            let f: Vec<_> = r
                .findings
                .iter()
                .filter(|f| f.control == "database_tls")
                .collect();
            assert_eq!(f.len(), 1, "{mode}");
            assert_eq!(f[0].severity, Severity::Info, "{mode}");
            assert!(!f[0].severity.blocks());
            assert!(f[0]
                .message
                .starts_with(&format!("declared: sslmode={mode} (verify it is intended")));
        }
        let r = report(
            &["postgres://u:pw@db.example.com/app?sslmode=verify-ca"],
            None,
        );
        assert!(!has_finding(&r, "database_tls"));
        let r = report(&["postgres://u:pw@localhost/app?sslmode=disable"], None);
        assert!(
            !has_finding(&r, "database_tls"),
            "a local server needs no TLS"
        );
        // The literal never reaches the report: it can hold a password.
        assert!(!render_text(&r).contains("pw@"));
        let r = report(&[], Some("ENV=p\nDATABASE_URL=x\n"));
        assert_eq!(state(&r, "database_tls").1, Source::Env);
    }

    #[test]
    fn redis_tls_flips() {
        assert_eq!(state(&report(&[], None), "redis_tls").1, Source::Default);
        let r = report(&["redis://cache.example.com:6379"], None);
        assert!(r.findings.iter().any(|f| f.control == "redis_tls"
            && f.severity == Severity::Info
            && f.message.starts_with("declared: plaintext")));
        let r = report(&["rediss://cache.example.com:6379?skip_verify=true"], None);
        assert!(r.findings.iter().any(|f| f.control == "redis_tls"
            && f.severity == Severity::Info
            && f.message.starts_with("declared: skip_verify=true")));
        let r = report(&["redis://localhost:6379"], None);
        assert!(!has_finding(&r, "redis_tls"));
        let r = report(&["rediss://cache.example.com:6379"], None);
        assert!(!has_finding(&r, "redis_tls"));
        assert!(state(&r, "redis_tls").0.contains("TLS"));
    }

    #[test]
    fn egress_flips() {
        assert_eq!(state(&report(&[], None), "egress").1, Source::Default);
        let r = report(&["withPublicEgress"], None);
        assert_eq!(state(&r, "egress").1, Source::Code);
        let r = report(&[], Some("SKY_HTTP_EGRESS=public\n"));
        assert_eq!(state(&r, "egress").1, Source::Env);
        // v0.35.8: strict mode is its own builder, named in the state.
        let r = report(&["withOriginsOnly"], None);
        assert_eq!(state(&r, "egress").1, Source::Code);
        assert!(state(&r, "egress").0.contains("App.withOriginsOnly"));
        let r = report(&["withOriginsOnly", "withPublicEgress"], None);
        assert!(state(&r, "egress").0.contains("App.withPublicEgress"));
    }

    #[test]
    fn egress_policy_origins_needs_the_builder() {
        let t = crate::policy::parse("[posture]\negress = \"origins\"\n").unwrap();
        let req = requirements(Some(&t)).unwrap();
        let r = analyse(&inputs(&["withPublicEgress"], None), &req);
        assert!(has_finding(&r, "egress"), "{:?}", r.findings);
        let r = analyse(&inputs(&["withOriginsOnly"], None), &req);
        assert!(!has_finding(&r, "egress"), "{:?}", r.findings);
    }

    #[test]
    fn telemetry_flips() {
        assert_eq!(state(&report(&[], None), "telemetry").1, Source::Default);
        let r = report(&["withTelemetryUrl Config.UrlFull"], None);
        assert!(has_finding(&r, "telemetry"));
        let r = report(&["withTelemetryClientIp Config.IpFull"], None);
        assert!(state(&r, "telemetry").0.contains("full client IP"));
        let r = report(&["withTelemetryQueryKeys [ \"page\" ]"], None);
        assert_eq!(state(&r, "telemetry").1, Source::Code);
    }

    #[test]
    fn error_detail_flips() {
        assert_eq!(state(&report(&[], None), "error_detail").1, Source::Default);
        let r = report(&["withRpcErrorDetail"], None);
        assert!(has_finding(&r, "error_detail"));
    }

    #[test]
    fn trusted_proxies_flip() {
        assert_eq!(
            state(&report(&[], None), "trusted_proxies").1,
            Source::Default
        );
        let r = report(&["withTrustedProxyHops 1"], None);
        assert_eq!(state(&r, "trusted_proxies").1, Source::Code);
    }

    #[test]
    fn health_flips_with_the_app_shape() {
        assert_eq!(state(&report(&[], None), "health").1, Source::Default);
        // A program that serves no HTTP (a CLI): no web facts.
        let i = Inputs {
            prefix: "SKY".into(),
            ..Inputs::default()
        };
        let r = analyse(&i, &[]);
        assert_eq!(state(&r, "health").1, Source::NotApplicable);
        assert_eq!(state(&r, "csp").1, Source::NotApplicable);
    }

    /// A policy can require a stricter state; an unknown key or value is an
    /// error.
    #[test]
    fn the_policy_requires_a_stricter_state() {
        let t = crate::policy::parse("[posture]\nconsole_auth = \"app\"\nsession_store = \"shared\"\negress = \"public\"\nadmission = \"bounded\"\n").unwrap();
        let req = requirements(Some(&t)).unwrap();
        let r = analyse(&inputs(&[], None), &req);
        for c in ["console_auth", "session_store", "egress", "admission"] {
            assert!(has_finding(&r, c), "{c}: {:?}", r.findings);
        }
        let ok = inputs(
            &[
                "withConsoleAuth admins",
                "withPublicEgress",
                "withAdmission p",
                "withSessions SharedWithDatabase",
            ],
            None,
        );
        assert!(
            analyse(&ok, &req).findings.is_empty(),
            "{:?}",
            analyse(&ok, &req).findings
        );
        let bad = crate::policy::parse("[posture]\nconsole_auth = \"open\"\n").unwrap();
        assert!(requirements(Some(&bad)).is_err());
        let bad = crate::policy::parse("[posture]\nconsole = \"app\"\n").unwrap();
        assert!(requirements(Some(&bad)).is_err());
    }

    /// No output contains an environment value: the planted values never
    /// appear in the text, JSON or Markdown report.
    #[test]
    fn no_output_contains_an_environment_value() {
        let planted = "ENV=planted-env-0xA1\nSKY_ADMIN_TOKEN=planted-token-0xB2\nexport DATABASE_URL=postgres://u:planted-pw-0xC3@db/app\nSKY_CONSOLE_AUTH=planted-mode-0xD4\n# SKY_LIVE_STORE=planted-comment-0xE5\n";
        let names = env_names(planted);
        assert_eq!(
            names.iter().cloned().collect::<Vec<_>>(),
            vec!["DATABASE_URL", "ENV", "SKY_ADMIN_TOKEN", "SKY_CONSOLE_AUTH"]
        );
        let r = report(&[], Some(planted));
        for out in [render_text(&r), render_json(&r), render_md(&r, "app")] {
            assert!(!out.contains("planted"), "{out}");
            assert!(!out.contains("0x"), "{out}");
        }
    }
}
