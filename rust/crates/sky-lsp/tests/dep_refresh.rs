//! #206 — a library's changed exports and signatures reach the LSP without an
//! editor restart.
//!
//! The LSP loads every project module (`src/`, `tests/`), every fetched
//! `.skydeps/` package and every local path dependency (`sky add ./dir`) from
//! disk when it first sees the project. A module the editor has NOT opened was
//! never read again, so an edit to a library on disk (in another editor, by
//! `sky update`, by `git pull`) left stale exports, stale hovers and stale red
//! squiggles until the server restarted. These tests edit a dependency on disk
//! and assert that the SAME engine (and, end to end, the SAME server process)
//! answers with the new exports.

mod common;

use serde_json::{json, Value};
use sky_lsp::Analysis;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};
use tower_lsp::lsp_types::{HoverContents, Position, Url};

const MAIN: &str = "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\nimport Std.Log exposing (println)\nimport Lib exposing (greet)\nimport Helper\n\n\nprobe =\n    Lib.greet\n\n\nmain =\n    println (greet ++ Helper.suffix)\n";

const LIB_V1: &str = "module Lib exposing (greet)\n\n\ngreet : String\ngreet =\n    \"hi\"\n";

/// The library after an edit: `greet` changes its signature and a new export
/// `farewell` appears.
const LIB_V2: &str = "module Lib exposing (greet, farewell)\n\n\ngreet : Int -> String\ngreet n =\n    \"hi\"\n\n\nfarewell : String\nfarewell =\n    \"bye\"\n";

const HELPER_V1: &str =
    "module Helper exposing (suffix)\n\n\nsuffix : String\nsuffix =\n    \"!\"\n";

/// `suffix` is renamed: `Helper.suffix` in Main no longer resolves.
const HELPER_V2: &str = "module Helper exposing (tail)\n\n\ntail : String\ntail =\n    \"!\"\n";

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// `<tmp>/app` (the project, with `lib` as a local path dependency) and
/// `<tmp>/lib` (the library). Returns the app root.
fn build_workspace() -> PathBuf {
    common::ensure_stdlib_env();
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let base = std::env::temp_dir().join(format!("sky-lsp-refresh-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let app = base.join("app");
    let lib = base.join("lib");
    std::fs::create_dir_all(app.join("src")).unwrap();
    std::fs::create_dir_all(lib.join("src")).unwrap();
    std::fs::write(
        app.join("sky.toml"),
        "name = \"app\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n[dependencies]\nlib = { path = \"../lib\" }\n",
    )
    .unwrap();
    std::fs::write(app.join("src/Main.sky"), MAIN).unwrap();
    std::fs::write(app.join("src/Helper.sky"), HELPER_V1).unwrap();
    std::fs::write(
        lib.join("sky.toml"),
        "name = \"lib\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(lib.join("src/Lib.sky"), LIB_V1).unwrap();
    app
}

fn lib_file(app: &Path) -> PathBuf {
    app.parent().unwrap().join("lib/src/Lib.sky")
}

/// Write `text` to `path` so the file's stamp surely changes, even on a file
/// system with a coarse mtime (the length changes as well in every test here).
fn rewrite(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
}

fn main_url(app: &Path) -> Url {
    Url::from_file_path(app.join("src/Main.sky")).unwrap()
}

fn pos_of(needle: &str, plus: u32) -> Position {
    let byte = MAIN.find(needle).unwrap() + plus as usize;
    let before = &MAIN[..byte];
    let line = before.matches('\n').count() as u32;
    let col = (byte - before.rfind('\n').map(|i| i + 1).unwrap_or(0)) as u32;
    Position {
        line,
        character: col,
    }
}

fn opened(app: &Path) -> Analysis {
    let mut a = Analysis::new();
    let main = app.join("src/Main.sky");
    a.ensure_project_for(&main);
    a.open_document(main_url(app), MAIN.to_string());
    a
}

fn hover_text(a: &Analysis, app: &Path, pos: Position) -> String {
    match a.hover(&main_url(app), pos).map(|h| h.contents) {
        Some(HoverContents::Markup(m)) => m.value,
        _ => String::new(),
    }
}

#[test]
fn path_dep_signature_and_exports_refresh_in_session() {
    let app = build_workspace();
    let mut a = opened(&app);
    let greet = pos_of("println (greet", 10);
    assert!(
        hover_text(&a, &app, greet).contains("String"),
        "precondition: greet hovers as String"
    );
    assert!(
        a.diagnostics(&main_url(&app)).is_empty(),
        "precondition: no diagnostics; got {:#?}",
        a.diagnostics(&main_url(&app))
    );

    rewrite(&lib_file(&app), LIB_V2);
    assert!(
        a.refresh_from_disk(),
        "the edit to the path dependency must be detected"
    );

    let h = hover_text(&a, &app, greet);
    assert!(
        h.contains("Int -> String"),
        "greet must hover with its new signature; got {h:?}"
    );
    let items = a.completion(&main_url(&app), pos_of("Lib.greet", 4));
    assert!(
        items.iter().any(|i| i.label.ends_with("farewell")),
        "completion after `Lib.` must offer the new export; got {:?}",
        items.iter().map(|i| &i.label).collect::<Vec<_>>()
    );
    assert!(
        !a.diagnostics(&main_url(&app)).is_empty(),
        "`greet ++ ...` must now be a type error"
    );

    // Back to v1: the error must clear again in the same session.
    rewrite(&lib_file(&app), LIB_V1);
    assert!(a.refresh_from_disk());
    assert!(
        a.diagnostics(&main_url(&app)).is_empty(),
        "the diagnostic must clear when the library is restored; got {:#?}",
        a.diagnostics(&main_url(&app))
    );
    // A second refresh with no change on disk reports nothing.
    assert!(!a.refresh_from_disk());
}

#[test]
fn unopened_sibling_module_refreshes() {
    let app = build_workspace();
    let mut a = opened(&app);
    assert!(a.diagnostics(&main_url(&app)).is_empty());

    rewrite(&app.join("src/Helper.sky"), HELPER_V2);
    assert!(a.refresh_from_disk());
    let d = a.diagnostics(&main_url(&app));
    assert!(
        d.iter().any(|d| d.message.contains("suffix")),
        "`Helper.suffix` must be reported once Helper stops exposing it; got {d:#?}"
    );
}

#[test]
fn skydeps_package_refreshes() {
    let root = common::build_fixture(true);
    let mut a = Analysis::new();
    a.ensure_project_for(&common::main_path(&root));
    let text = std::fs::read_to_string(common::main_path(&root)).unwrap();
    a.open_document(common::main_url(&root), text);
    assert!(
        !a.diagnostics(&common::main_url(&root))
            .iter()
            .any(|d| d.message.contains("bar")),
        "precondition: `bar` resolves"
    );

    // `sky update` brings a version of `foo` that no longer exposes `bar`.
    rewrite(
        &root.join(".skydeps/foo/src/Foo.sky"),
        "module Foo exposing (baz)\n\n\nbaz n =\n    n + 1\n",
    );
    assert!(a.refresh_from_disk());
    let d = a.diagnostics(&common::main_url(&root));
    assert!(
        d.iter().any(|d| d.message.contains("bar")),
        "the removed export must be reported; got {d:#?}"
    );
}

#[test]
fn new_dependency_module_is_loaded() {
    let app = build_workspace();
    let mut a = opened(&app);
    // Main imports a module that does not exist yet.
    let text = MAIN
        .replace("import Helper\n", "import Helper\nimport Extra\n")
        .replace("probe =\n    Lib.greet", "probe =\n    Extra.x");
    a.open_document(main_url(&app), text.clone());
    let byte = text.find("Extra.x").unwrap() + 6;
    let before = &text[..byte];
    let pos = Position {
        line: before.matches('\n').count() as u32,
        character: (byte - before.rfind('\n').map(|i| i + 1).unwrap_or(0)) as u32,
    };
    let hover = |a: &Analysis| match a.hover(&main_url(&app), pos).map(|h| h.contents) {
        Some(HoverContents::Markup(m)) => m.value,
        _ => String::new(),
    };
    assert!(
        !hover(&a).contains("Int"),
        "precondition: `Extra.x` does not resolve yet"
    );

    rewrite(
        &app.parent().unwrap().join("lib/src/Extra.sky"),
        "module Extra exposing (x)\n\n\nx : Int\nx =\n    1\n",
    );
    assert!(a.refresh_from_disk());
    let h = hover(&a);
    assert!(
        h.contains("Int"),
        "a module added to the library must resolve; got {h:?}"
    );
}

#[test]
fn open_document_is_not_overwritten_by_disk() {
    let app = build_workspace();
    let mut a = opened(&app);
    // The editor holds an unsaved buffer of Lib (v2); the disk still has v1.
    let lib_url = Url::from_file_path(lib_file(&app)).unwrap();
    a.open_document(lib_url.clone(), LIB_V2.to_string());
    // Touch the file on disk with other text: the open buffer stays the truth.
    rewrite(
        &lib_file(&app),
        "module Lib exposing (greet)\n\n\ngreet : String\ngreet =\n    \"changed on disk\"\n",
    );
    a.refresh_from_disk();
    let h = hover_text(&a, &app, pos_of("println (greet", 10));
    assert!(
        h.contains("Int -> String"),
        "the open buffer wins over the disk; got {h:?}"
    );

    // Closing the buffer without saving: the disk text is the truth again.
    a.close_document(&lib_url);
    let h = hover_text(&a, &app, pos_of("println (greet", 10));
    assert!(
        h.contains("String") && !h.contains("Int ->"),
        "after close, the module must read the disk text; got {h:?}"
    );
}

#[test]
fn deleted_module_no_longer_resolves() {
    let app = build_workspace();
    let mut a = opened(&app);
    std::fs::remove_file(app.join("src/Helper.sky")).unwrap();
    assert!(a.refresh_from_disk());
    assert!(
        !a.diagnostics(&main_url(&app)).is_empty(),
        "a deleted module must stop resolving"
    );
}

// ---- end to end: the real server process -----------------------------------

fn bin_path() -> PathBuf {
    let mut dir = std::env::current_exe().unwrap();
    dir.pop();
    if dir.ends_with("deps") {
        dir.pop();
    }
    dir.join("sky-lsp")
}

struct Client {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Value>,
    next_id: i64,
}

impl Client {
    fn start() -> Client {
        let stdlib = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .find(|p| p.join("sky-stdlib").is_dir())
            .unwrap()
            .join("sky-stdlib");
        let mut child = Command::new(bin_path())
            .env("SKY_STDLIB_DIR", stdlib)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sky-lsp");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let pid = child.id();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(60));
            let _ = Command::new("kill").arg("-9").arg(pid.to_string()).status();
        });
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut len = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let t = line.trim_end();
                    if t.is_empty() {
                        break;
                    }
                    if let Some(v) = t.strip_prefix("Content-Length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut buf = vec![0u8; len];
                if reader.read_exact(&mut buf).is_err() {
                    return;
                }
                if let Ok(v) = serde_json::from_slice::<Value>(&buf) {
                    if tx.send(v).is_err() {
                        return;
                    }
                }
            }
        });
        Client {
            child,
            stdin,
            rx,
            next_id: 0,
        }
    }

    fn send(&mut self, msg: &Value) {
        let body = serde_json::to_string(msg).unwrap();
        write!(self.stdin, "Content-Length: {}\r\n\r\n{}", body.len(), body).unwrap();
        self.stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let msg = self
                .rx
                .recv_timeout(left)
                .expect("timed out awaiting response");
            if msg.get("id").and_then(Value::as_i64) == Some(id) {
                return msg.get("result").cloned().unwrap_or(Value::Null);
            }
        }
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(&json!({"jsonrpc":"2.0","method":method,"params":params}));
    }

    /// Wait (up to `max`) for a diagnostics publish for `uri` that satisfies
    /// `want` on its diagnostic count.
    fn await_diagnostics(&self, uri: &str, max: Duration, want: impl Fn(usize) -> bool) -> bool {
        let deadline = Instant::now() + max;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let Ok(msg) = self.rx.recv_timeout(left) else {
                return false;
            };
            if msg.get("method").and_then(Value::as_str) != Some("textDocument/publishDiagnostics")
            {
                continue;
            }
            let p = &msg["params"];
            if p["uri"].as_str() != Some(uri) {
                continue;
            }
            let n = p["diagnostics"].as_array().map(|a| a.len()).unwrap_or(0);
            if want(n) {
                return true;
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn server_republishes_after_dependency_changes_on_disk() {
    let app = build_workspace();
    let main_uri = main_url(&app).to_string();
    let mut c = Client::start();
    let root_uri = Url::from_file_path(&app).unwrap().to_string();
    c.request(
        "initialize",
        json!({"processId": null, "rootUri": root_uri, "capabilities": {}}),
    );
    c.notify("initialized", json!({}));
    c.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": main_uri, "languageId": "sky", "version": 1, "text": MAIN}}),
    );
    assert!(
        c.await_diagnostics(&main_uri, Duration::from_secs(20), |n| n == 0),
        "precondition: Main opens clean"
    );

    // The library changes on disk; the editor sends NOTHING. The server must
    // notice by itself and republish Main's diagnostics.
    rewrite(&lib_file(&app), LIB_V2);
    assert!(
        c.await_diagnostics(&main_uri, Duration::from_secs(20), |n| n > 0),
        "the server must republish Main's diagnostics after the library changed"
    );
    let pos = pos_of("println (greet", 10);
    let hover = c.request(
        "textDocument/hover",
        json!({"textDocument": {"uri": main_uri}, "position": {"line": pos.line, "character": pos.character}}),
    );
    let h = hover["contents"]["value"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(
        h.contains("Int -> String"),
        "hover must show the new signature; got {h:?}"
    );

    // Restored, and announced through didChangeWatchedFiles: the error clears.
    rewrite(&lib_file(&app), LIB_V1);
    let lib_uri = Url::from_file_path(lib_file(&app)).unwrap().to_string();
    c.notify(
        "workspace/didChangeWatchedFiles",
        json!({"changes": [{"uri": lib_uri, "type": 2}]}),
    );
    assert!(
        c.await_diagnostics(&main_uri, Duration::from_secs(20), |n| n == 0),
        "the diagnostic must clear once the library is restored"
    );
}

#[test]
fn server_republishes_dependents_when_an_open_library_changes() {
    let app = build_workspace();
    let main_uri = main_url(&app).to_string();
    let lib_uri = Url::from_file_path(lib_file(&app)).unwrap().to_string();
    let mut c = Client::start();
    let root_uri = Url::from_file_path(&app).unwrap().to_string();
    c.request(
        "initialize",
        json!({"processId": null, "rootUri": root_uri, "capabilities": {}}),
    );
    c.notify("initialized", json!({}));
    c.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": main_uri, "languageId": "sky", "version": 1, "text": MAIN}}),
    );
    c.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": lib_uri, "languageId": "sky", "version": 1, "text": LIB_V1}}),
    );
    assert!(c.await_diagnostics(&main_uri, Duration::from_secs(20), |n| n == 0));

    // Edit the library in the editor (not saved): Main must be re-checked.
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": lib_uri, "version": 2}, "contentChanges": [{"text": LIB_V2}]}),
    );
    assert!(
        c.await_diagnostics(&main_uri, Duration::from_secs(20), |n| n > 0),
        "an edit to an open library must republish the open documents that import it"
    );
}
