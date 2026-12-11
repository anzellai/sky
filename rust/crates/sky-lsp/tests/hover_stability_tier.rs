//! #292: hovering the module name of an import shows the module's stability
//! tier (`docs/policy/stability.md`), so an editor user sees that
//! `Std.Crypto.Cpace` is experimental where they import it.

use sky_lsp::Analysis;
use std::path::{Path, PathBuf};
use tower_lsp::lsp_types::{HoverContents, Position, Url};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|p| p.join("sky-stdlib").is_dir())
        .expect("sky-stdlib not found above the crate")
        .to_path_buf()
}

fn hover_at(a: &Analysis, u: &Url, line: u32, character: u32) -> String {
    match a.hover(u, Position { line, character }) {
        Some(h) => match h.contents {
            HoverContents::Markup(m) => m.value,
            _ => String::new(),
        },
        None => String::new(),
    }
}

const MAIN: &str = "module Main exposing (main)\n\
                    import Sky.Core.Prelude exposing (..)\n\
                    import Std.Crypto.Cpace as Cpace\n\
                    import Std.Log exposing (println)\n\
                    \n\
                    main = println \"ok\"\n";

#[test]
fn an_import_hovers_its_stability_tier() {
    let mut a = Analysis::new();
    a.load_stdlib(Some(&repo_root()));
    let u = Url::from_file_path("/tmp/lsp-tier-hover/src/Main.sky").unwrap();
    a.set_document(u.clone(), MAIN.to_string());

    // `Std.Crypto.Cpace` on line 2 (from char 7).
    let cpace = hover_at(&a, &u, 2, 12);
    assert!(cpace.contains("module Std.Crypto.Cpace"), "{cpace:?}");
    assert!(cpace.contains("Stability: EXPERIMENTAL"), "{cpace:?}");

    // `Std.Log` on line 3 is stable.
    let log = hover_at(&a, &u, 3, 9);
    assert!(log.contains("Stability: stable"), "{log:?}");
}
