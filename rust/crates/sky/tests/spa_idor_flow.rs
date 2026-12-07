//! v0.33.0 P2 (docs/skyspa/auto-split.md §30): the attacks of the Sky.Spa
//! trust review, refused end to end by a real backend. The app
//! (`tests/fixtures/spa-idor`) is written as for Sky.Live: a session, a list
//! of the signed-in user's own notes with a Delete button each, a client
//! counter a server arm reads, a Msg nothing builds, and a Msg the view sends
//! with only some literals. It builds for `web:app` with no extra builder.
//!
//! * IDOR: `Delete 4242` (another user's note) is refused (400), with no
//!   witness, with the witness of an own note, and with a witness of a list
//!   the server never sent; `Delete 1` with its witness runs.
//! * Promotion: `Bump` runs on the server, so `count` is signed: a forged
//!   count sent to `Purge` is refused (400).
//! * `Wipe` (built nowhere) is refused (400).
//! * `Pick Admin` (the view sends only `Home` and `Help`) is refused (400).
//!
//! The witness is built here as the wasm client builds it
//! (runtime-go/rt/spa_witness.go): canonical JSON, RFC 6962 leaves, the audit
//! path, base64url.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

#[cfg(unix)]
#[path = "support/child_group.rs"]
mod child_group;
#[cfg(unix)]
use child_group::ChildGroup;

const SKY: &str = env!("CARGO_BIN_EXE_sky");

fn have_go() -> bool {
    Command::new("go")
        .arg("version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// The app (`tests/fixtures/spa-idor`).
fn main_sky() -> String {
    std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-idor/src/Main.sky"),
    )
    .expect("read the spa-idor fixture")
}

/// One HTTP answer.
#[derive(Debug, Default)]
struct Answer {
    status: u16,
    headers: BTreeMap<String, String>,
    body: String,
}

fn http(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Answer {
    let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let mut req =
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
    s.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    let _ = s.read_to_string(&mut raw);
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let mut hs = BTreeMap::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim().to_string();
            hs.entry(k)
                .and_modify(|e: &mut String| {
                    e.push('\n');
                    e.push_str(&v)
                })
                .or_insert(v);
        }
    }
    Answer {
        status,
        headers: hs,
        body: body.to_string(),
    }
}

fn meta(html: &str, name: &str) -> String {
    let key = format!("name=\"{name}\" content=\"");
    let Some(i) = html.find(&key) else {
        return String::new();
    };
    let rest = &html[i + key.len()..];
    rest[..rest.find('"').unwrap_or(0)].to_string()
}

/// A tab: its cookie, page token and tags, kept as the wasm client keeps
/// them (spa_trust_client.go).
#[derive(Clone, Debug, Default)]
struct Tab {
    cookie: String,
    page: String,
    tags: Vec<String>,
}

struct App {
    port: u16,
    wire: String,
}

impl App {
    fn open(&self, cookie: &str) -> Tab {
        let mut h = vec![];
        if !cookie.is_empty() {
            h.push(("Cookie", cookie));
        }
        let a = http(self.port, "GET", "/", &h, "");
        assert_eq!(a.status, 200, "the page must render: {a:?}");
        Tab {
            cookie: cookie.to_string(),
            page: meta(&a.body, "sky-page"),
            tags: meta(&a.body, "sky-tags")
                .split(',')
                .filter(|t| !t.is_empty())
                .map(String::from)
                .collect(),
        }
    }

    fn rpc_raw(&self, tab: &Tab, msg: &str, body: &str, page: &str, tags: &str) -> Answer {
        let mut h: Vec<(&str, &str)> = vec![
            ("Content-Type", "application/json"),
            ("X-Sky-Wire", &self.wire),
        ];
        if !page.is_empty() {
            h.push(("X-Sky-Page", page));
        }
        if !tags.is_empty() {
            h.push(("X-Sky-Tags", tags));
        }
        if !tab.cookie.is_empty() {
            h.push(("Cookie", &tab.cookie));
        }
        http(self.port, "POST", &format!("/_rpc/{msg}"), &h, body)
    }

    /// An honest call: the tab's own token and tags; a 200 answer updates them.
    fn rpc(&self, tab: &mut Tab, msg: &str, body: &str) -> Answer {
        let a = self.rpc_raw(tab, msg, body, &tab.page.clone(), &tab.tags.join(","));
        if a.status == 200 {
            if let Some(p) = a.headers.get("x-sky-page") {
                tab.page = p.clone();
            }
            if let Some(t) = a.headers.get("x-sky-tags") {
                tab.tags.extend(t.split(',').map(String::from));
            }
            if let Some(c) = a.headers.get("set-cookie") {
                for line in c.lines() {
                    if let Some(v) = line.strip_prefix("sky_spa=") {
                        let v = v.split(';').next().unwrap_or("");
                        tab.cookie = if v.is_empty() {
                            String::new()
                        } else {
                            format!("sky_spa={v}")
                        };
                    }
                }
            }
        }
        a
    }
}

fn project(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sky-idor-flow-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        format!("name = \"{tag}\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n[source]\nroot = \"src\"\n"),
    )
    .unwrap();
    std::fs::write(dir.join("src/Main.sky"), main_sky()).unwrap();
    dir
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn wait_up(port: u16) -> bool {
    for _ in 0..240 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    false
}

/// The request record fields of each route (`type alias <Msg>Req = { … }`
/// in the split's `Shared.sky`).
fn requests(shared: &str) -> BTreeMap<String, Vec<String>> {
    let mut records: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut aliases: BTreeMap<String, String> = BTreeMap::new();
    let lines: Vec<&str> = shared.lines().collect();
    for (i, l) in lines.iter().enumerate() {
        let Some(name) = l
            .trim()
            .strip_prefix("type alias ")
            .and_then(|r| r.strip_suffix(" ="))
        else {
            continue;
        };
        let first = lines.get(i + 1).map(|t| t.trim()).unwrap_or("");
        if !first.starts_with('{') {
            aliases.insert(name.to_string(), first.to_string());
            continue;
        }
        let mut fields = Vec::new();
        for t in &lines[i + 1..] {
            let t = t.trim();
            if t == "}" || t == "{}" || t.is_empty() {
                break;
            }
            let t = t.trim_start_matches(['{', ',']).trim();
            if let Some((n, _)) = t.split_once(" : ") {
                fields.push(n.trim().to_string());
            }
        }
        records.insert(name.to_string(), fields);
    }
    let mut out = BTreeMap::new();
    let names: Vec<String> = records.keys().chain(aliases.keys()).cloned().collect();
    for n in names {
        let Some(ctor) = n.strip_suffix("Req") else {
            continue;
        };
        let mut cur = n.clone();
        for _ in 0..8 {
            match aliases.get(&cur) {
                Some(next) => cur = next.clone(),
                None => break,
            }
        }
        if let Some(f) = records.get(&cur) {
            out.insert(ctor.to_string(), f.clone());
        }
    }
    out
}

fn canon(v: &serde_json::Value) -> String {
    // serde_json's map is sorted by key: the canonical form of
    // spa_tags.go (sorted keys, no spaces) for the ASCII values here.
    serde_json::to_string(v).unwrap()
}

fn sha(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = project::sha256::Sha256::new();
    for p in parts {
        h.update(p);
    }
    h.finish()
}

fn mth(leaves: &[[u8; 32]]) -> [u8; 32] {
    match leaves.len() {
        0 => sha(&[&[2u8]]),
        1 => leaves[0],
        n => {
            let mut k = 1;
            while k * 2 < n {
                k *= 2;
            }
            sha(&[&[1u8], &mth(&leaves[..k]), &mth(&leaves[k..])])
        }
    }
}

fn audit(m: usize, leaves: &[[u8; 32]]) -> Vec<[u8; 32]> {
    let n = leaves.len();
    if n <= 1 {
        return Vec::new();
    }
    let mut k = 1;
    while k * 2 < n {
        k *= 2;
    }
    if m < k {
        let mut p = audit(m, &leaves[..k]);
        p.push(mth(&leaves[k..]));
        p
    } else {
        let mut p = audit(m - k, &leaves[k..]);
        p.push(mth(&leaves[..k]));
        p
    }
}

fn b64(b: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..(c.len() + 1) {
            out.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

/// The witness that `id` is the `id` of an element of `list`.
fn witness(list: &serde_json::Value, id: i64) -> String {
    let elems: Vec<String> = list.as_array().unwrap().iter().map(canon).collect();
    let leaves: Vec<[u8; 32]> = elems.iter().map(|e| sha(&[&[0u8], e.as_bytes()])).collect();
    let m = list
        .as_array()
        .unwrap()
        .iter()
        .position(|e| e["id"].as_i64() == Some(id))
        .expect("an own id");
    let sibs: Vec<String> = audit(m, &leaves).iter().map(|s| b64(s)).collect();
    format!(
        "{m}:{}:{}:{}",
        elems.len(),
        b64(elems[m].as_bytes()),
        sibs.join(",")
    )
}

fn seed_model(html: &str) -> serde_json::Value {
    let key = "id=\"sky-model\"";
    let i = html.find(key).expect("a seed model");
    let rest = &html[i..];
    let s = rest.find('>').unwrap() + 1;
    let e = rest.find("</script>").unwrap();
    serde_json::from_str(&rest[s..e]).expect("seed JSON")
}

struct Driver<'a> {
    app: &'a App,
    tab: Tab,
    model: serde_json::Value,
    reqs: BTreeMap<String, Vec<String>>,
}

impl Driver<'_> {
    fn body(
        &self,
        msg: &str,
        args: &[(&str, serde_json::Value)],
        over: &[(&str, serde_json::Value)],
    ) -> String {
        let mut o = serde_json::Map::new();
        for f in self.reqs.get(msg).expect(msg) {
            let v = over
                .iter()
                .chain(args.iter())
                .find(|(k, _)| k == f)
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| {
                    self.model
                        .get(f)
                        .cloned()
                        .unwrap_or(serde_json::Value::Null)
                });
            o.insert(f.clone(), v);
        }
        serde_json::Value::Object(o).to_string()
    }

    fn send(&mut self, msg: &str, body: &str) -> Answer {
        let a = self.app.rpc(&mut self.tab, msg, body);
        if a.status == 200 {
            if let Ok(serde_json::Value::Object(w)) = serde_json::from_str(&a.body) {
                for (k, v) in w {
                    if let Some(m) = self.model.as_object_mut() {
                        if m.contains_key(&k) {
                            m.insert(k, v);
                        }
                    }
                }
            }
        }
        a
    }

    fn call(&mut self, msg: &str, args: &[(&str, serde_json::Value)]) -> Answer {
        let b = self.body(msg, args, &[]);
        self.send(msg, &b)
    }
}

/// The body with the witnesses first, as spa_witness.go writes it.
fn with_witness(body: &str, wit: &str) -> String {
    format!("{{\"spaWit_\":\"0~{wit}\",{}", &body[1..])
}

#[cfg(unix)]
#[test]
fn the_trust_review_attacks_are_refused_by_a_real_backend() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = project("idor");
    let out = Command::new(SKY)
        .args(["build", "--target", "web:app"])
        .arg(dir.join("src/Main.sky"))
        .current_dir(&dir)
        .output()
        .expect("sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let backend = dir.join(".skyapp/web-app/.split/backend");
    let bin = backend.join("sky-out/app");
    assert!(
        out.status.success() && bin.is_file(),
        "an app written for Sky.Live builds for web:app with no extra builder:\n{log}"
    );
    let report = std::fs::read_to_string(dir.join("sky-out/spa-trust.txt")).unwrap_or_default();
    for want in [
        "  Delete argument 0 (id): `.id` of an element of `notes`",
        "    Bump (promoted): runs on the server",
        "  Pick argument 0 (t): Help, Home\n",
        "Server Msgs the page never sends (refused with 400):\n  Wipe\n",
    ] {
        assert!(report.contains(want), "missing {want:?} in:\n{report}");
    }
    let gen = std::fs::read_to_string(backend.join("src/Main.sky")).unwrap();
    let wire = meta(&gen.replace("\\\"", "\""), "sky-wire");
    let shared = std::fs::read_to_string(backend.join("src/Shared.sky")).unwrap();
    let reqs = requests(&shared);

    let port = free_port();
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let log_path = dir.join("server.log");
    let logf = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&bin)
            .current_dir(&backend)
            .env("PORT", port.to_string())
            .env("ENV", "development")
            .env("SKY_DATA_DIR", &data)
            .env("SKY_CONSOLE_AUTH", "off")
            .stdout(logf.try_clone().unwrap())
            .stderr(logf),
    )
    .expect("spawn the backend");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert!(wait_up(port), "the backend never listened");
        let app = App { port, wire };
        let html = http(port, "GET", "/", &[], "").body;
        let mut d = Driver {
            app: &app,
            tab: app.open(""),
            model: seed_model(&html),
            reqs,
        };
        // Sign in; the new session loads the page again.
        let a = d.call("LogIn", &[]);
        assert_eq!(a.status, 200, "{a:?}");
        let cookie = d.tab.cookie.clone();
        assert!(
            !cookie.is_empty(),
            "the sign-in sets the session cookie: {a:?}"
        );
        d.tab = app.open(&cookie);
        let a = d.call("Load", &[]);
        assert_eq!(a.status, 200, "{a:?}");
        let notes = d.model["notes"].clone();
        assert_eq!(
            notes.as_array().map(|n| n.len()),
            Some(2),
            "own notes only: {notes}"
        );

        // IDOR.
        let honest = d.body("Delete", &[("id", 1.into())], &[]);
        let a = d.send("Delete", &with_witness(&honest, &witness(&notes, 1)));
        assert_eq!(
            a.status, 200,
            "an own note's id with its witness runs: {a:?}"
        );
        assert!(a.body.contains("deleted 1"), "{a:?}");
        let theirs = d.body("Delete", &[("id", 4242.into())], &[]);
        let a = d.send("Delete", &theirs);
        assert_eq!(a.status, 400, "another user's id with no witness: {a:?}");
        let a = d.send("Delete", &with_witness(&theirs, &witness(&notes, 1)));
        assert_eq!(
            a.status, 400,
            "another user's id under an own note's witness: {a:?}"
        );
        let fake = serde_json::json!([{ "id": 4242, "owner": "u2", "title": "theirs" }]);
        let a = d.send("Delete", &with_witness(&theirs, &witness(&fake, 4242)));
        assert_eq!(
            a.status, 400,
            "a witness of a list the server never sent: {a:?}"
        );
        assert!(!a.body.contains("deleted"), "{a:?}");

        // Promotion: Bump runs on the server; the count it answers is signed.
        for _ in 0..3 {
            let a = d.call("Bump", &[]);
            assert_eq!(a.status, 200, "{a:?}");
        }
        assert_eq!(d.model["count"], serde_json::json!(3), "{}", d.model);
        let b = d.body("Purge", &[], &[("count", 99.into())]);
        let a = d.send("Purge", &b);
        assert_eq!(a.status, 400, "a forged count is refused: {a:?}");
        let a = d.call("Purge", &[]);
        assert_eq!(a.status, 200, "{a:?}");
        assert!(a.body.contains("purged"), "{a:?}");

        // A Msg nothing builds.
        let a = d.call("Wipe", &[]);
        assert_eq!(a.status, 400, "{a:?}");
        assert!(!a.body.contains("wiped"), "{a:?}");

        // A literal the view never sends.
        let help = d.model["tab"].clone();
        let a = d.call("Pick", &[("t", help)]);
        assert_eq!(a.status, 200, "a literal the view sends: {a:?}");
        let admin = serde_json::from_str::<serde_json::Value>(
            &d.model["tab"]
                .to_string()
                .replace("Home", "Admin")
                .replace("Help", "Admin"),
        )
        .unwrap();
        let a = d.call("Pick", &[("t", admin)]);
        assert_eq!(a.status, 400, "a literal the view never sends: {a:?}");
        assert!(!a.body.contains("admin"), "{a:?}");
    }));
    child.kill();
    let log_text = std::fs::read_to_string(&log_path).unwrap_or_default();
    if let Err(e) = result {
        eprintln!("build log:\n{log}\nserver log:\n{log_text}");
        std::panic::resume_unwind(e);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
