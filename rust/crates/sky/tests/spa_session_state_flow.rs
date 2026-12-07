//! #374 `Std.Session`: explicit server-only state for each session.
//!
//! * Without `App.withSessionState` the generated Sky.Spa backend is byte
//!   for byte the golden beside the fixture (first written by the compiler
//!   of the commit before Std.Session, rewritten in v0.33.0 when the backend
//!   gained the Sky.Spa reach checks) and names no session state.
//! * With it, every RPC, SSR page, init RPC, sign-out and `App.api` handler
//!   runs in the request's session state scope, `main` boots the state, and
//!   the trust report names the state and what each arm does with it.
//! * The build refuses the state in the model, a client-run `view` that
//!   reaches it, a secret in the model, and a terminal target.
//!
//! The split tests run `sky spa-split` only (no `go build`).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const SKY: &str = env!("CARGO_BIN_EXE_sky");

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// A copy of fixture `name` in a scratch dir, with `edits` applied to
/// `src/Main.sky` (each `from` must occur exactly once).
fn copy(name: &str, tag: &str, edits: &[(&str, &str)]) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "sky-374-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let from = fixtures().join(name);
    std::fs::copy(from.join("sky.toml"), dir.join("sky.toml")).unwrap();
    let mut src = std::fs::read_to_string(from.join("src/Main.sky")).unwrap();
    for (a, b) in edits {
        assert_eq!(src.matches(a).count(), 1, "`{a}` must occur once");
        src = src.replace(a, b);
    }
    std::fs::write(dir.join("src/Main.sky"), src).unwrap();
    dir
}

fn split(dir: &Path) -> Output {
    Command::new(SKY)
        .current_dir(dir)
        .args(["spa-split", "src/Main.sky", "--out", "out"])
        .output()
        .expect("run sky spa-split")
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn backend(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("out/backend/src/Main.sky")).unwrap()
}

#[test]
fn without_the_builder_the_backend_is_byte_identical() {
    let dir = copy("spa-session-state-plain", "plain", &[]);
    let o = split(&dir);
    assert!(o.status.success(), "{}", text(&o));
    let golden =
        std::fs::read_to_string(fixtures().join("spa-session-state-plain/backend.golden")).unwrap();
    let got = backend(&dir);
    assert!(
        got == golden,
        "the backend of an app without App.withSessionState changed:\n{}",
        first_diff(&golden, &got)
    );
    assert!(!got.contains("sessionState") && !got.contains("spaStateScope_"));
    let report = std::fs::read_to_string(dir.join("sky-out/spa-trust.txt")).unwrap();
    assert!(!report.contains("session state"), "{report}");
    let _ = std::fs::remove_dir_all(&dir);
}

fn first_diff(a: &str, b: &str) -> String {
    for (i, (x, y)) in a.lines().zip(b.lines()).enumerate() {
        if x != y {
            return format!("line {}:\n  golden: {x}\n  now:    {y}", i + 1);
        }
    }
    format!(
        "lengths differ: {} vs {} lines",
        a.lines().count(),
        b.lines().count()
    )
}

#[test]
fn with_the_builder_every_handler_is_scoped_and_main_boots_the_state() {
    let dir = copy("spa-session-state", "on", &[]);
    let o = split(&dir);
    assert!(o.status.success(), "{}", text(&o));
    let t = text(&o);
    // The arms that call Session run on the server (Session is an effect).
    assert!(t.contains("server branches (→ RPC): Add, Show"), "{t}");
    let b = backend(&dir);
    assert!(
        b.contains("SpaFfi_.kernel \"Spa_sessionStateScope\""),
        "{b}"
    );
    assert!(
        b.contains("SpaServer_.rpc \"POST /_rpc/Add\" (spaStateScope_ False addHandler)"),
        "{b}"
    );
    assert!(
        b.contains("SpaServer_.rpc \"POST /_rpc/Show\" (spaStateScope_ False showHandler)"),
        "{b}"
    );
    // Every route that runs a handler is scoped; the static routes are not.
    for line in b.lines().filter(|l| l.contains("SpaServer_.rpc ")) {
        assert!(
            line.contains("(spaStateScope_ False "),
            "unscoped route: {line}"
        );
    }
    for line in b.lines().filter(|l| l.contains("spaPageRoute_ \"")) {
        assert!(
            line.contains("(spaStateScope_ True ssrHandler)"),
            "unscoped page: {line}"
        );
    }
    for line in b
        .lines()
        .filter(|l| l.contains("SpaServer_.staticNotFound"))
    {
        assert!(
            line.contains("(spaStateScope_ True "),
            "unscoped fallback: {line}"
        );
    }
    // The handler's task is built inside the scope.
    assert!(b.contains("SpaTask_.lazy (\\_ -> handler req)"), "{b}");
    // Boot: the store opens and the state turns on.
    assert!(b.contains("spaSessionBoot_ True"), "{b}");
    assert!(b.contains("spaSessionStateBoot_ ()"), "{b}");
    assert!(b.contains("SpaFfi_.kernel \"Spa_sessionStateBoot\""), "{b}");
    // The state never gets a wire codec: the Shared module names no Basket
    // codec for a request or an answer.
    let shared = std::fs::read_to_string(dir.join("out/shared/Shared.sky")).unwrap_or_default();
    assert!(!shared.contains("ReqCodec") || !shared.contains("items : List String, coupon"));
    // The trust report.
    let report = std::fs::read_to_string(dir.join("sky-out/spa-trust.txt")).unwrap();
    assert!(
        report.contains(
            "session state (server only, never sent to the browser): Basket, store set at run time \
             (SKY_LIVE_STORE; a SQLite file in the data dir when unset)"
        ),
        "{report}"
    );
    let arm = |ctor: &str| -> String {
        let at = report
            .find(&format!("\n  {ctor}\n"))
            .unwrap_or_else(|| panic!("{report}"));
        report[at..]
            .lines()
            .find(|l| l.contains("session state:"))
            .unwrap()
            .trim()
            .to_string()
    };
    assert_eq!(arm("Add"), "session state: writes", "{report}");
    assert_eq!(arm("Show"), "session state: reads", "{report}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_state_in_the_model_is_refused() {
    let dir = copy(
        "spa-session-state",
        "model",
        &[
            (
                "    , note : String\n",
                "    , note : String\n    , cart : Basket\n",
            ),
            (
                "( { count = 0, note = \"\" }, Cmd.none )",
                "( { count = 0, note = \"\", cart = { items = [], coupon = \"\" } }, Cmd.none )",
            ),
        ],
    );
    let o = split(&dir);
    let t = text(&o);
    assert!(!o.status.success(), "{t}");
    assert!(
        t.contains("E2020") && t.contains("the model holds the session state"),
        "{t}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_view_that_reaches_the_state_is_refused_naming_the_place() {
    let dir = copy(
        "spa-session-state",
        "view",
        &[(
            "view model =\n    Ui.column",
            "view model =\n    let\n        _ =\n            Session.get basket\n    in\n    Ui.column",
        )],
    );
    let o = split(&dir);
    let t = text(&o);
    assert!(!o.status.success(), "{t}");
    assert!(
        t.contains("src/Main.sky, the definition `view`") && t.contains("Session.get"),
        "{t}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn subscriptions_that_reach_the_state_are_refused_naming_the_place() {
    let dir = copy(
        "spa-session-state",
        "subs",
        &[("subscriptions = \\_ -> Sub.none", "subscriptions = subs")],
    );
    let src = std::fs::read_to_string(dir.join("src/Main.sky")).unwrap();
    std::fs::write(
        dir.join("src/Main.sky"),
        format!(
            "{src}\n\nsubs : Model -> Sub Msg\nsubs _ =\n    let\n        _ =\n            Session.get basket\n    in\n    Sub.none\n"
        ),
    )
    .unwrap();
    let o = split(&dir);
    let t = text(&o);
    assert!(!o.status.success(), "{t}");
    assert!(
        t.contains("the definition `subs`") && t.contains("runs in the browser"),
        "{t}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_secret_in_the_model_is_refused_with_the_session_state_fix() {
    let dir = copy(
        "spa-session-state",
        "secret",
        &[
            (
                "import Std.Sub as Sub\n",
                "import Std.Sub as Sub\nimport Sky.Core.Secret as Secret exposing (Secret)\n",
            ),
            (
                "    , note : String\n",
                "    , note : String\n    , token : Maybe Secret\n",
            ),
            (
                "( { count = 0, note = \"\" }, Cmd.none )",
                "( { count = 0, note = \"\", token = Nothing }, Cmd.none )",
            ),
        ],
    );
    let o = split(&dir);
    let t = text(&o);
    assert!(
        !o.status.success(),
        "a secret in the model must be refused:\n{t}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_terminal_target_is_refused() {
    let dir = copy("spa-session-state", "terminal", &[]);
    for t in ["terminal:cli", "terminal:tui"] {
        let o = Command::new(SKY)
            .current_dir(&dir)
            .args(["check", "--target", t, "src/Main.sky"])
            .output()
            .expect("run sky check");
        let msg = text(&o);
        assert!(!o.status.success(), "{t}: {msg}");
        assert!(
            msg.contains("cannot build an app that uses `Std.Session`"),
            "{t}: {msg}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
