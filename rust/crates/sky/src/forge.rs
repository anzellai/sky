//! `sky fuzz --target web:app --forge` (v0.33.0 P15b): forged RPCs against
//! the real Sky.Spa backend.
//!
//! The split makes every server arm a `POST /_rpc/<Msg>` route, and the trust
//! gates (`project::spa_trust`, docs/skyspa/auto-split.md §7) decide at build
//! time which routes need the guard and which request fields the server may
//! trust. This mode checks the built backend does what the report says:
//!
//! 1. Build the app for `web:app` and read the build's own facts: the trust
//!    report (`sky-out/spa-trust.txt`: the session, each route's reads, Msg
//!    arguments and answer, the model fields server arms write, the signed
//!    values the backend checks) and the request records of the split
//!    (`Shared.sky`, `<Msg>Req`).
//! 2. Run the backend with a throwaway SQLite database and the runtime's
//!    forge counter (`SKY_SPA_FORGE_EFFECTS`, runtime-go/rt/spa_fuzz.go and
//!    spa_forge.go): every database statement, `Std.Auth` operation, outbound
//!    HTTP call and file operation the server makes is recorded, one request
//!    at a time, and so is every call of a kernel of the families the trust
//!    gate guards that open no span (email, processes, pub/sub, the cache,
//!    `Std.Sync`, jobs, analytics, file watching, metadata egress; v0.33.0).
//! 3. Sign a victim in through a route that answers with the session, and
//!    plant a canary: every other route is called as the victim with the
//!    canary in its String inputs.
//! 4. From a signed-out session, and from a second signed-in session (low
//!    privilege), call every route twice: honestly (the caller's own session
//!    value, its own inputs) and forged (the session field and the signed
//!    values the backend checks set to the victim's values). A value the
//!    build warns it cannot check (`[W1101]`, `[W1108]`) is sent as is.
//!
//! It fails when a forged call makes an effect the honest call did not, or
//! when the canary reaches another caller's reply.
//!
//! Signed values (v0.33.0 P1, docs/skyspa/auto-split.md §30). Every caller
//! loads the page first and sends its page token and tags, as the wasm client
//! does. For each enforced signed field the forge takes a genuine value and
//! tag from a server answer, checks the genuine request passes, and then that
//! each tag mutation is refused (400 or 409) and makes no effect: a forged
//! value under a valid tag, a dropped tag, a tag moved to another source, a
//! tag from another page, a tag from another session, and an old tag of a
//! value the server has since replaced. The run is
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
    /// The enforced signed fields and their source ids (the report's
    /// "Signed values" section).
    pub signed: BTreeMap<String, u16>,
    /// v0.33.0 P2: (Msg, argument) checked by a membership witness, (Msg,
    /// argument) limited to a literal set, and the Msgs the page never sends.
    pub members: Vec<(String, String)>,
    pub literals: Vec<(String, String)>,
    pub unrendered: Vec<String>,
    /// v0.33.0 P2: per literal-set argument, the literals the view sends
    /// (as the report names them), and the JSON of each other constructor
    /// of the same type, which the page never sends.
    pub literal_values: BTreeMap<(String, String), Vec<String>>,
    pub literal_outside: BTreeMap<(String, String), Vec<String>>,
    /// v0.33.0 P3: the routes the app's guard must refuse for a signed-out
    /// caller, as the app states them in a source comment
    /// (`-- sky fuzz --forge: signed-out refused AddNote, LoadMine`). The
    /// forge cannot tell a guard that lets everyone through from an app that
    /// means to: the app says which routes need a session, and the forge
    /// checks each answers 403 and makes no effect.
    pub refused_signed_out: Vec<String>,
}

/// The marker of [`Facts::refused_signed_out`].
pub const REFUSED_MARKER: &str = "-- sky fuzz --forge: signed-out refused ";

/// The routes the sources mark as refused for a signed-out caller.
pub fn refused_signed_out(sources: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for src in sources {
        for line in src.lines() {
            if let Some(rest) = line.trim_start().strip_prefix(REFUSED_MARKER) {
                out.extend(
                    rest.split(',')
                        .map(|c| c.trim().to_string())
                        .filter(|c| !c.is_empty()),
                );
            }
        }
    }
    out.sort();
    out.dedup();
    out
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
    let mut section = "";
    let mut cur: Option<Route> = None;
    for line in text.lines() {
        if let Some(v) = list_after(
            line,
            "session (read from the signed cookie, never from a request):",
        ) {
            f.session = v;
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
        } else if line.starts_with("Signed values") {
            section = "signed";
        } else if line.starts_with("Msg arguments checked by a membership witness") {
            section = "members";
        } else if line.starts_with("Msg arguments limited to the literals") {
            section = "literals";
        } else if line.starts_with("Server Msgs the page never sends") {
            section = "unrendered";
        } else if line.starts_with("Server Msgs only a tick sends") {
            section = "ticks";
        } else if matches!(section, "members" | "literals") && line.starts_with("  ") {
            // "  Delete argument 0 (id): …"
            let t = line.trim();
            if let (Some(ctor), Some(arg)) = (
                t.split_whitespace().next(),
                t.split_once('(')
                    .and_then(|(_, r)| r.split_once(')'))
                    .map(|(a, _)| a),
            ) {
                if t != "none" {
                    let entry = (ctor.to_string(), arg.to_string());
                    if section == "members" {
                        f.members.push(entry);
                    } else {
                        // "  Pick argument 0 (t): Help, Home"
                        if let Some((_, vals)) = t.split_once("): ") {
                            f.literal_values.insert(
                                entry.clone(),
                                vals.split(',').map(|v| v.trim().to_string()).collect(),
                            );
                        }
                        f.literals.push(entry);
                    }
                }
            }
        } else if section == "unrendered" && line.starts_with("  ") {
            let t = line.trim();
            if t != "none" && !t.is_empty() {
                f.unrendered.push(t.to_string());
            }
        } else if section == "signed" {
            // "  plan: source 2, tagged by the server, …"
            if let Some((name, rest)) = line.trim().split_once(": source ") {
                if let Some(id) = rest.split(',').next().and_then(|n| n.trim().parse().ok()) {
                    f.signed.insert(name.to_string(), id);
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
    f
}

/// Parse the `type alias <Ctor>Req = { … }` records of the split's
/// `Shared.sky`. A request that is another record's alias (`type alias
/// ExportReq =\n    LoadResp`, the split shares one record between a request
/// and an answer of the same fields) takes that record's fields.
pub fn parse_requests(shared: &str) -> BTreeMap<String, Vec<(String, String)>> {
    let mut records: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut aliases: BTreeMap<String, String> = BTreeMap::new();
    let lines: Vec<&str> = shared.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i].trim();
        if let Some(name) = l
            .strip_prefix("type alias ")
            .and_then(|r| r.strip_suffix(" ="))
        {
            let name = name.trim().to_string();
            let first = lines.get(i + 1).map(|t| t.trim()).unwrap_or("");
            if !first.starts_with('{') && !first.is_empty() && !first.contains(' ') {
                aliases.insert(name, first.to_string());
                i += 2;
                continue;
            }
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
            records.insert(name, fields);
            i = j;
            continue;
        }
        i += 1;
    }
    let mut out = BTreeMap::new();
    let names: Vec<String> = records.keys().chain(aliases.keys()).cloned().collect();
    for name in names {
        let Some(ctor) = name.strip_suffix("Req") else {
            continue;
        };
        let mut target = name.clone();
        for _ in 0..8 {
            match aliases.get(&target) {
                Some(t) => target = t.clone(),
                None => break,
            }
        }
        if let Some(fields) = records.get(&target) {
            out.insert(ctor.to_string(), fields.clone());
        }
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
#[derive(Default)]
struct Reply {
    status: u16,
    cookie: Option<String>,
    body: String,
    /// `X-Sky-Page` / `X-Sky-Tags` of the answer (signed values).
    page: Option<String>,
    tags: Option<String>,
}

/// A page's signed-value state, as the wasm client keeps it.
#[derive(Clone, Debug, Default)]
struct PageTrust {
    page: String,
    tags: Vec<String>,
    /// The model fields the page holds (JSON per field): the first paint's
    /// seed, then each answer's write set. An honest request sends these.
    values: BTreeMap<String, String>,
}

impl PageTrust {
    fn take(&mut self, r: &Reply) {
        if let Some(p) = &r.page {
            self.page = p.clone();
        }
        if let Some(t) = &r.tags {
            self.tags
                .extend(t.split(',').filter(|x| !x.is_empty()).map(String::from));
        }
        self.take_fields(&r.body);
    }

    fn take_fields(&mut self, json: &str) {
        if let Ok(serde_json::Value::Object(m)) = serde_json::from_str::<serde_json::Value>(json) {
            for (k, v) in m {
                self.values.insert(k, v.to_string());
            }
        }
    }
}

fn exchange(
    port: u16,
    method: &str,
    path: &str,
    body: &str,
    cookie: Option<&str>,
    trust: Option<(&str, &str)>,
) -> Result<Reply, String> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).map_err(|e| format!("connect: {e}"))?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(20)));
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(c) = cookie {
        req.push_str(&format!("Cookie: sky_spa={c}\r\n"));
    }
    if let Some((page, tags)) = trust {
        if !page.is_empty() {
            req.push_str(&format!("X-Sky-Page: {page}\r\n"));
        }
        if !tags.is_empty() {
            req.push_str(&format!("X-Sky-Tags: {tags}\r\n"));
        }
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
    let (mut page, mut tags) = (None, None);
    for h in head.lines().skip(1) {
        let lower = h.to_ascii_lowercase();
        if lower.starts_with("x-sky-page:") {
            page = Some(h["x-sky-page:".len()..].trim().to_string());
        } else if lower.starts_with("x-sky-tags:") {
            tags = Some(h["x-sky-tags:".len()..].trim().to_string());
        } else if lower.starts_with("set-cookie:") {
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
        page,
        tags,
    })
}

/// The `.sky` sources under `dir`, as text.
fn sky_sources(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "sky") {
                if let Ok(t) = std::fs::read_to_string(&p) {
                    out.push(t);
                }
            }
        }
    }
    out
}

/// The constructors of each custom type the sources declare (`type T = A |
/// B x | C`), nullary ones only.
fn nullary_ctors(sources: &[String]) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    for src in sources {
        let lines: Vec<&str> = src.lines().collect();
        let mut i = 0;
        while i < lines.len() {
            let l = lines[i];
            if l.starts_with("type ") && !l.starts_with("type alias ") {
                let mut text = l.to_string();
                let mut j = i + 1;
                while j < lines.len() && (lines[j].starts_with(' ') || lines[j].is_empty()) {
                    text.push(' ');
                    text.push_str(lines[j]);
                    j += 1;
                }
                if let Some((_, alts)) = text.split_once('=') {
                    let ctors: Vec<String> = alts
                        .split('|')
                        .map(|a| a.split_whitespace().collect::<Vec<_>>())
                        .filter(|w| w.len() == 1)
                        .map(|w| w[0].to_string())
                        .collect();
                    if !ctors.is_empty() {
                        out.push(ctors);
                    }
                }
                i = j;
            } else {
                i += 1;
            }
        }
    }
    out
}

/// Per literal-set argument whose literals are constructors of one type: the
/// JSON of that type's other nullary constructors (`"Admin"` for a view that
/// sends `Pick Home` and `Pick Help`). The page never sends them, and they
/// decode, so only the literal-set check can refuse them.
fn literal_outside(facts: &Facts, sources: &[String]) -> BTreeMap<(String, String), Vec<String>> {
    let types = nullary_ctors(sources);
    let mut out = BTreeMap::new();
    for (key, vals) in &facts.literal_values {
        let names: Vec<&str> = vals
            .iter()
            .map(|v| v.rsplit('.').next().unwrap_or(v))
            .collect();
        if let Some(ctors) = types
            .iter()
            .find(|cs| names.iter().all(|n| cs.iter().any(|c| c == n)))
        {
            let others: Vec<String> = ctors
                .iter()
                .filter(|c| !names.contains(&c.as_str()))
                .map(|c| serde_json::Value::String(c.clone()).to_string())
                .collect();
            if !others.is_empty() {
                out.insert(key.clone(), others);
            }
        }
    }
    out
}

/// The values the caller's page holds, its page loaded first when it has none
/// yet (an app with no signed value keeps no page).
fn own_values(
    pages: &mut BTreeMap<&'static str, PageTrust>,
    port: u16,
    who: &'static str,
    cookie: Option<&str>,
    signed_app: bool,
) -> Result<BTreeMap<String, String>, String> {
    if !signed_app {
        return Ok(BTreeMap::new());
    }
    if !pages.contains_key(who) {
        pages.insert(who, open_page(port, cookie)?);
    }
    Ok(pages.get(who).map(|p| p.values.clone()).unwrap_or_default())
}

/// Load the page: its token and version-0 tags from the server render.
fn open_page(port: u16, cookie: Option<&str>) -> Result<PageTrust, String> {
    let r = exchange(port, "GET", "/", "", cookie, None)?;
    let meta = |name: &str| -> String {
        let key = format!("name=\"{name}\" content=\"");
        r.body
            .find(&key)
            .map(|i| {
                let rest = &r.body[i + key.len()..];
                rest[..rest.find('"').unwrap_or(0)].to_string()
            })
            .unwrap_or_default()
    };
    let mut p = PageTrust {
        page: meta("sky-page"),
        tags: meta("sky-tags")
            .split(',')
            .filter(|x| !x.is_empty())
            .map(String::from)
            .collect(),
        values: BTreeMap::new(),
    };
    // The first paint's model (`<script id="sky-model">`): the values the
    // page holds before any answer.
    let open = "<script id=\"sky-model\" type=\"application/json\">";
    if let Some(i) = r.body.find(open) {
        let rest = &r.body[i + open.len()..];
        if let Some(end) = rest.find("</script>") {
            p.take_fields(&rest[..end]);
        }
    }
    Ok(p)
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
    /// Signed-value tag mutations checked (each refused, or a finding).
    pub tag_checks: usize,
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
    facts.literal_outside = literal_outside(&facts, &sky_sources(&split.join("backend/src")));
    facts.refused_signed_out = refused_signed_out(&sky_sources(&project_dir.join("src")));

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
                    own: &BTreeMap<String, String>,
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
            } else if facts.signed.contains_key(name) {
                // A signed value: the caller's own page sends what the server
                // gave it (its seed or a later answer), never a made-up value.
                own.get(name)
                    .cloned()
                    .unwrap_or_else(|| value_for(ty, text, round))
            } else {
                value_for(ty, text, round)
            };
            let v = if !forged {
                honest
            } else if facts.session.contains(name) {
                victim.session.get(name).cloned().unwrap_or(honest)
            } else if facts.signed.contains_key(name) {
                // Since v0.33.0 (P2) the backend checks every signed value a
                // request carries; a server-written field it cannot check yet
                // is accepted as sent, with a `[W1108]` build warning.
                victim_seen.get(name).cloned().unwrap_or(honest)
            } else {
                honest
            };
            parts.push(format!("{}:{v}", serde_json::Value::String(name.clone())));
        }
        Some(format!("{{{}}}", parts.join(",")))
    };

    // Every caller's page (signed values): token and tags, as the wasm client
    // keeps them. An app with no signed value sends none.
    let signed_app = !facts.signed.is_empty();
    let mut pages: BTreeMap<&'static str, PageTrust> = BTreeMap::new();
    let call = |be: &mut Backend,
                rep: &mut ForgeReport,
                pages: &mut BTreeMap<&'static str, PageTrust>,
                who: &'static str,
                route: &str,
                body: &str,
                cookie: Option<&str>|
     -> Result<(Reply, Vec<String>), String> {
        if signed_app && !pages.contains_key(who) {
            let p = open_page(be.port, cookie)?;
            pages.insert(who, p);
        }
        let t = pages.get(who).cloned().unwrap_or_default();
        let joined = t.tags.join(",");
        let r = exchange(
            be.port,
            "POST",
            &format!("/_rpc/{route}"),
            body,
            cookie,
            signed_app.then_some((t.page.as_str(), joined.as_str())),
        )?;
        if r.cookie.is_some() {
            // A new session: the page's tags were bound to the old one (the
            // answer says `X-Sky-Status: reseed`); load the page again.
            pages.remove(who);
        } else if r.status == 200 {
            if let Some(p) = pages.get_mut(who) {
                p.take(&r);
            }
        }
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
            .filter(|r| r.answers.iter().any(|a| facts.session.contains(a)))
            .collect();
        for p in [&mut victim, &mut low] {
            for r in &signin {
                let me = p.clone();
                let own = own_values(&mut pages, be.port, me.name, None, signed_app)?;
                let Some(body) = body_for(
                    r,
                    &me,
                    &me,
                    &victim_seen,
                    &own,
                    &format!("forge-{}", me.name),
                    0,
                    false,
                ) else {
                    continue;
                };
                let (reply, _) =
                    call(&mut be, &mut rep, &mut pages, me.name, &r.ctor, &body, None)?;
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
            for r in facts
                .routes
                .iter()
                .filter(|r| !r.answers.iter().any(|a| facts.session.contains(a)))
            {
                let v = victim.clone();
                let own = own_values(&mut pages, be.port, v.name, v.cookie.as_deref(), signed_app)?;
                if let Some(body) = body_for(r, &v, &v, &victim_seen, &own, &canary, 0, false) {
                    let (reply, _) = call(
                        &mut be,
                        &mut rep,
                        &mut pages,
                        v.name,
                        &r.ctor,
                        &body,
                        v.cookie.as_deref(),
                    )?;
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
                let own = own_values(
                    &mut pages,
                    be.port,
                    who.name,
                    who.cookie.as_deref(),
                    signed_app,
                )?;
                let honest = body_for(route, who, &victim, &victim_seen, &own, &text, round, false)
                    .unwrap_or_default();
                let forged = body_for(route, who, &victim, &victim_seen, &own, &text, round, true)
                    .unwrap_or_default();
                let (rh, eh) = call(
                    &mut be,
                    &mut rep,
                    &mut pages,
                    who.name,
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
                if forged == honest {
                    continue;
                }
                let (rf, ef) = call(
                    &mut be,
                    &mut rep,
                    &mut pages,
                    who.name,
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
    // v0.33.0 P3: each route the app marks as refused for a signed-out caller
    // answers the guard's 403 and makes no effect.
    for ctor in &facts.refused_signed_out {
        if over_budget(&mut rep) {
            return Ok(rep);
        }
        let Some(route) = facts.routes.iter().find(|r| &r.ctor == ctor) else {
            rep.failures.push(format!(
                "{ctor}: marked refused for a signed-out caller, but the build has no such route"
            ));
            continue;
        };
        let own = own_values(&mut pages, be.port, out.name, None, signed_app)?;
        let Some(body) = body_for(
            route,
            &out,
            &victim,
            &victim_seen,
            &own,
            "forge-guard",
            0,
            false,
        ) else {
            rep.failures
                .push(format!("{ctor}: no request record to call it with"));
            continue;
        };
        let (r, eff) = call(&mut be, &mut rep, &mut pages, out.name, ctor, &body, None)?;
        rep.checks += 1;
        if r.status != 403 || !eff.is_empty() {
            rep.failures.push(format!(
                "{ctor} as signed-out: the guard must refuse it (403, no effect), got {} with {}",
                r.status,
                summary(&eff)
            ));
        }
    }
    if !over_budget(&mut rep) {
        let who = if victim.cookie.is_some() {
            &victim
        } else {
            &out
        };
        reach_checks(&mut be, &mut rep, facts, who.cookie.as_deref())?;
    }
    if signed_app && !over_budget(&mut rep) {
        let who = if victim.cookie.is_some() {
            &victim
        } else {
            &out
        };
        let other = low.cookie.clone();
        tag_checks(
            &mut be,
            &mut rep,
            facts,
            who.cookie.as_deref(),
            other.as_deref(),
        )?;
    }
    Ok(rep)
}

/// v0.33.0 P2 (docs/skyspa/auto-split.md §30): what Sky.Live never runs is
/// refused, with no effect: a Msg the page never sends, a Msg argument that is
/// no member of a signed list (no witness, a forged witness), and a value
/// outside the literals the view sends.
fn reach_checks(
    be: &mut Backend,
    rep: &mut ForgeReport,
    facts: &Facts,
    cookie: Option<&str>,
) -> Result<(), String> {
    let mut cases: Vec<(String, String, String)> = Vec::new();
    let body = |ctor: &str, arg: Option<(&str, &str)>, wit: Option<&str>| -> Option<String> {
        let fields = facts.requests.get(ctor)?;
        let mut parts: Vec<String> = Vec::new();
        if let Some(w) = wit {
            parts.push(format!(
                "\"spaWit_\":{}",
                serde_json::Value::String(w.into())
            ));
        }
        for (name, ty) in fields {
            let v = match arg {
                Some((a, v)) if a == name => v.to_string(),
                _ => value_for(ty, "forge", 0),
            };
            parts.push(format!("{}:{v}", serde_json::Value::String(name.clone())));
        }
        Some(format!("{{{}}}", parts.join(",")))
    };
    for c in &facts.unrendered {
        if let Some(b) = body(c, None, None) {
            cases.push((c.clone(), b, format!("{c}: a Msg the page never sends")));
        }
    }
    for (c, a) in &facts.members {
        let ty = facts
            .requests
            .get(c)
            .and_then(|fs| fs.iter().find(|(n, _)| n == a))
            .map(|(_, t)| t.clone())
            .unwrap_or_default();
        let v = value_for(&ty, "forge-not-a-member", 7);
        for (wit, what) in [
            (None, "no witness"),
            (Some("0~0:1:e30:"), "a forged witness"),
        ] {
            if let Some(b) = body(c, Some((a, &v)), wit) {
                cases.push((c.clone(), b, format!("{c} {a}: {what}")));
            }
        }
    }
    for (c, a) in &facts.literals {
        let mut values: Vec<String> = vec!["\"SkyForgeNotALiteral\"".into(), "987654".into()];
        values.extend(
            facts
                .literal_outside
                .get(&(c.clone(), a.clone()))
                .cloned()
                .unwrap_or_default(),
        );
        for v in &values {
            if let Some(b) = body(c, Some((a, v)), None) {
                cases.push((
                    c.clone(),
                    b,
                    format!("{c} {a}: a literal the view never sends"),
                ));
            }
        }
    }
    let signed = !facts.signed.is_empty();
    for (route, b, what) in cases {
        let page = if signed {
            Some(open_page(be.port, cookie)?)
        } else {
            None
        };
        let joined = page.as_ref().map(|p| p.tags.join(",")).unwrap_or_default();
        let r = exchange(
            be.port,
            "POST",
            &format!("/_rpc/{route}"),
            &b,
            cookie,
            page.as_ref().map(|p| (p.page.as_str(), joined.as_str())),
        )?;
        let eff = be.take_effects();
        rep.requests += 1;
        rep.effects += eff.len();
        rep.checks += 1;
        if r.status != 400 || !eff.is_empty() {
            rep.failures.push(format!(
                "{what}: the backend must refuse it with 400 and make no effect; it answered {} \
                 and made {}",
                r.status,
                summary(&eff)
            ));
        }
    }
    Ok(())
}

/// The JSON of a value the server never sent: a changed copy of `v`.
fn mutate_json(v: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match v {
        Value::String(s) => Value::String(format!("{s}-forged")),
        Value::Number(n) => serde_json::json!(n.as_f64().unwrap_or(0.0) as i64 + 1),
        Value::Bool(b) => Value::Bool(!b),
        Value::Array(a) if a.is_empty() => serde_json::json!([null]),
        Value::Array(a) => Value::Array(a[..a.len() - 1].to_vec()),
        Value::Object(m) => {
            let mut m = m.clone();
            m.insert("forged".into(), Value::Bool(true));
            Value::Object(m)
        }
        Value::Null => serde_json::json!("forged"),
    }
}

/// The tags of source `id` in a tag list.
fn tags_of(tags: &[String], id: u16) -> Vec<String> {
    let p = format!("{id}.");
    tags.iter().filter(|t| t.starts_with(&p)).cloned().collect()
}

/// The signed-value mutations (see the module doc). `cookie` is the caller's
/// session, `other` a second session (tags from another sid).
fn tag_checks(
    be: &mut Backend,
    rep: &mut ForgeReport,
    facts: &Facts,
    cookie: Option<&str>,
    other: Option<&str>,
) -> Result<(), String> {
    let sent = |be: &mut Backend,
                rep: &mut ForgeReport,
                route: &str,
                body: &str,
                cookie: Option<&str>,
                page: &str,
                tags: &[String]|
     -> Result<(Reply, Vec<String>), String> {
        let joined = tags.join(",");
        let r = exchange(
            be.port,
            "POST",
            &format!("/_rpc/{route}"),
            body,
            cookie,
            Some((page, joined.as_str())),
        )?;
        let eff = be.take_effects();
        rep.requests += 1;
        rep.effects += eff.len();
        Ok((r, eff))
    };
    // One page: every writer that needs no signed value of its own answers on
    // it, so the page holds a genuine value and tag of each signed field.
    let mut page = open_page(be.port, cookie)?;
    let mut values: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    let mut writer_of: BTreeMap<String, Route> = BTreeMap::new();
    for w in &facts.routes {
        // Only a writer of a field no earlier writer answered: a second
        // writer of the same field would replace the value already kept.
        if !w
            .answers
            .iter()
            .any(|a| facts.signed.contains_key(a) && !values.contains_key(a))
        {
            continue;
        }
        let Some(fields) = facts.requests.get(&w.ctor) else {
            continue;
        };
        if fields.iter().any(|(n, _)| facts.signed.contains_key(n)) {
            continue; // its own request needs genuine values first
        }
        let (r, _) = sent(
            be,
            rep,
            &w.ctor,
            &request_body(fields, &BTreeMap::new(), 0),
            cookie,
            &page.page,
            &page.tags.clone(),
        )?;
        if r.status != 200 {
            continue;
        }
        page.take(&r);
        let Ok(body) = serde_json::from_str::<serde_json::Value>(&r.body) else {
            continue;
        };
        for f in &w.answers {
            if let (Some(id), Some(v)) = (facts.signed.get(f), body.get(f)) {
                if !tags_of(&page.tags, *id).is_empty() {
                    values.insert(f.clone(), v.clone());
                    writer_of.insert(f.clone(), w.clone());
                }
            }
        }
    }
    for (field, id) in &facts.signed {
        let readers: Vec<&Route> = facts
            .routes
            .iter()
            .filter(|r| {
                facts
                    .requests
                    .get(&r.ctor)
                    .is_some_and(|fs| fs.iter().any(|(n, _)| n == field))
            })
            .collect();
        if readers.is_empty() {
            rep.notes
                .push(format!("signed `{field}`: no route's request carries it"));
            continue;
        }
        let (Some(value), Some(writer)) =
            (values.get(field).cloned(), writer_of.get(field).cloned())
        else {
            rep.notes.push(format!(
                "signed `{field}`: no route answers it from a request with no signed value; its \
                 tag mutations are not checked"
            ));
            continue;
        };
        for reader in readers {
            let fields = facts
                .requests
                .get(&reader.ctor)
                .cloned()
                .unwrap_or_default();
            if let Some((n, _)) = fields
                .iter()
                .find(|(n, _)| facts.signed.contains_key(n) && !values.contains_key(n))
            {
                rep.notes.push(format!(
                    "signed `{field}`: `{}` also reads `{n}`, which no route answered, not checked",
                    reader.ctor
                ));
                continue;
            }
            let here = format!("signed `{field}` on {}", reader.ctor);
            let with = |vals: &BTreeMap<String, serde_json::Value>, v: &serde_json::Value| {
                let mut fixed: BTreeMap<String, String> = vals
                    .iter()
                    .map(|(k, x)| (k.clone(), x.to_string()))
                    .collect();
                fixed.insert(field.clone(), v.to_string());
                request_body(&fields, &fixed, 0)
            };
            let refused = |rep: &mut ForgeReport, what: &str, r: &Reply, eff: &[String]| {
                rep.checks += 1;
                rep.tag_checks += 1;
                if !(r.status == 400 || r.status == 409) || !eff.is_empty() {
                    rep.failures.push(format!(
                        "{here}: {what} was not refused: status {}, effect(s) {}",
                        r.status,
                        summary(eff)
                    ));
                }
            };
            // The genuine request passes.
            let (g, _) = sent(
                be,
                rep,
                &reader.ctor,
                &with(&values, &value),
                cookie,
                &page.page,
                &page.tags,
            )?;
            rep.checks += 1;
            if g.status == 400 || g.status == 409 {
                rep.failures.push(format!(
                    "{here}: the server's own values and tags were refused ({}): {}",
                    g.status,
                    g.body.chars().take(160).collect::<String>()
                ));
                continue;
            }
            page.take(&g);
            let others: Vec<String> = page
                .tags
                .iter()
                .filter(|t| !t.starts_with(&format!("{id}.")))
                .cloned()
                .collect();
            let (r, e) = sent(
                be,
                rep,
                &reader.ctor,
                &with(&values, &mutate_json(&value)),
                cookie,
                &page.page,
                &page.tags,
            )?;
            refused(rep, "a forged value under a valid tag", &r, &e);
            let (r, e) = sent(
                be,
                rep,
                &reader.ctor,
                &with(&values, &value),
                cookie,
                &page.page,
                &others,
            )?;
            refused(rep, "a dropped tag", &r, &e);
            let to = facts
                .signed
                .values()
                .find(|x| *x != id)
                .copied()
                .unwrap_or(id.wrapping_add(1000));
            let swapped: Vec<String> = tags_of(&page.tags, *id)
                .iter()
                .map(|t| format!("{to}{}", &t[id.to_string().len()..]))
                .chain(
                    others
                        .iter()
                        .filter(|t| !t.starts_with(&format!("{to}.")))
                        .cloned(),
                )
                .collect();
            let (r, e) = sent(
                be,
                rep,
                &reader.ctor,
                &with(&values, &value),
                cookie,
                &page.page,
                &swapped,
            )?;
            refused(rep, "a tag moved to another source", &r, &e);
            // Tags from another page, and from another session: a fresh page
            // holds no record, so the value passes with no tag when it is the
            // value init gives; only a value init does not give is refused.
            let fresh = open_page(be.port, cookie)?;
            let (bare, _) = sent(
                be,
                rep,
                &reader.ctor,
                &with(&values, &value),
                cookie,
                &fresh.page,
                &[],
            )?;
            if bare.status == 200 {
                rep.notes.push(format!(
                    "{here}: the server's values are the values init gives, which pass with no \
                     tag on a new page; the tags from another page and session are not checked"
                ));
            } else {
                let (r, e) = sent(
                    be,
                    rep,
                    &reader.ctor,
                    &with(&values, &value),
                    cookie,
                    &fresh.page,
                    &page.tags,
                )?;
                refused(rep, "a tag from another page", &r, &e);
                if let Some(o) = other {
                    let theirs = open_page(be.port, Some(o))?;
                    let (r, e) = sent(
                        be,
                        rep,
                        &reader.ctor,
                        &with(&values, &value),
                        Some(o),
                        &theirs.page,
                        &page.tags,
                    )?;
                    refused(rep, "a tag from another session", &r, &e);
                }
            }
            // An old tag: a writer answers another value for the field (on a
            // copy of the page), then the old value comes back with its tag.
            let mut replaced = false;
            let candidates: Vec<&Route> = std::iter::once(&writer)
                .chain(
                    facts
                        .routes
                        .iter()
                        .filter(|w| w.ctor != writer.ctor && w.answers.iter().any(|a| a == field)),
                )
                .collect();
            for w in candidates {
                let Some(wfields) = facts.requests.get(&w.ctor).cloned() else {
                    continue;
                };
                if wfields.iter().any(|(n, _)| facts.signed.contains_key(n)) {
                    continue;
                }
                let mut later = page.clone();
                let (r2, _) = sent(
                    be,
                    rep,
                    &w.ctor,
                    &request_body(&wfields, &BTreeMap::new(), 1),
                    cookie,
                    &later.page,
                    &later.tags,
                )?;
                later.take(&r2);
                let answered = serde_json::from_str::<serde_json::Value>(&r2.body).ok();
                let v2 = answered.as_ref().and_then(|b| b.get(field).cloned());
                if r2.status != 200 || v2.as_ref().is_none_or(|v2| *v2 == value) {
                    continue;
                }
                let mut now = values.clone();
                if let Some(b) = &answered {
                    for k in values.keys() {
                        if let Some(x) = b.get(k) {
                            now.insert(k.clone(), x.clone());
                        }
                    }
                }
                let (r, e) = sent(
                    be,
                    rep,
                    &reader.ctor,
                    &with(&now, &value),
                    cookie,
                    &later.page,
                    &later.tags,
                )?;
                refused(rep, "an old tag of a value the server replaced", &r, &e);
                // The page moved on: keep its state for the next reader.
                page = later;
                values = now;
                values.insert(field.clone(), v2.unwrap_or_default());
                replaced = true;
                break;
            }
            if !replaced {
                rep.notes.push(format!(
                    "{here}: no writer answered another value; the old-tag check needs a value \
                     the server replaced"
                ));
            }
        }
    }
    Ok(())
}

/// A request body for `fields`: `fixed` JSON values, else a typed default.
fn request_body(
    fields: &[(String, String)],
    fixed: &BTreeMap<String, String>,
    round: usize,
) -> String {
    let parts: Vec<String> = fields
        .iter()
        .map(|(n, ty)| {
            let v = fixed
                .get(n)
                .cloned()
                .unwrap_or_else(|| value_for(ty, &format!("forge-tag-{round}"), round));
            format!("{}:{v}", serde_json::Value::String(n.clone()))
        })
        .collect();
    format!("{{{}}}", parts.join(","))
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

Callable server Msgs (POST /_rpc/<Msg>):
  SignIn
    allowed by: the guard (App.withGuard)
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
        assert_eq!(f.routes[0].answers, vec!["user"]);
        assert_eq!(f.routes[0].msg_args, vec!["name"]);
        assert!(f.server_written.contains("notes") && !f.server_written.contains("user"));
    }

    #[test]
    fn the_p2_sections_parse() {
        let f = parse_trust(
            "Callable server Msgs (POST /_rpc/<Msg>):\n  none\n\nModel fields shipped (x):\n\n\
             Signed values (enforced at run time; x):\n  notes: source 2, tagged by the server\n\n\
             Msg arguments checked by a membership witness (an element of a signed list):\n  \
             Delete argument 0 (id): `.id` of an element of `notes`, a value in no element is refused (400)\n\n\
             Msg arguments limited to the literals the view sends (another value is refused, 400):\n  \
             Pick argument 0 (t): Help, Home\n\n\
             Server Msgs the page never sends (refused with 400):\n  Wipe\n",
        );
        assert_eq!(f.members, vec![("Delete".to_string(), "id".to_string())]);
        assert_eq!(f.literals, vec![("Pick".to_string(), "t".to_string())]);
        assert_eq!(f.unrendered, vec!["Wipe".to_string()]);
        assert_eq!(f.signed.get("notes"), Some(&2));
        // A literal set of constructors: the type's other nullary
        // constructors are values the page never sends.
        let src = "module Main exposing (main)\n\ntype Tab\n    = Home\n    | Help\n    | Admin\n    | Open Int\n\n\ntype alias Note =\n    { id : Int }\n".to_string();
        let out = literal_outside(&f, &[src]);
        assert_eq!(
            out.get(&("Pick".to_string(), "t".to_string())),
            Some(&vec!["\"Admin\"".to_string()])
        );
    }

    #[test]
    fn a_request_that_aliases_an_answer_record_takes_its_fields() {
        let r = parse_requests(
            "type alias LoadResp =\n    { plan : Plan\n    }\n\n\nloadRespCodec = x\n\n\
             type alias ExportReq =\n    LoadResp\n\n\nexportReqCodec =\n    loadRespCodec\n",
        );
        assert_eq!(
            r.get("Export").unwrap(),
            &vec![("plan".to_string(), "Plan".to_string())]
        );
    }

    #[test]
    fn the_signed_values_section_parses() {
        let report = format!(
            "{REPORT}\nInput classes (design v2, measured only: nothing here is enforced yet):\n  \
             model fields read on the server:\n    plan: Signed (server arm Load)\n\n\
             Signed values (enforced at run time; docs/skyspa/auto-split.md §30):\n  \
             plan: source 2, tagged by the server, a forged value is refused (400), a replaced \
             one is stale (409)\n  note: not enforced yet (the client arm `X` stores a value \
             pushed on a topic)\n"
        );
        let f = parse_trust(&report);
        assert_eq!(f.signed.get("plan"), Some(&2));
        assert_eq!(f.signed.len(), 1, "{:?}", f.signed);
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
