//! The exhaustiveness check reads constructor arities from the stored
//! schemes in place; it never rebuilds an owned scheme per `case`.
//!
//! v0.33.0 P2 built each union's member list with `get_scheme`, which
//! rebuilds the whole owned type of every member, once per `case` on the
//! union. On the large Sky.Spa app (a `Msg` of N members matched by O(N)
//! `case`s) that made `scheme_rebuild` grow faster than the program, and the
//! #350 gate `spa_split_front_end_memory` went red (frontend ratio 2.38,
//! bound 2.3). This test pins the cause directly: adding `case`s over a
//! 200-member union must not add scheme-rebuild work per member.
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

const MEMBERS: usize = 200;

/// A module with a `MEMBERS`-member union and `cases` functions that each
/// `case` on it.
fn program(cases: usize) -> String {
    let mut s = String::from(
        "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\n\ntype Msg\n",
    );
    for i in 0..MEMBERS {
        let sep = if i == 0 { '=' } else { '|' };
        s.push_str(&format!("    {sep} M{i} Int String\n"));
    }
    for c in 0..cases {
        s.push_str(&format!(
            "\n\nf{c} : Msg -> Int\nf{c} msg =\n    case msg of\n        M0 n _ ->\n            n\n\n        _ ->\n            {c}\n"
        ));
    }
    s.push_str("\n\nmain =\n    f0 (M1 1 \"x\")\n");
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
fn more_cases_over_a_union_rebuild_no_member_schemes() {
    let stdlib = load_stdlib(&root());
    let one = rebuild_nodes(&program(1), &stdlib);
    let many = rebuild_nodes(&program(41), &stdlib);
    let per_case = (many.saturating_sub(one)) / 40;
    // Each extra function rebuilds its own small annotation; a rebuild of the
    // 200 member schemes (`Int -> String -> Msg`, 5 nodes each) would cost
    // about 1000 nodes per `case`.
    assert!(
        per_case < MEMBERS as u64,
        "each extra `case` on a {MEMBERS}-member union rebuilt {per_case} scheme nodes \
         (1 case: {one}, 41 cases: {many}): the exhaustiveness check is rebuilding \
         the member schemes"
    );
}
