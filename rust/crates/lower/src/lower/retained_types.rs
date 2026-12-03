//! The lowerer's per-def type caches and its Go-type memo for the whole
//! lowering (#350 C4, cause 5).
//!
//! A def's parameter and result types as a caller sees them are kept as a
//! SOURCE ([`TySrc`]): a part of the def's declared signature spine (one
//! allocation per stored node for the whole lowering), a reference into the
//! def's body type table, or a small type built here (a row-polymorphic
//! `any`, a numeric shape applied, an erased lambda). No owned tree is
//! rebuilt from a body table to be kept. A reader asks for the Go type
//! ([`GoMemo`], against a module) or a shape bit ([`TySrc::is_fun`],
//! [`TySrc::app_name`]), or rebuilds the type for one use ([`TySrc::ty`])
//! and drops it.
//!
//! The Go types are derived from the one table and the spines: [`GoMemo`]
//! memoises them per (table, reference, module), per (spine leaf, module)
//! and per (def, slot, module) for the whole lowering, so a `Model` named by
//! N defs is mapped to Go once per module, not once per def.
use super::*;
use std::borrow::Cow;
use std::cell::RefCell;
use std::sync::Arc;

/// A type held for the whole lowering by the record field catalog
/// (`record_catalog`): borrowed from a type declaration, or owned.
pub(super) enum RetainedTy<'a> {
    Borrowed(&'a Ty),
    #[cfg_attr(not(test), allow(dead_code))]
    Shared(Arc<Ty>),
}
// Cloning a selected cache value copies only its immutable owner/reference.
impl Clone for RetainedTy<'_> {
    fn clone(&self) -> Self {
        match self {
            Self::Borrowed(t) => Self::Borrowed(*t),
            Self::Shared(t) => Self::Shared(Arc::clone(t)),
        }
    }
}
impl std::ops::Deref for RetainedTy<'_> {
    type Target = Ty;
    fn deref(&self) -> &Ty {
        match self {
            Self::Borrowed(ty) => ty,
            Self::Shared(ty) => ty,
        }
    }
}
impl PartialEq for RetainedTy<'_> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}
impl Eq for RetainedTy<'_> {}

/// Where a def's parameter or result type comes from.
pub(super) enum TySrc<'a> {
    /// A part of the def's declared signature spine.
    Part(&'a ty::SigPart),
    /// The type after the def's value parameters when the declared
    /// signature makes it a function: the spine's remaining arrows and its
    /// last part. Never rebuilt to be lowered.
    Spine(&'a ty::SigSpine),
    /// The def's own inferred type, by reference into its body table.
    Body(&'a BodyTypes, ty::tytable::TyRef),
    /// A type built by the lowerer (`any`, a numeric shape applied, an
    /// erased row-polymorphic lambda).
    Owned(Arc<Ty>),
}

impl Clone for TySrc<'_> {
    fn clone(&self) -> Self {
        match self {
            Self::Part(p) => Self::Part(p),
            Self::Spine(s) => Self::Spine(s),
            Self::Body(t, r) => Self::Body(t, *r),
            Self::Owned(t) => Self::Owned(Arc::clone(t)),
        }
    }
}

impl TySrc<'_> {
    /// The type, rebuilt when it is not held whole: drop it after use.
    pub(super) fn ty(&self) -> Cow<'_, Ty> {
        match self {
            Self::Part(p) => p.ty(),
            Self::Spine(s) => s.result(),
            Self::Body(t, r) => Cow::Owned(t.get_ref(*r)),
            Self::Owned(t) => Cow::Borrowed(&**t),
        }
    }

    /// Whether the type is a function, without rebuilding it.
    pub(super) fn is_fun(&self) -> bool {
        match self {
            Self::Part(p) => matches!(p.shared().map(|t| &**t), Some(Ty::Fun(..))),
            Self::Spine(_) => true,
            Self::Body(t, r) => matches!(t.table().view(*r), ty::tytable::View::Fun(..)),
            Self::Owned(t) => matches!(&**t, Ty::Fun(..)),
        }
    }

    /// Whether the type is a bare variable (or, with `error`, the error
    /// type), without rebuilding it.
    pub(super) fn is_var(&self, error: bool) -> bool {
        let leaf = |t: &Ty| matches!(t, Ty::Var(_)) || (error && matches!(t, Ty::Error));
        match self {
            Self::Part(p) => p.shared().is_some_and(|t| leaf(t)),
            Self::Spine(_) => false,
            Self::Body(t, r) => match t.table().view(*r) {
                ty::tytable::View::Var(_) => true,
                ty::tytable::View::Error => error,
                _ => false,
            },
            Self::Owned(t) => leaf(t),
        }
    }

    /// The nominal name at the head of the type, without rebuilding it.
    pub(super) fn app_name(&self) -> Option<&Name> {
        match self {
            Self::Part(p) => p.app_name(),
            Self::Spine(_) => None,
            Self::Body(t, r) => t.table().app_name(*r),
            Self::Owned(t) => match &**t {
                Ty::App(n, _) => Some(n),
                _ => None,
            },
        }
    }
}

/// Structural (#350 C4, F12): a body reference, a spine part and a built type
/// are equal when their types are, whichever holds them.
impl PartialEq for TySrc<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Body(a, r), Self::Body(b, s)) if a.shares_table(b) && r == s => true,
            (Self::Part(a), Self::Part(b)) if std::ptr::eq(*a, *b) => true,
            (Self::Spine(a), Self::Spine(b)) if std::ptr::eq(*a, *b) => true,
            (Self::Owned(a), Self::Owned(b)) if Arc::ptr_eq(a, b) => true,
            _ => *self.ty() == *other.ty(),
        }
    }
}
impl Eq for TySrc<'_> {}

pub(super) type ParamTypes<'a> = HashMap<DefId, Vec<TySrc<'a>>>;
pub(super) type ResultTypes<'a> = HashMap<DefId, TySrc<'a>>;

fn owned<'a>(ty: Ty) -> TySrc<'a> {
    TySrc::Owned(Arc::new(ty))
}

/// A built type derived from a body table, kept for the lowering: counted
/// in `body_rebuild_retained`.
fn owned_from_body<'a>(ty: Ty) -> TySrc<'a> {
    ty::counters::note_retained(&ty);
    owned(ty)
}

fn apply_numeric<'a>(shape: Option<&ty::numeric::NumericShape>, src: TySrc<'a>) -> TySrc<'a> {
    match shape {
        None | Some(ty::numeric::NumericShape::None) => src,
        Some(shape) => {
            let from_body = matches!(src, TySrc::Body(..));
            let t = shape.apply(&src.ty());
            if from_body {
                owned_from_body(t)
            } else {
                owned(t)
            }
        }
    }
}

/// The Go types of the lowering, memoised for every def (#350 C4): one map
/// per (body table, module) of the RECORD nodes (each rebuilt and resolved
/// once there, not once per def; the other nodes are mapped from their
/// children per def, as before, and dropped with the def), one per (spine
/// leaf or built type, module), one per (def, slot, module). A def slot
/// keeps the nominal names `collect_named` found in it, which a reader adds
/// to its def's `used_types`.
///
/// A body table is keyed by its address. Every table a key names belongs to
/// a def of the lowering, and the defs outlive the memo, so an address is
/// never reused while the memo lives. A leaf is keyed by its address and the
/// memo holds the `Arc`, so it cannot be reused either.
///
/// Every value is what `goty` computes for the type at the top level, where
/// no record is mid-resolution and there are no type parameters: a pure
/// function of the type, the env and the module, so a hit equals a fresh
/// call (the same rule as `TypeEnv::goty_cache`).
#[derive(Default)]
pub(super) struct GoMemo {
    modules: RefCell<HashMap<String, u32>>,
    records: RefCell<HashMap<(usize, u32), HashMap<ty::tytable::TyRef, GoTy>>>,
    leaves: RefCell<HashMap<(usize, u32), Leaf>>,
    defs: RefCell<HashMap<(DefId, u32, u32), Named>>,
}

/// A Go type and the nominal names in it.
pub(super) type Named = (GoTy, Arc<[String]>);

/// A materialised leaf, held so its address is not reused, and its Go type.
type Leaf = (Arc<Ty>, Named);

fn named(g: GoTy) -> Named {
    let mut names = Vec::new();
    collect_named(&g, &mut names);
    (g, names.into())
}

/// The slot of a def's result in [`GoMemo`]'s def map.
const RESULT_SLOT: u32 = u32::MAX;

impl GoMemo {
    /// A small id per module (`None`, no module, is `"\0"`, never a
    /// module name).
    fn module(&self, m: Option<&str>) -> u32 {
        let name = m.unwrap_or("\0");
        let mut mods = self.modules.borrow_mut();
        if let Some(i) = mods.get(name) {
            return *i;
        }
        let i = mods.len() as u32;
        mods.insert(name.to_string(), i);
        i
    }

    /// The Go type of the type at `r` in `types`' table, in `module`, with
    /// the caller's memo of the other nodes (one table and module per memo).
    pub(super) fn body_with(
        &self,
        env: &TypeEnv,
        types: &BodyTypes,
        r: ty::tytable::TyRef,
        module: Option<&str>,
        nodes: &mut HashMap<ty::tytable::TyRef, GoTy>,
    ) -> GoTy {
        let key = (types.table_id(), self.module(module));
        let mut records = std::mem::take(self.records.borrow_mut().entry(key).or_default());
        let g =
            crate::goty::sky_ty_ref_to_go_with(types.table(), r, env, module, nodes, &mut records);
        *self
            .records
            .borrow_mut()
            .get_mut(&key)
            .expect("entry made above") = records;
        g
    }

    /// [`GoMemo::body_with`] with a memo of its own.
    pub(super) fn body(
        &self,
        env: &TypeEnv,
        types: &BodyTypes,
        r: ty::tytable::TyRef,
        module: Option<&str>,
    ) -> Named {
        named(self.body_with(env, types, r, module, &mut HashMap::new()))
    }

    /// The Go type of a materialised leaf (a spine leaf or a built type),
    /// in `module`.
    pub(super) fn leaf(&self, env: &TypeEnv, t: &Arc<Ty>, module: Option<&str>) -> Named {
        let key = (Arc::as_ptr(t) as usize, self.module(module));
        if let Some((_, hit)) = self.leaves.borrow().get(&key) {
            return hit.clone();
        }
        let v = named(sky_ty_to_go_in(t, env, module));
        self.leaves
            .borrow_mut()
            .insert(key, (Arc::clone(t), v.clone()));
        v
    }

    /// The Go type of a spine part, in `module`: its leaves from the memo,
    /// a split part composed from them.
    pub(super) fn part(&self, env: &TypeEnv, p: &ty::SigPart, module: Option<&str>) -> Named {
        match p {
            ty::SigPart::Shared(t) => self.leaf(env, t, module),
            _ => named(crate::goty::sig_part_to_go(p, env, module, &mut |t| {
                self.leaf(env, t, module).0
            })),
        }
    }

    /// The Go type of `src`, in `module`.
    pub(super) fn src(&self, env: &TypeEnv, src: &TySrc<'_>, module: Option<&str>) -> Named {
        match src {
            TySrc::Part(p) => self.part(env, p, module),
            TySrc::Spine(s) => {
                // `p0 -> … -> last` maps arrow by arrow, as `go_ty` does.
                let mut g = self.part(env, s.last(), module).0;
                for p in s.result_params().iter().rev() {
                    ty::counters::GOTY_NODES.bump();
                    g = GoTy::Func(vec![self.part(env, p, module).0], Box::new(g));
                }
                named(g)
            }
            TySrc::Body(t, r) => self.body(env, t, *r, module),
            TySrc::Owned(t) => self.leaf(env, t, module),
        }
    }

    /// The Go type of def `d`'s parameter `i` (or its result, `None`) from
    /// `src`, in `module`, memoised per def.
    pub(super) fn def_slot(
        &self,
        env: &TypeEnv,
        d: DefId,
        slot: Option<usize>,
        src: &TySrc<'_>,
        module: Option<&str>,
    ) -> Named {
        let key = (
            d,
            slot.map_or(RESULT_SLOT, |i| i as u32),
            self.module(module),
        );
        if let Some(hit) = self.defs.borrow().get(&key) {
            return hit.clone();
        }
        let v = self.src(env, src, module);
        self.defs.borrow_mut().insert(key, v.clone());
        v
    }
}

/// Row-polymorphism flags of a def (`row_poly_flags`) read from its body
/// table by reference: no parameter or result type is rebuilt. `collides`
/// gets the reference of a position whose open row the TUPLE rule may flag.
pub(super) fn row_poly_flags_ref(
    body: &Body,
    types: &BodyTypes,
    collides: &mut dyn FnMut(ty::tytable::TyRef) -> bool,
) -> (Vec<bool>, bool) {
    let params: Vec<Option<ty::tytable::TyRef>> = body
        .params
        .iter()
        .map(|p| match &body.pats[*p] {
            Pattern::Var(id) => types.local_ref(*id),
            _ => None,
        })
        .collect();
    row_poly_positions_ref(types.table(), &params, types.result_ref(), collides)
}

/// [`row_poly_positions`] over table references (the same rules).
pub(super) fn row_poly_positions_ref(
    table: &ty::tytable::TyTable,
    params: &[Option<ty::tytable::TyRef>],
    result: Option<ty::tytable::TyRef>,
    collides: &mut dyn FnMut(ty::tytable::TyRef) -> bool,
) -> (Vec<bool>, bool) {
    use ty::tytable::View;
    let ext = |r: Option<ty::tytable::TyRef>| match r.map(|r| table.view(r)) {
        Some(View::Record(_, Some(n))) => Some(n.clone()),
        _ => None,
    };
    let result_exts: Vec<Name> = match result.map(|r| table.view(r)) {
        Some(View::Record(_, Some(n))) => vec![n.clone()],
        Some(View::Tuple(xs)) => xs.iter().filter_map(|x| ext(Some(*x))).collect(),
        _ => Vec::new(),
    };
    let mut old_counts: HashMap<Name, u32> = HashMap::new();
    for r in params.iter().copied().chain(std::iter::once(result)) {
        if let Some(n) = ext(r) {
            *old_counts.entry(n).or_insert(0) += 1;
        }
    }
    let mut new_counts: HashMap<Name, u32> = HashMap::new();
    for r in params.iter().copied() {
        if let Some(n) = ext(r) {
            *new_counts.entry(n).or_insert(0) += 1;
        }
    }
    for n in result_exts {
        *new_counts.entry(n).or_insert(0) += 1;
    }
    let old_shared = |n: &Name| old_counts.get(n).copied().unwrap_or(0) >= 2;
    let new_shared = |n: &Name| new_counts.get(n).copied().unwrap_or(0) >= 2;
    let pflags = params
        .iter()
        .map(|r| match (ext(*r), r) {
            (Some(n), Some(r)) => old_shared(&n) || (new_shared(&n) && collides(*r)),
            _ => false,
        })
        .collect();
    let rflag = ext(result).is_some_and(|n| old_shared(&n))
        || match result.map(|r| table.view(r)) {
            Some(View::Tuple(xs)) => xs
                .iter()
                .any(|x| ext(Some(*x)).is_some_and(|n| new_shared(&n)) && collides(*x)),
            _ => false,
        };
    (pflags, rflag)
}

pub(super) fn build_caches<'a>(
    defs: &'a BTreeMap<DefId, DefEntry>,
    env: &TypeEnv,
    record_fields: &RecordFields<'_>,
    memo: &GoMemo,
) -> (ParamTypes<'a>, ResultTypes<'a>) {
    // `collides` of the row-polymorphism rule: the Go type at the top level
    // with no module (`sky_ty_to_go`), as before #350 C4.
    let collides_in =
        |e: &DefEntry, r: ty::tytable::TyRef| match &memo.body(env, &e.types, r, None).0 {
            GoTy::Named(n, _) => goty_names_non_model_record(n, record_fields, env),
            _ => false,
        };
    let mut def_param_tys: ParamTypes<'_> = HashMap::new();
    for (d, e) in defs {
        // Prefer the DECLARED signature's param types (nominal, e.g.
        // `RetryPolicy e`) over the body-INFERRED local types. Independent
        // per-def inference of a record param that a body only field-updates
        // (`{ p | shouldRetry = … }`) produces a *subset* structural record
        // (`{ shouldRetry }`), which `sky_ty_to_go` renders as an anonymous
        // `struct{ ShouldRetry … }`. The caller then passes the full nominal
        // `RetryPolicy_R` and the boundary-coercion forces a
        // `rt.Coerce[struct{…}]` between a named struct and a different
        // anonymous struct — which `go build` rejects. Using the annotated
        // param type keeps both sides on the nominal `_R` type, so `from == to`
        // and the coercion elides (doc 07 §3 subset-record case).
        // The declared parameter types, one per value parameter: the
        // signature spine, whose shared sub-trees are one allocation for the
        // whole lowering (#350 P2d).
        let sig_ptys = e.sig.as_ref().map(|s| s.params());
        // Row-polymorphic params (row var shared param↔result) must present to
        // callers as `any` — matching the `any` Go signature `lower_def` emits —
        // so the caller widens its argument instead of coercing it DOWN to a
        // closed struct (which would drop the row-carried fields).
        let (rp_params, _rp_result) =
            row_poly_flags_ref(&e.body, &e.types, &mut |r| collides_in(e, r));
        let mut ptys = Vec::new();
        for (i, p) in e.body.params.iter().enumerate() {
            // Take the sig param type when it is concrete enough to be useful
            // (not a bare type variable — a rigid `msg`/`a` gives no more than
            // the inferred type and would erase to `any` anyway).
            let t = match sig_ptys.as_ref().and_then(|ps| ps.get(i)) {
                Some(st) if !st.is_var() => TySrc::Part(st),
                // Row-poly + no concrete annotation → `any`.
                _ if *rp_params.get(i).unwrap_or(&false) => owned(Ty::Var(Name::new("any"))),
                // The inferred type, by reference: never rebuilt to be kept.
                _ => match &e.body.pats[*p] {
                    Pattern::Var(lid) => match e.types.local_ref(*lid) {
                        Some(r) => TySrc::Body(&e.types, r),
                        None => owned(Ty::Var(Name::new("any"))),
                    },
                    _ => owned(Ty::Var(Name::new("any"))),
                },
            };
            // Keep the SECOND numeric application, including after a rewritten
            // signature; exact None is the only borrowed identity case.
            ptys.push(apply_numeric(e.numeric.signature.parameter(i), t));
        }
        def_param_tys.insert(*d, ptys);
    }
    // per-def result type — the callee's Go return type as seen by a caller (for
    // arg→param coercion of the return, partial-application closure return, and
    // Task-returning detection). MUST agree with the type `lower_def` actually
    // emits as the func's Go return: `lower_def` prefers the DECLARED sig result
    // (`sig_result_after`) when concrete over the body-inferred one. A body that
    // only field-updates its record param (`{ post | upvoters = … }`) infers a
    // *subset* open record (`{ Downvoters, Id, Upvoters | row }` → anon
    // `struct{…}`), but the func returns the annotated nominal (`State_Post_R`).
    // If `def_result_tys` reported the subset, a partial-app closure would be
    // typed `func(_p any) struct{…}` while its body returns the nominal — which
    // `go build` rejects (19-skyforum toggle map). Mirroring the sig-first rule
    // keeps both sides on the nominal `_R`. Bare-var / unannotated results fall
    // back to the body-inferred type, unchanged.
    let mut def_result_tys: ResultTypes<'_> = HashMap::new();
    for (d, e) in defs {
        // The spine's result is the signature after the def's value
        // parameters. A function type is kept as the spine's parts, never
        // rebuilt.
        let sig_ret: Option<TySrc<'_>> = e.sig.as_ref().map(|s| {
            if s.result_is_fun() {
                TySrc::Spine(s)
            } else {
                TySrc::Part(s.last())
            }
        });
        let (_rp_params, rp_result) =
            row_poly_flags_ref(&e.body, &e.types, &mut |r| collides_in(e, r));
        let body_result = || e.types.result_ref().map(|r| TySrc::Body(&e.types, r));
        let t = match sig_ret {
            Some(st) if !st.is_var(false) => Some(st),
            // Row-poly result + no concrete annotation → `any` (matches the `any`
            // Go return `lower_def` emits + the reflective `rt.RecordUpdate` body).
            _ if rp_result => Some(owned(Ty::Var(Name::new("any")))),
            // A row-polymorphic lambda CAF presents its erased function type —
            // the same one `lower_def` emits (see `caf_lambda_row_poly_ty`).
            None => caf_lambda_row_poly_ty(&e.body, &e.types)
                .map(owned_from_body)
                .or_else(body_result),
            _ => body_result(),
        };
        if let Some(t) = t {
            let t = apply_numeric(e.numeric.signature.result_after(e.body.params.len()), t);
            def_result_tys.insert(*d, t);
        }
    }
    // A zero-parameter ALIAS of another def (`alias2 = (add2)`) whose own
    // per-def inference could not see the target's type (an unannotated target
    // reads back as a bare var) takes the TARGET's result type. `lower_def`
    // already emits the alias with the target's Go func type (recovered from the
    // lowered body), so a caller that read the bare var saw `any` and emitted a
    // curried call on it (`Main_alias2()(3)(4)`) that `go build` rejects while
    // `sky check` passed. Iterated so an alias of an alias resolves too.
    for _ in 0..8 {
        let mut changed = false;
        for (d, e) in defs {
            if !e.body.params.is_empty() || e.sig.is_some() {
                continue;
            }
            let Some(root) = e.body.root else { continue };
            let Expr::Var(Res::Def(target)) = &e.body.exprs[root] else {
                continue;
            };
            let own_unresolved = match def_result_tys.get(d) {
                None => true,
                Some(t) => t.is_var(true),
            };
            if !own_unresolved || target == d {
                continue;
            }
            if let Some(tt) = def_result_tys.get(target).cloned() {
                if !tt.is_var(true) && def_result_tys.get(d) != Some(&tt) {
                    def_result_tys.insert(*d, tt);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    (def_param_tys, def_result_tys)
}
#[cfg(test)]
fn owned_signature_parameters(sig: &Ty) -> Vec<Ty> {
    let mut out = Vec::new();
    let mut current = sig;
    while let Ty::Fun(a, b) = current {
        out.push((**a).clone());
        current = b;
    }
    out
}

/// The pre-#350 caches, from each def's WHOLE owned signature (`whole`, the
/// world's scheme with the def's numeric shape applied): the oracle the
/// spine-based caches must equal.
#[cfg(test)]
fn legacy_caches(
    defs: &BTreeMap<DefId, DefEntry>,
    whole: &HashMap<DefId, Ty>,
    env: &TypeEnv,
    record_fields: &RecordFields<'_>,
) -> (HashMap<DefId, Vec<Ty>>, HashMap<DefId, Ty>) {
    let mut def_param_tys: HashMap<DefId, Vec<Ty>> = HashMap::new();
    for (d, e) in defs {
        // Prefer the DECLARED signature's param types (nominal, e.g.
        // `RetryPolicy e`) over the body-INFERRED local types. Independent
        // per-def inference of a record param that a body only field-updates
        // (`{ p | shouldRetry = … }`) produces a *subset* structural record
        // (`{ shouldRetry }`), which `sky_ty_to_go` renders as an anonymous
        // `struct{ ShouldRetry … }`. The caller then passes the full nominal
        // `RetryPolicy_R` and the boundary-coercion forces a
        // `rt.Coerce[struct{…}]` between a named struct and a different
        // anonymous struct — which `go build` rejects. Using the annotated
        // param type keeps both sides on the nominal `_R` type, so `from == to`
        // and the coercion elides (doc 07 §3 subset-record case).
        let sig_ptys = whole.get(d).map(owned_signature_parameters);
        // Row-polymorphic params (row var shared param↔result) must present to
        // callers as `any` — matching the `any` Go signature `lower_def` emits —
        // so the caller widens its argument instead of coercing it DOWN to a
        // closed struct (which would drop the row-carried fields).
        let collides = |t: &Ty| match &sky_ty_to_go(t, &env) {
            GoTy::Named(n, _) => goty_names_non_model_record(n, &record_fields, &env),
            _ => false,
        };
        let (rp_params, _rp_result) = row_poly_flags(&e.body, &e.types, &collides);
        let mut ptys = Vec::new();
        for (i, p) in e.body.params.iter().enumerate() {
            let inferred = || match &e.body.pats[*p] {
                Pattern::Var(lid) => e.types.local(*lid).unwrap_or(Ty::Var(Name::new("any"))),
                _ => Ty::Var(Name::new("any")),
            };
            // Take the sig param type when it is concrete enough to be useful
            // (not a bare type variable — a rigid `msg`/`a` gives no more than
            // the inferred type and would erase to `any` anyway).
            let t = match sig_ptys.as_ref().and_then(|ps| ps.get(i)) {
                Some(st) if !matches!(st, Ty::Var(_)) => st.clone(),
                // Row-poly + no concrete annotation → `any`.
                _ if *rp_params.get(i).unwrap_or(&false) => Ty::Var(Name::new("any")),
                _ => inferred(),
            };
            let t = e
                .numeric
                .signature
                .parameter(i)
                .map_or_else(|| t.clone(), |shape| shape.apply(&t));
            ptys.push(t);
        }
        def_param_tys.insert(*d, ptys);
    }
    // per-def result type — the callee's Go return type as seen by a caller (for
    // arg→param coercion of the return, partial-application closure return, and
    // Task-returning detection). MUST agree with the type `lower_def` actually
    // emits as the func's Go return: `lower_def` prefers the DECLARED sig result
    // (`sig_result_after`) when concrete over the body-inferred one. A body that
    // only field-updates its record param (`{ post | upvoters = … }`) infers a
    // *subset* open record (`{ Downvoters, Id, Upvoters | row }` → anon
    // `struct{…}`), but the func returns the annotated nominal (`State_Post_R`).
    // If `def_result_tys` reported the subset, a partial-app closure would be
    // typed `func(_p any) struct{…}` while its body returns the nominal — which
    // `go build` rejects (19-skyforum toggle map). Mirroring the sig-first rule
    // keeps both sides on the nominal `_R`. Bare-var / unannotated results fall
    // back to the body-inferred type, unchanged.
    let mut def_result_tys: HashMap<DefId, Ty> = HashMap::new();
    for (d, e) in defs {
        let sig_ret = whole
            .get(d)
            .map(|s| sig_result_after(s, e.body.params.len()));
        let collides = |t: &Ty| match &sky_ty_to_go(t, &env) {
            GoTy::Named(n, _) => goty_names_non_model_record(n, &record_fields, &env),
            _ => false,
        };
        let (_rp_params, rp_result) = row_poly_flags(&e.body, &e.types, &collides);
        let t = match sig_ret {
            Some(st) if !matches!(st, Ty::Var(_)) => Some(st),
            // Row-poly result + no concrete annotation → `any` (matches the `any`
            // Go return `lower_def` emits + the reflective `rt.RecordUpdate` body).
            _ if rp_result => Some(Ty::Var(Name::new("any"))),
            // A row-polymorphic lambda CAF presents its erased function type —
            // the same one `lower_def` emits (see `caf_lambda_row_poly_ty`).
            None => caf_lambda_row_poly_ty(&e.body, &e.types).or_else(|| e.types.result()),
            _ => e.types.result(),
        };
        if let Some(t) = t {
            let t = e
                .numeric
                .signature
                .result_after(e.body.params.len())
                .map_or_else(|| t.clone(), |shape| shape.apply(&t));
            def_result_tys.insert(*d, t);
        }
    }
    // A zero-parameter ALIAS of another def (`alias2 = (add2)`) whose own
    // per-def inference could not see the target's type (an unannotated target
    // reads back as a bare var) takes the TARGET's result type. `lower_def`
    // already emits the alias with the target's Go func type (recovered from the
    // lowered body), so a caller that read the bare var saw `any` and emitted a
    // curried call on it (`Main_alias2()(3)(4)`) that `go build` rejects while
    // `sky check` passed. Iterated so an alias of an alias resolves too.
    for _ in 0..8 {
        let mut changed = false;
        for (d, e) in defs {
            if !e.body.params.is_empty() || e.sig.is_some() {
                continue;
            }
            let Some(root) = e.body.root else { continue };
            let Expr::Var(Res::Def(target)) = &e.body.exprs[root] else {
                continue;
            };
            let own_unresolved = match def_result_tys.get(d) {
                None => true,
                Some(Ty::Var(_)) | Some(Ty::Error) => true,
                Some(_) => false,
            };
            if !own_unresolved || target == d {
                continue;
            }
            if let Some(tt) = def_result_tys.get(target).cloned() {
                if !matches!(tt, Ty::Var(_) | Ty::Error) && def_result_tys.get(d) != Some(&tt) {
                    def_result_tys.insert(*d, tt);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    (def_param_tys, def_result_tys)
}

#[cfg(test)]
#[derive(Debug)]
pub(super) struct Snapshot {
    name: String,
    /// The address of each spine parameter and of the spine result: equal
    /// addresses are one allocation, shared across defs.
    spine_param_ptrs: Vec<usize>,
    spine_result_ptr: Option<usize>,
    /// The address of each parameter of the arrows after the def's value
    /// parameters (a point-free def's whole signature).
    spine_result_param_ptrs: Vec<usize>,
    /// The cached result is the def's spine, not a built type.
    result_is_spine: bool,
    /// The leaves of every part of the spine, in order.
    spine_leaf_ptrs: Vec<usize>,
    cache_param_identity: Vec<bool>,
    cache_result_identity: bool,
    parameter_owned: Vec<bool>,
    result_owned: bool,
    /// The cached result is a reference into the def's body table.
    result_body: bool,
    numeric_rewrite: bool,
    signature_present: bool,
    source_parameter_widths: Vec<usize>,
    parameters: Vec<Ty>,
    result: Option<Ty>,
    initially_unresolved: bool,
    alias_target: Option<String>,
    alias_identity: bool,
}

/// The address a cached result points at: its part, its spine, its body
/// reference's table, or its built type.
#[cfg(test)]
fn result_address(r: &TySrc<'_>) -> (usize, Option<ty::tytable::TyRef>) {
    match r {
        TySrc::Part(p) => (*p as *const ty::SigPart as usize, None),
        TySrc::Spine(s) => (*s as *const ty::SigSpine as usize, None),
        TySrc::Body(t, r) => (t.table_id(), Some(*r)),
        TySrc::Owned(t) => (Arc::as_ptr(t) as usize, None),
    }
}

/// The addresses of every leaf of a spine part, in order.
#[cfg(test)]
fn leaf_ptrs(p: &ty::SigPart, out: &mut Vec<usize>) {
    match p {
        ty::SigPart::Shared(t) => out.push(Arc::as_ptr(t) as usize),
        ty::SigPart::Tuple(xs) | ty::SigPart::App(_, xs) => {
            xs.iter().for_each(|x| leaf_ptrs(x, out))
        }
    }
}

/// The address of a spine part's leaf (`0` for a split part).
#[cfg(test)]
fn part_ptr(p: &ty::SigPart) -> usize {
    p.shared().map_or(0, |t| Arc::as_ptr(t) as usize)
}

#[cfg(test)]
fn refs(sig: &Ty) -> Vec<&Ty> {
    let mut out = Vec::new();
    let mut current = sig;
    while let Ty::Fun(a, b) = current {
        out.push(&**a);
        current = b;
    }
    out
}
#[cfg(test)]
fn after(sig: &Ty, n: usize) -> &Ty {
    let mut current = sig;
    for _ in 0..n {
        if let Ty::Fun(_, b) = current {
            current = b;
        } else {
            break;
        }
    }
    current
}

/// Test-only, direct callback inspection of the ACTUAL production cache path.
/// No TLS, pointer mutation, private app fixture or alternate lowerer is used.
#[cfg(test)]
pub(super) fn inspect(
    typer: &Typer<'_>,
    defs: &BTreeMap<DefId, DefEntry>,
    params: &ParamTypes<'_>,
    results: &ResultTypes<'_>,
    env: &TypeEnv,
    fields: &RecordFields<'_>,
) -> Vec<Snapshot> {
    // The whole owned signature of each def, as the lowerer held it before
    // the spine (#350 P2d): the world's scheme with the numeric shape.
    let whole: HashMap<DefId, Ty> = defs
        .iter()
        .filter_map(|(d, e)| {
            typer
                .value_sig(*d)
                .map(|s| (*d, e.numeric.signature.apply(&s.ty)))
        })
        .collect();
    let (old_params, old_results) = legacy_caches(defs, &whole, env, fields);
    assert_eq!(params.len(), old_params.len());
    assert_eq!(results.len(), old_results.len());
    let mut snapshots = Vec::new();
    for (d, e) in defs {
        let actual_params = &params[d];
        let expected_params = &old_params[d];
        assert_eq!(
            actual_params.len(),
            expected_params.len(),
            "parameter count {}",
            e.name
        );
        for (actual, expected) in actual_params.iter().zip(expected_params) {
            assert_eq!(&*actual.ty(), expected, "parameter value {}", e.name);
        }
        assert_eq!(
            results.get(d).map(|t| t.ty().into_owned()).as_ref(),
            old_results.get(d),
            "result value {}",
            e.name
        );
        // A result held as spine parts or as a body reference equals the
        // same type held whole, in either order (F12), and answers the shape
        // questions without a rebuild.
        if let Some(r) = results.get(d) {
            let built = TySrc::Owned(Arc::new(r.ty().into_owned()));
            assert!(*r == built && built == *r, "result equality {}", e.name);
            assert_eq!(r.is_fun(), matches!(&*r.ty(), Ty::Fun(..)), "{}", e.name);
            assert_eq!(
                r.is_var(true),
                matches!(&*r.ty(), Ty::Var(_) | Ty::Error),
                "{}",
                e.name
            );
            assert_eq!(
                r.app_name(),
                match &*r.ty() {
                    Ty::App(n, _) => Some(n),
                    _ => None,
                },
                "{}",
                e.name
            );
            // The Go type read from the source equals the Go type of the
            // rebuilt type, in the def's module and in none.
            let memo = GoMemo::default();
            for m in [None, Some(e.module_name.as_str())] {
                assert_eq!(
                    memo.src(env, r, m).0,
                    crate::goty::sky_ty_to_go_in(&r.ty(), env, m),
                    "result Go type {}",
                    e.name
                );
            }
        }
        for p in actual_params {
            let memo = GoMemo::default();
            for m in [None, Some(e.module_name.as_str())] {
                assert_eq!(
                    memo.src(env, p, m).0,
                    crate::goty::sky_ty_to_go_in(&p.ty(), env, m),
                    "parameter Go type {}",
                    e.name
                );
            }
        }
        // The spine is the whole signature read in parts.
        let world_ty = whole.get(d);
        assert_eq!(e.sig.is_some(), world_ty.is_some(), "signature {}", e.name);
        if let (Some(spine), Some(w)) = (&e.sig, world_ty) {
            let n = e.body.params.len();
            let want: Vec<&Ty> = refs(w).into_iter().take(n).collect();
            let got: Vec<Ty> = spine.params().iter().map(|p| p.ty().into_owned()).collect();
            assert_eq!(
                got.iter().collect::<Vec<_>>(),
                want,
                "spine parameters {}",
                e.name
            );
            assert_eq!(&*spine.result(), after(w, n), "spine result {}", e.name);
            assert_eq!(
                spine.result_is_fun(),
                matches!(after(w, n), Ty::Fun(..)),
                "spine result shape {}",
                e.name
            );
            assert_eq!(spine.arrows(), refs(w).len(), "spine arrows {}", e.name);
        }
        let sig_params: Vec<&ty::SigPart> = e
            .sig
            .as_ref()
            .map(|s| s.params().iter().collect())
            .unwrap_or_default();
        let alias = match e.body.root.map(|r| &e.body.exprs[r]) {
            Some(Expr::Var(Res::Def(target))) => Some(*target),
            _ => None,
        };
        let source_params = world_ty.map(refs).unwrap_or_default();
        snapshots.push(Snapshot {
            name: e.name.clone(),
            spine_param_ptrs: e
                .sig
                .as_ref()
                .map(|s| s.params().iter().map(part_ptr).collect())
                .unwrap_or_default(),
            spine_result_ptr: e.sig.as_ref().map(|s| part_ptr(s.last())),
            spine_result_param_ptrs: e
                .sig
                .as_ref()
                .map(|s| {
                    s.result_params().iter().map(part_ptr).collect()
                })
                .unwrap_or_default(),
            result_is_spine: matches!(results.get(d), Some(TySrc::Spine(_))),
            spine_leaf_ptrs: e
                .sig
                .as_ref()
                .map(|s| {
                    let mut out = Vec::new();
                    s.params()
                        .iter()
                        .chain(s.result_params())
                        .chain(std::iter::once(s.last()))
                        .for_each(|p| leaf_ptrs(p, &mut out));
                    out
                })
                .unwrap_or_default(),
            cache_param_identity: actual_params
                .iter()
                .zip(&sig_params)
                .map(|(a, b)| matches!(a, TySrc::Part(p) if std::ptr::eq(*p, *b)))
                .collect(),
            cache_result_identity: match (results.get(d), &e.sig) {
                (Some(TySrc::Spine(a)), Some(b)) => std::ptr::eq(*a, b),
                (Some(TySrc::Part(a)), Some(b)) if !b.result_is_fun() => {
                    std::ptr::eq(*a, b.last())
                }
                _ => false,
            },
            parameter_owned: actual_params
                .iter()
                .map(|t| matches!(t, TySrc::Owned(_)))
                .collect(),
            result_owned: results
                .get(d)
                .is_some_and(|t| matches!(t, TySrc::Owned(_))),
            result_body: results
                .get(d)
                .is_some_and(|t| matches!(t, TySrc::Body(..))),
            numeric_rewrite: !matches!(e.numeric.signature, ty::numeric::NumericShape::None),
            signature_present: e.sig.is_some(),
            source_parameter_widths: source_params
                .iter()
                .map(|t| match t {
                    Ty::Record(xs, None) => xs.len(),
                    _ => 0,
                })
                .collect(),
            parameters: actual_params.iter().map(|t| t.ty().into_owned()).collect(),
            result: results.get(d).map(|t| t.ty().into_owned()),
            initially_unresolved: match e.types.result_ref() {
                None => true,
                Some(r) => matches!(
                    e.types.table().view(r),
                    ty::tytable::View::Var(_) | ty::tytable::View::Error
                ),
            },
            alias_target: alias.and_then(|t| defs.get(&t).map(|e| e.name.clone())),
            alias_identity: alias.is_some_and(|t| matches!((results.get(d), results.get(&t)), (Some(a), Some(b)) if result_address(a) == result_address(b))),
        });
    }
    snapshots
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::FileId;
    use hir::SourceDb;

    const WIDTH: usize = 96;
    fn source() -> String {
        let fields = (0..WIDTH)
            .map(|i| format!("f{i} : Int"))
            .collect::<Vec<_>>()
            .join(", ");
        let values = (0..WIDTH)
            .map(|i| format!("f{i} = {i}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("module Main exposing (..)\ntype alias Model = {{ {fields} }}\nretainModel : Model -> Model\nretainModel m = m\nblank : Model\nblank = {{ {values} }}\nunannotatedModel = {{ {values} }}\nmodelAlias = unannotatedModel\naliasAgain = modelAlias\nnumericKeep : number -> number\nnumericKeep x = x + 1\ninferredPlus x = x + 1\nrowModify r = {{ r | f0 = 1 }}\nrowAnnotated : {{ r | f0 : Int }} -> {{ r | f0 : Int }}\nrowAnnotated r = {{ r | f0 = 2 }}\nrowCaf = \\r -> {{ r | f0 = 3 }}\npointFree : Model -> {{ out : Int }}\npointFree = \\m -> {{ out = m.f0 }}\ntupleOut : Model -> ( Model, {{ out : Int }} )\ntupleOut m = ( m, {{ out = m.f0 }} )\nmaybePair : Maybe ( Model, Int ) -> Int\nmaybePair p = 0\nmain = {{ tup = tupleOut blank, mp = maybePair Nothing, pf = pointFree, model = retainModel aliasAgain, blank = blank, number = numericKeep 1, inferred = inferredPlus 2, rowFn = rowModify, taggedFn = rowAnnotated, cafFn = rowCaf }}\n")
    }
    fn capture() -> Vec<Snapshot> {
        let src = source();
        let parsed = syntax::parse(&src, FileId(0));
        assert!(
            parsed.errors().is_empty() && parsed.error_node_count() == 0,
            "public fixture parses"
        );
        let mut db = SourceDb::new();
        let module = db.add_module("Main", parsed);
        let checked = ty::check_modules(&db, &[module]);
        assert_eq!(
            (checked.type_errors, checked.name_errors),
            (0, 0),
            "fixture must really typecheck: {:?}",
            checked.diagnostics
        );
        let mut observations = None;
        let mut observer = |rows| observations = Some(rows);
        let out = super::super::lower_program_impl(
            &db,
            module,
            &LowerConfig::default(),
            Some(&mut observer),
            None,
            false,
        );
        assert!(
            out.entry_ok && out.errors.is_empty(),
            "fixture really lowers: {:?}",
            out.errors
        );
        observations.expect("actual production cache path inspected")
    }
    fn named<'a>(rows: &'a [Snapshot], name: &str) -> &'a Snapshot {
        rows.iter().find(|r| r.name == name).expect(name)
    }
    #[test]
    fn wide_model_signature_subtrees_and_caches_share_authoritative_allocations() {
        let rows = capture();
        let keep = named(&rows, "retainModel");
        assert_eq!(
            keep.source_parameter_widths,
            [WIDTH],
            "wide Model premise must hold"
        );
        assert!(!keep.numeric_rewrite);
        assert_eq!(keep.parameters.len(), 1);
        assert!(matches!(&keep.parameters[0],Ty::Record(fs,None) if fs.len()==WIDTH));
        assert!(matches!(&keep.result,Some(Ty::Record(fs,None)) if fs.len()==WIDTH));
        // The caches borrow the spine: no copy per cache.
        assert_eq!(keep.cache_param_identity, [true]);
        assert!(keep.cache_result_identity);
        // Real sharing (#350 P2d): `Model -> Model` reads ONE materialised
        // `Model` for its parameter and its result, and `blank : Model`, a
        // different def, reads that same allocation. A lowerer that rebuilt
        // each signature (or each part of it) would give three.
        let model = keep.spine_param_ptrs[0];
        assert_eq!(
            keep.spine_result_ptr,
            Some(model),
            "param and result are one Model"
        );
        let blank = named(&rows, "blank");
        assert!(blank.signature_present);
        assert_eq!(
            blank.spine_result_ptr,
            Some(model),
            "two defs share one Model"
        );
        // A numeric shape rewrites its own signature: never the shared one.
        let numeric = named(&rows, "numericKeep");
        assert!(!numeric.spine_param_ptrs.contains(&model));
        // A point-free def (no value parameter) returns its whole
        // signature, `Model -> { out : Int }`. Its cached result is the
        // spine's parts, whose `Model` is the same allocation: no copy of
        // `Model` is built for it (#350).
        let pf = named(&rows, "pointFree");
        assert!(pf.signature_present && pf.parameters.is_empty());
        assert!(pf.result_is_spine && !pf.result_owned);
        assert!(pf.cache_result_identity);
        assert_eq!(
            pf.spine_result_param_ptrs,
            [model],
            "point-free Model shared"
        );
        assert!(
            matches!(&pf.result, Some(Ty::Fun(a, b)) if matches!(&**a, Ty::Record(fs, None) if fs.len() == WIDTH) && matches!(&**b, Ty::Record(fs, None) if fs.len() == 1))
        );
    }
    /// A tuple result and an application parameter over `Model` are split
    /// parts whose `Model` leaf is the one shared allocation (#350 C4); their
    /// Go types, composed from the leaves, equal the Go types of the rebuilt
    /// types (checked for every def by `inspect`).
    #[test]
    fn tuple_and_application_parts_share_model() {
        let rows = capture();
        let model = named(&rows, "retainModel").spine_param_ptrs[0];
        let tuple = named(&rows, "tupleOut");
        assert_eq!(tuple.spine_param_ptrs, [model]);
        // A split part has no single leaf.
        assert_eq!(tuple.spine_result_ptr, Some(0));
        assert!(tuple.cache_result_identity && !tuple.result_owned);
        assert!(
            matches!(&tuple.result, Some(Ty::Tuple(xs)) if matches!(&xs[0], Ty::Record(fs, None) if fs.len() == WIDTH))
        );
        // `Model -> ( Model, { out : Int } )`: both `Model`s are the shared one.
        assert_eq!(tuple.spine_leaf_ptrs.len(), 3);
        assert_eq!(tuple.spine_leaf_ptrs[0], model);
        assert_eq!(tuple.spine_leaf_ptrs[1], model);
        let pair = named(&rows, "maybePair");
        assert_eq!(pair.spine_param_ptrs, [0]);
        // `Maybe ( Model, Int ) -> Int`: the `Model` leaf is shared too.
        assert_eq!(pair.spine_leaf_ptrs[0], model);
        assert_eq!(pair.cache_param_identity, [true]);
    }

    #[test]
    fn alias_fixpoint_shares_selected_result_without_borrowing_mutable_map_entries() {
        let rows = capture();
        let origin = named(&rows, "unannotatedModel");
        assert!(
            !origin.signature_present && origin.result_body && !origin.result_owned,
            "alias source is the inferred type by reference, not an owned copy"
        );
        for (name, target) in [
            ("modelAlias", "unannotatedModel"),
            ("aliasAgain", "modelAlias"),
        ] {
            let row = named(&rows, name);
            assert!(!row.signature_present, "unannotated alias premise");
            assert!(
                row.initially_unresolved,
                "alias must actually need the existing fixpoint"
            );
            assert_eq!(row.alias_target.as_deref(), Some(target));
            assert!(matches!(&row.result,Some(Ty::Record(fs,None)) if fs.len()==WIDTH));
            assert!(
                row.alias_identity,
                "alias cloned a complete selected result"
            );
        }
    }
    #[test]
    fn numeric_inferred_row_and_caf_decisions_match_complete_owned_oracle() {
        let rows = capture();
        let numeric = named(&rows, "numericKeep");
        assert!(numeric.numeric_rewrite && numeric.signature_present);
        assert_eq!(numeric.parameter_owned, [true]);
        assert!(numeric.result_owned);
        assert!(matches!(&numeric.parameters[0],Ty::Var(n) if n.as_str()=="__sky_numeric"));
        assert!(matches!(&numeric.result,Some(Ty::Var(n)) if n.as_str()=="__sky_numeric"));
        let inferred = named(&rows, "inferredPlus");
        assert!(!inferred.signature_present);
        // The inferred types are read by reference into the def's table:
        // no owned copy is kept for the lowering (#350 C4).
        assert_eq!(inferred.parameter_owned, [false]);
        assert!(!inferred.result_owned && inferred.result_body);
        let row = named(&rows, "rowModify");
        assert!(!row.signature_present);
        assert!(matches!(&row.parameters[0],Ty::Var(n) if n.as_str()=="any"));
        assert!(matches!(&row.result,Some(Ty::Var(n)) if n.as_str()=="any"));
        assert!(row.result_owned && row.parameter_owned == [true]);
        let annotated = named(&rows, "rowAnnotated");
        assert!(annotated.signature_present);
        assert!(matches!(&annotated.parameters[0], Ty::Record(_, Some(_))));
        assert!(matches!(&annotated.result, Some(Ty::Record(_, Some(_)))));
        let caf = named(&rows, "rowCaf");
        assert!(!caf.signature_present && caf.result_owned);
        assert!(
            matches!(&caf.result,Some(Ty::Fun(a,b)) if matches!(&**a,Ty::Var(n) if n.as_str()=="any") && matches!(&**b,Ty::Var(n) if n.as_str()=="any"))
        );
    }

    #[test]
    fn alias_progress_equality_ignores_ownership_variants_and_distinct_owners() {
        let value = Ty::Record(
            vec![(
                Name::new("nested"),
                Ty::Tuple(vec![Ty::app("Int", vec![]), Ty::app("String", vec![])]),
            )],
            None,
        );
        let leaf = ty::SigPart::Shared(Arc::new(value.clone()));
        let part = TySrc::Part(&leaf);
        let first = TySrc::Owned(Arc::new(value.clone()));
        let second = TySrc::Owned(Arc::new(value.clone()));
        assert!(
            part == first && first == second && second == part,
            "alias progress must use structural Ty equality across owners"
        );
        // A split part equals the same type held as one leaf (F12).
        let pair = Ty::Tuple(vec![value.clone(), Ty::Unit]);
        let split = ty::SigPart::Tuple(
            vec![
                ty::SigPart::Shared(Arc::new(value.clone())),
                ty::SigPart::Shared(Arc::new(Ty::Unit)),
            ]
            .into(),
        );
        let whole = ty::SigPart::Shared(Arc::new(pair.clone()));
        assert!(split == whole && whole == split);
        assert!(TySrc::Part(&split) == TySrc::Owned(Arc::new(pair)));
        let mut selected = HashMap::new();
        selected.insert(DefId(0), part);
        let target = second;
        assert!(
            selected.get(&DefId(0)) == Some(&target),
            "equal target must not appear to make fixpoint progress"
        );
        let different = TySrc::Owned(Arc::new(Ty::var("different")));
        assert!(selected.get(&DefId(0)) != Some(&different));
    }
}
