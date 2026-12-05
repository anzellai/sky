//! The recursion depth guard (v0.32.6 P6b).
//!
//! Go has no tail calls, and a goroutine's stack is capped (1 GB on 64-bit).
//! Past the cap the Go runtime stops the whole process with `fatal error:
//! stack overflow`, which no `recover` sees. The TCO pass (`is_tail_recursive`
//! in `lower.rs`) turns a self-recursion whose every self-call is in tail
//! position into a loop; every other recursion still uses one Go frame per
//! level. This pass bounds that depth, so a too-deep recursion is the
//! classified `RecursionLimit` panic (`runtime-go/rt/rec_depth.go`), recovered
//! per request to a 500 in a server and to exit 1 with a structured log in a
//! CLI, and the process lives.
//!
//! # The rewrite
//!
//! It runs on the Go IR of the whole program, after every function is lowered
//! (and after the view-memo clones exist), so it sees the calls exactly as
//! they are emitted. For each recursive group (a strongly connected component
//! of the call graph, a single function with a call to itself included):
//!
//! ```go
//! func F(a A) R { return F__skyrec(a, 0) }          // every outside caller
//! func F__skyrec(a A, __skyDepth int) R {
//!     rt.RecGuard(__skyDepth)
//!     … G__skyrec(x, __skyDepth+1) …               // a call inside the group
//! }
//! ```
//!
//! The same rewrite applies to a group of recursive `let`-bound functions (the
//! `var f T; f = func…` pairs `lower_let_def` emits), with closures in place of
//! functions.
//!
//! # What is counted
//!
//! An edge of the call graph is a call `F(args)` with exactly F's parameter
//! count, made in the caller's own frame: in its body, in an `if` / `case` /
//! `let` IIFE, or in a closure that is called at once. A call inside a closure
//! that is NOT called at once (a Sky lambda, a partial application, a
//! callback) is not an edge and keeps calling `F`, which starts at depth 0.
//! Such a closure may run later on a shallow stack (a `Task.andThen`
//! continuation runs on the Task trampoline, which is stack-safe), and
//! counting it would refuse a loop that cannot overflow. So recursion through a
//! function value is not counted; it is bounded in bytes instead: the twin's
//! `rt.RecGuard` measures the stack every 64 levels and at depth 0, and
//! [`guard_stack`] puts `rt.StackGuard` in every frame that calls a function
//! value or hands one to Go code (v0.32.6 C4, `runtime-go/rt/stack_guard.go`,
//! docs/KNOWN_LIMITATIONS.md #11).
//!
//! The rewrite adds no narrowing (no `Coerce` node): the twin has the same
//! parameter and result types, and the depth is a Go `int` (doc 14: no origin
//! touched; `xtask coerce-floor` does not move).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::ir::{GoBin, GoExpr, GoExprKind, GoFuncDecl, GoItem, GoParam, GoStmt, GoTy, Prim};

/// The name of the hidden depth parameter.
pub(crate) const DEPTH: &str = "__skyDepth";
/// The suffix of a guarded function's twin.
pub(crate) const REC_SUFFIX: &str = "__skyrec";
/// The runtime check every twin calls first.
pub(crate) const GUARD: &str = "rt.RecGuard";

fn int() -> GoTy {
    GoTy::Bare(Prim::Int)
}

fn ident(name: &str, ty: GoTy) -> GoExpr {
    GoExpr::new(GoExprKind::Ident(name.to_string()), ty)
}

/// `__skyDepth + 1`.
fn next_depth() -> GoExpr {
    GoExpr::new(
        GoExprKind::Binary(
            GoBin::Add,
            Box::new(ident(DEPTH, int())),
            Box::new(GoExpr::new(GoExprKind::IntLit(1), int())),
        ),
        int(),
    )
}

/// `rt.RecGuard(__skyDepth)` as a statement.
fn guard_stmt() -> GoStmt {
    GoStmt::Expr(GoExpr::new(
        GoExprKind::Call(Box::new(ident(GUARD, GoTy::Any)), vec![ident(DEPTH, int())]),
        GoTy::Unit,
    ))
}

/// Guard every recursive group of the program (see the module docs).
pub(crate) fn guard_recursion(funcs: &mut Vec<GoItem>) {
    // Local groups first: they live inside function bodies, and the rewrite of
    // a top-level group moves a body into its twin without looking inside
    // closures.
    for item in funcs.iter_mut() {
        if let GoItem::Func(f) = item {
            local_groups(&mut f.body);
        }
    }

    // ---- the top-level call graph ----
    let mut arity: HashMap<String, usize> = HashMap::new();
    let mut occupied: HashSet<String> = HashSet::new();
    for item in funcs.iter() {
        match item {
            GoItem::Func(f) => {
                occupied.insert(f.name.clone());
                if f.type_params.is_empty() && f.name != "main" {
                    arity.insert(f.name.clone(), f.params.len());
                }
            }
            GoItem::Var(n, ..) => {
                occupied.insert(n.clone());
            }
            _ => {}
        }
    }
    let mut graph: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for item in funcs.iter() {
        let GoItem::Func(f) = item else { continue };
        if !arity.contains_key(&f.name) {
            continue;
        }
        let mut out = BTreeSet::new();
        each_sync_call_stmts(&f.body, &mut |name, n| {
            if arity.get(name) == Some(&n) {
                out.insert(name.to_string());
            }
        });
        graph.insert(f.name.clone(), out);
    }
    let groups = recursive_groups(&graph);
    if groups.is_empty() {
        return;
    }
    // name -> (group index, twin name)
    let mut member: HashMap<String, (usize, String)> = HashMap::new();
    for (gi, g) in groups.iter().enumerate() {
        for name in g {
            let twin = fresh_twin(name, &occupied);
            occupied.insert(twin.clone());
            member.insert(name.clone(), (gi, twin));
        }
    }

    let old = std::mem::take(funcs);
    for item in old {
        let GoItem::Func(f) = item else {
            funcs.push(item);
            continue;
        };
        let Some((gi, twin)) = member.get(&f.name).cloned() else {
            funcs.push(GoItem::Func(f));
            continue;
        };
        let targets: HashMap<String, String> = groups[gi]
            .iter()
            .map(|n| (n.clone(), member[n].1.clone()))
            .collect();
        let (wrapper, rec) = split(f, &twin, &targets, &arity);
        funcs.push(GoItem::Func(wrapper));
        funcs.push(GoItem::Func(rec));
    }
}

/// A twin name not used by any other item.
fn fresh_twin(name: &str, occupied: &HashSet<String>) -> String {
    let mut twin = format!("{name}{REC_SUFFIX}");
    let mut i = 0;
    while occupied.contains(&twin) {
        i += 1;
        twin = format!("{name}{REC_SUFFIX}{i}");
    }
    twin
}

/// Split a guarded function into its public wrapper and its depth twin.
fn split(
    f: GoFuncDecl,
    twin: &str,
    targets: &HashMap<String, String>,
    arity: &HashMap<String, usize>,
) -> (GoFuncDecl, GoFuncDecl) {
    let wrapper_params: Vec<GoParam> = f
        .params
        .iter()
        .enumerate()
        .map(|(i, p)| GoParam {
            name: format!("__skyArg{i}"),
            ty: p.ty.clone(),
        })
        .collect();
    let mut forward: Vec<GoExpr> = wrapper_params
        .iter()
        .map(|p| ident(&p.name, p.ty.clone()))
        .collect();
    forward.push(GoExpr::new(GoExprKind::IntLit(0), int()));
    let twin_ty = GoTy::Func(
        f.params
            .iter()
            .map(|p| p.ty.clone())
            .chain(std::iter::once(int()))
            .collect(),
        Box::new(f.ret.clone()),
    );
    let wrapper = GoFuncDecl {
        name: f.name.clone(),
        type_params: Vec::new(),
        params: wrapper_params,
        ret: f.ret.clone(),
        body: vec![GoStmt::Return(Some(GoExpr::new(
            GoExprKind::Call(Box::new(ident(twin, twin_ty)), forward),
            f.ret.clone(),
        )))],
        doc: f.doc,
    };
    let mut body = f.body;
    rewrite_stmts(&mut body, &|name, n| {
        targets
            .get(name)
            .filter(|_| arity.get(name) == Some(&n))
            .cloned()
    });
    let mut rec_body = vec![guard_stmt()];
    rec_body.extend(body);
    let mut params = f.params;
    params.push(GoParam {
        name: DEPTH.to_string(),
        ty: int(),
    });
    let rec = GoFuncDecl {
        name: twin.to_string(),
        type_params: Vec::new(),
        params,
        ret: f.ret,
        body: rec_body,
        doc: None,
    };
    (wrapper, rec)
}

// ---- recursive let groups ------------------------------------------------

/// Guard the recursive `let`-bound function groups in a statement list and in
/// every list nested in it (closures included).
fn local_groups(stmts: &mut Vec<GoStmt>) {
    // Nested lists first, so a group inside a local function's own body is
    // guarded before that body moves into a twin.
    for s in stmts.iter_mut() {
        each_child_list(s, &mut local_groups);
    }
    // The candidates: `var n func(…) R` with an `n = func(…) R {…}` in the
    // same list.
    let mut decl: HashMap<String, usize> = HashMap::new();
    for s in stmts.iter() {
        if let GoStmt::VarDecl(n, GoTy::Func(ps, _)) = s {
            decl.insert(n.clone(), ps.len());
        }
    }
    if decl.is_empty() {
        return;
    }
    let mut graph: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for s in stmts.iter() {
        if let GoStmt::Assign(n, e) = s {
            if let (Some(&k), GoExprKind::FuncLit(params, _, body)) = (decl.get(n), &e.kind) {
                if params.len() != k {
                    continue;
                }
                let mut out = BTreeSet::new();
                each_sync_call_stmts(body, &mut |name, args| {
                    if decl.get(name) == Some(&args) {
                        out.insert(name.to_string());
                    }
                });
                graph.insert(n.clone(), out);
            }
        }
    }
    let groups = recursive_groups(&graph);
    if groups.is_empty() {
        return;
    }
    let mut member: HashMap<String, (usize, String)> = HashMap::new();
    for (gi, g) in groups.iter().enumerate() {
        for n in g {
            member.insert(n.clone(), (gi, format!("{n}{REC_SUFFIX}")));
        }
    }
    let old = std::mem::take(stmts);
    for s in old {
        match s {
            GoStmt::VarDecl(n, ty) if member.contains_key(&n) => {
                let twin = member[&n].1.clone();
                let twin_ty = match &ty {
                    GoTy::Func(ps, ret) => GoTy::Func(
                        ps.iter().cloned().chain(std::iter::once(int())).collect(),
                        ret.clone(),
                    ),
                    _ => unreachable!("a member of a local group is declared with a func type"),
                };
                stmts.push(GoStmt::VarDecl(n, ty));
                stmts.push(GoStmt::VarDecl(twin, twin_ty));
            }
            GoStmt::Assign(n, e) if member.contains_key(&n) => {
                let (gi, twin) = member[&n].clone();
                let (kind, fn_ty) = e.into_parts();
                let GoExprKind::FuncLit(params, ret, body) = kind else {
                    unreachable!("a member of a local group is assigned a closure")
                };
                let targets: HashMap<String, String> = groups[gi]
                    .iter()
                    .map(|m| (m.clone(), member[m].1.clone()))
                    .collect();
                let mut body = body;
                rewrite_stmts(&mut body, &|name, args| {
                    targets
                        .get(name)
                        .filter(|_| decl.get(name) == Some(&args))
                        .cloned()
                });
                let mut rec_body = vec![guard_stmt()];
                rec_body.extend(body);
                let wrapper_params: Vec<GoParam> = params
                    .iter()
                    .enumerate()
                    .map(|(i, p)| GoParam {
                        name: format!("__skyArg{i}"),
                        ty: p.ty.clone(),
                    })
                    .collect();
                let mut forward: Vec<GoExpr> = wrapper_params
                    .iter()
                    .map(|p| ident(&p.name, p.ty.clone()))
                    .collect();
                forward.push(GoExpr::new(GoExprKind::IntLit(0), int()));
                let mut rec_params = params;
                rec_params.push(GoParam {
                    name: DEPTH.to_string(),
                    ty: int(),
                });
                let twin_ty = GoTy::Func(
                    rec_params.iter().map(|p| p.ty.clone()).collect(),
                    Box::new(ret.clone()),
                );
                stmts.push(GoStmt::Assign(
                    twin.clone(),
                    GoExpr::new(
                        GoExprKind::FuncLit(rec_params, ret.clone(), rec_body),
                        twin_ty.clone(),
                    ),
                ));
                let call = GoExpr::new(
                    GoExprKind::Call(Box::new(ident(&twin, twin_ty)), forward),
                    ret.clone(),
                );
                stmts.push(GoStmt::Assign(
                    n,
                    GoExpr::new(
                        GoExprKind::FuncLit(wrapper_params, ret, vec![GoStmt::Return(Some(call))]),
                        fn_ty,
                    ),
                ));
            }
            other => stmts.push(other),
        }
    }
}

/// Apply `f` to every statement list directly nested in `s`, including the
/// bodies of the closures in its expressions.
fn each_child_list(s: &mut GoStmt, f: &mut dyn FnMut(&mut Vec<GoStmt>)) {
    match s {
        GoStmt::Expr(e)
        | GoStmt::Short(_, e)
        | GoStmt::Discard(e)
        | GoStmt::Assign(_, e)
        | GoStmt::Return(Some(e)) => each_closure_list(e, f),
        GoStmt::AssignField(b, _, v) => {
            each_closure_list(b, f);
            each_closure_list(v, f);
        }
        GoStmt::Loop(b) | GoStmt::Scope(b) => f(b),
        GoStmt::If(c, t, e) => {
            each_closure_list(c, f);
            f(t);
            f(e);
        }
        GoStmt::IfTypeAssert { subj, then, .. } => {
            each_closure_list(subj, f);
            f(then);
        }
        GoStmt::VarDecl(..) | GoStmt::Continue | GoStmt::Return(None) | GoStmt::Comment(_) => {}
    }
}

/// Apply `f` to the body of every closure and IIFE in `e`.
fn each_closure_list(e: &mut GoExpr, f: &mut dyn FnMut(&mut Vec<GoStmt>)) {
    base::ensure_stack(|| match &mut e.kind {
        GoExprKind::FuncLit(_, _, body) | GoExprKind::Block(body) => f(body),
        GoExprKind::Call(c, args) => {
            each_closure_list(c, f);
            for a in args {
                each_closure_list(a, f);
            }
        }
        GoExprKind::GenericCall(_, _, args) | GoExprKind::SliceLit(_, args) => {
            for a in args {
                each_closure_list(a, f);
            }
        }
        GoExprKind::StructLit(_, fields) => {
            for (_, v) in fields {
                each_closure_list(v, f);
            }
        }
        GoExprKind::Selector(b, _) | GoExprKind::TypeAssert(b, _) | GoExprKind::Widen(b) => {
            each_closure_list(b, f)
        }
        GoExprKind::Index(b, i) | GoExprKind::Binary(_, b, i) => {
            each_closure_list(b, f);
            each_closure_list(i, f);
        }
        GoExprKind::Coerce { inner, .. } => each_closure_list(inner, f),
        GoExprKind::Ident(_)
        | GoExprKind::IntLit(_)
        | GoExprKind::FloatLit(_)
        | GoExprKind::StrLit(_)
        | GoExprKind::BoolLit(_)
        | GoExprKind::Nil => {}
    })
}

// ---- synchronous calls ---------------------------------------------------

/// Every call `name(args)` made in the frame that runs `stmts`: `(name, arg
/// count)`. A closure called at once (an IIFE) runs in that frame; any other
/// closure is a function value and is not entered.
fn each_sync_call_stmts(stmts: &[GoStmt], f: &mut dyn FnMut(&str, usize)) {
    for s in stmts {
        match s {
            GoStmt::Expr(e)
            | GoStmt::Short(_, e)
            | GoStmt::Discard(e)
            | GoStmt::Assign(_, e)
            | GoStmt::Return(Some(e)) => each_sync_call(e, f),
            GoStmt::AssignField(b, _, v) => {
                each_sync_call(b, f);
                each_sync_call(v, f);
            }
            GoStmt::Loop(b) | GoStmt::Scope(b) => each_sync_call_stmts(b, f),
            GoStmt::If(c, t, e) => {
                each_sync_call(c, f);
                each_sync_call_stmts(t, f);
                each_sync_call_stmts(e, f);
            }
            GoStmt::IfTypeAssert { subj, then, .. } => {
                each_sync_call(subj, f);
                each_sync_call_stmts(then, f);
            }
            GoStmt::VarDecl(..) | GoStmt::Continue | GoStmt::Return(None) | GoStmt::Comment(_) => {}
        }
    }
}

fn each_sync_call(e: &GoExpr, f: &mut dyn FnMut(&str, usize)) {
    base::ensure_stack(|| match &e.kind {
        GoExprKind::Call(c, args) => {
            match &c.kind {
                GoExprKind::Ident(name) => f(name, args.len()),
                // An IIFE: its body runs here.
                GoExprKind::FuncLit(_, _, body) => each_sync_call_stmts(body, f),
                _ => each_sync_call(c, f),
            }
            for a in args {
                each_sync_call(a, f);
            }
        }
        GoExprKind::Block(body) => each_sync_call_stmts(body, f),
        // A function value: not entered (see the module docs).
        GoExprKind::FuncLit(..) => {}
        GoExprKind::GenericCall(_, _, args) | GoExprKind::SliceLit(_, args) => {
            for a in args {
                each_sync_call(a, f);
            }
        }
        GoExprKind::StructLit(_, fields) => {
            for (_, v) in fields {
                each_sync_call(v, f);
            }
        }
        GoExprKind::Selector(b, _) | GoExprKind::TypeAssert(b, _) | GoExprKind::Widen(b) => {
            each_sync_call(b, f)
        }
        GoExprKind::Index(b, i) | GoExprKind::Binary(_, b, i) => {
            each_sync_call(b, f);
            each_sync_call(i, f);
        }
        GoExprKind::Coerce { inner, .. } => each_sync_call(inner, f),
        GoExprKind::Ident(_)
        | GoExprKind::IntLit(_)
        | GoExprKind::FloatLit(_)
        | GoExprKind::StrLit(_)
        | GoExprKind::BoolLit(_)
        | GoExprKind::Nil => {}
    })
}

/// Point every synchronous call that `target` maps (`name`, arg count) ->
/// `Some(twin)` at the twin, with `__skyDepth + 1` appended. The walk is the
/// one `each_sync_call` makes, so exactly the edges of the graph are rewritten.
fn rewrite_stmts(stmts: &mut [GoStmt], target: &dyn Fn(&str, usize) -> Option<String>) {
    for s in stmts {
        match s {
            GoStmt::Expr(e)
            | GoStmt::Short(_, e)
            | GoStmt::Discard(e)
            | GoStmt::Assign(_, e)
            | GoStmt::Return(Some(e)) => rewrite(e, target),
            GoStmt::AssignField(b, _, v) => {
                rewrite(b, target);
                rewrite(v, target);
            }
            GoStmt::Loop(b) | GoStmt::Scope(b) => rewrite_stmts(b, target),
            GoStmt::If(c, t, e) => {
                rewrite(c, target);
                rewrite_stmts(t, target);
                rewrite_stmts(e, target);
            }
            GoStmt::IfTypeAssert { subj, then, .. } => {
                rewrite(subj, target);
                rewrite_stmts(then, target);
            }
            GoStmt::VarDecl(..) | GoStmt::Continue | GoStmt::Return(None) | GoStmt::Comment(_) => {}
        }
    }
}

fn rewrite(e: &mut GoExpr, target: &dyn Fn(&str, usize) -> Option<String>) {
    base::ensure_stack(|| match &mut e.kind {
        GoExprKind::Call(c, args) => {
            for a in args.iter_mut() {
                rewrite(a, target);
            }
            let twin = match &mut c.kind {
                GoExprKind::Ident(name) => target(name, args.len()),
                GoExprKind::FuncLit(_, _, body) => {
                    rewrite_stmts(body, target);
                    None
                }
                _ => {
                    rewrite(c, target);
                    None
                }
            };
            if let Some(twin) = twin {
                let mut ps: Vec<GoTy> = args.iter().map(|a| a.ty.clone()).collect();
                ps.push(int());
                let ret = match &c.ty {
                    GoTy::Func(_, r) => r.clone(),
                    _ => Box::new(e.ty.clone()),
                };
                **c = ident(&twin, GoTy::Func(ps, ret));
                args.push(next_depth());
            }
        }
        GoExprKind::Block(body) => rewrite_stmts(body, target),
        GoExprKind::FuncLit(..) => {}
        GoExprKind::GenericCall(_, _, args) | GoExprKind::SliceLit(_, args) => {
            for a in args {
                rewrite(a, target);
            }
        }
        GoExprKind::StructLit(_, fields) => {
            for (_, v) in fields {
                rewrite(v, target);
            }
        }
        GoExprKind::Selector(b, _) | GoExprKind::TypeAssert(b, _) | GoExprKind::Widen(b) => {
            rewrite(b, target)
        }
        GoExprKind::Index(b, i) | GoExprKind::Binary(_, b, i) => {
            rewrite(b, target);
            rewrite(i, target);
        }
        GoExprKind::Coerce { inner, .. } => rewrite(inner, target),
        GoExprKind::Ident(_)
        | GoExprKind::IntLit(_)
        | GoExprKind::FloatLit(_)
        | GoExprKind::StrLit(_)
        | GoExprKind::BoolLit(_)
        | GoExprKind::Nil => {}
    })
}

// ---- the stack byte guard (v0.32.6 C4) -------------------------------------

/// The runtime's stack byte check (`runtime-go/rt/stack_guard.go`).
pub(crate) const STACK_GUARD: &str = "rt.StackGuard";

/// `rt.StackGuard()` as a statement.
fn stack_guard_stmt() -> GoStmt {
    GoStmt::Expr(GoExpr::new(
        GoExprKind::Call(Box::new(ident(STACK_GUARD, GoTy::Any)), vec![]),
        GoTy::Unit,
    ))
}

/// Put `rt.StackGuard()` at the entry of every emitted function and closure
/// that may take part in a recursion the depth twins cannot count. Runs after
/// [`guard_recursion`]. The local rule, per function body and per closure
/// body (a closure called at once, an IIFE, belongs to its enclosing frame):
///
/// * a top-level function in a recursive group of the full call graph (calls
///   of generic functions included) that has no depth twin;
/// * a frame that calls a function value: a parameter, a local, a field, a
///   method value, the result of a call;
/// * a frame that calls into the runtime, an FFI binding or any other Go
///   package with a function argument.
///
/// Every cycle of calls passes one of these. A cycle made only of direct
/// calls is a recursive group (twinned, or guarded by the first rule). Any
/// other cycle has an edge through a function value, and the frame that makes
/// that call is guarded: in emitted code by the second rule, in the runtime by
/// the gate `TestEveryRuntimeRecursionIsStackGuarded`, which also covers a
/// runtime function the third rule hands a callback to. A closure that only
/// computes (`\x -> x * 2`) is not guarded, so a hot `List.map` lambda pays
/// nothing. A depth twin needs no StackGuard: `rt.RecGuard` measures the stack
/// every 64 levels and at depth 0, where every entry from outside starts.
///
/// The guard adds no narrowing (doc 14: no origin touched; `xtask
/// coerce-floor` does not move).
pub(crate) fn guard_stack(items: &mut Vec<GoItem>) {
    let mut top: HashSet<String> = HashSet::new();
    let mut func_vars: HashSet<String> = HashSet::new();
    for item in items.iter() {
        match item {
            GoItem::Func(f) => {
                top.insert(f.name.clone());
            }
            GoItem::Var(n, GoTy::Func(..), _) => {
                func_vars.insert(n.clone());
            }
            _ => {}
        }
    }
    // The full call graph: direct and generic calls between top-level
    // functions, made in the function's own frame.
    let mut graph: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for item in items.iter() {
        let GoItem::Func(f) = item else { continue };
        let mut out = BTreeSet::new();
        frame_calls(&f.body, &mut |name| {
            if top.contains(name) {
                out.insert(name.to_string());
            }
        });
        graph.insert(f.name.clone(), out);
    }
    let in_group: HashSet<String> = recursive_groups(&graph).into_iter().flatten().collect();
    let plan = LeafPlan::new(items, &in_group, &func_vars);
    for item in items.iter_mut() {
        match item {
            GoItem::Func(f) => {
                let locals = local_names(&f.params, &f.body);
                let need = !starts_with_guard(&f.body)
                    && (in_group.contains(&f.name)
                        || frame_needs_guard(&f.body, &locals, &func_vars));
                guard_closures_stmts(&mut f.body, &locals, &func_vars);
                if need {
                    f.body.insert(0, stack_guard_stmt());
                }
            }
            GoItem::Var(_, _, Some(e)) => {
                let locals = local_names(&[], &[GoStmt::Expr(e.clone())]);
                guard_closures(e, &locals, &func_vars);
            }
            GoItem::Init(stmts) => {
                let locals = local_names(&[], stmts);
                guard_closures_stmts(stmts, &locals, &func_vars);
            }
            _ => {}
        }
    }
    plan.apply(items);
}

// ---- leaf twins (v0.32.6 C4 perf) -----------------------------------------
//
// `step f x = f (f x)` calls its function parameter, so it opens with
// `rt.StackGuard()`. The guard costs about 2 ns, and the call to it makes the
// function too costly for Go's inliner, so a call `step (\y -> y + 1) x`
// also loses the inlining of `step` and of the closure: measured 165 µs
// unguarded and 628 µs guarded for 100,000 calls (docs/perf/runs/
// c4-guard-cost-20261205).
//
// The guard is there for a recursion through the function value. When every
// function argument of a call is a LEAF (a closure literal or a top-level
// function whose own frame calls no Sky function and no function value, and
// hands no function to Go code), the function value cannot lead back into
// Sky code, so no recursion passes through it. Such a call goes to
// `<F>__skyleaf`, a copy of F with no guard. F qualifies when it is in no
// recursive group and its guard is needed only because it calls its own
// function parameters (not a field, a local, a result or Go code with a
// function argument). A cycle through `F__skyleaf` would have to continue
// through one of its leaf arguments, which make no Sky call, or through its
// direct callees, which are F's and form no recursive group with F. Any other
// call keeps the guarded F, so a deep recursion through a callback is still
// refused.

/// The suffix of a function's unguarded copy for leaf arguments.
pub(crate) const LEAF_SUFFIX: &str = "__skyleaf";

struct LeafPlan {
    /// Function name -> which parameters have a Go func type.
    cands: HashMap<String, Vec<bool>>,
    /// Top-level functions whose frame is a leaf (usable as a leaf argument).
    leaf_top: HashSet<String>,
}

impl LeafPlan {
    fn new(items: &[GoItem], in_group: &HashSet<String>, func_vars: &HashSet<String>) -> LeafPlan {
        let mut cands = HashMap::new();
        let mut leaf_top = HashSet::new();
        for item in items {
            let GoItem::Func(f) = item else { continue };
            if leaf_frame(&f.body) {
                leaf_top.insert(f.name.clone());
            }
            if f.name == "main"
                || in_group.contains(&f.name)
                || f.name.contains(REC_SUFFIX)
                || starts_with_guard(&f.body)
            {
                continue;
            }
            let locals = local_names(&f.params, &f.body);
            if !frame_needs_guard(&f.body, &locals, func_vars) {
                continue;
            }
            let fparams: HashSet<String> = f
                .params
                .iter()
                .filter(|p| matches!(p.ty, GoTy::Func(..)))
                .map(|p| p.name.clone())
                .collect();
            // A parameter rebound in the body is not the argument any more.
            let mut rebound = false;
            each_binding(&f.body, &mut |n| rebound |= fparams.contains(n));
            if fparams.is_empty()
                || rebound
                || frame_needs_guard_except(&f.body, &locals, func_vars, &fparams)
            {
                continue;
            }
            cands.insert(
                f.name.clone(),
                f.params
                    .iter()
                    .map(|p| matches!(p.ty, GoTy::Func(..)))
                    .collect(),
            );
        }
        LeafPlan { cands, leaf_top }
    }

    /// Rewrite every call whose function arguments are all leaves to the
    /// unguarded copy, then add the copies that are called.
    fn apply(&self, items: &mut Vec<GoItem>) {
        if self.cands.is_empty() {
            return;
        }
        let mut used: BTreeSet<String> = BTreeSet::new();
        for item in items.iter_mut() {
            match item {
                GoItem::Func(f) => {
                    for s in f.body.iter_mut() {
                        each_child_list_mut_exprs(s, &mut |e| self.rewrite(e, &mut used));
                    }
                }
                GoItem::Var(_, _, Some(e)) => self.rewrite(e, &mut used),
                GoItem::Init(stmts) => {
                    for s in stmts.iter_mut() {
                        each_child_list_mut_exprs(s, &mut |e| self.rewrite(e, &mut used));
                    }
                }
                _ => {}
            }
        }
        let mut twins = Vec::new();
        for item in items.iter() {
            let GoItem::Func(f) = item else { continue };
            if !used.contains(&f.name) {
                continue;
            }
            let mut t = f.clone();
            t.name = format!("{}{LEAF_SUFFIX}", f.name);
            if starts_with_guard(&t.body) {
                t.body.remove(0);
            }
            t.doc = None;
            twins.push(GoItem::Func(t));
        }
        items.extend(twins);
    }

    fn leaf_arg(&self, a: &GoExpr) -> bool {
        match &a.kind {
            GoExprKind::FuncLit(_, _, body) => leaf_frame(body),
            GoExprKind::Ident(n) => self.leaf_top.contains(n),
            GoExprKind::Widen(inner) | GoExprKind::Coerce { inner, .. } => self.leaf_arg(inner),
            _ => false,
        }
    }

    fn qualifies(&self, name: &str, args: &[GoExpr]) -> bool {
        let Some(shape) = self.cands.get(name) else {
            return false;
        };
        shape.len() == args.len()
            && shape
                .iter()
                .zip(args)
                .all(|(is_fn, a)| !*is_fn || self.leaf_arg(a))
    }

    fn rewrite(&self, e: &mut GoExpr, used: &mut BTreeSet<String>) {
        base::ensure_stack(|| match &mut e.kind {
            GoExprKind::Call(c, args) => {
                let hit = match &c.kind {
                    GoExprKind::Ident(n) if self.qualifies(n, args) => Some(n.clone()),
                    _ => None,
                };
                if let Some(n) = hit {
                    used.insert(n.clone());
                    c.kind = GoExprKind::Ident(format!("{n}{LEAF_SUFFIX}"));
                } else {
                    self.rewrite(c, used);
                }
                for a in args.iter_mut() {
                    self.rewrite(a, used);
                }
            }
            GoExprKind::GenericCall(n, _, args) => {
                if self.qualifies(n, args) {
                    used.insert(n.clone());
                    *n = format!("{n}{LEAF_SUFFIX}");
                }
                for a in args.iter_mut() {
                    self.rewrite(a, used);
                }
            }
            GoExprKind::FuncLit(_, _, body) | GoExprKind::Block(body) => {
                for s in body.iter_mut() {
                    each_child_list_mut_exprs(s, &mut |e| self.rewrite(e, used));
                }
            }
            GoExprKind::SliceLit(_, args) => {
                for a in args.iter_mut() {
                    self.rewrite(a, used);
                }
            }
            GoExprKind::StructLit(_, fields) => {
                for (_, v) in fields.iter_mut() {
                    self.rewrite(v, used);
                }
            }
            GoExprKind::Selector(b, _) | GoExprKind::TypeAssert(b, _) | GoExprKind::Widen(b) => {
                self.rewrite(b, used)
            }
            GoExprKind::Index(b, i) | GoExprKind::Binary(_, b, i) => {
                self.rewrite(b, used);
                self.rewrite(i, used);
            }
            GoExprKind::Coerce { inner, .. } => self.rewrite(inner, used),
            GoExprKind::Ident(_)
            | GoExprKind::IntLit(_)
            | GoExprKind::FloatLit(_)
            | GoExprKind::StrLit(_)
            | GoExprKind::BoolLit(_)
            | GoExprKind::Nil => {}
        })
    }
}

/// Whether the frame that runs `stmts` is a leaf: every call it makes (IIFEs
/// entered) is a call of a package-qualified name (`rt.AddInt`, `pkg.F`) with
/// no function argument. It calls no Sky function, no function value and
/// hands no function to Go code, so nothing it calls can lead back into Sky
/// code except through a Go frame that is itself guarded (the runtime gate
/// `TestEveryRuntimeRecursionIsStackGuarded`).
fn leaf_frame(stmts: &[GoStmt]) -> bool {
    let mut leaf = true;
    each_frame_stmts(stmts, &mut |e| {
        if !leaf {
            return;
        }
        match &e.kind {
            GoExprKind::Call(c, args) => match &c.kind {
                GoExprKind::Ident(n) => {
                    leaf = is_qualified(n) && n != STACK_GUARD && !args.iter().any(is_func_arg)
                }
                GoExprKind::FuncLit(..) => {}
                _ => leaf = false,
            },
            GoExprKind::GenericCall(n, _, args) => {
                leaf = is_qualified(n) && !args.iter().any(is_func_arg)
            }
            _ => {}
        }
    });
    leaf
}

/// Every name the statements bind (`:=`, `=`, `var`, a type-switch binder),
/// closures included.
fn each_binding(stmts: &[GoStmt], f: &mut dyn FnMut(&str)) {
    let mut l = Locals {
        values: HashSet::new(),
        closures: HashSet::new(),
    };
    collect_locals(stmts, &mut l);
    for n in l.values.iter().chain(l.closures.iter()) {
        f(n);
    }
}

/// The body already opens with a guard: a depth twin's `rt.RecGuard` or a
/// `rt.StackGuard`.
fn starts_with_guard(body: &[GoStmt]) -> bool {
    matches!(body.first(), Some(GoStmt::Expr(GoExpr { kind, .. }))
        if matches!(kind, GoExprKind::Call(c, _)
            if matches!(&c.kind, GoExprKind::Ident(n) if n == GUARD || n == STACK_GUARD)))
}

/// Every named callee (`name(args)`, `name[T](args)`) of the frame that runs
/// `stmts` (IIFEs included, closures not entered).
fn frame_calls(stmts: &[GoStmt], f: &mut dyn FnMut(&str)) {
    each_frame_stmts(stmts, &mut |e| match &e.kind {
        GoExprKind::Call(c, _) => {
            if let GoExprKind::Ident(n) = &c.kind {
                f(n);
            }
        }
        GoExprKind::GenericCall(n, _, _) => f(n),
        _ => {}
    });
}

/// Visit every expression evaluated in the frame that runs `stmts`: the
/// bodies of IIFEs (`Block`, a called `FuncLit`) are entered, a closure value
/// is not.
fn each_frame_stmts(stmts: &[GoStmt], f: &mut dyn FnMut(&GoExpr)) {
    for s in stmts {
        match s {
            GoStmt::Expr(e)
            | GoStmt::Short(_, e)
            | GoStmt::Discard(e)
            | GoStmt::Assign(_, e)
            | GoStmt::Return(Some(e)) => each_frame_expr(e, f),
            GoStmt::AssignField(b, _, v) => {
                each_frame_expr(b, f);
                each_frame_expr(v, f);
            }
            GoStmt::Loop(b) | GoStmt::Scope(b) => each_frame_stmts(b, f),
            GoStmt::If(c, t, e) => {
                each_frame_expr(c, f);
                each_frame_stmts(t, f);
                each_frame_stmts(e, f);
            }
            GoStmt::IfTypeAssert { subj, then, .. } => {
                each_frame_expr(subj, f);
                each_frame_stmts(then, f);
            }
            GoStmt::VarDecl(..) | GoStmt::Continue | GoStmt::Return(None) | GoStmt::Comment(_) => {}
        }
    }
}

fn each_frame_expr(e: &GoExpr, f: &mut dyn FnMut(&GoExpr)) {
    base::ensure_stack(|| {
        f(e);
        match &e.kind {
            GoExprKind::Call(c, args) => {
                match &c.kind {
                    GoExprKind::FuncLit(_, _, body) => each_frame_stmts(body, f),
                    _ => each_frame_expr(c, f),
                }
                for a in args {
                    each_frame_expr(a, f);
                }
            }
            GoExprKind::Block(body) => each_frame_stmts(body, f),
            GoExprKind::FuncLit(..) => {}
            GoExprKind::GenericCall(_, _, args) | GoExprKind::SliceLit(_, args) => {
                for a in args {
                    each_frame_expr(a, f);
                }
            }
            GoExprKind::StructLit(_, fields) => {
                for (_, v) in fields {
                    each_frame_expr(v, f);
                }
            }
            GoExprKind::Selector(b, _) | GoExprKind::TypeAssert(b, _) | GoExprKind::Widen(b) => {
                each_frame_expr(b, f)
            }
            GoExprKind::Index(b, i) | GoExprKind::Binary(_, b, i) => {
                each_frame_expr(b, f);
                each_frame_expr(i, f);
            }
            GoExprKind::Coerce { inner, .. } => each_frame_expr(inner, f),
            GoExprKind::Ident(_)
            | GoExprKind::IntLit(_)
            | GoExprKind::FloatLit(_)
            | GoExprKind::StrLit(_)
            | GoExprKind::BoolLit(_)
            | GoExprKind::Nil => {}
        }
    })
}

/// Names bound inside a function: its parameters, and every parameter and
/// local of the statements and closures in its body. A local bound to a
/// closure literal with `:=` (a non-recursive `let` function) is a known
/// function, not a value: it is in `closures`.
struct Locals {
    values: HashSet<String>,
    closures: HashSet<String>,
}

fn local_names(params: &[GoParam], body: &[GoStmt]) -> Locals {
    let mut l = Locals {
        values: params.iter().map(|p| p.name.clone()).collect(),
        closures: HashSet::new(),
    };
    collect_locals(body, &mut l);
    // A name bound twice (a closure and a value) is a value.
    let both: Vec<String> = l.closures.intersection(&l.values).cloned().collect();
    for n in both {
        l.closures.remove(&n);
    }
    l
}

fn collect_locals(stmts: &[GoStmt], l: &mut Locals) {
    for s in stmts {
        match s {
            GoStmt::Short(n, e) => {
                if matches!(e.kind, GoExprKind::FuncLit(..)) && !l.closures.contains(n) {
                    l.closures.insert(n.clone());
                } else {
                    l.values.insert(n.clone());
                }
                collect_locals_expr(e, l);
            }
            GoStmt::VarDecl(n, _) => {
                l.values.insert(n.clone());
            }
            GoStmt::Expr(e) | GoStmt::Discard(e) | GoStmt::Return(Some(e)) => {
                collect_locals_expr(e, l)
            }
            GoStmt::Assign(n, e) => {
                l.values.insert(n.clone());
                collect_locals_expr(e, l);
            }
            GoStmt::AssignField(b, _, v) => {
                collect_locals_expr(b, l);
                collect_locals_expr(v, l);
            }
            GoStmt::Loop(b) | GoStmt::Scope(b) => collect_locals(b, l),
            GoStmt::If(c, t, e) => {
                collect_locals_expr(c, l);
                collect_locals(t, l);
                collect_locals(e, l);
            }
            GoStmt::IfTypeAssert {
                binder,
                ok,
                subj,
                then,
                ..
            } => {
                l.values.insert(binder.clone());
                l.values.insert(ok.clone());
                collect_locals_expr(subj, l);
                collect_locals(then, l);
            }
            GoStmt::Continue | GoStmt::Return(None) | GoStmt::Comment(_) => {}
        }
    }
}

fn collect_locals_expr(e: &GoExpr, l: &mut Locals) {
    base::ensure_stack(|| match &e.kind {
        GoExprKind::FuncLit(params, _, body) => {
            for p in params {
                l.values.insert(p.name.clone());
            }
            collect_locals(body, l);
        }
        GoExprKind::Block(body) => collect_locals(body, l),
        GoExprKind::Call(c, args) => {
            collect_locals_expr(c, l);
            for a in args {
                collect_locals_expr(a, l);
            }
        }
        GoExprKind::GenericCall(_, _, args) | GoExprKind::SliceLit(_, args) => {
            for a in args {
                collect_locals_expr(a, l);
            }
        }
        GoExprKind::StructLit(_, fields) => {
            for (_, v) in fields {
                collect_locals_expr(v, l);
            }
        }
        GoExprKind::Selector(b, _) | GoExprKind::TypeAssert(b, _) | GoExprKind::Widen(b) => {
            collect_locals_expr(b, l)
        }
        GoExprKind::Index(b, i) | GoExprKind::Binary(_, b, i) => {
            collect_locals_expr(b, l);
            collect_locals_expr(i, l);
        }
        GoExprKind::Coerce { inner, .. } => collect_locals_expr(inner, l),
        GoExprKind::Ident(_)
        | GoExprKind::IntLit(_)
        | GoExprKind::FloatLit(_)
        | GoExprKind::StrLit(_)
        | GoExprKind::BoolLit(_)
        | GoExprKind::Nil => {}
    })
}

/// A function argument: a closure literal, or a value of a Go func type.
fn is_func_arg(a: &GoExpr) -> bool {
    match &a.kind {
        GoExprKind::FuncLit(..) => true,
        GoExprKind::Widen(inner) | GoExprKind::Coerce { inner, .. } => is_func_arg(inner),
        _ => matches!(a.ty, GoTy::Func(..)),
    }
}

/// A package-qualified name (`rt.List_map`, `pkg.Func`): a call into Go code
/// the compiler did not emit.
fn is_qualified(name: &str) -> bool {
    name.contains('.')
}

/// Whether the frame that runs `stmts` calls a function value, or calls into
/// Go code (runtime, FFI) with a function argument (see [`guard_stack`]).
fn frame_needs_guard(stmts: &[GoStmt], locals: &Locals, func_vars: &HashSet<String>) -> bool {
    frame_needs_guard_except(stmts, locals, func_vars, &HashSet::new())
}

/// [`frame_needs_guard`], except that a call of a name in `exempt` (a
/// function-typed parameter of the frame's own function) does not count.
fn frame_needs_guard_except(
    stmts: &[GoStmt],
    locals: &Locals,
    func_vars: &HashSet<String>,
    exempt: &HashSet<String>,
) -> bool {
    let mut need = false;
    each_frame_stmts(stmts, &mut |e| {
        if need {
            return;
        }
        match &e.kind {
            GoExprKind::Call(c, args) => match &c.kind {
                GoExprKind::Ident(n) => {
                    if is_qualified(n) {
                        need = args.iter().any(is_func_arg);
                    } else if n.contains(REC_SUFFIX) {
                        // A depth twin: RecGuard measures the stack in it.
                    } else if locals.closures.contains(n) || exempt.contains(n) {
                        // A non-recursive `let` function: a known callee. Or
                        // an exempt parameter (see [`leaf_twins`]).
                    } else if locals.values.contains(n) || func_vars.contains(n) {
                        need = true;
                    }
                }
                // An IIFE runs in this frame (its body is visited).
                GoExprKind::FuncLit(..) => {}
                GoExprKind::Selector(b, _) => {
                    // `pkg.F(…)` written as a selector is a qualified call;
                    // anything else is a method value or a func-typed field.
                    need = match &b.kind {
                        GoExprKind::Ident(p)
                            if !locals.values.contains(p) && !locals.closures.contains(p) =>
                        {
                            args.iter().any(is_func_arg)
                        }
                        _ => true,
                    };
                }
                _ => need = true,
            },
            GoExprKind::GenericCall(n, _, args) if is_qualified(n) => {
                need = args.iter().any(is_func_arg);
            }
            _ => {}
        }
    });
    need
}

/// Guard every closure in `stmts` (not an IIFE) whose own frame needs it.
fn guard_closures_stmts(stmts: &mut [GoStmt], locals: &Locals, func_vars: &HashSet<String>) {
    for s in stmts.iter_mut() {
        each_child_list_mut_exprs(s, &mut |e| guard_closures(e, locals, func_vars));
    }
}

/// Apply `f` to each expression of `s`, and to each statement list nested in
/// it through `guard_closures_stmts`.
fn each_child_list_mut_exprs(s: &mut GoStmt, f: &mut dyn FnMut(&mut GoExpr)) {
    match s {
        GoStmt::Expr(e)
        | GoStmt::Short(_, e)
        | GoStmt::Discard(e)
        | GoStmt::Assign(_, e)
        | GoStmt::Return(Some(e)) => f(e),
        GoStmt::AssignField(b, _, v) => {
            f(b);
            f(v);
        }
        GoStmt::Loop(b) | GoStmt::Scope(b) => {
            for s in b.iter_mut() {
                each_child_list_mut_exprs(s, f);
            }
        }
        GoStmt::If(c, t, e) => {
            f(c);
            for s in t.iter_mut().chain(e.iter_mut()) {
                each_child_list_mut_exprs(s, f);
            }
        }
        GoStmt::IfTypeAssert { subj, then, .. } => {
            f(subj);
            for s in then.iter_mut() {
                each_child_list_mut_exprs(s, f);
            }
        }
        GoStmt::VarDecl(..) | GoStmt::Continue | GoStmt::Return(None) | GoStmt::Comment(_) => {}
    }
}

fn guard_closures(e: &mut GoExpr, locals: &Locals, func_vars: &HashSet<String>) {
    base::ensure_stack(|| match &mut e.kind {
        GoExprKind::Call(c, args) => {
            match &mut c.kind {
                // An IIFE: its closures are guarded, it is not.
                GoExprKind::FuncLit(_, _, body) => guard_closures_stmts(body, locals, func_vars),
                _ => guard_closures(c, locals, func_vars),
            }
            for a in args {
                guard_closures(a, locals, func_vars);
            }
        }
        GoExprKind::FuncLit(_, _, body) => {
            let need = !starts_with_guard(body) && frame_needs_guard(body, locals, func_vars);
            guard_closures_stmts(body, locals, func_vars);
            if need {
                body.insert(0, stack_guard_stmt());
            }
        }
        GoExprKind::Block(body) => guard_closures_stmts(body, locals, func_vars),
        GoExprKind::GenericCall(_, _, args) | GoExprKind::SliceLit(_, args) => {
            for a in args {
                guard_closures(a, locals, func_vars);
            }
        }
        GoExprKind::StructLit(_, fields) => {
            for (_, v) in fields {
                guard_closures(v, locals, func_vars);
            }
        }
        GoExprKind::Selector(b, _) | GoExprKind::TypeAssert(b, _) | GoExprKind::Widen(b) => {
            guard_closures(b, locals, func_vars)
        }
        GoExprKind::Index(b, i) | GoExprKind::Binary(_, b, i) => {
            guard_closures(b, locals, func_vars);
            guard_closures(i, locals, func_vars);
        }
        GoExprKind::Coerce { inner, .. } => guard_closures(inner, locals, func_vars),
        GoExprKind::Ident(_)
        | GoExprKind::IntLit(_)
        | GoExprKind::FloatLit(_)
        | GoExprKind::StrLit(_)
        | GoExprKind::BoolLit(_)
        | GoExprKind::Nil => {}
    })
}

// ---- strongly connected components ---------------------------------------

/// The recursive groups of `graph`: each strongly connected component with
/// more than one member, or with one member that calls itself. Iterative
/// Tarjan (a long call chain must not recurse the compiler's own stack).
/// Deterministic: nodes and edges are visited in sorted order.
fn recursive_groups(graph: &BTreeMap<String, BTreeSet<String>>) -> Vec<Vec<String>> {
    let names: Vec<&String> = graph.keys().collect();
    let index_of: HashMap<&String, usize> =
        names.iter().enumerate().map(|(i, n)| (*n, i)).collect();
    let succ: Vec<Vec<usize>> = names
        .iter()
        .map(|n| {
            graph[*n]
                .iter()
                .filter_map(|m| index_of.get(m).copied())
                .collect()
        })
        .collect();
    let n = names.len();
    let mut index = vec![usize::MAX; n];
    let mut low = vec![0usize; n];
    let mut on_stack = vec![false; n];
    let mut stack: Vec<usize> = Vec::new();
    let mut next = 0usize;
    let mut out: Vec<Vec<String>> = Vec::new();
    for root in 0..n {
        if index[root] != usize::MAX {
            continue;
        }
        // (node, next successor position)
        let mut work: Vec<(usize, usize)> = vec![(root, 0)];
        index[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root);
        on_stack[root] = true;
        while let Some(&(v, pos)) = work.last() {
            if pos < succ[v].len() {
                let w = succ[v][pos];
                if let Some(top) = work.last_mut() {
                    top.1 += 1;
                }
                if index[w] == usize::MAX {
                    index[w] = next;
                    low[w] = next;
                    next += 1;
                    stack.push(w);
                    on_stack[w] = true;
                    work.push((w, 0));
                } else if on_stack[w] {
                    low[v] = low[v].min(index[w]);
                }
                continue;
            }
            work.pop();
            if let Some(&(parent, _)) = work.last() {
                low[parent] = low[parent].min(low[v]);
            }
            if low[v] == index[v] {
                let mut comp = Vec::new();
                loop {
                    let w = stack.pop().expect("Tarjan stack holds the component");
                    on_stack[w] = false;
                    comp.push(w);
                    if w == v {
                        break;
                    }
                }
                let recursive = comp.len() > 1 || succ[v].contains(&v);
                if recursive {
                    let mut g: Vec<String> = comp.iter().map(|&i| names[i].clone()).collect();
                    g.sort();
                    out.push(g);
                }
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(edges: &[(&str, &[&str])]) -> BTreeMap<String, BTreeSet<String>> {
        edges
            .iter()
            .map(|(n, es)| (n.to_string(), es.iter().map(|e| e.to_string()).collect()))
            .collect()
    }

    fn call(name: &str, args: Vec<GoExpr>) -> GoExpr {
        GoExpr::new(
            GoExprKind::Call(Box::new(ident(name, GoTy::Any)), args),
            int(),
        )
    }

    fn f(name: &str, body: Vec<GoStmt>) -> GoItem {
        GoItem::Func(GoFuncDecl {
            name: name.into(),
            type_params: vec![],
            params: vec![GoParam {
                name: "x".into(),
                ty: int(),
            }],
            ret: int(),
            body,
            doc: None,
        })
    }

    fn calls_in(items: &[GoItem], func: &str) -> Vec<(String, usize)> {
        let mut out = Vec::new();
        for it in items {
            if let GoItem::Func(g) = it {
                if g.name == func {
                    each_sync_call_stmts(&g.body, &mut |n, k| out.push((n.to_string(), k)));
                }
            }
        }
        out
    }

    #[test]
    fn a_direct_or_iife_call_is_counted_and_a_closure_is_not() {
        let x = || ident("x", int());
        // F calls itself directly and inside an IIFE; G calls itself only
        // inside a closure value (a lambda passed on).
        let iife = GoExpr::new(
            GoExprKind::Call(
                Box::new(GoExpr::new(
                    GoExprKind::FuncLit(
                        vec![],
                        int(),
                        vec![GoStmt::Return(Some(call("F", vec![x()])))],
                    ),
                    GoTy::Any,
                )),
                vec![],
            ),
            int(),
        );
        let lambda = GoExpr::new(
            GoExprKind::FuncLit(
                vec![],
                int(),
                vec![GoStmt::Return(Some(call("G", vec![x()])))],
            ),
            GoTy::Any,
        );
        let mut items = vec![
            f(
                "F",
                vec![
                    GoStmt::Expr(call("F", vec![x()])),
                    GoStmt::Return(Some(iife)),
                ],
            ),
            f(
                "G",
                vec![GoStmt::Return(Some(call("rt.Lazy", vec![lambda])))],
            ),
        ];
        guard_recursion(&mut items);
        let names: Vec<String> = items
            .iter()
            .filter_map(|i| match i {
                GoItem::Func(g) => Some(g.name.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(names, vec!["F", "F__skyrec", "G"]);
        assert_eq!(calls_in(&items, "F"), vec![("F__skyrec".to_string(), 2)]);
        assert_eq!(
            calls_in(&items, "F__skyrec"),
            vec![
                (GUARD.to_string(), 1),
                ("F__skyrec".to_string(), 2),
                ("F__skyrec".to_string(), 2)
            ]
        );
        // G's self-call stays a call of the public G, inside the closure.
        assert!(calls_in(&items, "G").iter().all(|(n, _)| n != "G__skyrec"));
    }

    #[test]
    fn a_recursive_let_group_gets_a_closure_twin() {
        let fty = GoTy::Func(vec![int()], Box::new(int()));
        let body = vec![GoStmt::Return(Some(call("go_1", vec![ident("y", int())])))];
        let mut stmts = vec![
            GoStmt::VarDecl("go_1".into(), fty.clone()),
            GoStmt::Assign(
                "go_1".into(),
                GoExpr::new(
                    GoExprKind::FuncLit(
                        vec![GoParam {
                            name: "y".into(),
                            ty: int(),
                        }],
                        int(),
                        body,
                    ),
                    fty,
                ),
            ),
        ];
        local_groups(&mut stmts);
        assert_eq!(stmts.len(), 4);
        assert!(
            matches!(&stmts[1], GoStmt::VarDecl(n, GoTy::Func(ps, _)) if n == "go_1__skyrec" && ps.len() == 2)
        );
        let GoStmt::Assign(n, e) = &stmts[2] else {
            panic!("twin assign")
        };
        assert_eq!(n, "go_1__skyrec");
        let GoExprKind::FuncLit(ps, _, b) = &e.kind else {
            panic!("closure")
        };
        assert_eq!(ps.last().map(|p| p.name.as_str()), Some(DEPTH));
        let mut seen = Vec::new();
        each_sync_call_stmts(b, &mut |n, k| seen.push((n.to_string(), k)));
        assert_eq!(
            seen,
            vec![(GUARD.to_string(), 1), ("go_1__skyrec".to_string(), 2)]
        );
        assert!(matches!(&stmts[3], GoStmt::Assign(n, _) if n == "go_1"));
    }

    fn fty() -> GoTy {
        GoTy::Func(vec![int()], Box::new(int()))
    }

    fn func_with(name: &str, params: Vec<GoParam>, body: Vec<GoStmt>) -> GoItem {
        GoItem::Func(GoFuncDecl {
            name: name.into(),
            type_params: vec![],
            params,
            ret: int(),
            body,
            doc: None,
        })
    }

    fn opens_with_stack_guard(body: &[GoStmt]) -> bool {
        matches!(body.first(), Some(GoStmt::Expr(GoExpr { kind: GoExprKind::Call(c, _), .. }))
            if matches!(&c.kind, GoExprKind::Ident(n) if n == STACK_GUARD))
    }

    fn body_of<'a>(items: &'a [GoItem], name: &str) -> &'a [GoStmt] {
        items
            .iter()
            .find_map(|i| match i {
                GoItem::Func(f) if f.name == name => Some(f.body.as_slice()),
                _ => None,
            })
            .expect("function")
    }

    fn lam(body: Vec<GoStmt>) -> GoExpr {
        GoExpr::new(
            GoExprKind::FuncLit(
                vec![GoParam {
                    name: "y".into(),
                    ty: int(),
                }],
                int(),
                body,
            ),
            fty(),
        )
    }

    #[test]
    fn a_call_through_a_function_value_is_guarded_and_a_plain_lambda_is_not() {
        let fparam = || GoParam {
            name: "f".into(),
            ty: fty(),
        };
        let plain = lam(vec![GoStmt::Return(Some(ident("y", int())))]);
        let calls_param = lam(vec![GoStmt::Return(Some(call(
            "f",
            vec![ident("y", int())],
        )))]);
        let mut items = vec![
            // Calls its function parameter.
            func_with(
                "Apply",
                vec![fparam()],
                vec![GoStmt::Return(Some(call("f", vec![ident("x", int())])))],
            ),
            // Hands a closure to the runtime.
            func_with(
                "Mapper",
                vec![fparam()],
                vec![GoStmt::Return(Some(call(
                    "rt.List_map",
                    vec![plain.clone()],
                )))],
            ),
            // Calls the runtime with plain data only.
            func_with(
                "Plain",
                vec![],
                vec![GoStmt::Return(Some(call(
                    "rt.AddInt",
                    vec![ident("x", int())],
                )))],
            ),
            // A closure that calls a function value is guarded inside.
            func_with(
                "Holder",
                vec![fparam()],
                vec![GoStmt::Return(Some(call("Keep", vec![calls_param])))],
            ),
            // A `:=` let function is a known callee.
            func_with(
                "LetFn",
                vec![],
                vec![
                    GoStmt::Short("step_1".into(), plain),
                    GoStmt::Return(Some(call("step_1", vec![ident("x", int())]))),
                ],
            ),
        ];
        guard_stack(&mut items);
        assert!(opens_with_stack_guard(body_of(&items, "Apply")));
        assert!(opens_with_stack_guard(body_of(&items, "Mapper")));
        assert!(!opens_with_stack_guard(body_of(&items, "Plain")));
        assert!(!opens_with_stack_guard(body_of(&items, "LetFn")));
        // The plain lambda handed to the runtime is not guarded.
        let GoStmt::Return(Some(e)) = &body_of(&items, "Mapper")[1] else {
            panic!("return")
        };
        let GoExprKind::Call(_, args) = &e.kind else {
            panic!("call")
        };
        let GoExprKind::FuncLit(_, _, b) = &args[0].kind else {
            panic!("closure")
        };
        assert!(
            !opens_with_stack_guard(b),
            "a lambda that only computes pays nothing"
        );
        // Holder itself makes no indirect call; its closure does.
        assert!(!opens_with_stack_guard(body_of(&items, "Holder")));
        let GoStmt::Return(Some(e)) = &body_of(&items, "Holder")[0] else {
            panic!("return")
        };
        let GoExprKind::Call(_, args) = &e.kind else {
            panic!("call")
        };
        let GoExprKind::FuncLit(_, _, b) = &args[0].kind else {
            panic!("closure")
        };
        assert!(
            opens_with_stack_guard(b),
            "a closure that calls a function value is guarded"
        );
    }

    /// The leaf twin (C4 perf): a call of `Step f x = f (f x)` whose function
    /// argument only computes goes to the unguarded `Step__skyleaf`; a call
    /// whose closure calls back into Sky code (`Loop`) keeps the guarded
    /// `Step`, so a recursion through the callback is still refused. A
    /// function that calls a function value it did not get as a parameter
    /// (a field) gets no twin.
    #[test]
    fn a_call_with_leaf_function_arguments_goes_to_an_unguarded_twin() {
        let fparam = || GoParam {
            name: "f".into(),
            ty: fty(),
        };
        let xparam = || GoParam {
            name: "x".into(),
            ty: int(),
        };
        let leaf = lam(vec![GoStmt::Return(Some(call(
            "rt.AddInt",
            vec![ident("y", int()), ident("y", int())],
        )))]);
        let calls_back = lam(vec![GoStmt::Return(Some(call(
            "Loop",
            vec![ident("y", int())],
        )))]);
        let field_call = GoExpr::new(
            GoExprKind::Call(
                Box::new(GoExpr::new(
                    GoExprKind::Selector(Box::new(ident("r", GoTy::Any)), "F".into()),
                    fty(),
                )),
                vec![ident("x", int())],
            ),
            int(),
        );
        let mut items = vec![
            func_with(
                "Step",
                vec![fparam(), xparam()],
                vec![GoStmt::Return(Some(call(
                    "f",
                    vec![call("f", vec![ident("x", int())])],
                )))],
            ),
            func_with(
                "Fast",
                vec![xparam()],
                vec![GoStmt::Return(Some(call(
                    "Step",
                    vec![leaf, ident("x", int())],
                )))],
            ),
            func_with(
                "Loop",
                vec![xparam()],
                vec![GoStmt::Return(Some(call(
                    "Step",
                    vec![calls_back, ident("x", int())],
                )))],
            ),
            func_with(
                "ViaField",
                vec![fparam(), xparam()],
                vec![GoStmt::Return(Some(field_call))],
            ),
            func_with(
                "UsesField",
                vec![xparam()],
                vec![GoStmt::Return(Some(call(
                    "ViaField",
                    vec![
                        lam(vec![GoStmt::Return(Some(ident("y", int())))]),
                        ident("x", int()),
                    ],
                )))],
            ),
        ];
        guard_recursion(&mut items);
        guard_stack(&mut items);
        assert!(opens_with_stack_guard(body_of(&items, "Step")));
        assert!(!opens_with_stack_guard(body_of(&items, "Step__skyleaf")));
        let callee = |f: &str| calls_in(&items, f)[0].0.clone();
        assert_eq!(callee("Fast"), "Step__skyleaf");
        assert_eq!(
            callee("Loop"),
            "Step",
            "a closure that calls Sky code keeps the guard"
        );
        assert_eq!(callee("UsesField"), "ViaField");
        assert!(items
            .iter()
            .all(|i| !matches!(i, GoItem::Func(f) if f.name == "ViaField__skyleaf")));
    }

    #[test]
    fn a_recursive_generic_group_is_guarded_and_a_twin_is_not_guarded_twice() {
        let gcall = |n: &str| {
            GoExpr::new(
                GoExprKind::GenericCall(n.into(), vec![int()], vec![ident("x", int())]),
                int(),
            )
        };
        let mut items = vec![
            GoItem::Func(GoFuncDecl {
                name: "G".into(),
                type_params: vec![("T".into(), GoTy::Any)],
                params: vec![GoParam {
                    name: "x".into(),
                    ty: int(),
                }],
                ret: int(),
                body: vec![GoStmt::Return(Some(gcall("H")))],
                doc: None,
            }),
            GoItem::Func(GoFuncDecl {
                name: "H".into(),
                type_params: vec![("T".into(), GoTy::Any)],
                params: vec![GoParam {
                    name: "x".into(),
                    ty: int(),
                }],
                ret: int(),
                body: vec![GoStmt::Return(Some(gcall("G")))],
                doc: None,
            }),
            f(
                "F",
                vec![GoStmt::Return(Some(call("F", vec![ident("x", int())])))],
            ),
        ];
        guard_recursion(&mut items);
        guard_stack(&mut items);
        assert!(opens_with_stack_guard(body_of(&items, "G")));
        assert!(opens_with_stack_guard(body_of(&items, "H")));
        // F is a counted recursion: its twin opens with RecGuard only, the
        // wrapper with nothing.
        assert!(!opens_with_stack_guard(body_of(&items, "F")));
        assert!(!opens_with_stack_guard(body_of(&items, "F__skyrec")));
        assert_eq!(calls_in(&items, "F__skyrec")[0].0, GUARD);
    }

    #[test]
    fn groups_are_self_loops_and_cycles_only() {
        let graph = g(&[
            ("a", &["a"]),
            ("b", &["c"]),
            ("c", &["b", "d"]),
            ("d", &[]),
            ("e", &["d"]),
        ]);
        assert_eq!(
            recursive_groups(&graph),
            vec![
                vec!["a".to_string()],
                vec!["b".to_string(), "c".to_string()]
            ]
        );
    }

    #[test]
    fn a_long_chain_does_not_recurse_the_compiler_stack() {
        let mut graph = BTreeMap::new();
        for i in 0..200_000usize {
            let mut s = BTreeSet::new();
            s.insert(format!("f{:06}", (i + 1) % 200_000));
            graph.insert(format!("f{i:06}"), s);
        }
        let groups = recursive_groups(&graph);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].len(), 200_000);
    }
}
