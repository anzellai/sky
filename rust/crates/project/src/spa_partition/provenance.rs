//! v0.33.0 P0 of the server-arm trust redesign: a first provenance pass.
//!
//! The trust report classifies every value a server arm reads into an input
//! class (`spa_trust::InputClass`). The classes need two facts the partition
//! did not keep:
//!
//! * per `update` arm, what each written model field is built from
//!   ([`ArmWrites`]): a literal, a Msg argument, another model field, a
//!   rearrangement of those (cons, append, filter, sort, take, drop, a
//!   constructor wrap), a computation, or a shape the pass cannot read;
//! * per Msg constructor, where the client builds it ([`Provenance::sites`]):
//!   each argument of each construction site in `view` and `subscriptions`
//!   (through helpers and `List.map`), and the constructors an event handler
//!   receives (`onInput SetName`, `\s -> SetName s`, a topic push, a tick).
//!
//! The pass reads the typed HIR only. It changes no split output: the trust
//! report is its only consumer. Every shape it cannot read becomes an opaque
//! value with the reason, which the report shows as `Unchecked`.

use super::{def_kernel_alias_symbol, model_param_local, BranchVerdict, TyDb};
use crate::spa_trust::{EventKind, Root, Val};
use base::{DefId, ModuleId};
use hir::{Body, Expr, ExprId, LocalId, PatId, Pattern, Res};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// The provenance facts of one app (see the module doc).
#[derive(Clone, Debug, Default)]
pub struct Provenance {
    /// One entry per `update` arm, in `case` order.
    pub arms: Vec<ArmWrites>,
    /// Per Msg constructor: each client construction site, with the value of
    /// each argument position.
    pub sites: BTreeMap<String, Vec<Vec<Val>>>,
    /// The argument count of each Msg constructor an `update` arm names.
    pub arity: BTreeMap<String, usize>,
    /// Per literal type (`Bool`, a union with only nullary constructors): every
    /// literal of the type, so the report can tell a full cover.
    pub covers: BTreeMap<String, BTreeSet<String>>,
    /// `false` when the pass could not read `update` (no `case msg of`).
    pub read: bool,
    /// v0.33.0 P2: every definition the view and subscriptions walk visited.
    /// A Msg built only in these is built only where the walk recorded its
    /// sites (the witness rule of `spa_signed::plan`).
    pub view_defs: BTreeSet<DefId>,
    /// v0.33.0 P3: per Msg constructor, the sites a `Sub.every` /
    /// `Sub.everyWithTime` handler builds it at. Equal to the count of its
    /// `sites` when only ticks build it in the view and the subscriptions.
    pub tick_ctors: BTreeMap<String, TickSites>,
}

/// v0.33.0 P3: how a tick builds a Msg constructor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TickSites {
    /// The sites the tick handlers build it at.
    pub count: usize,
    /// The smallest interval (ms) of those ticks; `None` when one is not a
    /// literal.
    pub min_ms: Option<i64>,
    /// `false` once a tick's interval is not a literal.
    pub literal: bool,
}

/// What one `update` arm writes.
#[derive(Clone, Debug, Default)]
pub struct ArmWrites {
    pub index: usize,
    pub ctor: String,
    pub server: bool,
    /// The arm writes the model in a shape the pass cannot read (a helper
    /// that returns the model, `init`, a delegate): the reason.
    pub opaque: Option<String>,
    /// Each written field and what its value is built from.
    pub fields: BTreeMap<String, Val>,
    /// The argument binder names per Msg argument position.
    pub arg_names: Vec<Vec<String>>,
    /// For a server arm: every Msg constructor its body builds, through the
    /// helpers it calls (an over-approximation of the Msgs its command can
    /// dispatch).
    pub built: BTreeSet<String>,
    /// For a client arm whose body is exactly `( { model | f = x, … }, cmd )`:
    /// each field written with a name the arm's pattern binds to a Msg
    /// argument as is (`Loaded (Ok ts) -> ( { model | tickets = ts }, … )`),
    /// with that name. The server can then compute the value the arm stores
    /// from the Msg alone, and tag it (v0.33.0 P1 signed values).
    pub direct: BTreeMap<String, String>,
    /// v0.33.0 P2: every record field name the arm's body, and the app
    /// definitions it calls, read with `.name` or a record pattern. A
    /// whole-model read narrows to these model fields for the trust classes
    /// (an arm that hands `model` to a helper reads only what the helper
    /// reads). `None` when the walk stopped early.
    pub names: Option<BTreeSet<String>>,
}

/// The walk budget: the pass stops following helpers after this many expression
/// visits, so a large view cannot make the build slow. Past it a site is not
/// recorded, and the report says the payload origin is unknown.
const BUDGET: usize = 200_000;
/// How deep the view walk follows helper calls.
const HELPER_DEPTH: usize = 8;

#[derive(Clone, Debug)]
enum Bind {
    /// The whole model.
    Model,
    Val(Val),
}

type Env = HashMap<LocalId, Bind>;

/// Compute the provenance facts for `update`'s `case msg of` in `body`.
#[allow(clippy::too_many_arguments)]
pub(super) fn compute(
    db: &dyn TyDb,
    body: &Body,
    src: &str,
    case_expr: Option<ExprId>,
    branches: &[BranchVerdict],
    view_def: Option<DefId>,
    subs_def: Option<DefId>,
    app_modules: &[ModuleId],
) -> Provenance {
    let mut p = Provenance::default();
    p.covers.insert(
        "Bool".into(),
        BTreeSet::from(["Bool.False".to_string(), "Bool.True".to_string()]),
    );
    p.covers
        .insert("Unit".into(), BTreeSet::from(["Unit.()".to_string()]));
    let Some(ce) = case_expr else {
        return p;
    };
    let Expr::Case { branches: arms, .. } = &body.exprs[ce] else {
        return p;
    };
    p.read = true;
    let model = model_param_local(body);
    let mut cx = Cx {
        db,
        app_modules,
        covers: &mut p.covers,
        steps: 0,
    };
    for (i, arm) in arms.iter().enumerate() {
        let Pattern::Ctor { name, args, .. } = &body.pats[arm.pat] else {
            continue;
        };
        let ctor = tail(name.as_str());
        p.arity.entry(ctor.clone()).or_insert(args.len());
        let server = branches
            .iter()
            .any(|b| b.server && b.arm.as_ref().is_some_and(|a| a.index == i));
        let mut env: Env = HashMap::new();
        if let Some(m) = model {
            env.insert(m, Bind::Model);
        }
        let mut arg_names = Vec::new();
        for (pos, a) in args.iter().enumerate() {
            let mut names = Vec::new();
            bind_arg(body, *a, &ctor, pos, &mut env, &mut names, src);
            arg_names.push(names);
        }
        let mut w = ArmWrites {
            index: i,
            ctor,
            server,
            arg_names,
            ..ArmWrites::default()
        };
        w.names = accessed_names(cx.db, body, arm.body, model, app_modules);
        if server {
            super::expr_constructed_ctors(cx.db, body, arm.body, &mut w.built);
        } else {
            match cx.tail_writes(body, arm.body, &env, 0) {
                Ok(fields) => w.fields = fields,
                Err(why) => w.opaque = Some(why),
            }
            w.direct = direct_writes(body, arm.body, &env, src);
        }
        p.arms.push(w);
    }
    let arity = p.arity.clone();
    let mut walk = ViewWalk {
        cx,
        arity: &arity,
        app_modules,
        sites: BTreeMap::new(),
        stack: Vec::new(),
        visited: BTreeSet::new(),
        tick: None,
        tick_ctors: BTreeMap::new(),
    };
    for d in [view_def, subs_def].into_iter().flatten() {
        walk.walk_def(d, &[Some(Bind::Model)], Some(EventKind::Input));
    }
    p.sites = walk.sites;
    p.view_defs = walk.visited;
    p.tick_ctors = walk.tick_ctors;
    p
}

/// The fields a client arm writes, unconditionally, with a name its pattern
/// binds to a Msg argument as is (see [`ArmWrites::direct`]). Only the exact
/// shape `( { model | f = x, … }, cmd )` counts: a `let`, an `if` or a `case`
/// around the result means the write may not happen.
fn direct_writes(body: &Body, e: ExprId, env: &Env, src: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Expr::Tuple(xs) = &body.exprs[e] else {
        return out;
    };
    if xs.len() != 2 {
        return out;
    }
    let Expr::Update { base, fields } = &body.exprs[xs[0]] else {
        return out;
    };
    if !matches!(&body.exprs[*base], Expr::Var(Res::Local(l)) if matches!(env.get(l), Some(Bind::Model)))
    {
        return out;
    }
    for (n, rhs) in fields {
        let Expr::Var(Res::Local(l)) = &body.exprs[*rhs] else {
            continue;
        };
        let Some(Bind::Val(v)) = env.get(l) else {
            continue;
        };
        let as_is = v.roots.len() == 1
            && matches!(v.roots.iter().next(), Some(Root::Arg(..)))
            && !v.carry
            && !v.computed
            && v.lits.is_empty()
            && v.opaque.is_none();
        if !as_is {
            continue;
        }
        let Some(span) = body.expr_spans.get(*rhs) else {
            continue;
        };
        let text = src
            .get(span.range.0 as usize..span.range.1 as usize)
            .unwrap_or("")
            .trim();
        if !text.is_empty() && text.chars().all(|c| c.is_alphanumeric() || c == '_') {
            out.insert(n.as_str().to_string(), text.to_string());
        }
    }
    out
}

/// The field names `e` and the app definitions it calls read (see
/// [`ArmWrites::names`]), by name: an over-approximation of the model fields
/// the arm reads. `None` past the walk's budget, or when the model reaches a
/// function outside the app (which may read every field without naming one).
///
/// Only the values that hold the model are followed for that check: the
/// model parameter, a `let` name bound to it or to an update of it, and the
/// parameter of an app helper the model is handed to. A helper that hands
/// its own `String` parameter to `String.trim` keeps the narrowing.
fn accessed_names(
    db: &dyn TyDb,
    body: &Body,
    e: ExprId,
    model: Option<LocalId>,
    app_modules: &[ModuleId],
) -> Option<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    let is_app = |d: DefId| {
        db.def_loc(d)
            .is_some_and(|l| app_modules.contains(&l.module))
    };
    // Per app definition: the parameter positions that receive the model,
    // already checked.
    let mut checked: BTreeMap<DefId, BTreeSet<usize>> = BTreeMap::new();
    let mut work: Vec<(DefId, BTreeSet<usize>)> = Vec::new();
    let mut names_done: BTreeSet<DefId> = BTreeSet::new();

    // The arm itself.
    let scope = {
        let mut v = BTreeSet::new();
        subtree(body, e, &mut v, 0);
        v
    };
    let seeds: Vec<LocalId> = model.into_iter().collect();
    let flow = model_flow(body, Some(&scope), &seeds, &is_app)?;
    work.extend(flow);
    names_in(body, Some(e), &mut out);
    let mut acc = super::Refs::default();
    super::collect(body, e, &mut acc, &super::CollectCtx::default());
    let mut names_work: Vec<DefId> = acc.callees.iter().copied().collect();

    let mut budget = 400;
    loop {
        // The helpers the model reaches: each must keep it inside the app.
        if let Some((d, positions)) = work.pop() {
            let done = checked.entry(d).or_default();
            let fresh: BTreeSet<usize> = positions.difference(done).copied().collect();
            if fresh.is_empty() {
                continue;
            }
            done.extend(fresh.iter().copied());
            budget -= 1;
            if budget == 0 {
                return None;
            }
            if !is_app(d) {
                // The model goes to a function outside the app.
                return None;
            }
            let Some(loc) = db.def_loc(d) else {
                return None;
            };
            let Some(b) = db.elaborated_body_of(loc.module, d) else {
                return None;
            };
            let b: &Body = &b;
            let seeds: Vec<LocalId> = fresh
                .iter()
                .filter_map(|i| match b.params.get(*i).map(|p| &b.pats[*p]) {
                    Some(Pattern::Var(l)) => Some(*l),
                    _ => None,
                })
                .collect();
            work.extend(model_flow(b, None, &seeds, &is_app)?);
            names_work.push(d);
            continue;
        }
        // Every app definition the arm calls: the names it reads.
        let Some(d) = names_work.pop() else { break };
        if !names_done.insert(d) {
            continue;
        }
        budget -= 1;
        if budget == 0 {
            return None;
        }
        let Some(loc) = db.def_loc(d) else { continue };
        if !app_modules.contains(&loc.module) {
            continue;
        }
        let Some(b) = db.elaborated_body_of(loc.module, d) else {
            continue;
        };
        names_in(&b, None, &mut out);
        names_work.extend(super::body_def_callees(db, loc.module, d));
    }
    Some(out)
}

/// Where the model goes in `b` (within `scope`, else the whole body), from
/// the locals `seeds` that hold it: each app definition it is handed to with
/// the parameter positions, or `None` when it reaches a function outside the
/// app, a local function, an operator, or a record or list (which may later
/// reach one).
fn model_flow(
    b: &Body,
    scope: Option<&BTreeSet<ExprId>>,
    seeds: &[LocalId],
    is_app: &dyn Fn(DefId) -> bool,
) -> Option<Vec<(DefId, BTreeSet<usize>)>> {
    if seeds.is_empty() {
        return Some(Vec::new());
    }
    let within = |id: ExprId| scope.is_none_or(|s| s.contains(&id));
    // The locals that hold the model: the seeds and every `let` name bound to
    // one of them or to an update of one (`opened = { model | … }`).
    let mut held: BTreeSet<LocalId> = seeds.iter().copied().collect();
    loop {
        let before = held.len();
        for (id, x) in b.exprs.iter() {
            if !within(id) {
                continue;
            }
            let Expr::Let { defs, .. } = x else { continue };
            for d in defs {
                if d.pat.is_none() && d.params.is_empty() && holds(b, d.body, &held) {
                    held.extend(d.binders.iter().map(|(_, l)| *l));
                }
            }
        }
        if held.len() == before {
            break;
        }
    }
    let mut out: BTreeMap<DefId, BTreeSet<usize>> = BTreeMap::new();
    // `f a b` with the model at position i; a pipe puts it last.
    let mut call = |head: ExprId, pos: usize| -> Option<()> {
        match &b.exprs[head] {
            Expr::Var(Res::Def(d)) if is_app(*d) => {
                out.entry(*d).or_default().insert(pos);
                Some(())
            }
            // A constructor keeps the model as data (`Just model`).
            Expr::Var(Res::Ctor(_)) => Some(()),
            _ => None,
        }
    };
    for (id, x) in b.exprs.iter() {
        if !within(id) {
            continue;
        }
        match x {
            Expr::Call(c, args) => {
                for (i, a) in args.iter().enumerate() {
                    if holds(b, *a, &held) {
                        call(*c, i)?;
                    }
                }
            }
            Expr::Binop { op, lhs, rhs, .. } => {
                let (data, f) = match op.as_str() {
                    "|>" => (*lhs, *rhs),
                    "<|" => (*rhs, *lhs),
                    _ => {
                        if holds(b, *lhs, &held) || holds(b, *rhs, &held) {
                            return None;
                        }
                        continue;
                    }
                };
                if holds(b, data, &held) {
                    match &b.exprs[f] {
                        Expr::Call(c, args) => call(*c, args.len())?,
                        _ => call(f, 0)?,
                    }
                }
            }
            Expr::Record(fs) if fs.iter().any(|(_, v)| holds(b, *v, &held)) => return None,
            Expr::List(xs) if xs.iter().any(|v| holds(b, *v, &held)) => return None,
            _ => {}
        }
    }
    Some(out.into_iter().collect())
}

/// `x` is the model: a local that holds it, or an update of one.
fn holds(b: &Body, x: ExprId, held: &BTreeSet<LocalId>) -> bool {
    match &b.exprs[x] {
        Expr::Var(Res::Local(l)) => held.contains(l),
        Expr::Update { base, .. } => holds(b, *base, held),
        _ => false,
    }
}

/// Every `.name` access and record pattern field in `body` (all of it when
/// `only` is `None`, else the whole arena: an arm is part of `update`'s body,
/// so its accesses are those under it; the arena scan over-approximates).
fn names_in(body: &Body, only: Option<ExprId>, out: &mut BTreeSet<String>) {
    match only {
        Some(e) => {
            walk_names(body, e, out, 0);
            // A record pattern anywhere in the body (a nested one too): the
            // over-approximation keeps the narrowing on the safe side.
            for (_, p) in body.pats.iter() {
                if let Pattern::Record(fs) = p {
                    for (n, _) in fs {
                        out.insert(n.as_str().to_string());
                    }
                }
            }
        }
        None => {
            for (_, x) in body.exprs.iter() {
                match x {
                    Expr::Access(_, f) => {
                        out.insert(f.as_str().to_string());
                    }
                    Expr::Accessor(f) => {
                        out.insert(f.as_str().to_string());
                    }
                    _ => {}
                }
            }
            for (_, p) in body.pats.iter() {
                if let Pattern::Record(fs) = p {
                    for (n, _) in fs {
                        out.insert(n.as_str().to_string());
                    }
                }
            }
        }
    }
}

fn walk_names(body: &Body, e: ExprId, out: &mut BTreeSet<String>, depth: usize) {
    if depth > 200 {
        return;
    }
    let mut kids: Vec<ExprId> = Vec::new();
    match &body.exprs[e] {
        Expr::Access(x, f) => {
            out.insert(f.as_str().to_string());
            kids.push(*x);
        }
        Expr::Accessor(f) => {
            out.insert(f.as_str().to_string());
        }
        Expr::Call(c, args) => {
            kids.push(*c);
            kids.extend(args.iter().copied());
        }
        Expr::List(xs) | Expr::Tuple(xs) => kids.extend(xs.iter().copied()),
        Expr::Record(fs) => kids.extend(fs.iter().map(|(_, x)| *x)),
        Expr::Update { base, fields } => {
            kids.push(*base);
            kids.extend(fields.iter().map(|(_, x)| *x));
        }
        Expr::Lambda { body: b, .. } => kids.push(*b),
        Expr::Let { defs, body: b } => {
            kids.extend(defs.iter().map(|d| d.body));
            for d in defs {
                if let Some(p) = d.pat {
                    pat_names(body, p, out);
                }
            }
            kids.push(*b);
        }
        Expr::If { arms, els } => {
            for (c, t) in arms {
                kids.push(*c);
                kids.push(*t);
            }
            kids.push(*els);
        }
        Expr::Case { subject, branches } => {
            kids.push(*subject);
            for br in branches {
                pat_names(body, br.pat, out);
                kids.push(br.body);
            }
        }
        Expr::Binop { lhs, rhs, .. } => {
            kids.push(*lhs);
            kids.push(*rhs);
        }
        Expr::Negate(x) => kids.push(*x),
        _ => {}
    }
    for k in kids {
        walk_names(body, k, out, depth + 1);
    }
}

/// Every expression under `e`.
fn subtree(body: &Body, e: ExprId, out: &mut BTreeSet<ExprId>, depth: usize) {
    if depth > 400 || !out.insert(e) {
        return;
    }
    let kids: Vec<ExprId> = match &body.exprs[e] {
        Expr::Access(x, _) | Expr::Negate(x) => vec![*x],
        Expr::Call(c, args) => std::iter::once(*c).chain(args.iter().copied()).collect(),
        Expr::List(xs) | Expr::Tuple(xs) => xs.clone(),
        Expr::Record(fs) => fs.iter().map(|(_, x)| *x).collect(),
        Expr::Update { base, fields } => std::iter::once(*base)
            .chain(fields.iter().map(|(_, x)| *x))
            .collect(),
        Expr::Lambda { body: b, .. } => vec![*b],
        Expr::Let { defs, body: b } => defs
            .iter()
            .map(|d| d.body)
            .chain(std::iter::once(*b))
            .collect(),
        Expr::If { arms, els } => arms
            .iter()
            .flat_map(|(c, t)| [*c, *t])
            .chain(std::iter::once(*els))
            .collect(),
        Expr::Case { subject, branches } => std::iter::once(*subject)
            .chain(branches.iter().map(|b| b.body))
            .collect(),
        Expr::Binop { lhs, rhs, .. } => vec![*lhs, *rhs],
        _ => Vec::new(),
    };
    for k in kids {
        subtree(body, k, out, depth + 1);
    }
}

fn pat_names(body: &Body, p: PatId, out: &mut BTreeSet<String>) {
    if let Pattern::Record(fs) = &body.pats[p] {
        for (n, _) in fs {
            out.insert(n.as_str().to_string());
        }
    }
}

fn tail(name: &str) -> String {
    name.rsplit('.').next().unwrap_or(name).to_string()
}

/// Bind the locals of the Msg argument pattern `pat` (position `pos` of
/// `ctor`). A plain name is the argument as is; a name inside a nested pattern
/// is part of it (bound by [`bind_pat`] as carried).
fn bind_arg(
    body: &Body,
    pat: PatId,
    ctor: &str,
    pos: usize,
    env: &mut Env,
    names: &mut Vec<String>,
    src: &str,
) {
    let v = Val::root(Root::Arg(ctor.to_string(), pos));
    bind_pat(body, pat, &Bind::Val(v), env);
    super::collect_binder_names(body, pat, src, names);
}

/// Bind every local of `pat` to `v`: the whole value for a plain name, a part
/// of it (carried) for a name inside a structure.
fn bind_pat(body: &Body, pat: PatId, v: &Bind, env: &mut Env) {
    let part = || match v {
        Bind::Model => Bind::Model,
        Bind::Val(x) => Bind::Val(x.clone().part()),
    };
    match &body.pats[pat] {
        Pattern::Var(l) => {
            env.insert(*l, v.clone());
        }
        Pattern::Alias(p, l) => {
            env.insert(*l, v.clone());
            bind_pat(body, *p, v, env);
        }
        Pattern::Record(fs) => {
            for (n, l) in fs {
                let b = match v {
                    Bind::Model => Bind::Val(Val::field(n.as_str())),
                    Bind::Val(x) => Bind::Val(x.clone().step(n.as_str())),
                };
                env.insert(*l, b);
            }
        }
        Pattern::Tuple(ps) | Pattern::List(ps) => {
            for p in ps {
                bind_pat(body, *p, &part(), env);
            }
        }
        Pattern::Cons(a, b) => {
            bind_pat(body, *a, &part(), env);
            bind_pat(body, *b, &part(), env);
        }
        // A one-argument wrapper (`Ok x`, `Just x`) holds its value as is.
        Pattern::Ctor { args, .. } if args.len() == 1 => bind_pat(body, args[0], v, env),
        Pattern::Ctor { args, .. } => {
            for p in args {
                bind_pat(body, *p, &part(), env);
            }
        }
        _ => {}
    }
}

struct Cx<'a> {
    db: &'a dyn TyDb,
    app_modules: &'a [ModuleId],
    covers: &'a mut BTreeMap<String, BTreeSet<String>>,
    steps: usize,
}

/// `(module tail, function)` of a call's head, when it names a stdlib or app
/// function (`("List", "filter")`).
fn callee_name(db: &dyn TyDb, body: &Body, callee: ExprId) -> Option<(String, String)> {
    match &body.exprs[callee] {
        Expr::Var(Res::Kernel { module, func }) => {
            Some((tail(module.as_str()), func.as_str().to_string()))
        }
        Expr::Var(Res::Def(d)) => {
            if let Some(sym) = def_kernel_alias_symbol(db, *d) {
                if let Some((m, f)) = sym.split_once('_') {
                    return Some((m.to_string(), f.to_string()));
                }
            }
            let loc = db.def_loc(*d)?;
            Some((
                tail(&module_name(db, loc.module)),
                loc.name.as_str().to_string(),
            ))
        }
        _ => None,
    }
}

/// The functions that only copy or rearrange the values of their LAST
/// argument (a subset, a reordering, a prefix): the result holds no value
/// the argument did not.
const CARRY_LAST: &[(&str, &str)] = &[
    ("List", "filter"),
    ("List", "sortBy"),
    ("List", "sortWith"),
    ("List", "sort"),
    ("List", "take"),
    ("List", "drop"),
    ("List", "reverse"),
    ("List", "head"),
    ("List", "tail"),
    ("List", "concat"),
    ("Array", "filter"),
    ("Array", "fromList"),
    ("Array", "toList"),
    ("Array", "get"),
    ("Dict", "get"),
    ("Dict", "values"),
    ("Dict", "toList"),
    ("Dict", "filter"),
    ("Dict", "remove"),
    ("Set", "toList"),
];
/// The [`CARRY_LAST`] functions whose result is a list of elements of their
/// last argument, unchanged (v0.33.0 P2: an element of the result is an
/// element of the field it came from).
const KEEPS_ELEMENTS: &[(&str, &str)] = &[
    ("List", "filter"),
    ("List", "sortBy"),
    ("List", "sortWith"),
    ("List", "sort"),
    ("List", "take"),
    ("List", "drop"),
    ("List", "reverse"),
    ("List", "tail"),
];
/// Functions whose result holds only values of ALL their arguments.
const CARRY_ALL: &[(&str, &str)] = &[
    ("List", "append"),
    ("Maybe", "withDefault"),
    ("Dict", "insert"),
    ("List", "singleton"),
];

impl<'a> Cx<'a> {
    /// The field writes of an arm's `( model', cmd )` result.
    fn tail_writes(
        &mut self,
        body: &Body,
        e: ExprId,
        env: &Env,
        depth: usize,
    ) -> Result<BTreeMap<String, Val>, String> {
        if depth > 24 {
            return Err("the arm's result is nested too deeply to read".into());
        }
        base::ensure_stack(|| match &body.exprs[e] {
            Expr::Tuple(xs) if xs.len() == 2 => self.model_writes(body, xs[0], env, depth),
            Expr::Let { defs, body: b } => {
                let env = self.bind_lets(body, defs, env);
                self.tail_writes(body, *b, &env, depth + 1)
            }
            Expr::If { arms, els } => {
                let mut out = BTreeMap::new();
                for (_, t) in arms {
                    merge(&mut out, self.tail_writes(body, *t, env, depth + 1)?);
                }
                merge(&mut out, self.tail_writes(body, *els, env, depth + 1)?);
                Ok(out)
            }
            Expr::Case { subject, branches } => {
                let sv = self.bind_of(body, *subject, env);
                let mut out = BTreeMap::new();
                for br in branches {
                    let mut env = env.clone();
                    bind_pat(body, br.pat, &sv, &mut env);
                    merge(&mut out, self.tail_writes(body, br.body, &env, depth + 1)?);
                }
                Ok(out)
            }
            Expr::Var(Res::Local(l)) => match super::let_bound_expr(body, *l) {
                Some(bound) => self.tail_writes(body, bound, env, depth + 1),
                None => Err("the arm returns a value the pass cannot read".into()),
            },
            Expr::Call(callee, args) => self.through_helper(body, *callee, args, env, depth, true),
            _ => Err("the arm's result has a shape the pass cannot read".into()),
        })
    }

    /// The field writes of a model-valued expression.
    fn model_writes(
        &mut self,
        body: &Body,
        e: ExprId,
        env: &Env,
        depth: usize,
    ) -> Result<BTreeMap<String, Val>, String> {
        if depth > 24 {
            return Err("the model is built too deeply to read".into());
        }
        match &body.exprs[e] {
            Expr::Var(Res::Local(l)) => match env.get(l) {
                Some(Bind::Model) => Ok(BTreeMap::new()),
                _ => match super::let_bound_expr(body, *l) {
                    Some(bound) => self.model_writes(body, bound, env, depth + 1),
                    None => Err("the model comes from a name the pass cannot read".into()),
                },
            },
            Expr::Update { base, fields } => {
                let mut out = self.model_writes(body, *base, env, depth + 1)?;
                for (n, rhs) in fields {
                    let v = self.eval(body, *rhs, env, 0);
                    out.insert(n.as_str().to_string(), v);
                }
                Ok(out)
            }
            Expr::Record(fields) => {
                let mut out = BTreeMap::new();
                for (n, rhs) in fields {
                    let v = self.eval(body, *rhs, env, 0);
                    out.insert(n.as_str().to_string(), v);
                }
                Ok(out)
            }
            Expr::Let { defs, body: b } => {
                let env = self.bind_lets(body, defs, env);
                self.model_writes(body, *b, &env, depth + 1)
            }
            Expr::If { arms, els } => {
                let mut out = BTreeMap::new();
                for (_, t) in arms {
                    merge(&mut out, self.model_writes(body, *t, env, depth + 1)?);
                }
                merge(&mut out, self.model_writes(body, *els, env, depth + 1)?);
                Ok(out)
            }
            Expr::Case { subject, branches } => {
                let sv = self.bind_of(body, *subject, env);
                let mut out = BTreeMap::new();
                for br in branches {
                    let mut env = env.clone();
                    bind_pat(body, br.pat, &sv, &mut env);
                    merge(&mut out, self.model_writes(body, br.body, &env, depth + 1)?);
                }
                Ok(out)
            }
            Expr::Var(Res::Def(_)) => {
                Err("the arm replaces the model with a top-level value".into())
            }
            Expr::Call(callee, args) => self.through_helper(body, *callee, args, env, depth, false),
            _ => Err("the model has a shape the pass cannot read".into()),
        }
    }

    /// The writes of an arm that returns `helper args` (`tail`: a `( model,
    /// cmd )` pair; else a model): the helper's own result, its parameters
    /// bound to the arguments. Only an app helper is followed.
    fn through_helper(
        &mut self,
        body: &Body,
        callee: ExprId,
        args: &[ExprId],
        env: &Env,
        depth: usize,
        tail: bool,
    ) -> Result<BTreeMap<String, Val>, String> {
        let not = || {
            Err(if tail {
                "the arm returns through a helper the pass cannot follow".to_string()
            } else {
                "the model is built by a helper the pass cannot follow".to_string()
            })
        };
        let Expr::Var(Res::Def(d)) = &body.exprs[callee] else {
            return not();
        };
        let Some(loc) = self.db.def_loc(*d) else {
            return not();
        };
        if !self.app_modules.contains(&loc.module) || depth > 16 {
            return not();
        }
        let Some(hb) = self.db.elaborated_body_of(loc.module, *d) else {
            return not();
        };
        let hb: &Body = &hb;
        let Some(root) = hb.root else {
            return not();
        };
        if hb.params.len() != args.len() {
            return not();
        }
        let mut henv: Env = HashMap::new();
        for (p, a) in hb.params.iter().zip(args) {
            let b = self.bind_of(body, *a, env);
            bind_pat(hb, *p, &b, &mut henv);
        }
        if tail {
            self.tail_writes(hb, root, &henv, depth + 4)
        } else {
            self.model_writes(hb, root, &henv, depth + 4)
        }
    }

    fn bind_of(&mut self, body: &Body, e: ExprId, env: &Env) -> Bind {
        if let Expr::Var(Res::Local(l)) = &body.exprs[e] {
            if let Some(Bind::Model) = env.get(l) {
                return Bind::Model;
            }
        }
        Bind::Val(self.eval(body, e, env, 0))
    }

    fn bind_lets(&mut self, body: &Body, defs: &[hir::LocalDef], env: &Env) -> Env {
        let mut env = env.clone();
        for d in defs {
            if !d.params.is_empty() {
                // A local function: a call to it is a computation.
                for (_, l) in &d.binders {
                    env.insert(*l, Bind::Val(Val::computed()));
                }
                continue;
            }
            let v = self.bind_of(body, d.body, &env);
            match d.pat {
                Some(p) => bind_pat(body, p, &v, &mut env),
                None => {
                    for (_, l) in &d.binders {
                        env.insert(*l, v.clone());
                    }
                }
            }
        }
        env
    }

    /// What the value of `e` is built from.
    fn eval(&mut self, body: &Body, e: ExprId, env: &Env, depth: usize) -> Val {
        self.steps += 1;
        if depth > 32 || self.steps > BUDGET {
            return Val::opaque("an expression nested too deeply to trace");
        }
        base::ensure_stack(|| match &body.exprs[e] {
            Expr::Int(i) => Val::lit(format!("Int.{i}")),
            Expr::Float(f) => Val::lit(format!("Float.{f}")),
            Expr::Str(s) => Val::lit(format!("String.{s:?}")),
            Expr::Chr(c) => Val::lit(format!("Char.{c}")),
            Expr::Bool(b) => Val::lit(format!("Bool.{}", if *b { "True" } else { "False" })),
            Expr::Unit => Val::lit("Unit.()".into()),
            Expr::List(xs) if xs.is_empty() => Val::lit("List.[]".into()),
            Expr::List(xs) | Expr::Tuple(xs) => {
                let parts: Vec<Val> = xs
                    .iter()
                    .map(|x| self.eval(body, *x, env, depth + 1))
                    .collect();
                Val::combine(parts).carried()
            }
            Expr::Record(fs) => {
                let parts: Vec<Val> = fs
                    .iter()
                    .map(|(_, x)| self.eval(body, *x, env, depth + 1))
                    .collect();
                Val::combine(parts).carried()
            }
            Expr::Update { base, fields } => {
                let mut parts = vec![self.eval(body, *base, env, depth + 1)];
                parts.extend(
                    fields
                        .iter()
                        .map(|(_, x)| self.eval(body, *x, env, depth + 1)),
                );
                Val::combine(parts).carried()
            }
            Expr::Var(Res::Local(l)) => match env.get(l) {
                Some(Bind::Val(v)) => v.clone(),
                Some(Bind::Model) => Val::opaque("the whole model"),
                None => match super::let_bound_expr(body, *l) {
                    Some(b) => self.eval(body, b, env, depth + 1),
                    None => Val::opaque("a lambda or helper parameter"),
                },
            },
            Expr::Var(Res::Ctor(c)) => {
                if c.arity == 0 {
                    self.ctor_lit(c)
                } else {
                    Val::computed()
                }
            }
            Expr::Var(Res::Def(d)) => {
                let name = self
                    .db
                    .def_loc(*d)
                    .map(|l| l.name.as_str().to_string())
                    .unwrap_or_default();
                Val::lit(format!("Const.{name}"))
            }
            Expr::Var(_) => Val::computed(),
            Expr::Access(x, f) => {
                if let Expr::Var(Res::Local(l)) = &body.exprs[*x] {
                    if let Some(Bind::Model) = env.get(l) {
                        return Val::field(f.as_str());
                    }
                }
                self.eval(body, *x, env, depth + 1).step(f.as_str())
            }
            Expr::Call(callee, args) => {
                if let Expr::Var(Res::Ctor(_)) = &body.exprs[*callee] {
                    let parts: Vec<Val> = args
                        .iter()
                        .map(|x| self.eval(body, *x, env, depth + 1))
                        .collect();
                    return Val::combine(parts).carried();
                }
                if let Some((m, f)) = callee_name(self.db, body, *callee) {
                    let key = (m.as_str(), f.as_str());
                    if CARRY_LAST.contains(&key) {
                        if let Some(last) = args.last() {
                            let v = self.eval(body, *last, env, depth + 1).carried();
                            // A subset or a reordering of a list keeps its
                            // elements as they are: an element of it is an
                            // element of the field.
                            return if KEEPS_ELEMENTS.contains(&key) {
                                v
                            } else {
                                Val { path: None, ..v }
                            };
                        }
                    }
                    if CARRY_ALL.contains(&key) {
                        let parts: Vec<Val> = args
                            .iter()
                            .map(|x| self.eval(body, *x, env, depth + 1))
                            .collect();
                        return Val::combine(parts).carried();
                    }
                    // `List.map .field xs`: a field of each element.
                    if key == ("List", "map") && args.len() == 2 {
                        if let Expr::Accessor(_) = &body.exprs[args[0]] {
                            return self.eval(body, args[1], env, depth + 1).carried();
                        }
                    }
                }
                // An app helper: its result, its parameters bound to the
                // arguments.
                if let Some(v) = self.eval_helper(body, *callee, args, env, depth) {
                    return v;
                }
                Val::computed()
            }
            Expr::Binop { op, lhs, rhs, .. } if op.as_str() == "::" || op.as_str() == "++" => {
                let parts = vec![
                    self.eval(body, *lhs, env, depth + 1),
                    self.eval(body, *rhs, env, depth + 1),
                ];
                Val::combine(parts).carried()
            }
            Expr::If { arms, els } => {
                let mut v = Val::default();
                for (_, t) in arms {
                    v.join(&self.eval(body, *t, env, depth + 1));
                }
                v.join(&self.eval(body, *els, env, depth + 1));
                v
            }
            Expr::Case { subject, branches } => {
                let sv = self.bind_of(body, *subject, env);
                let mut v = Val::default();
                for br in branches {
                    let mut env = env.clone();
                    bind_pat(body, br.pat, &sv, &mut env);
                    v.join(&self.eval(body, br.body, &env, depth + 1));
                }
                v
            }
            Expr::Let { defs, body: b } => {
                let env = self.bind_lets(body, defs, env);
                self.eval(body, *b, &env, depth + 1)
            }
            Expr::Error => Val::opaque("an expression that did not resolve"),
            _ => Val::computed(),
        })
    }

    fn eval_helper(
        &mut self,
        body: &Body,
        callee: ExprId,
        args: &[ExprId],
        env: &Env,
        depth: usize,
    ) -> Option<Val> {
        let Expr::Var(Res::Def(d)) = &body.exprs[callee] else {
            return None;
        };
        let loc = self.db.def_loc(*d)?;
        if !self.app_modules.contains(&loc.module) || depth > 12 {
            return None;
        }
        let hb = self.db.elaborated_body_of(loc.module, *d)?;
        let hb: &Body = &hb;
        let root = hb.root?;
        if hb.params.len() != args.len() {
            return None;
        }
        let mut henv: Env = HashMap::new();
        for (p, a) in hb.params.iter().zip(args) {
            let b = self.bind_of(body, *a, env);
            bind_pat(hb, *p, &b, &mut henv);
        }
        Some(self.eval(hb, root, &henv, depth + 4))
    }

    /// A nullary constructor literal, recording its union's cover when every
    /// constructor of the union is nullary.
    fn ctor_lit(&mut self, c: &hir::CtorRef) -> Val {
        let cname = self
            .db
            .def_loc(c.def)
            .map(|l| l.name.as_str().to_string())
            .unwrap_or_default();
        let tloc = self.db.def_loc(c.type_);
        let tname = tloc
            .as_ref()
            .map(|l| format!("{}.{}", module_name(self.db, l.module), l.name.as_str()))
            .unwrap_or_else(|| "?".into());
        if cname == "True" || cname == "False" {
            return Val::lit(format!("Bool.{cname}"));
        }
        if !self.covers.contains_key(&tname) {
            if let Some(l) = &tloc {
                if let Some(all) = nullary_union(self.db, l.module, l.name.as_str()) {
                    let set = all.into_iter().map(|v| format!("{tname}.{v}")).collect();
                    self.covers.insert(tname.clone(), set);
                }
            }
        }
        Val::lit(format!("{tname}.{cname}"))
    }
}

/// The constructors of union `name` in `module`, when every one is nullary.
fn nullary_union(db: &dyn TyDb, module: ModuleId, name: &str) -> Option<Vec<String>> {
    use syntax::ast::{AstNode, Decl};
    if module.index() == u32::MAX {
        return None;
    }
    let parse = db.module_parse(module);
    for d in parse.tree().decls() {
        if let Decl::Union(u) = &d {
            if u.name().map(|n| n.text() == name) != Some(true) {
                continue;
            }
            let mut out = Vec::new();
            for v in u.variants() {
                if !ty::variant_arg_types(v.syntax()).is_empty() {
                    return None;
                }
                out.push(v.name()?.text().to_string());
            }
            return Some(out);
        }
    }
    None
}

fn merge(out: &mut BTreeMap<String, Val>, more: BTreeMap<String, Val>) {
    for (k, v) in more {
        out.entry(k).or_default().join(&v);
    }
}

/// The view and subscriptions walk that records Msg construction sites.
struct ViewWalk<'a, 'b> {
    cx: Cx<'b>,
    arity: &'a BTreeMap<String, usize>,
    app_modules: &'a [ModuleId],
    sites: BTreeMap<String, Vec<Vec<Val>>>,
    stack: Vec<DefId>,
    visited: BTreeSet<DefId>,
    /// The tick being walked: `Some(Some(ms))` inside the handler of a
    /// `Sub.every ms` with a literal interval, `Some(None)` for any other
    /// interval, `None` outside a tick.
    tick: Option<Option<i64>>,
    tick_ctors: BTreeMap<String, TickSites>,
}

/// What a handler argument of a call with this head receives. `None` for a
/// pure data function (`List.foldl`, `Maybe.map`): its lambda's parameters
/// are values the walk does not trace, not an event.
fn handler_kind(name: Option<&(String, String)>, outer: Option<EventKind>) -> Option<EventKind> {
    let Some((m, f)) = name else {
        return outer;
    };
    if f == "subscribeTopic" {
        return Some(EventKind::Push);
    }
    if m == "Sub" && f.starts_with("every") {
        return Some(EventKind::Tick);
    }
    if (m == "Sub" || m == "Nav")
        && (f.starts_with("onFragment")
            || f.starts_with("onQuery")
            || f.starts_with("onUrl")
            || f.starts_with("onNavigate"))
    {
        return Some(EventKind::Route);
    }
    if matches!(
        m.as_str(),
        "List" | "Array" | "Dict" | "Set" | "Maybe" | "Result" | "String" | "Tuple" | "Basics"
    ) {
        return None;
    }
    outer
}

fn event(kind: Option<EventKind>) -> Val {
    match kind {
        Some(k) => Val::root(Root::Event(k)),
        None => Val::opaque("a value a data function passes to its lambda"),
    }
}

impl<'a, 'b> ViewWalk<'a, 'b> {
    fn walk_def(&mut self, d: DefId, args: &[Option<Bind>], kind: Option<EventKind>) {
        if self.stack.len() > HELPER_DEPTH || self.stack.contains(&d) || self.cx.steps > BUDGET {
            return;
        }
        let Some(loc) = self.cx.db.def_loc(d) else {
            return;
        };
        if !self.app_modules.contains(&loc.module) {
            return;
        }
        let Some(body) = self.cx.db.elaborated_body_of(loc.module, d) else {
            return;
        };
        let body: &Body = &body;
        let Some(root) = body.root else {
            return;
        };
        let mut env: Env = HashMap::new();
        for (i, p) in body.params.iter().enumerate() {
            let b = match args.get(i).cloned().flatten() {
                Some(b) => b,
                None => Bind::Val(Val::opaque("a helper parameter the walk did not bind")),
            };
            bind_pat(body, *p, &b, &mut env);
        }
        self.stack.push(d);
        self.visited.insert(d);
        // A parameterless def that is a lambda (`view = \model -> …`).
        let root = match &body.exprs[root] {
            Expr::Lambda { params, body: lb } if body.params.is_empty() => {
                for (i, p) in params.iter().enumerate() {
                    if let Some(Some(b)) = args.get(i) {
                        bind_pat(body, *p, b, &mut env);
                    }
                }
                *lb
            }
            _ => root,
        };
        self.walk(body, root, &env, kind);
        self.stack.pop();
    }

    fn record(&mut self, ctor: &str, vals: Vec<Val>) {
        self.sites.entry(ctor.to_string()).or_default().push(vals);
        if let Some(ms) = self.tick {
            let t = self
                .tick_ctors
                .entry(ctor.to_string())
                .or_insert(TickSites {
                    count: 0,
                    min_ms: None,
                    literal: true,
                });
            t.count += 1;
            match ms {
                Some(ms) if t.literal => {
                    t.min_ms = Some(t.min_ms.map_or(ms, |m| m.min(ms)));
                }
                _ => {
                    t.literal = false;
                    t.min_ms = None;
                }
            }
        }
    }

    fn ctor_of(&self, body: &Body, e: ExprId) -> Option<String> {
        if let Expr::Var(Res::Ctor(c)) = &body.exprs[e] {
            let name = self.cx.db.def_loc(c.def)?.name.as_str().to_string();
            if self.arity.contains_key(&name) {
                return Some(name);
            }
        }
        None
    }

    fn walk(&mut self, body: &Body, e: ExprId, env: &Env, kind: Option<EventKind>) {
        self.cx.steps += 1;
        if self.cx.steps > BUDGET {
            return;
        }
        base::ensure_stack(|| match &body.exprs[e] {
            Expr::Var(Res::Ctor(_)) => {
                if let Some(c) = self.ctor_of(body, e) {
                    // A constructor passed as a handler: every argument is
                    // the event's value.
                    let n = self.arity[&c];
                    self.record(&c, vec![event(kind); n]);
                }
            }
            Expr::Call(callee, args) => {
                if let Some(c) = self.ctor_of(body, *callee) {
                    let n = self.arity[&c];
                    let mut vals: Vec<Val> = args
                        .iter()
                        .map(|a| self.cx.eval(body, *a, env, 0))
                        .collect();
                    while vals.len() < n {
                        vals.push(event(kind));
                    }
                    self.record(&c, vals);
                    for a in args {
                        self.walk(body, *a, env, kind);
                    }
                    return;
                }
                let name = callee_name(self.cx.db, body, *callee);
                let inner = handler_kind(name.as_ref(), kind);
                // `List.map f xs` and friends: `f` receives each element.
                let hof = name.as_ref().is_some_and(|(m, f)| {
                    matches!(m.as_str(), "List" | "Array" | "Dict" | "Set" | "Maybe")
                        && matches!(
                            f.as_str(),
                            "map" | "indexedMap" | "filterMap" | "concatMap" | "andThen"
                        )
                });
                if hof && args.len() == 2 {
                    // An element of a list keeps the list's path, one `*`
                    // down; an element of any other container has none.
                    let xs = self.cx.eval(body, args[1], env, 0);
                    let elem = if name.as_ref().is_some_and(|(m, _)| m == "List") {
                        xs.step("*")
                    } else {
                        xs.part()
                    };
                    let indexed = name.as_ref().is_some_and(|(_, f)| f == "indexedMap");
                    self.walk_fn(body, args[0], env, Bind::Val(elem), indexed, kind);
                    self.walk(body, args[1], env, kind);
                    return;
                }
                self.walk(body, *callee, env, kind);
                if let Expr::Var(Res::Def(d)) = &body.exprs[*callee] {
                    let binds: Vec<Option<Bind>> = args
                        .iter()
                        .map(|a| Some(self.cx.bind_of(body, *a, env)))
                        .collect();
                    self.walk_def(*d, &binds, kind);
                }
                // `Sub.every ms Msg` / `Sub.everyWithTime ms toMsg`: the Msgs
                // its handler builds are tick Msgs (P3: the server limits
                // their spacing and takes the tick time from its own clock).
                let is_tick = matches!(inner, Some(EventKind::Tick))
                    && !matches!(kind, Some(EventKind::Tick));
                let saved = self.tick;
                if is_tick {
                    let ms = args.first().and_then(|a| match &body.exprs[*a] {
                        Expr::Int(i) => Some(*i),
                        _ => None,
                    });
                    self.tick = Some(ms);
                }
                for a in args {
                    self.walk(body, *a, env, inner);
                }
                self.tick = saved;
            }
            Expr::Lambda { params, body: lb } => {
                // A lambda in argument position is an event handler: its
                // parameters receive the event's value.
                let mut env = env.clone();
                for p in params {
                    bind_pat(body, *p, &Bind::Val(event(kind)), &mut env);
                }
                self.walk(body, *lb, &env, kind);
            }
            Expr::Let { defs, body: b } => {
                let env2 = self.cx.bind_lets(body, defs, env);
                for d in defs {
                    self.walk(body, d.body, &env2, kind);
                }
                self.walk(body, *b, &env2, kind);
            }
            Expr::Case { subject, branches } => {
                self.walk(body, *subject, env, kind);
                let sv = self.cx.bind_of(body, *subject, env);
                for br in branches {
                    let mut env = env.clone();
                    bind_pat(body, br.pat, &sv, &mut env);
                    self.walk(body, br.body, &env, kind);
                }
            }
            Expr::If { arms, els } => {
                for (c, t) in arms {
                    self.walk(body, *c, env, kind);
                    self.walk(body, *t, env, kind);
                }
                self.walk(body, *els, env, kind);
            }
            Expr::List(xs) | Expr::Tuple(xs) => {
                for x in xs {
                    self.walk(body, *x, env, kind);
                }
            }
            Expr::Record(fs) => {
                for (_, x) in fs {
                    self.walk(body, *x, env, kind);
                }
            }
            Expr::Update { base, fields } => {
                self.walk(body, *base, env, kind);
                for (_, x) in fields {
                    self.walk(body, *x, env, kind);
                }
            }
            Expr::Binop { lhs, rhs, .. } => {
                self.walk(body, *lhs, env, kind);
                self.walk(body, *rhs, env, kind);
            }
            Expr::Access(x, _) | Expr::Negate(x) => self.walk(body, *x, env, kind),
            _ => {}
        })
    }

    /// Walk the function `f` of a `List.map f xs`, its (last) parameter bound
    /// to an element of `xs`.
    fn walk_fn(
        &mut self,
        body: &Body,
        f: ExprId,
        env: &Env,
        elem: Bind,
        indexed: bool,
        kind: Option<EventKind>,
    ) {
        match &body.exprs[f] {
            Expr::Lambda { params, body: lb } => {
                let mut env = env.clone();
                let n = params.len();
                for (i, p) in params.iter().enumerate() {
                    let b = if i + 1 == n {
                        elem.clone()
                    } else if indexed {
                        Bind::Val(Val::computed())
                    } else {
                        Bind::Val(Val::opaque("a lambda parameter"))
                    };
                    bind_pat(body, *p, &b, &mut env);
                }
                self.walk(body, *lb, &env, kind);
            }
            Expr::Var(Res::Def(d)) => {
                let binds = if indexed {
                    vec![Some(Bind::Val(Val::computed())), Some(elem)]
                } else {
                    vec![Some(elem)]
                };
                self.walk_def(*d, &binds, kind);
            }
            Expr::Call(callee, partial) => {
                if let Some(c) = self.ctor_of(body, *callee) {
                    // `List.map (Pick group) items`: the element is the
                    // constructor's next argument.
                    let n = self.arity[&c];
                    let mut vals: Vec<Val> = partial
                        .iter()
                        .map(|a| self.cx.eval(body, *a, env, 0))
                        .collect();
                    if let Bind::Val(v) = &elem {
                        vals.push(v.clone());
                    }
                    while vals.len() < n {
                        vals.push(event(kind));
                    }
                    self.record(&c, vals);
                    return;
                }
                if let Expr::Var(Res::Def(d)) = &body.exprs[*callee] {
                    let mut binds: Vec<Option<Bind>> = partial
                        .iter()
                        .map(|a| Some(self.cx.bind_of(body, *a, env)))
                        .collect();
                    if indexed {
                        binds.push(Some(Bind::Val(Val::computed())));
                    }
                    binds.push(Some(elem));
                    self.walk_def(*d, &binds, kind);
                }
                for a in partial {
                    self.walk(body, *a, env, kind);
                }
            }
            Expr::Var(Res::Ctor(_)) => {
                // `List.map Select ids`: each element is the argument.
                if let (Some(c), Bind::Val(v)) = (self.ctor_of(body, f), &elem) {
                    let n = self.arity[&c];
                    let mut vals = vec![v.clone()];
                    while vals.len() < n {
                        vals.push(event(kind));
                    }
                    self.record(&c, vals);
                }
            }
            _ => self.walk(body, f, env, kind),
        }
    }
}

/// A module's name, or `Builtin` for the resolver's built-in pseudo-module
/// (`ModuleId(u32::MAX)`, which indexes no real module).
fn module_name(db: &dyn TyDb, m: ModuleId) -> String {
    if m.index() == u32::MAX {
        "Builtin".to_string()
    } else {
        db.module_name(m).to_string()
    }
}
