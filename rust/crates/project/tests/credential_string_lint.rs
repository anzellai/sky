//! The `[E2021]` warning (`project/src/credential_lint.rs`): a credential held
//! as a `String`, pinned in both directions.
//!
//! It fires on a record field or a top-level function parameter whose type is
//! `String` or `Maybe String` and whose name has a credential word as its head
//! noun. It must not fire on a field ABOUT a credential (`tokenCount`,
//! `tokenUrl`, `passwordHash`), on a `Secret`, on a name with no credential
//! word, or on a `Ui.form` submit record (whose fields must be `String`).

use project::emit_example_warnings;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() {
            return dir;
        }
        assert!(
            dir.pop(),
            "could not locate repo root (no sky-stdlib ancestor)"
        );
    }
}

fn credential_warnings(tag: &str, body: &str) -> Vec<String> {
    let main = format!(
        r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Secret as Secret exposing (Secret)
import Std.Log exposing (println)


{body}


main =
    println "ok"
"#
    );
    let uniq = format!(
        "sky-credlint-{tag}-{}-{}",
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
        "name = \"cred-lint\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src").join("Main.sky"), main).unwrap();
    let warnings =
        emit_example_warnings(&repo_root(), &dir).unwrap_or_else(|e| panic!("emit failed: {e}"));
    let _ = std::fs::remove_dir_all(&dir);
    warnings
        .into_iter()
        .filter(|w| w.starts_with("[E2021]"))
        .collect()
}

#[test]
fn record_fields_and_a_parameter_holding_a_credential_warn() {
    let w = credential_warnings(
        "pos",
        r#"type alias Config =
    { apiKey : String
    , password : Maybe String
    , host : String
    }


type Msg
    = GotToken { refresh_token : String }


connect : String -> String -> Int
connect host token =
    String.length host + String.length token"#,
    );
    assert_eq!(w.len(), 4, "{w:#?}");
    for decl in [
        "`apiKey : String`",
        "`password : Maybe String`",
        "`refresh_token : String`",
        "`token : String`",
    ] {
        assert!(w.iter().any(|m| m.contains(decl)), "missing {decl}: {w:#?}");
    }
    assert!(w[0].contains("Make it a `Secret`"), "{}", w[0]);
    assert!(
        w[0].contains("Secret.fromEnv / Secret.fromString"),
        "{}",
        w[0]
    );
    assert!(
        w[0].contains("docs/errors/E2021-credential-as-string.md"),
        "{}",
        w[0]
    );
}

#[test]
fn fields_about_a_credential_secrets_and_other_names_do_not_warn() {
    let w = credential_warnings(
        "neg",
        r#"type alias Usage =
    { tokenCount : Int
    , tokenUrl : String
    , tokenExpiresAt : Int
    , passwordHash : String
    , apiKeyName : String
    , csrfToken : String
    , apiKey : Secret
    , password : Maybe Secret
    , email : String
    , name : String
    }


describe : Secret -> String -> String
describe token tokenUrl =
    tokenUrl"#,
    );
    assert!(w.is_empty(), "{w:#?}");
}

#[test]
fn a_form_submit_record_is_exempt() {
    let w = credential_warnings(
        "form",
        r#"type alias SignInForm =
    { email : String
    , password : String
    }


type Msg
    = DoSignIn SignInForm
    | DoReset { newPassword : String }


onSubmit : a -> Int
onSubmit _ =
    0


forms : List Int
forms =
    [ onSubmit DoSignIn
    , onSubmit DoReset
    ]"#,
    );
    assert!(w.is_empty(), "{w:#?}");
}

/// #469: a parameter named only `token` that the body compares with a short
/// literal, or cases on with one, is a lexer or parser token, not a
/// credential.
#[test]
fn a_token_parameter_read_as_a_lexical_token_does_not_warn() {
    let w = credential_warnings(
        "lexer",
        r##"isHash : String -> Bool
isHash token =
    token == "#"


isOpen : String -> Bool
isOpen token =
    "(" == token || token == "["


keyword : String -> Int
keyword token =
    case token of
        "let" ->
            1

        "in" ->
            2

        _ ->
            0"##,
    );
    assert!(w.is_empty(), "{w:#?}");
}

/// #469, the other direction: the exemption is narrow. A `token` compared
/// with a long literal (a hard-coded credential), compared with another
/// value, or a more specific name (`accessToken`) still warns.
#[test]
fn a_token_parameter_used_as_a_credential_still_warns() {
    let w = credential_warnings(
        "lexer-pos",
        r##"isDev : String -> Bool
isDev token =
    token == "dev-token-1234567"


matches : String -> String -> Bool
matches expected token =
    token == expected


isHashAccess : String -> Bool
isHashAccess accessToken =
    accessToken == "#"


bearerOf : String -> String
bearerOf token =
    "Bearer " ++ token"##,
    );
    assert_eq!(w.len(), 4, "{w:#?}");
    assert_eq!(
        w.iter().filter(|m| m.contains("`token : String`")).count(),
        3,
        "{w:#?}"
    );
    assert!(
        w.iter().any(|m| m.contains("`accessToken : String`")),
        "{w:#?}"
    );
}
