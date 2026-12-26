//! Mutual tail calls between `let` functions are one loop (#467).
//!
//! A `let` group of two or more functions that call each other only in tail
//! position (every reference a member's body makes to a member is a saturated
//! call in tail position) is lowered to ONE dispatch closure that runs a
//! `for {}` loop, and each member to a thin closure that enters it:
//!
//! ```go
//! group := func(tag int, k_1 int, k_2 int) bool {
//!     for {
//!         if tag == 0 { …; k_2 = k_1 - 1; tag = 1; continue }   // even
//!         …; k_1 = k_2 - 1; tag = 0; continue                   // odd
//!     }
//! }
//! var even_1 func(int) bool
//! var odd_2 func(int) bool
//! even_1 = func(a int) bool { var b int; return group(0, a, b) }
//! odd_2 = func(b int) bool { var a int; return group(1, a, b) }
//! ```
//!
//! A tail call to a member reassigns that member's params (and its numeric
//! evidence params) from temporaries, sets `tag`, and continues: the same jump
//! `try_tail_jump` makes for a self-call (doc 07 §4), with the tag added. No
//! member calls another member's closure, so the recursion depth pass
//! (`rec_depth.rs`) finds no cycle and adds no depth twin: a walk of any length
//! between the members runs at a constant Go stack, where before each step was
//! a Go call through `rt.RecGuard` and a long walk ended in `RecursionLimit`.
//!
//! Each body is lowered once, inside the dispatch closure. The members keep
//! the Go types `register_local_function` gave them, so every other use of a
//! member (a call from the `let` body, a member passed as a value) is
//! unchanged.
//!
//! Doc 14: no runtime-narrowing origin is touched. The loop variables carry
//! the same Go types the members' params have, the tag is a Go `int`, and a
//! jump's arguments are lowered at the param's Go type through the same
//! `lower_expr(expected)` path a call uses, so the lowering adds no `Coerce`
//! node (`xtask coerce-floor` does not move).
//!
//! The gate is the self-call gate, per member: simple params (no destructure
//! to re-run per iteration), every member reference a saturated tail call,
//! and one Go result type for all members. A group that fails it keeps the
//! old lowering (each member a closure with its depth twin).

use super::*;
use ty::numeric::NumericBinder;

impl Ctx<'_> {
    /// The statements of a mutually tail-calling `let` group (`group` indexes
    /// `defs`), or `None` when the group does not qualify. The members are
    /// registered (`register_local_function`) before this runs.
    pub(super) fn lower_tail_group(
        &mut self,
        defs: &[hir::LocalDef],
        group: &[usize],
    ) -> Option<Vec<GoStmt>> {
        let members: Vec<(LocalId, String, &hir::LocalDef)> = group
            .iter()
            .map(|&i| {
                let (name, lid) = defs[i].binders[0].clone();
                (lid, name.as_str().to_string(), &defs[i])
            })
            .collect();
        // Simple params only.
        let simple = members.iter().all(|(_, _, d)| {
            d.params.iter().all(|p| {
                matches!(
                    self.body.pats[*p],
                    Pattern::Var(_) | Pattern::Anything | Pattern::Unit
                )
            })
        });
        if !simple {
            return None;
        }
        // Every reference to a member, in every member's body, is a
        // saturated tail call.
        let mut tail = 0;
        for (_, _, d) in &members {
            for (m, _, md) in &members {
                let target = TcoTarget::Local(*m);
                if self.count_nontail_self(d.body, target, md.params.len(), true) > 0 {
                    return None;
                }
                tail += self.count_tail_self(d.body, target, md.params.len(), true);
            }
        }
        if tail == 0 {
            return None;
        }

        // Each member's evidence, params and result type.
        struct Member {
            lid: LocalId,
            gname: String,
            body: ExprId,
            hidden: Vec<GoParam>,
            params: Vec<GoParam>,
            ret: GoTy,
        }
        let mut shaped: Vec<Member> = Vec::with_capacity(members.len());
        for (lid, name, d) in &members {
            let (rows, row_result) = self.local_fn_row_poly(&d.params, d.body);
            let mut params = Vec::with_capacity(d.params.len());
            for (i, p) in d.params.iter().enumerate() {
                let (pname, mut pty, binds) = self.bind_param(*p, None, None);
                if !binds.is_empty() {
                    return None;
                }
                if rows.get(i).copied().unwrap_or(false) {
                    pty = GoTy::Any;
                    if let Pattern::Var(id) = &self.body.pats[*p] {
                        self.local_tys.insert(*id, GoTy::Any);
                    }
                }
                params.push(GoParam {
                    name: pname,
                    ty: pty,
                });
            }
            let ret = if row_result {
                GoTy::Any
            } else {
                self.expr_ty(d.body)
            };
            let count = self.numeric.local_params.get(lid).copied().unwrap_or(0);
            let hidden = self.number_params(NumericBinder::Local(*lid), count);
            let gname = self.fresh_local_named(*lid, Some(name.as_str()));
            shaped.push(Member {
                lid: *lid,
                gname,
                body: d.body,
                hidden,
                params,
                ret,
            });
        }
        let ret = shaped[0].ret.clone();
        if shaped.iter().any(|m| m.ret != ret) {
            return None;
        }
        // Two members' params must not share a Go name (a `_` is fine).
        let mut names = HashSet::new();
        for m in &shaped {
            for p in m.hidden.iter().chain(&m.params) {
                if p.name != "_" && !names.insert(p.name.clone()) {
                    return None;
                }
            }
        }

        // The dispatch closure: `func(tag int, <every member's evidence and
        // params>) R { for { if tag == 0 { body_0 } else if … { body_n } } }`.
        let tag = self.fresh_temp();
        let int = GoTy::Bare(Prim::Int);
        let mut dispatch_params = vec![GoParam {
            name: tag.clone(),
            ty: int.clone(),
        }];
        for m in &shaped {
            dispatch_params.extend(m.hidden.iter().cloned());
            dispatch_params.extend(m.params.iter().cloned());
        }
        let scope = self.numeric_scope.clone();
        for m in &shaped {
            self.numeric_scope.push(NumericBinder::Local(m.lid));
        }
        let outer = self.tco.replace(TcoCtx {
            def: TcoTarget::Local(shaped[0].lid),
            numeric: (NumericBinder::Local(shaped[0].lid), shaped[0].hidden.len()),
            arity: shaped[0].params.len(),
            params: shaped
                .iter()
                .flat_map(|m| m.params.iter().map(|p| (p.name.clone(), p.ty.clone())))
                .collect(),
            group: shaped
                .iter()
                .map(|m| TcoMember {
                    lid: m.lid,
                    numeric: (NumericBinder::Local(m.lid), m.hidden.len()),
                    params: m
                        .params
                        .iter()
                        .map(|p| (p.name.clone(), p.ty.clone()))
                        .collect(),
                })
                .collect(),
            tag: Some(tag.clone()),
        });
        let mut arms: Vec<Vec<GoStmt>> = Vec::with_capacity(shaped.len());
        for m in &shaped {
            let mut arm = Vec::new();
            self.lower_tail_stmts(m.body, &ret, &mut arm);
            arms.push(arm);
        }
        self.tco = outer;
        self.numeric_scope = scope.clone();
        let mut chain = arms.pop().unwrap_or_default();
        while let Some(arm) = arms.pop() {
            let index = arms.len() as i64;
            let cond = GoExpr::new(
                GoExprKind::Binary(
                    GoBin::Eq,
                    Box::new(GoExpr::new(GoExprKind::Ident(tag.clone()), int.clone())),
                    Box::new(GoExpr::new(GoExprKind::IntLit(index), int.clone())),
                ),
                GoTy::Bare(Prim::Bool),
            );
            chain = vec![GoStmt::If(cond, arm, chain)];
        }
        let dispatch_ty = GoTy::Func(
            dispatch_params.iter().map(|p| p.ty.clone()).collect(),
            Box::new(ret.clone()),
        );
        let dispatch = GoExpr::new(
            GoExprKind::FuncLit(dispatch_params, ret.clone(), vec![GoStmt::Loop(chain)]),
            dispatch_ty.clone(),
        );
        let bodies: Vec<ExprId> = shaped.iter().map(|m| m.body).collect();
        let dispatch = self.freeze_closure_sources(dispatch, &scope, &bodies);
        let dispatch_name = self.fresh_temp();

        let mut out = vec![GoStmt::Short(dispatch_name.clone(), dispatch)];
        // Each member enters the loop at its own tag; the other members'
        // slots start at their Go zero values (`var x T`).
        let mut entries: Vec<(String, GoExpr)> = Vec::with_capacity(shaped.len());
        for (index, m) in shaped.iter().enumerate() {
            let mut own: Vec<GoParam> = Vec::new();
            let mut stmts: Vec<GoStmt> = Vec::new();
            let mut args = vec![GoExpr::new(GoExprKind::IntLit(index as i64), int.clone())];
            for (j, other) in shaped.iter().enumerate() {
                for p in other.hidden.iter().chain(&other.params) {
                    let name = self.fresh_temp();
                    if j == index {
                        own.push(GoParam {
                            name: name.clone(),
                            ty: p.ty.clone(),
                        });
                    } else {
                        stmts.push(GoStmt::VarDecl(name.clone(), p.ty.clone()));
                    }
                    args.push(GoExpr::new(GoExprKind::Ident(name), p.ty.clone()));
                }
            }
            stmts.push(GoStmt::Return(Some(GoExpr::new(
                GoExprKind::Call(
                    Box::new(GoExpr::new(
                        GoExprKind::Ident(dispatch_name.clone()),
                        dispatch_ty.clone(),
                    )),
                    args,
                ),
                ret.clone(),
            ))));
            let ty = GoTy::Func(
                own.iter().map(|p| p.ty.clone()).collect(),
                Box::new(ret.clone()),
            );
            self.local_tys.insert(m.lid, ty.clone());
            entries.push((
                m.gname.clone(),
                GoExpr::new(GoExprKind::FuncLit(own, ret.clone(), stmts), ty),
            ));
        }
        for (gname, entry) in &entries {
            out.push(GoStmt::VarDecl(gname.clone(), entry.ty.clone()));
        }
        for (gname, entry) in entries {
            out.push(GoStmt::Assign(gname.clone(), entry));
            out.push(GoStmt::Expr(GoExpr::new(
                GoExprKind::Ident(format!("_ = {gname}")),
                GoTy::Unit,
            )));
        }
        Some(out)
    }
}
