//! The emitted Go never depends on how a body table numbers its nodes (#350
//! C3, F9).
//!
//! A one-shot lowering reads every def into one shared table, so a def's
//! references are numbered among every other def's, not among its own: the
//! numbering is deterministic (the defs are read in DefId order) but it is
//! not the per-def numbering of v0.32.4. Emission stays byte-identical only
//! because no emitting code can observe a number:
//!
//! * `TyRef` has no order (`Ord` / `PartialOrd`), so nothing can sort by it;
//! * the lowerer and the code generator never walk a table's nodes in
//!   storage order (`iter_nodes`, `nth_ref`);
//! * a map keyed by `TyRef` in the lowerer is a memo: it is looked up,
//!   never iterated, drained or turned into a list.

use std::path::{Path, PathBuf};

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
fn a_table_reference_has_no_order() {
    let src = std::fs::read_to_string(crates_dir().join("ty/src/tytable.rs")).expect("tytable.rs");
    let at = src
        .find("pub struct TyRef(")
        .expect("the TyRef declaration");
    let derive = src[..at]
        .rfind("#[derive(")
        .map(|d| &src[d..at])
        .expect("TyRef's derive");
    assert!(
        !derive.contains("Ord"),
        "TyRef must not be ordered (#350 C3): {derive}"
    );
    // No hand-written order either.
    for bad in ["Ord for TyRef", "PartialOrd for TyRef"] {
        assert!(!src.contains(bad), "{bad} in tytable.rs");
    }
}

#[test]
fn emission_never_iterates_table_numbers() {
    let root = crates_dir();
    let mut files = Vec::new();
    rust_files(&root.join("lower/src"), &mut files);
    rust_files(&root.join("codegen/src"), &mut files);
    assert!(files.len() > 5, "the scanned sources exist");
    let mut hits = Vec::new();
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        // Maps keyed by a table reference, by the name they are bound to.
        let mut maps: Vec<String> = Vec::new();
        for line in text.lines() {
            let l = line.trim();
            if l.starts_with("//") {
                continue;
            }
            for walk in ["iter_nodes(", "nth_ref("] {
                if l.contains(walk) {
                    hits.push(format!("{}: walks a table: {l}", f.display()));
                }
            }
            if let Some(i) = l.find(": HashMap<").or_else(|| l.find(": &mut HashMap<")) {
                let ty = &l[i..];
                let key = ty.split(',').next().unwrap_or("");
                if key.contains("TyRef") {
                    let name = l[..i]
                        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                        .rfind(|w| !w.is_empty())
                        .unwrap_or("")
                        .to_string();
                    if !name.is_empty() {
                        maps.push(name);
                    }
                }
            }
        }
        assert!(
            !f.ends_with("goty.rs") || !maps.is_empty(),
            "the goty memo maps were found in {}",
            f.display()
        );
        for name in &maps {
            for pat in [
                format!("{name}.iter("),
                format!("{name}.iter_mut("),
                format!("{name}.keys("),
                format!("{name}.values("),
                format!("{name}.drain("),
                format!("{name}.into_iter("),
                format!("in &{name}"),
                format!("in {name}"),
                format!("in &mut {name}"),
            ] {
                for (i, line) in text.lines().enumerate() {
                    let code = line.trim_start();
                    if code.starts_with("//") {
                        continue;
                    }
                    // The name itself, not a longer identifier it starts.
                    let found = code.match_indices(pat.as_str()).any(|(at, _)| {
                        let next = code[at + pat.len()..].chars().next();
                        let whole = pat.ends_with('(')
                            || !next.is_some_and(|c| c.is_alphanumeric() || c == '_');
                        let is_loop = !pat.starts_with("in ") || code.contains("for ");
                        whole && is_loop
                    });
                    if found {
                        hits.push(format!(
                            "{}:{}: iterates the TyRef-keyed map `{name}`: {}",
                            f.display(),
                            i + 1,
                            line.trim()
                        ));
                    }
                }
            }
        }
    }
    assert!(
        hits.is_empty(),
        "emission must not depend on table numbering (#350 C3):\n{}",
        hits.join("\n")
    );
}
