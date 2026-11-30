//! A world's schemes live in a hash-consed store (#350, cause 3): a
//! `SigRef` is only meaningful with the store it came from, and a
//! `SchemeView` / `SigView` / `Sigs` borrows that store. A salsa query output
//! that held one would either pin an old world's store across revisions (the
//! LSP keeps its db for the whole session) or compare references from two
//! stores. So no salsa query (`skydb`), no LSP code and no project driver
//! names these types: they read a scheme and keep an owned `Scheme` / `Ty`.
//! (`SigRef` is not exported from `ty` at all; the views are, for readers that
//! walk a scheme in place, inside the type layer's own lifetime.)

use std::path::{Path, PathBuf};

const FORBIDDEN: &[&str] = &["SigRef", "PinnedSig", "SchemeView", "SigView", "Sigs<"];

fn crates_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .to_path_buf()
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn salsa_queries_lsp_and_project_hold_no_store_references() {
    let root = crates_dir();
    let mut files = vec![root.join("skydb/src/lib.rs")];
    rust_files(&root.join("sky-lsp/src"), &mut files);
    rust_files(&root.join("project/src"), &mut files);
    assert!(files.len() > 3, "the scanned sources exist: {files:?}");
    let mut hits = Vec::new();
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        for (i, line) in text.lines().enumerate() {
            for word in FORBIDDEN {
                if line.contains(word) {
                    hits.push(format!("{}:{}: {}", f.display(), i + 1, line.trim()));
                }
            }
        }
    }
    assert!(
        hits.is_empty(),
        "a scheme-store reference escapes the type layer (#350):\n{}",
        hits.join("\n")
    );
}
