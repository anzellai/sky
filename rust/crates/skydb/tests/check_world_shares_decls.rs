//! The check world shares the declaration core of the declaration world
//! (#350).
//!
//! `check_world_query` clones the `World` shell of `type_world_query` and runs
//! the body passes on it. The salsa memo of `type_world_query` keeps the other
//! `Arc` of the `WorldDecls` core. A body pass that writes a `WorldDecls`
//! field makes `Arc::make_mut` deep-copy that core: on a large app about 1 GB
//! that stays live to the build's peak. The routed page carriers were such a
//! write. This test fails if any body pass writes the core again.

use hir::SkyDb;
use skydb::SkyDatabase;
use std::path::PathBuf;
use ty::TyDb;

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    while !dir.join("sky-stdlib").is_dir() {
        assert!(dir.pop(), "no sky-stdlib ancestor");
    }
    dir
}

const APP: &str = r#"module Main exposing (main, withPages, describe)

import Std.App as App


withPages routes app =
    App.withRoutes routes app


describe n =
    if n > 1 then
        "many"

    else
        "one"


main =
    describe 2
"#;

#[test]
fn check_world_does_not_copy_the_declaration_core() {
    let mut db = SkyDatabase::with_kernel();
    let mut n = 0u32;
    for (name, parsed) in ty::reject_corpus::load_stdlib(&repo_root()) {
        let f = db.new_source(n, parsed.syntax().text().to_string());
        db.add_module(&name, f);
        n += 1;
    }
    let f = db.new_source(n, APP.to_string());
    let main = db.add_module("Main", f);
    assert!(
        !db.resolve(main).bodies.is_empty(),
        "the app module resolved no bodies"
    );

    let decls = db.type_world();
    let check = db.check_world();
    assert!(
        !check.routed_page_carriers.is_empty(),
        "the check world found no routed page carrier, so this test proves nothing"
    );
    assert!(
        check.shares_decls_with(&decls),
        "check_world_query deep-copied the WorldDecls core of type_world_query: \
         a body pass wrote a declaration field (Arc::make_mut detached it)"
    );
}
