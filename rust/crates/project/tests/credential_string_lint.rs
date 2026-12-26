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
import Std.Codec as Codec exposing (Codec)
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


type Event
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

/// #495: the submit constructor reaches `Ui.onSubmit` through a helper's
/// parameter (also through a second helper). The record is still a form
/// record, whether named by the constructor at the call site or by the
/// helper's annotation, so its `String` fields do not warn.
#[test]
fn a_form_record_reached_through_a_helper_parameter_is_exempt() {
    let w = credential_warnings(
        "form-helper",
        r#"type alias Creds =
    { email : String
    , password : String
    }


type Action
    = SubmitSignIn Creds


onSubmit : a -> Int
onSubmit _ =
    0


form : (Creds -> Action) -> Int
form f =
    onSubmit f


outer : (Creds -> Action) -> Int
outer g =
    form g + 1


resetForm : ({ newPassword : String } -> Action) -> Int
resetForm f =
    onSubmit f


view : Int
view =
    outer SubmitSignIn"#,
    );
    assert!(w.is_empty(), "{w:#?}");
}

/// #495, the other direction: a helper whose parameter never reaches
/// `onSubmit` makes no form record.
#[test]
fn a_helper_that_does_not_reach_on_submit_makes_no_form_record() {
    let w = credential_warnings(
        "form-helper-neg",
        r#"type alias Creds =
    { email : String
    , password : String
    }


type Action
    = SubmitSignIn Creds


apply : (Creds -> Action) -> Int
apply f =
    0


view : Int
view =
    apply SubmitSignIn"#,
    );
    assert_eq!(w.len(), 1, "{w:#?}");
    assert!(w[0].contains("`password : String`"), "{w:#?}");
}

/// #497: the build refuses a `Secret` in a Msg, in a client app's model and
/// in a type a `Codec` describes. A Msg payload (and a type it holds) does
/// not warn: the server arm wraps it. A model field and a codec row warn
/// with the pattern that works there, never with "Make it a `Secret`" alone.
#[test]
fn a_credential_where_a_secret_is_refused_gets_the_pattern_that_works() {
    let w = credential_warnings(
        "wire",
        r#"type alias Link =
    { linkToken : String }


type Msg
    = GotLink Link
    | Confirm { token : String }


type Page
    = Checkout { checkoutToken : String }
    | Home


type alias Model =
    { page : Page
    , sessionToken : String
    }


type alias Row =
    { id : String
    , token : String
    }


rowCodec : Codec Row
rowCodec =
    Codec.auto { id = "", token = "" }


update : Msg -> Model -> Model
update msg model =
    model"#,
    );
    assert_eq!(w.len(), 3, "{w:#?}");
    let model: Vec<&String> = w
        .iter()
        .filter(|m| m.contains("in the app's model"))
        .collect();
    assert_eq!(model.len(), 2, "{w:#?}");
    for m in &model {
        assert!(m.contains("Std.Session state"), "{m}");
        assert!(m.contains("App.withSessionState"), "{m}");
    }
    assert!(
        model.iter().any(|m| m.contains("`checkoutToken : String`")),
        "{w:#?}"
    );
    assert!(
        model.iter().any(|m| m.contains("`sessionToken : String`")),
        "{w:#?}"
    );
    let row = w
        .iter()
        .find(|m| m.contains("`token : String`"))
        .expect("the codec row warns");
    assert!(row.contains("a type a Codec describes"), "{row}");
    assert!(row.contains("tokenDigest"), "{row}");
    assert!(row.contains("Crypto.xchachaSeal"), "{row}");
    assert!(!row.contains("Make it a `Secret`"), "{row}");
    assert!(
        !w.iter().any(|m| m.contains("linkToken")),
        "a Msg payload is exempt: {w:#?}"
    );
}

/// Build a project from `files` (path under `src/`, source) with entry
/// `src/Main.sky`, and return its `[E2021]` warnings.
fn project_warnings(tag: &str, files: &[(&str, &str)]) -> Vec<String> {
    let uniq = format!(
        "sky-credlint-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(uniq);
    let src = dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"cred-lint\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    for (path, body) in files {
        std::fs::write(src.join(path), body).unwrap();
    }
    let warnings =
        emit_example_warnings(&repo_root(), &dir).unwrap_or_else(|e| panic!("emit failed: {e}"));
    let _ = std::fs::remove_dir_all(&dir);
    warnings
        .into_iter()
        .filter(|w| w.starts_with("[E2021]"))
        .collect()
}

/// #495: a helper is matched by its module-qualified name. Two modules each
/// define a helper named `helper`; only one passes its parameter to
/// `onSubmit`, so only that module's form record is exempt.
#[test]
fn same_named_helpers_in_two_modules_are_matched_by_module() {
    let w = project_warnings(
        "qual-helper",
        &[
            (
                "FormsA.sky",
                r#"module FormsA exposing (view)


type alias CredsA =
    { email : String
    , password : String
    }


type ActA
    = SubmitA CredsA


onSubmit : a -> Int
onSubmit _ =
    0


helper : (CredsA -> ActA) -> Int
helper f =
    onSubmit f


view : Int
view =
    helper SubmitA
"#,
            ),
            (
                "FormsB.sky",
                r#"module FormsB exposing (view)


type alias CredsB =
    { email : String
    , newPassword : String
    }


type ActB
    = SubmitB CredsB


helper : (CredsB -> ActB) -> Int
helper f =
    0


view : Int
view =
    helper SubmitB
"#,
            ),
            (
                "Main.sky",
                r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.String as String
import Std.Log exposing (println)
import FormsA
import FormsB


main =
    println (String.fromInt (FormsA.view + FormsB.view))
"#,
            ),
        ],
    );
    assert_eq!(w.len(), 1, "{w:#?}");
    assert!(w[0].contains("`newPassword : String`"), "{w:#?}");
}

/// #497: a type is placed by its module-qualified name. Two modules each
/// define a type named `Info`: one a Msg holds (exempt), one a `Codec`
/// describes (the codec-row message). Each gets its own group.
#[test]
fn same_named_types_in_two_modules_are_placed_by_module() {
    let uniq = format!(
        "sky-credlint-qual-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(uniq);
    let src = dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"cred-lint\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    std::fs::write(
        src.join("Wire.sky"),
        r#"module Wire exposing (Info)


type alias Info =
    { linkToken : String }
"#,
    )
    .unwrap();
    std::fs::write(
        src.join("Rows.sky"),
        r#"module Rows exposing (Info, codec)

import Std.Codec as Codec exposing (Codec)


type alias Info =
    { id : String
    , rowToken : String
    }


codec : Codec Info
codec =
    Codec.auto { id = "", rowToken = "" }
"#,
    )
    .unwrap();
    std::fs::write(
        src.join("Main.sky"),
        r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Std.Codec as Codec exposing (Codec)
import Std.Log exposing (println)
import Rows
import Wire


type Msg
    = Got Wire.Info


rows : Codec Rows.Info
rows =
    Rows.codec


main =
    println "ok"
"#,
    )
    .unwrap();
    let warnings =
        emit_example_warnings(&repo_root(), &dir).unwrap_or_else(|e| panic!("emit failed: {e}"));
    let _ = std::fs::remove_dir_all(&dir);
    let w: Vec<String> = warnings
        .into_iter()
        .filter(|w| w.starts_with("[E2021]"))
        .collect();
    assert_eq!(w.len(), 1, "{w:#?}");
    assert!(w[0].contains("`rowToken : String`"), "{w:#?}");
    assert!(w[0].contains("a type a Codec describes"), "{w:#?}");
}
