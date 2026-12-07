//! The v0.33.0 source lints in `lower/src/store_lint.rs`, pinned in both
//! directions:
//!
//! * SQL text built at run time given to `Db.query`, `Db.exec` or
//!   `Db.unsafeFindWhere` warns (SQL injection); a literal, a top-level
//!   `String` constant and `++` of those do not.
//! * `Crypto.sha1` / `Crypto.md5` (deprecated aliases) warn and name
//!   `Crypto.sha256` and the `legacy*` name; `Crypto.legacySha1` does not.
//!
//! Both are warnings: the program still builds.

use project::emit_example_warnings;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() {
            return dir;
        }
        assert!(dir.pop(), "could not locate repo root");
    }
}

/// The warnings of a project whose `src/Main.sky` is `main`.
fn warnings(tag: &str, main: &str) -> Vec<String> {
    let uniq = format!(
        "sky-sqlhashlint-{tag}-{}-{}",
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
        "name = \"lint\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src").join("Main.sky"), main).unwrap();
    let out = emit_example_warnings(&repo_root(), &dir).unwrap_or_else(|e| panic!("emit: {e}"));
    let _ = std::fs::remove_dir_all(&dir);
    out
}

const SQL_HEADER: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Task as Task
import Sky.Core.Error exposing (Error)
import Std.Db as Db exposing (Db)
import Std.Log exposing (println)


selectUsers : String
selectUsers =
    "SELECT id, name FROM users"


"#;

fn sql_warnings(tag: &str, body: &str) -> Vec<String> {
    let main = format!(
        "{SQL_HEADER}{body}\n\n\nmain =\n    let\n        _ =\n            run\n    in\n    println \"ok\"\n"
    );
    warnings(tag, &main)
        .into_iter()
        .filter(|w| w.contains("SQL text built at run time"))
        .collect()
}

#[test]
fn sql_built_from_request_data_warns() {
    let w = sql_warnings(
        "computed",
        r#"run : Db -> String -> Task Error Int
run db name =
    let
        _ =
            Db.query db ("SELECT * FROM users WHERE name = '" ++ name ++ "'") []

        _ =
            Db.unsafeFindWhere db "users" ("name = '" ++ name ++ "'") []
    in
    Db.exec db ("DELETE FROM users WHERE name = '" ++ name ++ "'") []"#,
    );
    assert_eq!(w.len(), 3, "one warning per call: {w:#?}");
    assert!(w.iter().any(|m| m.contains("`Db.query`")));
    assert!(w.iter().any(|m| m.contains("`Db.exec`")));
    assert!(w.iter().any(|m| m.contains("`Db.unsafeFindWhere`")));
    assert!(w.iter().all(|m| m.contains("parameter list")));
}

#[test]
fn fixed_sql_text_does_not_warn() {
    let w = sql_warnings(
        "fixed",
        r#"run : Db -> String -> Task Error Int
run db name =
    let
        _ =
            Db.query db selectUsers []

        _ =
            Db.query db (selectUsers ++ " WHERE name = ?") [ name ]

        _ =
            Db.unsafeFindWhere db "users" "name = ?" [ name ]

        sql =
            """
            SELECT id FROM users WHERE name = ?
            """

        _ =
            Db.query db sql [ name ]
    in
    Db.exec db "DELETE FROM users WHERE name = ?" [ name ]"#,
    );
    assert!(w.is_empty(), "fixed SQL text must not warn: {w:#?}");
}

fn hash_warnings(tag: &str, expr: &str) -> Vec<String> {
    let main = format!(
        "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.Crypto as Crypto\nimport Std.Log exposing (println)\n\n\n\
         digest : String -> String\ndigest s =\n    {expr}\n\n\n\
         main =\n    println (digest \"x\")\n"
    );
    warnings(tag, &main)
        .into_iter()
        .filter(|w| w.contains("is deprecated"))
        .collect()
}

#[test]
fn crypto_sha1_and_md5_warn_and_name_the_replacements() {
    let w = hash_warnings("sha1", "Crypto.sha1 s ++ Crypto.md5 s");
    assert_eq!(w.len(), 2, "{w:#?}");
    assert!(w
        .iter()
        .any(|m| m.contains("`Crypto.sha1`") && m.contains("Crypto.legacySha1")));
    assert!(w
        .iter()
        .any(|m| m.contains("`Crypto.md5`") && m.contains("Crypto.legacyMd5")));
    assert!(w.iter().all(|m| m.contains("Crypto.sha256")));
}

#[test]
fn the_legacy_names_do_not_warn() {
    let w = hash_warnings(
        "legacy",
        "Crypto.legacySha1 s ++ Crypto.legacyMd5 s ++ Crypto.sha256 s",
    );
    assert!(w.is_empty(), "{w:#?}");
}

/// A zero-argument binding is linted too (v0.33.0 P4 follow-up): `main = …`
/// is lowered on its own path, and the lints ran only from function
/// lowering, so a deprecated hash or run-time SQL text written straight in
/// `main` passed without a warning.
#[test]
fn a_deprecated_hash_in_main_warns() {
    let main = "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\
                import Sky.Core.Crypto as Crypto\nimport Std.Log exposing (println)\n\n\n\
                main =\n    println (Crypto.sha1 \"x\")\n";
    let w: Vec<String> = warnings("caf-main-hash", main)
        .into_iter()
        .filter(|w| w.contains("is deprecated"))
        .collect();
    assert_eq!(w.len(), 1, "{w:#?}");
    assert!(w[0].contains("`Crypto.sha1`"), "{w:#?}");
}

/// The same for a zero-argument CAF other than `main`.
#[test]
fn a_deprecated_hash_in_a_caf_warns() {
    let main = "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\
                import Sky.Core.Crypto as Crypto\nimport Std.Log exposing (println)\n\n\n\
                fingerprint : String\nfingerprint =\n    Crypto.md5 \"x\"\n\n\n\
                main =\n    println fingerprint\n";
    let w: Vec<String> = warnings("caf-value-hash", main)
        .into_iter()
        .filter(|w| w.contains("is deprecated"))
        .collect();
    assert_eq!(w.len(), 1, "{w:#?}");
    assert!(w[0].contains("`Crypto.md5`"), "{w:#?}");
}

/// Run-time SQL text in `main` warns.
#[test]
fn sql_built_at_run_time_in_main_warns() {
    let main = format!(
        "{SQL_HEADER}main =\n    let\n        _ =\n            Db.connect ()\n                |> Task.andThen (\\db -> Db.exec db (\"DELETE FROM \" ++ String.fromInt 3) [])\n                |> Task.run\n    in\n    println \"ok\"\n"
    );
    let w: Vec<String> = warnings("caf-main-sql", &main)
        .into_iter()
        .filter(|w| w.contains("SQL text built at run time"))
        .collect();
    assert_eq!(w.len(), 1, "{w:#?}");
}

/// v0.33.0: `App.withPublicRpc` and `App.withClientInput` are deprecated
/// no-ops. Each call warns with `[W1105]` and the program still builds, on
/// every target (here the default `web`).
#[test]
fn the_deprecated_trust_builders_warn_w1105() {
    let main = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Std.App as App
import Std.Ui as Ui


type Msg
    = Go


update : Msg -> Int -> ( Int, Cmd Msg )
update _ n =
    ( n + 1, Cmd.none )


main =
    App.run
        (App.app
            { init = \_ -> ( 0, Cmd.none )
            , update = update
            , view = \n -> Ui.text (String.fromInt n)
            , subscriptions = \_ -> Sub.none
            }
            |> App.withNotFound ()
            |> App.withPublicRpc [ "Go" ]
            |> App.withClientInput [ "Go" ]
        )
"#;
    let w: Vec<String> = warnings("trustbuilders", main)
        .into_iter()
        .filter(|w| w.contains("[W1105]"))
        .collect();
    assert_eq!(w.len(), 2, "one W1105 per call: {w:#?}");
    assert!(w.iter().any(|m| m.contains("App.withPublicRpc")));
    assert!(w.iter().any(|m| m.contains("App.withClientInput")));
}
