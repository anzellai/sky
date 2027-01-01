//! `sky check --security` (`project::security`): one true-positive and one
//! true-negative program per rule, driven from the rule catalogue, the
//! engine's flow cases, suppression comments, and the mutation test (each
//! rule's catalogue entries removed: its true positive must go).
//!
//! A line that must hold a finding ends with the comment `-- expect <rule>`.
//! Key-shaped literals are built at run time, so no fake key sits in this
//! file (the secret scanners read it).

use project::security::{self, catalogue, Catalogue, Report};
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() {
            return dir;
        }
        assert!(dir.pop(), "could not locate repo root");
    }
}

const HEADER: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Task as Task
import Sky.Core.String as String
import Sky.Core.Maybe as Maybe
import Sky.Core.Dict as Dict
import Sky.Core.Http as Http
import Sky.Core.Http.Origin as Origin exposing (Origin)
import Sky.Core.WebSocket as WebSocket
import Sky.Core.File as File
import Sky.Core.Path as Path
import Sky.Core.Process as Process
import Sky.Core.Secret as Secret
import Sky.Core.Error exposing (Error)
import Sky.Http.Server as Server
import Sky.Http.Server exposing (Request, Response, Handler)
import Std.Db as Db exposing (Db)
import Std.Html as Html
import Std.Log as Log

"#;

/// A temporary project with `src/Main.sky` = `main`.
struct Project {
    dir: PathBuf,
}

impl Project {
    fn new(tag: &str, main: &str, toml_extra: &str) -> Project {
        let uniq = format!(
            "sky-security-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(uniq);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("sky.toml"),
            format!("name = \"sec\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n{toml_extra}"),
        )
        .unwrap();
        std::fs::write(dir.join("src").join("Main.sky"), main).unwrap();
        Project { dir }
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn run_with(tag: &str, main: &str, cat: &Catalogue) -> Report {
    let p = Project::new(tag, main, "");
    security::analyse_with(&repo_root(), &p.dir, cat)
        .unwrap_or_else(|e| panic!("{tag}: {e}\n{main}"))
}

fn run(tag: &str, main: &str) -> Report {
    run_with(tag, main, &Catalogue::default())
}

/// A server program whose `handle : Db -> Handler` is `handler`.
fn server(handler: &str) -> String {
    format!(
        "{HEADER}\nmain =\n    Db.connect ()\n        |> Task.andThen (\\db -> Server.listen 8000 [ Server.post \"/x\" (handle db) ])\n\n\n{handler}\n"
    )
}

/// The `(line, rule)` pairs marked `-- expect <rule>`.
fn expected(src: &str) -> Vec<(u32, String)> {
    src.lines()
        .enumerate()
        .filter_map(|(i, l)| {
            l.split("-- expect ")
                .nth(1)
                .map(|r| (i as u32 + 1, r.trim().to_string()))
        })
        .collect()
}

fn got(r: &Report) -> Vec<(u32, String)> {
    let mut v: Vec<(u32, String)> = r
        .findings
        .iter()
        .map(|f| (f.loc.start.line, f.rule.to_string()))
        .collect();
    v.sort();
    v.dedup();
    v
}

fn check(tag: &str, src: &str) {
    let r = run(tag, src);
    let mut want = expected(src);
    want.sort();
    assert_eq!(
        got(&r),
        want,
        "{tag}: findings differ\nfindings: {:#?}\nsource:\n{src}",
        r.findings
    );
}

// ── One true positive and one true negative per rule ─────────────────────────

/// `(rule, true positive, true negative)`. Every rule of the catalogue has
/// an entry (`every_rule_has_cases`).
fn cases() -> Vec<(&'static str, String, String)> {
    let aws = format!("{}{}", "AKIA", "Z7".repeat(8));
    vec![
        (
            catalogue::SQL_INJECTION,
            server(
                r#"handle : Db -> Handler
handle db req =
    Db.execRaw db ("DELETE FROM notes WHERE id = " ++ req.body) -- expect sky/sql-injection
        |> Task.map (\_ -> Server.text "ok")"#,
            ),
            server(
                r#"handle : Db -> Handler
handle db req =
    let
        n = String.toInt req.body |> Maybe.withDefault 0
    in
    Db.exec db "DELETE FROM notes WHERE id = ?" [ req.body ]
        |> Task.andThen (\_ -> Db.execRaw db ("DELETE FROM notes WHERE id = " ++ String.fromInt n))
        |> Task.map (\_ -> Server.text "ok")"#,
            ),
        ),
        (
            catalogue::COMMAND_INJECTION,
            server(
                r#"handle : Db -> Handler
handle db req =
    let
        name = Server.queryParam "name" req |> Maybe.withDefault ""
    in
    Process.run "sh" [ "-c", "echo " ++ name ] -- expect sky/command-injection
        |> Task.map Server.text"#,
            ),
            server(
                r#"handle : Db -> Handler
handle db req =
    let
        name = Server.queryParam "name" req |> Maybe.withDefault ""
    in
    Process.run "echo" [ name ]
        |> Task.map Server.text"#,
            ),
        ),
        (
            catalogue::PATH_TRAVERSAL,
            server(
                r#"handle : Db -> Handler
handle db req =
    File.readFile ("/srv/files/" ++ req.body) -- expect sky/path-traversal
        |> Task.map Server.text"#,
            ),
            server(
                r#"handle : Db -> Handler
handle db req =
    File.resolveWithin "/srv/files" req.body
        |> Task.andThen File.readFile
        |> Task.map Server.text"#,
            ),
        ),
        (
            catalogue::SSRF,
            server(
                r#"handle : Db -> Handler
handle db req =
    Http.get req.body -- expect sky/ssrf
        |> Task.map (\r -> Server.text "fetched")"#,
            ),
            server(
                r#"handle : Db -> Handler
handle db req =
    Http.defaultRequest req.body
        |> Http.publicOnly
        |> Http.request
        |> Task.map (\r -> Server.text "fetched")"#,
            ),
        ),
        (
            catalogue::XSS,
            server(
                r#"handle : Db -> Handler
handle db req =
    Task.succeed (Server.html ("<p>" ++ req.body ++ "</p>")) -- expect sky/xss"#,
            ),
            server(
                r#"handle : Db -> Handler
handle db req =
    Task.succeed (Server.html ("<p>" ++ String.htmlEscape req.body ++ "</p>"))"#,
            ),
        ),
        (
            catalogue::OPEN_REDIRECT,
            server(
                r#"handle : Db -> Handler
handle db req =
    Task.succeed (Server.redirect (Maybe.withDefault "/" (Server.queryParam "next" req))) -- expect sky/open-redirect"#,
            ),
            server(
                r#"handle : Db -> Handler
handle db req =
    Task.succeed (Server.redirectLocal (Maybe.withDefault "/" (Server.queryParam "next" req)))"#,
            ),
        ),
        (
            catalogue::SECRET_IN_LOG,
            server(
                r#"handle : Db -> Handler
handle db req =
    Log.info ("using key " ++ Secret.reveal (Secret.fromEnv "API_KEY")) -- expect sky/secret-in-log
        |> Task.map (\_ -> Server.text "ok")"#,
            ),
            server(
                r#"handle : Db -> Handler
handle db req =
    Log.info ("key length " ++ String.fromInt (String.length (Secret.reveal (Secret.fromEnv "API_KEY"))) ++ " for " ++ req.body)
        |> Task.map (\_ -> Server.text "ok")"#,
            ),
        ),
        (
            catalogue::HARDCODED_SECRET,
            server(&format!(
                r#"cloudKey : String
cloudKey =
    "{aws}" -- expect sky/hardcoded-secret


handle : Db -> Handler
handle db req =
    Log.info (String.fromInt (String.length cloudKey))
        |> Task.map (\_ -> Server.text "ok")"#
            )),
            server(
                r#"handle : Db -> Handler
handle db req =
    let
        key = Secret.fromEnv "API_KEY"
    in
    Log.info "AKIA is the prefix of an access key id"
        |> Task.map (\_ -> Server.text "ok")"#,
            ),
        ),
        (catalogue::FFI_UNTRUSTED_INPUT, String::new(), String::new()),
    ]
}

/// Rules whose cases need more than `src/Main.sky`, with the tests that hold
/// them.
const DEDICATED: &[(&str, &[&str])] = &[(
    catalogue::FFI_UNTRUSTED_INPUT,
    &["ffi_untrusted_input", "mutation_ffi_rule_can_fail"],
)];

#[test]
fn every_rule_has_cases() {
    let cs = cases();
    let this_file = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/security_rules.rs"),
    )
    .expect("read this test file");
    for r in catalogue::RULES {
        let entry = cs.iter().find(|(id, _, _)| *id == r.id);
        let Some((_, tp, tn)) = entry else {
            panic!("rule {} has no true-positive / true-negative case", r.id);
        };
        if tp.is_empty() || tn.is_empty() {
            let tests = DEDICATED
                .iter()
                .find(|(id, _)| *id == r.id)
                .unwrap_or_else(|| panic!("rule {} has an empty case and no dedicated test", r.id))
                .1;
            for t in tests {
                assert!(
                    this_file.contains(&format!("fn {t}()")),
                    "rule {}: the dedicated test {t} is missing",
                    r.id
                );
            }
        }
    }
}

/// The vulnerable fixture of the end-to-end test with each rule removed: that
/// rule's finding goes, and every other rule still fires.
#[test]
fn mutation_one_rule_removed_leaves_the_others() {
    let dir = repo_root().join("rust/crates/sky/tests/security-fixtures/vulnerable");
    let all: Vec<&str> = catalogue::RULES.iter().map(|r| r.id).collect();
    for rule in &all {
        let r = security::analyse_with(&repo_root(), &dir, &Catalogue::default().without(rule))
            .unwrap();
        let mut fired: Vec<&str> = r.findings.iter().map(|f| f.rule).collect();
        fired.sort();
        fired.dedup();
        let mut want: Vec<&str> = all.iter().copied().filter(|r| r != rule).collect();
        want.sort();
        assert_eq!(fired, want, "with {rule} removed");
    }
}

#[test]
fn true_positives_and_negatives() {
    for (rule, tp, tn) in cases() {
        if tp.is_empty() {
            continue; // tested by its own test below
        }
        assert!(
            expected(&tp).iter().any(|(_, r)| r == rule),
            "{rule}: the true positive marks no line"
        );
        check(&format!("{}-tp", rule.replace('/', "-")), &tp);
        assert!(
            expected(&tn).is_empty(),
            "{rule}: a true negative marks a line"
        );
        check(&format!("{}-tn", rule.replace('/', "-")), &tn);
    }
}

#[test]
fn hardcoded_secret_from_string_literal() {
    let lit = format!("dev-{}", "k".repeat(12));
    let src = server(&format!(
        r#"handle : Db -> Handler
handle db req =
    let
        key = Secret.fromString "{lit}" -- expect sky/hardcoded-secret
    in
    Task.succeed (Server.text "ok")"#
    ));
    check("fromstring-literal", &src);
    let src = server(
        r#"handle : Db -> Handler
handle db req =
    let
        key = Secret.fromString req.body
    in
    Task.succeed (Server.text "ok")"#,
    );
    check("fromstring-runtime", &src);
}

/// The Go FFI rule needs a Go package. `os` is in the standard library, so
/// its surface needs no network.
#[test]
fn ffi_untrusted_input() {
    let main = |call: &str| {
        format!(
            "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\nimport Sky.Core.Task as Task\nimport Sky.Http.Server as Server\nimport Sky.Http.Server exposing (Request, Response, Handler)\nimport Os\n\n\nmain =\n    Server.listen 8000 [ Server.post \"/x\" handle ]\n\n\nhandle : Handler\nhandle req =\n{call}\n"
        )
    };
    let tp = main("    case Os.remove req.body of -- expect sky/ffi-untrusted-input\n        _ ->\n            Task.succeed (Server.text \"ok\")");
    let tn = main("    case Os.remove \"/tmp/fixed\" of\n        _ ->\n            Task.succeed (Server.text \"ok\")");
    let p = Project::new(
        "ffi-tp",
        &tp,
        "\n[\"go.dependencies\"]\n\"os\" = \"latest\"\n",
    );
    match security::analyse(&repo_root(), &p.dir) {
        Ok(r) => {
            let mut want = expected(&tp);
            want.sort();
            assert_eq!(got(&r), want, "{:#?}", r.findings);
            let q = Project::new(
                "ffi-tn",
                &tn,
                "\n[\"go.dependencies\"]\n\"os\" = \"latest\"\n",
            );
            let r = security::analyse(&repo_root(), &q.dir).unwrap();
            assert!(r.findings.is_empty(), "{:#?}", r.findings);
        }
        Err(e) => panic!("the FFI program does not load: {e}"),
    }
}

// ── Flow cases ───────────────────────────────────────────────────────────────

/// A handler annotated `Handler`, a lambda handler, and a helper in another
/// definition: each flow is followed.
#[test]
fn flows_through_helpers_lambdas_and_pipes() {
    let src = format!(
        r#"{HEADER}
main =
    Db.connect ()
        |> Task.andThen
            (\db ->
                Server.listen 8000
                    [ Server.post "/a" (handle db)
                    , Server.get "/b" (\req -> runSql db (Server.param "id" req |> Maybe.withDefault ""))
                    ]
            )


runSql : Db -> String -> Task Error Response
runSql db sql =
    Db.query db sql [] -- expect sky/sql-injection
        |> Task.map (\_ -> Server.text "ok")


quote : String -> String
quote s =
    "'" ++ s ++ "'"


handle : Db -> Handler
handle db req =
    let
        name = req.headers |> Dict.get "x-name" |> Maybe.withDefault "" |> String.trim
        where_ = "name = " ++ quote name
    in
    Db.unsafeFindWhere db "users" where_ [] -- expect sky/sql-injection
        |> Task.map (\_ -> Server.text "ok")
"#
    );
    check("flows", &src);
    let r = run("flows-steps", &src);
    let via = r
        .findings
        .iter()
        .find(|f| f.def == "Main.runSql")
        .expect("the helper finding");
    assert!(via.steps.len() >= 3, "source, call, sink: {:#?}", via.steps);
    assert!(via.steps.iter().any(|s| s.message.contains("Main.runSql")));
}

/// A bind line, a `case` on a `Maybe`, and a type that cannot carry text.
#[test]
fn bind_lines_and_type_filter() {
    let src = server(
        r#"handle : Db -> Handler
handle db req =
    let
        n <- Task.succeed (String.length req.body)
        path <- Task.succeed ("/srv/" ++ req.body)
        _ <- File.writeFile ("/srv/" ++ String.fromInt n) "x"
        _ <- File.writeFile path "x" -- expect sky/path-traversal
    in
    Task.succeed (Server.text "ok")"#,
    );
    check("bind", &src);
}

/// A shell built with the `Process.command` builder.
#[test]
fn shell_command_builder() {
    let src = server(
        r#"handle : Db -> Handler
handle db req =
    Process.command "bash"
        |> Process.withArgs [ "-c", req.body ] -- expect sky/command-injection
        |> Process.runCommand
        |> Task.map (\c -> Server.text c.stdout)"#,
    );
    check("shell-builder", &src);
}

/// `Http.atOrigin` from an `Origin`: request data in a segment or a query is not
/// `sky/ssrf`. Data that chooses the URL in another way is: `withUrl` after
/// `Http.atOrigin`, a record update or a hand-written record of an `HttpRequest`
/// or a `WebSocketCfg`, and the variable name of `Origin.fromEnv`, even with
/// `Http.publicOnly` in the definition.
#[test]
fn origin_requests() {
    let src = server(
        r#"api : Origin
api =
    Origin.fromEnv "API_URL"


handle : Db -> Handler
handle db req =
    let
        a = Http.atOrigin api [ "v1", req.body ] |> Http.withQuery [ ( "q", req.body ) ]
        b = Http.atOrigin api [ "v1" ] |> Http.withUrl req.body -- expect sky/ssrf
        c = { a | url = req.body } -- expect sky/ssrf
        d = { method = "GET", url = req.body, body = "", headers = [], timeout = 1000, followRedirects = False, maxRedirects = 0, minRemaining = 0, egress = Http.defaultEgress } -- expect sky/ssrf
        e = { url = req.body, headers = [], timeout = 1000, pingInterval = 1000 } -- expect sky/ssrf
        f = WebSocket.defaultCfg "wss://a.example" |> (\w -> { w | url = req.body }) -- expect sky/ssrf
        g = { a | body = req.body, method = "POST" }
    in
        Http.request a
            |> Task.andThen (\_ -> Http.request b)
            |> Task.andThen (\_ -> Http.request c)
            |> Task.andThen (\_ -> Http.request d)
            |> Task.andThen (\_ -> Http.request g)
            |> Task.andThen (\_ -> Task.succeed (WebSocket.withHeaders [] e))
            |> Task.andThen (\_ -> Task.succeed (WebSocket.withHeaders [] f))
            |> Task.map (\_ -> Server.text "ok")


setUrl u r =
    { r | url = u } -- expect sky/ssrf


setUrlTyped : String -> { r | url : String } -> { r | url : String }
setUrlTyped u r =
    { r | url = u } -- expect sky/ssrf


viaHelper : Db -> Handler
viaHelper db req =
    Http.defaultRequest "https://ok.example/"
        |> setUrl req.body
        |> setUrlTyped req.body
        |> Http.request
        |> Task.map (\_ -> Server.text "ok")


ctor : Db -> Handler
ctor db req =
    let
        r = Http.HttpRequest "GET" req.body "" [] 1000 False 0 0 Http.defaultEgress -- expect sky/ssrf
        w = WebSocket.WebSocketCfg req.body [] 1000 1000 -- expect sky/ssrf
        p = List.map (Http.HttpRequest "GET") [ req.body ] -- expect sky/ssrf
        q = List.map2 WebSocket.WebSocketCfg [ req.body ] [ [] ] -- expect sky/ssrf
    in
        Http.request r
            |> Task.andThen (\_ -> Task.succeed (WebSocket.withHeaders [] w))
            |> Task.andThen (\_ -> Task.succeed p)
            |> Task.andThen (\_ -> Task.succeed q)
            |> Task.map (\_ -> Server.text "ok")


pickOr : Db -> Handler
pickOr db req =
    Http.atOrigin (Origin.fromEnvOr req.body (Origin.fromString "https://a.example")) [ "v1" ] -- expect sky/ssrf
        |> Http.publicOnly
        |> Http.request
        |> Task.map (\_ -> Server.text "ok")


pick : Db -> Handler
pick db req =
    Http.atOrigin (Origin.fromEnv req.body) [ "v1" ] -- expect sky/ssrf
        |> Http.publicOnly
        |> Http.request
        |> Task.map (\_ -> Server.text "ok")"#,
    );
    check("origin", &src);
    // The mutation: without the sky/ssrf entries, none of these is found.
    let r = run_with(
        "origin-mut",
        &src,
        &Catalogue::default().without(catalogue::SSRF),
    );
    assert!(
        r.findings.iter().all(|f| f.rule != catalogue::SSRF),
        "{:#?}",
        r.findings
    );
}

/// `App.withPublicEgress` anywhere in the program turns `sky/ssrf` off.
#[test]
fn public_egress_clears_ssrf() {
    let src = server(
        r#"handle : Db -> Handler
handle db req =
    Http.get req.body
        |> Task.map (\r -> Server.text "fetched")


settings : Server.Settings
settings =
    Server.settings |> Server.withPublicEgress"#,
    );
    check("egress", &src);
}

/// `withOriginsOnly` (strict mode, v0.35.8) anywhere in the program turns
/// `sky/ssrf` off: a request whose URL is not built with `Http.atOrigin` is
/// refused at run time, so request data cannot choose the host.
#[test]
fn origins_only_clears_ssrf() {
    let src = server(
        r#"handle : Db -> Handler
handle db req =
    Http.get req.body
        |> Task.map (\r -> Server.text "fetched")


settings : Server.Settings
settings =
    Server.settings |> Server.withOriginsOnly"#,
    );
    check("origins-only", &src);
}

/// A Live app: `Ui.onInput SetPath` makes the payload page input; a message
/// the server builds (`Saved`) is not.
#[test]
fn page_input_of_a_live_app() {
    let src = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Task as Task
import Sky.Core.File as File
import Sky.Core.Error exposing (Error)
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui


type alias Model =
    { path : String, note : String }


type Msg
    = SetPath String
    | Load String
    | Saved (Result Error ())
    | Loaded (Result Error String)


init _ =
    ( { path = "", note = "" }, Cmd.none )


update msg model =
    case msg of
        SetPath p ->
            ( { model | path = p }, Cmd.perform (File.writeFile p "x") Saved ) -- expect sky/path-traversal

        Load fixed ->
            ( model, Cmd.perform (File.readFile fixed) Loaded )

        Saved _ ->
            ( model, Cmd.none )

        Loaded (Ok text) ->
            ( { model | note = text }, Cmd.perform (File.writeFile text "x") Saved )

        Loaded _ ->
            ( model, Cmd.none )


view model =
    Ui.column []
        [ Ui.input [ Ui.onInput SetPath ]
        , Ui.el [ Ui.onClick (Load "/srv/fixed.txt") ] (Ui.text "load")
        ]


main =
    App.run (App.app { init = init, update = update, view = view, subscriptions = \_ -> Sub.none })
"#;
    check("live", src);
}

// ── Suppressions ─────────────────────────────────────────────────────────────

#[test]
fn suppression_needs_a_reason() {
    let src = server(
        r#"handle : Db -> Handler
handle db req =
    -- sky-security: ignore[sky/xss] the body is HTML a trusted admin wrote
    Task.succeed (Server.html req.body)


other : Db -> Handler
other db req =
    -- sky-security: ignore[sky/xss]
    Task.succeed (Server.html req.body) -- expect sky/xss"#,
    );
    let r = run("suppress", &src);
    let mut want = expected(&src);
    want.sort();
    assert_eq!(got(&r), want, "{:#?}", r.findings);
    assert_eq!(r.suppressed.len(), 1);
    assert_eq!(
        r.suppressed[0].reason,
        "the body is HTML a trusted admin wrote"
    );
    assert_eq!(r.bad_suppressions.len(), 1, "{:#?}", r.bad_suppressions);
    assert!(r.bad_suppressions[0].problem.contains("reason"));
}

#[test]
fn unused_suppression_is_listed() {
    let src = server(
        r#"handle : Db -> Handler
handle db req =
    -- sky-security: ignore[sky/sql-injection] nothing here runs SQL
    Task.succeed (Server.text req.body)"#,
    );
    let r = run("unused", &src);
    assert!(r.findings.is_empty());
    assert_eq!(r.bad_suppressions.len(), 1);
    assert!(r.bad_suppressions[0].problem.contains("hides no finding"));
}

// ── Mutation: break each rule, and its true positive goes ───────────────────

#[test]
fn mutation_each_rule_can_fail() {
    for (rule, tp, _) in cases() {
        if tp.is_empty() {
            continue;
        }
        let tag = format!("{}-mut", rule.replace('/', "-"));
        let full = run(&tag, &tp);
        assert!(
            full.findings.iter().any(|f| f.rule == rule),
            "{rule}: no finding with the full catalogue"
        );
        let broken = run_with(&tag, &tp, &Catalogue::default().without(rule));
        assert!(
            !broken.findings.iter().any(|f| f.rule == rule),
            "{rule}: the finding stays with the rule removed, so its test cannot fail"
        );
    }
}

/// The program must type-check first.
#[test]
fn refuses_a_program_that_does_not_check() {
    let p = Project::new("broken", &format!("{HEADER}\nmain =\n    1 + \"x\"\n"), "");
    let e = security::analyse(&repo_root(), &p.dir).unwrap_err();
    assert!(e.contains("does not type-check"), "{e}");
}

#[allow(dead_code)]
fn unused(_: &Path) {}

/// Quiet cases from real code: a redirect to a literal local path with a
/// value after it, and request text inside a typed `Std.Html` view (it is
/// escaped when it renders). Raw HTML in the same view is reported.
#[test]
fn local_redirects_and_typed_views_are_quiet() {
    let src = server(
        r#"handle : Db -> Handler
handle db req =
    let
        id = Server.queryParam "id" req |> Maybe.withDefault ""
        page = Html.div [] [ Html.text id, Html.raw id ] -- expect sky/xss
    in
    if id == "" then
        Task.succeed (Server.redirect ("/notes/view?id=" ++ id))

    else if id == "x" then
        Task.succeed (Server.redirect ("//evil.example/" ++ id)) -- expect sky/open-redirect

    else
        Task.succeed (Server.html (Html.render (Html.div [] [ Html.text id ])))"#,
    );
    check("quiet", &src);
}

/// The Go FFI rule can fail too: without its package list it reports
/// nothing.
#[test]
fn mutation_ffi_rule_can_fail() {
    let src = "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\nimport Sky.Core.Task as Task\nimport Sky.Http.Server as Server\nimport Sky.Http.Server exposing (Request, Response, Handler)\nimport Os\n\n\nmain =\n    Server.listen 8000 [ Server.post \"/x\" handle ]\n\n\nhandle : Handler\nhandle req =\n    case Os.remove req.body of\n        _ ->\n            Task.succeed (Server.text \"ok\")\n";
    let p = Project::new(
        "ffi-mut",
        src,
        "\n[\"go.dependencies\"]\n\"os\" = \"latest\"\n",
    );
    let rule = catalogue::FFI_UNTRUSTED_INPUT;
    let full = security::analyse(&repo_root(), &p.dir).unwrap();
    assert!(full.findings.iter().any(|f| f.rule == rule));
    let broken =
        security::analyse_with(&repo_root(), &p.dir, &Catalogue::default().without(rule)).unwrap();
    assert!(!broken.findings.iter().any(|f| f.rule == rule));
}

// ── The catalogue covers the dangerous modules ──────────────────────────────

/// Each function of these modules that takes a `String` is a sink of the
/// catalogue, or is listed here as safe on purpose, with the reason. A new
/// stdlib function with a `String` parameter fails this test until it is
/// classed.
const SAFE_ON_PURPOSE: &[(&str, &[&str], &str)] = &[
    (
        "Std.Csv",
        &[
            "withHeader",
            "withRows",
            "parse",
            "parseWithDelimiter",
            "encodeWithDelimiter",
        ],
        "CSV text in memory, not a file path",
    ),
    (
        "Sky.Core.File",
        &["tempFile", "tempDir", "statRaw", "lstatRaw"],
        "a temporary name prefix, or the raw form behind a listed sink",
    ),
    (
        "Sky.Core.File",
        &["resolveWithin"],
        "the sanitiser: it refuses a path outside the root",
    ),
    (
        "Sky.Core.Process",
        &["withEnv", "withStdin", "writeRaw", "write", "screenRaw"],
        "data for a program the code names; not command text",
    ),
    (
        "Sky.Core.Http",
        &[
            "withMethod",
            "withHeader",
            "withApiKey",
            "markSecretHeader",
            "withBody",
            "parseQuery",
            "header",
        ],
        "request data, not the target; Go refuses a line break in a header",
    ),
    (
        "Sky.Core.Http",
        &["atOrigin", "withQuery", "originUrl", "appendQuery"],
        "a path segment or a query of a fixed Origin, each encoded; the runtime refuses a \
         request whose URL leaves its origin",
    ),
    (
        "Sky.Core.Http.Origin",
        &["fromString"],
        "a string literal only: any other argument is the compile error [E2023]",
    ),
    (
        "Sky.Core.WebSocket",
        &[
            "connectAtOrigin",
            "connectAtOriginRaw",
            "connectAtOriginWith",
            "connectAtOriginWithRaw",
        ],
        "a path segment of a fixed Origin, each encoded, as Http.atOrigin; the runtime \
         refuses a socket whose URL leaves its origin",
    ),
    (
        "Std.Db",
        &[
            "insertRow",
            "insertRowOnly",
            "getById",
            "updateById",
            "updateByIdOnly",
            "deleteById",
            "findOneByField",
            "findManyByField",
            "findByConditions",
            "getByIdDecode",
            "updateFields",
            "insertFields",
            "insertFieldsReturning",
        ],
        "the runtime checks table and column names (safeTable) and binds values",
    ),
    (
        "Std.Db",
        &["open", "defaultMigration", "withSql", "migrateApply"],
        "operator configuration and migrations, written by the developer",
    ),
    (
        "Std.Db",
        &[
            "getField",
            "getString",
            "getInt",
            "getFloat",
            "getBool",
            "fromMaybeString",
            "fromMaybeBytes",
        ],
        "reads a row or wraps a bound value",
    ),
    (
        "Sky.Http.Server",
        &[
            "get",
            "post",
            "put",
            "delete",
            "any",
            "api",
            "rpc",
            "static",
            "staticNotFound",
        ],
        "a route pattern or a folder named at start-up",
    ),
    (
        "Sky.Http.Server",
        &["text", "json", "bytes"],
        "a response body with a content type that a browser does not run as HTML",
    ),
    (
        "Sky.Http.Server",
        &["withHeader", "cookie", "withCookie"],
        "Go refuses a line break in a header; the value is data",
    ),
    (
        "Sky.Http.Server",
        &[
            "param",
            "queryParam",
            "header",
            "getCookie",
            "formValue",
            "headerValues",
        ],
        "an accessor of the request: a source, not a sink",
    ),
    (
        "Sky.Http.Server",
        &["redirectLocal"],
        "it refuses a target that is not a path on this site",
    ),
    (
        "Sky.Http.Server",
        &[
            "withTrustedProxies",
            "withFrameAncestors",
            "withConsoleEmbedOrigin",
            "withConsoleOidc",
            "withConsoleOperators",
        ],
        "configuration set in code at start-up",
    ),
    (
        "Sky.Core.WebSocket",
        &[
            "withHeaders",
            "connectRaw",
            "sendRaw",
            "send",
            "sendBinaryRaw",
            "sendBinary",
            "closeWithCodeRaw",
            "closeWithCode",
            "subscribeWebSocketRaw",
        ],
        "a message or a header of a connection whose URL `defaultCfg` names",
    ),
];

fn string_params(sig: &str) -> bool {
    let mut parts = Vec::new();
    let (mut depth, mut cur) = (0i32, String::new());
    let chars: Vec<char> = sig.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '(' | '{' | '[' => depth += 1,
            ')' | '}' | ']' => depth -= 1,
            _ => {}
        }
        if depth == 0 && c == '-' && chars.get(i + 1) == Some(&'>') {
            parts.push(std::mem::take(&mut cur));
            i += 2;
            continue;
        }
        cur.push(c);
        i += 1;
    }
    parts.push(cur);
    parts.pop();
    parts.iter().any(|p| {
        p.split(|c: char| !c.is_alphanumeric())
            .any(|w| w == "String")
    })
}

#[test]
fn catalogue_classes_every_string_function_of_the_dangerous_modules() {
    let modules = [
        ("Sky.Core.File", "Sky/Core/File.sky"),
        ("Sky.Core.Process", "Sky/Core/Process.sky"),
        ("Sky.Core.Http", "Sky/Core/Http.sky"),
        ("Sky.Core.Http.Origin", "Sky/Core/Http/Origin.sky"),
        ("Std.Db", "Std/Db.sky"),
        ("Sky.Http.Server", "Sky/Http/Server.sky"),
        ("Sky.Core.WebSocket", "Sky/Core/WebSocket.sky"),
        ("Sky.Core.Io", "Sky/Core/Io.sky"),
        ("Std.Csv", "Std/Csv.sky"),
    ];
    let mut unclassed = Vec::new();
    let mut seen_safe = Vec::new();
    for (module, file) in modules {
        let text = std::fs::read_to_string(repo_root().join("sky-stdlib").join(file)).unwrap();
        for line in text.lines() {
            let Some((name, sig)) = line.split_once(" : ") else {
                continue;
            };
            if !name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
                || !name.chars().all(|c| c.is_ascii_alphanumeric())
                || !string_params(sig)
            {
                continue;
            }
            let sink = catalogue::SINKS
                .iter()
                .any(|s| s.module == module && s.name == name);
            let safe = SAFE_ON_PURPOSE
                .iter()
                .any(|(m, names, _)| *m == module && names.contains(&name));
            if safe {
                seen_safe.push((module, name.to_string()));
            }
            if !sink && !safe {
                unclassed.push(format!("{module}.{name}"));
            }
        }
    }
    assert!(
        unclassed.is_empty(),
        "class each as a sink (catalogue.rs) or as safe on purpose (SAFE_ON_PURPOSE): {unclassed:?}"
    );
    for (m, names, _) in SAFE_ON_PURPOSE {
        for n in *names {
            assert!(
                seen_safe.iter().any(|(sm, sn)| sm == m && sn == n),
                "{m}.{n} is listed as safe but is not a String function of the module"
            );
        }
    }
}

/// A stdlib sink partly applied: bound to a `let` name, or given to a stdlib
/// function. A script interpreter named by a path. Standard error as a log.
/// `Path.base` is no sanitiser (`Path.base ".."` is `..`).
#[test]
fn partial_sinks_interpreters_stdio_and_path_base() {
    let src = server(
        r#"handle : Db -> Handler
handle db req =
    let
        run = Db.execRaw db -- expect sky/sql-injection
        _ = List.map (Db.query db) [ req.body ] -- expect sky/sql-injection
    in
    run req.body
        |> Task.andThen (\_ -> Process.run "/usr/local/bin/python3" [ "-c", req.body ]) -- expect sky/command-injection
        |> Task.andThen (\_ -> Process.run "git" [ "log", req.body ])
        |> Task.andThen (\_ -> Io.writeStderr (Secret.reveal (Secret.fromEnv "K"))) -- expect sky/secret-in-log
        |> Task.andThen (\_ -> File.remove ("/srv/files/" ++ Path.base req.body)) -- expect sky/path-traversal
        |> Task.map (\_ -> Server.text "ok")"#,
    )
    .replace(
        "import Std.Log as Log\n",
        "import Std.Log as Log\nimport Sky.Core.Io as Io\nimport Sky.Core.List as List\n",
    );
    check("partials", &src);
}

/// File reads outside `Sky.Core.File`: `Csv.parseStreamFromFile` and
/// `Config.loadFromFile` are path sinks, called directly or passed as a
/// function value (`Task.andThen Csv.parseStreamFromFile`). `File.resolveWithin`
/// before it clears the flow, in both forms.
#[test]
fn file_readers_are_path_sinks_in_both_forms() {
    let src = server(
        r#"handle : Db -> Handler
handle db req =
    Csv.parseStreamFromFile req.body -- expect sky/path-traversal
        |> Task.andThen (\_ -> Task.succeed req.body |> Task.andThen Csv.parseStreamFromFile) -- expect sky/path-traversal
        |> Task.andThen (\_ -> Task.succeed req.body |> Task.andThen File.readFile) -- expect sky/path-traversal
        |> Task.andThen (\_ -> Config.loadFromFile req.body Config.string) -- expect sky/path-traversal
        |> Task.andThen (\_ -> File.resolveWithin "imports" req.body |> Task.andThen Csv.parseStreamFromFile)
        |> Task.andThen (\_ -> File.resolveWithin "imports" req.body |> Task.andThen (\p -> Csv.parseStreamFromFile p))
        |> Task.map (\_ -> Server.text "ok")"#,
    )
    .replace(
        "import Std.Log as Log\n",
        "import Std.Log as Log\nimport Std.Csv as Csv\nimport Std.Config as Config\n",
    );
    check("csv", &src);
}

/// A stdlib reader under another name: a project value, or a `let` name.
#[test]
fn aliased_file_readers_are_followed() {
    let src = server(
        r#"readCsv =
    Csv.parseStreamFromFile


handle : Db -> Handler
handle db req =
    let
        reader = Csv.parseStreamFromFile
    in
    Task.succeed req.body
        |> Task.andThen readCsv -- expect sky/path-traversal
        |> Task.andThen (\_ -> Task.succeed req.body |> Task.andThen reader) -- expect sky/path-traversal
        |> Task.andThen (\_ -> reader req.body) -- expect sky/path-traversal
        |> Task.andThen (\_ -> readCsv req.body) -- expect sky/path-traversal
        |> Task.andThen (\_ -> File.resolveWithin "imports" req.body |> Task.andThen readCsv)
        |> Task.map (\_ -> Server.text "ok")"#,
    )
    .replace("import Std.Log as Log\n", "import Std.Log as Log\nimport Std.Csv as Csv\n");
    check("alias", &src);
}

// ── Every effectful stdlib function is classed ──────────────────────────────

/// Exposed stdlib functions that take a `String` and reach the file system,
/// a child process or the network (`project::security::effects`), but are
/// not sinks, each with the reason, by name. A new such
/// function fails `every_effectful_stdlib_function_is_classed` until it is a
/// sink in catalogue.rs or listed here.
const SAFE_EFFECTS: &[(&str, &[&str], &str)] = &[
    (
        "Sky.Core.Crypto",
        &["chacha20Poly1305Open", "chacha20Poly1305Seal", "xchacha20Poly1305Open", "xchacha20Poly1305Seal"],
        "pure AEAD in memory; the detector reaches a file call through a Go helper it shares",
    ),
    (
        "Sky.Core.File",
        &["tempFile", "tempDir"],
        "a name pattern in the system temporary folder; Go refuses a path separator in it",
    ),
    ("Sky.Core.Http", &["parseQuery"], "parses text in memory; no request is made"),
    (
        "Sky.Core.Process",
        &["write"],
        "standard input of a process the code already started; data, not a command",
    ),
    (
        "Sky.Core.WebSocket",
        &["send", "sendBinary", "closeWithCode"],
        "a message on a connection whose URL `connect` or `defaultCfg` named",
    ),
    ("Sky.Test", &["writeJsonReport"], "the test runner's report, written by `sky test`"),
    ("Std.Analytics", &["erase"], "erases the events of one subject key in the app's own store"),
    (
        "Std.Html.Attributes",
        &["step"],
        "an HTML attribute; the detector reaches a network call through a Go helper it shares",
    ),
    (
        "Std.Spa",
        &["getJson", "postJson", "rpc", "rpcHold", "rpcScrollHold", "rpcWith"],
        "runs in the browser and calls a route of the same site",
    ),
    ("Std.Webview", &["bundled"], "the native shell's bundled build, chosen by the developer"),
    ("Std.Ai.Cloud.Google", &["artifactExists", "bucketLocation", "cancelCustomJob", "createCustomJob", "createService", "deleteCustomJob", "deleteService", "ensureRepository", "getCustomJob", "getOperation", "getService", "grantInvoker", "idToken", "jobFailure", "listCustomJobs", "listServices", "logTail", "packDirectory", "patchService", "quota", "refused", "skus"],
        "Google Cloud API calls of the AI lifecycle, with names and buckets from the developer's configuration",
    ),
    ("Std.Ai.Registry", &["resolve", "version", "allowOnDevice", "block", "datasetVersion", "evidenceAgainst", "forcePromote", "lineage", "openConfigured", "promote", "promoteChecked", "promoteCompared", "promoteIf", "publishPointers", "register", "registerDataset", "registerWith", "rollback", "trainedOn"], "the model registry in the app's configured folder or store; `resolve` and `version` look a name up by SQL with bound values"),
    ("Std.Ai.Pipeline", &["evalAgainst", "evalSuite", "evaluate", "freezeDataset", "pipeline", "promote", "runTask", "warmSlot"], "the AI lifecycle pipeline the developer declares"),
    ("Std.Ai.Train", &["baseFromReference", "decodeEvent", "inputsJson", "workflow"], "training runs in the configured runs folder"),
    ("Std.Ai.Store", &["configured", "fromUrl", "put"], "the artefact store at the configured URL or folder"),
    ("Std.Ai.Device", &["prepare", "provider"], "on-device model slots the developer declares"),
    ("Std.Ai.Endpoint", &["endpoint"], "an AI endpoint slot from the developer's configuration"),
    ("Std.Ai.Eval", &["runAs"], "evaluation suites the developer declares"),
    ("Std.Ai.Failure", &["toErrorWith"],
        "builds an error value; the detector reaches a file call through a shared helper",
    ),
    ("Std.Ai.Local", &["pull", "stopSlot"], "local model slots the developer declares"),
    ("Std.Ai.Provider", &["compatible", "openai"], "an AI provider base URL from the developer's configuration"),
    ("Std.Ai.Serve", &["adapterFrom"], "serving adapters the developer declares"),
    ("Std.Ai.Trace", &["trainingSteps"], "reads the training trace of a configured run"),
    ("Std.Ai.Dataset.Synthetic", &["generator"], "synthetic data generators the developer declares"),
    (
        "Std.Db",
        &["open"],
        "the database the operator configures (a DSN), not request data",
    ),
];

#[test]
fn every_effectful_stdlib_function_is_classed() {
    let effects = project::security::effects::stdlib_effects(
        &repo_root(),
        &repo_root().join("examples/01-hello-world"),
    )
    .unwrap();
    // The Go scan ran: these reach a file only through Go code, not by
    // their kernel family.
    for (m, n) in [
        ("Std.Csv", "parseStreamFromFile"),
        ("Std.Db", "open"),
        ("Std.Image.Canvas", "loadFont"),
    ] {
        assert!(
            effects
                .iter()
                .any(|e| e.module == m && e.name == n && e.string_param),
            "the effect detector does not see {m}.{n}: the Go scan of runtime-go/rt is broken"
        );
    }
    let mut unclassed = Vec::new();
    let mut used = std::collections::BTreeSet::new();
    for e in effects.iter().filter(|e| e.string_param) {
        let (m, n) = (e.module.as_str(), e.name.as_str());
        let sink = catalogue::SINKS
            .iter()
            .any(|s| s.module == m && s.name == n);
        let clean = catalogue::SANITISERS
            .iter()
            .any(|(sm, sn)| *sm == m && *sn == n);
        let safe = SAFE_EFFECTS
            .iter()
            .find(|(sm, names, _)| *sm == m && names.contains(&n));
        if let Some((sm, _, _)) = safe {
            used.insert((*sm, n.to_string()));
        }
        if !sink && !clean && safe.is_none() {
            unclassed.push(format!("{m}.{n} {:?}", e.effects));
        }
    }
    assert!(
        unclassed.is_empty(),
        "these stdlib functions take a String and reach files, processes or the network: class \
         each as a sink (catalogue.rs) or as safe on purpose (SAFE_EFFECTS):\n  {}",
        unclassed.join("\n  ")
    );
    for (m, names, _) in SAFE_EFFECTS {
        for n in *names {
            assert!(
                used.contains(&(*m, n.to_string())),
                "SAFE_EFFECTS lists {m}.{n}, but the detector does not flag it: remove the entry"
            );
        }
    }
}

/// Keys and folders of the AI artefact store and runs, and the working folder
/// of a process, are paths.
#[test]
fn store_keys_and_working_folders_are_paths() {
    let src = server(
        r#"handle : Db -> Handler
handle db req =
    case Store.fromUrl "file:///srv/store" of
        Ok store ->
            Store.putAt store req.body "data" -- expect sky/path-traversal
                |> Task.andThen (\_ -> Process.command "ls" |> Process.withCwd req.body |> Process.runCommand) -- expect sky/path-traversal
                |> Task.map (\_ -> Server.text "ok")

        Err _ ->
            Task.succeed (Server.text "no store")"#,
    )
    .replace(
        "import Std.Log as Log\n",
        "import Std.Log as Log\nimport Std.Ai.Store as Store\n",
    );
    check("store", &src);
}

// ── The catalogue does not contradict itself ────────────────────────────────

/// A function is a sink or safe on purpose, never both: a stale safe entry
/// next to a sink gives two reasons that disagree.
#[test]
fn no_function_is_both_a_sink_and_listed_as_safe() {
    let mut both = Vec::new();
    for (m, names, _) in SAFE_ON_PURPOSE.iter().chain(SAFE_EFFECTS.iter()) {
        for n in *names {
            if catalogue::SINKS
                .iter()
                .any(|s| s.module == *m && s.name == *n)
            {
                both.push(format!("{m}.{n}"));
            }
        }
    }
    both.sort();
    both.dedup();
    assert!(
        both.is_empty(),
        "these are sinks and also listed as safe on purpose; remove the safe entry: {both:?}"
    );
}

/// `Audit.jsonLines` is a builder: the detector of effects does not see it,
/// so only this case fails when its sink entry is removed.
#[test]
fn audit_log_path_is_a_path_sink() {
    let src = server(
        r#"handle : Db -> Handler
handle db req =
    let
        sink = Audit.jsonLines req.body -- expect sky/path-traversal
        fixed = Audit.jsonLines "/var/log/app/audit.jsonl"
    in
    Task.succeed (Server.text "ok")"#,
    )
    .replace(
        "import Std.Log as Log\n",
        "import Std.Log as Log\nimport Std.Audit as Audit\n",
    );
    check("audit-sink", &src);
}

// ── Precision: no page, tuple and record parts, helpers, digests ────────────

/// A test with its own `sky.toml` lines.
fn check_with_toml(tag: &str, src: &str, toml_extra: &str) {
    let p = Project::new(tag, src, toml_extra);
    let r = security::analyse(&repo_root(), &p.dir).unwrap_or_else(|e| panic!("{tag}: {e}\n{src}"));
    let mut want = expected(src);
    want.sort();
    assert_eq!(
        got(&r),
        want,
        "{tag}: findings differ\nfindings: {:#?}\nsource:\n{src}",
        r.findings
    );
}

/// anzellai/sky#564: `Just` passed to a project helper does not make every
/// `Just p` of the program a value the page sends. A stdlib constructor is
/// never a page constructor, and a program with no page has no page values.
#[test]
fn stdlib_constructor_given_to_a_helper_is_no_page_value() {
    let src = format!(
        r#"{HEADER}
wrap : (String -> Maybe String) -> String -> Maybe String
wrap f s =
    f s


lookup : String -> Task Error String
lookup key =
    case Dict.get key (Dict.fromList [ ( "a", "/etc/hostname" ) ]) of
        Just path ->
            File.readFile path

        Nothing ->
            Task.succeed ""


main =
    let
        _ = wrap Just "x"
    in
    Task.run (lookup "a")
"#
    );
    check("no-page-stdlib-ctor", &src);
}

/// The page values that stay: a message constructor of the page given to a
/// project view helper, to a file read and to a redirect through a helper.
/// The same program built for a terminal has no page, so it reports nothing.
#[test]
fn page_constructor_through_a_view_helper_and_no_page_on_a_terminal() {
    let src = |mark: &str| {
        format!(
            r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Task as Task
import Sky.Core.File as File
import Sky.Core.Process as Process
import Sky.Core.Error exposing (Error)
import Sky.Http.Server as Server
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui


type alias Model =
    {{ path : String, note : String }}


type Msg
    = SetPath String
    | RunIt String
    | Loaded (Result Error String)


go : String -> Server.Response
go to =
    Server.redirect to{mark}


field : (String -> Msg) -> Ui.Element Msg
field toMsg =
    Ui.input [ Ui.onInput toMsg ]


init _ =
    ( {{ path = "", note = "" }}, Cmd.none )


update msg model =
    case msg of
        SetPath p ->
            let
                _ = go p
            in
            ( {{ model | path = p }}, Cmd.perform (File.readFile p) Loaded ){mark2}

        RunIt cmd ->
            ( model, Cmd.perform (Process.run cmd []) Loaded ){mark3}

        Loaded _ ->
            ( model, Cmd.none )


view model =
    Ui.column [] [ field SetPath, Ui.input [ Ui.onInput RunIt ] ]


main =
    App.run (App.app {{ init = init, update = update, view = view, subscriptions = \_ -> Sub.none }})
"#,
            mark = mark,
            mark3 = if mark.is_empty() {
                ""
            } else {
                " -- expect sky/command-injection"
            },
            mark2 = if mark.is_empty() {
                ""
            } else {
                " -- expect sky/path-traversal"
            }
        )
    };
    check("page-helper", &src(" -- expect sky/open-redirect"));
    check_with_toml(
        "page-terminal",
        &src(""),
        "\n[app]\ntarget = \"terminal:tui\"\n",
    );
}

/// anzellai/sky#565: a tuple keeps the taint of each part, through a
/// function result and a destructuring `let`; a record keeps the taint of
/// each field, through a result, a parameter and an update.
#[test]
fn tuple_parts_and_record_fields_keep_their_own_taint() {
    let src = server(
        r#"search : String -> ( String, List Db.SqlValue )
search q =
    ( "SELECT id FROM t WHERE name ILIKE ?", [ Db.SqlString ("%" ++ q ++ "%") ] )


unsafeSearch : String -> ( String, List Db.SqlValue )
unsafeSearch q =
    ( "SELECT id FROM t WHERE name = '" ++ q ++ "'", [] )


creds : String -> { token : String, name : String }
creds k =
    { token = Secret.reveal (Secret.fromEnv k), name = "svc" }


logName : { token : String, name : String } -> Task Error ()
logName c =
    Log.info c.name


logToken : { token : String, name : String } -> Task Error ()
logToken c =
    Log.info c.token -- expect sky/secret-in-log


handle : Db -> Handler
handle db req =
    let
        ( sql, params ) = search req.body
        ( bad, none ) = unsafeSearch req.body
        c = creds "K"
        renamed = { c | name = "other" }
    in
    Db.query db sql params
        |> Task.andThen (\_ -> Db.query db bad none) -- expect sky/sql-injection
        |> Task.andThen (\_ -> Log.info c.name)
        |> Task.andThen (\_ -> Log.info renamed.name)
        |> Task.andThen (\_ -> Log.info renamed.token) -- expect sky/secret-in-log
        |> Task.andThen (\_ -> logName c)
        |> Task.andThen (\_ -> logToken c)
        |> Task.map (\_ -> Server.text "ok")"#,
    );
    check("tuple-record-parts", &src);
}

/// anzellai/sky#566: a helper is analysed like inline code. A redirect to a
/// literal path through a helper (and a helper of a helper) is local; a
/// request value through the same helpers is reported at the redirect.
#[test]
fn literal_path_exemption_holds_through_helpers() {
    let src = server(
        r#"go : String -> Response
go to =
    Server.redirect to -- expect sky/open-redirect


goTwice : String -> Response
goTwice to =
    go to


handle : Db -> Handler
handle db req =
    let
        file = Maybe.withDefault "" (Server.param "file" req)
        next = Maybe.withDefault "/" (Server.queryParam "next" req)
    in
    if file == "a" then
        Task.succeed (go ("/static/dl/" ++ file))

    else if file == "b" then
        Task.succeed (goTwice ("/static/dl/" ++ file))

    else if file == "c" then
        Task.succeed (goTwice next)

    else
        Task.succeed (go next)"#,
    );
    check("redirect-helpers", &src);
}

/// anzellai/sky#566: a one-way digest of a secret is not the secret. The
/// secret itself, and a slice of it, still are.
#[test]
fn a_digest_ends_the_taint_of_a_secret() {
    let src = server(
        r#"logDigest : Secret.Secret -> Task Error ()
logDigest token =
    Log.info ("token digest " ++ String.left 8 (Crypto.sha256 (Secret.reveal token)))


digestOf : String -> String
digestOf s =
    Crypto.hmacSha256 "salt" s


handle : Db -> Handler
handle db req =
    let
        t = Secret.fromEnv "T"
    in
    logDigest t
        -- A MAC under a known key tests the message: a secret there stays one.
        |> Task.andThen (\_ -> Log.info (digestOf (Secret.reveal t))) -- expect sky/secret-in-log
        |> Task.andThen (\_ -> Log.info (String.left 4 (Secret.reveal t))) -- expect sky/secret-in-log
        |> Task.andThen (\_ -> Db.execRaw db (Crypto.sha256 req.body)) -- expect sky/sql-injection
        |> Task.map (\_ -> Server.text "ok")"#,
    )
    .replace(
        "import Std.Log as Log\n",
        "import Std.Log as Log\nimport Sky.Core.Crypto as Crypto\n",
    );
    check("digest", &src);
    // The falsifier: with no digest listed, the digest of a secret is the
    // secret again.
    let mut cat = Catalogue::default();
    cat.digests.clear();
    let r = run_with("digest-mut", &src, &cat);
    assert!(
        r.findings
            .iter()
            .filter(|f| f.rule == catalogue::SECRET_IN_LOG)
            .count()
            > 1,
        "with no digests the digest lines must be reported: {:#?}",
        r.findings
    );
}

/// anzellai/sky#566: request text given as argv to a fixed script of an
/// interpreter is data, not code. Code for the interpreter (`-e`), a script
/// path from the request and a program name from the request are reported.
#[test]
fn interpreter_argv_after_a_fixed_script_is_data() {
    let src = server(
        r#"convertScript : String
convertScript =
    "tools/convert.js"


handle : Db -> Handler
handle db req =
    Process.run "node" [ convertScript, req.body ]
        |> Task.andThen (\_ -> Process.run "node" [ "tools/convert.js", req.body ])
        |> Task.andThen (\_ -> Process.command "python3" |> Process.withArgs [ "tools/x.py", req.body ] |> Process.runCommand |> Task.map (\_ -> ""))
        |> Task.andThen (\_ -> Process.run "node" [ "-e", req.body ]) -- expect sky/command-injection
        |> Task.andThen (\_ -> Process.run "node" [ req.body ]) -- expect sky/command-injection
        |> Task.andThen (\_ -> Process.run "env" [ "tools/x", req.body ]) -- expect sky/command-injection
        |> Task.andThen (\_ -> Process.run req.body []) -- expect sky/command-injection
        |> Task.map Server.text"#,
    );
    check("interpreter-argv", &src);
}

// ── Precision after v0.35.8 (PR #570): flows the analyser still got wrong ──

/// A CLI program with the module header of the flow tests below.
fn cli(body: &str) -> String {
    format!(
        "{HEADER}import Sky.Core.Crypto as Crypto\nimport Sky.Core.System as System\nimport Sky.Core.Json.Decode as Decode\n\n\n{body}\n"
    )
}

/// A custom type whose constructors hold no text cannot carry text.
#[test]
fn an_enumeration_does_not_carry_text() {
    let src = server(
        r#"type Role
    = Viewer
    | Admin


roleOf : String -> Maybe Role
roleOf s =
    Dict.get s (Dict.fromList [ ( "admin", Admin ), ( "viewer", Viewer ) ])


type Named
    = Named String


handle : Db -> Handler
handle db req =
    let
        dir =
            roleOf req.body
                |> Maybe.map (\r -> if r == Admin then "/srv/a" else "/srv/v")
                |> Maybe.withDefault "/srv/v"
        named =
            Just (Named req.body)
                |> Maybe.map (\_ -> "/srv/n")
                |> Maybe.withDefault "/srv/n"
    in
    File.readFile dir
        |> Task.andThen (\_ -> File.readFile named) -- expect sky/path-traversal
        |> Task.map (\_ -> Server.text "ok")"#,
    );
    check("enum", &src);
}

/// A secret used as the search text of `String.replace` (a mask), or as the
/// key of an HMAC, is not in the result. As the replacement, or as the
/// message of an HMAC, it is.
#[test]
fn a_mask_and_an_hmac_key_do_not_reveal_the_secret() {
    let src = cli(r#"key : Secret.Secret
key =
    Secret.fromEnv "KEY"


mask : String -> String
mask text =
    String.replace (Secret.reveal key) "***" text


main =
    Log.info (mask (System.getenvOr "OUT" ""))
        |> Task.andThen (\_ -> Log.info ("person " ++ Crypto.hmacSha256 (Secret.reveal key) "p1"))
        |> Task.andThen (\_ -> Log.info ("sig " ++ Crypto.hmacSha512 (Secret.reveal key) "p1"))
        |> Task.andThen (\_ -> Log.info (String.replace "x" (Secret.reveal key) "axb")) -- expect sky/secret-in-log
        |> Task.andThen (\_ -> Log.info (Crypto.hmacSha256 "k" (Secret.reveal key))) -- expect sky/secret-in-log"#);
    check("mask-hmac", &src);
}

/// The request parameter of a function given to `App.withRequest` is the
/// request the HTTP runtime makes. It does not take the taint of the app
/// value (here a revealed secret in the model of `init`). The model
/// parameter still does.
#[test]
fn a_request_callback_does_not_take_the_app_taint() {
    let src = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Task as Task
import Sky.Core.Secret as Secret
import Sky.Core.Error exposing (Error)
import Sky.Http.Server exposing (Request)
import Std.App as App
import Std.Cmd as Cmd
import Std.Log as Log
import Std.Sub as Sub
import Std.Ui as Ui


type alias Model =
    { tok : String, host : String }


type Msg
    = Noop


init _ =
    ( { tok = Secret.reveal (Secret.fromEnv "TOKEN"), host = "" }, Cmd.none )


update msg model =
    ( model, Cmd.none )


view model =
    Ui.text "hi"


onRequest : Request -> Model -> ( Model, Cmd Msg )
onRequest req model =
    ( { model | host = req.host }
    , Cmd.batch
        [ Cmd.perform (Log.info ("host " ++ req.host)) (\_ -> Noop)
        , Cmd.perform (Log.info ("tok " ++ model.tok)) (\_ -> Noop) -- expect sky/secret-in-log
        ]
    )


main =
    App.app { init = init, update = update, view = view, subscriptions = \_ -> Sub.none }
        |> App.withRequest onRequest
        |> App.run
"#;
    check("request-callback", src);
}

/// A fold masks each secret of a list in a text: the list reaches the
/// result only through the function, as the element. A fold that appends
/// the element is still found.
#[test]
fn a_fold_follows_the_element_and_the_accumulator() {
    let src = cli(r#"mask : List String -> String -> String
mask secrets text =
    List.foldl
        (\s acc ->
            if s == "" then
                acc

            else
                String.replace s "***" acc
        )
        text
        secrets


join : List String -> String
join xs =
    List.foldl (\x acc -> acc ++ x) "" xs


main =
    Log.info (mask [ Secret.reveal (Secret.fromEnv "KEY") ] (System.getenvOr "OUT" ""))
        |> Task.andThen (\_ -> Log.info (join [ Secret.reveal (Secret.fromEnv "KEY") ])) -- expect sky/secret-in-log
        |> Task.andThen (\_ -> Log.info (List.foldl String.append "" [ Secret.reveal (Secret.fromEnv "KEY") ])) -- expect sky/secret-in-log"#);
    check("fold", &src);
}

/// The forms of page handlers that go through helpers: a helper that maps a
/// lambda over the handlers it gets, a builder that returns a handler in a
/// record, and a wrapper that returns a function.
#[test]
fn page_constructors_through_helpers() {
    let src = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Task as Task
import Sky.Core.File as File
import Sky.Core.String as String
import Sky.Core.Error exposing (Error)
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui


type Msg
    = SetA String
    | SetB String
    | SetC String
    | Saved (Result Error ())


init _ =
    ( { a = "" }, Cmd.none )


update msg model =
    case msg of
        SetA p ->
            ( model, Cmd.perform (File.writeFile p "x") Saved ) -- expect sky/path-traversal

        SetB p ->
            ( model, Cmd.perform (File.writeFile p "x") Saved ) -- expect sky/path-traversal

        SetC p ->
            ( model, Cmd.perform (File.writeFile p "x") Saved ) -- expect sky/path-traversal

        Saved _ ->
            ( model, Cmd.none )


tabs items =
    List.map (\( l, toMsg ) -> Ui.input [ Ui.onInput toMsg ]) items


field l m =
    { label = l, msg = m }


viewField f =
    Ui.input [ Ui.onInput f.msg ]


withTrim f s =
    f (String.trim s)


view model =
    Ui.column []
        (tabs [ ( "A", SetA ) ]
            ++ List.map viewField [ field "B" SetB ]
            ++ [ Ui.input [ Ui.onInput (withTrim SetC) ] ]
        )


main =
    App.run (App.app { init = init, update = update, view = view, subscriptions = \_ -> Sub.none })
"#;
    check("page-helpers", src);
}

/// A partly applied stdlib function given as an argument runs with the data
/// of the call, also at a request parameter.
#[test]
fn a_partly_applied_function_gets_the_data_of_the_call() {
    let src = server(
        r#"handle : Db -> Handler
handle db req =
    let
        logs = List.map (List.map (\r -> Log.info r.host)) [ [ { req | host = Secret.reveal (Secret.fromEnv "KEY") } ] ] -- expect sky/secret-in-log
    in
    Task.succeed (Server.text "ok")"#,
    );
    check("partial-request", &src);
}

/// A nested recursive custom type ends, and it carries the text it holds.
/// A custom type of the project named like a stdlib type is judged by its
/// own constructors.
#[test]
fn nested_recursive_and_shadowing_custom_types() {
    let src = server(
        r#"type Nest a
    = Nil
    | Cons a (Nest (Maybe a))


type Attribute
    = Attribute String


nestOf : String -> Nest Int
nestOf s =
    Dict.get s (Dict.fromList [ ( "a", Nil ) ]) |> Maybe.withDefault Nil


errOf : String -> Attribute
errOf s =
    Dict.get s (Dict.fromList [ ( "a", Attribute "x" ) ]) |> Maybe.withDefault (Attribute "y")


handle : Db -> Handler
handle db req =
    let
        p = Just (nestOf req.body) |> Maybe.map (\_ -> "/srv/n") |> Maybe.withDefault "/srv/n"
        q = Just (errOf req.body) |> Maybe.map (\_ -> "/srv/e") |> Maybe.withDefault "/srv/e"
    in
    File.readFile p -- expect sky/path-traversal
        |> Task.andThen (\_ -> File.readFile q) -- expect sky/path-traversal
        |> Task.map (\_ -> Server.text "ok")"#,
    );
    check("nested-types", &src);
}

/// A curried function given to a container call returns a function the
/// check does not follow, which can move a field: the data is still found
/// where it is read.
#[test]
fn a_curried_function_through_a_container_keeps_the_flow() {
    let src = cli(r#"type alias Rec =
    { key : String, note : String }


rec : Rec
rec =
    { key = Secret.reveal (Secret.fromEnv "KEY"), note = "" }


setNote : Rec -> Rec -> Rec
setNote a =
    \b -> { b | note = b.key }


main =
    Log.info (List.foldl (\x -> \acc -> { acc | note = acc.key }) rec [ 1 ]).note -- expect sky/secret-in-log
        |> Task.andThen (\_ -> Log.info (List.map2 (\x -> \y -> { y | note = y.key }) [ 1 ] [ rec ] |> List.map (\e -> e.note) |> String.join ",")) -- expect sky/secret-in-log
        |> Task.andThen (\_ -> Log.info (List.map2 setNote [ rec ] [ rec ] |> List.map (\e -> e.note) |> String.join ",")) -- expect sky/secret-in-log"#);
    check("curried", &src);
}

/// A parameter put deeper than the path cap, through a function summary,
/// is still found where its field is read.
#[test]
fn a_parameter_deeper_than_the_path_cap_keeps_the_flow() {
    let src = cli(r#"wrapDeep p =
    { l1 = { l2 = { l3 = { l4 = p } } } }


unwrap q =
    (wrapDeep q).l1.l2.l3.l4.key


main =
    Log.info (unwrap { key = Secret.reveal (Secret.fromEnv "KEY"), cell = "c" }) -- expect sky/secret-in-log"#);
    check("deep-param", &src);
}

/// A parameter nested deeper than the shape cap, or inside a record that is
/// flattened (a list element), is still found where its field is read.
#[test]
fn a_flattened_part_of_a_parameter_keeps_the_flow() {
    let src = cli(r#"inList p =
    List.map (\r -> r.a.key) [ { a = p } ]


deep p =
    { l1 = { l2 = { l3 = { l4 = { l5 = p } } } } }


unwrapDeep q =
    (deep q).l1.l2.l3.l4.l5.key


main =
    Log.info (String.join "," (inList { key = Secret.reveal (Secret.fromEnv "K"), cell = "c" })) -- expect sky/secret-in-log
        |> Task.andThen (\_ -> Log.info (unwrapDeep { key = Secret.reveal (Secret.fromEnv "K"), cell = "c" })) -- expect sky/secret-in-log"#);
    check("flattened-part", &src);
}

/// More than eight parts of one parameter in one value widen to the whole
/// parameter, somewhere in the value: a later field read still finds the
/// data of the part it reads.
#[test]
fn many_parts_of_a_parameter_keep_the_flow() {
    let src = cli(r#"type alias Item =
    { key : String }


type alias Bag =
    { a : Item, b : Item, c : Item, d : Item, e : Item, f : Item, g : Item, h : Item, i : Item }


choose : Int -> Bag -> String
choose n bag =
    let
        it =
            case n of
                1 -> bag.a
                2 -> bag.b
                3 -> bag.c
                4 -> bag.d
                5 -> bag.e
                6 -> bag.f
                7 -> bag.g
                8 -> bag.h
                _ -> bag.i
    in
    it.key


empty : Item
empty =
    { key = "" }


main =
    Log.info (choose 1 { a = { key = Secret.reveal (Secret.fromEnv "K") }, b = empty, c = empty, d = empty, e = empty, f = empty, g = empty, h = empty, i = empty }) -- expect sky/secret-in-log"#);
    check("many-parts", &src);
}

/// With no message type known anywhere (no annotated view, no `Cmd` or
/// `Sub` of a concrete type) and an open view, a constructor of the project
/// given to a view helper is page data.
#[test]
fn an_open_view_with_no_known_message_type_keeps_page_data() {
    let src = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Task as Task
import Sky.Core.File as File
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui


type Msg
    = SetA String


init _ =
    ( { a = "" }, Cmd.none )


update msg model =
    case msg of
        SetA p ->
            let
                read = File.readFile p -- expect sky/path-traversal
            in
            ( { model | a = p }, Cmd.none )


tabs items =
    List.map (\( l, toMsg ) -> Ui.input [ Ui.onInput toMsg ]) items


view model =
    Ui.column [] (tabs [ ( "A", SetA ) ])


main =
    App.run (App.app { init = init, update = update, view = view, subscriptions = \_ -> Sub.none })
"#;
    check("open-view", src);
}

/// With the message type known (here from a `Cmd`), a constructor of
/// another project type given to a helper in an open view is not page
/// data.
#[test]
fn an_open_view_does_not_make_other_constructors_page_data() {
    let src = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Task as Task
import Sky.Core.File as File
import Sky.Core.Error exposing (Error)
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui


type Msg
    = Saved (Result Error ())


type Arg
    = Str String


init _ =
    ( {}, Cmd.perform (File.writeFile "/srv/a" "x") Saved )


update msg model =
    ( model, Cmd.none )


fmt f s =
    case f s of
        Str t ->
            let
                read = File.readFile t
            in
            t


view model =
    Ui.column [] [ Ui.text (fmt Str "label") ]


main =
    App.run (App.app { init = init, update = update, view = view, subscriptions = \_ -> Sub.none })
"#;
    check("open-view-other", src);
}

/// A field accessor given to a container call takes a part of a record:
/// the data is still found where it is read.
#[test]
fn an_accessor_through_a_container_keeps_the_flow() {
    let src = cli(r#"type alias Ctx =
    { inner : { key : String, cell : String } }


ctx : Ctx
ctx =
    { inner = { key = Secret.reveal (Secret.fromEnv "KEY"), cell = "c" } }


main =
    Task.succeed ctx
        |> Task.map .inner
        |> Task.andThen (\i -> Log.info i.key) -- expect sky/secret-in-log"#);
    check("accessor", &src);
}
