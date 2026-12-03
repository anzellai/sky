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
use crate::infer::{Infer, ReadBackTarget, RecordOverlay, StagedTables};
use crate::sig::World;
use crate::tytable::{TyRef, TyTable};
use base::{DefId, ModuleId};
use hir::SkyDb;
use std::collections::HashMap;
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

    /// The types [`TyDb::body_types_one_shot`] gives, read straight into the
    /// one table of a one-shot lowering (#350 C3): no table of the def's own,
    /// nothing re-interned. Returns the def's position in `intake`. A
    /// reference it stores is valid only in the table `intake` freezes into.
    fn body_types_into(
        &self,
        module: ModuleId,
        def: DefId,
        intake: &mut crate::BodyTableIntake,
    ) -> usize;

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
/// one table it reads every def into, `crate::BodyTableIntake`).
pub fn compute_body_types_transient(
    world: &World,
    overlay: Option<&RecordOverlay>,
    elab: Option<&crate::BindElaboration>,
    db: &dyn SkyDb,
    module: ModuleId,
    def: DefId,
) -> BodyTypes {
    let mut target = ReadBackTarget::new();
    match compute_body_staged(world, overlay, elab, db, module, def, &mut target) {
        Some(staged) => BodyTypes::from_staged(staged, target.finish()),
        None => BodyTypes::default(),
    }
}

/// [`compute_body_types_transient`] read straight into the one table of a
/// one-shot lowering (#350 C3): the def gets no table of its own and nothing
/// is re-interned. Returns the def's position in the intake
/// ([`crate::BodyTableIntake::freeze`]). The values are the ones
/// [`compute_body_types_transient`] gives.
pub fn compute_body_types_into(
    world: &World,
    overlay: Option<&RecordOverlay>,
    elab: Option<&crate::BindElaboration>,
    db: &dyn SkyDb,
    module: ModuleId,
    def: DefId,
    intake: &mut crate::BodyTableIntake,
) -> usize {
    let staged = compute_body_staged(world, overlay, elab, db, module, def, intake.target())
        .unwrap_or_default();
    intake.push(staged)
}

/// The lowering-path types of `def`, read into `target`. `None` for a def
/// with no body.
fn compute_body_staged(
    world: &World,
    overlay: Option<&RecordOverlay>,
    elab: Option<&crate::BindElaboration>,
    db: &dyn SkyDb,
    module: ModuleId,
    def: DefId,
    target: &mut ReadBackTarget,
) -> Option<StagedTables> {
    let resolved = db.resolve(module);
    let raw = resolved.bodies.get(&def)?;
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
    if let Some(scheme) = world.value_sigs().get(&def).filter(|s| {
        s.vars().iter().any(|v| {
            crate::unify::SuperType::from_var_name(v.as_str())
                .is_some_and(|b| b.has(crate::unify::SuperType::Number))
        })
    }) {
        infer = infer.with_pinned_number_vars(scheme);
    }
    // NB: `signature` is discarded here — the lowerer path only reads
    // `result`/`exprs`/`locals`. It is populated so a stray read stays consistent
    // with the tooling path, but codegen never consumes it (bug-b additivity).
    let staged = infer.infer_def_into(body, target);
    let staged = pin_witness_types(world, overlay, db, def, body, target, staged);
    let r = pin_param_types(world, overlay, db, def, body, target, staged);
    Some(r)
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
///
/// Read and written by reference (#350 C3): the refined types are interned
/// into `target` beside the body's own, so no table is rebuilt.
fn pin_param_types(
    world: &World,
    overlay: Option<&RecordOverlay>,
    db: &dyn SkyDb,
    def: DefId,
    body: &hir::Body,
    target: &mut ReadBackTarget,
    mut st: StagedTables,
) -> StagedTables {
    let Some(view) = world.value_sigs().get(&def) else {
        return st;
    };
    // Peeled in the world's store, not rebuilt (#350 C5).
    let mut cur = view.ty();
    let mut open_param = false;
    let mut free_memo = HashMap::new();
    for &p in &body.params {
        let Some((a, rest)) = cur.split_fun() else {
            break;
        };
        cur = rest;
        let lid = match &body.pats[p] {
            hir::Pattern::Var(l) | hir::Pattern::Alias(_, l) => *l,
            _ => continue,
        };
        if a.is_ground_strict()
            && st
                .locals
                .get(&lid)
                .is_some_and(|r| has_free_var_ref(target.table(), *r, &mut free_memo))
        {
            open_param = true;
        }
    }
    if !open_param {
        return st;
    }
    // The lowering's own signatures (`with_inferred`), as in the body-only
    // run, so a pinned type is never more ground than the Go value the
    // lowering emits for the same callee.
    let mut infer = Infer::new(world, db)
        .with_self_def(Some(def))
        .with_inferred(true)
        .with_overlay(overlay)
        .with_record_exprs(true);
    infer.infer_def_against_sig(body, view);
    if !infer.errors.is_empty() {
        return st;
    }
    let mut ann = ReadBackTarget::new();
    let recorded = infer.recorded_expr_table_into(&mut ann);
    let annotated_locals = infer.recorded_locals_into(&mut ann);
    let mut refiner = Refiner::new(ann.table());
    for (e, r) in recorded {
        if let Some(low) = st.exprs.get(&e).copied() {
            if let Some(t) = refiner.refine(target, low, r).filter(|t| *t != low) {
                st.exprs.insert(e, t);
            }
        }
    }
    for (l, r) in annotated_locals {
        if let Some(low) = st.locals.get(&l).copied() {
            if let Some(t) = refiner.refine(target, low, r).filter(|t| *t != low) {
                st.locals.insert(l, t);
            }
        }
    }
    st
}

/// A free, unbounded type variable outside a record row in the type at `r`
/// ([`has_free_var`] on a table, memoised per node).
fn has_free_var_ref(table: &TyTable, r: TyRef, memo: &mut HashMap<TyRef, bool>) -> bool {
    use crate::tytable::View;
    if let Some(&b) = memo.get(&r) {
        return b;
    }
    let b = base::ensure_stack(|| match table.view(r) {
        View::Var(n) => crate::unify::SuperType::from_var_name(n.as_str()).is_none(),
        View::Fun(a, b) => has_free_var_ref(table, a, memo) || has_free_var_ref(table, b, memo),
        View::App(_, xs) | View::Tuple(xs) => xs.iter().any(|x| has_free_var_ref(table, *x, memo)),
        View::Record(fs, _) => fs.iter().any(|(_, x)| has_free_var_ref(table, *x, memo)),
        View::Unit | View::Error => false,
    });
    memo.insert(r, b);
    b
}

/// [`refine`] and copies from one annotated table into a target, each pair
/// of nodes worked out once.
struct Refiner<'a> {
    ann: &'a TyTable,
    ground: HashMap<TyRef, bool>,
    copied: HashMap<TyRef, TyRef>,
    refined: HashMap<(TyRef, TyRef), Option<TyRef>>,
}

impl<'a> Refiner<'a> {
    fn new(ann: &'a TyTable) -> Self {
        Refiner {
            ann,
            ground: HashMap::new(),
            copied: HashMap::new(),
            refined: HashMap::new(),
        }
    }

    /// [`is_ground`] of the annotated type at `r`.
    fn is_ground(&mut self, r: TyRef) -> bool {
        use crate::tytable::View;
        if let Some(&g) = self.ground.get(&r) {
            return g;
        }
        let g = base::ensure_stack(|| match self.ann.view(r) {
            View::Var(_) | View::Error => false,
            View::Fun(a, b) => self.is_ground(a) && self.is_ground(b),
            View::App(n, args) => n.as_str() != "any" && args.iter().all(|x| self.is_ground(*x)),
            View::Tuple(args) => args.iter().all(|x| self.is_ground(*x)),
            View::Record(fields, ext) => {
                ext.is_none() && fields.iter().all(|(_, x)| self.is_ground(*x))
            }
            View::Unit => true,
        });
        self.ground.insert(r, g);
        g
    }

    /// The annotated type at `r`, interned into `target`.
    fn copy(&mut self, target: &mut ReadBackTarget, r: TyRef) -> TyRef {
        if let Some(&t) = self.copied.get(&r) {
            return t;
        }
        let ann = self.ann;
        let t = base::ensure_stack(|| {
            let node = ann.node(r).map_refs(|c| self.copy(target, c));
            target.intern_node(node)
        });
        self.copied.insert(r, t);
        t
    }

    /// [`refine`] of `low` (in `target`) by `ann` (in the annotated table),
    /// as a reference into `target`: `low` itself when nothing changes.
    fn refine(&mut self, target: &mut ReadBackTarget, low: TyRef, ann: TyRef) -> Option<TyRef> {
        if let Some(r) = self.refined.get(&(low, ann)) {
            return *r;
        }
        let r = base::ensure_stack(|| self.refine_guarded(target, low, ann));
        self.refined.insert((low, ann), r);
        r
    }

    fn refine_guarded(
        &mut self,
        target: &mut ReadBackTarget,
        low: TyRef,
        ann: TyRef,
    ) -> Option<TyRef> {
        use crate::tytable::{TyNode, View};
        // The children of `low`, refined; `low` itself when none changed.
        fn rebuilt(
            target: &mut ReadBackTarget,
            low: TyRef,
            kids: &[TyRef],
            refined: &[TyRef],
        ) -> TyRef {
            if kids == refined {
                return low;
            }
            let mut it = refined.iter().copied();
            let node = target
                .table()
                .node(low)
                .map_refs(|_| it.next().expect("one per child"));
            target.intern_node(node)
        }
        let low_node = target.table().node(low).clone();
        let ann_view = self.ann.view(ann);
        match (&low_node, ann_view) {
            (TyNode::Var(n), _) => {
                if crate::unify::SuperType::from_var_name(n.as_str()).is_none()
                    && self.is_ground(ann)
                {
                    Some(self.copy(target, ann))
                } else {
                    Some(low)
                }
            }
            (TyNode::Fun(a, b), View::Fun(c, d)) => {
                let x = self.refine(target, *a, c)?;
                let y = self.refine(target, *b, d)?;
                Some(rebuilt(target, low, &[*a, *b], &[x, y]))
            }
            (TyNode::App(n, xs), View::App(m, ys)) if n == m && xs.len() == ys.len() => {
                let refined = xs
                    .iter()
                    .zip(ys)
                    .map(|(x, y)| self.refine(target, *x, *y))
                    .collect::<Option<Vec<_>>>()?;
                Some(rebuilt(target, low, xs, &refined))
            }
            (TyNode::Tuple(xs), View::Tuple(ys)) if xs.len() == ys.len() => {
                let refined = xs
                    .iter()
                    .zip(ys)
                    .map(|(x, y)| self.refine(target, *x, *y))
                    .collect::<Option<Vec<_>>>()?;
                Some(rebuilt(target, low, xs, &refined))
            }
            (TyNode::Record(fs, e1), View::Record(gs, e2))
                if e1.is_some() == e2.is_some() && fs.len() == gs.len() =>
            {
                let kids: Vec<TyRef> = fs.iter().map(|(_, x)| *x).collect();
                let refined = fs
                    .iter()
                    .zip(gs)
                    .map(|((n, x), (m, y))| (n == m).then(|| self.refine(target, *x, *y)).flatten())
                    .collect::<Option<Vec<_>>>()?;
                Some(rebuilt(target, low, &kids, &refined))
            }
            (TyNode::Unit, View::Unit) => Some(low),
            (TyNode::Error, _) => Some(low),
            _ => None,
        }
    }
}

/// A type with no variable, no open row and no `any` wildcard. The owned
/// reference of [`crate::SigView::is_ground_strict`] (tests).
#[cfg(test)]
pub(crate) fn is_ground(t: &crate::Ty) -> bool {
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
/// the record's openness, which `refine` never changes). The owned
/// reference of [`has_free_var_ref`] (tests).
#[cfg(test)]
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
/// two inferences name their variables independently. The owned reference
/// of [`Refiner::refine`] (tests).
#[cfg(test)]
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
    target: &mut ReadBackTarget,
    mut st: StagedTables,
) -> StagedTables {
    use crate::codec_elem::{has_var_elem, witness_exprs};
    let Some(view) = world.value_sigs().get(&def) else {
        return st;
    };
    let open: Vec<hir::ExprId> = witness_exprs(body, db)
        .into_iter()
        .filter(|w| {
            st.exprs
                .get(w)
                .is_some_and(|r| has_var_elem(&target.get(*r)))
        })
        .collect();
    if open.is_empty() {
        return st;
    }
    let mut infer = Infer::new(world, db)
        .with_self_def(Some(def))
        .with_overlay(overlay)
        .with_record_exprs(true);
    infer.infer_def_against_sig(body, view);
    let mut ann = ReadBackTarget::new();
    let recorded = infer.recorded_expr_table_into(&mut ann);
    // Last recording wins, as the owned map did.
    let annotated: HashMap<hir::ExprId, TyRef> = recorded.into_iter().collect();
    let mut refiner = Refiner::new(ann.table());
    for w in open {
        if !annotated
            .get(&w)
            .is_some_and(|r| !has_var_elem(&refiner.ann.get(*r)))
        {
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
            if let Some(r) = annotated.get(&e) {
                let t = refiner.copy(target, *r);
                if st.exprs.get(&e) != Some(&t) {
                    st.exprs.insert(e, t);
                }
            }
        }
    }
    st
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
    fn body_types_into(
        &self,
        module: ModuleId,
        def: DefId,
        intake: &mut crate::BodyTableIntake,
    ) -> usize {
        source_body_with(self, module, def, |world, elab| {
            compute_body_types_into(world, None, elab, self, module, def, intake)
        })
    }
    fn as_sky_db(&self) -> &dyn SkyDb {
        self
    }
}

/// The eager backend's body table of `def`, not yet counted (see
/// [`compute_body_types_transient`]).
fn source_body_types(db: &hir::SourceDb, module: ModuleId, def: DefId) -> BodyTypes {
    source_body_with(db, module, def, |world, elab| {
        compute_body_types_transient(world, None, elab, db, module, def)
    })
}

/// The world and the bind elaboration the eager backend types `def` with,
/// handed to `compute`.
fn source_body_with<R>(
    db: &hir::SourceDb,
    module: ModuleId,
    def: DefId,
    compute: impl FnOnce(&World, Option<&crate::BindElaboration>) -> R,
) -> R {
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
    compute(&world, elab.as_ref())
}

#[cfg(test)]
mod refine_tests {
    //! The table form of the annotation pins ([`Refiner`], [`has_free_var_ref`],
    //! #350 C3) gives the owned form's values ([`refine`], [`has_free_var`]).
    use super::*;
    use crate::Ty;
    use base::Name;

    struct Lcg(u64);
    impl Lcg {
        fn below(&mut self, n: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 33) % n
        }
    }

    /// A pair: the body's type and the annotated one, mostly the same
    /// skeleton, the body's with variables where the annotation has types.
    fn pair(r: &mut Lcg, depth: u32) -> (Ty, Ty) {
        let leaf = depth == 0;
        match if leaf { r.below(5) } else { r.below(11) } {
            0 => (Ty::var("a"), Ty::app("Int", vec![])),
            1 => (Ty::var("comparable"), Ty::app("String", vec![])),
            2 => (Ty::app("Int", vec![]), Ty::app("Int", vec![])),
            3 => (Ty::var("b"), Ty::var("c")),
            4 => (Ty::Error, Ty::app("Int", vec![])),
            5 => {
                let (a, b) = pair(r, depth - 1);
                let (c, d) = pair(r, depth - 1);
                (
                    Ty::Fun(Box::new(a), Box::new(c)),
                    Ty::Fun(Box::new(b), Box::new(d)),
                )
            }
            6 => {
                let (a, b) = pair(r, depth - 1);
                (Ty::app("List", vec![a]), Ty::app("List", vec![b]))
            }
            7 => {
                let (a, b) = pair(r, depth - 1);
                let (c, d) = pair(r, depth - 1);
                (Ty::Tuple(vec![a, c]), Ty::Tuple(vec![b, d]))
            }
            8 => {
                let (a, b) = pair(r, depth - 1);
                let (c, d) = pair(r, depth - 1);
                let row = r.below(2) == 0;
                (
                    Ty::Record(
                        vec![(Name::new("x"), a), (Name::new("y"), c)],
                        row.then(|| Name::new("r")),
                    ),
                    Ty::Record(
                        vec![(Name::new("x"), b), (Name::new("y"), d)],
                        row.then(|| Name::new("s")),
                    ),
                )
            }
            9 => {
                // A shape that disagrees.
                let (a, _) = pair(r, depth - 1);
                (Ty::app("Maybe", vec![a]), Ty::Unit)
            }
            _ => {
                let (a, b) = pair(r, depth - 1);
                (Ty::app("Any", vec![a.clone()]), Ty::app("any", vec![b]))
            }
        }
    }

    #[test]
    fn table_refine_matches_owned_refine() {
        for seed in 0..400u64 {
            let mut r = Lcg(seed);
            let (low, ann) = pair(&mut r, 4);
            let mut target = ReadBackTarget::new();
            let low_ref = target.intern_owned_for_test(&low);
            let mut ann_target = ReadBackTarget::new();
            let ann_ref = ann_target.intern_owned_for_test(&ann);
            let mut memo = HashMap::new();
            assert_eq!(
                has_free_var_ref(target.table(), low_ref, &mut memo),
                has_free_var(&low),
                "seed {seed}: free variable of {}",
                low.render()
            );
            let want = refine(&low, &ann);
            let mut refiner = Refiner::new(ann_target.table());
            let got = refiner.refine(&mut target, low_ref, ann_ref);
            assert_eq!(
                got.map(|t| target.get(t)),
                want,
                "seed {seed}: refine {} by {}",
                low.render(),
                ann.render()
            );
            // Unchanged means the same reference.
            if want.as_ref() == Some(&low) {
                assert_eq!(got, Some(low_ref), "seed {seed}");
            }
            // A copy is the annotated type.
            let copied = refiner.copy(&mut target, ann_ref);
            assert_eq!(target.get(copied), ann, "seed {seed}: copy");
        }
    }
}
