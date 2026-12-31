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

/// #536: a view parameter whose only use is the payload of a Msg constructor
/// (a reset token read from the page URL). A Msg cannot carry a `Secret`, and
/// the update arm wraps the value with `Secret.fromString`, so the warning
/// would have no fix there. A parameter used any other way still warns.
#[test]
fn a_parameter_only_passed_into_a_msg_constructor_does_not_warn() {
    let w = credential_warnings(
        "msgpayload",
        r#"type Msg
    = Submit String
    | WithRecord { token : String }
    | Other


onSubmit : Msg -> Int
onSubmit _ =
    0


view : Int -> String -> Int
view model token =
    onSubmit (Submit token)


viewBoth : Int -> String -> List Int
viewBoth model resetToken =
    [ onSubmit (Submit resetToken), onSubmit (Submit (resetToken)) ]


viewPiped : Int -> String -> List Int
viewPiped model linkToken =
    [ onSubmit (linkToken |> Submit), onSubmit (Submit <| linkToken), onSubmit (WithRecord { token = linkToken }) ]


leak : String -> String
leak token =
    let
        _ =
            Submit token
    in
    "Bearer " ++ token"#,
    );
    assert_eq!(w.len(), 1, "{w:#?}");
    assert!(w[0].contains("`token : String`"), "{w:#?}");
    assert!(!w.iter().any(|m| m.contains("resetToken")), "{w:#?}");
    assert!(!w.iter().any(|m| m.contains("linkToken")), "{w:#?}");
}

/// #557: a codec the program only encodes (a JSON response body that hands
/// a bearer token to the client) is not a stored row. A `Secret` has no
/// place in it either, so the warning has no fix there and does not fire.
/// A codec that is also decoded or stored still warns, and its message no
/// longer claims the value is "a stored row or session state".
#[test]
fn a_codec_that_is_only_encoded_does_not_warn() {
    let w = credential_warnings(
        "sent",
        r#"type alias Grant =
    { accessToken : String }


tokenCodec : Codec { token : String }
tokenCodec =
    Codec.object (\t -> { token = t })
        |> Codec.field "token" .token Codec.string
        |> Codec.buildObject


grantCodec : Codec Grant
grantCodec =
    Codec.auto { accessToken = "" }


respond : String -> String
respond t =
    Codec.toJson tokenCodec { token = t }


grantBody : Grant -> String
grantBody g =
    g |> Codec.toJson grantCodec


readCodec : Codec { apiKey : String }
readCodec =
    Codec.auto { apiKey = "" }


readKey : String -> Result Error { apiKey : String }
readKey s =
    Codec.fromJson readCodec s"#,
    );
    assert!(
        !w.iter().any(|m| m.contains("`token : String`")),
        "an encode-only inline codec must not warn: {w:#?}"
    );
    assert!(
        !w.iter().any(|m| m.contains("accessToken")),
        "an alias only an encode-only codec describes must not warn: {w:#?}"
    );
    let read = w
        .iter()
        .find(|m| m.contains("`apiKey : String`"))
        .expect("a decoded codec still warns");
    assert!(!read.contains("stored row or session state"), "{read}");
    assert!(read.contains("a type a Codec describes"), "{read}");
}
