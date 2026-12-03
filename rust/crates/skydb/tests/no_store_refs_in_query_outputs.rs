//! A world's schemes live in a hash-consed store (#350, cause 3): a
//! `SigRef` is only meaningful with the store it came from, and a
//! `SchemeView` / `SigView` / `Sigs` borrows that store. A salsa query output
//! that held one would either pin an old world's store across revisions (the
//! LSP keeps its db for the whole session) or compare references from two
//! stores. So no salsa query (`skydb`), no LSP code and no project driver
//! names these types: they read a scheme and keep an owned `Scheme` / `Ty`.
//! (`SigRef` is not exported from `ty` at all; the views are, for readers that
//! walk a scheme in place, inside the type layer's own lifetime.)
//!
//! The same holds for a body table reference (`TyRef`, #350 C3, F10): it is
//! only meaningful in the table it came from. A query output that holds one
//! holds its own table with it (`BodyTypes`, the `infer` query's value),
//! never a table a one-shot lowering shares among its defs
//! (`BodyTableIntake`, built only inside one lowering and dropped with it).
//! So no query signature, no LSP code and no project driver names a bare
//! table reference or a shared builder, the checker's output (`CheckOutput`)
//! holds none, and two defs' `infer` values never share a table.

use std::path::{Path, PathBuf};

const FORBIDDEN: &[&str] = &[
    "SigRef",
    "PinnedSig",
    "SchemeView",
    "SigView",
    "Sigs<",
    "TyRef",
    "TyTableBuilder",
    "ReadBackTarget",
];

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

/// No `#[salsa::tracked]` query returns a body table reference, a table or
/// a shared intake: read from each query's signature in `skydb`.
#[test]
fn no_query_signature_returns_a_table_reference() {
    let src = std::fs::read_to_string(crates_dir().join("skydb/src/lib.rs")).expect("skydb source");
    let lines: Vec<&str> = src.lines().collect();
    let mut queries = 0;
    let mut hits = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if !line.trim_start().starts_with("#[salsa::tracked") {
            continue;
        }
        // The signature: from the attribute to the opening brace.
        let mut sig = String::new();
        for l in &lines[i + 1..] {
            sig.push_str(l);
            if l.contains('{') {
                break;
            }
        }
        if !sig.contains("fn ") {
            continue;
        }
        queries += 1;
        let ret = sig.split("->").nth(1).unwrap_or("");
        for word in ["TyRef", "TyTable", "BodyTableIntake", "ReadBackTarget"] {
            if ret.contains(word) {
                hits.push(format!("skydb/src/lib.rs:{}: {}", i + 2, sig.trim()));
            }
        }
    }
    assert!(queries > 10, "the tracked queries were found: {queries}");
    assert!(
        hits.is_empty(),
        "a query returns a table reference:\n{}",
        hits.join("\n")
    );
}

/// The checker's output names no table type: its fields, read from the
/// `CheckOutput` and `DefType` declarations.
#[test]
fn check_output_holds_no_table_reference() {
    let src = std::fs::read_to_string(crates_dir().join("ty/src/check.rs")).expect("check.rs");
    for name in ["pub struct CheckOutput", "pub struct DefType"] {
        let start = src.find(name).unwrap_or_else(|| panic!("no `{name}`"));
        let end = start + src[start..].find("\n}").expect("struct end");
        let body = &src[start..end];
        for word in [
            "TyRef",
            "TyTable",
            "BodyTypes",
            "ReadBackTarget",
            "BodyTableIntake",
        ] {
            assert!(!body.contains(word), "`{name}` holds a `{word}`:\n{body}");
        }
    }
}

/// Two defs' `infer` values never share a table: each holds its own, so a
/// memo value never keeps another def's types alive (F5a).
#[test]
fn infer_values_of_two_defs_never_share_a_table() {
    use hir::SkyDb;
    use ty::TyDb;
    let src = "module Main exposing (main)\n\n\
type alias M =\n    { a : Int, b : String }\n\n\n\
f : M -> Int\nf m =\n    m.a\n\n\n\
g : M -> String\ng m =\n    m.b\n\n\n\
main =\n    f { a = 1, b = \"x\" }\n";
    let mut db = skydb::SkyDatabase::with_kernel();
    let file = db.new_source(0, src.to_string());
    let m = db.add_module("Main", file);
    let mut defs: Vec<base::DefId> = db
        .resolve(m)
        .top_defs
        .iter()
        .filter(|td| ["f", "g", "main"].contains(&td.name.as_str()))
        .map(|td| td.def)
        .collect();
    defs.sort();
    defs.dedup();
    assert_eq!(defs.len(), 3);
    let tables: Vec<_> = defs.iter().map(|d| db.body_types_of(m, *d)).collect();
    for (i, a) in tables.iter().enumerate() {
        for b in &tables[i + 1..] {
            assert!(!a.shares_table(b), "two defs' infer values share a table");
        }
    }
}
