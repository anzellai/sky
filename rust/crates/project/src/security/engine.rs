//! The taint analysis of `sky check --security`.
//!
//! A value's taint is a set of origins: a source (an HTTP request record, a
//! message payload the page fills in, the text of a `Secret`) or a parameter
//! of the definition being analysed. Each project definition is analysed
//! with its parameters as symbolic origins, which gives its summary: the
//! parameters (and sources) its result carries, and the sinks each parameter
//! reaches. A call of a project definition applies the callee's summary to the
//! taints of its arguments. All definitions are analysed again until no
//! summary changes (the sets only grow, so this ends).
//!
//! The default rule for a call the catalogue does not name (a stdlib
//! function, a prelude kernel name such as `Maybe.withDefault`, a bind line):
//! the result carries the taint of every argument, and of the result of every
//! function argument, when the result type can carry text. Exceptions:
//!
//! * A value whose inferred type cannot carry text is clean: `Int`, `Float`,
//!   `Bool`, `Char`, `()`, and `Maybe` / `List` / `Result` / `Dict` / `Set` /
//!   `Task` of those. So `String.toInt`, `String.length` and a comparison end
//!   a flow.
//! * The result of an effect (a stdlib call that returns a `Task`, a `Cmd` or
//!   a `Sub`, outside `Sky.Core.Task`) is clean: it comes from the system, not
//!   from the input. So is the result of a Go FFI call.
//! * A sanitiser's result is clean.
//!
//! A function value that a project function receives and calls is not
//! followed (its call has no visible callee).

use super::catalogue::{self, Catalogue, Sink, When};
use super::{Finding, Sources, Step};
use base::{DefId, ModuleId};
use hir::{Body, Expr, ExprId, LocalId, PatId, Pattern, Res};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use ty::{Ty, TyDb};

/// How a source enters the program.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Kind {
    /// An HTTP request record (`Sky.Http.Server.Request`).
    Request,
    /// The payload of a message the page fills in (`Ui.onInput SetName`).
    Page,
    /// The text of a `Secret` (`Secret.reveal`).
    Secret,
}

impl Kind {
    fn untrusted(self) -> bool {
        matches!(self, Kind::Request | Kind::Page)
    }
}

/// Whether `rule` reports data from a source of `kind`.
fn accepts(rule: &str, kind: Kind) -> bool {
    if rule == catalogue::SECRET_IN_LOG {
        kind == Kind::Secret
    } else {
        kind.untrusted()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Source {
    kind: Kind,
    module: ModuleId,
    range: (u32, u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Origin {
    Src(usize),
    Param(usize),
}

type Taint = BTreeSet<Origin>;

/// A sink inside a definition: where, and which rule.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Site {
    rule: &'static str,
    what: &'static str,
    callee: String,
    module: ModuleId,
    range: (u32, u32),
    def: DefId,
}

/// A call site on the way from a parameter to a sink.
type Via = Vec<(ModuleId, (u32, u32), String)>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Summary {
    /// The origins the result carries.
    ret: Taint,
    /// Parameter `i` reaches the sink, through these calls.
    sinks: BTreeMap<(usize, Site), Via>,
}

/// A local function (`let f x = …`, or `let f = \x -> …`).
#[derive(Clone)]
struct LetFn {
    params: Vec<PatId>,
    body: ExprId,
}

pub(crate) struct Output {
    pub findings: Vec<Finding>,
    pub definitions: usize,
}

pub(crate) struct Engine<'a> {
    db: &'a dyn TyDb,
    project: HashSet<ModuleId>,
    src: &'a Sources<'a>,
    cat: &'a Catalogue,
    defs: Vec<(ModuleId, DefId)>,
    summaries: HashMap<DefId, Summary>,
    /// The parameters of a definition that are HTTP request records.
    request_params: HashMap<DefId, BTreeSet<usize>>,
    /// Constructors the page fills in.
    page_ctors: HashSet<DefId>,
    /// The program refuses private addresses for every request.
    public_egress: bool,
    sources: Vec<Source>,
    source_ids: HashMap<Source, usize>,
    findings: BTreeMap<(Site, usize), Finding>,
}

/// The per-definition state of one analysis pass.
struct Cx<'b> {
    module: ModuleId,
    def: DefId,
    body: &'b Body,
    types: &'b ty::BodyTypes,
    env: HashMap<LocalId, Taint>,
    letfns: HashMap<LocalId, LetFn>,
    /// The body of each plain `let` binder, to read a command literal.
    let_bodies: HashMap<LocalId, ExprId>,
    /// A `let` name bound to a stdlib function partly applied
    /// (`run = Db.execRaw db`): its head and arguments.
    partials: HashMap<LocalId, (ExprId, String, String, Vec<ExprId>)>,
    summary: Summary,
    /// The definition references `Http.publicOnly`.
    public_only: bool,
    depth: usize,
}

const MAX_ROUNDS: usize = 32;
const MAX_INLINE: usize = 6;
const MAX_VIA: usize = 16;

impl<'a> Engine<'a> {
    pub(crate) fn new(
        db: &'a dyn TyDb,
        project: &[ModuleId],
        src: &'a Sources<'a>,
        cat: &'a Catalogue,
    ) -> Self {
        let mut defs = Vec::new();
        let mut seen = HashSet::new();
        for m in project {
            for td in &db.resolve(*m).top_defs {
                if seen.insert(td.def) {
                    defs.push((*m, td.def));
                }
            }
        }
        Engine {
            db,
            project: project.iter().copied().collect(),
            src,
            cat,
            defs,
            summaries: HashMap::new(),
            request_params: HashMap::new(),
            page_ctors: HashSet::new(),
            public_egress: false,
            sources: Vec::new(),
            source_ids: HashMap::new(),
            findings: BTreeMap::new(),
        }
    }

    pub(crate) fn run(mut self) -> Output {
        self.prepass();
        let defs = self.defs.clone();
        let mut analysed = 0;
        for _ in 0..MAX_ROUNDS {
            let mut changed = false;
            analysed = 0;
            for (m, d) in &defs {
                let Some(body) = self.db.elaborated_body_of(*m, *d) else {
                    continue;
                };
                let body: &Body = &body;
                if body.root.is_none() {
                    continue;
                }
                analysed += 1;
                let s = self.analyse_def(*m, *d, body);
                if self.summaries.get(d) != Some(&s) {
                    self.summaries.insert(*d, s);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        Output {
            findings: self.findings.into_values().collect(),
            definitions: analysed,
        }
    }

    // ── Pre-pass: request parameters, page constructors, egress ────────────

    fn prepass(&mut self) {
        // The annotations, for a handler nothing references: `Request` or
        // `Handler` (= `Request -> Task Error Response`) of `Sky.Http.Server`.
        // The HIR body does not keep a top-level annotation, so it is read
        // from the syntax, with the type names the resolver recorded.
        let modules: Vec<ModuleId> = self.project.iter().copied().collect();
        for m in modules {
            for (name, positions) in annotated_requests(self.db, m) {
                let Some(d) = self
                    .db
                    .resolve(m)
                    .top_defs
                    .iter()
                    .find(|t| t.name.as_str() == name)
                    .map(|t| t.def)
                else {
                    continue;
                };
                self.request_params.entry(d).or_default().extend(positions);
            }
        }
        let defs = self.defs.clone();
        for (m, d) in &defs {
            let Some(body) = self.db.elaborated_body_of(*m, *d) else {
                continue;
            };
            let body: &Body = &body;
            let Some(root) = body.root else { continue };
            let types = self.db.body_types_of(*m, *d);
            if let Some(sig) = types.signature() {
                for i in request_positions(&sig) {
                    self.request_params.entry(*d).or_default().insert(i);
                }
            }
            // The annotation, for a handler nothing references: `Request`
            // or `Handler` (= `Request -> Task Error Response`) of
            // `Sky.Http.Server`.
            let mut sites = Vec::new();
            walk(body, root, &mut |e| sites.push(e));
            for e in sites {
                match &body.exprs[e] {
                    Expr::Var(Res::Def(r)) => {
                        let Some(loc) = self.db.def_loc(*r) else {
                            continue;
                        };
                        if self.project.contains(&loc.module) {
                            // A handler annotated `Handler` has only a row
                            // type inside its body. The full request record
                            // shows at its references.
                            if let Some(t) = types.expr(e) {
                                for i in request_positions(&t) {
                                    self.request_params.entry(*r).or_default().insert(i);
                                }
                            }
                        } else {
                            let module = self.db.module_name(loc.module).to_string();
                            let name = loc.name.as_str();
                            if catalogue::PUBLIC_EGRESS
                                .iter()
                                .any(|(pm, pn)| catalogue::same(&module, name, pm, pn))
                            {
                                self.public_egress = true;
                            }
                        }
                    }
                    Expr::Call(..) | Expr::Binop { .. } => {
                        let Some((head, args)) = flatten(body, e) else {
                            continue;
                        };
                        if self.is_page_call(body, head) {
                            for a in args {
                                self.mark_page_ctors(body, a, &HashSet::new(), false);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// A call of a stdlib view module, or of a project function (a view
    /// helper that passes the constructor on).
    fn is_page_call(&self, body: &Body, head: ExprId) -> bool {
        match &body.exprs[head] {
            Expr::Var(Res::Def(d)) => match self.db.def_loc(*d) {
                Some(loc) if self.project.contains(&loc.module) => true,
                Some(loc) => {
                    let m = self.db.module_name(loc.module);
                    catalogue::PAGE_MODULE_PREFIXES
                        .iter()
                        .any(|p| m == *p || m.starts_with(&format!("{p}.")))
                }
                None => false,
            },
            _ => false,
        }
    }

    /// Mark the constructors in `e` that the page fills in: one given
    /// unapplied (or partly applied), or applied in a lambda to the lambda's
    /// own parameter.
    fn mark_page_ctors(&mut self, body: &Body, e: ExprId, lambda: &HashSet<LocalId>, callee: bool) {
        base::ensure_stack(|| match &body.exprs[e] {
            Expr::Var(Res::Ctor(c)) => {
                if c.arity > 0 && !callee {
                    self.page_ctors.insert(c.def);
                }
            }
            Expr::Call(f, args) => {
                if let Expr::Var(Res::Ctor(c)) = &body.exprs[*f] {
                    let uses_param = args.iter().any(|a| mentions(body, *a, lambda));
                    if uses_param || args.len() < c.arity as usize {
                        self.page_ctors.insert(c.def);
                    }
                }
                self.mark_page_ctors(body, *f, lambda, true);
                for a in args {
                    self.mark_page_ctors(body, *a, lambda, false);
                }
            }
            Expr::Lambda { params, body: b } => {
                let mut inner = lambda.clone();
                for p in params {
                    binders(body, *p, &mut |l| {
                        inner.insert(l);
                    });
                }
                self.mark_page_ctors(body, *b, &inner, false);
            }
            Expr::Record(fields) => {
                for (_, x) in fields {
                    self.mark_page_ctors(body, *x, lambda, false);
                }
            }
            Expr::List(xs) | Expr::Tuple(xs) => {
                for x in xs {
                    self.mark_page_ctors(body, *x, lambda, false);
                }
            }
            Expr::Binop { lhs, rhs, .. } => {
                self.mark_page_ctors(body, *lhs, lambda, false);
                self.mark_page_ctors(body, *rhs, lambda, false);
            }
            _ => {}
        })
    }

    // ── One definition ─────────────────────────────────────────────────────

    fn analyse_def(&mut self, m: ModuleId, d: DefId, body: &Body) -> Summary {
        let types = self.db.body_types_of(m, d);
        let root = body.root.expect("checked by the caller");
        let mut public_only = false;
        walk(body, root, &mut |e| {
            if let Expr::Var(Res::Def(r)) = &body.exprs[e] {
                if let Some(loc) = self.db.def_loc(*r) {
                    let module = self.db.module_name(loc.module);
                    let (pm, pn) = catalogue::PUBLIC_ONLY;
                    if catalogue::same(module, loc.name.as_str(), pm, pn) {
                        public_only = true;
                    }
                }
            }
        });
        let mut cx = Cx {
            module: m,
            def: d,
            body,
            types: &types,
            env: HashMap::new(),
            letfns: HashMap::new(),
            let_bodies: HashMap::new(),
            partials: HashMap::new(),
            summary: Summary::default(),
            public_only,
            depth: 0,
        };
        let request = self.request_params.get(&d).cloned().unwrap_or_default();
        for (i, p) in body.params.iter().enumerate() {
            let mut t: Taint = [Origin::Param(i)].into_iter().collect();
            if request.contains(&i) {
                let range = body.pat_span(*p).map(|s| s.range).unwrap_or((0, 0));
                t.insert(self.source(Kind::Request, m, range));
            }
            self.bind(&mut cx, *p, &t);
        }
        let r = self.eval(&mut cx, root);
        cx.summary.ret = r;
        cx.summary
    }

    fn source(&mut self, kind: Kind, module: ModuleId, range: (u32, u32)) -> Origin {
        let s = Source {
            kind,
            module,
            range,
        };
        if let Some(i) = self.source_ids.get(&s) {
            return Origin::Src(*i);
        }
        let i = self.sources.len();
        self.sources.push(s.clone());
        self.source_ids.insert(s, i);
        Origin::Src(i)
    }

    /// `t`, or nothing when the type of `e` cannot carry text.
    fn filter(&self, cx: &Cx, e: ExprId, t: Taint) -> Taint {
        match cx.types.expr(e) {
            Some(ty) if !carries(&ty) => Taint::new(),
            _ => t,
        }
    }

    /// Bind the locals of pattern `p` to `t` (each filtered by its type), and
    /// seed the payload of a page constructor.
    fn bind(&mut self, cx: &mut Cx, p: PatId, t: &Taint) {
        let mut page: Vec<(LocalId, (u32, u32))> = Vec::new();
        let mut all: Vec<LocalId> = Vec::new();
        self.collect_binders(cx.body, p, false, &mut all, &mut page);
        for l in all {
            let keep = cx.types.local(l).is_none_or(|ty| carries(&ty));
            if !keep {
                cx.env.entry(l).or_default();
                continue;
            }
            let mut lt = t.clone();
            for (pl, range) in &page {
                if *pl == l {
                    lt.insert(self.source(Kind::Page, cx.module, *range));
                }
            }
            cx.env.entry(l).or_default().extend(lt);
        }
    }

    fn collect_binders(
        &self,
        body: &Body,
        p: PatId,
        in_page: bool,
        all: &mut Vec<LocalId>,
        page: &mut Vec<(LocalId, (u32, u32))>,
    ) {
        let range = body.pat_span(p).map(|s| s.range).unwrap_or((0, 0));
        match &body.pats[p] {
            Pattern::Var(l) => {
                all.push(*l);
                if in_page {
                    page.push((*l, range));
                }
            }
            Pattern::Alias(q, l) => {
                all.push(*l);
                if in_page {
                    page.push((*l, range));
                }
                self.collect_binders(body, *q, in_page, all, page);
            }
            Pattern::Record(fields) => {
                for (_, l) in fields {
                    all.push(*l);
                    if in_page {
                        page.push((*l, range));
                    }
                }
            }
            Pattern::Tuple(xs) | Pattern::List(xs) => {
                for x in xs {
                    self.collect_binders(body, *x, in_page, all, page);
                }
            }
            Pattern::Cons(a, b) => {
                self.collect_binders(body, *a, in_page, all, page);
                self.collect_binders(body, *b, in_page, all, page);
            }
            Pattern::Ctor { ctor, args, .. } => {
                let pg = in_page
                    || ctor
                        .as_ref()
                        .is_some_and(|c| self.page_ctors.contains(&c.def));
                for x in args {
                    self.collect_binders(body, *x, pg, all, page);
                }
            }
            _ => {}
        }
    }

    // ── Expressions ────────────────────────────────────────────────────────

    fn eval(&mut self, cx: &mut Cx, e: ExprId) -> Taint {
        base::ensure_stack(|| {
            let t = self.eval_inner(cx, e);
            self.filter(cx, e, t)
        })
    }

    fn eval_inner(&mut self, cx: &mut Cx, e: ExprId) -> Taint {
        let body = cx.body;
        match &body.exprs[e] {
            Expr::Int(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Chr(_)
            | Expr::Bool(_)
            | Expr::Unit
            | Expr::Accessor(_)
            | Expr::Error => Taint::new(),
            Expr::Var(r) => self.eval_var(cx, r),
            Expr::List(xs) | Expr::Tuple(xs) => {
                let mut t = Taint::new();
                for x in xs.clone() {
                    t.extend(self.eval(cx, x));
                }
                t
            }
            Expr::Record(fields) => {
                let mut t = Taint::new();
                for (n, x) in fields.clone() {
                    let ft = self.eval(cx, x);
                    self.record_field_sink(cx, e, n.as_str(), &ft);
                    t.extend(ft);
                }
                t
            }
            Expr::Update { base, fields } => {
                let (base, fields) = (*base, fields.clone());
                let mut t = self.eval(cx, base);
                for (n, x) in fields {
                    let ft = self.eval(cx, x);
                    self.record_field_sink(cx, e, n.as_str(), &ft);
                    t.extend(ft);
                }
                t
            }
            Expr::Negate(x) => {
                self.eval(cx, *x);
                Taint::new()
            }
            Expr::Access(x, field) => {
                let (x, field) = (*x, field.clone());
                let t = self.eval(cx, x);
                // The `path` of an upload is the server's own temporary file.
                if field.as_str() == "path" && cx.types.expr(x).is_some_and(|ty| is_upload(&ty)) {
                    return Taint::new();
                }
                t
            }
            Expr::Lambda { params, body: b } => {
                let (params, b) = (params.clone(), *b);
                self.eval_lambda(cx, e, &params, b, &[])
            }
            Expr::Call(..) => {
                let (head, args) = flatten(body, e).expect("a call flattens");
                self.eval_call(cx, e, head, &args)
            }
            Expr::Binop { op, lhs, rhs, .. } => {
                let (lhs, rhs) = (*lhs, *rhs);
                if matches!(op.as_str(), "|>" | "<|") {
                    let (head, args) = flatten(body, e).expect("a pipe flattens");
                    return self.eval_call(cx, e, head, &args);
                }
                let mut t = self.eval(cx, lhs);
                t.extend(self.eval(cx, rhs));
                t
            }
            Expr::If { arms, els } => {
                let (arms, els) = (arms.clone(), *els);
                let mut t = Taint::new();
                for (c, x) in arms {
                    self.eval(cx, c);
                    t.extend(self.eval(cx, x));
                }
                t.extend(self.eval(cx, els));
                t
            }
            Expr::Let { defs, body: b } => {
                let (defs, b) = (defs.clone(), *b);
                for d in &defs {
                    let lambda = match &body.exprs[d.body] {
                        Expr::Lambda { params, body: lb } if d.pat.is_none() => {
                            Some((params.clone(), *lb))
                        }
                        _ => None,
                    };
                    if d.pat.is_none() && (!d.params.is_empty() || lambda.is_some()) {
                        let f = match lambda {
                            Some((params, lb)) if d.params.is_empty() => LetFn { params, body: lb },
                            _ => LetFn {
                                params: d.params.clone(),
                                body: d.body,
                            },
                        };
                        for (_, l) in &d.binders {
                            cx.letfns.insert(*l, f.clone());
                        }
                        // Visit the body once with clean parameters, so a
                        // source inside it is seen even if it is never called.
                        let saved = cx.env.clone();
                        self.eval_lambda_like(cx, &f.params, f.body, &[]);
                        cx.env = saved;
                        continue;
                    }
                    let t = self.eval(cx, d.body);
                    match d.pat {
                        Some(p) => self.bind(cx, p, &t),
                        None => {
                            let partial = self.partial_stdlib(cx, d.body);
                            for (_, l) in &d.binders {
                                cx.let_bodies.insert(*l, d.body);
                                if let Some(p) = &partial {
                                    cx.partials.insert(*l, p.clone());
                                }
                                let keep = cx.types.local(*l).is_none_or(|ty| carries(&ty));
                                let entry = cx.env.entry(*l).or_default();
                                if keep {
                                    entry.extend(t.iter().copied());
                                }
                            }
                        }
                    }
                }
                self.eval(cx, b)
            }
            Expr::Case { subject, branches } => {
                let (subject, branches) = (*subject, branches.clone());
                let s = self.eval(cx, subject);
                let mut t = Taint::new();
                for br in branches {
                    self.bind(cx, br.pat, &s);
                    t.extend(self.eval(cx, br.body));
                }
                t
            }
        }
    }

    fn eval_var(&mut self, cx: &mut Cx, r: &Res) -> Taint {
        match r {
            Res::Local(l) => cx.env.get(l).cloned().unwrap_or_default(),
            Res::Def(d) => match self.db.def_loc(*d) {
                // A project value: the sources its summary carries (the
                // parameters of a function are not supplied here).
                Some(loc) if self.project.contains(&loc.module) => self
                    .summaries
                    .get(d)
                    .map(|s| {
                        s.ret
                            .iter()
                            .filter(|o| matches!(o, Origin::Src(_)))
                            .copied()
                            .collect()
                    })
                    .unwrap_or_default(),
                _ => Taint::new(),
            },
            _ => Taint::new(),
        }
    }

    /// A lambda: its parameters get `args` (by position) and, for a
    /// request-typed parameter, the request source.
    fn eval_lambda(
        &mut self,
        cx: &mut Cx,
        e: ExprId,
        params: &[PatId],
        b: ExprId,
        args: &[Taint],
    ) -> Taint {
        let positions = cx
            .types
            .expr(e)
            .map(|t| request_positions(&t))
            .unwrap_or_default();
        let mut args: Vec<Taint> = (0..params.len())
            .map(|i| args.get(i).cloned().unwrap_or_default())
            .collect();
        for i in positions {
            if let Some(p) = params.get(i) {
                let range = cx.body.pat_span(*p).map(|s| s.range).unwrap_or((0, 0));
                let o = self.source(Kind::Request, cx.module, range);
                args[i].insert(o);
            }
        }
        self.eval_lambda_like(cx, params, b, &args)
    }

    fn eval_lambda_like(
        &mut self,
        cx: &mut Cx,
        params: &[PatId],
        b: ExprId,
        args: &[Taint],
    ) -> Taint {
        for (i, p) in params.iter().enumerate() {
            let t = args.get(i).cloned().unwrap_or_default();
            self.bind(cx, *p, &t);
        }
        self.eval(cx, b)
    }

    // ── Calls ──────────────────────────────────────────────────────────────

    fn eval_call(&mut self, cx: &mut Cx, e: ExprId, head: ExprId, args: &[ExprId]) -> Taint {
        let body = cx.body;
        match body.exprs[head].clone() {
            Expr::Var(Res::Def(d)) => {
                let Some(loc) = self.db.def_loc(d) else {
                    return self.union_args(cx, args);
                };
                if self.project.contains(&loc.module) {
                    if let Some((h, m, n, _)) = self.partial_stdlib(cx, head) {
                        return self.stdlib_call(cx, e, h, (&m, &n), args, &[]);
                    }
                    let taints: Vec<Taint> = args.iter().map(|a| self.eval(cx, *a)).collect();
                    let range = body.expr_span(head).map(|s| s.range).unwrap_or((0, 0));
                    let name = format!("{}.{}", self.db.module_name(loc.module), loc.name.as_str());
                    return self.apply_summary(cx, d, &taints, range, &name);
                }
                let module = self.db.module_name(loc.module).to_string();
                let name = loc.name.as_str().to_string();
                self.stdlib_call(cx, e, head, (&module, &name), args, &[])
            }
            Expr::Var(Res::Kernel { module, func }) => {
                self.stdlib_call(cx, e, head, (module.as_str(), func.as_str()), args, &[])
            }
            Expr::Var(Res::BindAndThen) => {
                self.stdlib_call(cx, e, head, ("Sky.Core.Task", "andThen"), args, &[])
            }
            Expr::Var(Res::Foreign { package, name }) => {
                self.ffi_call(cx, head, package.as_str(), name.as_str(), args)
            }
            Expr::Var(Res::Local(l)) => {
                if let Some((h, m, n, mut first)) = cx.partials.get(&l).cloned() {
                    let h = if first.is_empty() { head } else { h };
                    first.extend(args.iter().copied());
                    return self.stdlib_call(cx, e, h, (&m, &n), &first, &[]);
                }
                if let Some(f) = cx.letfns.get(&l).cloned() {
                    let taints: Vec<Taint> = args.iter().map(|a| self.eval(cx, *a)).collect();
                    if cx.depth >= MAX_INLINE {
                        return taints.into_iter().flatten().collect();
                    }
                    cx.depth += 1;
                    let saved = cx.env.clone();
                    let r = self.eval_lambda_like(cx, &f.params, f.body, &taints);
                    cx.env = saved;
                    cx.depth -= 1;
                    return r;
                }
                let mut t = cx.env.get(&l).cloned().unwrap_or_default();
                t.extend(self.union_args(cx, args));
                t
            }
            Expr::Lambda { params, body: b } => {
                let taints: Vec<Taint> = args.iter().map(|a| self.eval(cx, *a)).collect();
                self.eval_lambda(cx, head, &params, b, &taints)
            }
            _ => {
                let mut t = self.eval(cx, head);
                t.extend(self.union_args(cx, args));
                t
            }
        }
    }

    fn union_args(&mut self, cx: &mut Cx, args: &[ExprId]) -> Taint {
        let mut t = Taint::new();
        for a in args {
            t.extend(self.eval(cx, *a));
        }
        t
    }

    fn apply_summary(
        &mut self,
        cx: &mut Cx,
        callee: DefId,
        args: &[Taint],
        call: (u32, u32),
        name: &str,
    ) -> Taint {
        let Some(s) = self.summaries.get(&callee).cloned() else {
            return Taint::new();
        };
        let mut out = Taint::new();
        for o in &s.ret {
            match o {
                Origin::Param(i) => {
                    if let Some(t) = args.get(*i) {
                        out.extend(t.iter().copied());
                    }
                }
                Origin::Src(_) => {
                    out.insert(*o);
                }
            }
        }
        for ((i, site), via) in &s.sinks {
            let Some(t) = args.get(*i) else { continue };
            let mut via = via.clone();
            if via.len() < MAX_VIA {
                via.push((cx.module, call, name.to_string()));
            }
            self.reach(cx, site, t, &via);
        }
        out
    }

    /// Data `t` reaches `site`: a finding for each source the rule takes, and
    /// a summary entry for each parameter.
    fn reach(&mut self, cx: &mut Cx, site: &Site, t: &Taint, via: &Via) {
        for o in t {
            match o {
                Origin::Src(s) => {
                    if accepts(site.rule, self.sources[*s].kind) {
                        self.record(site, *s, via);
                    }
                }
                Origin::Param(i) => {
                    cx.summary
                        .sinks
                        .entry((*i, site.clone()))
                        .or_insert_with(|| via.clone());
                }
            }
        }
    }

    /// Data `t` in field `field` of the record literal or update `e`: a sink
    /// when the record has the shape of a catalogue record sink
    /// (`{ req | url = x }`).
    fn record_field_sink(&mut self, cx: &mut Cx, e: ExprId, field: &str, t: &Taint) {
        if t.is_empty() {
            return;
        }
        let Some(Ty::Record(ref fields, ref row)) = cx.types.expr(e) else {
            return;
        };
        let open = row.is_some();
        let sinks: Vec<catalogue::RecordSink> = self
            .cat
            .record_sinks
            .iter()
            .filter(|s| {
                s.field == field
                    && (s
                        .shape
                        .iter()
                        .all(|f| fields.iter().any(|(n, _)| n.as_str() == *f))
                        || (s.open_rows && open))
            })
            .copied()
            .collect();
        for s in sinks {
            if s.rule == catalogue::SSRF && (self.public_egress || cx.public_only) {
                continue;
            }
            let range = cx.body.expr_span(e).map(|x| x.range).unwrap_or((0, 0));
            let site = Site {
                rule: s.rule,
                what: s.what,
                callee: s.type_name.to_string(),
                module: cx.module,
                range,
                def: cx.def,
            };
            self.reach(cx, &site, t, &Vec::new());
        }
    }

    fn stdlib_call(
        &mut self,
        cx: &mut Cx,
        e: ExprId,
        head: ExprId,
        callee: (&str, &str),
        args: &[ExprId],
        extra: &[Taint],
    ) -> Taint {
        let (module, name) = callee;
        let body = cx.body;
        // The value arguments first. A function argument runs with their
        // taint.
        let mut taints: Vec<Option<Taint>> = vec![None; args.len()];
        let mut values = Taint::new();
        for (i, a) in args.iter().enumerate() {
            if self.is_function_arg(cx, *a) {
                continue;
            }
            let t = self.eval(cx, *a);
            values.extend(t.iter().copied());
            taints[i] = Some(t);
        }
        let mut results = Taint::new();
        for (i, a) in args.iter().enumerate() {
            if taints[i].is_some() {
                continue;
            }
            let partial = self.partial_stdlib(cx, *a);
            let r = match body.exprs[*a].clone() {
                _ if partial.is_some() => {
                    // A stdlib function partly applied, or passed bare
                    // (`List.map (Db.execRaw db) xs`, `Task.andThen
                    // File.readFile`): it runs with the other arguments'
                    // taint as its missing argument.
                    let (h, m, n, hargs) = partial.expect("checked");
                    self.stdlib_call(cx, *a, h, (&m, &n), &hargs, &[values.clone()])
                }
                Expr::Lambda { params, body: b } => {
                    let given: Vec<Taint> = params.iter().map(|_| values.clone()).collect();
                    let saved = cx.env.clone();
                    let r = self.eval_lambda(cx, *a, &params, b, &given);
                    cx.env = saved;
                    r
                }
                Expr::Var(Res::Def(d)) => {
                    let (n, label) = match self.db.def_loc(d) {
                        Some(l) => (
                            self.db
                                .elaborated_body_of(l.module, d)
                                .map(|b| b.params.len())
                                .unwrap_or(0),
                            format!("{}.{}", self.db.module_name(l.module), l.name.as_str()),
                        ),
                        None => (0, String::new()),
                    };
                    let given: Vec<Taint> = (0..n.max(1)).map(|_| values.clone()).collect();
                    let range = body.expr_span(*a).map(|s| s.range).unwrap_or((0, 0));
                    self.apply_summary(cx, d, &given, range, &label)
                }
                _ => self.eval(cx, *a),
            };
            results.extend(r.iter().copied());
            taints[i] = Some(r);
        }
        let mut taints: Vec<Taint> = taints.into_iter().map(Option::unwrap_or_default).collect();
        taints.extend(extra.iter().cloned());

        // Sinks.
        let sinks: Vec<Sink> = self
            .cat
            .sinks
            .iter()
            .filter(|s| catalogue::same(module, name, s.module, s.name))
            .copied()
            .collect();
        for s in sinks {
            let Some(t) = taints.get(s.arg) else { continue };
            if t.is_empty() || !self.condition(cx, &s, args) {
                continue;
            }
            if s.rule == catalogue::SSRF
                && s.when != When::EvenWhenPublicOnly
                && (self.public_egress || cx.public_only)
            {
                continue;
            }
            let range = body.expr_span(head).map(|x| x.range).unwrap_or((0, 0));
            let site = Site {
                rule: s.rule,
                what: s.what,
                callee: format!("{}.{}", short(s.module), s.name),
                module: cx.module,
                range,
                def: cx.def,
            };
            let t = t.clone();
            self.reach(cx, &site, &t, &Vec::new());
        }

        // The result.
        let (rm, rn) = catalogue::REVEAL;
        if catalogue::same(module, name, rm, rn) {
            let range = body.expr_span(e).map(|x| x.range).unwrap_or((0, 0));
            return [self.source(Kind::Secret, cx.module, range)]
                .into_iter()
                .collect();
        }
        if self
            .cat
            .sanitisers
            .iter()
            .any(|(m, n)| catalogue::same(module, name, m, n))
        {
            return Taint::new();
        }
        let passthrough = matches!(module, "Sky.Core.Task" | "Task");
        if !passthrough && cx.types.expr(e).is_some_and(|t| is_effect(&t)) {
            return Taint::new();
        }
        let mut out = values;
        out.extend(results);
        out
    }

    /// An argument that is a function: a lambda, or a project definition
    /// with parameters. It runs with the other arguments' taint.
    fn is_function_arg(&self, cx: &Cx, a: ExprId) -> bool {
        let body = cx.body;
        match &body.exprs[a] {
            Expr::Lambda { .. } => true,
            Expr::Var(Res::Def(d)) => {
                self.db.def_loc(*d).is_some_and(|l| {
                    self.project.contains(&l.module)
                        && self
                            .db
                            .elaborated_body_of(l.module, *d)
                            .is_some_and(|b| !b.params.is_empty())
                }) || self.partial_stdlib(cx, a).is_some()
            }
            _ => self.partial_stdlib(cx, a).is_some(),
        }
    }

    /// `(head, module, name, args)` when `e` is a stdlib function applied to
    /// fewer arguments than it takes (its type is a function).
    fn partial_stdlib(&self, cx: &Cx, e: ExprId) -> Option<(ExprId, String, String, Vec<ExprId>)> {
        if !matches!(cx.types.expr(e), Some(Ty::Fun(..))) {
            return None;
        }
        match &cx.body.exprs[e] {
            // A `let` name for one (`let reader = Csv.parseStreamFromFile`).
            // A bare one is reported where the name is used; one with
            // arguments where they are given.
            Expr::Var(Res::Local(l)) => {
                return cx.partials.get(l).cloned().map(|(h, m, n, args)| {
                    if args.is_empty() {
                        (e, m, n, args)
                    } else {
                        (h, m, n, args)
                    }
                });
            }
            // A project value that names one (`readCsv = Csv.parseStreamFromFile`):
            // its body is another definition's, so only a bare function
            // follows, at this reference.
            Expr::Var(Res::Def(d)) => {
                if let Some(loc) = self.db.def_loc(*d) {
                    if self.project.contains(&loc.module) {
                        let b = self.db.elaborated_body_of(loc.module, *d)?;
                        let b: &Body = &b;
                        if !b.params.is_empty() {
                            return None;
                        }
                        let root = b.root?;
                        let (m, n) = self.stdlib_ref(b, root)?;
                        return Some((e, m, n, Vec::new()));
                    }
                }
            }
            _ => {}
        }
        // A bare stdlib function passed as a value (`Task.andThen
        // File.readFile`) is the same, with no argument yet.
        let (head, args) = flatten(cx.body, e).unwrap_or((e, Vec::new()));
        let (m, n) = self.stdlib_ref(cx.body, head)?;
        Some((head, m, n, args))
    }

    /// `(module, name)` of a stdlib reference.
    fn stdlib_ref(&self, body: &Body, head: ExprId) -> Option<(String, String)> {
        match &body.exprs[head] {
            Expr::Var(Res::Def(d)) => {
                let l = self.db.def_loc(*d)?;
                if self.project.contains(&l.module) {
                    return None;
                }
                Some((
                    self.db.module_name(l.module).to_string(),
                    l.name.as_str().to_string(),
                ))
            }
            Expr::Var(Res::Kernel { module, func }) => {
                Some((module.as_str().to_string(), func.as_str().to_string()))
            }
            _ => None,
        }
    }

    /// The extra condition of a sink.
    fn condition(&self, cx: &Cx, s: &Sink, args: &[ExprId]) -> bool {
        match s.when {
            When::Always => true,
            When::ShellLiteralAt(i) => args
                .get(i)
                .and_then(|a| literal(cx, *a, 0))
                .is_some_and(|l| is_shell(&l)),
            When::ShellCommandAt(i) => args.get(i).is_some_and(|a| self.shell_command(cx, *a, 0)),
            When::NotLocalPath => args.get(s.arg).is_none_or(|a| !local_path(cx, *a, 0)),
            When::EvenWhenPublicOnly => true,
        }
    }

    /// `e` is `Process.command <shell literal>`, perhaps with more builders
    /// applied (through `let` names).
    fn shell_command(&self, cx: &Cx, e: ExprId, depth: usize) -> bool {
        if depth > 8 {
            return false;
        }
        if let Expr::Var(Res::Local(l)) = &cx.body.exprs[e] {
            return cx
                .let_bodies
                .get(l)
                .is_some_and(|b| self.shell_command(cx, *b, depth + 1));
        }
        let Some((head, args)) = flatten(cx.body, e) else {
            return false;
        };
        let (module, name) = match &cx.body.exprs[head] {
            Expr::Var(Res::Def(d)) => match self.db.def_loc(*d) {
                Some(l) => (
                    self.db.module_name(l.module).to_string(),
                    l.name.as_str().to_string(),
                ),
                None => return false,
            },
            Expr::Var(Res::Kernel { module, func }) => {
                (module.as_str().to_string(), func.as_str().to_string())
            }
            _ => return false,
        };
        if catalogue::same(&module, &name, "Sky.Core.Process", "command") {
            return args
                .first()
                .and_then(|a| literal(cx, *a, 0))
                .is_some_and(|l| is_shell(&l));
        }
        module.ends_with("Process")
            && args
                .last()
                .is_some_and(|a| self.shell_command(cx, *a, depth + 1))
    }

    fn ffi_call(
        &mut self,
        cx: &mut Cx,
        head: ExprId,
        package: &str,
        name: &str,
        args: &[ExprId],
    ) -> Taint {
        let key = catalogue::package_key(package);
        let dangerous = self
            .cat
            .ffi_packages
            .iter()
            .any(|p| catalogue::package_key(p) == key);
        let taints: Vec<Taint> = args.iter().map(|a| self.eval(cx, *a)).collect();
        if dangerous {
            let range = cx.body.expr_span(head).map(|x| x.range).unwrap_or((0, 0));
            let site = Site {
                rule: catalogue::FFI_UNTRUSTED_INPUT,
                what: "an argument",
                callee: format!("{package}.{name}"),
                module: cx.module,
                range,
                def: cx.def,
            };
            for t in &taints {
                self.reach(cx, &site, t, &Vec::new());
            }
        }
        Taint::new()
    }

    // ── Findings ───────────────────────────────────────────────────────────

    fn record(&mut self, site: &Site, src: usize, via: &Via) {
        let key = (site.clone(), src);
        if self.findings.contains_key(&key) {
            return;
        }
        let source = self.sources[src].clone();
        let source_text = self.src.snippet(source.module, source.range);
        let what_src = match source.kind {
            Kind::Request => format!("the HTTP request (`{source_text}`)"),
            Kind::Page => format!("a value the page sends (`{source_text}`)"),
            Kind::Secret => format!("the text of a secret (`{source_text}`)"),
        };
        let message = format!(
            "{} reaches {} of `{}`.",
            capitalise(&what_src),
            site.what,
            site.callee
        );
        let mut steps = vec![Step {
            loc: self.src.loc(source.module, source.range),
            message: format!("{} enters here.", capitalise(&what_src)),
        }];
        for (m, range, name) in via.iter().rev() {
            steps.push(Step {
                loc: self.src.loc(*m, *range),
                message: format!("It is passed to `{name}`."),
            });
        }
        steps.push(Step {
            loc: self.src.loc(site.module, site.range),
            message: format!("It reaches {} of `{}`.", site.what, site.callee),
        });
        let def = self
            .db
            .def_loc(site.def)
            .map(|l| format!("{}.{}", self.db.module_name(l.module), l.name.as_str()))
            .unwrap_or_default();
        let finding = Finding {
            rule: site.rule,
            message,
            loc: self.src.loc(site.module, site.range),
            def,
            sink_text: self.src.snippet(site.module, site.range),
            source_text,
            steps,
        };
        self.findings.insert(key, finding);
    }
}

// ── Helpers over the HIR and types ──────────────────────────────────────────

/// `(def name, request parameter positions)` of each annotated definition of
/// module `m` whose annotation names `Sky.Http.Server.Request` as a
/// parameter or ends in `Sky.Http.Server.Handler`.
fn annotated_requests(db: &dyn TyDb, m: ModuleId) -> Vec<(String, Vec<usize>)> {
    use syntax::ast::{self, AstNode};
    let resolved = db.resolve(m);
    let server_type = |t: &ast::Type, want: &str| -> bool {
        let t = match t {
            ast::Type::Paren(p) => match p.syntax().children().find_map(ast::Type::cast) {
                Some(inner) => inner,
                None => return false,
            },
            other => other.clone(),
        };
        if !matches!(t, ast::Type::Con(_) | ast::Type::Qual(_)) {
            return false;
        }
        let r = t.syntax().text_range();
        let (a, b) = (u32::from(r.start()), u32::from(r.end()));
        resolved.type_occs.iter().any(|o| {
            o.span.range.0 >= a
                && o.span.range.1 <= b
                && db.def_loc(o.con).is_some_and(|l| {
                    l.name.as_str() == want && db.module_name(l.module) == "Sky.Http.Server"
                })
        })
    };
    let mut out = Vec::new();
    let tree = db.module_parse(m).tree();
    for decl in tree.decls() {
        let ast::Decl::TypeAnno(a) = decl else {
            continue;
        };
        let (Some(name), Some(mut t)) = (a.name(), a.ty()) else {
            continue;
        };
        let mut positions = Vec::new();
        let mut i = 0;
        loop {
            if let ast::Type::Fun(f) = &t {
                let kids: Vec<ast::Type> =
                    f.syntax().children().filter_map(ast::Type::cast).collect();
                let (Some(from), Some(to)) = (kids.first(), kids.get(1)) else {
                    break;
                };
                if server_type(from, "Request") {
                    positions.push(i);
                }
                i += 1;
                t = to.clone();
            } else {
                if server_type(&t, "Handler") {
                    positions.push(i);
                }
                break;
            }
        }
        if !positions.is_empty() {
            out.push((name.text().to_string(), positions));
        }
    }
    out
}

/// `e` starts with a literal path on this site (`"/notes?id=" ++ id`):
/// a literal that starts with one `/` and is not `//` or `/\\`.
fn local_path(cx: &Cx, e: ExprId, depth: usize) -> bool {
    if depth > 8 {
        return false;
    }
    match &cx.body.exprs[e] {
        Expr::Binop { op, lhs, .. } if op.as_str() == "++" => local_path(cx, *lhs, depth + 1),
        Expr::Str(s) => {
            let s = s.as_ref();
            s.starts_with('/') && !s.starts_with("//") && !s.starts_with("/\\")
        }
        Expr::Var(Res::Local(l)) => cx
            .let_bodies
            .get(l)
            .is_some_and(|b| local_path(cx, *b, depth + 1)),
        _ => false,
    }
}

/// The string literal `e` stands for (through `let` names).
fn literal(cx: &Cx, e: ExprId, depth: usize) -> Option<String> {
    match &cx.body.exprs[e] {
        Expr::Str(s) => Some(s.to_string()),
        Expr::Var(Res::Local(l)) if depth < 8 => cx
            .let_bodies
            .get(l)
            .and_then(|b| literal(cx, *b, depth + 1)),
        _ => None,
    }
}

fn short(module: &str) -> &str {
    module.rsplit('.').next().unwrap_or(module)
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn is_shell(lit: &str) -> bool {
    let base = lit.trim().rsplit(['/', '\\']).next().unwrap_or("");
    catalogue::SHELLS.contains(&base.to_ascii_lowercase().as_str())
}

/// `(head, args)` of a call, with pipes and nested calls flattened:
/// `x |> f a` is `f a x`, `f <| x` is `f x`, `(f a) b` is `f a b`.
pub(crate) fn flatten(body: &Body, e: ExprId) -> Option<(ExprId, Vec<ExprId>)> {
    match &body.exprs[e] {
        Expr::Call(f, args) => {
            let (head, mut all) = callee(body, *f);
            all.extend(args.iter().copied());
            Some((head, all))
        }
        Expr::Binop { op, lhs, rhs, .. } if op.as_str() == "|>" => {
            let (head, mut all) = callee(body, *rhs);
            all.push(*lhs);
            Some((head, all))
        }
        Expr::Binop { op, lhs, rhs, .. } if op.as_str() == "<|" => {
            let (head, mut all) = callee(body, *lhs);
            all.push(*rhs);
            Some((head, all))
        }
        _ => None,
    }
}

fn callee(body: &Body, f: ExprId) -> (ExprId, Vec<ExprId>) {
    match flatten(body, f) {
        Some(x) => x,
        None => (f, Vec::new()),
    }
}

/// Whether `e` references one of `locals`.
fn mentions(body: &Body, e: ExprId, locals: &HashSet<LocalId>) -> bool {
    if locals.is_empty() {
        return false;
    }
    let mut hit = false;
    walk(body, e, &mut |x| {
        if let Expr::Var(Res::Local(l)) = &body.exprs[x] {
            if locals.contains(l) {
                hit = true;
            }
        }
    });
    hit
}

/// The locals pattern `p` binds.
fn binders(body: &Body, p: PatId, f: &mut dyn FnMut(LocalId)) {
    match &body.pats[p] {
        Pattern::Var(l) => f(*l),
        Pattern::Alias(q, l) => {
            f(*l);
            binders(body, *q, f);
        }
        Pattern::Record(fields) => {
            for (_, l) in fields {
                f(*l);
            }
        }
        Pattern::Tuple(xs) | Pattern::List(xs) => {
            for x in xs {
                binders(body, *x, f);
            }
        }
        Pattern::Cons(a, b) => {
            binders(body, *a, f);
            binders(body, *b, f);
        }
        Pattern::Ctor { args, .. } => {
            for x in args {
                binders(body, *x, f);
            }
        }
        _ => {}
    }
}

fn last(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// Whether a value of type `t` can carry text.
pub(super) fn carries(t: &Ty) -> bool {
    base::ensure_stack(|| match t {
        Ty::Unit => false,
        Ty::App(n, args) => match last(n.as_str()) {
            "Int" | "Float" | "Bool" | "Char" | "Order" | "Error" | "Never" => false,
            // Typed views escape every text they hold. Raw HTML enters only
            // through `Html.raw`, which is a sink.
            "Html" | "Element" | "Attribute" => false,
            "String" => true,
            "Maybe" | "List" | "Result" | "Dict" | "Set" | "Array" | "Task" => {
                args.iter().any(carries)
            }
            _ => true,
        },
        Ty::Record(fields, _) => fields.iter().any(|(_, t)| carries(t)),
        Ty::Tuple(xs) => xs.iter().any(carries),
        Ty::Fun(..) | Ty::Var(_) | Ty::Error => true,
    })
}

/// A stdlib effect: `Task …`, `Cmd …` or `Sub …`.
fn is_effect(t: &Ty) -> bool {
    matches!(t, Ty::App(n, _) if matches!(last(n.as_str()), "Task" | "Cmd" | "Sub"))
}

const REQUEST_FIELDS: &[&str] = &["body", "cookies", "headers", "method", "path", "query"];

/// The `Sky.Http.Server.Request` record.
fn is_request(t: &Ty) -> bool {
    match t {
        Ty::Record(fields, _) => REQUEST_FIELDS
            .iter()
            .all(|f| fields.iter().any(|(n, _)| n.as_str() == *f)),
        Ty::App(n, _) => n.as_str() == "Sky.Http.Server.Request",
        _ => false,
    }
}

/// The `Sky.Http.Server.Upload` record.
fn is_upload(t: &Ty) -> bool {
    match t {
        Ty::Record(fields, _) => ["filename", "contentType", "size", "path"]
            .iter()
            .all(|f| fields.iter().any(|(n, _)| n.as_str() == *f)),
        _ => false,
    }
}

/// The parameter positions of function type `t` that are request records.
fn request_positions(t: &Ty) -> Vec<usize> {
    let mut out = Vec::new();
    let mut t = t;
    let mut i = 0;
    while let Ty::Fun(a, b) = t {
        if is_request(a) {
            out.push(i);
        }
        i += 1;
        t = b;
    }
    out
}

/// Visit `e` and every sub-expression of it.
pub(super) fn walk(body: &Body, e: ExprId, f: &mut dyn FnMut(ExprId)) {
    base::ensure_stack(|| {
        f(e);
        match &body.exprs[e] {
            Expr::List(xs) | Expr::Tuple(xs) => {
                for x in xs {
                    walk(body, *x, f);
                }
            }
            Expr::Record(fields) => {
                for (_, x) in fields {
                    walk(body, *x, f);
                }
            }
            Expr::Update { base, fields } => {
                walk(body, *base, f);
                for (_, x) in fields {
                    walk(body, *x, f);
                }
            }
            Expr::Negate(x) | Expr::Access(x, _) => walk(body, *x, f),
            Expr::Lambda { body: b, .. } => walk(body, *b, f),
            Expr::Call(callee, args) => {
                walk(body, *callee, f);
                for a in args {
                    walk(body, *a, f);
                }
            }
            Expr::Binop { lhs, rhs, .. } => {
                walk(body, *lhs, f);
                walk(body, *rhs, f);
            }
            Expr::If { arms, els } => {
                for (c, t) in arms {
                    walk(body, *c, f);
                    walk(body, *t, f);
                }
                walk(body, *els, f);
            }
            Expr::Let { defs, body: b } => {
                for d in defs {
                    walk(body, d.body, f);
                }
                walk(body, *b, f);
            }
            Expr::Case { subject, branches } => {
                walk(body, *subject, f);
                for br in branches {
                    walk(body, br.body, f);
                }
            }
            Expr::Int(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Chr(_)
            | Expr::Bool(_)
            | Expr::Unit
            | Expr::Var(_)
            | Expr::Accessor(_)
            | Expr::Error => {}
        }
    })
}
