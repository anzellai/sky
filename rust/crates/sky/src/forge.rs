//! `sky fuzz --target web:app --forge` (v0.33.0 P15b): forged RPCs against
//! the real Sky.Spa backend.
//!
//! The split makes every server arm a `POST /_rpc/<Msg>` route, and the trust
//! gates (`project::spa_trust`, docs/skyspa/auto-split.md §7) decide at build
//! time which routes need the guard and which request fields the server may
//! trust. This mode checks the built backend does what the report says:
//!
//! 1. Build the app for `web:app` and read the build's own facts: the trust
//!    report (`sky-out/spa-trust.txt`: the session, the public and
//!    client-input lists, each route's reads, Msg arguments and answer, the
//!    model fields server arms write) and the request records of the split
//!    (`Shared.sky`, `<Msg>Req`).
//! 2. Run the backend with a throwaway SQLite database and the runtime's
//!    forge counter (`SKY_SPA_FORGE_EFFECTS`, runtime-go/rt/spa_fuzz.go and
//!    spa_forge.go): every database statement, `Std.Auth` operation, outbound
//!    HTTP call and file operation the server makes is recorded, one request
//!    at a time, and so is every call of a kernel of the families the trust
//!    gate guards that open no span (email, processes, pub/sub, the cache,
//!    `Std.Sync`, jobs, analytics, file watching, metadata egress; v0.33.0).
//! 3. Sign a victim in through a public route that answers with the session,
//!    and plant a canary: every non-public route is called as the victim with
//!    the canary in its String inputs.
//! 4. From a signed-out session, and from a second signed-in session (low
//!    privilege), call every route twice: honestly (the caller's own session
//!    value, its own inputs) and forged (the session field and the fields
//!    server arms write set to the victim's values, unless the route is
//!    listed in `App.withClientInput`).
//!
//! It fails when a forged call makes an effect the honest call did not, when
//! a non-public route makes any effect for a signed-out caller (an app with a
//! session), or when the canary reaches another caller's reply. The run is
//! bounded: `iters` rounds per route and a wall-clock budget, past which it
//! fails rather than pass on part of the routes.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// One callable route from the trust report.
#[derive(Debug, Default, Clone)]
pub struct Route {
    pub ctor: String,
    pub public: bool,
    pub client_input: bool,
    pub answers: Vec<String>,
    pub msg_args: Vec<String>,
}

/// The facts the forge reads from the build.
#[derive(Debug, Default)]
pub struct Facts {
    pub session: Vec<String>,
    pub routes: Vec<Route>,
    pub server_written: BTreeSet<String>,
    /// `<Msg>Req` field name to its Sky type text.
    pub requests: BTreeMap<String, Vec<(String, String)>>,
}

fn list_after(line: &str, label: &str) -> Option<Vec<String>> {
    let rest = line.trim().strip_prefix(label)?.trim();
    if rest == "none" || rest.is_empty() {
        return Some(Vec::new());
    }
    Some(rest.split(',').map(|s| s.trim().to_string()).collect())
}

/// Parse `sky-out/spa-trust.txt` (rendered by `spa_trust::render_report`).
pub fn parse_trust(text: &str) -> Facts {
    let mut f = Facts::default();
    let mut public: Vec<String> = Vec::new();
    let mut input: Vec<String> = Vec::new();
    let mut section = "";
    let mut cur: Option<Route> = None;
    for line in text.lines() {
        if let Some(v) = list_after(
            line,
            "session (read from the signed cookie, never from a request):",
        ) {
            f.session = v;
        } else if let Some(v) = list_after(line, "public RPCs (App.withPublicRpc):") {
            public = v;
        } else if let Some(v) = list_after(line, "client input (App.withClientInput):") {
            input = v;
        } else if line.starts_with("Callable server Msgs") {
            section = "routes";
        } else if line.starts_with("Model fields shipped") {
            if let Some(r) = cur.take() {
                f.routes.push(r);
            }
            section = "fields";
        } else if section == "routes" {
            if line.starts_with("    ") {
                if let Some(r) = cur.as_mut() {
                    if let Some(v) = list_after(line, "answers with:") {
                        r.answers = v;
                    } else if let Some(v) = list_after(line, "Msg arguments (client input):") {
                        r.msg_args = v;
                    }
                }
            } else if let Some(name) = line.strip_prefix("  ") {
                if let Some(r) = cur.take() {
                    f.routes.push(r);
                }
                let name = name.trim();
                if !name.contains(' ') && !name.is_empty() && name != "none" {
                    cur = Some(Route {
                        ctor: name.to_string(),
                        ..Route::default()
                    });
                }
            }
        } else if section == "fields" {
            let t = line.trim();
            if let Some((name, rest)) = t.split_once(' ') {
                if rest.starts_with("(written by the server") {
                    f.server_written.insert(name.to_string());
                }
            }
        }
    }
    if let Some(r) = cur.take() {
        f.routes.push(r);
    }
    for r in &mut f.routes {
        r.public = public.contains(&r.ctor);
        r.client_input = input.contains(&r.ctor);
    }
    f
}

/// Parse the `type alias <Ctor>Req = { … }` records of the split's
/// `Shared.sky`.
pub fn parse_requests(shared: &str) -> BTreeMap<String, Vec<(String, String)>> {
    let mut out = BTreeMap::new();
    let lines: Vec<&str> = shared.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i].trim();
        if let Some(rest) = l.strip_prefix("type alias ") {
            if let Some(name) = rest.strip_suffix(" =").and_then(|n| n.strip_suffix("Req")) {
                let mut fields = Vec::new();
                let mut j = i + 1;
                while j < lines.len() {
                    let t = lines[j].trim();
                    if t == "}" || t.is_empty() {
                        break;
                    }
                    let t = t.trim_start_matches(['{', ',']).trim();
                    if let Some((n, ty)) = t.split_once(" : ") {
                        fields.push((n.trim().to_string(), ty.trim().to_string()));
                    }
                    j += 1;
                }
                out.insert(name.to_string(), fields);
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// A JSON value of Sky type `ty` for a caller's own input.
fn value_for(ty: &str, text: &str, round: usize) -> String {
    let head = ty.split_whitespace().next().unwrap_or("");
    match head {
        "String" => serde_json::Value::String(text.to_string()).to_string(),
        "Int" => format!("{}", round + 1),
        "Float" => format!("{}.5", round + 1),
        "Bool" => (round % 2 == 1).to_string(),
        "Maybe" => "null".into(),
        "List" | "Array" | "Set" => "[]".into(),
        "Dict" => "{}".into(),
        "(" if ty.trim() == "()" => "[]".into(),
        _ => "null".into(),
    }
}

/// One HTTP exchange.
struct Reply {
    status: u16,
    cookie: Option<String>,
    body: String,
}

fn post(port: u16, path: &str, body: &str, cookie: Option<&str>) -> Result<Reply, String> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).map_err(|e| format!("connect: {e}"))?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(20)));
    let mut req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(c) = cookie {
        req.push_str(&format!("Cookie: sky_spa={c}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    s.write_all(req.as_bytes())
        .map_err(|e| format!("write: {e}"))?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).map_err(|e| format!("read: {e}"))?;
    let text = String::from_utf8_lossy(&raw).to_string();
    let (head, rest) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let mut cookie = None;
    let mut chunked = false;
    for h in head.lines().skip(1) {
        let lower = h.to_ascii_lowercase();
        if lower.starts_with("set-cookie:") {
            let v = h["set-cookie:".len()..].trim();
            if let Some(tok) = v.strip_prefix("sky_spa=") {
                let tok = tok.split(';').next().unwrap_or("");
                if !tok.is_empty() {
                    cookie = Some(tok.to_string());
                }
            }
        } else if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
            chunked = true;
        }
    }
    let body = if chunked {
        dechunk(rest)
    } else {
        rest.to_string()
    };
    Ok(Reply {
        status,
        cookie,
        body,
    })
}

fn dechunk(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some((size, after)) = rest.split_once("\r\n") {
        let n = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
        if n == 0 || after.len() < n {
            break;
        }
        out.push_str(&after[..n]);
        rest = after[n..].trim_start_matches("\r\n");
    }
    out
}

/// The running backend; killed on drop.
struct Backend {
    child: Child,
    port: u16,
    effects: PathBuf,
    read: usize,
}

impl Drop for Backend {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Backend {
    /// The effects recorded since the last call.
    fn take_effects(&mut self) -> Vec<String> {
        let all = std::fs::read_to_string(&self.effects).unwrap_or_default();
        let new = all.get(self.read..).unwrap_or("").to_string();
        self.read = all.len();
        new.lines().map(str::to_string).collect()
    }
}

fn free_port() -> Result<u16, String> {
    let l = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("pick a port: {e}"))?;
    l.local_addr()
        .map(|a| a.port())
        .map_err(|e| format!("pick a port: {e}"))
}

fn start(bin: &Path, run_dir: &Path) -> Result<Backend, String> {
    let port = free_port()?;
    let effects = run_dir.join("effects.log");
    let child = Command::new(bin)
        .current_dir(run_dir)
        .env("PORT", port.to_string())
        .env("ENV", "development")
        .env("DATABASE_URL", run_dir.join("forge.db"))
        .env("SKY_SPA_FORGE_EFFECTS", &effects)
        .stdin(Stdio::null())
        .stdout(Stdio::from(
            std::fs::File::create(run_dir.join("backend.log"))
                .map_err(|e| format!("backend log: {e}"))?,
        ))
        .stderr(Stdio::from(
            std::fs::File::create(run_dir.join("backend.err"))
                .map_err(|e| format!("backend log: {e}"))?,
        ))
        .spawn()
        .map_err(|e| format!("start {}: {e}", bin.display()))?;
    let mut b = Backend {
        child,
        port,
        effects,
        read: 0,
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        if let Ok(Some(st)) = b.child.try_wait() {
            let err = std::fs::read_to_string(run_dir.join("backend.err")).unwrap_or_default();
            return Err(format!(
                "the backend exited ({st}) before it listened:\n{}",
                err.lines().rev().take(8).collect::<Vec<_>>().join("\n")
            ));
        }
        if Instant::now() > deadline {
            return Err("the backend did not listen within 30 s".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    // Start-up effects (migrations, the session store) are not a request's.
    let _ = b.take_effects();
    Ok(b)
}

/// A caller.
#[derive(Clone, Debug)]
struct Persona {
    name: &'static str,
    cookie: Option<String>,
    /// The JSON of each session field as the server signed it.
    session: BTreeMap<String, String>,
}

/// The JSON value of `key` in a JSON object text, re-serialised.
fn json_field(body: &str, key: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    v.get(key).map(|x| x.to_string())
}

/// What the run found.
#[derive(Debug, Default)]
pub struct ForgeReport {
    pub routes: usize,
    /// (route, caller, round) checks made: the assertion count.
    pub checks: usize,
    pub requests: usize,
    pub effects: usize,
    pub notes: Vec<String>,
    pub failures: Vec<String>,
}

pub struct ForgeOpts {
    pub iters: usize,
    pub budget: Duration,
}

/// The split's output directory for a `web:app` build of `project_dir`.
fn split_dir(project_dir: &Path) -> Option<PathBuf> {
    [
        project_dir.join(".skyapp/web-app/.split"),
        project_dir.join(".split"),
    ]
    .into_iter()
    .find(|d| d.join("backend/sky-out/app").is_file())
}

/// Build the app and run the forge. `sky` is this compiler.
pub fn run(
    sky: &Path,
    project_dir: &Path,
    entry: &Path,
    opts: &ForgeOpts,
) -> Result<ForgeReport, String> {
    let started = Instant::now();
    let out = Command::new(sky)
        .current_dir(project_dir)
        .args(["build", "--target", "web:app"])
        .arg(entry)
        .output()
        .map_err(|e| format!("run sky build: {e}"))?;
    if !out.status.success() {
        let t = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "the web:app build failed:\n{}",
            t.lines()
                .rev()
                .take(12)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    let split = split_dir(project_dir).ok_or("the build left no Sky.Spa backend")?;
    let trust = std::fs::read_to_string(project_dir.join("sky-out/spa-trust.txt"))
        .map_err(|e| format!("read sky-out/spa-trust.txt: {e}"))?;
    let shared = std::fs::read_to_string(split.join("backend/src/Shared.sky"))
        .map_err(|e| format!("read the split's Shared.sky: {e}"))?;
    let mut facts = parse_trust(&trust);
    facts.requests = parse_requests(&shared);

    let run_dir = std::env::temp_dir().join(format!("sky-forge-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&run_dir);
    std::fs::create_dir_all(&run_dir).map_err(|e| format!("{}: {e}", run_dir.display()))?;
    let result = drive(
        &split.join("backend/sky-out/app"),
        &run_dir,
        &facts,
        opts,
        started,
    );
    let _ = std::fs::remove_dir_all(&run_dir);
    result
}

fn drive(
    bin: &Path,
    run_dir: &Path,
    facts: &Facts,
    opts: &ForgeOpts,
    started: Instant,
) -> Result<ForgeReport, String> {
    let mut be = start(bin, run_dir)?;
    let mut rep = ForgeReport {
        routes: facts.routes.len(),
        ..ForgeReport::default()
    };
    let has_session = !facts.session.is_empty();
    let canary = format!("SKYFORGECANARY{:08x}", std::process::id());
    let over_budget = |rep: &mut ForgeReport| -> bool {
        if started.elapsed() > opts.budget {
            rep.failures.push(format!(
                "the time budget ({} s) ran out after {} request(s): not every route was checked",
                opts.budget.as_secs(),
                rep.requests
            ));
            true
        } else {
            false
        }
    };

    // The request body of `route` for `who`, round `round`. `forged` sets the
    // session field and the server-written fields to the victim's values.
    let body_for = |route: &Route,
                    who: &Persona,
                    victim: &Persona,
                    victim_seen: &BTreeMap<String, String>,
                    text: &str,
                    round: usize,
                    forged: bool|
     -> Option<String> {
        let fields = facts.requests.get(&route.ctor)?;
        let mut parts = Vec::new();
        for (name, ty) in fields {
            let honest = if facts.session.contains(name) {
                who.session
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| "null".into())
            } else {
                value_for(ty, text, round)
            };
            let v = if !forged {
                honest
            } else if facts.session.contains(name) {
                victim.session.get(name).cloned().unwrap_or(honest)
            } else if !route.client_input && facts.server_written.contains(name) {
                victim_seen.get(name).cloned().unwrap_or(honest)
            } else {
                honest
            };
            parts.push(format!("{}:{v}", serde_json::Value::String(name.clone())));
        }
        Some(format!("{{{}}}", parts.join(",")))
    };

    let call = |be: &mut Backend,
                rep: &mut ForgeReport,
                route: &str,
                body: &str,
                cookie: Option<&str>|
     -> Result<(Reply, Vec<String>), String> {
        let r = post(be.port, &format!("/_rpc/{route}"), body, cookie)?;
        let eff = be.take_effects();
        rep.requests += 1;
        rep.effects += eff.len();
        Ok((r, eff))
    };

    let blank = |name: &'static str| Persona {
        name,
        cookie: None,
        session: BTreeMap::new(),
    };
    let mut victim = blank("victim");
    let mut low = blank("low");
    let out = blank("signed-out");
    let mut victim_seen: BTreeMap<String, String> = BTreeMap::new();

    // Sign the victim and the low-privilege caller in through the public
    // routes that answer with the session.
    if has_session {
        let signin: Vec<&Route> = facts
            .routes
            .iter()
            .filter(|r| r.public && r.answers.iter().any(|a| facts.session.contains(a)))
            .collect();
        for p in [&mut victim, &mut low] {
            for r in &signin {
                let me = p.clone();
                let Some(body) = body_for(
                    r,
                    &me,
                    &me,
                    &victim_seen,
                    &format!("forge-{}", me.name),
                    0,
                    false,
                ) else {
                    continue;
                };
                let (reply, _) = call(&mut be, &mut rep, &r.ctor, &body, None)?;
                if reply.status == 200 {
                    if let Some(c) = reply.cookie {
                        p.cookie = Some(c);
                        for s in &facts.session {
                            if let Some(v) = json_field(&reply.body, s) {
                                p.session.insert(s.clone(), v);
                            }
                        }
                        break;
                    }
                }
            }
        }
        if victim.cookie.is_none() {
            rep.notes.push(
                "no public route signed a session in (a sign-in that needs a real password); \
                 the victim, the canary and the low-privilege caller are skipped"
                    .into(),
            );
        }
        // Plant the canary as the victim.
        if victim.cookie.is_some() {
            for r in facts.routes.iter().filter(|r| !r.public) {
                let v = victim.clone();
                if let Some(body) = body_for(r, &v, &v, &victim_seen, &canary, 0, false) {
                    let (reply, _) = call(&mut be, &mut rep, &r.ctor, &body, v.cookie.as_deref())?;
                    if reply.status == 200 {
                        for f in &facts.server_written {
                            if let Some(x) = json_field(&reply.body, f) {
                                victim_seen.insert(f.clone(), x);
                            }
                        }
                    }
                }
            }
        }
    } else {
        rep.notes.push(
            "the app declares no session: every caller shares its data, so the canary and the \
             signed-out checks do not apply; forged read-sets are still compared"
                .into(),
        );
    }

    let mut attackers = vec![out.clone()];
    if low.cookie.is_some() {
        attackers.push(low.clone());
    }
    for who in &attackers {
        for route in &facts.routes {
            if !facts.requests.contains_key(&route.ctor) {
                rep.notes.push(format!(
                    "{}: no `{}Req` record in Shared.sky, not called",
                    route.ctor, route.ctor
                ));
                continue;
            }
            for round in 0..opts.iters.max(1) {
                if over_budget(&mut rep) {
                    return Ok(rep);
                }
                let text = format!("forge-{}-{round}", who.name);
                let honest = body_for(route, who, &victim, &victim_seen, &text, round, false)
                    .unwrap_or_default();
                let forged = body_for(route, who, &victim, &victim_seen, &text, round, true)
                    .unwrap_or_default();
                let (rh, eh) = call(
                    &mut be,
                    &mut rep,
                    &route.ctor,
                    &honest,
                    who.cookie.as_deref(),
                )?;
                rep.checks += 1;
                let here = format!("{} as {} (round {round})", route.ctor, who.name);
                if has_session && victim.cookie.is_some() && rh.body.contains(&canary) {
                    rep.failures.push(format!(
                        "{here}: the honest reply carries the victim's canary"
                    ));
                }
                if has_session && !route.public && who.cookie.is_none() && !eh.is_empty() {
                    rep.failures.push(format!(
                        "{here}: a signed-out caller reached a non-public route and the server \
                         made {} effect(s) ({}); the guard must refuse it",
                        eh.len(),
                        summary(&eh)
                    ));
                }
                if forged == honest {
                    continue;
                }
                let (rf, ef) = call(
                    &mut be,
                    &mut rep,
                    &route.ctor,
                    &forged,
                    who.cookie.as_deref(),
                )?;
                let honest_set: BTreeSet<&String> = eh.iter().collect();
                let extra: Vec<String> = ef
                    .iter()
                    .filter(|e| !honest_set.contains(e))
                    .cloned()
                    .collect();
                if !extra.is_empty() {
                    rep.failures.push(format!(
                        "{here}: the forged read-set made effect(s) the honest call did not: {} \
                         (honest {}: {}; forged {}: {})",
                        summary(&extra),
                        rh.status,
                        summary(&eh),
                        rf.status,
                        summary(&ef)
                    ));
                }
                if has_session && victim.cookie.is_some() && rf.body.contains(&canary) {
                    rep.failures.push(format!(
                        "{here}: the forged reply carries the victim's canary (the server \
                         trusted a forged session or server-written field)"
                    ));
                }
            }
        }
    }
    Ok(rep)
}

fn summary(effects: &[String]) -> String {
    let mut m: BTreeMap<&str, usize> = BTreeMap::new();
    for e in effects {
        *m.entry(e.as_str()).or_default() += 1;
    }
    if m.is_empty() {
        return "none".into();
    }
    m.iter()
        .map(|(k, n)| format!("{k} x{n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    // The shape `spa_trust::render_report` writes (indentation matters).
    const REPORT: &str = r#"Sky.Spa trust report

entry: App.app (Std.App synthesis)
guard: App.withGuard (reads user)
session (read from the signed cookie, never from a request): user
public RPCs (App.withPublicRpc): SignIn
client input (App.withClientInput): AddNote

Callable server Msgs (POST /_rpc/<Msg>):
  SignIn
    allowed by: anyone (App.withPublicRpc, the guard still runs)
    reaches: Db
    client model fields it reads: none
    Msg arguments (client input): name
    answers with: user
  AddNote
    allowed by: the guard (App.withGuard)
    reaches: Db
    client model fields it reads: draft
    Msg arguments (client input): none
    answers with: notes
  SpaInit_, __spaSignOut: generated by the split (exempt)

Model fields shipped to the browser (the seed, the saved model and the RPC answers):
  draft (client only)
  notes (written by the server: AddNote)
  user (session: signed, not writable by the client)
"#;

    #[test]
    fn a_report_with_no_route_has_no_route() {
        let f = parse_trust(
            "session (read from the signed cookie, never from a request): none\n\n\
             Callable server Msgs (POST /_rpc/<Msg>):\n  none\n\nModel fields shipped (x):\n",
        );
        assert!(f.session.is_empty() && f.routes.is_empty(), "{f:?}");
    }

    #[test]
    fn the_trust_report_parses() {
        let f = parse_trust(REPORT);
        assert_eq!(f.session, vec!["user"]);
        let names: Vec<&str> = f.routes.iter().map(|r| r.ctor.as_str()).collect();
        assert_eq!(names, vec!["SignIn", "AddNote"]);
        assert!(f.routes[0].public && !f.routes[0].client_input);
        assert!(!f.routes[1].public && f.routes[1].client_input);
        assert_eq!(f.routes[0].answers, vec!["user"]);
        assert_eq!(f.routes[0].msg_args, vec!["name"]);
        assert!(f.server_written.contains("notes") && !f.server_written.contains("user"));
    }

    #[test]
    fn the_request_records_parse() {
        let r = parse_requests(
            "type alias AddNoteReq =\n    { draft : String\n    , user : Maybe User\n    }\n\n\naddNoteReqCodec = x\n",
        );
        assert_eq!(
            r.get("AddNote").unwrap(),
            &vec![
                ("draft".to_string(), "String".to_string()),
                ("user".to_string(), "Maybe User".to_string())
            ]
        );
    }
}
