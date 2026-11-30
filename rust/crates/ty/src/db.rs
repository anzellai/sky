//! The `ty`-layer database interface (Stage D-2 — doc 01 `infer(DefId)` node,
//! doc 12 risk #M1 "union-find local to the inference query").
//!
//! [`TyDb`] is to the type layer what [`hir::SkyDb`] is to resolution: the
//! forbid-clean interface that `check`/`lower` call to obtain the memoisable
//! typed artefacts — the assembled [`World`] and a def's [`BodyTypes`] — without
//! naming salsa. Two backends implement it, exactly as they implement `SkyDb`:
//!
//! * [`hir::SourceDb`] (eager) — computes on every call (LSP + accept/reject
//!   gates; no incremental store to memoise into).
//! * `skydb::SkyDatabase` (salsa) — routes each method to a `#[salsa::tracked]`
//!   query (`type_world_query` / `infer_query`), so the world is **assembled
//!   once and reused** across the build's rebuild sites, and `infer(DefId)` is
//!   memoised at per-def granularity (the ideal incremental unit).
//!
//! The union-find stays **local to one inference run** (`Infer::uf`): every
//! `infer_*` entry point reads back to a canonical [`Ty`] before returning, so a
//! `TyVarId` never escapes into a memoised value (doc 12 #M1). `compute_body_types`
//! is the single shared body both backends run — the eager and memoised paths are
//! byte-identical by construction.

use crate::check::BodyTypes;
use crate::infer::{Infer, RecordOverlay};
use crate::sig::World;
use base::{DefId, ModuleId};
use hir::SkyDb;
use std::sync::Arc;

/// The type-layer database: [`SkyDb`] plus the memoisable typed artefacts.
///
/// Every method returns an owning handle (never a borrow into a memo) so the
/// two backends share one signature regardless of where the value lives — the
/// same shape `SkyDb::resolve` uses. The worlds come as an `Arc`: the salsa
/// memo stores them behind one, so every caller shares the memoised world
/// instead of copying it.
pub trait TyDb: SkyDb {
    /// The assembled sig-world (stdlib + deps + entry). On the salsa backend
    /// this is a single memoised query, so the build's several rebuild sites
    /// (`check_modules`, `Typer::new`, `lower`'s `collect_types`) share one
    /// assembly instead of rebuilding it each.
    fn type_world(&self) -> Arc<World>;

    /// The FULL world including the body-derived CHECK-ONLY channels (passes 5-6:
    /// `app_check_sigs` / `any_result_check_sigs`), consumed by the accept/reject
    /// checker (`check_modules`, `!use_inferred`). Distinct from [`TyDb::type_world`]
    /// (declarations only, passes 1-4) so that the salsa backend's `type_world`
    /// stays body-independent and backdates on app body edits while the checker
    /// still sees the F1c / D1 pins. On the eager backend both are plain builds.
    fn check_world(&self) -> Arc<World>;

    /// The per-expression/per-local type table for one def — doc 01's
    /// `infer(DefId)`. On the salsa backend this is a `#[salsa::tracked]` query
    /// memoised at per-def granularity. The def's `module` is passed by the caller
    /// (the lowerer/checker always has it in scope from its `resolve` walk) so the
    /// module/`SourceFile` is obtained WITHOUT reading the interned `DefKey` at
    /// this non-query boundary — reading interned data here would panic across a
    /// salsa revision that hasn't yet re-interned the key (the `sky watch` /
    /// incremental path). The memo and its consumers share the entire immutable
    /// result, including the owned result/signature types, rather than cloning
    /// those recursive trees at each bridge.
    fn body_types_of(&self, module: ModuleId, def: DefId) -> Arc<BodyTypes>;

    /// The table [`TyDb::body_types_of`] gives, computed afresh and kept by
    /// no memo (#350 cause 5): a one-shot lowering
    /// (`lower::LowerConfig::one_shot`) takes each def's table into one shared
    /// table and drops it, so nothing holds the per-def tables. Equal, value
    /// for value, to `body_types_of` (the same inference, the same pins). The
    /// salsa backend still records every read it makes as a dependency of
    /// the enclosing query.
    fn body_types_one_shot(&self, module: ModuleId, def: DefId) -> BodyTypes;

    /// CHECK-derived immutable numeric dictionaries. The Salsa query and its
    /// consumers share the complete owner; no recursive metadata clone at the
    /// bridge. Eager SourceDb still computes a fresh independent owner per call.
    /// Ordinary BodyTypes and numeric inference are unchanged.
    fn numeric_elaboration_of(
        &self,
        module: ModuleId,
        def: DefId,
    ) -> Arc<crate::numeric::NumericElaboration> {
        let Some(body) = self.elaborated_body_of(module, def) else {
            return Arc::default();
        };
        Arc::new(crate::numeric::compute_numeric_elaboration(
            &self.check_world(),
            self.as_sky_db(),
            module,
            def,
            &body,
        ))
    }

    /// The `andThen` chosen for each bind line (`p <- e`) of a def, made on
    /// the CHECK path ([`crate::compute_bind_elaboration`]). Every pass after
    /// inference reads this table and never chooses again
    /// (docs/design/let-bind-lines.md §4). Empty for a def with no bind line.
    fn bind_elaboration_of(&self, module: ModuleId, def: DefId) -> Arc<crate::BindElaboration> {
        Arc::new(crate::compute_bind_elaboration(
            &self.check_world(),
            self.as_sky_db(),
            module,
            def,
        ))
    }

    /// THE body of a def for every pass after type inference
    /// (docs/design/let-bind-lines.md §5): the shared body when the def has
    /// no bind line, else a copy with each placeholder replaced by the
    /// `andThen` [`TyDb::bind_elaboration_of`] chose. `None` for a def with no
    /// body. The salsa backend memoises the copy per def, so `sky watch`
    /// never reads one from an older revision.
    fn elaborated_body_of(&self, module: ModuleId, def: DefId) -> Option<crate::ElaboratedBody> {
        let owner = self.resolve(module);
        let elaborated = crate::bind::elaborate_with(owner.bodies.get(&def)?, || {
            self.bind_elaboration_of(module, def)
        });
        crate::ElaboratedBody::new(owner, def, elaborated)
    }

    /// This database viewed as the resolution interface, so a `TyDb` value can be
    /// handed to `Infer::new` (which threads a `&dyn SkyDb`). Mirrors
    /// `ResolveDb::sky_db`.
    fn as_sky_db(&self) -> &dyn SkyDb;
}

/// Infer one def's typed table against an already-assembled [`World`]. The single
/// shared inference body: `TyDb`'s eager and memoised backends both call this, so
/// the typed table the lowerer consumes is identical whichever backend produced
/// it (the byte-for-byte behaviour the `repro`/`build-run` gates guard).
///
/// Fetches the body from `resolve(module)` — the same body the eager
/// `Typer::body_types` receives from the lowerer's own `db.resolve` walk — so the
/// two paths agree. `module` is the def's own module (passed in, not derived from
/// an interned `DefKey`, so this is revision-safe). A bodyless def
/// (annotation-only / type decl) yields an empty table. The `Infer` (and its
/// union-find) is created, driven, and read back to canonical `Ty` entirely within
/// this function; nothing transient escapes.
pub fn compute_body_types(
    world: &World,
    db: &dyn SkyDb,
    module: ModuleId,
    def: DefId,
) -> BodyTypes {
    compute_body_types_with(world, None, db, module, def)
}

/// [`compute_body_types`] with per-def record entries read in place of the
/// world's own ([`RecordOverlay`]): identical to running it against a clone of
/// `world` with the overlay's entries inserted.
pub fn compute_body_types_with(
    world: &World,
    overlay: Option<&RecordOverlay>,
    db: &dyn SkyDb,
    module: ModuleId,
    def: DefId,
) -> BodyTypes {
    compute_body_types_elaborated(world, overlay, None, db, module, def)
}

/// [`compute_body_types_with`] for a def whose bind lines (`p <- e`) have
/// their `andThen` chosen on the check path (`elab`,
/// [`crate::BindElaboration`]): the body is inferred with each placeholder
/// replaced by the chosen `Res`, so the chosen def is instantiated with this
/// lowering-path scheme exactly as a hand-written `M.andThen` is, and the
/// lowering never chooses again (docs/design/let-bind-lines.md §4, §5).
/// ExprIds are unchanged, so the table keys stay valid.
pub fn compute_body_types_elaborated(
    world: &World,
    overlay: Option<&RecordOverlay>,
    elab: Option<&crate::BindElaboration>,
    db: &dyn SkyDb,
    module: ModuleId,
    def: DefId,
) -> BodyTypes {
    compute_body_types_transient(world, overlay, elab, db, module, def).count_retained()
}

/// [`compute_body_types_elaborated`] for a table no memo keeps: the same
/// value, not counted in `body_table_nodes` (a one-shot lowering counts the
/// one table it takes every def's table into, `crate::BodyTableIntake`).
pub fn compute_body_types_transient(
    world: &World,
    overlay: Option<&RecordOverlay>,
    elab: Option<&crate::BindElaboration>,
    db: &dyn SkyDb,
    module: ModuleId,
    def: DefId,
) -> BodyTypes {
    let resolved = db.resolve(module);
    let Some(raw) = resolved.bodies.get(&def) else {
        return BodyTypes::default();
    };
    crate::counters::note_infer(def);
    let elaborated = elab.and_then(|e| crate::bind::elaborate_body(raw, e));
    let body = elaborated.as_ref().unwrap_or(raw);
    let mut infer = Infer::new(world, db)
        .with_self_def(Some(def))
        .with_inferred(true)
        .with_overlay(overlay);
    // v0.29.2: a def whose annotation names a `number` variable is inferred
    // against that annotation, the variable kept generic
    // (`SuperType::NumVar`). Inferred without it, an integer literal pinned
    // the variable to `Int`: `double : number -> number; double x = x * 2`
    // lowered `x * 2` as Int arithmetic and `double 2.5` gave `4`. The
    // checker accepts such a body only since integer literals stand for a
    // `number` variable (v0.29.2), so no def that compiled before changes.
    if let Some(scheme) = world.value_sigs().get_scheme(&def).filter(|s| {
        s.vars.iter().any(|v| {
            crate::unify::SuperType::from_var_name(v.as_str())
                .is_some_and(|b| b.has(crate::unify::SuperType::Number))
        })
    }) {
        infer = infer.with_pinned_number_vars(scheme.clone());
    }
    // NB: `signature` is discarded here — the lowerer path only reads
    // `result`/`exprs`/`locals`. It is populated so a stray read stays consistent
    // with the tooling path, but codegen never consumes it (bug-b additivity).
    let bt = BodyTypes::from_tables(infer.infer_def_tables(body));
    let bt = pin_witness_types(world, overlay, db, def, body, bt);
    pin_param_types(world, overlay, db, def, body, bt)
}

/// The types a def's annotation gives a parameter the body never pins
/// (#344, v0.32.2).
///
/// The lowering view infers a def from its body alone. A parameter whose
/// type the body never fixes keeps a free variable there: in `steps.insert 1
/// 2 |> Task.andThen k`, with `steps : Steps`, only the annotation names the
/// error type of `insert`, so the call, the continuation and the chain were
/// lowered at `rt.SkyTask[any, int]`. The chain then lost the typed twin
/// (doc 14 R12 surfacing as R1, lever §5.3) though the field's Go type is in
/// the struct declaration and the slot's in the signature (doc 14 §1).
///
/// Only when the annotation gives a top-level parameter a type with no
/// variable, and the body left a free variable in that parameter's type:
/// the def is inferred against its annotation, as the checker does, and an
/// expression or local takes the annotated type only where that type
/// REFINES the body's one (`refine`: a free, unbounded variable becomes a
/// type with no variable, and nothing else changes, so a record keeps its
/// own fields and its own row). Every other def keeps its tables.
fn pin_param_types(
    world: &World,
    overlay: Option<&RecordOverlay>,
    db: &dyn SkyDb,
    def: DefId,
    body: &hir::Body,
    bt: BodyTypes,
) -> BodyTypes {
    let Some(scheme) = world.value_sigs().get_scheme(&def) else {
        return bt;
    };
    let mut cur = scheme.ty.clone();
    let mut open_param = false;
    for &p in &body.params {
        let Ok((a, rest)) = cur.into_fun() else {
            break;
        };
        cur = rest;
        let lid = match &body.pats[p] {
            hir::Pattern::Var(l) | hir::Pattern::Alias(_, l) => *l,
            _ => continue,
        };
        if is_ground(&a) && bt.local(lid).is_some_and(|t| has_free_var(&t)) {
            open_param = true;
        }
    }
    if !open_param {
        return bt;
    }
    // The lowering's own signatures (`with_inferred`), as in the body-only
    // run, so a pinned type is never more ground than the Go value the
    // lowering emits for the same callee.
    let mut infer = Infer::new(world, db)
        .with_self_def(Some(def))
        .with_inferred(true)
        .with_overlay(overlay)
        .with_record_exprs(true);
    infer.infer_def_against(body, &scheme);
    if !infer.errors.is_empty() {
        return bt;
    }
    let (recorded, table) = infer.recorded_expr_table();
    let annotated_locals = infer.recorded_local_types();
    let mut changed = false;
    let mut exprs: std::collections::HashMap<hir::ExprId, crate::Ty> = bt.exprs().collect();
    for (e, r) in recorded {
        let ann = table.get(r);
        if let Some(t) = exprs
            .get(&e)
            .and_then(|low| refine(low, &ann).filter(|t| t != low))
        {
            exprs.insert(e, t);
            changed = true;
        }
    }
    let mut locals: std::collections::HashMap<hir::LocalId, crate::Ty> = bt.locals().collect();
    for (l, ann) in annotated_locals {
        if let Some(t) = locals
            .get(&l)
            .and_then(|low| refine(low, &ann).filter(|t| t != low))
        {
            locals.insert(l, t);
            changed = true;
        }
    }
    if !changed {
        return bt;
    }
    BodyTypes::new(bt.result(), bt.signature(), exprs, locals)
}

/// A type with no variable, no open row and no `any` wildcard.
fn is_ground(t: &crate::Ty) -> bool {
    use crate::Ty;
    base::ensure_stack(|| match t {
        Ty::Var(_) | Ty::Error => false,
        Ty::Fun(a, b) => is_ground(a) && is_ground(b),
        Ty::App(n, args) => n.as_str() != "any" && args.iter().all(is_ground),
        Ty::Tuple(args) => args.iter().all(is_ground),
        Ty::Record(fields, ext) => ext.is_none() && fields.iter().all(|(_, t)| is_ground(t)),
        Ty::Unit => true,
    })
}

/// A free, unbounded type variable outside a record row (a row variable is
/// the record's openness, which `refine` never changes).
fn has_free_var(t: &crate::Ty) -> bool {
    use crate::Ty;
    base::ensure_stack(|| match t {
        Ty::Var(n) => crate::unify::SuperType::from_var_name(n.as_str()).is_none(),
        Ty::Fun(a, b) => has_free_var(a) || has_free_var(b),
        Ty::App(_, args) | Ty::Tuple(args) => args.iter().any(has_free_var),
        Ty::Record(fields, _) => fields.iter().any(|(_, t)| has_free_var(t)),
        Ty::Unit | Ty::Error => false,
    })
}

/// `low` with each free, unbounded variable whose position `ann` fills with
/// a ground type replaced by that type. `None` when the two disagree in a
/// constructor, an arity, a record field or a row's presence. Every other
/// part, every variable name and every row variable, stays `low`'s own: the
/// two inferences name their variables independently.
fn refine(low: &crate::Ty, ann: &crate::Ty) -> Option<crate::Ty> {
    use crate::Ty;
    base::ensure_stack(|| match (low, ann) {
        (Ty::Var(n), t) => {
            if crate::unify::SuperType::from_var_name(n.as_str()).is_none() && is_ground(t) {
                Some(t.clone())
            } else {
                Some(low.clone())
            }
        }
        (Ty::Fun(a, b), Ty::Fun(c, d)) => {
            Some(Ty::Fun(Box::new(refine(a, c)?), Box::new(refine(b, d)?)))
        }
        (Ty::App(n, xs), Ty::App(m, ys)) if n == m && xs.len() == ys.len() => Some(Ty::App(
            n.clone(),
            xs.iter()
                .zip(ys)
                .map(|(x, y)| refine(x, y))
                .collect::<Option<_>>()?,
        )),
        (Ty::Tuple(xs), Ty::Tuple(ys)) if xs.len() == ys.len() => Some(Ty::Tuple(
            xs.iter()
                .zip(ys)
                .map(|(x, y)| refine(x, y))
                .collect::<Option<_>>()?,
        )),
        (Ty::Record(fs, e1), Ty::Record(gs, e2))
            if e1.is_some() == e2.is_some() && fs.len() == gs.len() =>
        {
            let fields = fs
                .iter()
                .zip(gs)
                .map(|((n, x), (m, y))| {
                    (n == m)
                        .then(|| refine(x, y))
                        .flatten()
                        .map(|t| (n.clone(), t))
                })
                .collect::<Option<Vec<_>>>()?;
            Some(Ty::Record(fields, e1.clone()))
        }
        (Ty::Unit, Ty::Unit) => Some(Ty::Unit),
        (Ty::Error, _) => Some(Ty::Error),
        _ => None,
    })
}

/// The types of a `Codec.auto` witness, pinned by the def's annotation
/// (v0.29.2 sixth Judge).
///
/// The lowering view infers a def WITHOUT its annotation (so codegen stays
/// byte-identical to the oracle). For `cA : Codec RList` with
/// `cA = Codec.auto { id = "", v = [] }` that leaves the empty list's element a
/// variable: the witness lowered to `struct{ Id string; V []any }`, and
/// every read failed with `Codec.auto: cannot decode kind interface`, though
/// the checker (which uses the annotation) passed `[E2009]` on it. Here, and
/// only for a witness whose lowering type holds a variable element, the
/// witness subtree takes the types the annotated inference gives, when those
/// have no variable element. Every other expression keeps its type, so no
/// other emitted Go changes.
fn pin_witness_types(
    world: &World,
    overlay: Option<&RecordOverlay>,
    db: &dyn SkyDb,
    def: DefId,
    body: &hir::Body,
    bt: BodyTypes,
) -> BodyTypes {
    use crate::codec_elem::{has_var_elem, witness_exprs};
    let Some(scheme) = world.value_sigs().get_scheme(&def) else {
        return bt;
    };
    let open: Vec<hir::ExprId> = witness_exprs(body, db)
        .into_iter()
        .filter(|w| bt.expr(*w).is_some_and(|t| has_var_elem(&t)))
        .collect();
    if open.is_empty() {
        return bt;
    }
    let mut infer = Infer::new(world, db)
        .with_self_def(Some(def))
        .with_overlay(overlay)
        .with_record_exprs(true);
    infer.infer_def_against(body, &scheme);
    let (recorded, table) = infer.recorded_expr_table();
    let annotated: std::collections::HashMap<hir::ExprId, crate::Ty> = recorded
        .into_iter()
        .map(|(e, r)| (e, table.get(r)))
        .collect();
    let mut exprs: std::collections::HashMap<hir::ExprId, crate::Ty> = bt.exprs().collect();
    let mut changed = false;
    for w in open {
        if !annotated.get(&w).is_some_and(|t| !has_var_elem(t)) {
            continue;
        }
        let Some(ws) = body.expr_span(w) else {
            continue;
        };
        for (e, _) in body.exprs.iter() {
            let inside = body.expr_span(e).is_some_and(|s| {
                s.file == ws.file && s.range.0 >= ws.range.0 && s.range.1 <= ws.range.1
            });
            if !inside {
                continue;
            }
            if let Some(t) = annotated.get(&e) {
                if exprs.get(&e) != Some(t) {
                    exprs.insert(e, t.clone());
                    changed = true;
                }
            }
        }
    }
    if !changed {
        return bt;
    }
    let locals = bt.locals().collect();
    BodyTypes::new(bt.result(), bt.signature(), exprs, locals)
}

/// Eager backend. `SourceDb` has no incremental store, so every call recomputes —
/// the status quo for the LSP + accept/reject gates, unchanged in behaviour.
impl TyDb for hir::SourceDb {
    fn type_world(&self) -> Arc<World> {
        // Declarations only (passes 1-4). The eager backend has no incremental
        // store, so this is a fresh subset build; its consumers (`Typer`, the
        // alias-expander in `lower`) read only declaration channels.
        Arc::new(World::build_decls(self))
    }
    fn check_world(&self) -> Arc<World> {
        Arc::new(World::build(self))
    }
    fn body_types_of(&self, module: ModuleId, def: DefId) -> Arc<BodyTypes> {
        Arc::new(source_body_types(self, module, def).count_retained())
    }
    fn body_types_one_shot(&self, module: ModuleId, def: DefId) -> BodyTypes {
        source_body_types(self, module, def)
    }
    fn as_sky_db(&self) -> &dyn SkyDb {
        self
    }
}

/// The eager backend's body table of `def`, not yet counted (see
/// [`compute_body_types_transient`]).
fn source_body_types(db: &hir::SourceDb, module: ModuleId, def: DefId) -> BodyTypes {
    // FULL world so the lowering path's `Expr::Update` arm sees pass-7
    // `record_result_sigs` (byte-identical to the pre-split eager behaviour;
    // passes 5-6 are `!use_inferred`-gated so they never perturb lowering).
    let world = World::build(db);
    // A def with a bind line is typed with the check path's choices.
    let has_bind = db
        .resolve(module)
        .bodies
        .get(&def)
        .is_some_and(crate::bind::body_has_bind);
    let elab = has_bind.then(|| crate::compute_bind_elaboration(&world, db, module, def));
    compute_body_types_transient(&world, None, elab.as_ref(), db, module, def)
}
