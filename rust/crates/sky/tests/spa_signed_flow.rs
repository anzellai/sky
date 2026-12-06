//! v0.33.0 P1: Sky.Spa signed values at RUN time (docs/skyspa/auto-split.md
//! §30, runtime-go/rt/spa_trust.go, rust/crates/project/src/spa_signed.rs).
//!
//! The app has the attack-2 shape of the trust review: `plan` and `tier` are
//! written by server arms only, and `Export` reads them on the server. Before
//! P1 a client could send `{"plan":"Pro"}` and the server trusted it. The test builds the app for `web:app`, runs the backend, and
//! drives it over HTTP as a browser and as an attacker would:
//!
//! * the seed's tags pass; a forged value under a genuine tag gets 400;
//! * a value the server has since replaced, sent with its old tag, gets 409;
//! * a tag moved to another field gets 400;
//! * a request with no page token gets 409 with `X-Sky-Status: reload`;
//! * two tabs (two pages) never refuse each other;
//! * sign-out kills the page's tags (409, re-seed).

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

/// The app (`tests/fixtures/spa-signed-forge`, also the `spa-forge` harness
/// gate's signed-value project).
fn main_sky() -> String {
    std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/spa-signed-forge/src/Main.sky"),
    )
    .expect("read the spa-signed-forge fixture")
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
    let dir = std::env::temp_dir().join(format!("sky-signed-flow-{tag}-{}", std::process::id()));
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

fn field<'a>(body: &'a str, key: &str) -> &'a str {
    let k = format!("\"{key}\":\"");
    body.find(&k)
        .map(|i| {
            let rest = &body[i + k.len()..];
            &rest[..rest.find('"').unwrap_or(0)]
        })
        .unwrap_or("")
}

#[cfg(unix)]
#[test]
fn signed_values_are_enforced_at_run_time() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = project("attack2");
    let out = Command::new(SKY)
        .args(["build", "--target", "web:app"])
        .arg(dir.join("src/Main.sky"))
        .current_dir(&dir)
        .output()
        .expect("sky build --target web:app");
    let backend = dir.join(".skyapp/web-app/.split/backend");
    let bin = backend.join("sky-out/app");
    assert!(
        out.status.success() && bin.is_file(),
        "the web:app build must pass:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report = std::fs::read_to_string(dir.join("sky-out/spa-trust.txt")).unwrap_or_default();
    assert!(
        report.contains("plan: source") && report.contains("tier: source"),
        "the trust report must list the enforced signed values:\n{report}"
    );
    // A signed value always takes the seed on a full load: the page's tags
    // are for the seed's values.
    let front = std::fs::read_to_string(dir.join(".skyapp/web-app/.split/frontend/src/Main.sky"))
        .unwrap_or_default();
    assert!(
        front.contains("withPersistSeedFields [ \"plan\", \"tier\" ]"),
        "the signed fields must be in the seed-wins set"
    );
    let gen = std::fs::read_to_string(backend.join("src/Main.sky")).unwrap();
    let wire = meta(&gen.replace("\\\"", "\""), "sky-wire");
    assert!(!wire.is_empty(), "no wire hash in the backend");

    let port = free_port();
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let log_path = dir.join("server.log");
    let log = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&bin)
            .current_dir(&backend)
            .env("PORT", port.to_string())
            .env("ENV", "development")
            .env("SKY_DATA_DIR", &data)
            .env("SKY_CONSOLE_AUTH", "off")
            .stdout(log.try_clone().unwrap())
            .stderr(log),
    )
    .expect("spawn the backend");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert!(wait_up(port), "the backend never listened");
        let app = App { port, wire };
        run_checks(&app);
    }));
    child.kill();
    let log_text = std::fs::read_to_string(&log_path).unwrap_or_default();
    if let Err(e) = result {
        eprintln!("server log:\n{log_text}");
        std::panic::resume_unwind(e);
    }
    assert!(
        log_text.contains("spa.forge") && !log_text.contains("\"Pro\""),
        "a forge is logged with its route and source, never the value:\n{log_text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

fn run_checks(app: &App) {
    let mut a = app.open("");
    assert!(
        !a.page.is_empty() && a.tags.len() == 2,
        "the seed tags plan and tier: {a:?}"
    );
    let honest = r#"{"plan":"Basic","tier":"free"}"#;
    let r = app.rpc(&mut a, "Export", honest);
    assert_eq!(r.status, 200, "the seed's values pass: {r:?}");
    assert!(r.body.contains("upgrade first"), "{r:?}");

    // Attack 2: the client sends plan = Pro. Refused at RUN time.
    let r = app.rpc_raw(
        &a,
        "Export",
        r#"{"plan":"Pro","tier":"free"}"#,
        &a.page,
        &a.tags.join(","),
    );
    assert_eq!(r.status, 400, "a forged plan must get 400: {r:?}");
    assert!(!r.body.contains("exported"), "the arm must not run");

    // No page token: re-seed.
    let r = app.rpc_raw(&a, "Export", honest, "", &a.tags.join(","));
    assert_eq!(r.status, 409, "{r:?}");
    assert_eq!(
        r.headers.get("x-sky-status").map(String::as_str),
        Some("reload")
    );

    // The server upgrades: the answer carries the new values' tags.
    let up = app.rpc(&mut a, "Upgrade", "{}");
    assert_eq!(up.status, 200, "{up:?}");
    assert!(up.headers.contains_key("x-sky-tags"), "{up:?}");
    let pro = format!(r#"{{"plan":"Pro","tier":"{}"}}"#, field(&up.body, "tier"));
    let after_up = a.clone();
    let r = app.rpc(&mut a, "Export", &pro);
    assert_eq!(r.status, 200, "the server's own new values pass: {r:?}");
    assert!(r.body.contains("exported"), "{r:?}");

    // A full load (§30): the new page's seed has init's values; the client
    // offers the stored ones under the old page's token. The server carries
    // them only when they are page a's current values, and tags them.
    let tier = field(&up.body, "tier");
    let carry = |tab: &mut Tab, tier: &str| {
        let body = format!(
            r#"{{"page":"{}","values":{{"plan":"Pro","tier":"{tier}"}},"carry":["plan","tier"]}}"#,
            a.page
        );
        let r = app.rpc(tab, "__spaCarry", &body);
        assert_eq!(r.status, 200, "the carry answer is always 200: {r:?}");
        r.body
    };
    let mut full = app.open("");
    let got = carry(&mut full, &tier);
    assert!(
        got.contains("\"plan\"") && got.contains("\"tier\""),
        "the stored server values must be carried: {got}"
    );
    let r = app.rpc(&mut full, "Export", &pro);
    assert_eq!(
        r.status, 200,
        "a carried value passes on the new page: {r:?}"
    );
    // A stored value the visitor edited is not carried, and the next RPC
    // that sends it is refused.
    let mut edited = app.open("");
    let got = carry(&mut edited, "platinum");
    assert!(
        got.contains("\"plan\"") && !got.contains("\"tier\""),
        "an edited value must not be carried: {got}"
    );
    let r = app.rpc_raw(
        &edited,
        "Export",
        r#"{"plan":"Pro","tier":"platinum"}"#,
        &edited.page,
        &edited.tags.join(","),
    );
    assert_eq!(r.status, 400, "an edited carried value must get 400: {r:?}");

    // At most once (P3): a retry of a request id that changed a signed value
    // gets the saved answer from the page's version record and runs no arm.
    // The request has no cookie and no RPC key, so the process replay cache
    // does not hold it: the answer comes from the record.
    let c = app.open("");
    let (cp, ct) = (c.page.clone(), c.tags.join(","));
    let first = app.rpc_raw(&c, "Upgrade?rid=p3-1", "{}", &cp, &ct);
    assert_eq!(first.status, 200, "{first:?}");
    assert!(
        !first.headers.contains_key("x-sky-rpc-replayed"),
        "{first:?}"
    );
    let again = app.rpc_raw(&c, "Upgrade?rid=p3-1", "{}", &cp, &ct);
    assert_eq!(again.status, 200, "{again:?}");
    assert_eq!(again.body, first.body, "a retry gets the first answer");
    assert_eq!(
        again.headers.get("x-sky-rpc-replayed").map(String::as_str),
        Some("1"),
        "the retry must be answered from the record: {again:?}"
    );
    assert_eq!(
        again.headers.get("x-sky-tags"),
        first.headers.get("x-sky-tags"),
        "the replay carries the first answer's tags"
    );

    // Two tabs: tab B's seed values still pass after tab A's writes.
    let mut b = app.open("");
    let r = app.rpc(&mut b, "Export", honest);
    assert_eq!(
        r.status, 200,
        "tab B must not be refused for tab A's writes: {r:?}"
    );
    // A tag of tab A on tab B: refused.
    let r = app.rpc_raw(&b, "Export", &pro, &b.page, &after_up.tags.join(","));
    assert_eq!(r.status, 400, "a tag of another page must get 400: {r:?}");

    // The server downgrades; the client replays Pro with its old tag.
    let r = app.rpc(&mut a, "Downgrade", "{}");
    assert_eq!(r.status, 200, "{r:?}");
    let r = app.rpc_raw(&a, "Export", &pro, &a.page, &after_up.tags.join(","));
    assert_eq!(r.status, 409, "a replaced value must get 409: {r:?}");
    assert!(
        !r.body.contains("Pro") && !r.body.contains("gold"),
        "a 409 carries no values"
    );

    // A tag moved to another field: `plan`'s tag sent as `tier`'s.
    let plan_id = |t: &str| t.split('.').next().unwrap_or("").to_string();
    let ids: Vec<String> = a.tags.iter().map(|t| plan_id(t)).collect();
    let (pid, tid) = (
        ids[0].clone(),
        ids.iter().find(|i| **i != ids[0]).cloned().unwrap(),
    );
    // `plan` keeps its own tags; `tier` gets only `plan`'s tags, relabelled.
    let plan_tags: Vec<String> = a
        .tags
        .iter()
        .filter(|t| plan_id(t) == pid)
        .cloned()
        .collect();
    let swapped: Vec<String> = plan_tags
        .iter()
        .map(|t| format!("{tid}{}", &t[pid.len()..]))
        .chain(plan_tags.iter().cloned())
        .collect();
    let r = app.rpc_raw(
        &a,
        "Export",
        r#"{"plan":"Basic","tier":"Basic"}"#,
        &a.page,
        &swapped.join(","),
    );
    assert_eq!(r.status, 400, "a swapped tag must get 400: {r:?}");

    // Sign-in: the answer sets the cookie and asks the page to re-seed.
    let mut s = app.open("");
    let r = app.rpc(&mut s, "LogIn", "{}");
    assert_eq!(r.status, 200, "{r:?}");
    assert_eq!(
        r.headers.get("x-sky-status").map(String::as_str),
        Some("reseed"),
        "{r:?}"
    );
    assert!(!s.cookie.is_empty(), "the sign-in sets the session cookie");
    // The re-seeded page (signed in) works.
    let mut s = app.open(&s.cookie);
    let r = app.rpc(&mut s, "Export", honest);
    assert_eq!(r.status, 200, "a signed-in page's own tags pass: {r:?}");
    // Sign-out ends the session id: the old cookie's tags die.
    let before = s.clone();
    let out = app.rpc_raw(&s, "__spaSignOut", "{}", &s.page, "");
    assert_eq!(out.status, 200, "{out:?}");
    let r = app.rpc_raw(
        &before,
        "Export",
        honest,
        &before.page,
        &before.tags.join(","),
    );
    assert_eq!(
        r.status, 409,
        "a signed-out cookie's page must re-seed: {r:?}"
    );
    let _ = Path::new("");
}

/// `sky fuzz --forge` checks the tag mutations on the same app: each is
/// refused and makes no effect (rust/crates/sky/src/forge.rs).
#[test]
fn the_forge_oracle_checks_the_tag_mutations() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = project("forge");
    let out = Command::new(SKY)
        .args([
            "fuzz",
            "--target",
            "web:app",
            "--forge",
            "--iters",
            "1",
            "--forge-budget",
            "300",
            "src/Main.sky",
        ])
        .current_dir(&dir)
        .env_remove("DATABASE_URL")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn sky fuzz --forge");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.status.success(), "the forge run must pass:\n{text}");
    let checked: usize = text
        .lines()
        .find_map(|l| {
            l.strip_prefix("sky fuzz --forge: ")?
                .strip_suffix(" signed-value tag mutation(s) checked")?
                .parse()
                .ok()
        })
        .unwrap_or_else(|| panic!("no tag mutation line:\n{text}"));
    // plan: forged, dropped, moved, another page, another session, old tag;
    // tier: forged, dropped, moved, old tag (its server value is init's).
    assert!(
        checked >= 10,
        "every tag mutation must be checked, got {checked}:\n{text}"
    );
}

/// v0.33.0 P3 ticks (`tests/fixtures/spa-tick-clock`): `Poll` is a server Msg
/// only `Sub.everyWithTime 1000` builds. The backend takes the tick time from
/// its own clock (the client's `at` is ignored) and refuses a second `Poll`
/// from the same page sooner than 500 ms (429 with Retry-After).
#[cfg(unix)]
#[test]
fn a_tick_msg_takes_the_server_clock_and_is_spaced() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = std::env::temp_dir().join(format!("sky-signed-flow-tick-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-tick-clock");
    std::fs::copy(fixture.join("sky.toml"), dir.join("sky.toml")).unwrap();
    std::fs::copy(fixture.join("src/Main.sky"), dir.join("src/Main.sky")).unwrap();
    let out = Command::new(SKY)
        .args(["build", "--target", "web:app"])
        .arg(dir.join("src/Main.sky"))
        .current_dir(&dir)
        .output()
        .expect("sky build --target web:app");
    let backend = dir.join(".skyapp/web-app/.split/backend");
    let bin = backend.join("sky-out/app");
    assert!(
        out.status.success() && bin.is_file(),
        "the web:app build must pass:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report = std::fs::read_to_string(dir.join("sky-out/spa-trust.txt")).unwrap_or_default();
    assert!(
        report.contains("Poll: at least 500 ms apart, `at` from the server clock"),
        "the trust report must list the tick Msg:\n{report}"
    );
    let gen = std::fs::read_to_string(backend.join("src/Main.sky")).unwrap();
    let wire = meta(&gen.replace("\\\"", "\""), "sky-wire");
    let port = free_port();
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let log_path = dir.join("server.log");
    let log = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&bin)
            .current_dir(&backend)
            .env("PORT", port.to_string())
            .env("ENV", "development")
            .env("SKY_DATA_DIR", &data)
            .env("SKY_CONSOLE_AUTH", "off")
            .stdout(log.try_clone().unwrap())
            .stderr(log),
    )
    .expect("spawn the backend");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert!(wait_up(port), "the backend never listened");
        let key = "0123456789abcdef0123456789abcdef";
        let poll = |rid: &str| {
            http(
                port,
                "POST",
                &format!("/_rpc/Poll?rid={rid}"),
                &[
                    ("Content-Type", "application/json"),
                    ("X-Sky-Wire", &wire),
                    ("X-Sky-Rpc-Key", key),
                ],
                r#"{"at":5}"#,
            )
        };
        let before = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let a = poll("t-1");
        assert_eq!(a.status, 200, "the first tick passes: {a:?}");
        let last: i64 = {
            let k = "\"last\":";
            let i = a.body.find(k).expect("the answer writes `last`") + k.len();
            a.body[i..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse()
                .unwrap_or(0)
        };
        assert!(
            last >= before,
            "the tick time must be the server's clock, not the client's 5: {a:?}"
        );
        let b = poll("t-2");
        assert_eq!(b.status, 429, "a tick sooner than 500 ms is refused: {b:?}");
        assert!(b.headers.contains_key("retry-after"), "{b:?}");
        std::thread::sleep(Duration::from_millis(600));
        let c = poll("t-3");
        assert_eq!(c.status, 200, "a tick after the spacing passes: {c:?}");
    }));
    child.kill();
    if let Err(e) = result {
        eprintln!(
            "server log:\n{}",
            std::fs::read_to_string(&log_path).unwrap_or_default()
        );
        std::panic::resume_unwind(e);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// v0.33.0 P3 push tags (`tests/fixtures/spa-push-counter`): `count` is
/// written by the server arm `Increment` and by the client arm `GotCount n`
/// from a topic push. The push frame's `id:` line carries the tag of the
/// pushed value, so `count` is enforced: a page that got `count` only from a
/// push may send it back; a forged value under that tag is refused.
#[cfg(unix)]
#[test]
fn a_pushed_value_is_tagged_in_its_frame() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = std::env::temp_dir().join(format!("sky-signed-flow-push-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-push-counter");
    std::fs::copy(fixture.join("sky.toml"), dir.join("sky.toml")).unwrap();
    std::fs::copy(fixture.join("src/Main.sky"), dir.join("src/Main.sky")).unwrap();
    let out = Command::new(SKY)
        .args(["build", "--target", "web:app"])
        .arg(dir.join("src/Main.sky"))
        .current_dir(&dir)
        .output()
        .expect("sky build --target web:app");
    let backend = dir.join(".split/backend");
    let bin = backend.join("sky-out/app");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success() && bin.is_file(),
        "the build must pass:\n{text}"
    );
    assert!(
        !text.contains("W1108"),
        "a pushed value is taggable now:\n{text}"
    );
    let report = std::fs::read_to_string(dir.join("sky-out/spa-trust.txt")).unwrap_or_default();
    assert!(
        report.contains("count: source 1, tagged by the server"),
        "`count` must be enforced:\n{report}"
    );
    let gen = std::fs::read_to_string(backend.join("src/Main.sky")).unwrap();
    let wire = meta(&gen.replace("\\\"", "\""), "sky-wire");
    let port = free_port();
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let log_path = dir.join("server.log");
    let log = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&bin)
            .current_dir(&backend)
            .env("PORT", port.to_string())
            .env("ENV", "development")
            .env("SKY_DATA_DIR", &data)
            .env("SKY_CONSOLE_AUTH", "off")
            .stdout(log.try_clone().unwrap())
            .stderr(log),
    )
    .expect("spawn the backend");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert!(wait_up(port), "the backend never listened");
        let app = App {
            port,
            wire: wire.clone(),
        };
        let mut a = app.open("");
        let b = app.open("");
        assert!(!b.page.is_empty(), "the shell carries a page token: {b:?}");
        // Tab B listens on the topic.
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
            s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
            let req = format!(
                "GET /_sky/sub?topic=count HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: text/event-stream\r\n\r\n"
            );
            s.write_all(req.as_bytes()).unwrap();
            let mut buf = [0u8; 4096];
            let mut seen = String::new();
            while let Ok(n) = s.read(&mut buf) {
                if n == 0 {
                    break;
                }
                seen.push_str(&String::from_utf8_lossy(&buf[..n]));
                if let Some(i) = seen.find("\nid: ") {
                    let rest = &seen[i + 5..];
                    if let Some(j) = rest.find('\n') {
                        let id = rest[..j].trim().to_string();
                        if !id.is_empty() {
                            let _ = tx.send(id);
                            break;
                        }
                    }
                }
            }
        });
        std::thread::sleep(Duration::from_millis(500));
        let r = app.rpc(&mut a, "Increment", r#"{"count":0}"#);
        assert_eq!(r.status, 200, "{r:?}");
        let push_tag = rx
            .recv_timeout(Duration::from_secs(20))
            .expect("the push frame must carry a tag in its id line");
        assert!(
            push_tag.starts_with("1.18446744073709551615."),
            "the push tag is for source 1 at the push version: {push_tag}"
        );
        let with_push = format!("{},{push_tag}", b.tags.join(","));
        let ok = app.rpc_raw(&b, "Increment", r#"{"count":1}"#, &b.page, &with_push);
        assert_eq!(
            ok.status, 200,
            "the pushed value with its tag passes: {ok:?}"
        );
        let forged = app.rpc_raw(&b, "Increment", r#"{"count":7}"#, &b.page, &with_push);
        assert_eq!(
            forged.status, 400,
            "a forged value under the push tag: {forged:?}"
        );
        let untagged = app.rpc_raw(
            &b,
            "Increment",
            r#"{"count":1}"#,
            &b.page,
            &b.tags.join(","),
        );
        assert_eq!(
            untagged.status, 400,
            "without the push tag the pushed value is not vouched for: {untagged:?}"
        );
    }));
    child.kill();
    if let Err(e) = result {
        eprintln!(
            "server log:\n{}",
            std::fs::read_to_string(&log_path).unwrap_or_default()
        );
        std::panic::resume_unwind(e);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The carry route of a full load (§30) on a model with a device key. It
/// once decoded the stored values with `Codec.auto` of the whole model, so
/// a model with a field `Codec.auto` refuses (here a Noise transport under
/// `App.withClientCrypto`, which is never signed) gave a backend that did not
/// type-check (`spaCarryCodec_`, E2001). It now reads the model with the
/// kernels the client's saved model uses. The fixture has a signed field of
/// each shape: a record alias, an alias of `Int`, a `Maybe`, a `List`, a
/// `Dict`, a record and an enum of another module, and an enum. The test
/// builds it for `web:app`, has the server write every field, and checks
/// that a new page carries each one and that the next RPC passes with them.
#[cfg(unix)]
#[test]
fn a_carry_reads_each_signed_field_shape_beside_a_field_with_no_codec() {
    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-signed-carry-shapes");
    let dir = std::env::temp_dir().join(format!("sky-signed-flow-carry-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    for f in ["sky.toml", "src/Main.sky", "src/Types.sky"] {
        std::fs::copy(fixture.join(f), dir.join(f)).unwrap();
    }
    let out = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&dir)
        .output()
        .expect("sky build --target web:app");
    let backend = dir.join(".skyapp/web-app/.split/backend");
    let gen = std::fs::read_to_string(backend.join("src/Main.sky")).unwrap_or_default();
    assert!(
        gen.contains("spaCarryRoots_") && !gen.contains("SpaCodec_.auto spaCarryBlank_"),
        "the carry decodes each signed field, never the whole model:\n{gen}"
    );
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    let bin = backend.join("sky-out/app");
    assert!(
        out.status.success() && bin.is_file(),
        "the web:app build must pass:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let wire = meta(&gen.replace("\\\"", "\""), "sky-wire");
    assert!(!wire.is_empty(), "no wire hash in the backend");
    let port = free_port();
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let log_path = dir.join("server.log");
    let log = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&bin)
            .current_dir(&backend)
            .env("PORT", port.to_string())
            .env("ENV", "development")
            .env("SKY_DATA_DIR", &data)
            .env("SKY_CONSOLE_AUTH", "off")
            .stdout(log.try_clone().unwrap())
            .stderr(log),
    )
    .expect("spawn the backend");
    let signed = [
        "colour",
        "counts",
        "item",
        "items",
        "maybeTitle",
        "pair",
        "profile",
        "score",
        "tier",
    ];
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert!(wait_up(port), "the backend never listened");
        let app = App { port, wire };
        let mut a = app.open("");
        let load = app.rpc(&mut a, "Load", "{}");
        assert_eq!(load.status, 200, "{load:?}");
        let written: serde_json::Value =
            serde_json::from_str(&load.body).expect("the Load answer is JSON");
        // The RPC body names a field as the wire does (`maybeTitle`); the
        // saved model, which a carry request quotes, as `Codec.auto` of the
        // model does (`maybe_title`).
        let mut wire_values = serde_json::Map::new();
        let mut saved_values = serde_json::Map::new();
        for f in signed {
            let v = written
                .get(f)
                .unwrap_or_else(|| panic!("the Load answer must write `{f}`: {}", load.body));
            wire_values.insert(f.to_string(), v.clone());
            let saved_key: String = f
                .chars()
                .flat_map(|c| {
                    if c.is_ascii_uppercase() {
                        vec!['_', c.to_ascii_lowercase()]
                    } else {
                        vec![c]
                    }
                })
                .collect();
            saved_values.insert(saved_key, v.clone());
        }
        let pick = serde_json::Value::Object(wire_values).to_string();
        let r = app.rpc(&mut a, "Pick", &pick);
        assert_eq!(r.status, 200, "the server's own values pass: {r:?}");
        // A full load: a new page offers every stored signed value.
        let mut full = app.open("");
        let body = serde_json::json!({
            "page": a.page,
            "values": serde_json::Value::Object(saved_values),
            "carry": signed,
        })
        .to_string();
        let r = app.rpc(&mut full, "__spaCarry", &body);
        assert_eq!(r.status, 200, "the carry answer is always 200: {r:?}");
        for f in signed {
            assert!(
                r.body.contains(&format!("\"{f}\"")),
                "the stored value of `{f}` must be carried: {}",
                r.body
            );
        }
        let r = app.rpc(&mut full, "Pick", &pick);
        assert_eq!(
            r.status, 200,
            "the carried values pass on the new page: {r:?}"
        );
        assert!(
            r.body.contains("tea,tea,3,tea,1,1,tea,pro,pro,green"),
            "{r:?}"
        );
    }));
    child.kill();
    if let Err(e) = result {
        eprintln!(
            "server log:\n{}",
            std::fs::read_to_string(&log_path).unwrap_or_default()
        );
        std::panic::resume_unwind(e);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
