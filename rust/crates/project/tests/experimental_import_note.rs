//! #292: an app that imports an experimental stdlib module gets one note at
//! build, at the import line, naming the module and the policy page
//! (`docs/policy/stability.md`). A stable module gets none.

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

fn notes(tag: &str, import: &str) -> Vec<String> {
    let main = format!(
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         {import}\n\
         import Std.Log exposing (println)\n\n\n\
         main =\n    println \"ok\"\n"
    );
    let dir = std::env::temp_dir().join(format!(
        "sky-exp-note-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"exp-note\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src").join("Main.sky"), main).unwrap();
    let warnings =
        emit_example_warnings(&repo_root(), &dir).unwrap_or_else(|e| panic!("emit failed: {e}"));
    let _ = std::fs::remove_dir_all(&dir);
    warnings
        .into_iter()
        .filter(|w| w.contains("is experimental"))
        .collect()
}

#[test]
fn an_experimental_import_gets_one_note() {
    let n = notes("cpace", "import Std.Crypto.Cpace as Cpace");
    assert_eq!(n.len(), 1, "{n:#?}");
    assert!(
        n[0].contains("`Std.Crypto.Cpace` is experimental"),
        "{}",
        n[0]
    );
    assert!(n[0].contains("docs/policy/stability.md"), "{}", n[0]);
    assert!(!n[0].contains('\n'), "the note is one line: {}", n[0]);
}

#[test]
fn a_stable_import_gets_none() {
    let n = notes("noise", "import Std.Crypto.Noise as Noise");
    assert!(n.is_empty(), "{n:#?}");
}
