//! v0.33.0 P1: Sky.Spa signed values at RUN time (docs/skyspa/auto-split.md
//! §26, runtime-go/rt/spa_trust.go, rust/crates/project/src/spa_signed.rs).
//!
//! The app has the attack-2 shape of the trust review: `plan` and `tier` are
//! written by server arms only, and `Export` reads them on the server. The
//! app lists `Export` in `App.withClientInput`, which silences the build-time
//! taint gate: before P1 a client could send `{"plan":"Pro"}` and the server
//! trusted it. The test builds the app for `web:app`, runs the backend, and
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

const MAIN: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.System as System
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)


type Plan
    = Basic
    | Pro


type alias User =
    { id : String }


type alias Model =
    { plan : Plan
    , tier : String
    , user : Maybe User
    , note : String
    }


type Msg
    = LogIn
    | Upgrade
    | Downgrade
    | Export


init : () -> ( Model, Cmd Msg )
init _ =
    ( { plan = Basic, tier = "free", user = Nothing, note = "" }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        LogIn ->
            ( { model | user = Just { id = System.getenvOr "SIGNED_UID" "u1" } }, Cmd.none )

        Upgrade ->
            ( { model | plan = Pro, tier = System.getenvOr "SIGNED_TIER" "gold" }, Cmd.none )

        Downgrade ->
            ( { model | plan = Basic, tier = System.getenvOr "SIGNED_TIER0" "free" }, Cmd.none )

        Export ->
            case model.plan of
                Pro ->
                    ( { model | note = "exported " ++ model.tier ++ System.getenvOr "SIGNED_S" "" }, Cmd.none )

                Basic ->
                    ( { model | note = "upgrade first" ++ System.getenvOr "SIGNED_S" "" }, Cmd.none )


view : Model -> Element Msg
view model =
    Ui.column []
        [ Ui.text model.note
        , Ui.button [] { onPress = Just LogIn, label = Ui.text "log in" }
        , Ui.button [] { onPress = Just Upgrade, label = Ui.text "upgrade" }
        , Ui.button [] { onPress = Just Downgrade, label = Ui.text "downgrade" }
        , Ui.button [] { onPress = Just Export, label = Ui.text "export" }
        ]


main =
    App.app
        { init = init
        , update = update
        , view = view
        , subscriptions = \_ -> Sub.none
        }
        |> App.withNotFound ()
        |> App.withSession "user"
        |> App.withPublicRpc [ "LogIn", "Upgrade", "Downgrade", "Export" ]
        -- The attack-2 shape: the build-time gate is silenced for Export.
        |> App.withClientInput [ "Export" ]
        |> App.run
"#;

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
    std::fs::write(dir.join("src/Main.sky"), MAIN).unwrap();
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

    // Attack 2: the client sends plan = Pro. Refused at RUN time, although
    // `Export` is in App.withClientInput.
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
