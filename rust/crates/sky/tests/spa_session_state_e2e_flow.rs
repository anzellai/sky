//! #374 P6: `Std.Session` end to end, on a real backend.
//!
//! The fixture `tests/fixtures/spa-session-state-e2e` is one source that runs
//! as a Sky.Spa app (the split backend, `sky spa-split` + `sky build`) and as a
//! Sky.Live app (`sky build --target web`). Its basket is server session
//! state; its model holds only a count and a note.
//!
//! * `the_state_is_per_cookie_and_never_on_the_wire` (Sky.Spa, SQLite store):
//!   each cookie has its own state and another visitor sees the fresh value; a
//!   response that mints the cookie is `Cache-Control: private, no-store`; the
//!   minted token carries only `sid`, `iat` and `exp`; a retried RPC with the
//!   same `rid` is answered from the dedupe cache and does not apply the update
//!   twice; a value over the size limit is `TooLarge` and writes nothing. A
//!   canary item is then searched for in every answer: RPC answers, error
//!   answers, a refused body, the SSR page and its seed, `/_sky/sub`, the 404
//!   page and the decoded `sky_spa` token. The forge effect counter
//!   (`SKY_SPA_FORGE_EFFECTS`) proves which requests read or wrote the store.
//! * `two_backends_on_one_sqlite_store_share_the_state`: a write on one backend
//!   is read and updated on the other (PostgreSQL and Redis replicas are
//!   proven on two store instances in runtime-go/rt/session_state_p6_test.go).
//! * `sky_live_gives_the_same_trace`: the same source on Sky.Live, driven
//!   through `/_sky/event`, gives the same trace of values as the Spa test.
//!
//! The browser leg (localStorage and sessionStorage never hold the canary) is
//! `scripts/session-state-browser-e2e.sh`.

#![cfg(unix)]

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

#[path = "support/child_group.rs"]
mod child_group;
use child_group::ChildGroup;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const SKY: &str = env!("CARGO_BIN_EXE_sky");
const CANARY: &str = "SKYSTATECANARY5e1d";

fn have_go() -> bool {
    Command::new("go")
        .arg("version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// A directory under TMPDIR that is removed when the guard drops, also when
/// the test fails (an assert unwinds through it). Declare it before the
/// servers that write into it, so they stop first.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

fn scratch_path(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "sky-374e2e-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn scratch(tag: &str) -> Scratch {
    Scratch(scratch_path(tag))
}

fn copy_fixture(to: &Path) {
    let from =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-session-state-e2e");
    std::fs::create_dir_all(to.join("src")).unwrap();
    std::fs::copy(from.join("sky.toml"), to.join("sky.toml")).unwrap();
    std::fs::copy(from.join("src/Main.sky"), to.join("src/Main.sky")).unwrap();
}

/// Run `sky` to completion within a bound.
fn sky(dir: &Path, args: &[&str]) -> (bool, String) {
    let out_path = dir.join(".sky-cmd.out");
    let mut child = ChildGroup::spawn(
        Command::new(SKY)
            .args(args)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&out_path).unwrap())
            .stderr(std::fs::File::create(dir.join(".sky-cmd.err")).unwrap()),
    )
    .expect("run sky");
    let deadline = Instant::now() + Duration::from_secs(600);
    let status = loop {
        if let Some(s) = child.child().try_wait().unwrap() {
            break s;
        }
        if Instant::now() > deadline {
            child.kill();
            panic!("`sky {}` did not finish in 600 s", args.join(" "));
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let log = format!(
        "{}{}",
        std::fs::read_to_string(&out_path).unwrap_or_default(),
        std::fs::read_to_string(dir.join(".sky-cmd.err")).unwrap_or_default()
    );
    (status.success(), log)
}

/// The split project of [`spa_backend`], removed when the test process exits.
static SPA_PROJECT: OnceLock<PathBuf> = OnceLock::new();

extern "C" {
    fn atexit(cb: extern "C" fn()) -> std::os::raw::c_int;
}

/// Removes the shared split build when the process exits. The test harness
/// leaves through `exit` both when every test passed and when one failed (a
/// static is never dropped, so a guard alone would leave the build behind).
extern "C" fn remove_spa_project() {
    if let Some(dir) = SPA_PROJECT.get() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// The Sky.Spa backend binary, built once for every test in this file.
fn spa_backend() -> &'static PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let proj = SPA_PROJECT.get_or_init(|| scratch_path("spa")).clone();
        // SAFETY: registers a plain function that takes no arguments; it runs
        // once, at exit, and only reads a set OnceLock.
        unsafe {
            atexit(remove_spa_project);
        }
        copy_fixture(&proj);
        let (ok, log) = sky(&proj, &["spa-split", "src/Main.sky", "--out", "out"]);
        assert!(ok, "sky spa-split failed:\n{log}");
        let back = proj.join("out/backend");
        let (ok, log) = sky(&back, &["build", "src/Main.sky"]);
        assert!(ok, "the backend build failed:\n{log}");
        back.join("sky-out/app")
    })
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Server {
    _child: ChildGroup,
    port: u16,
    log: PathBuf,
}

impl Server {
    fn log_text(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
}

fn start(bin: &Path, env: &[(&str, String)], ready: &str) -> Server {
    let port = free_port();
    let dir = bin.parent().unwrap().parent().unwrap().to_path_buf();
    let log = dir.join(format!("server-{port}.log"));
    let mut cmd = Command::new(bin);
    cmd.current_dir(&dir)
        .env("PORT", port.to_string())
        .env("SKY_LIVE_PORT", port.to_string())
        .env_remove("ENV")
        .env_remove("DATABASE_URL")
        .env_remove("SKY_LIVE_STORE")
        .env_remove("SKY_LIVE_STORE_PATH")
        .env_remove("SKY_SESSION_STATE_MAX_BYTES")
        .env_remove("SKY_SPA_FORGE_EFFECTS")
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&log).unwrap())
        .stderr(std::fs::File::create(dir.join(format!("server-{port}.err"))).unwrap());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = ChildGroup::spawn(&mut cmd).expect("start the server");
    let ready = ready.replace("{port}", &port.to_string());
    for _ in 0..240 {
        if let Ok(Some(s)) = child.child().try_wait() {
            panic!(
                "the server exited ({s}) before it listened:\n{}",
                std::fs::read_to_string(&log).unwrap_or_default()
            );
        }
        if std::fs::read_to_string(&log)
            .unwrap_or_default()
            .contains(&ready)
        {
            return Server {
                _child: child,
                port,
                log,
            };
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    panic!(
        "the server did not listen:\n{}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
}

struct Reply {
    status: u16,
    headers: String,
    body: String,
}

impl Reply {
    fn header(&self, name: &str) -> Option<String> {
        let want = format!("{}:", name.to_ascii_lowercase());
        self.headers
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with(&want))
            .map(|l| l[want.len()..].trim().to_string())
    }

    /// The `sky_spa` value this reply set, if any.
    fn minted(&self) -> Option<String> {
        self.headers.lines().find_map(|l| {
            let v = l.strip_prefix("Set-Cookie: sky_spa=")?;
            Some(v[..v.find(';').unwrap_or(v.len())].to_string())
        })
    }

    fn all(&self) -> String {
        format!("{}\n{}", self.headers, self.body)
    }
}

fn curl(port: u16, method: &str, path: &str, cookie: Option<&str>, body: Option<&str>) -> Reply {
    let mut args: Vec<String> = vec![
        "-s".into(),
        "-i".into(),
        "--max-time".into(),
        "5".into(),
        "-X".into(),
        method.into(),
    ];
    if let Some(c) = cookie {
        args.push("-H".into());
        args.push(format!("Cookie: sky_spa={c}"));
    }
    if let Some(b) = body {
        args.push("-H".into());
        args.push("Content-Type: application/json".into());
        args.push("--data-binary".into());
        args.push(b.into());
    }
    args.push(format!("http://127.0.0.1:{port}{path}"));
    let out = Command::new("curl").args(&args).output().expect("run curl");
    let raw = String::from_utf8_lossy(&out.stdout).to_string();
    let (headers, body) = match raw.find("\r\n\r\n") {
        Some(i) => (raw[..i].to_string(), raw[i + 4..].to_string()),
        None => (raw.clone(), String::new()),
    };
    let status = headers
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    Reply {
        status,
        headers: headers.replace("\r\n", "\n"),
        body,
    }
}

fn rpc(port: u16, msg: &str, cookie: Option<&str>, body: &str) -> Reply {
    curl(port, "POST", &format!("/_rpc/{msg}"), cookie, Some(body))
}

/// The count an RPC answer carries (`{"result":[["Ok",n]]}`).
fn count(r: &Reply) -> Option<i64> {
    let i = r.body.find("[\"Ok\",")? + 6;
    r.body[i..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .ok()
}

fn base64url(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => continue,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

fn effects(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with("session."))
        .map(str::to_string)
        .collect()
}

/// The session effects the forge counter recorded while `f` ran.
fn effects_of<T>(path: &Path, f: impl FnOnce() -> T) -> (T, Vec<String>) {
    let before = effects(path).len();
    let r = f();
    (r, effects(path)[before..].to_vec())
}

fn assert_no_canary(what: &str, text: &str) {
    assert!(
        !text.contains(CANARY),
        "SECURITY: the session state reached the wire ({what}):\n{text}"
    );
}

#[test]
fn the_state_is_per_cookie_and_never_on_the_wire() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let bin = spa_backend();
    let data = scratch("data");
    let forge = data.join("effects.log");
    let srv = start(
        bin,
        &[
            ("SKY_DATA_DIR", data.display().to_string()),
            ("SKY_LIVE_STORE", "sqlite".into()),
            (
                "SKY_LIVE_STORE_PATH",
                data.join("s.db").display().to_string(),
            ),
            ("SKY_SPA_FORGE_EFFECTS", forge.display().to_string()),
        ],
        "Sky server listening on http://localhost:{port}",
    );
    let p = srv.port;
    let add = format!("{{\"sku\":\"{CANARY}\"}}");
    let mut answers: Vec<(String, Reply)> = Vec::new();

    // A first update with no cookie mints one, private and not stored by a
    // cache, and writes the record once.
    let (first, fx) = effects_of(&forge, || rpc(p, "Add", None, &add));
    assert_eq!(count(&first), Some(1), "{}", first.all());
    assert_eq!(
        fx,
        ["session.state-write"],
        "a first update is one write and no read"
    );
    let cc = first.header("Cache-Control").unwrap_or_default();
    assert!(
        cc.contains("private") && cc.contains("no-store"),
        "Cache-Control: {cc}"
    );
    let tok = first.minted().expect("the first update mints sky_spa");
    let claims = String::from_utf8(base64url(tok.split('.').nth(1).unwrap())).unwrap();
    let keys: serde_json::Value = serde_json::from_str(&claims).unwrap();
    let mut names: Vec<&str> = keys
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    names.sort();
    assert_eq!(
        names,
        ["exp", "iat", "sid"],
        "the minted token carries an id only: {claims}"
    );
    assert_no_canary("the decoded sky_spa token", &claims);
    answers.push(("first Add".into(), first));

    // The same cookie: the second update reads and writes once. A retry of
    // the same rid is answered from the dedupe cache and touches no store.
    let (second, fx) = effects_of(&forge, || {
        curl(p, "POST", "/_rpc/Add?rid=e2e-1", Some(&tok), Some(&add))
    });
    assert_eq!(count(&second), Some(2), "{}", second.all());
    assert_eq!(fx, ["session.state-read", "session.state-write"]);
    let (retry, fx) = effects_of(&forge, || {
        curl(p, "POST", "/_rpc/Add?rid=e2e-1", Some(&tok), Some(&add))
    });
    assert_eq!(
        retry.header("X-Sky-Rpc-Replayed").as_deref(),
        Some("1"),
        "{}",
        retry.all()
    );
    assert_eq!(
        count(&retry),
        Some(2),
        "a retried RPC must not apply the update twice"
    );
    assert!(fx.is_empty(), "a replayed RPC touched the store: {fx:?}");
    answers.push(("second Add".into(), second));
    answers.push(("replayed Add".into(), retry));

    // Show reads only. Another visitor sees the fresh value with no store call.
    let (show, fx) = effects_of(&forge, || rpc(p, "Show", Some(&tok), "{}"));
    assert_eq!(count(&show), Some(2));
    assert_eq!(
        fx,
        ["session.state-read"],
        "Show must read once and write nothing"
    );
    let (other, fx) = effects_of(&forge, || rpc(p, "Show", None, "{}"));
    assert_eq!(
        count(&other),
        Some(0),
        "another visitor sees the fresh value"
    );
    assert!(
        fx.is_empty(),
        "get with no cookie must make no store call: {fx:?}"
    );
    assert!(other.minted().is_none(), "get alone must not mint a cookie");
    let other_tok = rpc(p, "Add", None, "{\"sku\":\"plain\"}")
        .minted()
        .expect("a second visitor's update mints its own cookie");
    assert_eq!(count(&rpc(p, "Show", Some(&other_tok), "{}")), Some(1));
    assert_eq!(
        count(&rpc(p, "Show", Some(&tok), "{}")),
        Some(2),
        "per-cookie state"
    );
    answers.push(("Show".into(), show));

    // Over the size limit: TooLarge, a fixed text, nothing written.
    let big = format!("{{\"sku\":\"{CANARY}{}\"}}", "x".repeat(600));
    let (too, fx) = effects_of(&forge, || rpc(p, "Add", Some(&tok), &big));
    assert!(too.body.contains("\"TooLarge\""), "{}", too.all());
    assert!(
        !fx.contains(&"session.state-write".to_string()),
        "TooLarge must write nothing: {fx:?}"
    );
    assert_eq!(count(&rpc(p, "Show", Some(&tok), "{}")), Some(2));
    answers.push(("TooLarge answer".into(), too));

    // A body the decoder refuses, the SSR page and its seed, a page with no
    // cookie (minted up front), the subscription stream and the 404 page.
    answers.push((
        "refused body".into(),
        rpc(p, "Add", Some(&tok), "{\"sku\":5}"),
    ));
    let page = curl(p, "GET", "/", Some(&tok), None);
    assert_eq!(page.status, 200, "{}", page.all());
    assert!(
        page.body.contains(
            r#"<script id="sky-model" type="application/json">{"count":0,"note":""}</script>"#
        ),
        "the SSR seed is the model only:\n{}",
        page.body
    );
    answers.push(("SSR page".into(), page));
    let (fresh_page, fx) = effects_of(&forge, || curl(p, "GET", "/", None, None));
    assert!(
        fresh_page.minted().is_some(),
        "a page with no cookie mints one up front"
    );
    let cc = fresh_page.header("Cache-Control").unwrap_or_default();
    assert!(
        cc.contains("private") && cc.contains("no-store"),
        "page Cache-Control: {cc}"
    );
    assert!(
        fx.is_empty(),
        "minting a cookie must write no record: {fx:?}"
    );
    answers.push(("page with no cookie".into(), fresh_page));
    answers.push((
        "/_sky/sub".into(),
        curl(p, "GET", "/_sky/sub?topic=basket", Some(&tok), None),
    ));
    answers.push((
        "404 page".into(),
        curl(p, "GET", "/missing-page", Some(&tok), None),
    ));

    for (what, r) in &answers {
        assert_no_canary(what, &r.all());
    }
    // The canary is stored (the gate is not vacuous): the record holds it.
    let db = std::fs::read(data.join("s.db")).unwrap_or_default();
    let wal = std::fs::read(data.join("s.db-wal")).unwrap_or_default();
    let needle = CANARY.as_bytes();
    assert!(
        db.windows(needle.len()).any(|w| w == needle)
            || wal.windows(needle.len()).any(|w| w == needle),
        "the canary is not in the store, so the wire scan proves nothing"
    );
    let _ = srv.log_text();
    drop(srv);
}

#[test]
fn two_backends_on_one_sqlite_store_share_the_state() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let bin = spa_backend();
    let data = scratch("replicas");
    let env = [
        ("SKY_DATA_DIR", data.display().to_string()),
        ("SKY_LIVE_STORE", "sqlite".into()),
        (
            "SKY_LIVE_STORE_PATH",
            data.join("shared.db").display().to_string(),
        ),
    ];
    let a = start(bin, &env, "Sky server listening on http://localhost:{port}");
    let b = start(bin, &env, "Sky server listening on http://localhost:{port}");
    let tok = rpc(a.port, "Add", None, "{\"sku\":\"a\"}")
        .minted()
        .expect("mint on A");
    assert_eq!(
        count(&rpc(b.port, "Show", Some(&tok), "{}")),
        Some(1),
        "B reads A's write"
    );
    assert_eq!(
        count(&rpc(b.port, "Add", Some(&tok), "{\"sku\":\"b\"}")),
        Some(2)
    );
    assert_eq!(
        count(&rpc(a.port, "Show", Some(&tok), "{}")),
        Some(2),
        "A reads B's write"
    );
    assert_eq!(count(&rpc(a.port, "Show", None, "{}")), Some(0));
    drop(a);
    drop(b);
}

// ── Sky.Live parity ─────────────────────────────────────────────────

/// The Sky.Live build: its project guard (keep it alive while the app runs)
/// and the binary.
fn live_app() -> (Scratch, PathBuf) {
    let proj = scratch("live");
    copy_fixture(&proj);
    let (ok, log) = sky(&proj, &["build", "--target", "web", "src/Main.sky"]);
    assert!(ok, "the Sky.Live build failed:\n{log}");
    let bin = proj.join("sky-out/app");
    (proj, bin)
}

fn jar_cookie(jar: &Path, name: &str) -> Option<String> {
    std::fs::read_to_string(jar)
        .ok()?
        .lines()
        .filter_map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            (c.len() >= 7 && c[5] == name).then(|| c[6].to_string())
        })
        .last()
}

fn live_get(port: u16, jar: &Path) -> String {
    let out = Command::new("curl")
        .args(["-s", "--max-time", "10", "-b"])
        .arg(jar)
        .arg("-c")
        .arg(jar)
        .arg(format!("http://127.0.0.1:{port}/"))
        .output()
        .expect("curl");
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn live_click(port: u16, jar: &Path, hid: &str) {
    let csrf = jar_cookie(jar, "__sky_csrf").expect("the page set __sky_csrf");
    let body = format!("{{\"sessionId\":\"\",\"msg\":\"\",\"args\":[],\"handlerId\":\"{hid}\"}}");
    let out = Command::new("curl")
        .args([
            "-s",
            "--max-time",
            "10",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
            "-b",
        ])
        .arg(jar)
        .args([
            "-H",
            "Content-Type: application/json",
            "-H",
            &format!("X-Sky-Csrf: {csrf}"),
            "-X",
            "POST",
            &format!("http://127.0.0.1:{port}/_sky/event"),
            "-d",
            &body,
        ])
        .output()
        .expect("curl");
    let code = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(code.starts_with('2'), "the event POST answered {code}");
}

fn live_count(page: &str) -> Option<i64> {
    let i = page.find("COUNT=")? + 6;
    page[i..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .ok()
}

fn hids(page: &str) -> Vec<String> {
    page.match_indices("data-sky-hid=\"")
        .map(|(i, m)| {
            let rest = &page[i + m.len()..];
            rest[..rest.find('"').unwrap()].to_string()
        })
        .collect()
}

/// Click `hid`, then wait for the page to render `want`.
fn live_step(port: u16, jar: &Path, hid: &str, want: i64) -> i64 {
    live_click(port, jar, hid);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let n = live_count(&live_get(port, jar)).unwrap_or(-1);
        if n == want || Instant::now() > deadline {
            return n;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn sky_live_gives_the_same_trace() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let spa_trace = {
        let bin = spa_backend();
        let data = scratch("trace");
        let srv = start(
            bin,
            &[("SKY_DATA_DIR", data.display().to_string())],
            "Sky server listening on http://localhost:{port}",
        );
        let p = srv.port;
        let a1 = rpc(p, "Add", None, "{\"sku\":\"live-sku\"}");
        let tok = a1.minted().unwrap();
        let a2 = rpc(p, "Add", Some(&tok), "{\"sku\":\"live-sku\"}");
        let b1 = rpc(p, "Add", None, "{\"sku\":\"live-sku\"}");
        let a3 = rpc(p, "Show", Some(&tok), "{}");
        drop(srv);
        [count(&a1), count(&a2), count(&b1), count(&a3)].map(|c| c.unwrap_or(-1))
    };
    assert_eq!(spa_trace, [1, 2, 1, 2], "the Sky.Spa trace");

    let (_live_proj, bin) = live_app();
    let srv = start(&bin, &[], "Sky.Live listening on :{port}");
    let p = srv.port;
    let dir = scratch("jars");
    let (ja, jb) = (dir.join("a.jar"), dir.join("b.jar"));
    let page = live_get(p, &ja);
    let ids = hids(&page);
    assert!(
        ids.len() == 4,
        "the page has the add, show and bump buttons and the item input:\n{page}"
    );
    let (add, show, bump) = (ids[0].clone(), ids[1].clone(), ids[2].clone());
    let a1 = live_step(p, &ja, &add, 1);
    let a2 = live_step(p, &ja, &add, 2);
    assert_eq!(
        live_count(&live_get(p, &jb)),
        Some(0),
        "another visitor starts fresh"
    );
    let b_ids = hids(&live_get(p, &jb));
    let b1 = live_step(p, &jb, &b_ids[0], 1);
    // Bump changes only the model, so the Show that follows proves it
    // reads the state.
    assert_eq!(live_step(p, &ja, &bump, 3), 3, "Bump is a model change");
    let a3 = live_step(p, &ja, &show, 2);
    assert_eq!(
        [a1, a2, b1, a3],
        spa_trace,
        "Sky.Live must give the same trace as Sky.Spa\n{}",
        srv.log_text()
    );
    drop(srv);
}

/// Production with a shared signing secret (several replicas) and an explicit
/// `memory` store refuses to start: each replica would keep its own state.
#[test]
fn production_refuses_a_memory_store_with_a_shared_secret() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let bin = spa_backend();
    let data = scratch("prod");
    // A throwaway signing key for this run only.
    let mut key = [0u8; 32];
    std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom").unwrap(), &mut key).unwrap();
    let key: String = key.iter().map(|b| format!("{b:02x}")).collect();
    let log = data.join("prod.log");
    let mut child = ChildGroup::spawn(
        Command::new(bin)
            .current_dir(bin.parent().unwrap().parent().unwrap())
            .env("PORT", free_port().to_string())
            .env("ENV", "production")
            .env("SKY_CONSOLE_AUTH", "off")
            .env("SKY_DATA_DIR", data.as_os_str())
            .env("SKY_LIVE_STORE", "memory")
            .env("SKY_SPA_SESSION_SECRET", &key)
            .env_remove("SKY_LIVE_STORE_PATH")
            .env_remove("DATABASE_URL")
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&log).unwrap())
            .stderr(std::fs::File::create(data.join("prod.err")).unwrap()),
    )
    .expect("start the backend");
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(s) = child.child().try_wait().unwrap() {
            break Some(s);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let text = format!(
        "{}{}",
        std::fs::read_to_string(&log).unwrap_or_default(),
        std::fs::read_to_string(data.join("prod.err")).unwrap_or_default()
    );
    drop(child);
    let status = status.unwrap_or_else(|| panic!("the backend kept running:\n{text}"));
    assert!(!status.success(), "{text}");
    assert!(
        text.contains("App.withSessionState keeps session state in the session store"),
        "the refusal must name the cause:\n{text}"
    );
    assert!(
        !text.contains(&key),
        "SECURITY: the log printed the signing key"
    );
}
