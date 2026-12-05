//! v0.33.0 P10b: the Sky.Spa authorisation and taint gates
//! (docs/skyspa/auto-split.md §7) and the trust report.
//!
//! * A callable server arm that reaches the database, a server secret,
//!   `Std.Auth` or server-side `Http` needs `App.withGuard`, or its Msg in
//!   `App.withPublicRpc`. Else the build fails, naming the Msg, the effect and
//!   the two fixes.
//! * A model field a server arm reads arrives from the client's request. When
//!   a server arm writes it, or it has the session's identity type, it must be
//!   the declared session (`App.withSession`) or the reading arm must be in
//!   `App.withClientInput`. Else the build fails, naming the field and the arm.
//! * The split writes `sky-out/spa-trust.txt`: per arm the client fields it
//!   trusts, the callable Msgs, and the model fields shipped to the browser.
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

fn fails(tag: &str, src: &str) -> String {
    let dir = project(tag, src);
    let o = split(&dir);
    let t = text(&o);
    assert!(!o.status.success(), "{tag}: the split must fail:\n{t}");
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
fn an_unguarded_http_arm_fails_naming_the_msg_the_effect_and_both_fixes() {
    let t = fails("authz", &app(&["Fetch"], ""));
    assert!(
        t.contains("the server arm `Fetch` reaches server-side Http"),
        "{t}"
    );
    assert!(t.contains("|> App.withGuard guard"), "{t}");
    assert!(t.contains("|> App.withPublicRpc [ \"Fetch\" ]"), "{t}");
}

/// v0.33.0 P1b part A1: server files are a guarded effect, like the
/// database. Before, an unguarded arm that read or wrote a server file built
/// with no error: any client could call it.
#[test]
fn an_unguarded_file_arm_fails_and_a_guard_or_public_listing_builds() {
    let t = fails("authz-file", &app(&["ReadFile"], ""));
    assert!(
        t.contains("the server arm `ReadFile` reaches server files (Std.File)"),
        "{t}"
    );
    assert!(t.contains("|> App.withPublicRpc [ \"ReadFile\" ]"), "{t}");
    let dir = passes(
        "file-guarded",
        &app(
            &["ReadFile", "LogIn"],
            "        |> App.withGuard guard\n        |> App.withSession \"user\"\n",
        ),
    );
    let _ = std::fs::remove_dir_all(&dir);
    let dir = passes(
        "file-public",
        &app(
            &["ReadFile"],
            "        |> App.withPublicRpc [ \"ReadFile\" ]\n",
        ),
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// v0.33.0: the gate guarded a fixed list of families, so an arm that sends
/// email (or starts a process, publishes, writes the cache, …) built with no
/// guard and any client could make the server send mail. Every server effect
/// family is now guarded unless it is a listed exemption.
#[test]
fn an_unguarded_email_arm_fails_and_a_guard_builds() {
    let t = fails("authz-email", &app(&["SendInvite"], ""));
    assert!(
        t.contains("the server arm `SendInvite` reaches email sent with the server's credentials (Std.Email)"),
        "{t}"
    );
    assert!(t.contains("|> App.withPublicRpc [ \"SendInvite\" ]"), "{t}");
    let dir = passes(
        "email-guarded",
        &app(
            &["SendInvite", "LogIn"],
            "        |> App.withGuard guard\n        |> App.withSession \"user\"\n",
        ),
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_guard_builds() {
    let dir = passes(
        "guarded",
        &app(
            &["Fetch", "LogIn"],
            "        |> App.withGuard guard\n        |> App.withSession \"user\"\n",
        ),
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_public_rpc_listing_builds() {
    let dir = passes(
        "public",
        &app(&["Fetch"], "        |> App.withPublicRpc [ \"Fetch\" ]\n"),
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_forged_user_identity_in_a_client_field_fails() {
    // `user` is written by the server (`LogIn`) and read back by `Delete`
    // from the request: a client can send any user.
    let t = fails(
        "forged",
        &app(
            &["LogIn", "Delete"],
            "        |> App.withPublicRpc [ \"LogIn\", \"Delete\" ]\n",
        ),
    );
    assert!(
        t.contains("the server arm `Delete` reads model fields from the client's request")
            && t.contains("`user` (written by the server arm `LogIn`)"),
        "{t}"
    );
    assert!(t.contains("make it the session"), "{t}");
    // Named as the session, it is read from the signed cookie: it passes.
    let dir = passes(
        "forged-session",
        &app(
            &["LogIn", "Delete"],
            "        |> App.withPublicRpc [ \"LogIn\", \"Delete\" ]\n        |> App.withSession \"user\"\n",
        ),
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_client_only_field_passes() {
    let dir = passes(
        "client-only",
        &app(&["Save"], "        |> App.withPublicRpc [ \"Save\" ]\n"),
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_server_written_echo_needs_client_input() {
    let t = fails(
        "echo",
        &app(
            &["Load", "Echo"],
            "        |> App.withPublicRpc [ \"Load\", \"Echo\" ]\n",
        ),
    );
    assert!(
        t.contains("the server arm `Echo` reads model fields from the client's request"),
        "{t}"
    );
    assert!(
        t.contains("`owner` (written by the server arm `Load`)"),
        "{t}"
    );
    assert!(t.contains("|> App.withClientInput [ \"Echo\" ]"), "{t}");
    let dir = passes(
        "echo-declared",
        &app(
            &["Load", "Echo"],
            "        |> App.withPublicRpc [ \"Load\", \"Echo\" ]\n        |> App.withClientInput [ \"Echo\" ]\n",
        ),
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_name_that_is_not_a_msg_fails() {
    let t = fails(
        "typo",
        &app(&["Fetch"], "        |> App.withPublicRpc [ \"Fecth\" ]\n"),
    );
    assert!(t.contains("`App.withPublicRpc` names `Fecth`"), "{t}");
}

#[test]
fn the_trust_report_lists_arms_trusted_fields_and_shipped_fields() {
    let dir = passes(
        "report",
        &app(
            &["LogIn", "Load", "Echo", "Save"],
            "        |> App.withGuard guard\n        |> App.withSession \"user\"\n        |> App.withPublicRpc [ \"LogIn\" ]\n        |> App.withClientInput [ \"Echo\" ]\n",
        ),
    );
    let report = std::fs::read_to_string(dir.join("sky-out/spa-trust.txt"))
        .expect("the split writes sky-out/spa-trust.txt");
    for want in [
        "guard: App.withGuard (reads user)",
        "session (read from the signed cookie, never from a request): user",
        "public RPCs (App.withPublicRpc): LogIn",
        "client input (App.withClientInput): Echo",
        "  LogIn\n    allowed by: anyone (App.withPublicRpc, the guard still runs)\n",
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
        |> App.withPublicRpc [ "Peek" ]


main =
    App.run app
"#
    )
}

#[test]
fn a_field_of_the_session_type_is_an_identity_and_another_record_is_not() {
    let t = fails("identity", &identity_app("nameOf model.viewer"));
    assert!(t.contains("`viewer` (the session's identity type)"), "{t}");
    let dir = passes("other-record", &identity_app("skuOf model.pick"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A session that only a client arm writes is not signed into the cookie: the
/// backend reads it from the request. Before v0.33.0 P15b the report said
/// "read from the signed cookie" and the guard trusted a forged `user`
/// (found by `sky fuzz --forge`). The split now refuses the declaration.
#[test]
fn a_declared_session_no_server_arm_writes_fails() {
    let src = app(
        &["Delete"],
        "        |> App.withGuard guard\n        |> App.withSession \"user\"\n",
    )
    .replacen(
        "        _ ->\n            ( model, Cmd.none )",
        "        Noop ->\n            ( { model | user = Just { id = \"me\" } }, Cmd.none )\n\n        _ ->\n            ( model, Cmd.none )",
        1,
    );
    let t = fails("unsigned-session", &src);
    assert!(
        t.contains("`App.withSession \"user\"` names the session, but no server arm writes `user`"),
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
        |> App.withPublicRpc [ "Load", "Export" ]
{extra}

main =
    App.run app
"#
    )
}

#[test]
fn a_field_a_result_arm_stores_is_server_data_and_a_server_read_of_it_fails() {
    let t = fails("gap3-result-arm", &plan_app(true, ""));
    assert!(
        t.contains("the server arm `Export` reads model fields from the client's request"),
        "{t}"
    );
    assert!(
        t.contains("`plan` (written by the client arm `Loaded`, which stores a server value)"),
        "{t}"
    );
    // The documented escape still works: the arm declares it reads `plan` as
    // untrusted input.
    let dir = passes(
        "gap3-declared",
        &plan_app(true, "        |> App.withClientInput [ \"Export\" ]\n"),
    );
    let report = std::fs::read_to_string(dir.join("sky-out/spa-trust.txt")).unwrap();
    assert!(
        report.contains(
            "  plan (written by the server: Loaded (a client arm that stores a server value))\n"
        ),
        "{report}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    // A stored server value no server arm reads is fine.
    let dir = passes("gap3-unread", &plan_app(false, ""));
    let _ = std::fs::remove_dir_all(&dir);
}

/// v0.33.0 P0: the trust report shows the design v2 input class of every value
/// a server arm reads, in `spa-trust.txt` and in `spa-trust.json`.
#[test]
fn the_trust_report_shows_input_classes() {
    let dir = passes(
        "classes",
        &plan_app(true, "        |> App.withClientInput [ \"Export\" ]\n"),
    );
    let report = std::fs::read_to_string(dir.join("sky-out/spa-trust.txt")).unwrap();
    assert!(report.contains("Input classes (design v2"), "{report}");
    // `plan` is a literal the result arm picks from the server's answer
    // (`if p == "pro" then Pro else Basic`). Both literals of `Plan` appear,
    // but the server chose them: Promoted, and `Loaded` would become a hold
    // arm.
    assert!(report.contains("    plan: Promoted ("), "{report}");
    assert!(
        report.contains("    Loaded (client): would become a hold arm (computes `plan`"),
        "{report}"
    );
    let json = std::fs::read_to_string(dir.join("sky-out/spa-trust.json")).unwrap();
    assert!(json.contains("\"field\": \"plan\""), "{json}");
    assert!(json.contains("\"counts\""), "{json}");
    let _ = std::fs::remove_dir_all(&dir);
}
