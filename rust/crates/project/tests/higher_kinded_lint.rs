//! `[W1019]` (`project/src/higher_kinded_lint.rs`): a type variable applied
//! to type arguments warns in v0.34.5 (the error `[E1019]` comes in v0.35.0),
//! and an ordinary annotation does not. The build still succeeds.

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

fn warnings(tag: &str, body: &str) -> Vec<String> {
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
        "sky-hktlint-{tag}-{}-{}",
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
        "name = \"hkt-lint\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src").join("Main.sky"), main).unwrap();
    let warnings =
        emit_example_warnings(&repo_root(), &dir).unwrap_or_else(|e| panic!("emit failed: {e}"));
    let _ = std::fs::remove_dir_all(&dir);
    warnings
        .into_iter()
        .filter(|w| w.contains("1019]"))
        .collect()
}

#[test]
fn a_type_variable_with_arguments_warns_and_is_not_an_error() {
    // One warning for each applied type variable.
    for (tag, body, count) in [
        ("conv", "conv : m Int -> m String\nconv x =\n    x", 2),
        ("poly", "same : m a -> m b\nsame x =\n    x", 2),
        ("alias", "type alias Box m =\n    { value : m Int }", 1),
        ("ctor", "type Wrap f\n    = Wrap (f String)", 1),
        ("paren", "g : (k a b) -> Int\ng _ =\n    0", 1),
    ] {
        let w = warnings(tag, body);
        assert_eq!(w.len(), count, "{body}\n{w:#?}");
        for m in &w {
            assert!(m.starts_with("[W1019]"), "{m}");
            assert!(!m.starts_with("[E1019]"), "{m}");
            assert!(m.contains("no higher-kinded types"), "{m}");
            assert!(m.contains("means `m -> m`"), "{m}");
            assert!(m.contains("v0.35.0"), "{m}");
            assert!(m.contains("E1019-higher-kinded-type.md"), "{m}");
        }
    }
}

#[test]
fn an_ordinary_annotation_does_not_warn() {
    let w = warnings(
        "plain",
        "f : List Int -> List String\nf _ =\n    []\n\n\ng : Maybe a -> Maybe a\ng x =\n    x\n\n\ntype alias Box a =\n    { value : List a }\n\n\ntype Wrap a\n    = Wrap (Maybe a)\n\n\nh : a -> Int\nh _ =\n    0",
    );
    assert!(w.is_empty(), "{w:#?}");
}
