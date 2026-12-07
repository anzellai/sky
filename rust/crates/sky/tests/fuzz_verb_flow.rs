//! End-to-end coverage for `sky fuzz` — the model-based no-panic fuzzer.
//!
//! The unit tests in `project::build::offline_db_plan_tests` gate the DB-plan
//! CLASSIFICATION without a Go toolchain. This file is the e2e leg: it drives the
//! real `sky` binary through the whole `generate_model_fuzz -> build -> run under
//! test mode` path, so the properties asserted are the ones a user gets.
//!
//! Two properties, both regressions:
//!
//!   * A real DB-backed SQLite app FUZZES OFFLINE. The substrate used to force
//!     `SKY_EMBED_POSTGRES` onto ANY `[database]` project; a SQLite app carries a
//!     compiled `<PREFIX>_DB_PATH`, and embed + a DSN is a conflict the runtime
//!     REFUSES, so the app never booted and `sky fuzz` FAILED before folding a
//!     single Msg (found by an adversarial Judge on `examples/12-skyvote`). The
//!     engine now decides the plan: a SQLite app has its path redirected to a
//!     scratch file instead.
//!
//!   * The net actually CATCHES a bug. A `sky fuzz` that reports PASS on an app
//!     whose `update` panics is worthless. An app whose branch hits a classified
//!     `DivisionByZero` must FAIL with a non-zero exit — otherwise the whole
//!     feature is vacuous.
//!
//! When no Go toolchain is discoverable the live gate FAILS (naming what to
//! install) rather than skipping; `SKY_LIVE_TESTS=skip` is the one opt-out.

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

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

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sky-fuzzverb-{tag}-{}-{}",
        (u64::from(std::process::id()) << 32) | {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        },
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    dir
}

/// Scaffold a minimal Sky.Spa app. `sky_toml` and the `Main.sky` body are given
/// so each test controls the `[database]` block and the `update`.
fn project(tag: &str, sky_toml: &str, main_body: &str) -> PathBuf {
    let dir = scratch(tag);
    std::fs::write(dir.join("sky.toml"), sky_toml).unwrap();
    std::fs::write(dir.join("src").join("Main.sky"), main_body).unwrap();
    dir
}

/// Run `sky fuzz src/Main.sky --iters N` from `dir` with `DATABASE_URL` cleared
/// (so the offline-DB substrate is what provisions any database). Returns
/// (exit, stdout+stderr).
fn run_fuzz(dir: &Path, iters: u32) -> (i32, String) {
    let out = Command::new(SKY)
        .arg("fuzz")
        .arg("src/Main.sky")
        .arg("--iters")
        .arg(iters.to_string())
        .current_dir(dir)
        .env_remove("DATABASE_URL")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn sky fuzz");
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.code().unwrap_or(-1), s)
}

const SQLITE_TOML: &str =
    "name = \"fuzzsqlite\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n\
     [source]\nroot = \"src\"\n\n\
     [database]\ndriver = \"sqlite\"\npath = \"app.db\"\n";

const CLEAN_APP: &str = "module Main exposing (main)\n\n\
     import Sky.Core.Prelude exposing (..)\n\
     import Sky.Core.String as String\n\
     import Std.Spa as Spa\n\
     import Std.Cmd as Cmd\n\
     import Std.Sub as Sub\n\
     import Std.Ui as Ui\n\
     import Std.Html exposing (Html)\n\n\n\
     type alias Model =\n    { n : Int }\n\n\n\
     type Msg\n    = Bump\n    | Reset\n    | SetTo Int\n\n\n\
     init : () -> ( Model, Cmd Msg )\n\
     init _ =\n    ( { n = 0 }, Cmd.none )\n\n\n\
     update : Msg -> Model -> ( Model, Cmd Msg )\n\
     update msg model =\n    case msg of\n        \
     Bump ->\n            ( { model | n = model.n + 1 }, Cmd.none )\n\n        \
     Reset ->\n            ( { model | n = 0 }, Cmd.none )\n\n        \
     SetTo k ->\n            ( { model | n = k }, Cmd.none )\n\n\n\
     view : Model -> Html Msg\n\
     view model =\n    Ui.layout [] (Ui.column [] [ Ui.text (String.fromInt model.n) ])\n\n\n\
     subscriptions : Model -> Sub Msg\n\
     subscriptions _ =\n    Sub.none\n\n\n\
     main : Task Error ()\n\
     main =\n    Spa.app (Spa.config { init = init, update = update, view = view, subscriptions = subscriptions })\n";

/// A branch that hits a well-typed but classified `DivisionByZero`. The fuzzer
/// must catch it.
const PANIC_APP: &str = "module Main exposing (main)\n\n\
     import Sky.Core.Prelude exposing (..)\n\
     import Sky.Core.String as String\n\
     import Std.Spa as Spa\n\
     import Std.Cmd as Cmd\n\
     import Std.Sub as Sub\n\
     import Std.Ui as Ui\n\
     import Std.Html exposing (Html)\n\n\n\
     type alias Model =\n    { n : Int, r : Float }\n\n\n\
     type Msg\n    = Bump\n    | Boom\n\n\n\
     init : () -> ( Model, Cmd Msg )\n\
     init _ =\n    ( { n = 0, r = 0.0 }, Cmd.none )\n\n\n\
     update : Msg -> Model -> ( Model, Cmd Msg )\n\
     update msg model =\n    case msg of\n        \
     Bump ->\n            ( { model | n = model.n + 1 }, Cmd.none )\n\n        \
     Boom ->\n            ( { model | r = 1.0 / (model.r - model.r) }, Cmd.none )\n\n\n\
     view : Model -> Html Msg\n\
     view model =\n    Ui.layout [] (Ui.column [] [ Ui.text (String.fromInt model.n) ])\n\n\n\
     subscriptions : Model -> Sub Msg\n\
     subscriptions _ =\n    Sub.none\n\n\n\
     main : Task Error ()\n\
     main =\n    Spa.app (Spa.config { init = init, update = update, view = view, subscriptions = subscriptions })\n";

/// A real DB-backed SQLite app fuzzes offline: the substrate redirects its path
/// to a scratch file instead of forcing embedded Postgres (which would collide
/// with the compiled `SKY_DB_PATH` and FAIL before any Msg is folded).
#[test]
fn sqlite_db_app_fuzzes_offline() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = project("sqlite", SQLITE_TOML, CLEAN_APP);
    let (code, out) = run_fuzz(&dir, 60);

    assert!(
        !out.contains("will not choose between them") && !out.contains("SKY_EMBED_POSTGRES"),
        "a SQLite app must NOT be forced onto embedded Postgres; output:\n{out}"
    );
    assert_eq!(
        code, 0,
        "a SQLite DB app must fuzz offline and PASS; output:\n{out}"
    );
    assert!(out.contains("no unclassified panic"), "output:\n{out}");
    // The run must be ephemeral: never touch the project's real database file.
    assert!(
        !dir.join("app.db").exists(),
        "the fuzz run wrote the project's real DB file instead of a scratch one"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The converse — the net must catch a bug. An app whose branch divides by zero
/// must FAIL with a non-zero exit, or `sky fuzz` PASS means nothing.
#[test]
fn a_panicking_update_fails_the_fuzz() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let toml = "name = \"fuzzpanic\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n\
         [source]\nroot = \"src\"\n";
    let dir = project("panic", toml, PANIC_APP);
    let (code, out) = run_fuzz(&dir, 200);

    assert_ne!(
        code, 0,
        "an app whose update panics MUST fail the fuzz; a PASS here means the net \
         is vacuous. output:\n{out}"
    );
    assert!(
        out.contains("FAIL") && out.contains("DivisionByZero"),
        "the failure must be reported as a caught panic; output:\n{out}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Run `sky fuzz src/Main.sky --target <t> --iters N`. Same as [`run_fuzz`] but
/// carries the target that selects the app shape (and, for a Sky.Spa client
/// target, adds the differential split oracle).
fn run_fuzz_target(dir: &Path, iters: u32, target: &str) -> (i32, String) {
    let out = Command::new(SKY)
        .arg("fuzz")
        .arg("src/Main.sky")
        .arg("--target")
        .arg(target)
        .arg("--iters")
        .arg(iters.to_string())
        .current_dir(dir)
        .env_remove("DATABASE_URL")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn sky fuzz --target");
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.code().unwrap_or(-1), s)
}

/// `--target web:app` routes into the differential split oracle. On a PURE-CLIENT
/// Spa app (no server branch has an effect, so there is no `/_rpc` round-trip to
/// diff) the oracle has nothing to prove. That is NOT a failure: the model net
/// still ran and passed, so `sky fuzz` must exit 0 and NOTE that the oracle did
/// not run. A regression guard — the oracle used to treat "no runnable harness"
/// as a hard failure, which would spuriously fail a legitimate client-only app.
#[test]
fn spa_client_target_routes_into_the_oracle_and_no_op_is_not_a_failure() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let toml = "name = \"fuzzspatarget\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n\
         [source]\nroot = \"src\"\n";
    let dir = project("spatarget", toml, CLEAN_APP);
    let (code, out) = run_fuzz_target(&dir, 40, "web:app");

    assert_eq!(
        code, 0,
        "a clean client-only Spa app must PASS under --target web:app; the split \
         oracle having nothing to diff is not a failure. output:\n{out}"
    );
    assert!(
        out.contains("model net PASS"),
        "the model net must run and pass regardless of target; output:\n{out}"
    );
    assert!(
        out.contains("split oracle"),
        "--target web:app must route into the split oracle path (not report the \
         target has no split); output:\n{out}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A flag's value is not the entry file: `sky fuzz --target web:app <file>`
/// read `web:app` as the file ("sky: no such file: web:app"), so the
/// documented flags worked only after the file. Toolchain-free: the entry here
/// does not exist, and the error must name it.
#[test]
fn flag_values_before_the_entry_are_not_read_as_the_entry() {
    let dir = scratch("flagorder");
    let out = Command::new(SKY)
        .args([
            "fuzz", "--target", "web:app", "--iters", "5", "--seed", "3", "nope.sky",
        ])
        .current_dir(&dir)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn sky fuzz");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.status.success(), "{text}");
    assert!(
        text.contains("nope.sky") && !text.contains("no such file: web:app"),
        "the entry is `nope.sky`, not a flag's value:\n{text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The differential split oracle applies to server arms that match inside
/// their Msg arguments (v0.27.0). `tests/fixtures/spa-arm-patterns` has a
/// server arm of every pattern shape, with client arms of the same
/// constructors between them. The harness keeps the `case` order, diffs each
/// server arm through the split's wire (the whole argument, positionally) and
/// does not diff a client arm. `Any` performs into `Reported`, a client arm: since
/// v0.27.0 that continuation runs in the client (a follow-up), not in a server
/// chain, so `Any` is an ordinary route and is diffed too.
#[test]
fn the_split_oracle_diffs_server_arms_that_match_inside_their_arguments() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-arm-patterns");
    let dir = scratch("armpatterns");
    std::fs::copy(fixture.join("sky.toml"), dir.join("sky.toml")).unwrap();
    std::fs::copy(fixture.join("src/Main.sky"), dir.join("src/Main.sky")).unwrap();
    let (code, text) = run_fuzz_target(&dir, 200, "web:app");
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("7 checkable branch(es): Report, Pick, Named, Pair, Take, Wrap, Any")
            && text.contains("split oracle PASS"),
        "the oracle must diff every non-chaining server route:\n{text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A Model field whose type has ONE value cannot vary, so the oracle's
/// variety check leaves it out. `tests/fixtures/spa-one-page` has a `page`
/// type of one constructor (`type Page = HomePage`): the oracle used to fail
/// it ("model field `page` took one value over every generated model"), and
/// passed the same app with a second constructor (Judge 6).
#[test]
fn a_one_constructor_page_type_passes_the_split_oracle() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-one-page");
    let dir = scratch("onepage");
    std::fs::copy(fixture.join("sky.toml"), dir.join("sky.toml")).unwrap();
    std::fs::copy(fixture.join("src/Main.sky"), dir.join("src/Main.sky")).unwrap();
    let (code, text) = run_fuzz_target(&dir, 200, "web:app");
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("split oracle PASS") && !text.contains("took one value"),
        "{text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `sky fuzz --forge` counts an arm that reaches a guarded family no span or
/// kernel counts (v0.33.0). `Reveal` reads a server secret (and hashes it,
/// which is a pure, client-safe kernel): the `Secret` family, which the
/// backend's own plumbing also calls on every request, so the runtime cannot
/// count it at the kernel.
/// The split now passes the arm's Msg through the `spaForgeArm_` marker
/// before `update`, and the forge counts the arm. Before, the run reported
/// `0 server effect(s) counted`, so an unguarded arm that reached them was
/// invisible to every forge check.
#[test]
fn forge_counts_an_arm_that_reaches_a_server_secret() {
    let toml = "name = \"forgearm\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n[source]\nroot = \"src\"\n";
    let main = "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.String as String\n\
         import Sky.Core.Secret as Secret\n\
         import Sky.Core.Crypto as Crypto\n\
         import Std.App as App\n\
         import Std.Cmd as Cmd\n\
         import Std.Sub as Sub\n\
         import Std.Ui as Ui exposing (Element)\n\n\n\
         type alias Model =\n    { n : Int }\n\n\n\
         type Msg\n    = Reveal\n\n\n\
         init : () -> ( Model, Cmd Msg )\n\
         init _ =\n    ( { n = 0 }, Cmd.none )\n\n\n\
         update : Msg -> Model -> ( Model, Cmd Msg )\n\
         update msg model =\n    case msg of\n\n        \
         Reveal ->\n            ( { model | n = String.length (Crypto.sha256 (Secret.reveal (Secret.fromEnv \"FORGE_ARM_KEY\"))) }, Cmd.none )\n\n\n\
         view : Model -> Element Msg\n\
         view model =\n    Ui.column [] [ Ui.text (String.fromInt model.n), Ui.button [] { onPress = Just Reveal, label = Ui.text \"reveal\" } ]\n\n\n\
         app =\n    App.app\n        { init = init\n        , update = update\n        , view = view\n        , subscriptions = \\_ -> Sub.none\n        }\n        \
         |> App.withNotFound ()\n\n\n\
         main =\n    App.run app\n";
    let dir = project("forge-arm", toml, main);
    let out = Command::new(SKY)
        .args([
            "fuzz",
            "--target",
            "web:app",
            "--forge",
            "--iters",
            "1",
            "--forge-budget",
            "240",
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
    let backend = std::fs::read_to_string(dir.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .or_else(|_| {
            // The forge's build directory is an implementation detail: find the
            // generated backend wherever the build put it.
            fn find(d: &Path) -> Option<PathBuf> {
                for e in std::fs::read_dir(d).ok()? {
                    let p = e.ok()?.path();
                    if p.is_dir() {
                        if let Some(f) = find(&p) {
                            return Some(f);
                        }
                    } else if p.ends_with(".split/backend/src/Main.sky") {
                        return Some(p);
                    }
                }
                None
            }
            find(&dir)
                .map(std::fs::read_to_string)
                .unwrap_or_else(|| Ok(String::new()))
        })
        .unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.status.success(), "the forge run must pass:\n{text}");
    let counted: u64 = text
        .lines()
        .find_map(|l| {
            let rest = l.strip_prefix("sky fuzz --forge: ")?;
            let (_, after) = rest.split_once(" request(s), ")?;
            after.split_whitespace().next()?.parse().ok()
        })
        .unwrap_or_else(|| panic!("no forge summary line:\n{text}"));
    assert!(
        counted > 0,
        "the arm reaching a server secret must be counted, got {counted}:\n{text}"
    );
    assert!(
        backend.contains("update (spaForgeArm_ \"Reveal\" \"Secret\" Reveal) m"),
        "the split marks the arm with its guarded families:\n{backend}"
    );
}
