//! `front_half_checked` stops at the checked program (#350, cause 6).
//!
//! It runs every gate `front_half_errors` runs before the lowering (names,
//! types, exhaustiveness) and returns the same diagnostics for them, and it
//! does not lower: an error only the lowering finds passes it, and
//! `front_half_errors` still reports that error at the user's source.

use project::{front_half_checked, front_half_errors};
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
        .to_path_buf()
}

fn fixture(tag: &str, main: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "sky-front-half-checked-{tag}-{seq}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("sky.toml"), "[project]\nname = \"fhc\"\n").unwrap();
    std::fs::write(dir.join("src/Main.sky"), main).unwrap();
    dir
}

const HEAD: &str = "module Main exposing (main)\n\n\
                    import Sky.Core.Prelude exposing (..)\n\
                    import Std.Log exposing (println)\n";

#[test]
fn a_lowering_only_error_passes_the_checked_front_half() {
    let src =
        format!("{HEAD}import Github.Com.Nothere.Pkg as P\n\n\nmain =\n    println (P.lookup 1)\n");
    let dir = fixture("lowering", &src);
    assert!(
        front_half_checked(&root(), &dir, None).is_ok(),
        "the checked front half must not lower the program"
    );
    let errors = front_half_errors(&root(), &dir, None);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].rendered.starts_with(
            "src/Main.sky:9:13: `Github.Com.Nothere.Pkg` has no generated FFI surface"
        ),
        "{}",
        errors[0].rendered
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_checked_front_half_reports_what_the_full_one_reports_before_lowering() {
    for (tag, body) in [
        ("type", "main =\n    println (1 + \"a\")\n"),
        ("name", "main =\n    println missing\n"),
        (
            "exhaustive",
            "type T = A | B\n\n\nf t =\n    case t of\n        A ->\n            \"a\"\n\n\nmain =\n    println (f A)\n",
        ),
    ] {
        let dir = fixture(tag, &format!("{HEAD}\n\n{body}"));
        let checked = front_half_checked(&root(), &dir, None)
            .err()
            .unwrap_or_else(|| panic!("{tag}: the checked front half must fail"));
        let full = front_half_errors(&root(), &dir, None);
        let text = |v: &[project::diagnostics::Reported]| -> Vec<String> {
            v.iter().map(|d| d.rendered.clone()).collect()
        };
        assert_eq!(text(&checked), text(&full), "{tag}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
