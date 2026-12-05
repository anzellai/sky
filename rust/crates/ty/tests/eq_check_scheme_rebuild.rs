//! The `==` scan (E2018, `eq_check.rs`) reads a callee's signature once per
//! def, never once per call.
//!
//! v0.32.6 46ba38ddf read the whole declared type of the callee of every call
//! (`value_sigs().get(d)`, a full rebuild), to skip a parameter whose declared
//! type is already unsafe. On the large Sky.Spa app (a `Model` of N fields
//! passed to helpers from O(N) places) that made `scheme_rebuild` grow
//! faster than the program, and the #350 gate `spa_split_front_end_memory`
//! went red (ratio 3.4, bound 2.3). This test pins the cause directly:
//! adding calls of a helper that takes a 200-field record must not add a
//! rebuild of that record per call.
//!
//! One test in its own binary: the counters are process-wide.

use std::path::PathBuf;
use ty::reject_corpus::load_stdlib;

fn root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    while !dir.join("sky-stdlib").is_dir() {
        assert!(dir.pop(), "no sky-stdlib ancestor");
    }
    dir
}

const FIELDS: usize = 200;

/// A module with a `FIELDS`-field record, a helper that compares two of
/// them, a helper that only reads one, and `calls` functions calling each.
fn program(calls: usize) -> String {
    let mut s = String::from(
        "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\n\ntype alias Model =\n",
    );
    for i in 0..FIELDS {
        let sep = if i == 0 { '{' } else { ',' };
        s.push_str(&format!("    {sep} f{i} : Int\n"));
    }
    s.push_str("    }\n\n\nsame : Model -> Model -> Bool\nsame a b =\n    a == b\n");
    s.push_str("\n\nfirst : Model -> Int\nfirst m =\n    m.f0\n");
    for c in 0..calls {
        s.push_str(&format!(
            "\n\ng{c} : Model -> Int\ng{c} m =\n    if same m m then\n        first m\n\n    else\n        {c}\n"
        ));
    }
    s.push_str("\n\nmain =\n    0\n");
    s
}

fn rebuild_nodes(src: &str, stdlib: &[(String, syntax::Parse)]) -> u64 {
    let mut db = hir::SourceDb::new();
    for (n, parse) in stdlib {
        db.add_module(n, parse.clone());
    }
    let mid = db.add_module("Main", syntax::parse(src, base::FileId(1)));
    let before = ty::counters::snapshot();
    let r = ty::check_modules(&db, &[mid]);
    let d = ty::counters::snapshot().since(&before);
    assert!(
        !r.diagnostics
            .iter()
            .any(|d| d.severity == diagnostics::Severity::Error),
        "{:#?}",
        r.diagnostics
    );
    d.fields()
        .iter()
        .find(|(k, _)| *k == "scheme_rebuild")
        .map(|(_, v)| *v)
        .expect("scheme_rebuild counter")
}

#[test]
fn more_calls_of_a_record_helper_rebuild_no_signature() {
    let stdlib = load_stdlib(&root());
    let one = rebuild_nodes(&program(1), &stdlib);
    let many = rebuild_nodes(&program(41), &stdlib);
    let per_call = (many.saturating_sub(one)) / 40;
    // Each extra function rebuilds its own annotation once (`Model -> Int`,
    // the 200-field record: about 200 nodes). Reading the callee signatures
    // per call adds `same` (two records) and `first` (one): about 800 nodes
    // per function before the fix, about 200 after.
    assert!(
        per_call < 2 * FIELDS as u64,
        "each extra function calling helpers over a {FIELDS}-field record rebuilt \
         {per_call} scheme nodes (1: {one}, 41: {many}): the `==` scan is rebuilding \
         the callee signature per call"
    );
}
