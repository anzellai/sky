//! **`[E2018]` — equality on a type that has no safe equality.**
//!
//! Equality is `a -> a -> Bool` with no bound, so HM accepts it at every type.
//! Two kinds of operand make it wrong:
//!
//! * **A function.** Two functions have no equality Sky can compute. The Go
//!   runtime compares them by reference (or not at all), so the answer says
//!   nothing about what the functions do.
//! * **A `Secret`** (`Sky.Core.Secret`) and the `Std.Crypto` key types
//!   (`Sign.SecretKey`, `Kx.SecretKey`). An ordinary comparison stops at the
//!   first byte that differs, so its time tells an attacker how much of a
//!   guess was right. Compare secret bytes with `Crypto.constantTimeEqual`
//!   (`Secret.reveal` on both sides), and a MAC with `Crypto.hmacSha256Verify`.
//!
//! The check runs after solving and is structural (v0.33.0):
//!
//! * It reads each `==` / `/=` operand's type and looks inside tuples, records, type
//!   arguments (`Maybe Secret`, `List (a -> b)`) and, for a secret, the
//!   constructors of a custom type (`type Creds = Creds Secret`).
//! * It follows equality through functions. A function's parameter that
//!   reaches `==` / `/=` in its body, directly or as the argument of another
//!   such parameter (`List.member x xs` compares `x`), marks that parameter.
//!   Every call of the function, from any module, then checks the argument
//!   in that position, in a direct call and in a `|>` / `<|` pipeline. So
//!   `List.member secret keys` and a helper `same a b = a == b` called with a
//!   `Secret` are refused like `secret == other`.
//! * A comparing function used as a value, unapplied or partly applied
//!   (`List.map2 same xs ys`, `List.map2 (sameUnder "k") xs ys`, a `let`
//!   helper), is checked at the type of that reference: a compared
//!   parameter the use leaves open must not hold a function or a secret.
//! * Ordering (`compare`, `<`, `List.sort`, a `Dict` or `Set` key) is not this
//!   check's job: a `Secret` is an opaque stdlib type and is not `comparable`,
//!   so the bound refuses it (`crate::obligations`).
//!
//! A custom type is opened for a secret only: a union that holds a function in
//! a constructor is not refused here.
//!
//! **A known shape this check does not refuse.** An unannotated generic
//! wrapper that compares only through a function passed as a value:
//!
//! ```text
//! same a b = a == b
//! allSame xs ys = List.all identity (List.map2 same xs ys)
//! ```
//!
//! called with two `List Secret`. Inside `allSame` the use of `same` leaves
//! its compared parameter at a type variable, and `allSame`'s own parameters
//! never reach `==`, so no mask marks them. Refusing it precisely needs a mask
//! per type variable (a redesign). The guarantee does not rest on this check:
//! the runtime compares a `Secret` and the `Std.Crypto` secret keys in
//! constant time at every equality (`runtime-go/rt/eq_values.go`, `secretEq`,
//! proven by `runtime-go/rt/eq_secret_test.go` and
//! `tests/Sky/Core/SecretEqualityTest.sky`). So this shape is still safe. The
//! check stays to point the common shapes at `Crypto.constantTimeEqual`.

use crate::sig::World;
use crate::Ty;
use base::DefId;
use base::Span;
use hir::{Body, Expr, ExprId, LocalId, Pattern, Res, SkyDb};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// One refused comparison.
#[derive(Clone, Debug)]
pub struct EqFinding {
    pub def_name: String,
    pub span: Option<Span>,
    /// `==`, `/=`, or the function that compares (`List.member`).
    pub op: String,
    pub what: Unsafe,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unsafe {
    Function,
    /// The type's printed name (`Secret`, `Sign.SecretKey`, `Kx.SecretKey`).
    Secret(String),
}

#[derive(Default)]
pub struct EqScan {
    pub found: Vec<EqFinding>,
    /// Per def: which parameters reach `==` / `/=` (memo).
    masks: HashMap<DefId, Rc<Vec<bool>>>,
    /// Defs whose mask is being computed (recursion reads an empty mask).
    busy: HashSet<DefId>,
    /// Per nominal name: does a constructor hold a secret (memo).
    nominal_secret: HashMap<String, Option<String>>,
    /// Per def: which parameters have a declared type that is already
    /// unsafe (memo). Reading a signature rebuilds its whole type, so it is
    /// read once per def, not once per call (#350 gate,
    /// `spa_split_front_end_memory`: per call, `scheme_rebuild` grew faster
    /// than the program).
    declared_unsafe: HashMap<DefId, Rc<Vec<bool>>>,
}

/// The secret type `name` names, as the message prints it.
fn secret_name(name: &str) -> Option<String> {
    let base = crate::nominal::base(name);
    let module = name.strip_suffix(base).map(|m| m.trim_end_matches('.'));
    let module_ok = |homes: &[&str]| match module {
        None | Some("") => true,
        Some(m) => homes.contains(&m),
    };
    match base {
        "Secret" if module_ok(&["Sky.Core.Secret", "Secret"]) => Some("Secret".into()),
        "SecretKey" => match module {
            Some("Std.Crypto.Sign") | Some("Sign") => Some("Sign.SecretKey".into()),
            Some("Std.Crypto.Kx") | Some("Kx") => Some("Kx.SecretKey".into()),
            Some("Std.Crypto.Kx.Hybrid") | Some("Hybrid") => Some("Hybrid.SecretKey".into()),
            None | Some("") => Some("SecretKey".into()),
            Some(_) => None,
        },
        _ => None,
    }
}

/// The first part of `t` that has no safe equality, custom types closed.
#[cfg(test)]
fn unsafe_part(t: &Ty) -> Option<Unsafe> {
    unsafe_part_in(t, None)
}

pub(crate) struct Nominals<'a> {
    pub(crate) world: &'a World,
    pub(crate) sky: &'a dyn SkyDb,
    pub(crate) memo: &'a mut HashMap<String, Option<String>>,
}

/// The first part of `t` that has no safe equality. With a nominal context
/// (`cx`), a custom type's constructors are opened for a secret.
fn unsafe_part_in(t: &Ty, mut cx: Option<&mut Nominals<'_>>) -> Option<Unsafe> {
    base::ensure_stack(|| match t {
        Ty::Fun(..) => Some(Unsafe::Function),
        Ty::App(n, args) => {
            if let Some(s) = secret_name(n.as_str()) {
                return Some(Unsafe::Secret(s));
            }
            for a in args {
                if let Some(u) = unsafe_part_in(a, cx.as_deref_mut()) {
                    return Some(u);
                }
            }
            let cx = cx?;
            nominal_secret(n.as_str(), cx).map(Unsafe::Secret)
        }
        Ty::Tuple(xs) => {
            for x in xs {
                if let Some(u) = unsafe_part_in(x, cx.as_deref_mut()) {
                    return Some(u);
                }
            }
            None
        }
        Ty::Record(fields, _) => {
            for (_, x) in fields {
                if let Some(u) = unsafe_part_in(x, cx.as_deref_mut()) {
                    return Some(u);
                }
            }
            None
        }
        Ty::Var(_) | Ty::Error | Ty::Unit => None,
    })
}

/// The secret a constructor of the custom type `name` holds, if any. A
/// constructor's payload is read from its scheme; a type variable in it is
/// the type's argument, which the caller checked already.
fn nominal_secret(name: &str, cx: &mut Nominals<'_>) -> Option<String> {
    if let Some(hit) = cx.memo.get(name) {
        return hit.clone();
    }
    // A cycle (`type Tree = Node (List Tree)`) reads "no secret" while open.
    cx.memo.insert(name.to_string(), None);
    let ctors = crate::obligations::union_ctors(cx.world, cx.sky, name);
    let mut hit = None;
    'ctors: for (_, scheme) in &ctors {
        let mut t = &scheme.ty;
        while let Ty::Fun(arg, rest) = t {
            if let Some(Unsafe::Secret(s)) = secret_in(arg, cx) {
                hit = Some(s);
                break 'ctors;
            }
            t = rest;
        }
    }
    cx.memo.insert(name.to_string(), hit.clone());
    hit
}

/// A secret anywhere in `t`, custom types opened (functions are not looked
/// for inside a constructor).
pub(crate) fn secret_in(t: &Ty, cx: &mut Nominals<'_>) -> Option<Unsafe> {
    base::ensure_stack(|| match t {
        Ty::App(n, args) => {
            if let Some(s) = secret_name(n.as_str()) {
                return Some(Unsafe::Secret(s));
            }
            for a in args {
                if let Some(u) = secret_in(a, cx) {
                    return Some(u);
                }
            }
            nominal_secret(n.as_str(), cx).map(Unsafe::Secret)
        }
        Ty::Fun(a, b) => secret_in(a, cx).or_else(|| secret_in(b, cx)),
        Ty::Tuple(xs) => xs.iter().find_map(|x| secret_in(x, cx)),
        Ty::Record(fields, _) => fields.iter().find_map(|(_, x)| secret_in(x, cx)),
        Ty::Var(_) | Ty::Error | Ty::Unit => None,
    })
}

/// `true` for the kernel `Basics.eq` / `Basics.neq` (`==` / `/=`).
fn is_eq_kernel(res: &Res) -> bool {
    matches!(res, Res::Kernel { module, func }
        if module.as_str() == "Basics" && matches!(func.as_str(), "eq" | "neq"))
}

/// The local a parameter pattern binds (`x`, `(x as y)` binds `y`).
pub(crate) fn param_local(body: &Body, p: hir::PatId) -> Option<LocalId> {
    match &body.pats[p] {
        Pattern::Var(l) => Some(*l),
        Pattern::Alias(_, l) => Some(*l),
        _ => None,
    }
}

/// The local an expression is, if it is a bare local reference.
pub(crate) fn as_local(body: &Body, e: ExprId) -> Option<LocalId> {
    match &body.exprs[e] {
        Expr::Var(Res::Local(l)) => Some(*l),
        _ => None,
    }
}

/// Every call in `body`, as (callee expression, arguments in order, span
/// expression). A `|>` / `<|` pipeline counts as a call with the piped value
/// as the last argument.
pub(crate) fn calls(body: &Body) -> Vec<(ExprId, Vec<ExprId>, ExprId)> {
    let mut out = Vec::new();
    for (eid, expr) in body.exprs.iter() {
        match expr {
            Expr::Call(f, args) => out.push((*f, args.clone(), eid)),
            Expr::Binop { op, lhs, rhs, .. } if op.as_str() == "|>" || op.as_str() == "<|" => {
                let (value, fun) = if op.as_str() == "|>" {
                    (*lhs, *rhs)
                } else {
                    (*rhs, *lhs)
                };
                match &body.exprs[fun] {
                    Expr::Call(f, args) => {
                        let mut a = args.clone();
                        a.push(value);
                        out.push((*f, a, eid));
                    }
                    _ => out.push((fun, vec![value], eid)),
                }
            }
            _ => {}
        }
    }
    out
}

/// Which locals of `body` reach `==` / `/=`, and the masks of its local
/// functions (`let f x = …`).
fn compared_locals(
    body: &Body,
    db: &dyn crate::TyDb,
    scan: &mut EqScan,
) -> (HashSet<LocalId>, HashMap<LocalId, Rc<Vec<bool>>>) {
    let mut seen: HashSet<LocalId> = HashSet::new();
    for (_, expr) in body.exprs.iter() {
        if let Expr::Binop { op, lhs, rhs, .. } = expr {
            if op.as_str() == "==" || op.as_str() == "/=" {
                seen.extend(as_local(body, *lhs));
                seen.extend(as_local(body, *rhs));
            }
        }
    }
    // Local functions, with their parameter locals.
    let mut local_fns: Vec<(LocalId, Vec<Option<LocalId>>)> = Vec::new();
    for (_, expr) in body.exprs.iter() {
        if let Expr::Let { defs, .. } = expr {
            for d in defs {
                if d.pat.is_some() || d.binders.len() != 1 {
                    continue;
                }
                let params: Vec<Option<LocalId>> = if !d.params.is_empty() {
                    d.params.iter().map(|p| param_local(body, *p)).collect()
                } else if let Expr::Lambda { params, .. } = &body.exprs[d.body] {
                    params.iter().map(|p| param_local(body, *p)).collect()
                } else {
                    continue;
                };
                local_fns.push((d.binders[0].1, params));
            }
        }
    }
    let all_calls = calls(body);
    let mut local_masks: HashMap<LocalId, Rc<Vec<bool>>> = HashMap::new();
    // A small fixpoint: a local function's mask can depend on another's.
    for _ in 0..8 {
        let before = seen.len();
        for (l, params) in &local_fns {
            let m: Vec<bool> = params
                .iter()
                .map(|p| p.is_some_and(|p| seen.contains(&p)))
                .collect();
            local_masks.insert(*l, Rc::new(m));
        }
        for (f, args, _) in &all_calls {
            let Some(mask) = callee_mask(body, *f, db, scan, &local_masks) else {
                continue;
            };
            for (i, a) in args.iter().enumerate() {
                if mask.get(i).copied().unwrap_or(false) {
                    seen.extend(as_local(body, *a));
                }
            }
        }
        if seen.len() == before {
            break;
        }
    }
    (seen, local_masks)
}

/// The mask of the function `f` names: `(==)` itself, a top-level def, or a
/// local function of the same body.
fn callee_mask(
    body: &Body,
    f: ExprId,
    db: &dyn crate::TyDb,
    scan: &mut EqScan,
    locals: &HashMap<LocalId, Rc<Vec<bool>>>,
) -> Option<Rc<Vec<bool>>> {
    match &body.exprs[f] {
        Expr::Var(res) if is_eq_kernel(res) => Some(Rc::new(vec![true, true])),
        Expr::Var(Res::Def(d)) => Some(def_mask(*d, db, scan)),
        Expr::Var(Res::Local(l)) => locals.get(l).cloned(),
        _ => None,
    }
}

/// Which parameters of the top-level def `def` reach `==` / `/=`.
fn def_mask(def: DefId, db: &dyn crate::TyDb, scan: &mut EqScan) -> Rc<Vec<bool>> {
    if let Some(m) = scan.masks.get(&def) {
        return m.clone();
    }
    if !scan.busy.insert(def) {
        return Rc::new(Vec::new());
    }
    let mask = (|| {
        let loc = db.as_sky_db().def_loc(def)?;
        if loc.kind != hir::DefKind::Value {
            return None;
        }
        let elaborated = db.elaborated_body_of(loc.module, def)?;
        let body: &Body = &elaborated;
        let root = body.root?;
        let params: Vec<Option<LocalId>> = if !body.params.is_empty() {
            body.params.iter().map(|p| param_local(body, *p)).collect()
        } else {
            match &body.exprs[root] {
                Expr::Lambda { params, .. } => {
                    params.iter().map(|p| param_local(body, *p)).collect()
                }
                // `isIn = List.member`: the alias has the target's mask.
                Expr::Var(Res::Def(d)) => {
                    let d = *d;
                    return Some((*def_mask(d, db, scan)).clone());
                }
                Expr::Var(res) if is_eq_kernel(res) => return Some(vec![true, true]),
                _ => return None,
            }
        };
        if params.is_empty() {
            return None;
        }
        let (seen, _) = compared_locals(body, db, scan);
        Some(
            params
                .iter()
                .map(|p| p.is_some_and(|p| seen.contains(&p)))
                .collect(),
        )
    })()
    .unwrap_or_default();
    scan.busy.remove(&def);
    let mask = Rc::new(mask);
    scan.masks.insert(def, mask.clone());
    mask
}

/// The printed name of a callee, for the message.
pub(crate) fn callee_name(body: &Body, f: ExprId, sky: &dyn SkyDb) -> String {
    match &body.exprs[f] {
        Expr::Var(res) if is_eq_kernel(res) => "(==)".to_string(),
        Expr::Var(Res::Def(d)) => match sky.def_loc(*d) {
            Some(loc) => {
                let module = sky.module_name(loc.module);
                let short = module.rsplit('.').next().unwrap_or(&module).to_string();
                if short == "Main" || short.is_empty() {
                    loc.name.as_str().to_string()
                } else {
                    format!("{short}.{}", loc.name.as_str())
                }
            }
            None => "this function".to_string(),
        },
        _ => "this function".to_string(),
    }
}

/// Which parameters of the callee `f` have a declared type that is already
/// unsafe. Such a parameter is reported at the callee's own `==`, so a use
/// adds nothing. Read once per def: reading a signature rebuilds its type.
fn declared_unsafe(
    body: &Body,
    f: ExprId,
    world: &World,
    out: &mut EqScan,
    cx: &mut Nominals<'_>,
) -> Rc<Vec<bool>> {
    let Expr::Var(Res::Def(d)) = &body.exprs[f] else {
        return Rc::new(Vec::new());
    };
    if let Some(v) = out.declared_unsafe.get(d) {
        return v.clone();
    }
    let v: Vec<bool> = world
        .value_sigs()
        .get(d)
        .map(|sc| {
            let mut ps = Vec::new();
            let full = sc.to_ty();
            let mut t = &full;
            while let Ty::Fun(a, rest) = t {
                ps.push(unsafe_part_in(a, Some(&mut *cx)).is_some());
                t = rest;
            }
            ps
        })
        .unwrap_or_default();
    let v = Rc::new(v);
    out.declared_unsafe.insert(*d, v.clone());
    v
}

/// Collect the refused comparisons of one body.
pub fn scan_body(
    body: &Body,
    expr_ty: &crate::tytable::ExprTypes<'_>,
    world: &World,
    db: &dyn crate::TyDb,
    def_name: &str,
    out: &mut EqScan,
) {
    let sky = db.as_sky_db();
    let mut memo = std::mem::take(&mut out.nominal_secret);
    let mut cx = Nominals {
        world,
        sky,
        memo: &mut memo,
    };
    let mut found: Vec<EqFinding> = Vec::new();
    let mut check = |e: ExprId, at: ExprId, op: String, cx: &mut Nominals<'_>| {
        let Some(t) = expr_ty.get(&e) else {
            return false;
        };
        if let Some(what) = unsafe_part_in(&t, Some(cx)) {
            found.push(EqFinding {
                def_name: def_name.to_string(),
                span: body.expr_span(at),
                op,
                what,
            });
            return true;
        }
        false
    };
    for (eid, expr) in body.exprs.iter() {
        match expr {
            Expr::Binop { op, lhs, rhs, .. } if op.as_str() == "==" || op.as_str() == "/=" => {
                let op = op.as_str().to_string();
                let _ = check(*lhs, eid, op.clone(), &mut cx) || check(*rhs, eid, op, &mut cx);
            }
            _ => {}
        }
    }
    // Equality through a function: a call whose callee compares the argument
    // in that position.
    let (_, local_masks) = compared_locals(body, db, out);
    let all_calls = calls(body);
    // How many arguments each callee expression receives at most (a call
    // inside a pipeline counts the piped value too).
    let mut applied: HashMap<ExprId, usize> = HashMap::new();
    for (f, args, _) in &all_calls {
        let n = applied.entry(*f).or_insert(0);
        *n = (*n).max(args.len());
    }
    for (f, args, at) in all_calls {
        let Some(mask) = callee_mask(body, f, db, out, &local_masks) else {
            continue;
        };
        // No argument of this call reaches `==`: nothing to check, and the
        // callee's signature is not read.
        if !mask.iter().any(|m| *m) {
            continue;
        }
        let name = callee_name(body, f, sky);
        // A parameter whose declared type is already unsafe is reported at the
        // callee's own `==`; the call adds nothing.
        let declared = declared_unsafe(body, f, world, out, &mut cx);
        for (i, a) in args.iter().enumerate() {
            if !mask.get(i).copied().unwrap_or(false) {
                continue;
            }
            if declared.get(i).copied().unwrap_or(false) {
                continue;
            }
            if check(*a, at, name.clone(), &mut cx) {
                break;
            }
        }
    }
    drop(check);
    // Equality through a function passed as a value: a comparing function
    // referenced with fewer arguments than its compared parameters need
    // (`List.map2 same xs ys`, `List.map2 (sameUnder "k") xs ys`). The
    // reference's own type at this use says what the open parameters are.
    for (eid, expr) in body.exprs.iter() {
        if !matches!(expr, Expr::Var(Res::Def(_)) | Expr::Var(Res::Local(_)))
            && !matches!(expr, Expr::Var(res) if is_eq_kernel(res))
        {
            continue;
        }
        let n = applied.get(&eid).copied().unwrap_or(0);
        let Some(mask) = callee_mask(body, eid, db, out, &local_masks) else {
            continue;
        };
        if !mask.iter().enumerate().any(|(i, m)| *m && i >= n) {
            continue;
        }
        let declared = declared_unsafe(body, eid, world, out, &mut cx);
        let Some(t) = expr_ty.get(&eid) else {
            continue;
        };
        let mut ty = &t;
        let mut i = 0;
        while let Ty::Fun(param, rest) = ty {
            let open = i >= n && mask.get(i).copied().unwrap_or(false);
            if open && !declared.get(i).copied().unwrap_or(false) {
                if let Some(what) = unsafe_part_in(param, Some(&mut cx)) {
                    found.push(EqFinding {
                        def_name: def_name.to_string(),
                        span: body.expr_span(eid),
                        op: callee_name(body, eid, sky),
                        what,
                    });
                    break;
                }
            }
            ty = rest;
            i += 1;
        }
    }
    out.found.extend(found);
    out.nominal_secret = memo;
}

pub fn message(f: &EqFinding) -> String {
    match &f.what {
        Unsafe::Function => format!(
            "`{}` compares two functions. Sky cannot tell whether two functions are \
             equal: the answer would depend on how the program was compiled, not on \
             what the functions do. Compare the data the functions are built from \
             instead. See docs/errors/E2018-unsafe-equality.md",
            f.op
        ),
        Unsafe::Secret(name) => format!(
            "`{}` compares a `{name}`. An ordinary comparison stops at the first byte \
             that differs, so the time it takes tells an attacker how much of a guess \
             is right. Compare the bytes in constant time with \
             `Crypto.constantTimeEqual (Secret.reveal a) (Secret.reveal b)`, or check a \
             MAC with `Crypto.hmacSha256Verify key message mac`. See \
             docs/errors/E2018-unsafe-equality.md",
            f.op
        ),
    }
}

pub fn suggestion() -> String {
    "Compare secret bytes with `Crypto.constantTimeEqual`, a MAC with \
     `Crypto.hmacSha256Verify`, and never compare functions."
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_names() {
        assert_eq!(secret_name("Secret").as_deref(), Some("Secret"));
        assert_eq!(
            secret_name("Sky.Core.Secret.Secret").as_deref(),
            Some("Secret")
        );
        assert_eq!(
            secret_name("Std.Crypto.Sign.SecretKey").as_deref(),
            Some("Sign.SecretKey")
        );
        assert_eq!(
            secret_name("Std.Crypto.Kx.SecretKey").as_deref(),
            Some("Kx.SecretKey")
        );
        assert_eq!(
            secret_name("Std.Crypto.Kx.Hybrid.SecretKey").as_deref(),
            Some("Hybrid.SecretKey")
        );
        assert_eq!(secret_name("Main.Secret"), None);
        assert_eq!(secret_name("Main.SecretKey"), None);
        assert_eq!(secret_name("String"), None);
    }

    #[test]
    fn looks_inside_structure() {
        let f = Ty::Fun(
            Box::new(Ty::app("Int", vec![])),
            Box::new(Ty::app("Int", vec![])),
        );
        assert_eq!(unsafe_part(&f), Some(Unsafe::Function));
        let m = Ty::app("Maybe", vec![Ty::app("Secret", vec![])]);
        assert_eq!(unsafe_part(&m), Some(Unsafe::Secret("Secret".into())));
        assert_eq!(
            unsafe_part(&Ty::app("List", vec![Ty::app("Int", vec![])])),
            None
        );
        assert_eq!(unsafe_part(&Ty::var("a")), None);
    }
}
