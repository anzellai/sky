//! Closure capture narrowing: a closure that reads only fields of a captured
//! record captures those fields, not the record.
//!
//! A Go closure keeps every local it names alive for as long as the closure
//! lives. Sky lowers a record to a Go struct value, so a lambda that reads
//! `o.encFields` keeps the WHOLE of `o` alive, with every list and function
//! the record holds. `Std.Codec.field` is the measured case (#547 round 2):
//! its `encFields` closure named the previous builder `o` and the field codec
//! `fc`, so each step of a 380-field `|> Codec.field` chain kept every earlier
//! builder alive through the closure chain, about 24 MB of a large web:app
//! client's heap after sign-in.
//!
//! The pass reads each such field once, where the closure is created:
//!
//! ```go
//! return Rec{F: func(x any) T { … o.EncFields(x) … }}
//! // becomes
//! _cf0 := o.EncFields
//! return Rec{F: func(x any) T { … _cf0(x) … }}
//! ```
//!
//! This keeps the meaning of the program. A Sky record is immutable and a Go
//! struct value has no nil: reading one of its fields is pure, total and
//! cannot panic, so reading it when the closure is made gives the value the
//! closure would read later. The read is placed immediately before the
//! statement that makes the closure, where the record's name resolves to the
//! same variable as inside the closure. The pass does not apply when:
//!
//! - the closure also uses the record as a whole (it needs it all);
//! - the record's variable is assigned anywhere in the function (a TCO loop
//!   parameter, a record-update temporary), so a later read could differ;
//! - the closure declares the same name itself (shadowing);
//! - the variable's Go type is not a Sky record struct (an FFI type, `any`, a
//!   type parameter): only a lowered record is known to be immutable data;
//! - the closure is called where it is made (an IIFE): it does not outlive
//!   the statement, so it retains nothing;
//! - the closure is the right operand of `&&` / `||`, which may not run.
//!
//! The pass runs on the finished IR, after `shape::flatten_tail_blocks` and
//! before `shape::outline_large_branches`, adds no `rt.Coerce`, and changes no
//! runtime contract.

use std::collections::{BTreeMap, HashSet};

use crate::ir::{GoBin, GoExpr, GoExprKind, GoItem, GoStmt, GoTy, GoTypeDef};

/// Narrow the captures of every closure in the program (see the module docs).
pub fn hoist_captured_fields(items: &mut [GoItem]) {
    let records: HashSet<String> = items
        .iter()
        .filter_map(|it| match it {
            GoItem::Type(name, GoTypeDef::Struct(_) | GoTypeDef::RuntimeAlias(_)) => {
                Some(name.clone())
            }
            // A generic record is emitted pre-rendered by the lowerer
            // (`type Cfg_R[T1 any] struct { … }`, `lower_type_decl`).
            GoItem::Raw(raw) => generic_struct_name(raw),
            _ => None,
        })
        .collect();
    let mut n = 0usize;
    for it in items.iter_mut() {
        match it {
            GoItem::Func(f) => {
                let mut cx = Cx::new(&records, &mut n);
                for p in &f.params {
                    cx.locals.insert(p.name.clone());
                }
                cx.scan(&f.body);
                cx.list(&mut f.body);
            }
            GoItem::Init(ss) => {
                let mut cx = Cx::new(&records, &mut n);
                cx.scan(ss);
                cx.list(ss);
            }
            GoItem::Var(_, _, Some(e)) => {
                let mut cx = Cx::new(&records, &mut n);
                scan_expr(e, &mut cx.locals, &mut cx.assigned);
                cx.nested_expr(e);
            }
            GoItem::Var(_, _, None) | GoItem::Type(_, _) | GoItem::Raw(_) => {}
        }
    }
}

/// The name of a pre-rendered generic struct declaration.
fn generic_struct_name(raw: &str) -> Option<String> {
    let rest = raw.strip_prefix("type ")?;
    let (name, rest) = rest.split_once('[')?;
    let ok = !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && rest
            .split_once("] struct {")
            .is_some_and(|(params, _)| !params.contains('\n'));
    ok.then(|| name.to_string())
}

struct Cx<'a> {
    records: &'a HashSet<String>,
    /// Every name the function declares (parameters, `:=`, `var`, binders).
    locals: HashSet<String>,
    /// Every name the function assigns after its declaration.
    assigned: HashSet<String>,
    n: &'a mut usize,
}

/// How a closure uses one free name.
#[derive(Default)]
struct Use {
    whole: bool,
    record: bool,
    /// Each field path read (`a` for `o.a`, `a.b` for `o.a.b`), with the
    /// read itself.
    fields: BTreeMap<String, GoExpr>,
}

impl<'a> Cx<'a> {
    fn new(records: &'a HashSet<String>, n: &'a mut usize) -> Self {
        Cx {
            records,
            locals: HashSet::new(),
            assigned: HashSet::new(),
            n,
        }
    }

    fn scan(&mut self, body: &[GoStmt]) {
        for s in body {
            scan_stmt(s, &mut self.locals, &mut self.assigned);
        }
    }

    fn is_record(&self, t: &GoTy) -> bool {
        match t {
            GoTy::Named(name, _) => self.records.contains(name),
            GoTy::Struct(_) => true,
            _ => false,
        }
    }

    /// Rewrite a statement list: nested bodies first (so an inner closure's
    /// reads are hoisted into its parent's body, where the parent may hoist
    /// them again), then the closures this list's statements make.
    fn list(&mut self, body: &mut Vec<GoStmt>) {
        base::ensure_stack(|| {
            let old = std::mem::take(body);
            for mut s in old {
                self.nested_stmt(&mut s);
                let mut pre = Vec::new();
                eager_exprs(&mut s, &mut |e| self.hoist_in(e, &mut pre));
                body.extend(pre);
                body.push(s);
            }
        })
    }

    fn nested_stmt(&mut self, s: &mut GoStmt) {
        match s {
            GoStmt::If(c, t, e) => {
                self.nested_expr(c);
                self.list(t);
                self.list(e);
            }
            GoStmt::IfTypeAssert { subj, then, .. } => {
                self.nested_expr(subj);
                self.list(then);
            }
            GoStmt::Scope(b) | GoStmt::Loop(b) => self.list(b),
            other => eager_exprs(other, &mut |e| self.nested_expr(e)),
        }
    }

    /// Every closure and IIFE body inside an expression.
    fn nested_expr(&mut self, e: &mut GoExpr) {
        base::ensure_stack(|| match &mut e.kind {
            GoExprKind::FuncLit(_, _, body) | GoExprKind::Block(body) => self.list(body),
            _ => children_mut(e, &mut |c| self.nested_expr(c)),
        })
    }

    /// The closures an expression makes when its statement runs.
    fn hoist_in(&mut self, e: &mut GoExpr, pre: &mut Vec<GoStmt>) {
        base::ensure_stack(|| match &mut e.kind {
            GoExprKind::FuncLit(params, _, body) => {
                let params: Vec<String> = params.iter().map(|p| p.name.clone()).collect();
                self.narrow(&params, body, pre);
            }
            GoExprKind::Block(_) => {}
            GoExprKind::Call(callee, args) => {
                if !matches!(callee.kind, GoExprKind::FuncLit(..)) {
                    self.hoist_in(callee, pre);
                }
                for a in args {
                    self.hoist_in(a, pre);
                }
            }
            GoExprKind::Binary(GoBin::And | GoBin::Or, l, _) => self.hoist_in(l, pre),
            _ => children_mut(e, &mut |c| self.hoist_in(c, pre)),
        })
    }

    /// One closure: hoist each field read of a captured record it uses only
    /// through field reads.
    fn narrow(&mut self, params: &[String], body: &mut [GoStmt], pre: &mut Vec<GoStmt>) {
        let mut inner: HashSet<String> = params.iter().cloned().collect();
        let mut inner_assigned = HashSet::new();
        for s in body.iter() {
            scan_stmt(s, &mut inner, &mut inner_assigned);
        }
        let mut uses: BTreeMap<String, Use> = BTreeMap::new();
        for s in body.iter() {
            uses_stmt(s, &inner, &mut uses, self);
        }
        let mut map: BTreeMap<(String, String), String> = BTreeMap::new();
        for (v, u) in uses {
            if u.whole
                || !u.record
                || u.fields.is_empty()
                || !self.locals.contains(&v)
                || self.assigned.contains(&v)
                || inner_assigned.contains(&v)
            {
                continue;
            }
            for (f, read) in u.fields {
                let name = format!("_cf{}", *self.n);
                *self.n += 1;
                pre.push(GoStmt::Short(name.clone(), read));
                self.locals.insert(name.clone());
                map.insert((v.clone(), f), name);
            }
        }
        if !map.is_empty() {
            for s in body.iter_mut() {
                stmt_exprs_deep(s, &mut |e| replace(e, &map));
            }
        }
    }
}

/// Whether a value of this Go type holds no struct inline, so reading it
/// copies at most a few words: a function, a slice, a map, an interface or a
/// scalar. A record, a tuple, a `Maybe` / `Result` wrapper or a type
/// parameter may hold a whole record by value.
fn holds_no_struct(t: &GoTy) -> bool {
    matches!(
        t,
        GoTy::Func(..) | GoTy::Slice(_) | GoTy::Map(..) | GoTy::Any | GoTy::Bare(_) | GoTy::Unit
    )
}

/// A selector chain `v.a.b` on a local: its root name and field path, or
/// `None` when the chain does not start at a name.
fn sel_path(e: &GoExpr) -> Option<(String, String)> {
    let mut fields = Vec::new();
    let mut cur = e;
    while let GoExprKind::Selector(b, f) = &cur.kind {
        fields.push(f.as_str());
        cur = b;
    }
    match &cur.kind {
        GoExprKind::Ident(v) if !fields.is_empty() => {
            fields.reverse();
            Some((v.clone(), fields.join(".")))
        }
        _ => None,
    }
}

/// [`sel_path`], and whether every receiver in the chain is a record (so
/// each step is a plain field read).
fn sel_chain(e: &GoExpr, cx: &Cx) -> Option<(String, String, bool)> {
    let (v, path) = sel_path(e)?;
    let mut records = true;
    let mut cur = e;
    while let GoExprKind::Selector(b, _) = &cur.kind {
        records &= cx.is_record(&b.ty);
        cur = b;
    }
    Some((v, path, records))
}

/// Record the closure body's uses of names it does not declare itself.
fn uses_stmt(s: &GoStmt, inner: &HashSet<String>, uses: &mut BTreeMap<String, Use>, cx: &Cx) {
    match s {
        GoStmt::Assign(name, _) if !inner.contains(name) => {
            uses.entry(name.clone()).or_default().whole = true;
        }
        _ => {}
    }
    stmt_exprs_ref(s, &mut |e| uses_expr(e, inner, uses, cx));
}

fn uses_expr(e: &GoExpr, inner: &HashSet<String>, uses: &mut BTreeMap<String, Use>, cx: &Cx) {
    base::ensure_stack(|| match &e.kind {
        GoExprKind::Selector(b, _) => match sel_chain(e, cx) {
            Some((v, path, records)) if !inner.contains(&v) => {
                let u = uses.entry(v).or_default();
                // The whole chain to its leaf is read once. A leaf that is
                // itself a record is not: reading it would copy the struct
                // at every closure creation, so the closure keeps the root.
                if records && holds_no_struct(&e.ty) {
                    u.record = true;
                    u.fields.insert(path, e.clone());
                } else {
                    u.whole = true;
                }
            }
            Some(_) => {}
            None => uses_expr(b, inner, uses, cx),
        },
        GoExprKind::Ident(v) => {
            if !inner.contains(v) {
                uses.entry(v.clone()).or_default().whole = true;
            }
        }
        GoExprKind::FuncLit(_, _, body) | GoExprKind::Block(body) => {
            for s in body {
                uses_stmt(s, inner, uses, cx);
            }
        }
        _ => children_ref(e, &mut |c| uses_expr(c, inner, uses, cx)),
    })
}

fn replace(e: &mut GoExpr, map: &BTreeMap<(String, String), String>) {
    base::ensure_stack(|| {
        if let Some((v, path)) = sel_path(e) {
            if let Some(name) = map.get(&(v, path)) {
                e.kind = GoExprKind::Ident(name.clone());
                return;
            }
        }
        match &mut e.kind {
            GoExprKind::FuncLit(_, _, body) | GoExprKind::Block(body) => {
                for s in body.iter_mut() {
                    stmt_exprs_deep(s, &mut |c| replace(c, map));
                }
            }
            _ => children_mut(e, &mut |c| replace(c, map)),
        }
    })
}

/// Every name a statement declares or assigns, deep (closures included).
fn scan_stmt(s: &GoStmt, locals: &mut HashSet<String>, assigned: &mut HashSet<String>) {
    base::ensure_stack(|| {
        match s {
            GoStmt::Short(n, _) | GoStmt::VarDecl(n, _) => {
                locals.insert(n.clone());
            }
            GoStmt::Assign(n, _) => {
                assigned.insert(n.clone());
            }
            GoStmt::AssignField(b, _, _) => {
                // The root of the assigned place (`_u.F = v`, or a nested
                // `x.a.b = v` a later lowering might emit).
                let mut root = b;
                while let GoExprKind::Selector(inner, _) = &root.kind {
                    root = inner;
                }
                if let GoExprKind::Ident(n) = &root.kind {
                    assigned.insert(n.clone());
                }
            }
            GoStmt::IfTypeAssert { binder, ok, .. } => {
                locals.insert(binder.clone());
                locals.insert(ok.clone());
            }
            _ => {}
        }
        match s {
            GoStmt::If(_, t, e) => {
                t.iter().for_each(|s| scan_stmt(s, locals, assigned));
                e.iter().for_each(|s| scan_stmt(s, locals, assigned));
            }
            GoStmt::IfTypeAssert { then, .. } => {
                then.iter().for_each(|s| scan_stmt(s, locals, assigned))
            }
            GoStmt::Scope(b) | GoStmt::Loop(b) => {
                b.iter().for_each(|s| scan_stmt(s, locals, assigned))
            }
            _ => {}
        }
        stmt_own_exprs_ref(s, &mut |e| scan_expr(e, locals, assigned));
    })
}

fn scan_expr(e: &GoExpr, locals: &mut HashSet<String>, assigned: &mut HashSet<String>) {
    base::ensure_stack(|| match &e.kind {
        GoExprKind::FuncLit(params, _, body) => {
            for p in params {
                locals.insert(p.name.clone());
            }
            body.iter().for_each(|s| scan_stmt(s, locals, assigned));
        }
        GoExprKind::Block(body) => body.iter().for_each(|s| scan_stmt(s, locals, assigned)),
        _ => children_ref(e, &mut |c| scan_expr(c, locals, assigned)),
    })
}

/// The expressions a statement evaluates itself (not those of nested lists).
fn eager_exprs(s: &mut GoStmt, f: &mut impl FnMut(&mut GoExpr)) {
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
        GoStmt::If(c, _, _) => f(c),
        GoStmt::IfTypeAssert { subj, .. } => f(subj),
        GoStmt::Scope(_)
        | GoStmt::Loop(_)
        | GoStmt::VarDecl(_, _)
        | GoStmt::Continue
        | GoStmt::Return(None)
        | GoStmt::Comment(_) => {}
    }
}

fn stmt_own_exprs_ref(s: &GoStmt, f: &mut impl FnMut(&GoExpr)) {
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
        GoStmt::If(c, _, _) => f(c),
        GoStmt::IfTypeAssert { subj, .. } => f(subj),
        _ => {}
    }
}

/// Every expression of a statement, nested statement lists included.
fn stmt_exprs_ref(s: &GoStmt, f: &mut impl FnMut(&GoExpr)) {
    stmt_own_exprs_ref(s, f);
    match s {
        GoStmt::If(_, t, e) => {
            t.iter().for_each(|s| stmt_exprs_ref(s, f));
            e.iter().for_each(|s| stmt_exprs_ref(s, f));
        }
        GoStmt::IfTypeAssert { then, .. } => then.iter().for_each(|s| stmt_exprs_ref(s, f)),
        GoStmt::Scope(b) | GoStmt::Loop(b) => b.iter().for_each(|s| stmt_exprs_ref(s, f)),
        _ => {}
    }
}

fn stmt_exprs_deep(s: &mut GoStmt, f: &mut impl FnMut(&mut GoExpr)) {
    eager_exprs(s, f);
    match s {
        GoStmt::If(_, t, e) => {
            t.iter_mut().for_each(|s| stmt_exprs_deep(s, f));
            e.iter_mut().for_each(|s| stmt_exprs_deep(s, f));
        }
        GoStmt::IfTypeAssert { then, .. } => then.iter_mut().for_each(|s| stmt_exprs_deep(s, f)),
        GoStmt::Scope(b) | GoStmt::Loop(b) => b.iter_mut().for_each(|s| stmt_exprs_deep(s, f)),
        _ => {}
    }
}

fn children_mut(e: &mut GoExpr, f: &mut impl FnMut(&mut GoExpr)) {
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

fn children_ref(e: &GoExpr, f: &mut impl FnMut(&GoExpr)) {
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
    use crate::ir::{GoFuncDecl, GoParam, Prim};

    fn rec_ty() -> GoTy {
        GoTy::Named("Main_Payload_R".into(), vec![])
    }
    fn fn_ty() -> GoTy {
        GoTy::Func(vec![GoTy::Any], Box::new(GoTy::Any))
    }
    fn id(n: &str, t: GoTy) -> GoExpr {
        GoExpr::new(GoExprKind::Ident(n.into()), t)
    }
    fn sel(v: &str, t: GoTy, f: &str) -> GoExpr {
        GoExpr::new(GoExprKind::Selector(Box::new(id(v, t)), f.into()), fn_ty())
    }
    fn call(f: GoExpr, args: Vec<GoExpr>) -> GoExpr {
        GoExpr::new(GoExprKind::Call(Box::new(f), args), GoTy::Any)
    }
    fn lam(param: &str, body: Vec<GoStmt>) -> GoExpr {
        GoExpr::new(
            GoExprKind::FuncLit(
                vec![GoParam {
                    name: param.into(),
                    ty: GoTy::Any,
                }],
                GoTy::Any,
                body,
            ),
            fn_ty(),
        )
    }
    fn record_item() -> GoItem {
        GoItem::Type(
            "Main_Payload_R".into(),
            GoTypeDef::Struct(vec![("Enc".into(), fn_ty()), ("Cols".into(), GoTy::Any)]),
        )
    }
    fn func(params: Vec<(&str, GoTy)>, body: Vec<GoStmt>) -> GoItem {
        GoItem::Func(GoFuncDecl {
            name: "Main_field".into(),
            type_params: vec![],
            params: params
                .into_iter()
                .map(|(n, ty)| GoParam { name: n.into(), ty })
                .collect(),
            ret: fn_ty(),
            body,
            doc: None,
        })
    }
    fn run(body: Vec<GoStmt>, params: Vec<(&str, GoTy)>) -> Vec<GoStmt> {
        let mut items = vec![record_item(), func(params, body)];
        hoist_captured_fields(&mut items);
        match items.pop() {
            Some(GoItem::Func(f)) => f.body,
            _ => unreachable!(),
        }
    }
    fn names_in(body: &[GoStmt]) -> Vec<String> {
        let mut out = Vec::new();
        for s in body {
            stmt_exprs_ref(s, &mut |e| collect_idents(e, &mut out));
        }
        out
    }
    fn collect_idents(e: &GoExpr, out: &mut Vec<String>) {
        match &e.kind {
            GoExprKind::Ident(n) => out.push(n.clone()),
            GoExprKind::FuncLit(_, _, b) | GoExprKind::Block(b) => {
                for s in b {
                    stmt_exprs_ref(s, &mut |c| collect_idents(c, out));
                }
            }
            _ => children_ref(e, &mut |c| collect_idents(c, out)),
        }
    }
    fn lambda_body(s: &GoStmt) -> &[GoStmt] {
        match s {
            GoStmt::Return(Some(GoExpr {
                kind: GoExprKind::FuncLit(_, _, b),
                ..
            })) => b,
            other => panic!("not a returned closure: {other:?}"),
        }
    }

    // `return func(x) { return o.Enc(x) }`: the closure reads only `o.Enc`.
    #[test]
    fn a_field_read_of_a_captured_record_is_hoisted() {
        let body = vec![GoStmt::Return(Some(lam(
            "x",
            vec![GoStmt::Return(Some(call(
                sel("o", rec_ty(), "Enc"),
                vec![id("x", GoTy::Any)],
            )))],
        )))];
        let out = run(body, vec![("o", rec_ty())]);
        assert_eq!(out.len(), 2, "{out:?}");
        match &out[0] {
            GoStmt::Short(n, e) => {
                assert_eq!(n, "_cf0");
                assert!(matches!(&e.kind, GoExprKind::Selector(b, f)
                    if f == "Enc" && matches!(&b.kind, GoExprKind::Ident(v) if v == "o")));
            }
            other => panic!("expected the hoisted read: {other:?}"),
        }
        let inside = names_in(lambda_body(&out[1]));
        assert!(inside.contains(&"_cf0".to_string()), "{inside:?}");
        assert!(
            !inside.contains(&"o".to_string()),
            "the closure still names o: {inside:?}"
        );
    }

    // The closure also passes `o` whole: it needs all of it.
    #[test]
    fn a_whole_use_keeps_the_capture() {
        let body = vec![GoStmt::Return(Some(lam(
            "x",
            vec![GoStmt::Return(Some(call(
                sel("o", rec_ty(), "Enc"),
                vec![id("o", rec_ty())],
            )))],
        )))];
        let out = run(body.clone(), vec![("o", rec_ty())]);
        assert_eq!(out, body);
    }

    // A loop parameter reassigned by TCO, a non-record, a shadowing closure
    // and an IIFE are left as they are.
    #[test]
    fn unsafe_or_useless_shapes_are_left_alone() {
        let ret = |e: GoExpr| GoStmt::Return(Some(e));
        let reads_o = || lam("x", vec![ret(call(sel("o", rec_ty(), "Enc"), vec![]))]);
        // assigned
        let body = vec![
            GoStmt::Assign("o".into(), id("p", rec_ty())),
            ret(reads_o()),
        ];
        assert_eq!(
            run(body.clone(), vec![("o", rec_ty()), ("p", rec_ty())]),
            body
        );
        // not a record type
        let ffi = GoTy::Named("pkg_Thing".into(), vec![]);
        let body = vec![ret(lam(
            "x",
            vec![ret(call(sel("o", ffi.clone(), "Enc"), vec![]))],
        ))];
        assert_eq!(run(body.clone(), vec![("o", ffi)]), body);
        // shadowed inside the closure
        let body = vec![ret(lam(
            "x",
            vec![
                GoStmt::Short("o".into(), id("x", rec_ty())),
                ret(call(sel("o", rec_ty(), "Enc"), vec![])),
            ],
        ))];
        assert_eq!(run(body.clone(), vec![("o", rec_ty())]), body);
        // called where it is made
        let body = vec![ret(call(reads_o(), vec![]))];
        assert_eq!(run(body.clone(), vec![("o", rec_ty())]), body);
        // a type parameter receiver
        let tv = GoTy::TyVar("T1".into());
        let body = vec![ret(lam(
            "x",
            vec![ret(call(sel("o", tv.clone(), "Enc"), vec![]))],
        ))];
        assert_eq!(run(body.clone(), vec![("o", tv)]), body);
    }

    // An inner closure's read is hoisted into the outer closure, and then out
    // of the outer one too.
    #[test]
    fn nested_closures_hoist_to_the_outermost_creation() {
        let inner = lam(
            "y",
            vec![GoStmt::Return(Some(call(
                sel("o", rec_ty(), "Enc"),
                vec![id("y", GoTy::Any)],
            )))],
        );
        let body = vec![GoStmt::Return(Some(lam(
            "x",
            vec![GoStmt::Return(Some(inner))],
        )))];
        let out = run(body, vec![("o", rec_ty())]);
        assert!(matches!(&out[0], GoStmt::Short(_, _)), "{out:?}");
        let inside = names_in(lambda_body(out.last().unwrap()));
        assert!(!inside.contains(&"o".to_string()), "{inside:?}");
    }

    // Two fields read: both hoisted, each once; a closure inside a struct
    // literal (the `Codec.field` shape) is reached.
    #[test]
    fn struct_literal_closures_are_reached() {
        let closure = lam(
            "x",
            vec![GoStmt::Return(Some(call(
                sel("o", rec_ty(), "Enc"),
                vec![
                    call(sel("fc", rec_ty(), "Enc"), vec![id("x", GoTy::Any)]),
                    {
                        let e = sel("o", rec_ty(), "Cols");
                        e
                    },
                ],
            )))],
        );
        let lit = GoExpr::new(
            GoExprKind::StructLit("Main_Payload_R".into(), vec![("Enc".into(), closure)]),
            rec_ty(),
        );
        let out = run(
            vec![GoStmt::Return(Some(lit))],
            vec![("o", rec_ty()), ("fc", rec_ty())],
        );
        let shorts = out
            .iter()
            .filter(|s| matches!(s, GoStmt::Short(_, _)))
            .count();
        assert_eq!(shorts, 3, "{out:?}");
        let mut inside = Vec::new();
        stmt_exprs_ref(out.last().unwrap(), &mut |e| collect_idents(e, &mut inside));
        assert!(!inside.contains(&"o".to_string()) && !inside.contains(&"fc".to_string()));
        let _ = Prim::Int;
    }
}

#[cfg(test)]
mod generic_tests {
    use super::*;
    use crate::ir::{GoFuncDecl, GoParam};

    // A generic record is a pre-rendered `type X_R[T1 any] struct { … }`.
    #[test]
    fn a_generic_record_receiver_is_hoisted() {
        assert_eq!(
            generic_struct_name("type Std_Codec_ObjectPayload_R[T1 any, T2 any] struct { A T1 }"),
            Some("Std_Codec_ObjectPayload_R".to_string())
        );
        assert_eq!(generic_struct_name("type X = rt.SkyADT"), None);
        assert_eq!(generic_struct_name("func init() { }"), None);
        let rty = GoTy::Named("Std_Codec_ObjectPayload_R".into(), vec![GoTy::Any]);
        let fty = GoTy::Func(vec![GoTy::Any], Box::new(GoTy::Any));
        let read = GoExpr::new(
            GoExprKind::Selector(
                Box::new(GoExpr::new(GoExprKind::Ident("o".into()), rty.clone())),
                "EncFields".into(),
            ),
            fty.clone(),
        );
        let closure = GoExpr::new(
            GoExprKind::FuncLit(vec![], GoTy::Any, vec![GoStmt::Return(Some(read))]),
            fty.clone(),
        );
        let mut items = vec![
            GoItem::Raw(
                "type Std_Codec_ObjectPayload_R[T1 any] struct { EncFields func(T1) any }".into(),
            ),
            GoItem::Func(GoFuncDecl {
                name: "f".into(),
                type_params: vec![],
                params: vec![GoParam {
                    name: "o".into(),
                    ty: rty,
                }],
                ret: fty,
                body: vec![GoStmt::Return(Some(closure))],
                doc: None,
            }),
        ];
        hoist_captured_fields(&mut items);
        match &items[1] {
            GoItem::Func(f) => assert!(
                matches!(&f.body[0], GoStmt::Short(n, _) if n == "_cf0"),
                "{:?}",
                f.body
            ),
            _ => unreachable!(),
        }
    }
}

#[cfg(test)]
mod chain_tests {
    use super::*;
    use crate::ir::{GoFuncDecl, GoParam};

    fn model() -> GoTy {
        GoTy::Named("Main_Model_R".into(), vec![])
    }
    fn page() -> GoTy {
        GoTy::Named("Main_Page_R".into(), vec![])
    }
    fn id(n: &str, t: GoTy) -> GoExpr {
        GoExpr::new(GoExprKind::Ident(n.into()), t)
    }
    fn sel(b: GoExpr, f: &str, t: GoTy) -> GoExpr {
        GoExpr::new(GoExprKind::Selector(Box::new(b), f.into()), t)
    }
    fn closure_returning(e: GoExpr) -> GoExpr {
        GoExpr::new(
            GoExprKind::FuncLit(vec![], GoTy::Any, vec![GoStmt::Return(Some(e))]),
            GoTy::Func(vec![], Box::new(GoTy::Any)),
        )
    }
    fn run(body: Vec<GoStmt>) -> Vec<GoStmt> {
        let rec = |n: &str| GoItem::Type(n.into(), GoTypeDef::Struct(vec![]));
        let mut items = vec![
            rec("Main_Model_R"),
            rec("Main_Page_R"),
            GoItem::Func(GoFuncDecl {
                name: "f".into(),
                type_params: vec![],
                params: vec![GoParam {
                    name: "m".into(),
                    ty: model(),
                }],
                ret: GoTy::Any,
                body,
                doc: None,
            }),
        ];
        hoist_captured_fields(&mut items);
        match items.pop() {
            Some(GoItem::Func(f)) => f.body,
            _ => unreachable!(),
        }
    }

    // `m.page.id` is read to its leaf (a string), not as the `m.page` struct.
    #[test]
    fn a_selector_chain_is_hoisted_to_its_leaf() {
        let leaf = sel(
            sel(id("m", model()), "Page", page()),
            "Id",
            GoTy::Bare(crate::ir::Prim::Str),
        );
        let out = run(vec![GoStmt::Return(Some(closure_returning(leaf)))]);
        match &out[0] {
            GoStmt::Short(_, e) => assert_eq!(sel_path(e), Some(("m".into(), "Page.Id".into()))),
            other => panic!("expected the hoisted leaf read: {other:?}"),
        }
    }

    // A closure that reads the record-typed `m.page` keeps `m`: hoisting
    // would copy the struct at every closure creation.
    #[test]
    fn a_record_typed_leaf_is_not_copied() {
        let body = vec![GoStmt::Return(Some(closure_returning(sel(
            id("m", model()),
            "Page",
            page(),
        ))))];
        assert_eq!(run(body.clone()), body);
    }

    // A `Maybe` of a record (or a tuple) holds the record inline: not hoisted.
    #[test]
    fn a_wrapper_of_a_record_is_not_copied() {
        let maybe = GoTy::Named("rt.SkyMaybe".into(), vec![page()]);
        let body = vec![GoStmt::Return(Some(closure_returning(sel(
            id("m", model()),
            "Editing",
            maybe,
        ))))];
        assert_eq!(run(body.clone()), body);
        let pair = GoTy::Tuple(vec![page(), GoTy::Any]);
        let body = vec![GoStmt::Return(Some(closure_returning(sel(
            id("m", model()),
            "Pair",
            pair,
        ))))];
        assert_eq!(run(body.clone()), body);
    }

    // `m.page.id = x` (a nested place) marks `m` as assigned.
    #[test]
    fn a_nested_field_assignment_marks_the_root() {
        let leaf = || {
            sel(
                sel(id("m", model()), "Page", page()),
                "Id",
                GoTy::Bare(crate::ir::Prim::Str),
            )
        };
        let body = vec![
            GoStmt::AssignField(
                sel(id("m", model()), "Page", page()),
                "Id".into(),
                id("x", GoTy::Any),
            ),
            GoStmt::Return(Some(closure_returning(leaf()))),
        ];
        assert_eq!(run(body.clone()), body);
    }
}
