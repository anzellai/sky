//! Retained immutable lowering types; numeric and row decisions stay explicit.
use super::*;
use std::ops::Deref;
use std::sync::Arc;

pub(super) enum RetainedTy<'a> {
    Borrowed(&'a Ty),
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
impl Deref for RetainedTy<'_> {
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

/// A def's result type as a caller sees it (`def_result_tys`): a retained
/// type, or, when the def returns a function and its signature declares it,
/// the parts of the def's signature spine (#350). No function type is built
/// for the spine: a point-free def (`stampK = \m -> …`) would otherwise hold
/// a copy of every parameter type, `Model` included, for the whole lowering.
/// A reader peels arrows from the parts ([`RetainedResult::arrow_parts`]),
/// asks for the shape ([`RetainedResult::is_fun`],
/// [`RetainedResult::app_name`]), or rebuilds the type for one use
/// ([`RetainedResult::ty`]) and drops it.
#[derive(Clone)]
pub(super) enum RetainedResult<'a> {
    Ty(RetainedTy<'a>),
    /// The arrows after the def's value parameters and the type after the
    /// last arrow: [`ty::SigSpine::result_params`] and [`ty::SigSpine::last`].
    /// Only for a spine whose result is a function.
    Spine(&'a ty::SigSpine),
}
impl RetainedResult<'_> {
    /// The type. Borrowed, except for a [`RetainedResult::Spine`], whose
    /// function type is rebuilt from its parts: drop it after use.
    pub(super) fn ty(&self) -> std::borrow::Cow<'_, Ty> {
        match self {
            Self::Ty(t) => std::borrow::Cow::Borrowed(&**t),
            Self::Spine(s) => s.result(),
        }
    }

    /// Whether the type is a function, without rebuilding it.
    pub(super) fn is_fun(&self) -> bool {
        match self {
            Self::Ty(t) => matches!(&**t, Ty::Fun(..)),
            Self::Spine(_) => true,
        }
    }

    /// The type itself when it is not a spine (a spine is a function).
    pub(super) fn plain(&self) -> Option<&Ty> {
        match self {
            Self::Ty(t) => Some(t),
            Self::Spine(_) => None,
        }
    }

    /// The type as its arrows' parameters and the type after the last
    /// arrow, borrowed from the parts (no type is built).
    pub(super) fn arrow_parts(&self) -> (Vec<&Ty>, &Ty) {
        let (mut params, mut cur): (Vec<&Ty>, &Ty) = match self {
            Self::Ty(t) => (Vec::new(), t),
            Self::Spine(s) => (
                s.result_params().iter().map(|p| &**p).collect(),
                &**s.last(),
            ),
        };
        while let Ty::Fun(a, b) = cur {
            params.push(a);
            cur = b;
        }
        (params, cur)
    }
}
impl PartialEq for RetainedResult<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Ty(a), Self::Ty(b)) => a == b,
            _ => self.arrow_parts() == other.arrow_parts(),
        }
    }
}
impl Eq for RetainedResult<'_> {}

pub(super) type ParamTypes<'a> = HashMap<DefId, Vec<RetainedTy<'a>>>;
pub(super) type ResultTypes<'a> = HashMap<DefId, RetainedResult<'a>>;

fn owned(ty: Ty) -> RetainedTy<'static> {
    RetainedTy::Shared(Arc::new(ty))
}

fn owned_result(ty: Ty) -> RetainedResult<'static> {
    RetainedResult::Ty(owned(ty))
}

fn apply_numeric<'a>(
    shape: Option<&ty::numeric::NumericShape>,
    ty: RetainedTy<'a>,
) -> RetainedTy<'a> {
    match shape {
        None | Some(ty::numeric::NumericShape::None) => ty,
        Some(shape) => owned(shape.apply(&ty)),
    }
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

pub(super) fn build_caches<'a>(
    defs: &'a BTreeMap<DefId, DefEntry>,
    env: &TypeEnv,
    record_fields: &RecordFields<'_>,
) -> (ParamTypes<'a>, ResultTypes<'a>) {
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
                Some(st) if !matches!(&**st, Ty::Var(_)) => RetainedTy::Borrowed(&**st),
                // Row-poly + no concrete annotation → `any`.
                _ if *rp_params.get(i).unwrap_or(&false) => owned(Ty::Var(Name::new("any"))),
                _ => owned(inferred()),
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
        let sig_ret: Option<RetainedResult<'_>> = e.sig.as_ref().map(|s| {
            if s.result_is_fun() {
                RetainedResult::Spine(s)
            } else {
                RetainedResult::Ty(RetainedTy::Borrowed(&**s.last()))
            }
        });
        let collides = |t: &Ty| match &sky_ty_to_go(t, &env) {
            GoTy::Named(n, _) => goty_names_non_model_record(n, &record_fields, &env),
            _ => false,
        };
        let (_rp_params, rp_result) = row_poly_flags(&e.body, &e.types, &collides);
        let t = match sig_ret {
            Some(st) if !matches!(st.plain(), Some(Ty::Var(_))) => Some(st),
            // Row-poly result + no concrete annotation → `any` (matches the `any`
            // Go return `lower_def` emits + the reflective `rt.RecordUpdate` body).
            _ if rp_result => Some(owned_result(Ty::Var(Name::new("any")))),
            // A row-polymorphic lambda CAF presents its erased function type —
            // the same one `lower_def` emits (see `caf_lambda_row_poly_ty`).
            None => caf_lambda_row_poly_ty(&e.body, &e.types)
                .map(owned_result)
                .or_else(|| e.types.result().map(owned_result)),
            _ => e.types.result().map(owned_result),
        };
        if let Some(t) = t {
            let t = match e.numeric.signature.result_after(e.body.params.len()) {
                None | Some(ty::numeric::NumericShape::None) => t,
                Some(shape) => owned_result(shape.apply(&t.ty())),
            };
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
            let own_unresolved = match def_result_tys.get(d).map(|t| t.plain()) {
                None => true,
                Some(Some(Ty::Var(_))) | Some(Some(Ty::Error)) => true,
                Some(_) => false,
            };
            if !own_unresolved || target == d {
                continue;
            }
            if let Some(tt) = def_result_tys.get(target).cloned() {
                if !matches!(tt.plain(), Some(Ty::Var(_) | Ty::Error))
                    && def_result_tys.get(d) != Some(&tt)
                {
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
    cache_param_identity: Vec<bool>,
    cache_result_identity: bool,
    parameter_owned: Vec<bool>,
    result_owned: bool,
    numeric_rewrite: bool,
    signature_present: bool,
    source_parameter_widths: Vec<usize>,
    parameters: Vec<Ty>,
    result: Option<Ty>,
    initially_unresolved: bool,
    alias_target: Option<String>,
    alias_identity: bool,
}

/// The address a cached result points at: its type, or its spine.
#[cfg(test)]
fn result_address(r: &RetainedResult<'_>) -> usize {
    match r {
        RetainedResult::Ty(t) => &**t as *const Ty as usize,
        RetainedResult::Spine(s) => *s as *const ty::SigSpine as usize,
    }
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
            assert_eq!(&**actual, expected, "parameter value {}", e.name);
        }
        assert_eq!(
            results.get(d).map(|t| t.ty().into_owned()).as_ref(),
            old_results.get(d),
            "result value {}",
            e.name
        );
        // A result held as spine parts equals the same type held whole, in
        // either order, and answers the shape questions without a rebuild.
        if let Some(r) = results.get(d) {
            let built = RetainedResult::Ty(RetainedTy::Shared(Arc::new(r.ty().into_owned())));
            assert!(*r == built && built == *r, "result equality {}", e.name);
            assert_eq!(r.is_fun(), matches!(&*r.ty(), Ty::Fun(..)), "{}", e.name);
            assert_eq!(r.plain().is_none(), matches!(r, RetainedResult::Spine(_)));
        }
        // The spine is the whole signature read in parts.
        let world_ty = whole.get(d);
        assert_eq!(e.sig.is_some(), world_ty.is_some(), "signature {}", e.name);
        if let (Some(spine), Some(w)) = (&e.sig, world_ty) {
            let n = e.body.params.len();
            let want: Vec<&Ty> = refs(w).into_iter().take(n).collect();
            let got: Vec<&Ty> = spine.params().iter().map(|p| &**p).collect();
            assert_eq!(got, want, "spine parameters {}", e.name);
            assert_eq!(&*spine.result(), after(w, n), "spine result {}", e.name);
            assert_eq!(
                spine.result_is_fun(),
                matches!(after(w, n), Ty::Fun(..)),
                "spine result shape {}",
                e.name
            );
            assert_eq!(spine.arrows(), refs(w).len(), "spine arrows {}", e.name);
        }
        let sig_params: Vec<&Ty> = e
            .sig
            .as_ref()
            .map(|s| s.params().iter().map(|p| &**p).collect())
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
                .map(|s| s.params().iter().map(|p| Arc::as_ptr(p) as usize).collect())
                .unwrap_or_default(),
            spine_result_ptr: e.sig.as_ref().map(|s| Arc::as_ptr(s.last()) as usize),
            spine_result_param_ptrs: e
                .sig
                .as_ref()
                .map(|s| {
                    s.result_params()
                        .iter()
                        .map(|p| Arc::as_ptr(p) as usize)
                        .collect()
                })
                .unwrap_or_default(),
            result_is_spine: matches!(results.get(d), Some(RetainedResult::Spine(_))),
            cache_param_identity: actual_params
                .iter()
                .zip(&sig_params)
                .map(|(a, b)| std::ptr::eq(&**a, *b))
                .collect(),
            cache_result_identity: match (results.get(d), &e.sig) {
                (Some(RetainedResult::Spine(a)), Some(b)) => std::ptr::eq(*a, b),
                (Some(RetainedResult::Ty(a)), Some(b)) if !b.result_is_fun() => {
                    std::ptr::eq(&**a, &**b.last())
                }
                _ => false,
            },
            parameter_owned: actual_params
                .iter()
                .map(|t| matches!(t, RetainedTy::Shared(_)))
                .collect(),
            result_owned: results
                .get(d)
                .is_some_and(|t| matches!(t, RetainedResult::Ty(RetainedTy::Shared(_)))),
            numeric_rewrite: !matches!(e.numeric.signature, ty::numeric::NumericShape::None),
            signature_present: e.sig.is_some(),
            source_parameter_widths: source_params
                .iter()
                .map(|t| match t {
                    Ty::Record(xs, None) => xs.len(),
                    _ => 0,
                })
                .collect(),
            parameters: actual_params.iter().map(|t| (**t).clone()).collect(),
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
        format!("module Main exposing (..)\ntype alias Model = {{ {fields} }}\nretainModel : Model -> Model\nretainModel m = m\nblank : Model\nblank = {{ {values} }}\nunannotatedModel = {{ {values} }}\nmodelAlias = unannotatedModel\naliasAgain = modelAlias\nnumericKeep : number -> number\nnumericKeep x = x + 1\ninferredPlus x = x + 1\nrowModify r = {{ r | f0 = 1 }}\nrowAnnotated : {{ r | f0 : Int }} -> {{ r | f0 : Int }}\nrowAnnotated r = {{ r | f0 = 2 }}\nrowCaf = \\r -> {{ r | f0 = 3 }}\npointFree : Model -> {{ out : Int }}\npointFree = \\m -> {{ out = m.f0 }}\nmain = {{ pf = pointFree, model = retainModel aliasAgain, blank = blank, number = numericKeep 1, inferred = inferredPlus 2, rowFn = rowModify, taggedFn = rowAnnotated, cafFn = rowCaf }}\n")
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
    #[test]
    fn alias_fixpoint_shares_selected_result_without_borrowing_mutable_map_entries() {
        let rows = capture();
        let origin = named(&rows, "unannotatedModel");
        assert!(
            !origin.signature_present && origin.result_owned,
            "alias source must be owned inferred storage"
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
        assert_eq!(inferred.parameter_owned, [true]);
        assert!(inferred.result_owned);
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
        let borrowed = RetainedTy::Borrowed(&value);
        let first = RetainedTy::Shared(Arc::new(value.clone()));
        let second = RetainedTy::Shared(Arc::new(value.clone()));
        assert!(!std::ptr::eq(&*borrowed, &*first));
        assert!(!std::ptr::eq(&*first, &*second));
        assert!(
            borrowed == first && first == second && second == borrowed,
            "alias progress must use structural Ty equality across owners"
        );
        let mut selected = HashMap::new();
        selected.insert(DefId(0), borrowed);
        let target = second;
        assert!(
            selected.get(&DefId(0)) == Some(&target),
            "equal target must not appear to make fixpoint progress"
        );
        let different = RetainedTy::Shared(Arc::new(Ty::var("different")));
        assert!(selected.get(&DefId(0)) != Some(&different));
    }
}
