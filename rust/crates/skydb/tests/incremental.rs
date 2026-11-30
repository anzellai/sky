//! Incremental-correctness harness (doc 11 §L2, doc 12 §M1 risk #M1) — the
//! salsa **invalidation** unit tests doc 11 flags as still-missing (until now
//! incrementality was only exercised cold, through the LSP suite over the eager
//! `SourceDb`; a stale-memo / over-or-under-invalidation bug would pass every
//! one of the 8 from-scratch gates while being wrong after an edit).
//!
//! Each test:
//!
//! 1. assembles a small multi-module `SkyDatabase` from in-memory sources,
//! 2. runs a tracked query (`resolve` — which pulls `parse` + `module_exports`),
//! 3. edits ONE file's `SourceFile` text input (`set_text`),
//! 4. re-runs and asserts BOTH (a) + (b) below.
//!
//! (a) The RIGHT set of queries recompute — captured from salsa's
//! `EventKind::WillExecute` stream via the db's event sink, asserting an
//! unrelated module did NOT re-execute while the affected one DID.
//!
//! (b) The incremental result is CORRECT — byte-equal to a fresh from-scratch
//! computation, compared through a `DefId`-independent projection (raw `DefId`
//! values are interning-order-dependent across databases, so they are rendered
//! through `def_loc`).
//!
//! Extension seam: add a scenario by calling `Fixture::build`, editing a file,
//! then `assert_recompute` + `assert_matches_fresh`. New tracked queries become
//! verifiable for invalidation by asserting on their `WillExecute` name here.

use base::{DefId, ModuleId};
use hir::{ResolveResult, SkyDb};
use lower::LowerConfig;
use salsa::Setter;
use skydb::{go_program, BuildConfig, SkyDatabase, SourceFile};
use std::sync::{Arc, Mutex};
use ty::TyDb;

// ---- fixtures -------------------------------------------------------------

const LIB_V1: &str = "module Lib exposing (greeting)\n\ngreeting = \"hi\"\n";
// V2 adds an EXPORT (`shout`) — an exports change a dependent must observe.
const LIB_V2: &str =
    "module Lib exposing (greeting, shout)\n\ngreeting = \"hi\"\n\nshout = \"HI\"\n";
const APP: &str =
    "module App exposing (main)\n\nimport Lib exposing (greeting)\n\nmain = greeting\n";
// Other is an unrelated sibling — imports nothing from Lib/App.
const OTHER_V1: &str = "module Other exposing (x)\n\nx = 1\n";
const OTHER_V2: &str = "module Other exposing (x, y)\n\nx = 1\n\ny = 2\n";

struct Fixture {
    db: SkyDatabase,
    log: Arc<Mutex<Vec<String>>>,
    lib: SourceFile,
    /// Held for extension (a future scenario editing `App` directly); the current
    /// scenarios edit `lib`/`other`.
    #[allow(dead_code)]
    app: SourceFile,
    other: SourceFile,
    lib_id: base::ModuleId,
    app_id: base::ModuleId,
    other_id: base::ModuleId,
}

impl Fixture {
    /// Assemble `Lib` (0), `App` (1, imports Lib), `Other` (2, unrelated) into a
    /// salsa db whose every event `kind` is mirrored into `log`.
    fn build(lib: &str, app: &str, other: &str) -> Self {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut db = SkyDatabase::with_kernel_events(log.clone());
        let lib_f = db.new_source(0, lib.to_string());
        let lib_id = db.add_module("Lib", lib_f);
        let app_f = db.new_source(1, app.to_string());
        let app_id = db.add_module("App", app_f);
        let other_f = db.new_source(2, other.to_string());
        let other_id = db.add_module("Other", other_f);
        Fixture {
            db,
            log,
            lib: lib_f,
            app: app_f,
            other: other_f,
            lib_id,
            app_id,
            other_id,
        }
    }

    fn clear_log(&self) {
        self.log.lock().unwrap().clear();
    }

    fn take_log(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }
}

/// A `WillExecute` line naming `query` appeared — i.e. `query` re-ran.
fn executed(logs: &[String], query: &str) -> bool {
    logs.iter()
        .any(|l| l.starts_with("WillExecute") && l.contains(query))
}

/// A `DidValidateMemoizedValue` line naming `query` appeared — i.e. `query`
/// was served from memo without re-executing.
fn validated(logs: &[String], query: &str) -> bool {
    logs.iter()
        .any(|l| l.starts_with("DidValidateMemoizedValue") && l.contains(query))
}

// ---- DefId-independent projection (correctness comparison) ----------------

fn loc_str(db: &SkyDatabase, def: DefId) -> String {
    match db.def_loc(def) {
        Some(l) => format!("m{}:{}:{:?}", l.module.index(), l.name.as_str(), l.kind),
        None => format!("?{}", def.0),
    }
}

/// Replace every `DefId(N)` token in `s` with `DefId[m<mod>:<name>:<kind>]` so
/// the rendering is stable across databases (raw `DefId` ints depend on
/// interning order, which differs incremental-vs-fresh; the content key does not).
fn norm_def_ids(db: &SkyDatabase, s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(pos) = rest.find("DefId(") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + "DefId(".len()..];
        let end = after
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(after.len());
        if let Ok(n) = after[..end].parse::<u32>() {
            out.push_str(&format!("DefId[{}]", loc_str(db, DefId(n))));
            rest = &after[end..];
            rest = rest.strip_prefix(')').unwrap_or(rest);
        } else {
            out.push_str("DefId(");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// A deterministic, `DefId`-independent rendering of a `ResolveResult`. Avoids
/// blanket `{:#?}` because the `qualifiers` field is a `HashMap` (nondeterministic
/// Debug order); every other field is rendered in its stable (Vec / IndexMap /
/// arena) order.
fn project(db: &SkyDatabase, rr: &ResolveResult) -> String {
    let mut s = String::new();
    for d in &rr.diagnostics {
        s += &format!("diag {} {}\n", d.code.0, d.message);
    }
    for td in &rr.top_defs {
        s += &format!("topdef {} = {}\n", td.name.as_str(), loc_str(db, td.def));
    }
    for ca in &rr.class_a {
        s += &format!(
            "classA {:?} {} {:?} {}\n",
            ca.qualifier, ca.name, ca.kind, ca.reason
        );
    }
    for cb in &rr.class_b {
        s += &format!(
            "classB {} {:?} {} {:?}\n",
            cb.package, cb.qualifier, cb.name, cb.kind
        );
    }
    // qualifiers: HashMap → render SORTED for determinism.
    let mut quals: Vec<_> = rr.qualifiers.iter().collect();
    quals.sort_by(|a, b| a.0.cmp(b.0));
    for (k, v) in quals {
        s += &format!("qual {k} -> {v:?}\n");
    }
    // bodies: IndexMap (insertion order); each body's arenas in alloc order.
    for (def, body) in &rr.bodies {
        s += &format!("body {} params={}\n", loc_str(db, *def), body.params.len());
        for (i, (_, e)) in body.exprs.iter().enumerate() {
            s += &format!("  e{i} {}\n", norm_def_ids(db, &format!("{e:?}")));
        }
        for (i, (_, p)) in body.pats.iter().enumerate() {
            s += &format!("  p{i} {}\n", norm_def_ids(db, &format!("{p:?}")));
        }
        for (i, (_, t)) in body.types.iter().enumerate() {
            s += &format!("  t{i} {}\n", norm_def_ids(db, &format!("{t:?}")));
        }
        s += &format!("  root={:?} anno={:?}\n", body.root, body.anno);
    }
    s
}

// ---- tests ----------------------------------------------------------------

/// (2a) An edit to an UNRELATED sibling module must NOT recompute a module that
/// doesn't depend on it, and the edited module's own resolution must recompute —
/// and both results must still be byte-correct vs a from-scratch build.
#[test]
fn unrelated_sibling_edit_does_not_recompute_dependent() {
    let mut fx = Fixture::build(LIB_V1, APP, OTHER_V1);
    // Cold-run all three so every memo is populated.
    let _ = fx.db.resolve(fx.app_id);
    let _ = fx.db.resolve(fx.other_id);
    let _ = fx.db.resolve(fx.lib_id);

    // Edit `Other` (App imports only Lib, so App is independent of Other).
    fx.other.set_text(&mut fx.db).to(OTHER_V2.to_string());

    // Window 1: demand App — must be served entirely from memo.
    fx.clear_log();
    let app_res = fx.db.resolve(fx.app_id);
    let l1 = fx.take_log();
    assert!(
        !executed(&l1, "resolve_query"),
        "App.resolve MUST NOT recompute after an unrelated Other edit; log={l1:?}"
    );
    assert!(
        !executed(&l1, "parse") && !executed(&l1, "module_exports"),
        "no parse/module_exports recompute reachable from App; log={l1:?}"
    );
    assert!(
        validated(&l1, "resolve_query"),
        "App.resolve MUST validate from memo (proves it was checked, not skipped); log={l1:?}"
    );

    // Window 2: demand Other — its own parse + resolve MUST recompute.
    fx.clear_log();
    let other_res = fx.db.resolve(fx.other_id);
    let l2 = fx.take_log();
    assert!(
        executed(&l2, "resolve_query"),
        "Other.resolve MUST recompute after its own edit; log={l2:?}"
    );
    assert!(
        executed(&l2, "parse"),
        "Other.parse MUST recompute after its own edit; log={l2:?}"
    );

    // Correctness: incremental == fresh-from-scratch on the FINAL sources.
    let fresh = Fixture::build(LIB_V1, APP, OTHER_V2);
    assert_eq!(
        project(&fx.db, &app_res),
        project(&fresh.db, &fresh.db.resolve(fresh.app_id)),
        "incremental App.resolve diverged from a fresh build"
    );
    assert_eq!(
        project(&fx.db, &other_res),
        project(&fresh.db, &fresh.db.resolve(fresh.other_id)),
        "incremental Other.resolve diverged from a fresh build"
    );
}

/// (2b) An edit that changes an EXPORT consumed by a dependent module MUST
/// recompute that dependent (through the `module_exports` → `resolve` edge),
/// while a module that does NOT import the edited one stays memoised — and both
/// results remain byte-correct vs a from-scratch build.
#[test]
fn export_change_recomputes_dependent_only() {
    let mut fx = Fixture::build(LIB_V1, APP, OTHER_V1);
    let _ = fx.db.resolve(fx.app_id);
    let _ = fx.db.resolve(fx.other_id);

    // Edit `Lib`'s exports; App imports Lib.
    fx.lib.set_text(&mut fx.db).to(LIB_V2.to_string());

    // App depends on Lib's exports → App.resolve + Lib.parse + Lib.module_exports
    // MUST all recompute.
    fx.clear_log();
    let app_res = fx.db.resolve(fx.app_id);
    let la = fx.take_log();
    assert!(
        executed(&la, "resolve_query"),
        "App.resolve MUST recompute after Lib's exports change; log={la:?}"
    );
    assert!(
        executed(&la, "module_exports"),
        "Lib.module_exports MUST recompute; log={la:?}"
    );
    assert!(
        executed(&la, "parse"),
        "Lib.parse MUST recompute; log={la:?}"
    );

    // Other imports nothing from Lib → must stay memoised.
    fx.clear_log();
    let other_res = fx.db.resolve(fx.other_id);
    let lo = fx.take_log();
    assert!(
        !executed(&lo, "resolve_query"),
        "Other.resolve MUST NOT recompute on a Lib edit; log={lo:?}"
    );

    // Correctness: incremental == fresh-from-scratch on the FINAL sources.
    let fresh = Fixture::build(LIB_V2, APP, OTHER_V1);
    assert_eq!(
        project(&fx.db, &app_res),
        project(&fresh.db, &fresh.db.resolve(fresh.app_id)),
        "incremental App.resolve diverged from a fresh build after export change"
    );
    assert_eq!(
        project(&fx.db, &other_res),
        project(&fresh.db, &fresh.db.resolve(fresh.other_id)),
        "incremental Other.resolve diverged from a fresh build"
    );
}

/// Determinism guard: two projections of the same resolution on the same
/// revision are byte-identical (memoised value is stable), and re-demanding does
/// not re-execute.
#[test]
fn same_revision_resolution_is_stable() {
    let fx = Fixture::build(LIB_V1, APP, OTHER_V1);
    let first = project(&fx.db, &fx.db.resolve(fx.app_id));
    fx.clear_log();
    let second = project(&fx.db, &fx.db.resolve(fx.app_id));
    let logs = fx.take_log();
    assert_eq!(
        first, second,
        "same-revision resolution must be byte-stable"
    );
    assert!(
        !executed(&logs, "resolve_query"),
        "re-demanding App.resolve in the same revision must hit the memo; log={logs:?}"
    );
}

// ---- Stage D-2: `type_world` + `infer(DefId)` invalidation ----------------
//
// These extend the harness to the two tracked queries Stage D-2 introduced:
// `type_world_query` (the world, assembled once + backdated) and `infer_query`
// (per-def type table). The seams are demanded through the forbid-clean `TyDb`
// trait (`db.type_world()` / `db.body_types_of(def)`), which route to the
// queries — so the salsa events (`WillExecute` / `DidValidateMemoizedValue`) name
// them exactly as the resolve-stage assertions above name `resolve_query`.

/// A body-only edit: `x = 1` → `x = "changed"` (exports unchanged, so `App` is
/// unaffected; only the inferred TYPE of `x` moves number→String).
const OTHER_BODY_EDIT: &str = "module Other exposing (x)\n\nx = \"changed\"\n";

/// The `DefId` of a named top-level def in a module (via its resolution).
fn def_of(db: &SkyDatabase, m: ModuleId, name: &str) -> DefId {
    let rr = db.resolve(m);
    rr.top_defs
        .iter()
        .find(|td| td.name.as_str() == name)
        .unwrap_or_else(|| panic!("no top-level def `{name}` in module {}", m.index()))
        .def
}

/// A deterministic, DB-independent rendering of a `BodyTypes` — sorted so the
/// `HashMap` iteration order can't perturb the bytes. `Ty` and the arena
/// `ExprId`/`LocalId` keys carry no raw `DefId`, so no normalisation is needed:
/// the projection is directly comparable incremental-vs-fresh.
fn project_bt(bt: &ty::BodyTypes) -> String {
    let mut s = format!("result {:?}\n", bt.result());
    let mut es: Vec<(String, String)> = bt
        .exprs()
        .map(|(k, v)| (format!("{k:?}"), format!("{v:?}")))
        .collect();
    es.sort();
    for (k, v) in es {
        s += &format!("expr {k} = {v}\n");
    }
    let mut ls: Vec<(String, String)> = bt
        .locals()
        .map(|(k, v)| (format!("{k:?}"), format!("{v:?}")))
        .collect();
    ls.sort();
    for (k, v) in ls {
        s += &format!("local {k} = {v}\n");
    }
    s
}

#[test]
fn declared_value_schemes_share_between_worlds_and_remain_revision_isolated() {
    const ANNOTATED: &str = "module App exposing (main)\n\nmain : String\nmain = \"initial\"\n";
    const BODY_EDIT: &str = "module App exposing (main)\n\nmain : String\nmain = \"changed\"\n";
    const ANNOTATION_EDIT: &str = "module App exposing (main)\n\nmain : Int\nmain = 7\n";
    let mut fx = Fixture::build(LIB_V1, ANNOTATED, OTHER_V1);
    let main = def_of(&fx.db, fx.app_id, "main");
    let other = def_of(&fx.db, fx.other_id, "x");
    let declarations = fx.db.type_world();
    let checked = fx.db.check_world();
    let original = declarations.value_sigs().get_scheme(&main).unwrap();
    // The check world shares the declaration core (and its scheme store),
    // and its value scheme is the same value.
    assert!(
        checked.shares_decls_with(&declarations),
        "declaration and check worlds must share their explicit value schemes"
    );
    assert_eq!(
        declarations.value_sigs().get(&main),
        checked.value_sigs().get(&main)
    );
    assert!(*checked == ty::World::build(&fx.db));
    let before = fx.db.body_types_of(fx.other_id, other);

    fx.app.set_text(&mut fx.db).to(BODY_EDIT.into());
    fx.clear_log();
    let body_declarations = fx.db.type_world();
    let after = fx.db.body_types_of(fx.other_id, other);
    assert!(*declarations == *body_declarations);
    assert!(std::ptr::eq(before.as_ref(), after.as_ref()));
    assert!(!executed(&fx.take_log(), "infer_query"));
    assert!(*fx.db.check_world() == ty::World::build(&fx.db));

    fx.app.set_text(&mut fx.db).to(ANNOTATION_EDIT.into());
    let edited_main = def_of(&fx.db, fx.app_id, "main");
    assert_eq!(main, edited_main);
    let edited_declarations = fx.db.type_world();
    let edited_checked = fx.db.check_world();
    let is_original = |w: &ty::World, d| {
        w.value_sigs()
            .get(&d)
            .is_some_and(|s| s.eq_scheme(&original))
    };
    assert!(!is_original(&edited_declarations, edited_main));
    assert!(is_original(&declarations, main));
    assert!(is_original(&checked, main));
    assert!(edited_checked.shares_decls_with(&edited_declarations));
    assert_eq!(
        edited_declarations.value_sigs().get(&edited_main),
        edited_checked.value_sigs().get(&edited_main)
    );
    assert!(*edited_checked == ty::World::build(&fx.db));

    // The shared-world extension API must detach before changing an annotation.
    let mut fork = declarations.as_ref().clone();
    fork.extend_decls(&fx.db, true);
    assert!(
        fork.value_sigs().get(&edited_main) == edited_declarations.value_sigs().get(&edited_main)
    );
    assert!(is_original(&declarations, main));
    assert!(is_original(&checked, main));
    // The fork re-ran the declaration passes over a canonical core: it is
    // canonical again and equal, as a value, to the freshly built world.
    assert!(*fork.as_decls() == *edited_declarations.as_decls());
}

#[test]
fn declaration_core_shares_across_body_passes_and_detaches_on_declaration_mutation() {
    let fx = Fixture::build(
        LIB_V1,
        "module App exposing (main)\n\nmain : String\nmain = \"initial\"\n",
        OTHER_V1,
    );
    let main = def_of(&fx.db, fx.app_id, "main");
    let declarations = fx.db.type_world();
    let checked = fx.db.check_world();
    let same_core = |a: &ty::World, b: &ty::World| {
        std::ptr::eq(std::ops::Deref::deref(a), std::ops::Deref::deref(b))
    };
    assert!(same_core(&declarations, &checked));
    let original = declarations.value_sigs().get_scheme(&main).unwrap();
    let mut body = declarations.as_ref().clone();
    body.extend_bodies(&fx.db);
    assert!(
        same_core(&declarations, &body),
        "body passes detached declarations"
    );
    assert!(body == *checked);

    let mut fork = declarations.as_ref().clone();
    fork.insert_check_sigs_for_test(main, &original);
    assert!(same_core(&declarations, &fork));
    assert!(!declarations.app_check_sigs().contains_key(&main));
    assert!(!declarations.bound_check_sigs().contains_key(&main));
    // Only a declaration pass can write the core: `World` has no `DerefMut`
    // (#350). Such a pass detaches the fork and leaves the memo's core alone.
    fork.extend_decls(&fx.db, true);
    assert!(!same_core(&declarations, &fork));
    let is_original = |w: &ty::World| {
        w.value_sigs()
            .get(&main)
            .is_some_and(|s| s.eq_scheme(&original))
    };
    assert!(is_original(&declarations));
    assert!(is_original(&checked));
}

#[test]
fn infer_tables_share_memoized_owner_and_survive_revision() {
    let mut fx = Fixture::build(LIB_V1, APP, OTHER_V1);
    let def = def_of(&fx.db, fx.other_id, "x");
    let first = fx.db.body_types_of(fx.other_id, def);
    let again = fx.db.body_types_of(fx.other_id, def);
    assert!(
        std::ptr::eq(first.as_ref(), again.as_ref()),
        "inference consumers must share the memo's table and owned signature"
    );
    let original = project_bt(&first);
    let original_signature = first.signature();
    assert!(original_signature.is_some());
    assert!(std::ptr::eq(
        first.as_ref(),
        skydb::infer_query(&fx.db, def, fx.other_id, fx.other).as_ref()
    ));
    let resolved = fx.db.resolve(fx.other_id);
    // The tooling copy shares the memo's table (a clone is an `Arc` bump)
    // and reads the same values; nothing can change it in place.
    let tooling_copy = ty::Typer::new(&fx.db).body_types(fx.other_id, def, &resolved.bodies[&def]);
    assert!(std::ptr::eq(tooling_copy.table(), first.table()));
    assert_eq!(project_bt(&tooling_copy), original);
    drop(tooling_copy);
    assert_eq!(
        project_bt(&first),
        original,
        "dropping the copy changed the memo"
    );
    assert_eq!(first.signature(), original_signature);

    fx.other.set_text(&mut fx.db).to(OTHER_BODY_EDIT.into());
    let edited_def = def_of(&fx.db, fx.other_id, "x");
    let edited = fx.db.body_types_of(fx.other_id, edited_def);
    assert_ne!(project_bt(&edited), original);
    assert_eq!(project_bt(&first), original, "retained old owner changed");
    assert_eq!(first.signature(), original_signature);
    let fresh = Fixture::build(LIB_V1, APP, OTHER_BODY_EDIT);
    let fresh_types = fresh
        .db
        .body_types_of(fresh.other_id, def_of(&fresh.db, fresh.other_id, "x"));
    assert_eq!(project_bt(&edited), project_bt(&fresh_types));
    assert_eq!(edited.signature(), fresh_types.signature());
}

/// (D-2 a) The world is assembled **once and reused**: re-demanding `type_world`
/// in the same revision hits the memo (no `WillExecute`), and its value — plus
/// each def's `infer` table — is byte-stable on repeated demand (per-def memo).
#[test]
fn type_world_and_infer_are_memoised_within_a_revision() {
    let fx = Fixture::build(LIB_V1, APP, OTHER_V1);
    let main_def = def_of(&fx.db, fx.app_id, "main");

    // First demand populates both memos.
    let w1 = fx.db.type_world();
    let bt1 = project_bt(&fx.db.body_types_of(fx.app_id, main_def));

    // Second demand in the SAME revision must be served from memo, byte-stable.
    fx.clear_log();
    let w2 = fx.db.type_world();
    let bt2 = project_bt(&fx.db.body_types_of(fx.app_id, main_def));
    let logs = fx.take_log();

    assert!(
        *w1 == *w2,
        "type_world must be value-stable within a revision"
    );
    // Shared, not copied: both demands hand out the memo's own world. A deep
    // copy per call cost a whole world per split field check and per hover.
    assert!(
        std::ptr::eq(&*w1, &*w2),
        "type_world must share the memoised world, not copy it"
    );
    let (c1, c2) = (fx.db.check_world(), fx.db.check_world());
    assert!(
        std::ptr::eq(&*c1, &*c2),
        "check_world must share the memoised world, not copy it"
    );
    assert_eq!(
        bt1, bt2,
        "infer(App.main) must be byte-stable within a revision"
    );
    assert!(
        !executed(&logs, "type_world_query"),
        "re-demanding type_world in the same revision must hit the memo; log={logs:?}"
    );
    assert!(
        !executed(&logs, "infer_query"),
        "re-demanding infer(App.main) in the same revision must hit the memo; log={logs:?}"
    );
}

/// (D-2 b) The headline incremental property. A **body-only** edit to `Other`
/// recomputes `infer(Other.x)` (its own body changed) but NOT `infer(App.main)`
/// in an unrelated module — because `type_world` **backdates** (a body edit
/// touches no annotation/union/alias, so `World::build` re-executes to a
/// value-equal world) and `App`'s own `resolve` is untouched. Asserts BOTH the
/// recompute-set (by query name) AND correctness (byte-equal a fresh build).
///
/// GATED (live, not `#[ignore]`d). This property regressed once — `World::build`'s
/// per-def inference passes (`app_check_sigs` F1c + the D1/D2 check-only channels)
/// read app defs' BODIES, so a body edit no longer re-executed `World::build` to a
/// *value-equal* world, `type_world` failed to backdate, and `App.main`'s `infer`
/// recomputed (an incremental-PERFORMANCE regression, results stayed byte-equal).
/// Closed by the salsa-granularity refinement (`type_world` now builds only the
/// body-INDEPENDENT `World::build_decls`; the body-derived channels moved to
/// `check_world` + a per-def `record_result_sig` query — see
/// `skydb::type_world_query`). This test asserts BOTH the recompute-set (by query
/// name, via the salsa event stream) AND byte-correctness, so a future change that
/// re-couples `type_world` to app bodies fails HERE.
#[test]
fn body_edit_recomputes_only_that_defs_infer() {
    let mut fx = Fixture::build(LIB_V1, APP, OTHER_V1);
    let main_def = def_of(&fx.db, fx.app_id, "main");
    let x_def = def_of(&fx.db, fx.other_id, "x");

    // Cold: populate every memo (world + both defs' infer tables).
    let _ = fx.db.type_world();
    let _ = fx.db.body_types_of(fx.app_id, main_def);
    let _ = fx.db.body_types_of(fx.other_id, x_def);

    // Edit ONLY Other's body.
    fx.other
        .set_text(&mut fx.db)
        .to(OTHER_BODY_EDIT.to_string());

    // Window 1: demand the UNRELATED def. `type_world` re-executes (its `parse`
    // dep changed) but BACKDATES; App's resolve is untouched → infer(App.main)
    // validates from memo without re-executing.
    fx.clear_log();
    let main_bt = project_bt(&fx.db.body_types_of(fx.app_id, main_def));
    let l1 = fx.take_log();
    assert!(
        executed(&l1, "type_world_query"),
        "type_world must re-execute (its parse dep changed) to be checked for backdate; log={l1:?}"
    );
    assert!(
        !executed(&l1, "infer_query"),
        "infer(App.main) MUST NOT recompute after an unrelated body edit (type_world backdated); log={l1:?}"
    );
    assert!(
        validated(&l1, "infer_query"),
        "infer(App.main) MUST validate from memo (checked, not skipped); log={l1:?}"
    );

    // Window 2: demand the EDITED def. Its own `resolve` changed → re-executes.
    fx.clear_log();
    let x_bt = project_bt(&fx.db.body_types_of(fx.other_id, x_def));
    let l2 = fx.take_log();
    assert!(
        executed(&l2, "infer_query"),
        "infer(Other.x) MUST recompute after its own body edit; log={l2:?}"
    );

    // Correctness: incremental == fresh-from-scratch on the FINAL sources.
    let fresh = Fixture::build(LIB_V1, APP, OTHER_BODY_EDIT);
    let fresh_main = def_of(&fresh.db, fresh.app_id, "main");
    let fresh_x = def_of(&fresh.db, fresh.other_id, "x");
    assert_eq!(
        main_bt,
        project_bt(&fresh.db.body_types_of(fresh.app_id, fresh_main)),
        "incremental infer(App.main) diverged from a fresh build"
    );
    assert_eq!(
        x_bt,
        project_bt(&fresh.db.body_types_of(fresh.other_id, fresh_x)),
        "incremental infer(Other.x) diverged from a fresh build after body edit"
    );
}

// Two annotated decls over a record alias, and the same decls in another
// order: the declarations are equal as values, only their order moved.
const OTHER_DECLS: &str = "module Other exposing (x, y)\n\ntype alias R =\n    { a : Int, b : String }\n\nx : R -> Int\nx r =\n    r.a\n\ny : R -> String\ny r =\n    r.b\n";
const OTHER_DECLS_REORDERED: &str = "module Other exposing (x, y)\n\ny : R -> String\ny r =\n    r.b\n\nx : R -> Int\nx r =\n    r.a\n\ntype alias R =\n    { a : Int, b : String }\n";

/// (#350, cause 3) The world holds its schemes in a hash-consed store whose
/// numbering would follow insertion order. An edit that only REORDERS
/// declarations must still backdate `type_world`: the store is canonicalised
/// as the last step of the build, so the reordered world is equal as a value
/// AND has the same numbering, and an unrelated def's `infer` validates from
/// memo.
#[test]
fn reorder_only_edit_backdates_type_world() {
    let mut fx = Fixture::build(LIB_V1, APP, OTHER_DECLS);
    let main_def = def_of(&fx.db, fx.app_id, "main");
    let before = fx.db.type_world();
    assert!(before.sig_stores_canonical());
    let _ = fx.db.body_types_of(fx.app_id, main_def);

    fx.other
        .set_text(&mut fx.db)
        .to(OTHER_DECLS_REORDERED.to_string());
    fx.clear_log();
    let _ = fx.db.body_types_of(fx.app_id, main_def);
    let l = fx.take_log();
    assert!(
        executed(&l, "type_world_query"),
        "type_world must re-execute (its parse dep changed); log={l:?}"
    );
    assert!(
        !executed(&l, "infer_query"),
        "a reorder-only edit must backdate type_world, so infer(App.main) does not re-run; log={l:?}"
    );
    assert!(
        validated(&l, "infer_query"),
        "infer(App.main) validates from memo; log={l:?}"
    );
    let after = fx.db.type_world();
    assert!(after.sig_stores_canonical());
    // Equal as values, and (both canonical) with the same numbering: the
    // fast path of the world's equality is what backdated it.
    assert!(*before == *after);
    assert!(before.as_decls().sig_store_nodes_equal(after.as_decls()));
}

// A `Lib` carrying an ANNOTATED export — editing an annotation changes the
// sig-world's VALUE (unlike a body edit), so `type_world` does NOT backdate.
const LIB_ANNO_V1: &str =
    "module Lib exposing (greeting)\n\ngreeting : String\n\ngreeting = \"hi\"\n";
// V2 adds a NEW annotated export (`shout`) → a new `value_sigs` entry → the world
// value differs → no backdate → dependents' `infer` re-executes.
const LIB_ANNO_V2: &str = "module Lib exposing (greeting, shout)\n\ngreeting : String\n\ngreeting = \"hi\"\n\nshout : String\n\nshout = \"HI\"\n";

/// (D-2 c) The complement to (b): an **annotation** edit changes `type_world`'s
/// value (no backdate), so a dependent def's `infer` DOES recompute — proving the
/// sig → infer edge fires (and correctness is preserved).
///
/// Granularity note: `infer(App.main)` recomputes here even though `main` never
/// references the newly-added `shout` — every `infer` depends on the single
/// aggregate `type_world`, so ANY sig change invalidates all of them. Making that
/// selective (infer depends only on the sigs of the defs it references) is the
/// Stage-E refinement — per-referenced-def `sig(DefId)` queries; the aggregate
/// world is the current, honest granularity floor. This test asserts the
/// achievable subset: the dependent recomputes + stays correct.
#[test]
fn annotation_edit_recomputes_dependent_infer() {
    let mut fx = Fixture::build(LIB_ANNO_V1, APP, OTHER_V1);
    let main_def = def_of(&fx.db, fx.app_id, "main");

    // Cold: populate world + infer(App.main).
    let world_before = fx.db.type_world();
    let _ = fx.db.body_types_of(fx.app_id, main_def);

    // Edit Lib's annotations (adds `shout : String`).
    fx.lib.set_text(&mut fx.db).to(LIB_ANNO_V2.to_string());

    fx.clear_log();
    let main_bt = project_bt(&fx.db.body_types_of(fx.app_id, main_def));
    let world_after = fx.db.type_world();
    let l = fx.take_log();

    assert!(
        *world_before != *world_after,
        "an annotation edit MUST change type_world's value (no backdate)"
    );
    assert!(
        executed(&l, "type_world_query"),
        "type_world MUST re-execute after an annotation edit; log={l:?}"
    );
    assert!(
        executed(&l, "infer_query"),
        "infer(App.main) MUST recompute after a sig-world change; log={l:?}"
    );

    // Correctness: incremental == fresh-from-scratch on the FINAL sources.
    let fresh = Fixture::build(LIB_ANNO_V2, APP, OTHER_V1);
    let fresh_main = def_of(&fresh.db, fresh.app_id, "main");
    assert_eq!(
        main_bt,
        project_bt(&fresh.db.body_types_of(fresh.app_id, fresh_main)),
        "incremental infer(App.main) diverged from a fresh build after annotation edit"
    );
}

// ---- Stage E: `go_program` (lower + codegen) invalidation --------------------
//
// These close the harness at the bottom of the DAG. `go_program(entry, config)`
// is the WHOLE-PROGRAM floor (doc 01 `build(project)`): it lowers the program +
// renders Go by reading `type_world`/`resolve`/per-def `infer` through the db, so
// any `SourceFile` edit that reaches a lowered def invalidates it, while an
// unchanged revision is a memo hit. The events name `go_program` exactly as the
// upstream assertions name `resolve_query`/`infer_query`. Asserts BOTH the
// recompute-set (by query name) AND correctness (byte-equal emitted Go vs a fresh
// build) — the same two-axis contract as D-1/D-2.

// A body-only edit to `Lib.greeting` (exports unchanged). `App.main = greeting`
// lowers `Lib.greeting` (DCE-reachable), so the emitted Go's string literal moves
// `"hi"` → `"bye"` — a visible codegen delta that also proves re-execution.
const LIB_BODY_EDIT: &str = "module Lib exposing (greeting)\n\ngreeting = \"bye\"\n";

/// (E a) The world below `infer` is closed + memoised: the first `go_program`
/// demand emits source, and re-demanding it in the SAME revision hits the memo
/// (no `WillExecute`) and returns byte-identical Go.
#[test]
fn go_program_memoised_within_a_revision() {
    let fx = Fixture::build(LIB_V1, APP, OTHER_V1);
    let cfg = BuildConfig::new(&fx.db, LowerConfig::default());

    // First demand populates the memo + emits source.
    let s1 = go_program(&fx.db, fx.app_id, cfg).source.clone();
    assert!(
        s1.is_some(),
        "go_program must emit Go source for the App entry"
    );

    // Second demand in the SAME revision must be served from memo, byte-stable.
    fx.clear_log();
    let s2 = go_program(&fx.db, fx.app_id, cfg).source.clone();
    let logs = fx.take_log();
    assert_eq!(s1, s2, "same-revision go_program must be byte-stable");
    assert!(
        !executed(&logs, "go_program"),
        "re-demanding go_program in the same revision must hit the memo; log={logs:?}"
    );
}

/// (E b) The headline Stage-E property. A body edit to a LOWERED dep (`Lib.greeting`,
/// reachable from `App.main`) re-executes `go_program`, the emitted Go reflects the
/// edit, and the incremental result is byte-identical to a from-scratch build on
/// the final sources. Asserts BOTH the recompute-set AND byte-equal correctness.
#[test]
fn body_edit_reexecutes_go_program_byte_correct() {
    let mut fx = Fixture::build(LIB_V1, APP, OTHER_V1);
    let cfg = BuildConfig::new(&fx.db, LowerConfig::default());

    // Cold: populate the memo.
    let before = go_program(&fx.db, fx.app_id, cfg).source.clone();
    assert!(before.is_some(), "cold go_program must emit source");

    // Edit ONLY Lib's body (exports unchanged).
    fx.lib.set_text(&mut fx.db).to(LIB_BODY_EDIT.to_string());

    // Demand go_program: its `resolve(Lib)`/`infer(Lib.greeting)` deps changed →
    // it MUST re-execute, and the emitted Go MUST reflect the edited literal.
    fx.clear_log();
    let after = go_program(&fx.db, fx.app_id, cfg).source.clone();
    let logs = fx.take_log();
    assert!(
        executed(&logs, "go_program"),
        "go_program MUST re-execute after a body edit to a lowered dep; log={logs:?}"
    );
    assert!(
        before != after,
        "the emitted Go must change to reflect the edited body"
    );

    // Correctness: incremental == fresh-from-scratch on the FINAL sources.
    let fresh = Fixture::build(LIB_BODY_EDIT, APP, OTHER_V1);
    let fresh_cfg = BuildConfig::new(&fresh.db, LowerConfig::default());
    let fresh_src = go_program(&fresh.db, fresh.app_id, fresh_cfg)
        .source
        .clone();
    assert_eq!(
        after, fresh_src,
        "incremental go_program diverged from a fresh build after a body edit"
    );
}

// ---- #166 call-site harvest: demanded only when its answer can be read ----
//
// `infer_query` reads a def's call-site param-record harvest only for an
// updated param whose declared type is NOT a closed record. An annotated
// `bump : M -> M` that updates `m` closes the update from its own signature, so
// the harvest (which infers every caller's whole body) must not run for it.
// Removing the annotation must bring the harvest back, and adding it again must
// drop it, with the typed table equal to a fresh build each time.

const HARVEST_ANNOTATED: &str = "module Main exposing (main)\n\n\
type alias M =\n    { a : Int, b : Int }\n\n\
bump : M -> M\nbump m =\n    { m | a = 1 }\n\n\
main =\n    bump { a = 0, b = 0 }\n";

const HARVEST_UNANNOTATED: &str = "module Main exposing (main)\n\n\
type alias M =\n    { a : Int, b : Int }\n\n\
bump m =\n    { m | a = 1 }\n\n\
main =\n    bump { a = 0, b = 0 }\n";

fn harvest_db(src: &str) -> (SkyDatabase, Arc<Mutex<Vec<String>>>, SourceFile, ModuleId) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut db = SkyDatabase::with_kernel_events(log.clone());
    let f = db.new_source(0, src.to_string());
    let m = db.add_module("Main", f);
    (db, log, f, m)
}

fn bump_types(db: &SkyDatabase, m: ModuleId) -> String {
    project_bt(&db.body_types_of(m, def_of(db, m, "bump")))
}

#[test]
fn annotated_param_update_does_not_demand_the_callsite_harvest() {
    let (mut db, log, file, m) = harvest_db(HARVEST_ANNOTATED);

    // Annotated: the declared `M` closes the update, so no harvest runs.
    log.lock().unwrap().clear();
    let annotated = bump_types(&db, m);
    let l = std::mem::take(&mut *log.lock().unwrap());
    assert!(
        executed(&l, "infer_query"),
        "infer(bump) must run on a cold db; log={l:?}"
    );
    assert!(
        !executed(&l, "callsite_param_records_query"),
        "an annotated def that updates its param must not demand the call-site harvest; log={l:?}"
    );

    // Edit: drop the annotation. Now nothing declares `m`, so the harvest runs.
    file.set_text(&mut db).to(HARVEST_UNANNOTATED.to_string());
    log.lock().unwrap().clear();
    let unannotated = bump_types(&db, m);
    let l = std::mem::take(&mut *log.lock().unwrap());
    assert!(
        executed(&l, "callsite_param_records_query"),
        "an unannotated def that updates its param must demand the harvest; log={l:?}"
    );
    let (fresh, _, _, fm) = harvest_db(HARVEST_UNANNOTATED);
    assert_eq!(
        unannotated,
        bump_types(&fresh, fm),
        "incremental infer(bump) after removing the annotation diverged from a fresh build"
    );

    // Edit: put the annotation back. The harvest is no longer demanded.
    file.set_text(&mut db).to(HARVEST_ANNOTATED.to_string());
    log.lock().unwrap().clear();
    let again = bump_types(&db, m);
    let l = std::mem::take(&mut *log.lock().unwrap());
    assert!(
        executed(&l, "infer_query"),
        "infer(bump) must re-run after the annotation edit; log={l:?}"
    );
    assert!(
        !executed(&l, "callsite_param_records_query"),
        "re-adding the annotation must stop the harvest; log={l:?}"
    );
    assert_eq!(
        again, annotated,
        "re-annotated infer(bump) differs from the first"
    );
    let (fresh, _, _, fm) = harvest_db(HARVEST_ANNOTATED);
    assert_eq!(
        again,
        bump_types(&fresh, fm),
        "incremental infer(bump) after re-adding the annotation diverged from a fresh build"
    );
    // Both shapes close the update to the full record.
    assert!(
        annotated.contains("b"),
        "annotated update lost field b: {annotated}"
    );
    assert!(
        unannotated.contains("b"),
        "unannotated update lost field b: {unannotated}"
    );
}

/// Numeric query values are immutable outputs: consumers must receive the
/// memo's actual owner, and an edit must replace that owner rather than mutate
/// a handle retained by lowering/tooling from an earlier revision.
#[test]
fn numeric_queries_share_owner_and_keep_revision_results_isolated() {
    const GENERIC: &str =
        "module Lib exposing (pick)\n\npick : number -> number\npick _ = 9007199254740993\n";
    const BODY_EDIT: &str = "module Lib exposing (pick)\n\npick : number -> number\npick x = x\n";
    const MONOMORPHIC: &str = "module Lib exposing (pick)\n\npick : Float -> Float\npick x = x\n";
    const CALLER: &str =
        "module App exposing (main)\n\nimport Lib exposing (pick)\n\nmain = (pick 1, pick 1.0)\n";
    let mut fx = Fixture::build(GENERIC, CALLER, OTHER_V1);
    for file in [fx.lib, fx.app, fx.other] {
        let parsed = skydb::parse(&fx.db, file);
        assert!(parsed.errors().is_empty() && parsed.error_node_count() == 0);
    }
    // A valid actual program is required BEFORE the ownership RED, not
    // merely after it in the revision loop.
    let initial_eager = ty::World::build(&fx.db);
    let initial_checked =
        ty::check_modules_with_world(&fx.db, Arc::new(initial_eager), &[fx.lib_id, fx.app_id]);
    assert_eq!(
        (
            initial_checked.type_errors,
            initial_checked.name_errors,
            initial_checked.exhaustiveness_warnings
        ),
        (0, 0, 0),
        "initial fixture must be accepted before owner identity assertions",
    );
    let pick = def_of(&fx.db, fx.lib_id, "pick");
    let main = def_of(&fx.db, fx.app_id, "main");
    let first_pick = fx.db.numeric_elaboration_of(fx.lib_id, pick);
    let first_main = fx.db.numeric_elaboration_of(fx.app_id, main);
    assert_eq!(
        first_pick.top_params, 1,
        "fixture must carry a numeric dictionary"
    );
    assert!(first_pick.errors.is_empty() && first_main.errors.is_empty());
    assert!(first_main
        .references
        .values()
        .any(|args| args == &[ty::numeric::NumberEvidence::Int]));
    assert!(first_main
        .references
        .values()
        .any(|args| args == &[ty::numeric::NumberEvidence::Float]));
    let saved_pick = (*first_pick).clone();
    let saved_main = (*first_main).clone();
    fx.clear_log();
    let repeated_pick = fx.db.numeric_elaboration_of(fx.lib_id, pick);
    let repeated_main = fx.db.numeric_elaboration_of(fx.app_id, main);
    assert_eq!(*first_pick, *repeated_pick);
    assert_eq!(*first_main, *repeated_main);
    assert!(!executed(&fx.take_log(), "numeric_elaboration_query"));
    // Genuine original-API ownership RED: old code returns a fresh deep-cloned
    // Rc per demand even when the tracked query itself hits its memo.
    assert!(
        std::ptr::eq(&*first_pick, &*repeated_pick),
        "numeric callee result was cloned out of the memo"
    );
    assert!(
        std::ptr::eq(&*first_main, &*repeated_main),
        "numeric caller result was cloned out of the memo"
    );

    let mut previous_pick = first_pick.clone();
    let mut previous_main = first_main.clone();
    let mut history = vec![(
        first_pick.clone(),
        saved_pick.clone(),
        first_main.clone(),
        saved_main.clone(),
    )];
    const FLOAT_CALLER: &str =
        "module App exposing (main)\n\nimport Lib exposing (pick)\n\nmain = (pick 1.0, pick 2.0)\n";
    // First isolate the callee body edit, then caller body edit, then import
    // signature-only edit. Int literals cannot be passed to a Float function.
    for (revision, (source, caller)) in [
        (GENERIC, CALLER),
        (BODY_EDIT, CALLER),
        (BODY_EDIT, FLOAT_CALLER),
        (MONOMORPHIC, FLOAT_CALLER),
        (GENERIC, CALLER),
    ]
    .into_iter()
    .enumerate()
    {
        if revision != 0 {
            // Avoid artificial input writes: signature-only revision3 must
            // invalidate the unchanged caller through real query dependencies.
            if revision != 2 {
                fx.lib.set_text(&mut fx.db).to(source.to_string());
            }
            if revision == 2 || revision == 4 {
                fx.app.set_text(&mut fx.db).to(caller.to_string());
            }
        }
        let current_pick = fx.db.numeric_elaboration_of(fx.lib_id, pick);
        let current_main = fx.db.numeric_elaboration_of(fx.app_id, main);
        let eager = ty::World::build(&fx.db);
        let checked =
            ty::check_modules_with_world(&fx.db, Arc::new(eager.clone()), &[fx.lib_id, fx.app_id]);
        assert_eq!(
            (
                checked.type_errors,
                checked.name_errors,
                checked.exhaustiveness_warnings
            ),
            (0, 0, 0),
            "revision {revision} must remain valid"
        );
        assert_eq!(
            *current_pick,
            ty::numeric::compute_numeric_elaboration(
                &eager,
                &fx.db,
                fx.lib_id,
                pick,
                &ty::TyDb::elaborated_body_of(&fx.db, fx.lib_id, pick).unwrap()
            )
        );
        assert_eq!(
            *current_main,
            ty::numeric::compute_numeric_elaboration(
                &eager,
                &fx.db,
                fx.app_id,
                main,
                &ty::TyDb::elaborated_body_of(&fx.db, fx.app_id, main).unwrap()
            )
        );
        let fresh = Fixture::build(source, caller, OTHER_V1);
        let fresh_pick = fresh
            .db
            .numeric_elaboration_of(fresh.lib_id, def_of(&fresh.db, fresh.lib_id, "pick"));
        let fresh_main = fresh
            .db
            .numeric_elaboration_of(fresh.app_id, def_of(&fresh.db, fresh.app_id, "main"));
        assert_eq!(
            *current_pick, *fresh_pick,
            "callee numeric output differs from fresh revision {revision}"
        );
        assert_eq!(
            *current_main, *fresh_main,
            "imported annotation/body change left stale caller evidence"
        );
        let repeat = fx.db.numeric_elaboration_of(fx.app_id, main);
        assert!(std::ptr::eq(&*current_main, &*repeat));
        // Compare with the actual preceding revision, not the original
        // owner. Only direct body changes or changed imported signature force
        // a new owner; unrelated value-equal check-world backdating is allowed.
        if matches!(revision, 1 | 3 | 4) {
            assert!(
                !std::ptr::eq(&*previous_pick, &*current_pick),
                "changed callee body/signature reused previous owner at {revision}"
            );
        }
        if matches!(revision, 2 | 3 | 4) {
            assert!(
                !std::ptr::eq(&*previous_main, &*current_main),
                "changed caller body/imported signature reused previous owner at {revision}"
            );
        }
        if revision == 3 {
            assert_eq!(current_pick.top_params, 0);
            assert!(
                current_main.references.is_empty(),
                "monomorphic import retained generic dictionaries"
            );
        }
        if revision == 4 {
            assert_eq!(*current_pick, saved_pick);
            assert_eq!(*current_main, saved_main);
        }
        assert_eq!(
            *first_pick, saved_pick,
            "old callee owner changed across revision"
        );
        assert_eq!(
            *first_main, saved_main,
            "old caller owner changed across revision"
        );
        for (old_pick, old_pick_value, old_main, old_main_value) in &history {
            assert_eq!(**old_pick, *old_pick_value, "retained callee owner mutated");
            assert_eq!(**old_main, *old_main_value, "retained caller owner mutated");
        }
        history.push((
            current_pick.clone(),
            (*current_pick).clone(),
            current_main.clone(),
            (*current_main).clone(),
        ));
        previous_pick = current_pick.clone();
        previous_main = current_main.clone();
        // The owned Clone API remains available for tooling changes; changing
        // that independent value must never mutate a shared memo result.
        let mut tooling = (*current_main).clone();
        tooling.errors.push("tooling-only clone".into());
        assert_ne!(tooling, *current_main);
        assert_eq!(*current_main, *repeat);
    }
}

#[test]
fn numeric_adapter_returns_actual_salsa_owner_with_send_sync_metadata() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Arc<ty::numeric::NumericElaboration>>();
    let fx = Fixture::build(
        "module Lib exposing (pick)\npick : number -> number\npick _ = 7\n",
        "module App exposing (main)\nimport Lib exposing (pick)\nmain = pick 1.0\n",
        OTHER_V1,
    );
    let def = def_of(&fx.db, fx.app_id, "main");
    let memo = skydb::numeric_elaboration_query(&fx.db, def, fx.app_id, fx.app);
    let consumer = fx.db.numeric_elaboration_of(fx.app_id, def);
    assert!(Arc::ptr_eq(&memo, &consumer));
}

#[test]
fn owned_go_computation_preserves_original_pair_and_tracked_revisions() {
    fn original(db: &dyn ty::TyDb, entry: ModuleId, cfg: &LowerConfig) -> skydb::GoProgram {
        let out = lower::lower_program_cfg(db, entry, cfg);
        let source = if out.entry_ok && out.errors.is_empty() {
            Some(codegen::emit_program(&out.items, out.console_needed))
        } else {
            None
        };
        skydb::GoProgram {
            source,
            warnings: out.warnings,
            errors: out.errors,
            entry_ok: out.entry_ok,
            ffi_used: out.ffi_used,
            console_needed: out.console_needed,
            coverage_points: out.coverage_points,
            coverage_marks: Vec::new(),
        }
    }
    fn same(a: &skydb::GoProgram, b: &skydb::GoProgram) {
        assert_eq!(a.source, b.source);
        let diagnostics = |ds: &[lower::LowerDiag]| {
            ds.iter()
                .map(|d| (d.message.clone(), d.span))
                .collect::<Vec<_>>()
        };
        assert_eq!(diagnostics(&a.warnings), diagnostics(&b.warnings));
        assert_eq!(diagnostics(&a.errors), diagnostics(&b.errors));
        assert_eq!(a.entry_ok, b.entry_ok);
        assert_eq!(a.ffi_used, b.ffi_used);
        assert_eq!(a.console_needed, b.console_needed);
    }
    let mut fx = Fixture::build(LIB_V1, APP, OTHER_V1);
    let cfg = LowerConfig::default();
    let config = BuildConfig::new(&fx.db, cfg.clone());
    let mut first = None;
    for (revision, source) in [LIB_V1, LIB_BODY_EDIT, LIB_V1].into_iter().enumerate() {
        if revision != 0 {
            fx.lib.set_text(&mut fx.db).to(source.to_string());
        }
        let expected = original(&fx.db, fx.app_id, &cfg);
        assert!(expected.entry_ok && expected.errors.is_empty() && expected.source.is_some());
        let actual = skydb::compute_go_program(&fx.db, fx.app_id, &cfg);
        same(&actual, &expected);
        same(go_program(&fx.db, fx.app_id, config), &expected);
        let fresh = Fixture::build(source, APP, OTHER_V1);
        same(
            &actual,
            &skydb::compute_go_program(&fresh.db, fresh.app_id, &cfg),
        );
        if revision == 0 {
            first = actual.source.clone();
        }
        if revision == 1 {
            assert_ne!(actual.source, first);
        }
        if revision == 2 {
            assert_eq!(actual.source, first);
        }
    }
}
