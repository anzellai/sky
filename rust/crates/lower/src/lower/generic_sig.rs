//! Typed instantiation of a polymorphic Sky def (#229; doc 14 origin R12,
//! lever §5.5).
//!
//! A qualifying annotated polymorphic def is emitted ONCE as a Go generic
//! function, `func Main_count[T1 any](v_0 []T1) int`, and each direct call
//! names its type arguments from the arguments' own Go types. This is one emit
//! per definition, not one per instantiation, so it is not monomorphisation
//! (`07-lowering-and-ir.md` §5.1): Go's own stenciling shares one body per GC
//! shape.
//!
//! This module holds the generic signature table, which is SEPARATE from the
//! erased caller-facing slots (`def_param_tys` / `def_result_tys`,
//! `GoMemo::def_slot`). Those stay the ABI form for every path that does not
//! name type arguments (a partial application, a value reference, an
//! over-application, `func_shape_eta`): such a path names the instantiation
//! `F[any, …]`, and [`build`] admits a def only when that instantiation has
//! exactly the erased slots, so the erased reader and the generic emit agree.
//!
//! What qualifies (everything else stays erased, today's emit):
//!
//! * an annotated def with value parameters, one per signature arrow, not
//!   `main`, not a kernel alias;
//! * no constrained variable (`number`, `comparable`, `appendable`, …), no
//!   open record row, no error type in the signature;
//! * no numeric elaboration (no hidden `number` parameters, no numeric
//!   shape on the signature);
//! * each signature variable maps to exactly one variable of the def's own
//!   body table (the solved body names its variables `t<n>`, not as the
//!   annotation does), and no two signature variables share one;
//! * at least one parameter's Go type holds a type parameter.
//!
//! The body is then lowered once with the def's own variables mapped to the
//! type parameters; the B3 check (`Ctx::generic_body_refused`) refuses a body
//! that would narrow or widen a type-parameter value, and the def is lowered
//! erased instead.

use super::{DefEntry, DefId, GoMemo, GoTy, ParamTypes, ResultTypes, TypeEnv};
use crate::goty::sky_ty_to_go_params;
use base::Name;
use hir::Pattern;
use std::collections::{BTreeMap, HashMap};
use ty::Ty;

/// The generic signature of one def.
#[derive(Clone, Debug)]
pub(super) struct GenericSig {
    /// The Go type parameters, in order (`T1`, `T2`, …).
    pub tparams: Vec<String>,
    /// The def's own body-table variables → their type parameter (or `any`
    /// for a variable no Go type of the signature holds).
    pub body_map: HashMap<Name, GoTy>,
    /// The Go type of each value parameter, over the type parameters.
    pub params: Vec<GoTy>,
    /// The Go result type, over the type parameters.
    pub ret: GoTy,
}

pub(super) type GenericSigs = HashMap<DefId, GenericSig>;

/// How a def lowers once asked: a Go generic, or erased (today's form).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Verdict {
    /// Being decided (its generic body is being lowered and checked).
    Deciding,
    Generic,
    Erased,
}

/// The generic signature table of the lowering (see the module docs).
#[allow(clippy::too_many_arguments)]
pub(super) fn build(
    defs: &BTreeMap<DefId, DefEntry>,
    env: &TypeEnv,
    def_param_tys: &ParamTypes<'_>,
    def_result_tys: &ResultTypes<'_>,
    memo: &GoMemo,
    main_def: DefId,
    kernel_alias: &HashMap<DefId, String>,
) -> GenericSigs {
    let mut out = GenericSigs::new();
    for (d, e) in defs {
        if *d == main_def || kernel_alias.contains_key(d) {
            continue;
        }
        if let Some(sig) = qualify(*d, e, env, def_param_tys, def_result_tys, memo) {
            out.insert(*d, sig);
        }
    }
    out
}

fn qualify(
    d: DefId,
    e: &DefEntry,
    env: &TypeEnv,
    def_param_tys: &ParamTypes<'_>,
    def_result_tys: &ResultTypes<'_>,
    memo: &GoMemo,
) -> Option<GenericSig> {
    let spine = e.sig.as_ref()?;
    let n = e.body.params.len();
    if n == 0 || spine.params().len() != n {
        return None;
    }
    if e.numeric.top_params != 0 || !e.numeric.signature.is_empty() {
        return None;
    }
    let sig_params: Vec<Ty> = spine.params().iter().map(|p| p.ty().into_owned()).collect();
    let sig_ret: Ty = spine.result().into_owned();
    // No constrained variable, open row or error anywhere in the signature.
    for t in sig_params.iter().chain(std::iter::once(&sig_ret)) {
        if !plain(t) {
            return None;
        }
    }
    // A monomorphic signature has nothing to pair: stop before reading the
    // body table, whose owned rebuild of every parameter and result type
    // (a whole `Model` record per def) made the table's build grow with
    // defs × type size (`spa_split_front_end_memory`, backend
    // `body_rebuild`).
    let mut vars: Vec<Name> = Vec::new();
    for t in sig_params.iter().chain(std::iter::once(&sig_ret)) {
        collect_vars(t, &mut vars);
    }
    if vars.is_empty() {
        return None;
    }
    // Each signature variable ↔ one body variable.
    let mut to_body: HashMap<Name, Name> = HashMap::new();
    let mut from_body: HashMap<Name, Name> = HashMap::new();
    for (i, p) in e.body.params.iter().enumerate() {
        if let Pattern::Var(id) = &e.body.pats[*p] {
            if let Some(local) = e.types.local(*id) {
                if !pair_vars(&sig_params[i], &local, &mut to_body, &mut from_body) {
                    return None;
                }
            }
        }
    }
    if let Some(r) = e.types.result_ref() {
        if !pair_vars(&sig_ret, &e.types.get_ref(r), &mut to_body, &mut from_body) {
            return None;
        }
    }
    if vars.iter().any(|v| !to_body.contains_key(v)) {
        return None;
    }
    // The Go types over provisional names, then keep only the variables a Go
    // type actually holds (`Decoder a` erases its `a`), numbered in order.
    let module = Some(e.module_name.as_str());
    let provisional: HashMap<Name, GoTy> = vars
        .iter()
        .map(|v| (v.clone(), GoTy::TyVar(format!("\u{0}{}", v.as_str()))))
        .collect();
    let gparams: Vec<GoTy> = sig_params
        .iter()
        .map(|t| sky_ty_to_go_params(t, env, module, &provisional))
        .collect();
    let gret = sky_ty_to_go_params(&sig_ret, env, module, &provisional);
    let mut held: Vec<String> = Vec::new();
    for g in gparams.iter().chain(std::iter::once(&gret)) {
        collect_tyvars(g, &mut held);
    }
    if !gparams.iter().any(has_tyvar) {
        return None;
    }
    let rename: HashMap<String, GoTy> = held
        .iter()
        .enumerate()
        .map(|(i, p)| (p.clone(), GoTy::TyVar(format!("T{}", i + 1))))
        .collect();
    let tparams: Vec<String> = (1..=held.len()).map(|i| format!("T{i}")).collect();
    let params: Vec<GoTy> = gparams.iter().map(|g| rename_tyvars(g, &rename)).collect();
    let ret = rename_tyvars(&gret, &rename);
    let mut body_map = HashMap::new();
    for v in &vars {
        let target = rename
            .get(&format!("\u{0}{}", v.as_str()))
            .cloned()
            .unwrap_or(GoTy::Any);
        body_map.insert(to_body[v].clone(), target);
    }
    // B1: `F[any, …]` must have exactly the erased slots every non-call
    // reader uses, so a value reference typed by those slots is the symbol.
    let anys = vec![GoTy::Any; tparams.len()];
    let slots = def_param_tys.get(&d)?;
    if slots.len() != n {
        return None;
    }
    for (i, src) in slots.iter().enumerate() {
        let erased = memo.def_slot(env, d, Some(i), src, module).0;
        if instantiate(&params[i], &tparams, &anys) != erased {
            return None;
        }
    }
    let erased_ret = memo
        .def_slot(env, d, None, def_result_tys.get(&d)?, module)
        .0;
    if instantiate(&ret, &tparams, &anys) != erased_ret {
        return None;
    }
    Some(GenericSig {
        tparams,
        body_map,
        params,
        ret,
    })
}

/// No constrained variable, open record row or error type in `t`.
fn plain(t: &Ty) -> bool {
    base::ensure_stack(|| match t {
        Ty::Var(v) => ty::SuperType::from_var_name(v.as_str()).is_none(),
        Ty::Error => false,
        Ty::Record(fs, ext) => ext.is_none() && fs.iter().all(|(_, t)| plain(t)),
        Ty::App(_, args) | Ty::Tuple(args) => args.iter().all(plain),
        Ty::Fun(a, b) => plain(a) && plain(b),
        Ty::Unit => true,
    })
}

/// Pair the signature's variables with the body's, walking both types in
/// step. `false` when a signature variable meets a concrete body type, a
/// constrained body variable, or a second partner. A subtree whose shapes
/// differ (an alias name against its expansion) is skipped when it holds no
/// signature variable, and refused when it does.
fn pair_vars(
    sig: &Ty,
    body: &Ty,
    to_body: &mut HashMap<Name, Name>,
    from_body: &mut HashMap<Name, Name>,
) -> bool {
    base::ensure_stack(|| match (sig, body) {
        (Ty::Var(s), Ty::Var(b)) => {
            if ty::SuperType::from_var_name(b.as_str()).is_some() {
                return false;
            }
            let fwd = to_body.entry(s.clone()).or_insert_with(|| b.clone()) == b;
            let back = from_body.entry(b.clone()).or_insert_with(|| s.clone()) == s;
            fwd && back
        }
        (Ty::Var(_), _) => false,
        (Ty::Fun(a, b), Ty::Fun(x, y)) => {
            pair_vars(a, x, to_body, from_body) && pair_vars(b, y, to_body, from_body)
        }
        (Ty::App(n, xs), Ty::App(m, ys)) if n == m && xs.len() == ys.len() => xs
            .iter()
            .zip(ys)
            .all(|(x, y)| pair_vars(x, y, to_body, from_body)),
        (Ty::Tuple(xs), Ty::Tuple(ys)) if xs.len() == ys.len() => xs
            .iter()
            .zip(ys)
            .all(|(x, y)| pair_vars(x, y, to_body, from_body)),
        (Ty::Record(fs, _), Ty::Record(gs, _)) if fs.len() == gs.len() => {
            fs.iter().all(|(n, t)| {
                gs.iter()
                    .find(|(m, _)| m == n)
                    .is_some_and(|(_, u)| pair_vars(t, u, to_body, from_body))
            })
        }
        _ => {
            let mut vs = Vec::new();
            collect_vars(sig, &mut vs);
            vs.is_empty()
        }
    })
}

/// The variables of `t`, in first-appearance order.
fn collect_vars(t: &Ty, out: &mut Vec<Name>) {
    base::ensure_stack(|| match t {
        Ty::Var(v) => {
            if !out.contains(v) {
                out.push(v.clone());
            }
        }
        Ty::Fun(a, b) => {
            collect_vars(a, out);
            collect_vars(b, out);
        }
        Ty::App(_, xs) | Ty::Tuple(xs) => xs.iter().for_each(|x| collect_vars(x, out)),
        Ty::Record(fs, _) => fs.iter().for_each(|(_, x)| collect_vars(x, out)),
        Ty::Unit | Ty::Error => {}
    })
}

/// The type parameter names of `g`, in first-appearance order.
pub(super) fn collect_tyvars(g: &GoTy, out: &mut Vec<String>) {
    base::ensure_stack(|| match g {
        GoTy::TyVar(n) => {
            if !out.contains(n) {
                out.push(n.clone());
            }
        }
        GoTy::Func(ps, r) => {
            ps.iter().for_each(|p| collect_tyvars(p, out));
            collect_tyvars(r, out);
        }
        GoTy::Named(_, xs) | GoTy::Tuple(xs) => xs.iter().for_each(|x| collect_tyvars(x, out)),
        GoTy::Slice(e) => collect_tyvars(e, out),
        GoTy::Map(k, v) => {
            collect_tyvars(k, out);
            collect_tyvars(v, out);
        }
        GoTy::Struct(fs) => fs.iter().for_each(|(_, t)| collect_tyvars(t, out)),
        GoTy::Bare(_) | GoTy::Unit | GoTy::Any => {}
    })
}

/// Whether `g` holds a type parameter.
pub(super) fn has_tyvar(g: &GoTy) -> bool {
    base::ensure_stack(|| match g {
        GoTy::TyVar(_) => true,
        GoTy::Func(ps, r) => ps.iter().any(has_tyvar) || has_tyvar(r),
        GoTy::Named(_, xs) | GoTy::Tuple(xs) => xs.iter().any(has_tyvar),
        GoTy::Slice(e) => has_tyvar(e),
        GoTy::Map(k, v) => has_tyvar(k) || has_tyvar(v),
        GoTy::Struct(fs) => fs.iter().any(|(_, t)| has_tyvar(t)),
        GoTy::Bare(_) | GoTy::Unit | GoTy::Any => false,
    })
}

fn rename_tyvars(g: &GoTy, map: &HashMap<String, GoTy>) -> GoTy {
    base::ensure_stack(|| match g {
        GoTy::TyVar(n) => map.get(n).cloned().unwrap_or(GoTy::Any),
        GoTy::Func(ps, r) => GoTy::Func(
            ps.iter().map(|p| rename_tyvars(p, map)).collect(),
            Box::new(rename_tyvars(r, map)),
        ),
        GoTy::Named(n, xs) => GoTy::Named(
            n.clone(),
            xs.iter().map(|x| rename_tyvars(x, map)).collect(),
        ),
        GoTy::Tuple(xs) => GoTy::Tuple(xs.iter().map(|x| rename_tyvars(x, map)).collect()),
        GoTy::Slice(e) => GoTy::Slice(Box::new(rename_tyvars(e, map))),
        GoTy::Map(k, v) => GoTy::Map(
            Box::new(rename_tyvars(k, map)),
            Box::new(rename_tyvars(v, map)),
        ),
        GoTy::Struct(fs) => GoTy::Struct(
            fs.iter()
                .map(|(n, t)| (n.clone(), rename_tyvars(t, map)))
                .collect(),
        ),
        other => other.clone(),
    })
}

/// The Go type `g` (over `tparams`) with each type parameter replaced by its
/// type argument, by position. A type parameter not in `tparams` is left as
/// it is (the enclosing generic def's own, at a call inside its body).
pub(super) fn instantiate(g: &GoTy, tparams: &[String], targs: &[GoTy]) -> GoTy {
    let map: HashMap<String, GoTy> = tparams.iter().cloned().zip(targs.iter().cloned()).collect();
    base::ensure_stack(|| instantiate_with(g, &map))
}

fn instantiate_with(g: &GoTy, map: &HashMap<String, GoTy>) -> GoTy {
    base::ensure_stack(|| match g {
        GoTy::TyVar(n) => map.get(n).cloned().unwrap_or_else(|| g.clone()),
        GoTy::Func(ps, r) => GoTy::Func(
            ps.iter().map(|p| instantiate_with(p, map)).collect(),
            Box::new(instantiate_with(r, map)),
        ),
        GoTy::Named(n, xs) => GoTy::Named(
            n.clone(),
            xs.iter().map(|x| instantiate_with(x, map)).collect(),
        ),
        GoTy::Tuple(xs) => GoTy::Tuple(xs.iter().map(|x| instantiate_with(x, map)).collect()),
        GoTy::Slice(e) => GoTy::Slice(Box::new(instantiate_with(e, map))),
        GoTy::Map(k, v) => GoTy::Map(
            Box::new(instantiate_with(k, map)),
            Box::new(instantiate_with(v, map)),
        ),
        GoTy::Struct(fs) => GoTy::Struct(
            fs.iter()
                .map(|(n, t)| (n.clone(), instantiate_with(t, map)))
                .collect(),
        ),
        other => other.clone(),
    })
}

/// Bind the type parameters of `pattern` (a generic parameter type) from the
/// argument's Go type `actual`. `false` on a conflict. A position where the
/// argument is not a proven type (`any`, an anonymous struct, a foreign type
/// parameter: `ok_arg`) binds nothing; [`targs_from`] then leaves that
/// parameter `any` (B4).
pub(super) fn bind(
    pattern: &GoTy,
    actual: &GoTy,
    tparams: &[String],
    out: &mut [Option<GoTy>],
    ok_arg: &dyn Fn(&GoTy) -> bool,
) -> bool {
    base::ensure_stack(|| match (pattern, actual) {
        (GoTy::TyVar(n), a) => match tparams.iter().position(|p| p == n) {
            Some(i) => {
                if !ok_arg(a) {
                    return true;
                }
                match &out[i] {
                    Some(prev) => prev == a,
                    None => {
                        out[i] = Some(a.clone());
                        true
                    }
                }
            }
            None => true,
        },
        (GoTy::Slice(p), GoTy::Slice(a)) => bind(p, a, tparams, out, ok_arg),
        (GoTy::Map(pk, pv), GoTy::Map(ak, av)) => {
            bind(pk, ak, tparams, out, ok_arg) && bind(pv, av, tparams, out, ok_arg)
        }
        (GoTy::Named(n, ps), GoTy::Named(m, xs)) if n == m && ps.len() == xs.len() => ps
            .iter()
            .zip(xs)
            .all(|(p, x)| bind(p, x, tparams, out, ok_arg)),
        (GoTy::Tuple(ps), GoTy::Tuple(xs)) if ps.len() == xs.len() => ps
            .iter()
            .zip(xs)
            .all(|(p, x)| bind(p, x, tparams, out, ok_arg)),
        (GoTy::Func(ps, pr), GoTy::Func(xs, xr)) if ps.len() == xs.len() => {
            ps.iter()
                .zip(xs)
                .all(|(p, x)| bind(p, x, tparams, out, ok_arg))
                && bind(pr, xr, tparams, out, ok_arg)
        }
        _ => true,
    })
}

/// A type parameter `f` uses but does not declare (B1: no `T1` escapes the
/// generic def it belongs to). `None` when every one is declared. The walk
/// reads every Go type of the function: its signature, each expression's
/// type, each type argument, literal and declaration.
pub(super) fn escaped_tyvar(f: &super::GoFuncDecl) -> Option<String> {
    use super::{GoExpr, GoExprKind, GoStmt};
    fn ty(g: &GoTy, own: &[String]) -> Option<String> {
        let mut vs = Vec::new();
        collect_tyvars(g, &mut vs);
        vs.into_iter().find(|v| !own.contains(v))
    }
    fn expr(e: &GoExpr, own: &[String]) -> Option<String> {
        base::ensure_stack(|| {
            if let Some(v) = ty(&e.ty, own) {
                return Some(v);
            }
            match &e.kind {
                GoExprKind::Call(f, args) => {
                    expr(f, own).or_else(|| args.iter().find_map(|a| expr(a, own)))
                }
                GoExprKind::GenericCall(_, targs, args) => targs
                    .iter()
                    .find_map(|t| ty(t, own))
                    .or_else(|| args.iter().find_map(|a| expr(a, own))),
                GoExprKind::SliceLit(t, args) => {
                    ty(t, own).or_else(|| args.iter().find_map(|a| expr(a, own)))
                }
                GoExprKind::Selector(x, _) | GoExprKind::Widen(x) => expr(x, own),
                GoExprKind::TypeAssert(x, t) => ty(t, own).or_else(|| expr(x, own)),
                GoExprKind::Coerce {
                    inner, from, to, ..
                } => ty(from, own)
                    .or_else(|| ty(to, own))
                    .or_else(|| expr(inner, own)),
                GoExprKind::Index(a, b) | GoExprKind::Binary(_, a, b) => {
                    expr(a, own).or_else(|| expr(b, own))
                }
                GoExprKind::StructLit(_, fs) => fs.iter().find_map(|(_, v)| expr(v, own)),
                GoExprKind::FuncLit(ps, r, body) => ps
                    .iter()
                    .find_map(|p| ty(&p.ty, own))
                    .or_else(|| ty(r, own))
                    .or_else(|| stmts(body, own)),
                GoExprKind::Block(body) => stmts(body, own),
                _ => None,
            }
        })
    }
    fn stmts(body: &[GoStmt], own: &[String]) -> Option<String> {
        body.iter().find_map(|s| match s {
            GoStmt::Expr(e)
            | GoStmt::Short(_, e)
            | GoStmt::Discard(e)
            | GoStmt::Assign(_, e)
            | GoStmt::Return(Some(e)) => expr(e, own),
            GoStmt::AssignField(a, _, b) => expr(a, own).or_else(|| expr(b, own)),
            GoStmt::VarDecl(_, t) => ty(t, own),
            GoStmt::Loop(b) | GoStmt::Scope(b) => stmts(b, own),
            GoStmt::If(c, t, e) => expr(c, own)
                .or_else(|| stmts(t, own))
                .or_else(|| stmts(e, own)),
            GoStmt::IfTypeAssert {
                subj, ty: t, then, ..
            } => ty(t, own)
                .or_else(|| expr(subj, own))
                .or_else(|| stmts(then, own)),
            GoStmt::Continue | GoStmt::Return(None) | GoStmt::Comment(_) => None,
        })
    }
    let own: Vec<String> = f.type_params.iter().map(|(n, _)| n.clone()).collect();
    f.params
        .iter()
        .find_map(|p| ty(&p.ty, &own))
        .or_else(|| ty(&f.ret, &own))
        .or_else(|| stmts(&f.body, &own))
}
