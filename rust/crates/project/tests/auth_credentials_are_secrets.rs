//! v0.33.0: every credential argument in the stdlib is a `Secret`.
//!
//! A password or a token passed to Std.Auth, `Jwt.decode`,
//! `Middleware.withBasicAuth` or Std.Email as a `String` is a loud `[E2001]`
//! whose `Try:` line says how to wrap it (`Secret.fromString` where the value
//! enters) and names docs/migration/v0.33.md. The same call with the value
//! wrapped compiles. Each case is pinned in both directions.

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

fn build(tag: &str, body: &str) -> Result<Vec<String>, String> {
    let main = format!(
        r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Secret as Secret exposing (Secret)
import Sky.Core.Jwt as Jwt
import Sky.Http.Middleware as Mw
import Sky.Http.Server exposing (Handler)
import Std.Auth as Auth
import Std.Email as Email
import Std.Log exposing (println)


{body}


main =
    println "ok"
"#
    );
    let uniq = format!(
        "sky-authsecret-{tag}-{}-{}",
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
        "name = \"auth-secret\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src").join("Main.sky"), main).unwrap();
    let out = emit_example_warnings(&repo_root(), &dir);
    let _ = std::fs::remove_dir_all(&dir);
    out
}

/// (tag, a body passing a String credential, the same body wrapped).
const CASES: &[(&str, &str, &str)] = &[
    (
        "hash",
        "h : String -> Bool\nh pw =\n    Auth.hashPassword pw |> Result.map (\\_ -> True) |> Result.withDefault False",
        "h : String -> Bool\nh pw =\n    Auth.hashPassword (Secret.fromString pw) |> Result.map (\\_ -> True) |> Result.withDefault False",
    ),
    (
        "verifypw",
        "v : String -> String -> Bool\nv pw hash =\n    Auth.verifyPassword pw hash |> Result.withDefault False",
        "v : String -> String -> Bool\nv pw hash =\n    Auth.verifyPassword (Secret.fromString pw) hash |> Result.withDefault False",
    ),
    (
        "token",
        "t : Secret -> String -> Bool\nt key tok =\n    Auth.verifyToken key tok |> Result.map (\\_ -> True) |> Result.withDefault False",
        "t : Secret -> String -> Bool\nt key tok =\n    Auth.verifyToken key (Secret.fromString tok) |> Result.map (\\_ -> True) |> Result.withDefault False",
    ),
    (
        "jwt",
        "j : Secret -> Int -> String -> Bool\nj key now tok =\n    Jwt.decode (Jwt.hs256 key) now tok |> Result.map (\\_ -> True) |> Result.withDefault False",
        "j : Secret -> Int -> String -> Bool\nj key now tok =\n    Jwt.decode (Jwt.hs256 key) now (Secret.fromString tok) |> Result.map (\\_ -> True) |> Result.withDefault False",
    ),
    (
        "basic",
        "guard : Handler -> Handler\nguard =\n    Mw.withBasicAuth \"admin\" \"pass\"",
        "guard : Handler -> Handler\nguard =\n    Mw.withBasicAuth \"admin\" (Secret.fromEnv \"ADMIN_PASSWORD\")",
    ),
    (
        "email",
        "provider : Email.EmailProvider\nprovider =\n    Email.Resend \"re_key\"",
        "provider : Email.EmailProvider\nprovider =\n    Email.Resend (Secret.fromEnv \"RESEND_API_KEY\")",
    ),
];

#[test]
fn a_string_credential_is_a_loud_error_that_names_the_fix() {
    for (tag, bad, _) in CASES {
        let err = match build(&format!("{tag}-bad"), bad) {
            Ok(w) => panic!("{tag}: a String credential compiled (warnings: {w:?})"),
            Err(e) => e,
        };
        assert!(err.contains("[E2001]"), "{tag}: not E2001:\n{err}");
        assert!(
            err.contains("Since v0.33.0 a password or a token is a `Secret`")
                && err.contains("Secret.fromString form.password")
                && err.contains("docs/migration/v0.33.md"),
            "{tag}: the hint does not name the fix:\n{err}"
        );
    }
}

#[test]
fn a_wrapped_credential_compiles() {
    for (tag, _, good) in CASES {
        if let Err(e) = build(&format!("{tag}-good"), good) {
            panic!("{tag}: the wrapped call does not compile:\n{e}");
        }
    }
}
