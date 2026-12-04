//! The small-step evaluator: a CEK machine over the resolved HIR.
//!
//! Control is either "evaluate this expression in this environment" or
//! "return this value to the top frame". Every step does a bounded amount of
//! work and the continuation is an explicit stack of [`Frame`]s, so a deep
//! Sky recursion grows a `Vec`, never the Rust stack, and the step budget and
//! the stack bound are checked on every step.
//!
//! The evaluator reads the same resolved HIR the type checker and the lowerer
//! read (`hir::SkyDb::resolve`), stdlib bodies included: a stdlib function
//! written in Sky (`Maybe.withDefault`, `List.foldl`, `List.head`) runs from
//! its HIR body, and one written as `Ffi.kernel "List_map"` runs the
//! primitive of that name in `prims.rs`. A primitive that is not modelled,
//! a Float that reaches a String, an FFI reference, a Task: each stops the
//! evaluation with [`Stop::Outside`], which takes the program out of the
//! subset. It is never a guess.

use super::prims;
use base::DefId;
use hir::{Expr, ExprId, LocalId, PatId, Pattern, Res, ResolveResult, SkyDb, SourceDb};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;

/// The step budget of one evaluation. A program past it is outside the
/// subset (the oracle has no answer), never a pass.
pub const STEP_LIMIT: u64 = 4_000_000;
/// The continuation-stack bound. The compiled Go has a recursion limit the
/// oracle does not model; a program this deep is outside the subset.
pub const STACK_LIMIT: usize = 200_000;

/// A classified failure of well-typed code (AGENTS.md, the carve-out).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    NumericOverflow,
    DivisionByZero,
}

impl Failure {
    pub fn label(self) -> &'static str {
        match self {
            Failure::NumericOverflow => "NumericOverflow",
            Failure::DivisionByZero => "DivisionByZero",
        }
    }
}

/// Why an evaluation stopped before a value.
#[derive(Clone, Debug, PartialEq)]
pub enum Stop {
    /// A classified failure, with what raised it.
    Fail(Failure, String),
    /// The program left the modelled subset: the reason names what.
    Outside(String),
}

pub fn outside<T>(why: impl Into<String>) -> Result<T, Stop> {
    Err(Stop::Outside(why.into()))
}

pub fn fail<T>(f: Failure, what: impl Into<String>) -> Result<T, Stop> {
    Err(Stop::Fail(f, what.into()))
}

/// A body: a top-level def and its body as the passes after type inference
/// read it (`ty::TyDb::elaborated_body_of`, docs/design/let-bind-lines.md
/// §5): a bind line's placeholder is replaced by the `andThen` the checker
/// chose, so the oracle runs the same call the compiled program runs.
#[derive(Clone)]
pub struct Code {
    pub body: Arc<ty::ElaboratedBody>,
    pub def: DefId,
}

impl Code {
    pub fn body(&self) -> &hir::Body {
        &self.body
    }
    fn expr(&self, e: ExprId) -> &Expr {
        &self.body().exprs[e]
    }
    fn pat(&self, p: PatId) -> &Pattern {
        &self.body().pats[p]
    }
}

/// A constructor value. `def` is `None` for one a primitive built
/// (`Just` from `List.head`): those match by name.
pub struct CtorVal {
    pub name: Rc<str>,
    pub def: Option<DefId>,
    pub args: Vec<Value>,
}

pub enum Fun {
    Closure {
        code: Code,
        params: Vec<PatId>,
        body: ExprId,
        env: Env,
    },
    Prim(&'static prims::Prim),
    CtorFn {
        name: Rc<str>,
        def: DefId,
        arity: usize,
    },
    Accessor(Rc<str>),
    Partial {
        f: Value,
        held: Vec<Value>,
    },
    /// `\x -> then (first x)`.
    Compose {
        first: Value,
        then: Value,
    },
}

#[derive(Clone)]
pub enum Value {
    Int(i64),
    Float(f64),
    Str(Rc<str>),
    Chr(char),
    Bool(bool),
    Unit,
    List(Rc<Vec<Value>>),
    Tuple(Rc<Vec<Value>>),
    Record(Rc<BTreeMap<String, Value>>),
    Ctor(Rc<CtorVal>),
    Fun(Rc<Fun>),
}

impl Value {
    pub fn str(s: &str) -> Value {
        Value::Str(Rc::from(s))
    }
    pub fn list(v: Vec<Value>) -> Value {
        Value::List(Rc::new(v))
    }
    pub fn ctor(name: &str, args: Vec<Value>) -> Value {
        Value::Ctor(Rc::new(CtorVal {
            name: Rc::from(name),
            def: None,
            args,
        }))
    }
    pub fn kind(&self) -> &'static str {
        match self {
            Value::Int(_) => "Int",
            Value::Float(_) => "Float",
            Value::Str(_) => "String",
            Value::Chr(_) => "Char",
            Value::Bool(_) => "Bool",
            Value::Unit => "Unit",
            Value::List(_) => "List",
            Value::Tuple(_) => "Tuple",
            Value::Record(_) => "Record",
            Value::Ctor(_) => "Ctor",
            Value::Fun(_) => "Function",
        }
    }
}

// ── Environment ─────────────────────────────────────────────────────────────

pub type Env = Option<Rc<EnvNode>>;

pub struct EnvNode {
    id: LocalId,
    slot: Slot,
    next: Env,
}

#[derive(Clone)]
enum Slot {
    Val(Value),
    Let(Rc<LetCell>),
}

/// One `let` definition. Every binder of the `let` sees every definition
/// (local functions may call each other in any order); value definitions
/// are forced in source order before the body (Sky is strict), and a
/// definition read before its turn is forced then.
struct LetCell {
    code: Code,
    let_expr: ExprId,
    index: usize,
    env: RefCell<Env>,
    state: RefCell<LetState>,
}

enum LetState {
    Pending,
    Evaluating,
    Done(Vec<(LocalId, Value)>),
}

fn push(env: &Env, id: LocalId, slot: Slot) -> Env {
    Some(Rc::new(EnvNode {
        id,
        slot,
        next: env.clone(),
    }))
}

fn lookup(env: &Env, id: LocalId) -> Option<Slot> {
    let mut cur = env;
    while let Some(n) = cur {
        if n.id == id {
            return Some(n.slot.clone());
        }
        cur = &n.next;
    }
    None
}

/// Every variable a pattern binds.
fn pattern_ids(code: &Code, p: PatId, out: &mut Vec<LocalId>) {
    match code.pat(p) {
        Pattern::Var(id) => out.push(*id),
        Pattern::Record(fs) => out.extend(fs.iter().map(|(_, id)| *id)),
        Pattern::Alias(inner, id) => {
            out.push(*id);
            pattern_ids(code, *inner, out);
        }
        Pattern::Tuple(ps) | Pattern::List(ps) | Pattern::Ctor { args: ps, .. } => {
            for q in ps {
                pattern_ids(code, *q, out);
            }
        }
        Pattern::Cons(h, t) => {
            pattern_ids(code, *h, out);
            pattern_ids(code, *t, out);
        }
        _ => {}
    }
}

// ── Frames ──────────────────────────────────────────────────────────────────

enum SeqKind {
    List,
    Tuple,
    Record(Vec<String>),
    /// Item 0 is the base record.
    Update(Vec<String>),
    /// Item 0 is the callee.
    Call,
    /// A binary operator's two operands, then the primitive.
    Binop(&'static prims::Prim),
    /// `x |> f` (operands `[x, f]`).
    PipeR,
    /// `f <| x` (operands `[f, x]`).
    PipeL,
    /// `f >> g` / `g << f` (operands `[f, g]`, `f` runs first).
    Compose,
}

enum Frame {
    Seq {
        code: Code,
        env: Env,
        items: Vec<ExprId>,
        done: Vec<Value>,
        kind: SeqKind,
    },
    If {
        code: Code,
        env: Env,
        arms: Vec<(ExprId, ExprId)>,
        idx: usize,
        els: ExprId,
    },
    Case {
        code: Code,
        env: Env,
        branches: Vec<(PatId, ExprId)>,
    },
    Access(Rc<str>),
    Negate,
    ShortCircuit {
        code: Code,
        env: Env,
        rhs: ExprId,
        is_and: bool,
    },
    LetForce {
        code: Code,
        env: Env,
        cells: Vec<Rc<LetCell>>,
        idx: usize,
        body: ExprId,
    },
    LetFill {
        cell: Rc<LetCell>,
        want: Option<LocalId>,
    },
    GlobalFill(DefId),
    /// The returned value is a function: apply it to these.
    ApplyArgs(Vec<Value>),
    /// The returned value is an argument: apply this function to it.
    ApplyTo(Value),
    Hof(prims::Hof),
}

pub enum Ctl {
    Eval(Code, Env, ExprId),
    Ret(Value),
}

enum Global {
    Evaluating,
    Done(Value),
}

/// One evaluation over one database.
pub struct Machine<'a> {
    db: &'a SourceDb,
    stack: Vec<Frame>,
    globals: HashMap<DefId, Global>,
    resolved: HashMap<base::ModuleId, Arc<ResolveResult>>,
    /// Each def's elaborated body, built once (the eager database rebuilds
    /// the check world for a body with a bind line on every call).
    elaborated: HashMap<DefId, Arc<ty::ElaboratedBody>>,
    pub steps: u64,
    pub max_depth: usize,
}

impl<'a> Machine<'a> {
    pub fn new(db: &'a SourceDb) -> Machine<'a> {
        Machine {
            db,
            stack: Vec::new(),
            globals: HashMap::new(),
            resolved: HashMap::new(),
            elaborated: HashMap::new(),
            steps: 0,
            max_depth: 0,
        }
    }

    /// The value of the top-level `name` of module `module`.
    pub fn eval_top(&mut self, module: &str, name: &str) -> Result<Value, Stop> {
        let Some(mid) = self.db.module_by_name(module) else {
            return outside(format!("no module {module}"));
        };
        let rr = self.resolve(mid);
        let Some(td) = rr.top_defs.iter().find(|t| t.name.as_str() == name) else {
            return outside(format!("{module} has no top-level {name}"));
        };
        let def = td.def;
        self.run(Ctl::Ret(Value::Unit), Some(def))
    }

    fn resolve(&mut self, m: base::ModuleId) -> Arc<ResolveResult> {
        if let Some(r) = self.resolved.get(&m) {
            return r.clone();
        }
        let r = self.db.resolve(m);
        self.resolved.insert(m, r.clone());
        r
    }

    /// The top-level `func` of the stdlib module `Sky.Core.<module>`.
    fn stdlib_def(&mut self, module: &str, func: &str) -> Option<DefId> {
        let mid = self.db.module_by_name(&format!("Sky.Core.{module}"))?;
        let rr = self.resolve(mid);
        rr.top_defs
            .iter()
            .find(|t| t.name.as_str() == func)
            .map(|t| t.def)
    }

    fn code_of(&mut self, def: DefId) -> Result<Code, Stop> {
        let Some(loc) = self.db.def_loc(def) else {
            return outside("a reference to an unknown definition");
        };
        if let Some(body) = self.elaborated.get(&def) {
            return Ok(Code {
                body: body.clone(),
                def,
            });
        }
        let Some(body) = ty::TyDb::elaborated_body_of(self.db, loc.module, def) else {
            return outside(format!(
                "{}.{} has no body",
                self.db.module_name(loc.module),
                loc.name.as_str()
            ));
        };
        let body = Arc::new(body);
        self.elaborated.insert(def, body.clone());
        Ok(Code { body, def })
    }

    fn run(&mut self, start: Ctl, global: Option<DefId>) -> Result<Value, Stop> {
        let mut ctl = match global {
            Some(d) => self.global(d)?,
            None => start,
        };
        loop {
            self.steps += 1;
            if self.steps > STEP_LIMIT {
                return outside(format!("more than {STEP_LIMIT} evaluation steps"));
            }
            if self.stack.len() > self.max_depth {
                self.max_depth = self.stack.len();
                if self.max_depth > STACK_LIMIT {
                    return outside(format!(
                        "a continuation deeper than {STACK_LIMIT} frames (the Go recursion \
                         limit is not modelled)"
                    ));
                }
            }
            ctl = match ctl {
                Ctl::Eval(code, env, e) => self.eval(code, env, e)?,
                Ctl::Ret(v) => match self.stack.pop() {
                    None => return Ok(v),
                    Some(f) => self.ret(f, v)?,
                },
            };
        }
    }

    fn global(&mut self, def: DefId) -> Result<Ctl, Stop> {
        match self.globals.get(&def) {
            Some(Global::Done(v)) => return Ok(Ctl::Ret(v.clone())),
            Some(Global::Evaluating) => {
                return outside("a top-level value defined in terms of itself")
            }
            None => {}
        }
        let code = self.code_of(def)?;
        let body = code.body();
        let Some(root) = body.root else {
            return outside("a definition with no body");
        };
        if !body.params.is_empty() {
            let v = Value::Fun(Rc::new(Fun::Closure {
                params: body.params.clone(),
                body: root,
                env: None,
                code: code.clone(),
            }));
            self.globals.insert(def, Global::Done(v.clone()));
            return Ok(Ctl::Ret(v));
        }
        self.globals.insert(def, Global::Evaluating);
        self.stack.push(Frame::GlobalFill(def));
        Ok(Ctl::Eval(code, None, root))
    }

    fn eval(&mut self, code: Code, env: Env, e: ExprId) -> Result<Ctl, Stop> {
        let expr = code.expr(e).clone();
        Ok(match expr {
            Expr::Int(n) => Ctl::Ret(Value::Int(n)),
            Expr::Float(f) => Ctl::Ret(Value::Float(f)),
            Expr::Str(s) => Ctl::Ret(Value::str(&s)),
            Expr::Chr(s) => {
                let mut cs = s.chars();
                match (cs.next(), cs.next()) {
                    (Some(c), None) => Ctl::Ret(Value::Chr(c)),
                    _ => return outside(format!("a Char literal written `{s}`")),
                }
            }
            Expr::Bool(b) => Ctl::Ret(Value::Bool(b)),
            Expr::Unit => Ctl::Ret(Value::Unit),
            Expr::List(items) => self.seq(code, env, items, SeqKind::List)?,
            Expr::Tuple(items) => self.seq(code, env, items, SeqKind::Tuple)?,
            Expr::Record(fields) => {
                let names = fields.iter().map(|(n, _)| n.as_str().to_string()).collect();
                let items = fields.iter().map(|(_, e)| *e).collect();
                self.seq(code, env, items, SeqKind::Record(names))?
            }
            Expr::Update { base, fields } => {
                let names = fields.iter().map(|(n, _)| n.as_str().to_string()).collect();
                let mut items = vec![base];
                items.extend(fields.iter().map(|(_, e)| *e));
                self.seq(code, env, items, SeqKind::Update(names))?
            }
            Expr::Var(res) => self.var(&env, res)?,
            Expr::Negate(x) => {
                self.stack.push(Frame::Negate);
                Ctl::Eval(code, env, x)
            }
            Expr::Lambda { params, body } => Ctl::Ret(Value::Fun(Rc::new(Fun::Closure {
                code,
                params,
                body,
                env,
            }))),
            Expr::Call(f, args) => {
                // `name = Ffi.kernel "List_map"`: the stdlib's kernel alias.
                if let Expr::Var(Res::Kernel { module, func }) = code.expr(f) {
                    if module.as_str() == "Ffi" {
                        if func.as_str() == "kernel" && args.len() == 1 {
                            if let Expr::Str(key) = code.expr(args[0]) {
                                return match prims::lookup(key) {
                                    Some(p) => Ok(Ctl::Ret(Value::Fun(Rc::new(Fun::Prim(p))))),
                                    None => outside(format!("kernel {key} is not modelled")),
                                };
                            }
                        }
                        return outside(format!("Ffi.{}", func.as_str()));
                    }
                }
                let mut items = vec![f];
                items.extend(args);
                self.seq(code, env, items, SeqKind::Call)?
            }
            Expr::Binop { op, res, lhs, rhs } => {
                let Res::Kernel { module, func } = &res else {
                    return outside(format!(
                        "operator {} does not resolve to a kernel",
                        op.as_str()
                    ));
                };
                let key = format!("{}_{}", module.as_str(), func.as_str());
                match key.as_str() {
                    "Basics_and" | "Basics_or" => {
                        self.stack.push(Frame::ShortCircuit {
                            code: code.clone(),
                            env: env.clone(),
                            rhs,
                            is_and: key == "Basics_and",
                        });
                        Ctl::Eval(code, env, lhs)
                    }
                    "Basics_apR" => self.seq(code, env, vec![lhs, rhs], SeqKind::PipeR)?,
                    "Basics_apL" => self.seq(code, env, vec![lhs, rhs], SeqKind::PipeL)?,
                    // `f >> g` runs f first; `g << f` runs f first.
                    "Basics_composeL" => self.seq(code, env, vec![lhs, rhs], SeqKind::Compose)?,
                    "Basics_composeR" => self.seq(code, env, vec![rhs, lhs], SeqKind::Compose)?,
                    _ => match prims::lookup(&key) {
                        Some(p) => self.seq(code, env, vec![lhs, rhs], SeqKind::Binop(p))?,
                        None => {
                            return outside(format!(
                                "operator {} ({key}) is not modelled",
                                op.as_str()
                            ))
                        }
                    },
                }
            }
            Expr::If { arms, els } => {
                let first = arms[0].0;
                self.stack.push(Frame::If {
                    code: code.clone(),
                    env: env.clone(),
                    arms,
                    idx: 0,
                    els,
                });
                Ctl::Eval(code, env, first)
            }
            Expr::Let { defs, body } => {
                let cells: Vec<Rc<LetCell>> = (0..defs.len())
                    .map(|index| {
                        Rc::new(LetCell {
                            code: code.clone(),
                            let_expr: e,
                            index,
                            env: RefCell::new(None),
                            state: RefCell::new(LetState::Pending),
                        })
                    })
                    .collect();
                let mut env2 = env;
                for (d, cell) in defs.iter().zip(&cells) {
                    // A destructure's binders are its pattern's variables
                    // (`binders` is empty for one: resolve.rs reuses the ids
                    // it bound in the pre-pass).
                    let mut ids: Vec<LocalId> = d.binders.iter().map(|(_, id)| *id).collect();
                    if let Some(p) = d.pat {
                        pattern_ids(&code, p, &mut ids);
                    }
                    for id in ids {
                        env2 = push(&env2, id, Slot::Let(cell.clone()));
                    }
                }
                for cell in &cells {
                    *cell.env.borrow_mut() = env2.clone();
                }
                self.let_force(code, env2, cells, 0, body)?
            }
            Expr::Case { subject, branches } => {
                self.stack.push(Frame::Case {
                    code: code.clone(),
                    env: env.clone(),
                    branches: branches.iter().map(|b| (b.pat, b.body)).collect(),
                });
                Ctl::Eval(code, env, subject)
            }
            Expr::Accessor(n) => Ctl::Ret(Value::Fun(Rc::new(Fun::Accessor(Rc::from(n.as_str()))))),
            Expr::Access(x, n) => {
                self.stack.push(Frame::Access(Rc::from(n.as_str())));
                Ctl::Eval(code, env, x)
            }
            Expr::Error => return outside("an expression the resolver could not represent"),
        })
    }

    fn seq(
        &mut self,
        code: Code,
        env: Env,
        items: Vec<ExprId>,
        kind: SeqKind,
    ) -> Result<Ctl, Stop> {
        if items.is_empty() {
            return self.finish(kind, Vec::new());
        }
        let first = items[0];
        self.stack.push(Frame::Seq {
            code: code.clone(),
            env: env.clone(),
            items,
            done: Vec::new(),
            kind,
        });
        Ok(Ctl::Eval(code, env, first))
    }

    fn finish(&mut self, kind: SeqKind, mut vs: Vec<Value>) -> Result<Ctl, Stop> {
        Ok(match kind {
            SeqKind::List => Ctl::Ret(Value::list(vs)),
            SeqKind::Tuple => Ctl::Ret(Value::Tuple(Rc::new(vs))),
            SeqKind::Record(names) => {
                Ctl::Ret(Value::Record(Rc::new(names.into_iter().zip(vs).collect())))
            }
            SeqKind::Update(names) => {
                let base = vs.remove(0);
                let Value::Record(r) = base else {
                    return outside(format!("a record update of a {}", base.kind()));
                };
                let mut r = (*r).clone();
                for (n, v) in names.into_iter().zip(vs) {
                    r.insert(n, v);
                }
                Ctl::Ret(Value::Record(Rc::new(r)))
            }
            SeqKind::Call => {
                let f = vs.remove(0);
                self.apply(f, vs)?
            }
            SeqKind::Binop(p) => self.apply(Value::Fun(Rc::new(Fun::Prim(p))), vs)?,
            SeqKind::PipeR => {
                let f = vs.pop().expect("two operands");
                self.apply(f, vs)?
            }
            SeqKind::PipeL => {
                let f = vs.remove(0);
                self.apply(f, vs)?
            }
            SeqKind::Compose => {
                let then = vs.pop().expect("two operands");
                let first = vs.pop().expect("two operands");
                Ctl::Ret(Value::Fun(Rc::new(Fun::Compose { first, then })))
            }
        })
    }

    fn var(&mut self, env: &Env, res: Res) -> Result<Ctl, Stop> {
        match res {
            Res::Local(id) => match lookup(env, id) {
                Some(Slot::Val(v)) => Ok(Ctl::Ret(v)),
                Some(Slot::Let(cell)) => self.force(cell, Some(id)),
                None => outside("a local with no binding"),
            },
            Res::Def(def) => self.global(def),
            Res::Kernel { module, func } => {
                let key = format!("{}_{}", module.as_str(), func.as_str());
                if let Some(p) = prims::lookup(&key) {
                    return Ok(Ctl::Ret(Value::Fun(Rc::new(Fun::Prim(p)))));
                }
                // A Prelude-qualified name (`List.foldl`, `Maybe.map`) whose
                // stdlib definition is Sky source runs from that body.
                if let Some(def) = self.stdlib_def(module.as_str(), func.as_str()) {
                    return self.global(def);
                }
                outside(format!("kernel {key} is not modelled"))
            }
            Res::Ctor(c) => {
                let name = self
                    .db
                    .def_loc(c.def)
                    .map(|l| l.name.as_str().to_string())
                    .unwrap_or_default();
                if c.arity == 0 {
                    Ok(Ctl::Ret(match name.as_str() {
                        "True" => Value::Bool(true),
                        "False" => Value::Bool(false),
                        _ => Value::Ctor(Rc::new(CtorVal {
                            name: Rc::from(name.as_str()),
                            def: Some(c.def),
                            args: Vec::new(),
                        })),
                    }))
                } else {
                    Ok(Ctl::Ret(Value::Fun(Rc::new(Fun::CtorFn {
                        name: Rc::from(name.as_str()),
                        def: c.def,
                        arity: c.arity as usize,
                    }))))
                }
            }
            Res::Foreign { package, name } => {
                outside(format!("Go FFI {}.{}", package.as_str(), name.as_str()))
            }
            // `p <- e` in a let block. The oracle reads the elaborated body
            // (`Code`), where the checker's chosen `andThen` replaces every
            // placeholder, so one left here is a body the checker did not
            // elaborate: outside the subset, never a guess.
            Res::BindAndThen => outside("a bind line the checker did not elaborate"),
            Res::Error => outside("an unresolved name"),
        }
    }

    // ── let ─────────────────────────────────────────────────────────────────

    fn let_def(cell: &LetCell) -> hir::LocalDef {
        match cell.code.expr(cell.let_expr) {
            Expr::Let { defs, .. } => defs[cell.index].clone(),
            _ => unreachable!("a LetCell names a let"),
        }
    }

    fn let_force(
        &mut self,
        code: Code,
        env: Env,
        cells: Vec<Rc<LetCell>>,
        mut idx: usize,
        body: ExprId,
    ) -> Result<Ctl, Stop> {
        while idx < cells.len() {
            let cell = cells[idx].clone();
            idx += 1;
            let pending = matches!(*cell.state.borrow(), LetState::Pending);
            if !pending {
                continue;
            }
            if !Self::let_def(&cell).params.is_empty() {
                // A local function: its closure, no evaluation.
                self.force(cell, None)?;
                continue;
            }
            self.stack.push(Frame::LetForce {
                code,
                env,
                cells,
                idx,
                body,
            });
            return self.force(cell, None);
        }
        Ok(Ctl::Eval(code, env, body))
    }

    fn force(&mut self, cell: Rc<LetCell>, want: Option<LocalId>) -> Result<Ctl, Stop> {
        let pick = |binds: &[(LocalId, Value)]| -> Value {
            match want {
                Some(id) => binds
                    .iter()
                    .find(|(b, _)| *b == id)
                    .map(|(_, v)| v.clone())
                    .unwrap_or(Value::Unit),
                None => Value::Unit,
            }
        };
        match &*cell.state.borrow() {
            LetState::Done(binds) => return Ok(Ctl::Ret(pick(binds))),
            LetState::Evaluating => return outside("a let value defined in terms of itself"),
            LetState::Pending => {}
        }
        let def = Self::let_def(&cell);
        let env = cell.env.borrow().clone();
        if !def.params.is_empty() {
            let f = Value::Fun(Rc::new(Fun::Closure {
                code: cell.code.clone(),
                params: def.params.clone(),
                body: def.body,
                env,
            }));
            let binds: Vec<(LocalId, Value)> =
                def.binders.iter().map(|(_, id)| (*id, f.clone())).collect();
            let out = pick(&binds);
            *cell.state.borrow_mut() = LetState::Done(binds);
            return Ok(Ctl::Ret(out));
        }
        *cell.state.borrow_mut() = LetState::Evaluating;
        let code = cell.code.clone();
        self.stack.push(Frame::LetFill { cell, want });
        Ok(Ctl::Eval(code, env, def.body))
    }

    // ── returns ─────────────────────────────────────────────────────────────

    fn ret(&mut self, frame: Frame, v: Value) -> Result<Ctl, Stop> {
        match frame {
            Frame::Seq {
                code,
                env,
                items,
                mut done,
                kind,
            } => {
                done.push(v);
                if done.len() == items.len() {
                    return self.finish(kind, done);
                }
                let next = items[done.len()];
                self.stack.push(Frame::Seq {
                    code: code.clone(),
                    env: env.clone(),
                    items,
                    done,
                    kind,
                });
                Ok(Ctl::Eval(code, env, next))
            }
            Frame::If {
                code,
                env,
                arms,
                idx,
                els,
            } => {
                let Value::Bool(b) = v else {
                    return outside(format!("an if condition of type {}", v.kind()));
                };
                if b {
                    return Ok(Ctl::Eval(code, env, arms[idx].1));
                }
                if idx + 1 < arms.len() {
                    let c = arms[idx + 1].0;
                    self.stack.push(Frame::If {
                        code: code.clone(),
                        env: env.clone(),
                        arms,
                        idx: idx + 1,
                        els,
                    });
                    return Ok(Ctl::Eval(code, env, c));
                }
                Ok(Ctl::Eval(code, env, els))
            }
            Frame::Case {
                code,
                env,
                branches,
            } => {
                for (p, body) in branches {
                    let mut env2 = env.clone();
                    if self.matches(&code, p, &v, &mut env2)? {
                        return Ok(Ctl::Eval(code, env2, body));
                    }
                }
                outside("a case with no matching branch")
            }
            Frame::Access(n) => match &v {
                Value::Record(r) => match r.get(&*n) {
                    Some(x) => Ok(Ctl::Ret(x.clone())),
                    None => outside(format!("a record with no field {n}")),
                },
                _ => outside(format!("field access .{n} on a {}", v.kind())),
            },
            Frame::Negate => match v {
                Value::Int(n) => match n.checked_neg() {
                    Some(m) => Ok(Ctl::Ret(Value::Int(m))),
                    None => fail(Failure::NumericOverflow, format!("negate {n}")),
                },
                Value::Float(f) => Ok(Ctl::Ret(Value::Float(-f))),
                _ => outside(format!("negate a {}", v.kind())),
            },
            Frame::ShortCircuit {
                code,
                env,
                rhs,
                is_and,
            } => {
                let Value::Bool(b) = v else {
                    return outside("&& / || on a non-Bool");
                };
                if b == is_and {
                    Ok(Ctl::Eval(code, env, rhs))
                } else {
                    Ok(Ctl::Ret(Value::Bool(b)))
                }
            }
            Frame::LetForce {
                code,
                env,
                cells,
                idx,
                body,
            } => self.let_force(code, env, cells, idx, body),
            Frame::LetFill { cell, want } => {
                let def = Self::let_def(&cell);
                let binds: Vec<(LocalId, Value)> = match def.pat {
                    Some(p) => {
                        let mut env2: Env = None;
                        if !self.matches(&cell.code, p, &v, &mut env2)? {
                            return outside("a let destructure that does not match");
                        }
                        let mut out = Vec::new();
                        let mut cur = &env2;
                        while let Some(n) = cur {
                            if let Slot::Val(x) = &n.slot {
                                out.push((n.id, x.clone()));
                            }
                            cur = &n.next;
                        }
                        out
                    }
                    None => def.binders.iter().map(|(_, id)| (*id, v.clone())).collect(),
                };
                let out = match want {
                    Some(id) => binds
                        .iter()
                        .find(|(b, _)| *b == id)
                        .map(|(_, x)| x.clone())
                        .unwrap_or(Value::Unit),
                    None => Value::Unit,
                };
                *cell.state.borrow_mut() = LetState::Done(binds);
                Ok(Ctl::Ret(out))
            }
            Frame::GlobalFill(def) => {
                self.globals.insert(def, Global::Done(v.clone()));
                Ok(Ctl::Ret(v))
            }
            Frame::ApplyArgs(args) => self.apply(v, args),
            Frame::ApplyTo(f) => self.apply(f, vec![v]),
            Frame::Hof(h) => prims::hof_step(self, h, v),
        }
    }

    // ── application ─────────────────────────────────────────────────────────

    pub fn apply(&mut self, f: Value, mut args: Vec<Value>) -> Result<Ctl, Stop> {
        let Value::Fun(fun) = &f else {
            return outside(format!("a call of a {}", f.kind()));
        };
        let arity = match &**fun {
            Fun::Closure { params, .. } => params.len(),
            Fun::Prim(p) => p.arity,
            Fun::CtorFn { arity, .. } => *arity,
            Fun::Accessor(_) | Fun::Compose { .. } => 1,
            Fun::Partial { f: inner, held } => {
                let mut all = held.clone();
                all.append(&mut args);
                return self.apply(inner.clone(), all);
            }
        };
        if args.len() < arity {
            return Ok(Ctl::Ret(Value::Fun(Rc::new(Fun::Partial {
                f: f.clone(),
                held: args,
            }))));
        }
        let rest = args.split_off(arity);
        if !rest.is_empty() {
            self.stack.push(Frame::ApplyArgs(rest));
        }
        match &**fun {
            Fun::Closure {
                code,
                params,
                body,
                env,
            } => {
                let mut env2 = env.clone();
                for (p, a) in params.iter().zip(&args) {
                    if !self.matches(code, *p, a, &mut env2)? {
                        return outside("a parameter pattern that does not match");
                    }
                }
                Ok(Ctl::Eval(code.clone(), env2, *body))
            }
            Fun::Prim(p) => (p.run)(self, args),
            Fun::CtorFn { name, def, .. } => Ok(Ctl::Ret(Value::Ctor(Rc::new(CtorVal {
                name: name.clone(),
                def: Some(*def),
                args,
            })))),
            Fun::Accessor(n) => match &args[0] {
                Value::Record(r) => match r.get(&**n) {
                    Some(x) => Ok(Ctl::Ret(x.clone())),
                    None => outside(format!("a record with no field {n}")),
                },
                other => outside(format!(".{n} on a {}", other.kind())),
            },
            Fun::Compose { first, then } => {
                self.stack.push(Frame::ApplyTo(then.clone()));
                self.apply(first.clone(), args)
            }
            Fun::Partial { .. } => unreachable!("handled above"),
        }
    }

    /// Push a higher-order primitive's state, then apply `f` to `args`; the
    /// result comes back to [`prims::hof_step`].
    pub fn call_then(&mut self, h: prims::Hof, f: Value, args: Vec<Value>) -> Result<Ctl, Stop> {
        self.stack.push(Frame::Hof(h));
        self.apply(f, args)
    }

    // ── patterns ────────────────────────────────────────────────────────────

    fn matches(&mut self, code: &Code, p: PatId, v: &Value, env: &mut Env) -> Result<bool, Stop> {
        let pat = code.pat(p).clone();
        Ok(match pat {
            Pattern::Anything => true,
            Pattern::Var(id) => {
                *env = push(env, id, Slot::Val(v.clone()));
                true
            }
            Pattern::Unit => true,
            Pattern::Bool(b) => matches!(v, Value::Bool(x) if *x == b),
            Pattern::Chr(s) => {
                let mut cs = s.chars();
                let (Some(c), None) = (cs.next(), cs.next()) else {
                    return outside(format!("a Char pattern written `{s}`"));
                };
                matches!(v, Value::Chr(x) if *x == c)
            }
            Pattern::Str(s) => matches!(v, Value::Str(x) if **x == *s),
            Pattern::Int(n) => matches!(v, Value::Int(x) if *x == n),
            Pattern::Float(f) => matches!(v, Value::Float(x) if *x == f),
            Pattern::Record(fields) => {
                let Value::Record(r) = v else {
                    return outside("a record pattern on a non-record");
                };
                for (n, id) in fields {
                    let Some(x) = r.get(n.as_str()) else {
                        return outside(format!(
                            "a record pattern field {} the value lacks",
                            n.as_str()
                        ));
                    };
                    *env = push(env, id, Slot::Val(x.clone()));
                }
                true
            }
            Pattern::Alias(inner, id) => {
                if self.matches(code, inner, v, env)? {
                    *env = push(env, id, Slot::Val(v.clone()));
                    true
                } else {
                    false
                }
            }
            Pattern::Tuple(ps) => {
                let Value::Tuple(xs) = v else {
                    return outside("a tuple pattern on a non-tuple");
                };
                if xs.len() != ps.len() {
                    return outside("a tuple pattern of another size");
                }
                for (p, x) in ps.iter().zip(xs.iter()) {
                    if !self.matches(code, *p, x, env)? {
                        return Ok(false);
                    }
                }
                true
            }
            Pattern::List(ps) => {
                let Value::List(xs) = v else {
                    return outside("a list pattern on a non-list");
                };
                if xs.len() != ps.len() {
                    return Ok(false);
                }
                for (p, x) in ps.iter().zip(xs.iter()) {
                    if !self.matches(code, *p, x, env)? {
                        return Ok(false);
                    }
                }
                true
            }
            Pattern::Cons(h, t) => {
                let Value::List(xs) = v else {
                    return outside("a cons pattern on a non-list");
                };
                if xs.is_empty() {
                    return Ok(false);
                }
                let tail = Value::list(xs[1..].to_vec());
                self.matches(code, h, &xs[0], env)? && self.matches(code, t, &tail, env)?
            }
            Pattern::Ctor { ctor, name, args } => {
                if ctor.is_none() {
                    return outside(format!(
                        "a constructor pattern {} that did not resolve",
                        name.as_str()
                    ));
                }
                match (name.as_str(), v) {
                    ("True", Value::Bool(b)) => return Ok(*b),
                    ("False", Value::Bool(b)) => return Ok(!*b),
                    _ => {}
                }
                let Value::Ctor(c) = v else {
                    return outside(format!(
                        "constructor pattern {} on a {}",
                        name.as_str(),
                        v.kind()
                    ));
                };
                let def = ctor.map(|c| c.def);
                let same = match (c.def, def) {
                    (Some(a), Some(b)) => a == b,
                    _ => *c.name == *name.as_str(),
                };
                if !same {
                    return Ok(false);
                }
                if c.args.len() != args.len() {
                    return outside(format!("constructor {} with another arity", name.as_str()));
                }
                for (p, x) in args.iter().zip(c.args.iter()) {
                    if !self.matches(code, *p, x, env)? {
                        return Ok(false);
                    }
                }
                true
            }
            Pattern::Error => return outside("a pattern the resolver could not represent"),
        })
    }
}
