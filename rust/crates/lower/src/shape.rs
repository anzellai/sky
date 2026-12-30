//! Go-shape passes: IR-to-IR rewrites that change only the SHAPE of the emitted
//! Go, never its meaning, so the Go toolchain compiles it with less memory.
//!
//! # Tail-block flattening
//!
//! Sky's `if`, `case` and `let … in` are expressions; Go's are statements. The
//! lowerer therefore lowers each to a typed IIFE (`GoExprKind::Block`,
//! rendered `func() T { … }()`). When such an expression is the RESULT of a
//! function (or of an enclosing IIFE), the IIFE is `return func() T { … }()`,
//! and an `else if` chain or a `case` whose branches are themselves `case`s
//! nests one IIFE per level.
//!
//! The Go compiler inlines every directly-called closure. Inlining a closure
//! copies its body into the caller, and a nested chain is copied once per
//! enclosing level, each copy with its own closure symbols whose names repeat
//! their parents' names. Measured on go1.26.1: a generated `update` with 344
//! such IIFEs produced 7,871 closure bodies for escape analysis from 492
//! function literals in the source, and the console's 23-deep `else if` tag
//! dispatch produced 50 MB symbol names and a 4.8 GB compile unless inlining
//! was turned off for the package.
//!
//! `return func() T { stmts }()` is exactly `stmts` in place of the `return`
//! when `T` is the enclosing function's result type: every `return` inside the
//! IIFE returns a `T`, and the IIFE body is a terminating statement list (Go
//! rejects it otherwise), so control never falls out of it. The pass splices
//! those statements in, inside a bare `{ … }` scope when they declare locals
//! (so a name cannot collide with one already declared in the enclosing list).
//! It applies recursively, so a whole `if`/`case` tree in tail position becomes
//! one statement tree with no closures at all. An IIFE whose type differs from
//! the enclosing result type (an implicit conversion to an interface, say) is
//! left alone, as is one in any non-tail position (an argument, a `:=`).

use crate::ir::{GoExpr, GoExprKind, GoItem, GoStmt, GoTy};

/// Flatten every tail-position IIFE in the program (see the module docs).
pub fn flatten_tail_blocks(items: &mut [GoItem]) {
    for it in items.iter_mut() {
        match it {
            GoItem::Func(f) => {
                // `func main()` renders with no result type, so a value `return`
                // can never be spliced there; walk it for nested bodies only.
                let ret = (f.name != "main").then(|| f.ret.clone());
                let body = std::mem::take(&mut f.body);
                f.body = stmts(body, ret.as_ref());
            }
            GoItem::Var(_, _, Some(e)) => expr(e),
            GoItem::Init(ss) => {
                let body = std::mem::take(ss);
                *ss = stmts(body, None);
            }
            GoItem::Var(_, _, None) | GoItem::Type(_, _) | GoItem::Raw(_) => {}
        }
    }
}

/// Rewrite a statement list whose `return`s produce `ret` (`None`: the list
/// is not a value-returning body, so no `return` is spliced).
fn stmts(body: Vec<GoStmt>, ret: Option<&GoTy>) -> Vec<GoStmt> {
    let mut out = Vec::with_capacity(body.len());
    for s in body {
        stmt(s, ret, &mut out);
    }
    out
}

/// True when the list declares a name in ITS OWN scope (nested blocks have
/// their own scopes and do not count).
fn declares(body: &[GoStmt]) -> bool {
    body.iter()
        .any(|s| matches!(s, GoStmt::Short(_, _) | GoStmt::VarDecl(_, _)))
}

fn stmt(s: GoStmt, ret: Option<&GoTy>, out: &mut Vec<GoStmt>) {
    match s {
        GoStmt::Return(Some(e)) => match e.into_parts() {
            (GoExprKind::Block(inner), ty) if ret.is_some_and(|r| ty == *r) => {
                let inner = stmts(inner, ret);
                if declares(&inner) {
                    out.push(GoStmt::Scope(inner));
                } else {
                    out.extend(inner);
                }
            }
            (kind, ty) => {
                let mut e = GoExpr::new(kind, ty);
                expr(&mut e);
                out.push(GoStmt::Return(Some(e)));
            }
        },
        GoStmt::Expr(mut e) => {
            expr(&mut e);
            out.push(GoStmt::Expr(e));
        }
        GoStmt::Short(n, mut e) => {
            expr(&mut e);
            out.push(GoStmt::Short(n, e));
        }
        GoStmt::Discard(mut e) => {
            expr(&mut e);
            out.push(GoStmt::Discard(e));
        }
        GoStmt::AssignField(mut base, f, mut val) => {
            expr(&mut base);
            expr(&mut val);
            out.push(GoStmt::AssignField(base, f, val));
        }
        GoStmt::Assign(n, mut e) => {
            expr(&mut e);
            out.push(GoStmt::Assign(n, e));
        }
        GoStmt::Loop(b) => out.push(GoStmt::Loop(stmts(b, ret))),
        GoStmt::If(mut c, t, e) => {
            expr(&mut c);
            out.push(GoStmt::If(c, stmts(t, ret), stmts(e, ret)));
        }
        GoStmt::IfTypeAssert {
            binder,
            ok,
            mut subj,
            ty,
            then,
        } => {
            expr(&mut subj);
            out.push(GoStmt::IfTypeAssert {
                binder,
                ok,
                subj,
                ty,
                then: stmts(then, ret),
            });
        }
        GoStmt::Scope(b) => out.push(GoStmt::Scope(stmts(b, ret))),
        s @ (GoStmt::VarDecl(_, _)
        | GoStmt::Continue
        | GoStmt::Return(None)
        | GoStmt::Comment(_)) => out.push(s),
    }
}

/// Walk an expression and flatten the bodies of the closures and IIFEs inside
/// it, each against its OWN result type.
fn expr(e: &mut GoExpr) {
    base::ensure_stack(|| expr_inner(e))
}

fn expr_inner(e: &mut GoExpr) {
    match &mut e.kind {
        GoExprKind::FuncLit(_, ret, body) => {
            let ret = ret.clone();
            let b = std::mem::take(body);
            *body = stmts(b, Some(&ret));
        }
        GoExprKind::Block(body) => {
            let b = std::mem::take(body);
            *body = stmts(b, Some(&e.ty));
        }
        GoExprKind::Call(f, args) => {
            expr(f);
            args.iter_mut().for_each(expr);
        }
        GoExprKind::GenericCall(_, _, args) | GoExprKind::SliceLit(_, args) => {
            args.iter_mut().for_each(expr)
        }
        GoExprKind::StructLit(_, fields) => fields.iter_mut().for_each(|(_, v)| expr(v)),
        GoExprKind::Selector(b, _) | GoExprKind::TypeAssert(b, _) | GoExprKind::Widen(b) => expr(b),
        GoExprKind::Index(b, i) => {
            expr(b);
            expr(i);
        }
        GoExprKind::Binary(_, l, r) => {
            expr(l);
            expr(r);
        }
        GoExprKind::Coerce { inner, .. } => expr(inner),
        GoExprKind::Ident(_)
        | GoExprKind::IntLit(_)
        | GoExprKind::FloatLit(_)
        | GoExprKind::StrLit(_)
        | GoExprKind::BoolLit(_)
        | GoExprKind::Nil => {}
    }
}

// ---------------------------------------------------------------------------
// Outlining the branches of a large function (issue #547)
// ---------------------------------------------------------------------------
//
// Tail-block flattening (above) turns a whole `if` / `case` tree into one Go
// function. For a big `case` (an app's `update` with hundreds of arms, the
// Sky.Spa split's `spaDecodeFollow` over every Msg name) that function is very
// large, and the Go compiler gives it ONE stack frame holding every local of
// every arm (Go does not share frame slots between locals whose scopes do not
// overlap) and one stack map per distinct set of live locals at a call. The
// stack-map table therefore grows with locals × calls, the square of the
// function's size. Measured on a large production web:app: one `update` with
// some 2,500 arms had a 297 MB stack-map table (`gclocals·…` in the object
// file), 92% of the wasm client's 321 MB declared minimum memory. A
// WebAssembly module reserves its whole read-only data in linear memory, so
// the browser tab started at 350 MB. Natively the same table bloats the binary
// and the frame (every call of `update` reserves the frame of all its arms).
//
// The pass bounds each function's size. In a function (or closure) whose body
// is larger than `OUTLINE_FUNC_BUDGET` nodes, every branch body of at least
// `OUTLINE_MIN_BLOCK` nodes that ends the function (a terminating statement
// list: Go rejects a closure body otherwise) and holds no `continue` (a TCO
// jump to the enclosing loop cannot leave a closure) becomes
//
//     return rt.Outline(func() T { <the same statements> })
//
// where `T` is the enclosing result type. The statements are unchanged: a Go
// closure captures the enclosing locals by reference, so a read and an
// assignment mean what they meant, and every `return` inside still returns a
// `T`, now through the closure. `rt.Outline` is `//go:noinline` and does not
// let its argument escape, so the closure lives on the caller's stack and the
// Go inliner cannot copy the body back (the reason flattening exists). The
// closure is its own Go function, with its own frame and stack maps, and the
// pass runs again inside it, so no outlined body stays over the budget either.
// One indirect call per executed arm is the run-time cost.

/// A function body larger than this many IR nodes has its branches outlined.
pub const OUTLINE_FUNC_BUDGET: usize = 2000;
/// A branch body smaller than this stays in place (`return v`). Anything
/// larger moves: even a short arm holds temporaries the size of its operands,
/// and an app's `update` arm builds a tuple holding the whole model, so a few
/// nodes can be hundreds of stack words, each one a column of every stack map.
pub const OUTLINE_MIN_BLOCK: usize = 4;

/// Outline the large branches of every large function in the program (see
/// the section docs above).
pub fn outline_large_branches(items: &mut [GoItem]) {
    for it in items.iter_mut() {
        match it {
            GoItem::Func(f) => {
                // `func main()` renders with no result; every other function
                // returns its `ret` (`struct{}` for Unit).
                let ret = (f.name != "main").then(|| f.ret.clone());
                outline_body(&mut f.body, ret.as_ref());
            }
            GoItem::Var(_, _, Some(e)) => outline_in_expr(e),
            GoItem::Init(ss) => outline_body(ss, None),
            GoItem::Var(_, _, None) | GoItem::Type(_, _) | GoItem::Raw(_) => {}
        }
    }
}

/// One function (or closure) body: closures inside it first (each is its own
/// function), then, when the body is over budget, its branches.
fn outline_body(body: &mut Vec<GoStmt>, ret: Option<&GoTy>) {
    base::ensure_stack(|| {
        for s in body.iter_mut() {
            stmt_exprs(s, &mut outline_in_expr);
        }
        if let Some(ret) = ret {
            if body_size(body) > OUTLINE_FUNC_BUDGET {
                outline_large(body, ret);
            }
        }
    })
}

/// The steps for one body over the budget: an `else if` chain becomes a run
/// of `if`s, large branches move out, then long runs of arms are chunked.
fn outline_large(body: &mut Vec<GoStmt>, ret: &GoTy) {
    unchain_else_if(body);
    outline_branches(body, ret);
    chunk_runs(body, ret, &mut 0);
}

/// `if c { A } else { rest }` where `A` terminates is `if c { A }; rest`
/// (Go runs `rest` exactly when `c` is false). So a long `else if` chain,
/// which the lowerer nests one `else` per arm, becomes a flat run of `if`s
/// that `chunk_runs` can cut, not closures nested once per arm. `rest` keeps
/// its own scope when it declares a name.
fn unchain_else_if(body: &mut Vec<GoStmt>) {
    base::ensure_stack(|| {
        let mut out: Vec<GoStmt> = Vec::with_capacity(body.len());
        let mut queue: std::collections::VecDeque<GoStmt> = std::mem::take(body).into();
        while let Some(s) = queue.pop_front() {
            match s {
                GoStmt::If(c, mut t, e) if !e.is_empty() && terminates(&t) => {
                    unchain_else_if(&mut t);
                    out.push(GoStmt::If(c, t, vec![]));
                    if declares(&e) {
                        let mut e = e;
                        unchain_else_if(&mut e);
                        out.push(GoStmt::Scope(e));
                    } else {
                        // Splice the else list in front, so its own leading
                        // `if … else` unchains in this loop (no recursion per arm).
                        for x in e.into_iter().rev() {
                            queue.push_front(x);
                        }
                    }
                }
                GoStmt::If(c, mut t, mut e) => {
                    unchain_else_if(&mut t);
                    unchain_else_if(&mut e);
                    out.push(GoStmt::If(c, t, e));
                }
                GoStmt::IfTypeAssert {
                    binder,
                    ok,
                    subj,
                    ty,
                    mut then,
                } => {
                    unchain_else_if(&mut then);
                    out.push(GoStmt::IfTypeAssert {
                        binder,
                        ok,
                        subj,
                        ty,
                        then,
                    });
                }
                GoStmt::Scope(mut b) => {
                    unchain_else_if(&mut b);
                    out.push(GoStmt::Scope(b));
                }
                GoStmt::Loop(mut b) => {
                    unchain_else_if(&mut b);
                    out.push(GoStmt::Loop(b));
                }
                other => out.push(other),
            }
        }
        *body = out;
    })
}

/// A run of `case` arms larger than this many nodes is cut into chunks of
/// about this size, each its own Go function.
pub const OUTLINE_CHUNK: usize = 240;

/// The arms of one large `case` still sit in one Go function after their
/// bodies are outlined: each arm's pattern test binds the matched variant
/// (`if _v, _ok := _subj.(Msg_Foo_V); _ok`) and a nested test reads it, so
/// every arm keeps its variant struct, of its own type, in that frame. An
/// outlined body captures it by reference, so the frame cannot share its slot
/// with another arm's, and the frame grows with the arms: 1.4 MB for an
/// `update` of 2,500 arms, whose payloads hold server responses.
///
/// So a run of arms (consecutive `if` statements, which declare nothing in
/// the list itself) longer than `OUTLINE_CHUNK` is cut into chunks, and each
/// chunk becomes `_oN := rt.OutlineStep(func() rt.Step[T] { <the arms> })`
/// followed by `if _oN.K == 1 { return _oN.V }` (and, in a TCO loop,
/// `if _oN.K == 2 { continue }`). Inside, `return e` is `return
/// rt.StepReturn[T](e)`, `continue` is `return rt.StepJump[T]()` (after the
/// parameter assignments, which reach the loop's parameters by reference),
/// and falling off the end is `return rt.StepNext[T]()`, the next chunk's
/// turn. The arms run in the same order with the same tests. `_oN` has one
/// type in every chunk and its address is never taken, so the chunks share
/// one slot.
fn chunk_runs(body: &mut Vec<GoStmt>, ret: &GoTy, n: &mut usize) {
    base::ensure_stack(|| chunk_runs_inner(body, ret, n))
}

fn chunk_runs_inner(body: &mut Vec<GoStmt>, ret: &GoTy, n: &mut usize) {
    // Nested lists first (a scope, a loop, the arms of an `if`).
    for s in body.iter_mut() {
        match s {
            GoStmt::Scope(b) | GoStmt::Loop(b) => chunk_runs(b, ret, n),
            GoStmt::If(_, t, e) => {
                chunk_runs(t, ret, n);
                chunk_runs(e, ret, n);
            }
            GoStmt::IfTypeAssert { then, .. } => chunk_runs(then, ret, n),
            _ => {}
        }
    }
    let ended = terminates(body);
    // A loop's `continue` or a bare `return` cannot be rewritten into a step;
    // the IR never puts one inside an arm, and such an `if` stays in place.
    let chunkable = |s: &GoStmt| {
        matches!(
            s,
            GoStmt::If(..) | GoStmt::IfTypeAssert { .. } | GoStmt::Comment(_)
        ) && !holds_loop_or_bare_return(s)
    };
    let mut out: Vec<GoStmt> = Vec::with_capacity(body.len());
    let mut run: Vec<GoStmt> = Vec::new();
    let flush = |run: &mut Vec<GoStmt>, out: &mut Vec<GoStmt>, n: &mut usize| {
        if run.len() < 2 || body_size(run) <= OUTLINE_CHUNK {
            out.append(run);
            return;
        }
        let mut chunk: Vec<GoStmt> = Vec::new();
        let mut size = 0;
        for s in run.drain(..) {
            let k = stmt_size(&s);
            if size + k > OUTLINE_CHUNK && !chunk.is_empty() {
                emit_chunk(std::mem::take(&mut chunk), ret, n, out);
                size = 0;
            }
            size += k;
            chunk.push(s);
        }
        if !chunk.is_empty() {
            emit_chunk(chunk, ret, n, out);
        }
    };
    for s in std::mem::take(body) {
        if chunkable(&s) {
            run.push(s);
        } else {
            flush(&mut run, &mut out, n);
            out.push(s);
        }
    }
    flush(&mut run, &mut out, n);
    // A list that ended in a terminating `if … else` is a chunk now, which Go
    // does not count as terminating: the arms still return or jump in every
    // case, so the end is unreachable.
    if ended && !terminates(&out) {
        out.push(GoStmt::Expr(GoExpr::new(
            GoExprKind::Ident("panic(rt.Unreachable(\"chunk\"))".into()),
            GoTy::Unit,
        )));
    }
    *body = out;
}

fn holds_loop_or_bare_return(s: &GoStmt) -> bool {
    match s {
        GoStmt::Loop(_) | GoStmt::Return(None) => true,
        GoStmt::If(_, t, e) => {
            t.iter().any(holds_loop_or_bare_return) || e.iter().any(holds_loop_or_bare_return)
        }
        GoStmt::IfTypeAssert { then, .. } => then.iter().any(holds_loop_or_bare_return),
        GoStmt::Scope(b) => b.iter().any(holds_loop_or_bare_return),
        _ => false,
    }
}

fn emit_chunk(mut chunk: Vec<GoStmt>, ret: &GoTy, n: &mut usize, out: &mut Vec<GoStmt>) {
    let jumps = has_continue(&chunk);
    step_returns(&mut chunk, ret);
    chunk.push(GoStmt::Return(Some(step(ret, "rt.StepNext", vec![]))));
    let step_ty = GoTy::Named("rt.Step".into(), vec![ret.clone()]);
    let lit = GoExpr::new(
        GoExprKind::FuncLit(vec![], step_ty.clone(), chunk),
        GoTy::Func(vec![], Box::new(step_ty.clone())),
    );
    let name = format!("_o{}", *n);
    *n += 1;
    out.push(GoStmt::Short(
        name.clone(),
        GoExpr::new(
            GoExprKind::Call(
                Box::new(GoExpr::new(
                    GoExprKind::Ident("rt.OutlineStep".into()),
                    GoTy::Any,
                )),
                vec![lit],
            ),
            step_ty,
        ),
    ));
    let flag = |k: i64| {
        GoExpr::new(
            GoExprKind::Ident(format!("{name}.K == {k}")),
            GoTy::Bare(crate::ir::Prim::Bool),
        )
    };
    let value = GoExpr::new(
        GoExprKind::Selector(
            Box::new(GoExpr::new(GoExprKind::Ident(name.clone()), GoTy::Any)),
            "V".into(),
        ),
        ret.clone(),
    );
    out.push(GoStmt::If(
        flag(1),
        vec![GoStmt::Return(Some(value))],
        vec![],
    ));
    if jumps {
        out.push(GoStmt::If(flag(2), vec![GoStmt::Continue], vec![]));
    }
}

fn step(ret: &GoTy, ctor: &str, args: Vec<GoExpr>) -> GoExpr {
    GoExpr::new(
        GoExprKind::GenericCall(ctor.into(), vec![ret.clone()], args),
        GoTy::Named("rt.Step".into(), vec![ret.clone()]),
    )
}

/// Rewrite a chunk's exits (not inside a closure, which has its own).
fn step_returns(body: &mut [GoStmt], ret: &GoTy) {
    base::ensure_stack(|| step_returns_inner(body, ret))
}

fn step_returns_inner(body: &mut [GoStmt], ret: &GoTy) {
    for s in body.iter_mut() {
        match s {
            GoStmt::Return(Some(e)) => {
                let v = std::mem::replace(e, GoExpr::new(GoExprKind::Nil, GoTy::Any));
                *e = step(ret, "rt.StepReturn", vec![v]);
            }
            GoStmt::Continue => {
                *s = GoStmt::Return(Some(step(ret, "rt.StepJump", vec![])));
            }
            GoStmt::If(_, t, e) => {
                step_returns_inner(t, ret);
                step_returns_inner(e, ret);
            }
            GoStmt::IfTypeAssert { then, .. } => step_returns_inner(then, ret),
            GoStmt::Scope(b) => step_returns_inner(b, ret),
            // A loop's `continue` is its own (the IR has one loop, at the top
            // of a TCO function, never inside an arm).
            _ => {}
        }
    }
}

/// Visit the closures inside an expression, each against its own result type.
fn outline_in_expr(e: &mut GoExpr) {
    base::ensure_stack(|| match &mut e.kind {
        GoExprKind::FuncLit(_, ret, body) => {
            let ret = ret.clone();
            outline_body(body, Some(&ret));
        }
        GoExprKind::Block(body) => {
            let ret = e.ty.clone();
            outline_body(body, Some(&ret));
        }
        _ => expr_children(e, &mut outline_in_expr),
    })
}

/// Walk the branch bodies of a list and outline each large enough one.
fn outline_branches(body: &mut [GoStmt], ret: &GoTy) {
    for s in body.iter_mut() {
        match s {
            GoStmt::If(_, t, e) => {
                outline_branch(t, ret);
                outline_branch(e, ret);
            }
            GoStmt::IfTypeAssert { then, .. } => outline_branch(then, ret),
            GoStmt::Scope(b) | GoStmt::Loop(b) => outline_branches(b, ret),
            _ => {}
        }
    }
}

fn outline_branch(block: &mut Vec<GoStmt>, ret: &GoTy) {
    if block.is_empty() {
        return;
    }
    let size = body_size(block);
    if size >= OUTLINE_MIN_BLOCK && terminates(block) && !has_continue(block) {
        let mut inner = std::mem::take(block);
        // The new closure is its own function: keep it under the budget too,
        // with the same three steps as any large body (a nested `case` of a
        // thousand arms, the usual `update (PageMsg sub) m = case sub of …`).
        if size > OUTLINE_FUNC_BUDGET {
            outline_large(&mut inner, ret);
        }
        let lit = GoExpr::new(
            GoExprKind::FuncLit(vec![], ret.clone(), inner),
            GoTy::Func(vec![], Box::new(ret.clone())),
        );
        let call = GoExpr::new(
            GoExprKind::Call(
                Box::new(GoExpr::new(
                    GoExprKind::Ident("rt.Outline".into()),
                    GoTy::Any,
                )),
                vec![lit],
            ),
            ret.clone(),
        );
        block.push(GoStmt::Return(Some(call)));
    } else {
        // Too small, falls through, or jumps: look inside for branches that
        // qualify on their own, and move a TCO jump's argument work out.
        outline_branches(block, ret);
        outline_jump_tail(block);
    }
}

/// A TCO jump (`update (Other x) model` in tail position) ends its branch as
/// `t1 := e1; t2 := e2; p1 = t1; p2 = t2; continue`. The temporaries hold the
/// new arguments, often a whole model record, and stay in the frame of the
/// loop's function. The straight-line statements before the `continue` move
/// into `rt.Outline(func() struct{} { …; return struct{}{} })`: the closure
/// assigns the parameters it captures by reference, so the loop sees the same
/// new values, and the temporaries live in the closure's own frame.
fn outline_jump_tail(block: &mut Vec<GoStmt>) {
    if !matches!(block.last(), Some(GoStmt::Continue)) {
        return;
    }
    let jump = block.len() - 1;
    let start = block[..jump]
        .iter()
        .rposition(|s| {
            !matches!(
                s,
                GoStmt::Short(_, _)
                    | GoStmt::Discard(_)
                    | GoStmt::Assign(_, _)
                    | GoStmt::AssignField(_, _, _)
                    | GoStmt::Comment(_)
            )
        })
        .map_or(0, |i| i + 1);
    let straight: &[GoStmt] = &block[start..jump];
    if body_size(straight) < OUTLINE_MIN_BLOCK {
        return;
    }
    let mut inner: Vec<GoStmt> = block.drain(start..jump).collect();
    inner.push(GoStmt::Return(Some(GoExpr::new(
        GoExprKind::Ident("struct{}{}".into()),
        GoTy::Unit,
    ))));
    let lit = GoExpr::new(
        GoExprKind::FuncLit(vec![], GoTy::Unit, inner),
        GoTy::Func(vec![], Box::new(GoTy::Unit)),
    );
    let call = GoExpr::new(
        GoExprKind::Call(
            Box::new(GoExpr::new(
                GoExprKind::Ident("rt.Outline".into()),
                GoTy::Any,
            )),
            vec![lit],
        ),
        GoTy::Unit,
    );
    block.insert(start, GoStmt::Expr(call));
}

/// Go's terminating statement list (the spec's rule, for the statements the
/// IR has): the last statement that is not a comment is a `return`, a
/// `panic(…)`, a `continue`, a `for {}` loop, a scope that terminates, or an
/// `if` with an `else` whose two branches both terminate.
fn terminates(body: &[GoStmt]) -> bool {
    let last = body.iter().rev().find(|s| !matches!(s, GoStmt::Comment(_)));
    match last {
        Some(GoStmt::Return(_)) | Some(GoStmt::Continue) | Some(GoStmt::Loop(_)) => true,
        Some(GoStmt::Expr(e)) => is_panic(e),
        Some(GoStmt::Scope(b)) => terminates(b),
        Some(GoStmt::If(_, t, e)) => !e.is_empty() && terminates(t) && terminates(e),
        _ => false,
    }
}

fn is_panic(e: &GoExpr) -> bool {
    match &e.kind {
        GoExprKind::Ident(s) => s.starts_with("panic("),
        GoExprKind::Call(f, _) => matches!(&f.kind, GoExprKind::Ident(s) if s == "panic"),
        _ => false,
    }
}

/// A `continue` anywhere in the statements (a closure inside an expression is
/// its own function and cannot hold one for this loop).
fn has_continue(body: &[GoStmt]) -> bool {
    body.iter().any(|s| match s {
        GoStmt::Continue => true,
        GoStmt::If(_, t, e) => has_continue(t) || has_continue(e),
        GoStmt::IfTypeAssert { then, .. } => has_continue(then),
        GoStmt::Scope(b) => has_continue(b),
        // A nested loop's `continue` targets that loop, but the IR emits one
        // loop per function; stay conservative.
        GoStmt::Loop(b) => has_continue(b),
        _ => false,
    })
}

/// The size of a body in IR nodes, statements and expressions, not counting
/// the inside of a closure (its own function).
fn body_size(body: &[GoStmt]) -> usize {
    body.iter().map(stmt_size).sum()
}

fn stmt_size(s: &GoStmt) -> usize {
    1 + match s {
        GoStmt::If(c, t, e) => expr_size(c) + body_size(t) + body_size(e),
        GoStmt::IfTypeAssert { subj, then, .. } => expr_size(subj) + body_size(then),
        GoStmt::Scope(b) | GoStmt::Loop(b) => body_size(b),
        GoStmt::Expr(e)
        | GoStmt::Short(_, e)
        | GoStmt::Discard(e)
        | GoStmt::Assign(_, e)
        | GoStmt::Return(Some(e)) => expr_size(e),
        GoStmt::AssignField(b, _, v) => expr_size(b) + expr_size(v),
        GoStmt::VarDecl(_, _) | GoStmt::Continue | GoStmt::Return(None) | GoStmt::Comment(_) => 0,
    }
}

fn expr_size(e: &GoExpr) -> usize {
    base::ensure_stack(|| match &e.kind {
        GoExprKind::FuncLit(..) | GoExprKind::Block(_) => 1,
        _ => {
            let mut n = 1;
            expr_children_ref(e, &mut |c| n += expr_size(c));
            n
        }
    })
}

/// Apply `f` to each expression a statement holds directly (not its nested
/// statement lists' expressions: callers recurse into those themselves).
fn stmt_exprs(s: &mut GoStmt, f: &mut impl FnMut(&mut GoExpr)) {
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
        GoStmt::If(c, t, e) => {
            f(c);
            t.iter_mut().for_each(|s| stmt_exprs(s, f));
            e.iter_mut().for_each(|s| stmt_exprs(s, f));
        }
        GoStmt::IfTypeAssert { subj, then, .. } => {
            f(subj);
            then.iter_mut().for_each(|s| stmt_exprs(s, f));
        }
        GoStmt::Scope(b) | GoStmt::Loop(b) => b.iter_mut().for_each(|s| stmt_exprs(s, f)),
        GoStmt::VarDecl(_, _) | GoStmt::Continue | GoStmt::Return(None) | GoStmt::Comment(_) => {}
    }
}

fn expr_children(e: &mut GoExpr, f: &mut impl FnMut(&mut GoExpr)) {
    match &mut e.kind {
        GoExprKind::Call(c, args) => {
            f(c);
            args.iter_mut().for_each(f);
        }
        GoExprKind::GenericCall(_, _, args) | GoExprKind::SliceLit(_, args) => {
            args.iter_mut().for_each(f)
        }
        GoExprKind::StructLit(_, fields) => fields.iter_mut().for_each(|(_, v)| f(v)),
        GoExprKind::Selector(b, _) | GoExprKind::TypeAssert(b, _) | GoExprKind::Widen(b) => f(b),
        GoExprKind::Index(b, i) | GoExprKind::Binary(_, b, i) => {
            f(b);
            f(i);
        }
        GoExprKind::Coerce { inner, .. } => f(inner),
        GoExprKind::FuncLit(..)
        | GoExprKind::Block(_)
        | GoExprKind::Ident(_)
        | GoExprKind::IntLit(_)
        | GoExprKind::FloatLit(_)
        | GoExprKind::StrLit(_)
        | GoExprKind::BoolLit(_)
        | GoExprKind::Nil => {}
    }
}

fn expr_children_ref(e: &GoExpr, f: &mut impl FnMut(&GoExpr)) {
    match &e.kind {
        GoExprKind::Call(c, args) => {
            f(c);
            args.iter().for_each(f);
        }
        GoExprKind::GenericCall(_, _, args) | GoExprKind::SliceLit(_, args) => {
            args.iter().for_each(f)
        }
        GoExprKind::StructLit(_, fields) => fields.iter().for_each(|(_, v)| f(v)),
        GoExprKind::Selector(b, _) | GoExprKind::TypeAssert(b, _) | GoExprKind::Widen(b) => f(b),
        GoExprKind::Index(b, i) | GoExprKind::Binary(_, b, i) => {
            f(b);
            f(i);
        }
        GoExprKind::Coerce { inner, .. } => f(inner),
        GoExprKind::FuncLit(..)
        | GoExprKind::Block(_)
        | GoExprKind::Ident(_)
        | GoExprKind::IntLit(_)
        | GoExprKind::FloatLit(_)
        | GoExprKind::StrLit(_)
        | GoExprKind::BoolLit(_)
        | GoExprKind::Nil => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{GoBin, GoFuncDecl, GoParam, Prim};

    fn int() -> GoTy {
        GoTy::Bare(Prim::Int)
    }
    fn id(n: &str, t: GoTy) -> GoExpr {
        GoExpr::new(GoExprKind::Ident(n.into()), t)
    }
    fn lit(n: i64) -> GoExpr {
        GoExpr::new(GoExprKind::IntLit(n), int())
    }
    fn cond() -> GoExpr {
        GoExpr::new(
            GoExprKind::Binary(GoBin::Eq, Box::new(id("x", int())), Box::new(lit(0))),
            GoTy::Bare(Prim::Bool),
        )
    }
    fn block(ss: Vec<GoStmt>, t: GoTy) -> GoExpr {
        GoExpr::new(GoExprKind::Block(ss), t)
    }
    /// `if x == 0 { return a } else { return <rest> }` as a typed IIFE.
    fn if_block(a: GoExpr, rest: GoExpr) -> GoExpr {
        block(
            vec![GoStmt::If(
                cond(),
                vec![GoStmt::Return(Some(a))],
                vec![GoStmt::Return(Some(rest))],
            )],
            int(),
        )
    }
    fn func(ret: GoTy, body: Vec<GoStmt>) -> GoItem {
        GoItem::Func(GoFuncDecl {
            name: "F".into(),
            type_params: vec![],
            params: vec![GoParam {
                name: "x".into(),
                ty: int(),
            }],
            ret,
            body,
            doc: None,
        })
    }
    fn body(it: &GoItem) -> &Vec<GoStmt> {
        match it {
            GoItem::Func(f) => &f.body,
            _ => unreachable!(),
        }
    }
    fn count_blocks_s(ss: &[GoStmt]) -> usize {
        ss.iter()
            .map(|s| match s {
                GoStmt::Return(Some(e)) | GoStmt::Expr(e) | GoStmt::Short(_, e) => count_blocks(e),
                GoStmt::If(c, t, e) => count_blocks(c) + count_blocks_s(t) + count_blocks_s(e),
                GoStmt::Scope(b) | GoStmt::Loop(b) => count_blocks_s(b),
                _ => 0,
            })
            .sum()
    }
    fn count_blocks(e: &GoExpr) -> usize {
        match &e.kind {
            GoExprKind::Block(ss) => 1 + count_blocks_s(ss),
            GoExprKind::FuncLit(_, _, ss) => count_blocks_s(ss),
            GoExprKind::Call(f, a) => count_blocks(f) + a.iter().map(count_blocks).sum::<usize>(),
            _ => 0,
        }
    }

    #[test]
    fn a_nested_else_if_chain_in_tail_position_has_no_iife_left() {
        // if … else if … else if … else — 30 levels, each an IIFE in the
        // enclosing else branch (the shape `Std.Ui`'s tag dispatch lowers to).
        let mut e = lit(-1);
        for i in 0..30 {
            e = if_block(lit(i), e);
        }
        let mut items = vec![func(int(), vec![GoStmt::Return(Some(e))])];
        assert_eq!(count_blocks_s(body(&items[0])), 30);
        flatten_tail_blocks(&mut items);
        assert_eq!(count_blocks_s(body(&items[0])), 0, "{:?}", body(&items[0]));
    }

    #[test]
    fn a_block_that_declares_keeps_its_own_scope() {
        let b = block(
            vec![
                GoStmt::Short("_subj".into(), id("x", int())),
                GoStmt::Return(Some(id("_subj", int()))),
            ],
            int(),
        );
        let mut items = vec![func(int(), vec![GoStmt::Return(Some(b))])];
        flatten_tail_blocks(&mut items);
        match &body(&items[0])[..] {
            [GoStmt::Scope(inner)] => assert!(matches!(inner[0], GoStmt::Short(_, _))),
            other => panic!("expected one scope, got {other:?}"),
        }
    }

    #[test]
    fn a_block_of_another_type_or_outside_tail_position_is_kept() {
        // Result type differs (`any` function, `int` IIFE): Go converts the IIFE
        // value to the interface at the `return`; splicing could change an
        // untyped constant's dynamic type, so it stays.
        let mut items = vec![func(
            GoTy::Any,
            vec![GoStmt::Return(Some(if_block(lit(1), lit(2))))],
        )];
        flatten_tail_blocks(&mut items);
        assert_eq!(count_blocks_s(body(&items[0])), 1);
        // Non-tail: `v := func() int {…}()` keeps its IIFE, but the IIFE's own
        // tail chain is flattened into it.
        let inner = if_block(lit(1), if_block(lit(2), lit(3)));
        let mut items = vec![func(
            int(),
            vec![
                GoStmt::Short("v".into(), inner),
                GoStmt::Return(Some(id("v", int()))),
            ],
        )];
        flatten_tail_blocks(&mut items);
        assert_eq!(count_blocks_s(body(&items[0])), 1);
    }

    #[test]
    fn a_closure_body_is_flattened_against_its_own_result_type() {
        let lam = GoExpr::new(
            GoExprKind::FuncLit(
                vec![],
                int(),
                vec![GoStmt::Return(Some(if_block(lit(1), lit(2))))],
            ),
            GoTy::Func(vec![], Box::new(int())),
        );
        let mut items = vec![func(
            GoTy::Any,
            vec![GoStmt::Return(Some(GoExpr::new(
                GoExprKind::Widen(Box::new(lam)),
                GoTy::Any,
            )))],
        )];
        flatten_tail_blocks(&mut items);
        let s = format!("{:?}", body(&items[0]));
        assert!(!s.contains("Block"), "{s}");
    }

    // ---- outlining (issue #547) ----

    /// The per-arm stage alone (the chunking after it has its own test).
    fn outline_arms(items: &mut [GoItem]) {
        for it in items.iter_mut() {
            if let GoItem::Func(f) = it {
                let ret = f.ret.clone();
                if body_size(&f.body) > OUTLINE_FUNC_BUDGET {
                    outline_branches(&mut f.body, &ret);
                }
            }
        }
    }

    /// A branch body of roughly `n` nodes: `_t := x == 0 == … ; return x`.
    fn arm_body(n: usize, tail: GoStmt) -> Vec<GoStmt> {
        let mut e = id("x", int());
        for _ in 0..n {
            e = GoExpr::new(
                GoExprKind::Binary(GoBin::Eq, Box::new(e), Box::new(lit(0))),
                GoTy::Bare(Prim::Bool),
            );
        }
        vec![GoStmt::Discard(e), tail]
    }
    fn arm(n: usize, tail: GoStmt) -> GoStmt {
        GoStmt::IfTypeAssert {
            binder: "_v".into(),
            ok: "_ok".into(),
            subj: id("x", GoTy::Any),
            ty: int(),
            then: arm_body(n, tail),
        }
    }
    fn ret_x() -> GoStmt {
        GoStmt::Return(Some(id("x", int())))
    }
    fn outlined(ss: &[GoStmt]) -> usize {
        ss.iter()
            .map(|s| match s {
                GoStmt::Return(Some(GoExpr {
                    kind: GoExprKind::Call(f, _),
                    ..
                })) if matches!(&f.kind, GoExprKind::Ident(n) if n == "rt.Outline") => 1,
                GoStmt::If(_, t, e) => outlined(t) + outlined(e),
                GoStmt::IfTypeAssert { then, .. } => outlined(then),
                GoStmt::Scope(b) | GoStmt::Loop(b) => outlined(b),
                _ => 0,
            })
            .sum()
    }

    #[test]
    fn every_large_arm_of_a_large_function_becomes_its_own_go_function() {
        let mut arms: Vec<GoStmt> = (0..200).map(|_| arm(40, ret_x())).collect();
        arms.push(GoStmt::Expr(id(
            "panic(rt.Unreachable(\"case\"))",
            GoTy::Unit,
        )));
        let mut items = vec![func(int(), arms)];
        assert!(body_size(body(&items[0])) > OUTLINE_FUNC_BUDGET);
        outline_arms(&mut items);
        assert_eq!(outlined(body(&items[0])), 200);
        // What is left in the function is the dispatch alone.
        assert!(
            body_size(body(&items[0])) < OUTLINE_FUNC_BUDGET,
            "{}",
            body_size(body(&items[0]))
        );
    }

    #[test]
    fn a_small_function_is_left_as_it_is() {
        let arms: Vec<GoStmt> = (0..3).map(|_| arm(40, ret_x())).collect();
        let mut items = vec![func(int(), arms.clone())];
        outline_arms(&mut items);
        assert_eq!(body(&items[0]), &arms);
    }

    #[test]
    fn an_arm_that_jumps_or_falls_through_stays_inline() {
        // A TCO jump (`continue`) cannot leave a closure, and a body whose
        // nested pattern test can fail falls through to the next arm: neither
        // is a closure body. The fall-through arm's inner, terminating body
        // still qualifies on its own.
        let mut arms: Vec<GoStmt> = (0..200).map(|_| arm(40, GoStmt::Continue)).collect();
        arms.push(GoStmt::If(
            cond(),
            vec![GoStmt::If(cond(), arm_body(40, ret_x()), vec![])],
            vec![],
        ));
        let mut items = vec![func(int(), vec![GoStmt::Loop(arms)])];
        outline_arms(&mut items);
        assert_eq!(outlined(body(&items[0])), 1);
        let GoStmt::Loop(b) = &body(&items[0])[0] else {
            panic!()
        };
        let GoStmt::If(_, outer, _) = b.last().unwrap() else {
            panic!()
        };
        let GoStmt::If(_, inner, _) = &outer[0] else {
            panic!()
        };
        assert_eq!(outlined(inner), 1);
    }

    #[test]
    fn an_outlined_body_keeps_its_statements_and_the_result_type() {
        let mut arms: Vec<GoStmt> = (0..200).map(|_| arm(40, ret_x())).collect();
        arms.push(ret_x());
        let mut items = vec![func(int(), arms)];
        outline_arms(&mut items);
        let GoStmt::IfTypeAssert { then, .. } = &body(&items[0])[0] else {
            panic!()
        };
        let [GoStmt::Return(Some(GoExpr {
            kind: GoExprKind::Call(_, args),
            ty,
        }))] = &then[..]
        else {
            panic!("{then:?}")
        };
        assert_eq!(ty, &int());
        let GoExprKind::FuncLit(params, ret, inner) = &args[0].kind else {
            panic!()
        };
        assert!(params.is_empty());
        assert_eq!(ret, &int());
        assert_eq!(inner, &arm_body(40, ret_x()));
    }

    #[test]
    fn short_arms_of_a_long_dispatch_are_outlined_too() {
        // An `update` with a thousand short arms: each arm's temporaries are a
        // column of every stack map, so the short ones move as well.
        let mut arms: Vec<GoStmt> = (0..1000).map(|_| arm(3, ret_x())).collect();
        arms.push(ret_x());
        let mut items = vec![func(int(), arms)];
        outline_arms(&mut items);
        assert_eq!(outlined(body(&items[0])), 1000);
    }

    #[test]
    fn a_tco_jump_computes_its_new_arguments_in_its_own_function() {
        // `t := <expr>; x = t; continue` keeps the assignment and the jump,
        // with the work (and the temporary) in an outlined closure.
        let jump = |n| {
            let mut b = arm_body(n, GoStmt::Continue);
            let GoStmt::Discard(e) = b.remove(0) else {
                panic!()
            };
            b.insert(0, GoStmt::Short("_t".into(), e));
            b.insert(1, GoStmt::Assign("x".into(), id("_t", int())));
            b
        };
        let mut arms: Vec<GoStmt> = (0..200)
            .map(|_| GoStmt::If(cond(), jump(40), vec![]))
            .collect();
        arms.push(GoStmt::Expr(id(
            "panic(rt.Unreachable(\"case\"))",
            GoTy::Unit,
        )));
        let mut items = vec![func(int(), vec![GoStmt::Loop(arms)])];
        outline_arms(&mut items);
        let GoStmt::Loop(b) = &body(&items[0])[0] else {
            panic!()
        };
        let GoStmt::If(_, t, _) = &b[0] else { panic!() };
        match &t[..] {
            [GoStmt::Expr(GoExpr {
                kind: GoExprKind::Call(f, args),
                ..
            }), GoStmt::Continue] => {
                assert!(matches!(&f.kind, GoExprKind::Ident(n) if n == "rt.Outline"));
                let GoExprKind::FuncLit(_, GoTy::Unit, inner) = &args[0].kind else {
                    panic!()
                };
                assert!(matches!(inner[0], GoStmt::Short(_, _)));
                assert!(matches!(inner[1], GoStmt::Assign(_, _)));
                assert!(matches!(inner.last(), Some(GoStmt::Return(Some(_)))));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_long_run_of_arms_is_cut_into_chunks_that_return_a_step() {
        // 1000 short arms (each `if … { return x }`) in a TCO loop, two of
        // which jump: the run becomes chunks; every return inside is a
        // `rt.StepReturn`, every jump a `rt.StepJump`, and each chunk ends
        // with `rt.StepNext`.
        let mut arms: Vec<GoStmt> = (0..1000)
            .map(|i| {
                let tail = if i % 500 == 7 {
                    GoStmt::Continue
                } else {
                    ret_x()
                };
                GoStmt::If(cond(), vec![tail], vec![])
            })
            .collect();
        arms.push(GoStmt::Expr(id(
            "panic(rt.Unreachable(\"case\"))",
            GoTy::Unit,
        )));
        let mut items = vec![func(int(), vec![GoStmt::Loop(arms)])];
        outline_large_branches(&mut items);
        let GoStmt::Loop(b) = &body(&items[0])[0] else {
            panic!()
        };
        let s = format!("{b:?}");
        let chunks = b
            .iter()
            .filter(|s| matches!(s, GoStmt::Short(n, _) if n.starts_with("_o")))
            .count();
        assert!(chunks >= 4, "{chunks}");
        assert_eq!(s.matches("rt.StepNext").count(), chunks);
        assert_eq!(s.matches("rt.StepJump").count(), 2);
        assert_eq!(s.matches("rt.StepReturn").count(), 998);
        // Two chunks jump, so two of them are followed by `continue`.
        assert_eq!(
            b.iter()
                .filter(|s| matches!(s, GoStmt::If(_, t, _) if t == &vec![GoStmt::Continue]))
                .count(),
            2
        );
        assert!(
            matches!(b.last(), Some(GoStmt::Expr(_))),
            "the fall-through panic stays last"
        );
    }

    /// Count the chunk calls anywhere, closures included.
    fn chunk_calls(items: &[GoItem]) -> usize {
        format!("{items:?}").matches("rt.OutlineStep").count()
    }

    #[test]
    fn a_nested_case_inside_one_arm_is_chunked_inside_its_closure() {
        // `update (Page sub) m = case sub of <1000 arms>`: the inner case is one
        // terminating branch of the outer, and its own arms must be chunked too.
        let mut inner: Vec<GoStmt> = (0..1000).map(|_| arm(3, ret_x())).collect();
        inner.push(GoStmt::Expr(id(
            "panic(rt.Unreachable(\"case\"))",
            GoTy::Unit,
        )));
        let outer = vec![
            GoStmt::IfTypeAssert {
                binder: "_v".into(),
                ok: "_ok".into(),
                subj: id("x", GoTy::Any),
                ty: int(),
                then: vec![GoStmt::Scope(inner)],
            },
            ret_x(),
        ];
        let mut items = vec![func(int(), outer)];
        outline_large_branches(&mut items);
        assert!(chunk_calls(&items) >= 4, "{}", chunk_calls(&items));
    }

    #[test]
    fn a_list_ending_in_a_chunked_if_else_still_terminates() {
        // A large function ending in one `if … else` whose condition alone is
        // large, after a long run: the end must stay a terminating statement.
        let mut big = id("x", int());
        for _ in 0..300 {
            big = GoExpr::new(
                GoExprKind::Binary(GoBin::Eq, Box::new(big), Box::new(lit(0))),
                GoTy::Bare(Prim::Bool),
            );
        }
        let mut list: Vec<GoStmt> = (0..1000)
            .map(|_| GoStmt::If(cond(), vec![ret_x()], vec![]))
            .collect();
        list.push(GoStmt::If(
            big,
            vec![ret_x()],
            vec![GoStmt::Return(Some(lit(1)))],
        ));
        let mut items = vec![func(int(), list)];
        outline_large_branches(&mut items);
        assert!(chunk_calls(&items) >= 2);
        assert!(terminates(body(&items[0])), "{:?}", body(&items[0]).last());
    }

    #[test]
    fn a_long_else_if_chain_becomes_a_flat_run_not_a_nest_of_closures() {
        let mut e: Vec<GoStmt> = vec![GoStmt::Return(Some(lit(-1)))];
        for i in 0..800 {
            e = vec![GoStmt::If(cond(), vec![GoStmt::Return(Some(lit(i)))], e)];
        }
        let mut items = vec![func(int(), e)];
        outline_large_branches(&mut items);
        let b = body(&items[0]);
        // Flat: chunks at the top level, and no closure nests another chunk.
        assert!(b.len() > 10, "{}", b.len());
        assert!(terminates(b));
        let s = format!("{b:?}");
        assert!(
            !s.contains("rt.Outline\""),
            "an arm this short is not outlined"
        );
        assert!(chunk_calls(&items) >= 4);
    }

    #[test]
    fn chunking_a_list_that_ends_in_if_else_appends_an_unreachable_end() {
        // chunk_runs alone (no unchaining): the terminating `if … else` joins
        // the last chunk, so the list ends with the unreachable panic.
        let mut list: Vec<GoStmt> = (0..300)
            .map(|_| GoStmt::If(cond(), vec![ret_x()], vec![]))
            .collect();
        list.push(GoStmt::If(
            cond(),
            vec![ret_x()],
            vec![GoStmt::Return(Some(lit(1)))],
        ));
        assert!(terminates(&list));
        chunk_runs(&mut list, &int(), &mut 0);
        assert!(terminates(&list));
        assert!(
            matches!(list.last(), Some(GoStmt::Expr(e)) if is_panic(e)),
            "{:?}",
            list.last()
        );
    }

    #[test]
    fn an_arm_holding_a_loop_is_not_chunked_and_comments_join_a_run() {
        let mut list: Vec<GoStmt> = Vec::new();
        for i in 0..300 {
            list.push(GoStmt::If(cond(), vec![ret_x()], vec![]));
            if i % 50 == 0 {
                list.push(GoStmt::Comment("coverage".into()));
            }
        }
        // An `if` whose body holds a loop stays in place, between two runs.
        list.insert(
            150,
            GoStmt::If(cond(), vec![GoStmt::Loop(vec![ret_x()])], vec![]),
        );
        list.push(ret_x());
        chunk_runs(&mut list, &int(), &mut 0);
        assert!(list
            .iter()
            .any(|s| matches!(s, GoStmt::If(_, t, _) if matches!(t[..], [GoStmt::Loop(_)]))));
        // Comments did not split the runs into pieces too small to chunk.
        let chunks = list
            .iter()
            .filter(|s| matches!(s, GoStmt::Short(n, _) if n.starts_with("_o")))
            .count();
        assert!(chunks >= 4, "{chunks}");
        assert!(
            !list.iter().any(|s| matches!(s, GoStmt::Comment(_))),
            "comments moved into chunks"
        );
    }
}
