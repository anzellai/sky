//! The census counters of #350 (v0.32.5 P0) count what they say they count.
//!
//! Each counter is pinned on a tiny program whose count is known by hand, in
//! payload units (1 + the number of children per node, so `Int -> Int` is
//! `Fun` 3 + `Int` 1 + `Int` 1 = 5):
//!
//! * `decl_nodes`: one annotation `f : { censusA : Int } -> Int` adds exactly
//!   5 to the declaration store (the record 2, the arrow 3; `Int` is already
//!   stored), a second annotation of the same type adds nothing (the store
//!   shares it, #350 cause 3), and the counter adds what the store holds;
//! * `body_table_nodes`: the counter adds exactly the payload of the def's
//!   body table, and `k = 1` stores the one node `Int` (1);
//! * `sig_materialised_nodes`: lowering `twice : number -> number` used at
//!   `Int` builds `__sky_numeric -> __sky_numeric` from the world signature (5);
//! * `infer_runs` / `infer_max_per_def`: one demand of a def's body types
//!   infers it once, a second demand reads the memo;
//! * `uf_peak_slots`: one def's inference stores every slot in one store, so
//!   the peak equals the slots stored;
//! * `scheme_rebuild` / `body_rebuild` (#350 C2, split from `owned_rebuild`):
//!   reading `f`'s scheme `{ censusA : Int } -> Int` as an owned type
//!   rebuilds its 4 tree nodes from the scheme store and none from a body
//!   table, and reading `k`'s result `Int` rebuilds 1 node from its body
//!   table and none from the scheme store.
//!
//! The counters are process-wide: everything runs in one `#[test]`.

use hir::SkyDb;
use lower::LowerConfig;
use skydb::{go_program, BuildConfig, SkyDatabase};
use ty::counters::{self, snapshot};
use ty::TyDb;

const ANNOTATED: &str = "module Main exposing (main)\n\n\
f : { censusA : Int } -> Int\nf x =\n    x.censusA\n\n\n\
k =\n    1\n\n\n\
main =\n    f { censusA = k }\n";

const TWICE_ANNOTATED: &str = "module Main exposing (main)\n\n\
f : { censusA : Int } -> Int\nf x =\n    x.censusA\n\n\n\
g : { censusA : Int } -> Int\ng x =\n    x.censusA\n\n\n\
k =\n    1\n\n\n\
main =\n    g { censusA = f { censusA = k } }\n";

const UNANNOTATED: &str = "module Main exposing (main)\n\n\
f x =\n    x.censusA\n\n\n\
k =\n    1\n\n\n\
main =\n    f { censusA = k }\n";

const NUMERIC: &str = "module Main exposing (main)\n\n\
twice : number -> number\ntwice x =\n    x + x\n\n\n\
main =\n    twice 2\n";

fn db_of(src: &str) -> (SkyDatabase, base::ModuleId) {
    let mut db = SkyDatabase::with_kernel();
    let f = db.new_source(0, src.to_string());
    let main = db.add_module("Main", f);
    (db, main)
}

fn def_named(db: &SkyDatabase, m: base::ModuleId, name: &str) -> base::DefId {
    db.resolve(m)
        .top_defs
        .iter()
        .find(|td| td.name.as_str() == name)
        .unwrap_or_else(|| panic!("no top-level def `{name}`"))
        .def
}

#[test]
fn census_counters_count_known_programs() {
    // ---- decl_nodes ----
    let (a, a_main) = db_of(ANNOTATED);
    let s0 = snapshot();
    let wa = a.type_world();
    let added = snapshot().since(&s0).decl_nodes;
    assert_eq!(
        added,
        wa.payload_units(),
        "decl_nodes adds what the built declaration core holds"
    );
    let (b, _) = db_of(UNANNOTATED);
    let wb = b.type_world();
    assert_eq!(
        wa.payload_units() - wb.payload_units(),
        5,
        "the one annotation `f : {{ censusA : Int }} -> Int` adds 5 payload units"
    );
    let (c, _) = db_of(TWICE_ANNOTATED);
    let wc = c.type_world();
    assert_eq!(
        wc.payload_units(),
        wa.payload_units(),
        "a second annotation of the same type shares every node"
    );

    // ---- scheme_rebuild ----
    let f = def_named(&a, a_main, "f");
    let s0 = snapshot();
    let scheme = wa.value_sigs().get_scheme(&f).expect("f's scheme");
    let d = snapshot().since(&s0);
    assert_eq!(scheme.ty.render(), "{ censusA : Int } -> Int");
    assert_eq!(
        d.scheme_rebuild_nodes, 4,
        "`{{ censusA : Int }} -> Int` is 4 tree nodes of the scheme store"
    );
    assert_eq!(d.body_rebuild_nodes, 0, "no body table read");

    // ---- body_table_nodes, infer_runs, infer_max_per_def, uf_peak_slots ----
    let (db, m) = db_of(ANNOTATED);
    let _ = db.type_world();
    let k = def_named(&db, m, "k");
    counters::track_infer_per_def(true);
    counters::reset_peaks();
    let s0 = snapshot();
    let types = db.body_types_of(m, k);
    let d = snapshot().since(&s0);
    assert_eq!(d.infer_runs, 1, "one demand infers the def once");
    assert_eq!(d.infer_max_per_def, 1);
    assert_eq!(
        d.body_table_nodes,
        types.table().payload_units(),
        "body_table_nodes adds the payload of the def's table"
    );
    assert_eq!(d.body_table_nodes, 1, "`k = 1` stores the one node `Int`");
    assert!(d.uf_stored_slots > 0, "the inference stored slots");
    assert_eq!(
        d.uf_peak_slots, d.uf_stored_slots,
        "one def's inference keeps every slot it stores in one store"
    );
    let s1 = snapshot();
    let _ = db.body_types_of(m, k);
    let d = snapshot().since(&s1);
    assert_eq!(d.infer_runs, 0, "a second demand reads the memo");
    assert_eq!(d.infer_max_per_def, 1);
    // ---- body_rebuild ----
    let s2 = snapshot();
    assert_eq!(
        types.result().map(|t| format!("{t:?}")),
        Some("App(Name(\"Int\"), [])".into())
    );
    let d = snapshot().since(&s2);
    assert_eq!(
        d.body_rebuild_nodes, 1,
        "`k`'s result `Int` is 1 node of its table"
    );
    assert_eq!(d.scheme_rebuild_nodes, 0, "no scheme read");
    counters::reset_peaks();
    assert_eq!(snapshot().uf_peak_slots, 0, "reset_peaks clears the peak");
    assert_eq!(snapshot().infer_max_per_def, 0, "and the per-def tally");
    counters::track_infer_per_def(false);

    // ---- sig_materialised_nodes ----
    let (db, m) = db_of(NUMERIC);
    let s0 = snapshot();
    let prog = go_program(&db, m, BuildConfig::new(&db, LowerConfig::default()));
    assert!(prog.entry_ok, "the numeric fixture lowers");
    let d = snapshot().since(&s0);
    assert_eq!(
        d.sig_materialised_nodes, 5,
        "lowering builds `__sky_numeric -> __sky_numeric` (5) from `twice`'s signature"
    );
}
