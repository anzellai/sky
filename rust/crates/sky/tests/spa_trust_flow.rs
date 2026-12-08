//! v0.33.0: the Sky.Spa trust checks (docs/skyspa/auto-split.md §7, §30)
//! and the trust report.
//!
//! An app that builds for Sky.Live builds for `web:app` with no extra
//! builder: no trust check fails the build (P2).
//!
//! * A callable server arm that reaches the database, a server secret,
//!   `Std.Auth`, server-side `Http`, email or server files with no
//!   `App.withGuard` builds with the warning `[W1100]`.
//! * A model field a server arm reads arrives from the client's request. A
//!   field only server code fills is a signed value the backend checks at
//!   run time (§30). A field of the session's identity type that only client
//!   code writes warns `[W1102]`; a declared session no server arm writes
//!   warns `[W1104]`.
//! * `App.withPublicRpc` and `App.withClientInput` are no-ops that warn
//!   `[W1105]`.
//! * A client arm that computes a value a server arm reads is promoted: it
//!   runs on the server, on verified values, as Sky.Live runs it.
//! * The split writes `sky-out/spa-trust.txt`: per arm the client fields it
//!   reads, the callable Msgs, and the model fields shipped to the browser.
//!
//! The tests run `sky spa-split` only (no `go build`), so they need no Go
//! toolchain.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const SKY: &str = env!("CARGO_BIN_EXE_sky");

fn scratch(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "sky-p10b-trust-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ))
}

fn project(tag: &str, main_sky: &str) -> PathBuf {
    let dir = scratch(tag);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        format!(
            "name = \"{tag}\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n[source]\nroot = \"src\"\n"
        ),
    )
    .unwrap();
    std::fs::write(dir.join("src/Main.sky"), main_sky).unwrap();
    dir
}

fn split(dir: &Path) -> Output {
    let out = dir.join("split-out");
    Command::new(SKY)
        .current_dir(dir)
        .args([
            "spa-split",
            dir.join("src/Main.sky").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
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

fn passes(tag: &str, src: &str) -> PathBuf {
    let dir = project(tag, src);
    let o = split(&dir);
    assert!(
        o.status.success(),
        "{tag}: the split must pass:\n{}",
        text(&o)
    );
    dir
}

/// The split passes; its output.
fn warns(tag: &str, src: &str) -> String {
    let dir = project(tag, src);
    let o = split(&dir);
    let t = text(&o);
    assert!(o.status.success(), "{tag}: the split must pass:\n{t}");
    let _ = std::fs::remove_dir_all(&dir);
    t
}

/// An `App.app` with:
/// * `LogIn`: a server arm (it reads `System.getenvOr`) that writes `user`;
/// * `Fetch`: a server arm that reaches server-side `Http`;
/// * `Load`: a server arm that writes `owner`;
/// * `Echo`: a server arm that reads `owner` back;
/// * `Delete`: a server arm that reads `user` (the identity);
/// * `Typed` / `Save`: `draft` is written only in the client, and `Save`
///   reads it on the server.
///
/// `extra` holds the builder lines under test; `arms` picks the arms.
fn app(arms: &[&str], extra: &str) -> String {
    let all = [
        (
            "LogIn",
            "        LogIn ->\n            ( { model | user = Just { id = System.getenvOr \"UID\" \"u1\" } }, Cmd.none )\n",
        ),
        (
            "Fetch",
            "        Fetch ->\n            ( model, Cmd.perform (Http.get \"https://example.test/x\") Fetched )\n\n        Fetched _ ->\n            ( model, Cmd.none )\n",
        ),
        (
            "Load",
            "        Load ->\n            ( { model | owner = System.getenvOr \"OWNER\" \"o\" }, Cmd.none )\n",
        ),
        (
            "Echo",
            "        Echo ->\n            ( { model | note = model.owner ++ System.getenvOr \"S\" \"\" }, Cmd.none )\n",
        ),
        (
            "Delete",
            "        Delete ->\n            ( { model | note = idOf model.user ++ System.getenvOr \"S\" \"\" }, Cmd.none )\n",
        ),
        (
            "ReadFile",
            "        ReadFile ->\n            ( model, Cmd.perform (File.readFile \"notes.txt\") FileRead )\n\n        FileRead _ ->\n            ( model, Cmd.none )\n",
        ),
        (
            "SendInvite",
            "        SendInvite ->\n            ( model, Cmd.perform (Email.send (Email.Resend (Secret.fromEnv \"RESEND_API_KEY\")) (Email.defaultMessage { from = \"a@example.test\", to = [ model.draft ], subject = \"Hi\" })) InviteSent )\n\n        InviteSent _ ->\n            ( model, Cmd.none )\n",
        ),
        (
            "Save",
            "        Typed s ->\n            ( { model | draft = s }, Cmd.none )\n\n        Save ->\n            ( { model | note = model.draft ++ System.getenvOr \"S\" \"\" }, Cmd.none )\n",
        ),
    ];
    let mut body = String::new();
    for (name, arm) in all {
        if arms.contains(&name) {
            body.push('\n');
            body.push_str(arm);
        }
    }
    format!(
        r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error as Error exposing (Error)
import Sky.Core.File as File
import Sky.Core.Http as Http
import Sky.Core.System as System
import Std.App as App
import Std.Cmd as Cmd
import Sky.Core.Secret as Secret
import Std.Email as Email
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)


type alias User =
    {{ id : String }}


type alias Model =
    {{ user : Maybe User
    , owner : String
    , draft : String
    , note : String
    }}


type Msg
    = LogIn
    | Fetch
    | Fetched (Result Error Http.HttpResponse)
    | Load
    | Echo
    | Delete
    | Typed String
    | Save
    | ReadFile
    | FileRead (Result Error String)
    | SendInvite
    | InviteSent (Result Error String)
    | Noop


idOf : Maybe User -> String
idOf u =
    case u of
        Just x ->
            x.id

        Nothing ->
            ""


init : () -> ( Model, Cmd Msg )
init _ =
    ( {{ user = Nothing, owner = "", draft = "", note = "" }}, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
{body}
        _ ->
            ( model, Cmd.none )


guard : Msg -> Model -> Result Error ()
guard _ model =
    case model.user of
        Just _ ->
            Ok ()

        Nothing ->
            Err Error.permissionDenied


view : Model -> Element Msg
view model =
    Ui.column [] [ Ui.text model.note ]


app =
    App.app
        {{ init = init
        , update = update
        , view = view
        , subscriptions = \_ -> Sub.none
        }}
        |> App.withNotFound ()
{extra}

main =
    App.run app
"#
    )
}

#[test]
fn an_unguarded_http_arm_builds_and_warns_w1100() {
    let t = warns("authz", &app(&["Fetch"], ""));
    assert!(
        t.contains("[W1100] the server arm `Fetch` reaches server-side Http"),
        "{t}"
    );
    assert!(t.contains("|> App.withGuard guard"), "{t}");
    assert!(!t.contains("withPublicRpc"), "{t}");
}

/// Server files, email: guarded effect families. With no guard the arm builds
/// with `[W1100]`; with a guard the warning goes.
#[test]
fn an_unguarded_file_or_email_arm_warns_and_a_guard_does_not() {
    let t = warns("authz-file", &app(&["ReadFile"], ""));
    assert!(
        t.contains("[W1100] the server arm `ReadFile` reaches server files (Std.File)"),
        "{t}"
    );
    let t = warns("authz-email", &app(&["SendInvite"], ""));
    assert!(
        t.contains("[W1100] the server arm `SendInvite` reaches email sent with the server's credentials (Std.Email)"),
        "{t}"
    );
    for (tag, arms) in [
        ("file-guarded", ["ReadFile", "LogIn"]),
        ("email-guarded", ["SendInvite", "LogIn"]),
        ("guarded", ["Fetch", "LogIn"]),
    ] {
        let t = warns(
            tag,
            &app(
                &arms,
                "        |> App.withGuard guard\n        |> App.withSession \"user\"\n",
            ),
        );
        assert!(!t.contains("[W1100]"), "{tag}: {t}");
    }
}

/// The two v0.33.0 list builders still compile and do nothing (the `[W1105]`
/// warning comes from the lowering lint, `project/tests/sql_and_hash_lint.rs`).
#[test]
fn the_deprecated_list_builders_build_and_have_no_effect() {
    let t = warns(
        "w1105",
        &app(
            &["Fetch", "Save"],
            "        |> App.withPublicRpc [ \"Fetch\", \"NotAMsg\" ]\n        |> App.withClientInput [ \"Save\" ]\n",
        ),
    );
    // No effect: the unguarded arm still warns.
    assert!(t.contains("[W1100] the server arm `Fetch`"), "{t}");
}

/// `src` with a view that sends each of `msgs` (one button each). A server
/// Msg nothing builds is refused with 400 before its arm runs, so its reads
/// make no signed value (v0.33.0).
fn sending(src: String, msgs: &[&str]) -> String {
    let buttons: String = msgs
        .iter()
        .map(|m| format!(", Ui.button [] {{ onPress = Just {m}, label = Ui.text \"{m}\" }}"))
        .collect();
    let out = src.replace(
        "    Ui.column [] [ Ui.text model.note ]",
        &format!("    Ui.column [] [ Ui.text model.note{buttons} ]"),
    );
    assert_ne!(out, src, "the view line must be present");
    out
}

/// `user` is written by the server (`LogIn`) and read back by `Delete` from
/// the request. Before P2 the build failed; now the backend checks the
/// value's tag (§30): it is a signed value.
#[test]
fn a_server_written_identity_read_back_is_a_signed_value() {
    let dir = passes(
        "forged",
        &sending(app(&["LogIn", "Delete"], ""), &["LogIn", "Delete"]),
    );
    let report = std::fs::read_to_string(dir.join("sky-out/spa-trust.txt")).unwrap();
    assert!(
        report.contains("  user: source ") && report.contains(", tagged by the server"),
        "{report}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    // Named as the session, it is read from the signed cookie.
    let dir = passes(
        "forged-session",
        &app(
            &["LogIn", "Delete"],
            "        |> App.withSession \"user\"\n",
        ),
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_client_only_field_builds_and_is_not_a_signed_value() {
    let t = warns("client-only", &app(&["Save"], ""));
    assert!(!t.contains("[W1108]") && !t.contains("[W1102]"), "{t}");
}

#[test]
fn a_server_written_echo_is_a_signed_value() {
    let dir = passes(
        "echo",
        &sending(app(&["Load", "Echo"], ""), &["Load", "Echo"]),
    );
    let report = std::fs::read_to_string(dir.join("sky-out/spa-trust.txt")).unwrap();
    assert!(report.contains("  owner: source "), "{report}");
    let _ = std::fs::remove_dir_all(&dir);
    // The page never sends `Echo`: the backend refuses it with 400, its read
    // of `owner` never runs, and `owner` is no signed value.
    let dir = passes(
        "echo-unsent",
        &sending(app(&["Load", "Echo"], ""), &["Load"]),
    );
    let report = std::fs::read_to_string(dir.join("sky-out/spa-trust.txt")).unwrap();
    assert!(!report.contains("  owner: source "), "{report}");
    assert!(
        report.contains("Server Msgs the page never sends (refused with 400):\n  Echo\n"),
        "{report}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_trust_report_lists_arms_trusted_fields_and_shipped_fields() {
    let dir = passes(
        "report",
        &app(
            &["LogIn", "Load", "Echo", "Save"],
            "        |> App.withGuard guard\n        |> App.withSession \"user\"\n",
        ),
    );
    let report = std::fs::read_to_string(dir.join("sky-out/spa-trust.txt"))
        .expect("the split writes sky-out/spa-trust.txt");
    for want in [
        "guard: App.withGuard (reads user)",
        "session (read from the signed cookie, never from a request): user",
        "  LogIn\n    allowed by: the guard (App.withGuard)\n",
        "  Echo\n    allowed by: the guard (App.withGuard)\n",
        "    client model fields it reads: owner\n",
        "  Save\n    allowed by: the guard (App.withGuard)\n",
        "    client model fields it reads: draft\n",
        "SpaInit_, __spaSignOut: generated by the split (exempt)",
        "  user (session: signed, not writable by the client)\n",
        "  owner (written by the server: Load)\n",
        "  draft (client only)\n",
    ] {
        assert!(report.contains(want), "missing {want:?} in:\n{report}");
    }
    assert!(!report.contains("App.withPublicRpc"), "{report}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A field of the declared session's own type (`viewer : Maybe User` beside
/// `App.withSession "user"`) is an identity, even when no arm writes it. A
/// field of another record type (`pick : Maybe Item`) is not: the check
/// compares the whole solved type, never its display name (both records
/// render as `Maybe any`).
fn identity_app(reads: &str) -> String {
    format!(
        r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.System as System
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)


type alias User =
    {{ id : String }}


type alias Item =
    {{ sku : String, qty : Int }}


type alias Model =
    {{ user : Maybe User
    , viewer : Maybe User
    , pick : Maybe Item
    , note : String
    }}


type Msg
    = Peek
    | Noop


nameOf : Maybe {{ a | id : String }} -> String
nameOf u =
    case u of
        Just x ->
            x.id

        Nothing ->
            ""


skuOf : Maybe Item -> String
skuOf i =
    case i of
        Just x ->
            x.sku

        Nothing ->
            ""


init : () -> ( Model, Cmd Msg )
init _ =
    ( {{ user = Nothing, viewer = Nothing, pick = Nothing, note = "" }}, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Peek ->
            ( {{ model | note = {reads} ++ System.getenvOr "S" "" }}, Cmd.none )

        Noop ->
            ( model, Cmd.none )


view : Model -> Element Msg
view model =
    Ui.text model.note


app =
    App.app
        {{ init = init
        , update = update
        , view = view
        , subscriptions = \_ -> Sub.none
        }}
        |> App.withNotFound ()
        |> App.withSession "user"


main =
    App.run app
"#
    )
}

#[test]
fn a_field_of_the_session_type_is_an_identity_and_another_record_is_not() {
    let t = warns("identity", &identity_app("nameOf model.viewer"));
    assert!(
        t.contains(
            "[W1102] the server arm `Peek` reads `viewer`, which has the session's identity type"
        ),
        "{t}"
    );
    let t = warns("other-record", &identity_app("skuOf model.pick"));
    assert!(!t.contains("[W1102]"), "{t}");
}

/// A field the `App.withRequest` hook writes is server data: the backend runs
/// the hook on the request before every server arm (`spaOnRequest_ req m`),
/// so a value the client sent for it is replaced. v0.33.0 counted only server
/// arms as writers and warned `[W1102]` for an identity field the hook sets
/// from a signed cookie.
#[test]
fn a_field_the_request_hook_writes_is_not_a_client_identity() {
    let src = identity_app("nameOf model.viewer")
        .replace(
            "import Sky.Core.System as System\n",
            "import Sky.Core.System as System\nimport Sky.Http.Server as Server\n",
        )
        .replace(
            "        |> App.withSession \"user\"\n",
            "        |> App.withSession \"user\"\n        |> App.withRequest onRequest\n",
        )
        .replace(
            "\nmain =\n",
            "\nonRequest : Server.Request -> Model -> ( Model, Cmd Msg )\nonRequest req model =\n    ( { model | viewer = Maybe.map (\\v -> { id = v }) (Server.header \"X-Viewer\" req) }, Cmd.none )\n\n\nmain =\n",
        );
    assert!(src.contains("App.withRequest onRequest"), "{src}");
    let t = warns("request-hook", &src);
    assert!(!t.contains("[W1102]"), "{t}");
}

/// A session that only a client arm writes is not signed into the cookie: the
/// backend reads it from the request. Before v0.33.0 P15b the report said
/// "read from the signed cookie" and the guard trusted a forged `user`
/// (found by `sky fuzz --forge`). The split now warns `[W1104]`.
#[test]
fn a_declared_session_no_server_arm_writes_warns_w1104() {
    let src = app(
        &["Delete"],
        "        |> App.withGuard guard\n        |> App.withSession \"user\"\n",
    )
    .replacen(
        "        _ ->\n            ( model, Cmd.none )",
        "        Typed s ->\n            ( { model | user = Just { id = s } }, Cmd.none )\n\n        _ ->\n            ( model, Cmd.none )",
        1,
    );
    let t = warns("unsigned-session", &src);
    assert!(
        t.contains(
            "[W1104] `App.withSession \"user\"` names the session, but no server arm writes `user`"
        ),
        "{t}"
    );
}

/// v0.33.0 P0 (gap 3): the attack-2 shape. `plan` is loaded through a server
/// task whose result arm (`Loaded`) runs in the client and stores it; the
/// `Export` server arm then decides on `model.plan` from the request. Before
/// the fix only server branches counted as writers, so `plan` looked client
/// only and a client could send `{"plan":"Pro"}`: the split built. A client
/// arm that stores a server value now writes server data, and the taint gate
/// refuses the read.
fn plan_app(export_reads_plan: bool, extra: &str) -> String {
    let export = if export_reads_plan {
        "            if model.plan == Pro then\n                ( { model | note = System.getenvOr \"S\" \"\" }, Cmd.none )\n\n            else\n                ( model, Cmd.none )\n"
    } else {
        "            ( { model | note = System.getenvOr \"S\" \"\" }, Cmd.none )\n"
    };
    format!(
        r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error as Error exposing (Error)
import Sky.Core.File as File
import Sky.Core.System as System
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)


type Plan
    = Basic
    | Pro


type alias Model =
    {{ plan : Plan
    , note : String
    }}


type Msg
    = Load
    | Loaded (Result Error String)
    | Export


init : () -> ( Model, Cmd Msg )
init _ =
    ( {{ plan = Basic, note = "" }}, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Load ->
            ( model, Cmd.perform (File.readFile "plan.txt") Loaded )

        Loaded (Ok p) ->
            ( {{ model | plan = if p == "pro" then Pro else Basic }}, Cmd.none )

        Loaded (Err _) ->
            ( model, Cmd.none )

        Export ->
{export}

view : Model -> Element Msg
view model =
    Ui.column []
        [ Ui.text model.note
        , Ui.button [] {{ onPress = Just Load, label = Ui.text "load" }}
        , Ui.button [] {{ onPress = Just Export, label = Ui.text "export" }}
        ]


app =
    App.app
        {{ init = init
        , update = update
        , view = view
        , subscriptions = \_ -> Sub.none
        }}
        |> App.withNotFound ()
{extra}

main =
    App.run app
"#
    )
}

/// The attack-2 shape since P2: `Loaded` computes `plan` from the server's
/// answer, and `Export` reads it. `Loaded` is promoted: it runs on the server,
/// in the same RPC as `Load`, so `plan` is only ever written by the server and
/// the backend checks the value `Export` receives (§30). No builder is needed.
#[test]
fn a_field_a_result_arm_computes_is_promoted_and_then_signed() {
    let dir = passes("gap3-result-arm", &plan_app(true, ""));
    let report = std::fs::read_to_string(dir.join("sky-out/spa-trust.txt")).unwrap();
    assert!(
        report.contains("    Loaded (promoted): runs on the server (it computes `plan`, which a server arm reads)"),
        "{report}"
    );
    assert!(report.contains("  plan: source "), "{report}");
    let _ = std::fs::remove_dir_all(&dir);
    // A stored server value no server arm reads stays in the client.
    let dir = passes("gap3-unread", &plan_app(false, ""));
    let report = std::fs::read_to_string(dir.join("sky-out/spa-trust.txt")).unwrap();
    assert!(!report.contains("(promoted)"), "{report}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// v0.33.0 P0: the trust report shows the input class of every value a
/// server arm reads, in `spa-trust.txt` and in `spa-trust.json`.
#[test]
fn the_trust_report_shows_input_classes() {
    let dir = passes("classes", &plan_app(true, ""));
    let report = std::fs::read_to_string(dir.join("sky-out/spa-trust.txt")).unwrap();
    assert!(report.contains("Input classes ("), "{report}");
    assert!(report.contains("    plan: Signed ("), "{report}");
    let json = std::fs::read_to_string(dir.join("sky-out/spa-trust.json")).unwrap();
    assert!(json.contains("\"field\": \"plan\""), "{json}");
    assert!(json.contains("\"counts\""), "{json}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// v0.33.0 P2: a server Msg nothing in the app builds is never sent by the
/// page (Sky.Live runs only a handler it rendered). The backend refuses it
/// with 400 and runs no arm, and the build says so (`[W1106]`). A Msg the
/// view builds keeps its route.
#[test]
fn a_server_msg_nothing_builds_is_refused_and_a_rendered_one_is_not() {
    let src = app(&["Fetch", "Load"], "").replace(
        "    Ui.column [] [ Ui.text model.note ]",
        "    Ui.column [] [ Ui.text model.note, Ui.button [] { onPress = Just Load, label = Ui.text \"load\" } ]",
    );
    let dir = project("unrendered", &src);
    let o = split(&dir);
    let t = text(&o);
    assert!(o.status.success(), "{t}");
    assert!(
        t.contains("[W1106] the server Msg `Fetch` is built nowhere in the app"),
        "{t}"
    );
    assert!(!t.contains("[W1106] the server Msg `Load`"), "{t}");
    let back = std::fs::read_to_string(dir.join("split-out/backend/src/Main.sky")).unwrap();
    assert!(
        back.contains("\"POST /_rpc/Fetch\" spaUnrendered_"),
        "{back}"
    );
    assert!(
        !back.contains("\"POST /_rpc/Load\" spaUnrendered_"),
        "{back}"
    );
    let report = std::fs::read_to_string(dir.join("sky-out/spa-trust.txt")).unwrap();
    assert!(
        report.contains("Server Msgs the page never sends (refused with 400):\n  Fetch\n"),
        "{report}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Found on the way (v0.33.0): an argument of a server Msg nothing builds got
/// `[W1101]` ("the backend accepts the value the request carries") next to
/// that Msg's `[W1106]` ("the backend refuses it with 400"). The route is
/// refused, so no value is accepted: only `[W1106]` is right.
#[test]
fn an_unsent_msg_argument_gets_no_unchecked_warning() {
    let dir = project("unsent-arg", UNSENT_ARG_APP);
    let o = split(&dir);
    let t = text(&o);
    assert!(o.status.success(), "{t}");
    assert!(
        t.contains("[W1106] the server Msg `Drop` is built nowhere"),
        "{t}"
    );
    assert!(
        !t.contains("[W1101] the server arm `Drop` reads"),
        "an unsent Msg's argument is never accepted as sent: {t}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

const UNSENT_ARG_APP: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.System as System
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)


type alias Model =
    { note : String }


type Msg
    = Drop Int
    | Typed String


init : () -> ( Model, Cmd Msg )
init _ =
    ( { note = "" }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Drop id ->
            ( { model | note = String.fromInt id ++ System.getenvOr "S" "" }, Cmd.none )

        Typed s ->
            ( { model | note = s }, Cmd.none )


view : Model -> Element Msg
view model =
    Ui.column [] [ Ui.text model.note ]


app =
    App.app
        { init = init
        , update = update
        , view = view
        , subscriptions = \_ -> Sub.none
        }
        |> App.withNotFound "missing"


main =
    App.run app
"#;

/// Found on the way (v0.33.0 P2): a record built from literals
/// (`Show { id = "x" }`) is no literal of the argument's type. The literal
/// set check compared the record with `"x"`, and the backend did not build.
#[test]
fn a_record_of_literals_is_not_a_literal_set() {
    let src = app(&["Fetch"], "")
        .replace("    | Noop\n", "    | Noop\n    | Show User\n")
        .replace(
            "        _ ->\n            ( model, Cmd.none )",
            "        Show c ->\n            ( { model | note = c.id ++ System.getenvOr \"S\" \"\" }, Cmd.none )\n\n        _ ->\n            ( model, Cmd.none )",
        )
        .replace(
            "    Ui.column [] [ Ui.text model.note ]",
            "    Ui.column [] [ Ui.text model.note, Ui.button [] { onPress = Just (Show { id = \"x\" }), label = Ui.text \"show\" } ]",
        );
    let dir = project("record-literal", &src);
    let o = split(&dir);
    assert!(o.status.success(), "{}", text(&o));
    let back = std::fs::read_to_string(dir.join("split-out/backend/src/Main.sky")).unwrap();
    assert!(!back.contains("SpaList_.member p.c"), "{back}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// v0.33.0 P2 (promotion precision): the example 72 shape. `Open` hands the
/// whole model to an app helper, and that helper hands its own `String`
/// parameter to `String.trim` (outside the app). Only the model's own flow
/// decides whether the read narrows, so `Open` reads `items` only. The result
/// arm `Got` writes a literal (`busy = False`) and a computed `notice` that
/// only the view reads: it stays in the client. When a server arm reads
/// `busy`, `Got` is promoted.
fn busy_app(server_reads_busy: bool) -> String {
    let check = if server_reads_busy {
        "            if model.busy then\n                ( model, Cmd.none )\n\n            else\n                ( { model | notice = System.getenvOr \"S\" \"\" }, Cmd.none )\n"
    } else {
        "            ( { model | notice = System.getenvOr \"S\" \"\" }, Cmd.none )\n"
    };
    format!(
        r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error as Error exposing (Error)
import Sky.Core.File as File
import Sky.Core.String as String
import Sky.Core.System as System
import Sky.Core.List as List
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)


type alias Model =
    {{ items : List String
    , busy : Bool
    , notice : String
    }}


type Msg
    = Open String
    | Got (Result Error String)
    | Check


init : () -> ( Model, Cmd Msg )
init _ =
    ( {{ items = [ "a", "b" ], busy = False, notice = "" }}, Cmd.none )


clean : String -> String
clean s =
    String.trim s


firstMatch : String -> Model -> Maybe String
firstMatch name model =
    List.filter (\i -> i == name) model.items |> List.head


openItem : String -> Model -> ( Model, Cmd Msg )
openItem name model =
    let
        opened = {{ model | busy = True }}
    in
        case firstMatch name opened of
            Just n ->
                ( opened, Cmd.perform (File.readFile (clean n)) Got )

            Nothing ->
                ( model, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Open name ->
            openItem name model

        Got (Ok text) ->
            ( {{ model | busy = False, notice = String.trim text }}, Cmd.none )

        Got (Err e) ->
            ( {{ model | busy = False, notice = "failed: " ++ Error.toString e }}, Cmd.none )

        Check ->
{check}

view : Model -> Element Msg
view model =
    Ui.column []
        (Ui.text model.notice
            :: Ui.text (if model.busy then "busy" else "idle")
            :: Ui.button [] {{ onPress = Just Check, label = Ui.text "check" }}
            :: List.map (\i -> Ui.button [] {{ onPress = Just (Open i), label = Ui.text i }}) model.items
        )


app =
    App.app
        {{ init = init
        , update = update
        , view = view
        , subscriptions = \_ -> Sub.none
        }}
        |> App.withNotFound ()

main =
    App.run app
"#
    )
}

#[test]
fn a_literal_only_the_view_reads_does_not_promote_a_result_arm() {
    let dir = passes("busy-view-only", &busy_app(false));
    let report = std::fs::read_to_string(dir.join("sky-out/spa-trust.txt")).unwrap();
    assert!(!report.contains("(promoted)"), "{report}");
    assert!(!report.contains("    busy: "), "{report}");
    assert!(!report.contains("    notice: "), "{report}");
    let _ = std::fs::remove_dir_all(&dir);
    // A server arm reads `busy`: `Got` computes it there.
    let dir = passes("busy-server-read", &busy_app(true));
    let report = std::fs::read_to_string(dir.join("sky-out/spa-trust.txt")).unwrap();
    assert!(
        report.contains(
            "    Got (promoted): runs on the server (it computes `busy`, which a server arm reads)"
        ),
        "{report}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
