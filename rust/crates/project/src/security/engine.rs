//! The taint analysis of `sky check --security`.
//!
//! A value's taint is a set of origins: a source (an HTTP request record, a
//! message payload the page fills in, the text of a `Secret`) or a part of a
//! parameter of the definition being analysed (`Param(i, path)`: the whole
//! parameter, or a field or tuple part of it). Each project definition is
//! analysed with its parameters as symbolic origins, which gives its summary:
//! the parameter parts (and sources) its result carries, and the sinks each
//! parameter part reaches. A call of a project definition applies the
//! callee's summary to its arguments, so a helper is analysed like inline
//! code: each argument keeps its own taint, its own tuple parts and record
//! fields, and its own literal prefix (`go ("/static/" ++ x)` with `go to =
//! Server.redirect to` is a local redirect).
//!
//! A value is shaped ([`Val`]): a tuple keeps the taint of each part, and a
//! record the taint of each field, through `let` and `case` destructuring and
//! through the results of project functions. So `( sql, params ) = search q`
//! taints only `params` when only the parameter list holds user text.
//!
//! The summaries are computed with a worklist: each definition is analysed
//! once, callees first, and again only when the summary of a definition it
//! references grows. A summary compares without its call path, so a
//! recursion that only makes a path longer ends at once.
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
//! * A one-way digest ([`catalogue::DIGESTS`]) ends the taint of a secret:
//!   `Crypto.sha256 (Secret.reveal t)` is not the secret. Untrusted data stays
//!   untrusted through it.
//!
//! A function value that a project function receives and calls is not
//! followed (its call has no visible callee).

use super::catalogue::{self, Catalogue, Sink, When};
use super::{Finding, Sources, Step};
use base::{DefId, ModuleId};
use hir::{Body, Expr, ExprId, LocalId, PatId, Pattern, Res};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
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

/// One step into a value: a record field or a tuple part.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Seg {
    Field(String),
    Index(usize),
}

/// A part of a parameter: the steps into it, and whether the taint of a
/// secret has been dropped on the way (a digest).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Proj {
    segs: Vec<Seg>,
    no_secret: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Origin {
    Src(usize),
    /// Parameter `i`, the part [`Engine::projs`]`[p]` of it.
    Param(usize, u32),
    /// The data of part `p` of parameter `i`, somewhere inside the value: a
    /// part of a tuple or a record that was flattened. A field read does not
    /// step into it, because the value is no longer that part.
    Whole(usize, u32),
}

/// `o` as data somewhere inside a flattened value.
fn frozen(o: Origin) -> Origin {
    match o {
        Origin::Param(i, p) => Origin::Whole(i, p),
        other => other,
    }
}

type Taint = BTreeSet<Origin>;

/// The taint of a value, by its shape.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Val {
    /// The same taint in every part.
    Flat(Taint),
    /// A tuple: the taint of each part.
    Tuple(Vec<Val>),
    /// A record: the taint of each field named, and `rest`, the taint of
    /// every other field (as of a part of `Flat(rest)`).
    Record(BTreeMap<String, Val>, Taint),
}

impl Default for Val {
    fn default() -> Self {
        Val::Flat(Taint::new())
    }
}

impl Val {
    fn of(t: Taint) -> Val {
        Val::Flat(t)
    }

    /// Every origin of every part.
    fn flat(&self) -> Taint {
        let mut out = Taint::new();
        self.flat_into(&mut out);
        out
    }

    /// The origins of the parts of a tuple or a record are frozen
    /// ([`Origin::Whole`]): once flattened, a parameter part no longer
    /// stands for the value itself, so a later field read must not step
    /// into it (`{ l1 = { l2 = p } }` flattened, then `.l1`, is not `p.l1`).
    fn flat_into(&self, out: &mut Taint) {
        match self {
            Val::Flat(t) => out.extend(t.iter().copied()),
            Val::Tuple(xs) => {
                let mut inner = Taint::new();
                xs.iter().for_each(|x| x.flat_into(&mut inner));
                out.extend(inner.into_iter().map(frozen));
            }
            Val::Record(fs, rest) => {
                let mut inner: Taint = rest.clone();
                fs.values().for_each(|x| x.flat_into(&mut inner));
                out.extend(inner.into_iter().map(frozen));
            }
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            Val::Flat(t) => t.is_empty(),
            Val::Tuple(xs) => xs.iter().all(Val::is_empty),
            Val::Record(fs, rest) => rest.is_empty() && fs.values().all(Val::is_empty),
        }
    }

    fn size(&self) -> usize {
        match self {
            Val::Flat(_) => 1,
            Val::Tuple(xs) => 1 + xs.iter().map(Val::size).sum::<usize>(),
            Val::Record(fs, _) => 1 + fs.values().map(Val::size).sum::<usize>(),
        }
    }

    fn depth(&self) -> usize {
        match self {
            Val::Flat(_) => 0,
            Val::Tuple(xs) => 1 + xs.iter().map(Val::depth).max().unwrap_or(0),
            Val::Record(fs, _) => 1 + fs.values().map(Val::depth).max().unwrap_or(0),
        }
    }

    /// The value with its nesting bounded, so a summary stays finite.
    fn capped(self) -> Val {
        if self.depth() > MAX_SHAPE || self.size() > MAX_NODES {
            Val::Flat(self.flat())
        } else {
            self
        }
    }

    /// The value with every parameter origin removed.
    fn sources_only(&self) -> Val {
        self.map_taint(&mut |t| {
            t.iter()
                .filter(|o| matches!(o, Origin::Src(_)))
                .copied()
                .collect()
        })
    }

    fn map_taint(&self, f: &mut dyn FnMut(&Taint) -> Taint) -> Val {
        match self {
            Val::Flat(t) => Val::Flat(f(t)),
            Val::Tuple(xs) => Val::Tuple(xs.iter().map(|x| x.map_taint(f)).collect()),
            Val::Record(fs, rest) => Val::Record(
                fs.iter()
                    .map(|(k, x)| (k.clone(), x.map_taint(f)))
                    .collect(),
                f(rest),
            ),
        }
    }
}

/// A sink inside a definition: where, and which rule.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Site {
    rule: &'static str,
    what: &'static str,
    callee: String,
    module: ModuleId,
    range: (u32, u32),
    def: DefId,
    /// The sink's exemption (a literal local path first) depends on the
    /// value of this parameter: the caller decides.
    defer: Option<usize>,
}

/// A call site on the way from a parameter to a sink.
type Via = Vec<(ModuleId, (u32, u32), String)>;

#[derive(Clone, Debug, Default)]
struct Summary {
    /// The origins the result carries, by part.
    ret: Val,
    /// The parameter part (or, at a deferred site, the source) reaches the
    /// sink, through these calls.
    sinks: BTreeMap<(Origin, Site), Via>,
}

impl Summary {
    /// Equal but for the call paths.
    fn same(&self, other: &Summary) -> bool {
        self.ret == other.ret
            && self.sinks.len() == other.sinks.len()
            && self.sinks.keys().eq(other.sinks.keys())
    }
}

/// A local function (`let f x = …`, or `let f = \x -> …`).
#[derive(Clone)]
struct LetFn {
    params: Vec<PatId>,
    body: ExprId,
}

/// What a type allows, read once per type of a definition.
#[derive(Clone, Copy)]
struct Facts {
    carries: bool,
    /// A tuple or a record (or a `Task`, `Maybe` or `Result` of one, or a
    /// type variable): a value of the type keeps a shape.
    shaped: bool,
    fun: bool,
    effect: bool,
}

/// A project definition, loaded once.
struct DefData {
    module: ModuleId,
    body: Rc<ty::ElaboratedBody>,
    types: Arc<ty::BodyTypes>,
    /// The project definitions its body references.
    deps: Vec<DefId>,
    /// The definition references `Http.publicOnly`.
    public_only: bool,
    params: usize,
    /// A constant whose body is a string literal.
    literal: Option<String>,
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
    data: HashMap<DefId, DefData>,
    facts: HashMap<DefId, ty::TypeMemo<Facts>>,
    summaries: HashMap<DefId, Rc<Summary>>,
    /// The parameters of a definition that are HTTP request records.
    request_params: HashMap<DefId, BTreeSet<usize>>,
    /// Constructors the page fills in.
    page_ctors: HashSet<DefId>,
    /// Each custom type declared in the project: its type variables and the
    /// payload types of its constructors.
    unions: Rc<Unions>,
    /// The program has no page (a terminal target): no page sources.
    no_page: bool,
    /// The program refuses private addresses for every request.
    public_egress: bool,
    sources: Vec<Source>,
    source_ids: HashMap<Source, usize>,
    projs: Vec<Proj>,
    proj_ids: HashMap<Proj, u32>,
    findings: BTreeMap<(Site, usize), Finding>,
}

/// The per-definition state of one analysis pass.
struct Cx<'b> {
    module: ModuleId,
    def: DefId,
    body: &'b Body,
    types: &'b ty::BodyTypes,
    facts: ty::TypeMemo<Facts>,
    /// The custom types of the project ([`Engine::unions`]).
    unions: Rc<Unions>,
    env: HashMap<LocalId, Val>,
    letfns: HashMap<LocalId, LetFn>,
    /// The expression each plain `let` binder (or parameter of a local
    /// function at the call being followed) stands for, to read a literal.
    let_bodies: HashMap<LocalId, ExprId>,
    /// The position of each parameter of the definition bound by a name.
    param_locals: HashMap<LocalId, usize>,
    /// A `let` name bound to a stdlib function partly applied
    /// (`run = Db.execRaw db`): its head and arguments.
    partials: HashMap<LocalId, (ExprId, String, String, Vec<ExprId>)>,
    /// The result of a local function at a call site, by the arguments.
    /// The literal the condition of a sink reads is the root expression of
    /// each argument, so it is part of the key.
    inline_memo: HashMap<(ExprId, Vec<Val>, Vec<ExprId>), Val>,
    summary: Summary,
    /// The definition references `Http.publicOnly`.
    public_only: bool,
    depth: usize,
}

impl Cx<'_> {
    fn expr_facts(&mut self, e: ExprId) -> Option<Facts> {
        let unions = &self.unions;
        self.facts.expr(self.types, e, |t| facts_of(t, unions))
    }

    fn local_carries(&mut self, l: LocalId) -> bool {
        let unions = &self.unions;
        self.facts
            .local(self.types, l, |t| facts_of(t, unions))
            .is_none_or(|f| f.carries)
    }
}

/// The facts of a type the analysis reads, computed once per distinct type.
fn facts_of(t: &Ty, unions: &Unions) -> Facts {
    Facts {
        carries: carries_in(t, unions, &mut Vec::new()),
        shaped: shaped(t),
        fun: matches!(t, Ty::Fun(..)),
        effect: is_effect(t),
    }
}

/// How the target of a redirect starts.
enum Lead {
    /// With a literal path on this site.
    Local,
    /// With parameter `i` of the definition.
    Param(usize),
    Other,
}

/// Whether a sink fires.
enum Cond {
    Fire,
    Skip,
    /// The caller decides, by the value of parameter `i`.
    Defer(usize),
}

/// The nesting of a shaped value kept.
const MAX_SHAPE: usize = 4;
/// The parts of a shaped value kept.
const MAX_NODES: usize = 128;
/// The parts of one parameter a taint names before it names the whole.
const MAX_PARTS: usize = 8;
/// The steps into a parameter kept.
const MAX_PATH: usize = 4;
/// The analyses of one definition, at most.
const MAX_VISITS: usize = 32;
const MAX_INLINE: usize = 6;
const MAX_VIA: usize = 16;

impl<'a> Engine<'a> {
    pub(crate) fn new(
        db: &'a dyn TyDb,
        project: &[ModuleId],
        src: &'a Sources<'a>,
        cat: &'a Catalogue,
        no_page: bool,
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
        let root = Proj {
            segs: Vec::new(),
            no_secret: false,
        };
        Engine {
            db,
            project: project.iter().copied().collect(),
            src,
            cat,
            defs,
            data: HashMap::new(),
            facts: HashMap::new(),
            summaries: HashMap::new(),
            request_params: HashMap::new(),
            page_ctors: HashSet::new(),
            unions: Rc::new(union_payloads(db, project)),
            no_page,
            public_egress: false,
            sources: Vec::new(),
            source_ids: HashMap::new(),
            projs: vec![root.clone()],
            proj_ids: [(root, 0)].into_iter().collect(),
            findings: BTreeMap::new(),
        }
    }

    pub(crate) fn run(mut self) -> Output {
        self.load();
        self.prepass();
        let order = self.callees_first();
        let mut users: HashMap<DefId, Vec<DefId>> = HashMap::new();
        for d in &order {
            for dep in &self.data[d].deps {
                users.entry(*dep).or_default().push(*d);
            }
        }
        let mut queue: VecDeque<DefId> = order.iter().copied().collect();
        let mut queued: HashSet<DefId> = order.iter().copied().collect();
        let mut visits: HashMap<DefId, usize> = HashMap::new();
        while let Some(d) = queue.pop_front() {
            queued.remove(&d);
            *visits.entry(d).or_default() += 1;
            let s = self.analyse_def(d);
            let changed = match self.summaries.get(&d) {
                Some(old) => !old.same(&s),
                None => true,
            };
            if !changed {
                continue;
            }
            self.summaries.insert(d, Rc::new(s));
            for u in users.get(&d).into_iter().flatten() {
                if visits.get(u).copied().unwrap_or(0) < MAX_VISITS && queued.insert(*u) {
                    queue.push_back(*u);
                }
            }
        }
        Output {
            findings: self.findings.into_values().collect(),
            definitions: order.len(),
        }
    }

    /// Every definition with a body, loaded once.
    fn load(&mut self) {
        let defs = self.defs.clone();
        for (m, d) in defs {
            let Some(body) = self.db.elaborated_body_of(m, d) else {
                continue;
            };
            let Some(root) = body.root else { continue };
            let types = self.db.body_types_of(m, d);
            let mut deps = BTreeSet::new();
            let mut public_only = false;
            walk(&body, root, &mut |e| {
                if let Expr::Var(Res::Def(r)) = &body.exprs[e] {
                    if let Some(loc) = self.db.def_loc(*r) {
                        if self.project.contains(&loc.module) {
                            if *r != d {
                                deps.insert(*r);
                            }
                        } else {
                            let module = self.db.module_name(loc.module);
                            let (pm, pn) = catalogue::PUBLIC_ONLY;
                            if catalogue::same(module, loc.name.as_str(), pm, pn) {
                                public_only = true;
                            }
                        }
                    }
                }
            });
            let literal = match &body.exprs[root] {
                Expr::Str(s) if body.params.is_empty() => Some(s.to_string()),
                _ => None,
            };
            let params = body.params.len();
            self.data.insert(
                d,
                DefData {
                    module: m,
                    body: Rc::new(body),
                    types,
                    deps: deps.into_iter().collect(),
                    public_only,
                    params,
                    literal,
                },
            );
        }
    }

    /// The definitions, each after the definitions it references (a cycle in
    /// source order).
    fn callees_first(&self) -> Vec<DefId> {
        let mut out = Vec::new();
        let mut done: HashSet<DefId> = HashSet::new();
        for (_, start) in &self.defs {
            if !self.data.contains_key(start) || done.contains(start) {
                continue;
            }
            done.insert(*start);
            let mut stack: Vec<(DefId, usize)> = vec![(*start, 0)];
            while let Some((d, i)) = stack.pop() {
                let deps = &self.data[&d].deps;
                if let Some(next) = deps.get(i) {
                    stack.push((d, i + 1));
                    if self.data.contains_key(next) && done.insert(*next) {
                        stack.push((*next, 0));
                    }
                } else {
                    out.push(d);
                }
            }
        }
        out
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
        // The message types of the page: `msg` of every `Html msg`,
        // `Element msg` and `Attribute msg` the program builds. A program
        // with no page has none.
        let mut page_msgs: HashSet<String> = HashSet::new();
        let mut open_msgs = false;
        let ids: Vec<DefId> = self.defs.iter().map(|(_, d)| *d).collect();
        if !self.no_page {
            for d in &ids {
                let Some(dd) = self.data.get(d) else { continue };
                let mut seen: ty::TypeMemo<()> = ty::TypeMemo::default();
                let root = dd.body.root.expect("loaded with a root");
                let mut firsts = Vec::new();
                walk(&dd.body, root, &mut |e| {
                    if seen.first_expr(&dd.types, e, ()) {
                        firsts.push(e);
                    }
                });
                for e in firsts {
                    if let Some(t) = dd.types.expr(e) {
                        msg_types(&t, &mut page_msgs, &mut open_msgs, 0);
                    }
                }
            }
        }
        let page = (page_msgs, open_msgs);
        for d in &ids {
            let Some(dd) = self.data.get(d) else { continue };
            let body = dd.body.clone();
            let types = dd.types.clone();
            let root = body.root.expect("loaded with a root");
            if let Some(sig) = types.signature() {
                for i in request_positions(&sig) {
                    self.request_params.entry(*d).or_default().insert(i);
                }
            }
            let mut sites = Vec::new();
            walk(&body, root, &mut |e| sites.push(e));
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
                    Expr::Call(..) | Expr::Binop { .. } if !page.0.is_empty() || page.1 => {
                        let Some((head, args)) = flatten(&body, e) else {
                            continue;
                        };
                        if self.is_page_call(&body, head) {
                            for a in args {
                                self.mark_page_ctors(
                                    &body,
                                    &types,
                                    &page,
                                    a,
                                    &HashSet::new(),
                                    false,
                                );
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

    /// A constructor the page can build: one of the project's own, of a
    /// message type of the page. `Just`, `Ok` and the other stdlib
    /// constructors never are.
    fn page_ctor(
        &self,
        types: &ty::BodyTypes,
        page_msgs: &(HashSet<String>, bool),
        c: &hir::CtorRef,
        at: ExprId,
    ) -> bool {
        let own = self
            .db
            .def_loc(c.def)
            .is_some_and(|l| self.project.contains(&l.module));
        if !own {
            return false;
        }
        let Some(mut t) = types.expr(at) else {
            return false;
        };
        while let Ty::Fun(_, r) = &t {
            let next = (**r).clone();
            t = next;
        }
        // With no message type known and a view whose message type is open
        // (unannotated), any constructor of the project may be one.
        (page_msgs.0.is_empty() && page_msgs.1)
            || matches!(&t, Ty::App(n, _) if page_msgs.0.contains(n.as_str()))
    }

    /// Mark the constructors in `e` that the page fills in: one given
    /// unapplied (or partly applied), or applied in a lambda to the lambda's
    /// own parameter.
    fn mark_page_ctors(
        &mut self,
        body: &Body,
        types: &ty::BodyTypes,
        page_msgs: &(HashSet<String>, bool),
        e: ExprId,
        lambda: &HashSet<LocalId>,
        callee: bool,
    ) {
        base::ensure_stack(|| match &body.exprs[e] {
            Expr::Var(Res::Ctor(c))
                if c.arity > 0 && !callee && self.page_ctor(types, page_msgs, c, e) =>
            {
                self.page_ctors.insert(c.def);
            }
            Expr::Call(f, args) => {
                if let Expr::Var(Res::Ctor(c)) = &body.exprs[*f] {
                    let uses_param = args.iter().any(|a| mentions(body, *a, lambda));
                    if (uses_param || args.len() < c.arity as usize)
                        && self.page_ctor(types, page_msgs, c, *f)
                    {
                        self.page_ctors.insert(c.def);
                    }
                }
                self.mark_page_ctors(body, types, page_msgs, *f, lambda, true);
                for a in args {
                    self.mark_page_ctors(body, types, page_msgs, *a, lambda, false);
                }
            }
            Expr::Lambda { params, body: b } => {
                let mut inner = lambda.clone();
                for p in params {
                    binders(body, *p, &mut |l| {
                        inner.insert(l);
                    });
                }
                self.mark_page_ctors(body, types, page_msgs, *b, &inner, false);
            }
            Expr::Record(fields) => {
                for (_, x) in fields {
                    self.mark_page_ctors(body, types, page_msgs, *x, lambda, false);
                }
            }
            Expr::List(xs) | Expr::Tuple(xs) => {
                for x in xs {
                    self.mark_page_ctors(body, types, page_msgs, *x, lambda, false);
                }
            }
            Expr::Binop { lhs, rhs, .. } => {
                self.mark_page_ctors(body, types, page_msgs, *lhs, lambda, false);
                self.mark_page_ctors(body, types, page_msgs, *rhs, lambda, false);
            }
            _ => {}
        })
    }

    // ── Shaped values ──────────────────────────────────────────────────────

    fn proj_id(&mut self, p: Proj) -> u32 {
        if let Some(i) = self.proj_ids.get(&p) {
            return *i;
        }
        let i = self.projs.len() as u32;
        self.projs.push(p.clone());
        self.proj_ids.insert(p, i);
        i
    }

    /// The origin of part `seg` of a value of origin `o`.
    fn step(&mut self, o: Origin, seg: &Seg) -> Origin {
        match o {
            Origin::Src(_) | Origin::Whole(..) => o,
            Origin::Param(i, p) => {
                let cur = &self.projs[p as usize];
                if cur.segs.len() >= MAX_PATH {
                    return o;
                }
                let mut next = cur.clone();
                next.segs.push(seg.clone());
                Origin::Param(i, self.proj_id(next))
            }
        }
    }

    fn step_taint(&mut self, t: &Taint, seg: &Seg) -> Taint {
        t.iter().map(|o| self.step(*o, seg)).collect()
    }

    /// Part `seg` of `v`.
    fn project(&mut self, v: &Val, seg: &Seg) -> Val {
        match (v, seg) {
            (Val::Flat(t), _) => Val::Flat(self.step_taint(t, seg)),
            (Val::Tuple(xs), Seg::Index(k)) => match xs.get(*k) {
                Some(x) => x.clone(),
                None => Val::Flat(v.flat()),
            },
            (Val::Record(fs, rest), Seg::Field(f)) => match fs.get(f) {
                Some(x) => x.clone(),
                None => Val::Flat(self.step_taint(rest, seg)),
            },
            _ => Val::Flat(v.flat()),
        }
    }

    /// The least value that covers both.
    fn join(&mut self, a: Val, b: Val) -> Val {
        if a.is_empty() {
            return b;
        }
        if b.is_empty() {
            return a;
        }
        match (a, b) {
            (Val::Flat(mut x), Val::Flat(y)) => {
                x.extend(y);
                Val::Flat(x)
            }
            (Val::Tuple(xs), Val::Tuple(ys)) if xs.len() == ys.len() => Val::Tuple(
                xs.into_iter()
                    .zip(ys)
                    .map(|(x, y)| self.join(x, y))
                    .collect(),
            ),
            (Val::Flat(t), Val::Tuple(xs)) | (Val::Tuple(xs), Val::Flat(t)) => {
                let flat = Val::Flat(t);
                let mut out = Vec::with_capacity(xs.len());
                for (k, x) in xs.into_iter().enumerate() {
                    let p = self.project(&flat, &Seg::Index(k));
                    out.push(self.join(x, p));
                }
                Val::Tuple(out)
            }
            (Val::Flat(t), Val::Record(fs, rest)) | (Val::Record(fs, rest), Val::Flat(t)) => {
                let flat = Val::Flat(t.clone());
                let mut out = BTreeMap::new();
                for (k, x) in fs {
                    let p = self.project(&flat, &Seg::Field(k.clone()));
                    let j = self.join(x, p);
                    out.insert(k, j);
                }
                let mut rest = rest;
                rest.extend(t);
                Val::Record(out, rest)
            }
            (Val::Record(fa, ra), Val::Record(fb, rb)) => {
                let (va, vb) = (Val::Flat(ra.clone()), Val::Flat(rb.clone()));
                let keys: BTreeSet<String> = fa.keys().chain(fb.keys()).cloned().collect();
                let mut out = BTreeMap::new();
                for k in keys {
                    let seg = Seg::Field(k.clone());
                    let x = match fa.get(&k) {
                        Some(x) => x.clone(),
                        None => self.project(&va, &seg),
                    };
                    let y = match fb.get(&k) {
                        Some(y) => y.clone(),
                        None => self.project(&vb, &seg),
                    };
                    let j = self.join(x, y);
                    out.insert(k, j);
                }
                let mut rest = ra;
                rest.extend(rb);
                Val::Record(out, rest)
            }
            (a, b) => {
                let mut t = a.flat();
                t.extend(b.flat());
                Val::Flat(t)
            }
        }
    }

    /// `v` with the taint of every secret dropped (a one-way digest).
    fn no_secret(&mut self, v: &Val) -> Val {
        let mut f = |t: &Taint| -> Taint {
            t.iter()
                .filter_map(|o| match o {
                    Origin::Src(s) => (self.sources[*s].kind != Kind::Secret).then_some(*o),
                    Origin::Param(i, p) => {
                        let mut q = self.projs[*p as usize].clone();
                        q.no_secret = true;
                        Some(Origin::Param(*i, self.proj_id(q)))
                    }
                    Origin::Whole(i, p) => {
                        let mut q = self.projs[*p as usize].clone();
                        q.no_secret = true;
                        Some(Origin::Whole(*i, self.proj_id(q)))
                    }
                })
                .collect()
        };
        v.map_taint(&mut f)
    }

    /// The part `p` of the argument value `arg`.
    fn resolve(&mut self, arg: &Val, p: u32) -> Val {
        if p == 0 {
            return arg.clone();
        }
        let proj = self.projs[p as usize].clone();
        let mut v = match proj.segs.first() {
            Some(seg) => self.project(arg, seg),
            None => arg.clone(),
        };
        for seg in proj.segs.iter().skip(1) {
            v = self.project(&v, seg);
        }
        if proj.no_secret {
            v = self.no_secret(&v);
        }
        v
    }

    /// `ret` of a summary with each parameter part replaced by the argument's.
    fn subst(&mut self, ret: &Val, args: &[Val]) -> Val {
        match ret {
            Val::Flat(t) => self.subst_taint(t, args),
            Val::Tuple(xs) => {
                let mut out = Vec::with_capacity(xs.len());
                for x in xs {
                    out.push(self.subst(x, args));
                }
                Val::Tuple(out)
            }
            Val::Record(fs, rest) => {
                let mut out = BTreeMap::new();
                for (k, x) in fs {
                    let v = self.subst(x, args);
                    out.insert(k.clone(), v);
                }
                let rest = self.subst_taint(rest, args).flat();
                Val::Record(out, rest)
            }
        }
    }

    fn subst_taint(&mut self, t: &Taint, args: &[Val]) -> Val {
        // One parameter part keeps the shape of the argument (`f x = x`).
        // Several are text built from them: their shapes do not combine.
        let params = t
            .iter()
            .filter(|o| matches!(o, Origin::Param(..) | Origin::Whole(..)))
            .count();
        let mut out = Val::default();
        let mut srcs = Taint::new();
        for o in t {
            match o {
                Origin::Src(_) => {
                    srcs.insert(*o);
                }
                Origin::Param(i, p) => {
                    if let Some(a) = args.get(*i) {
                        let v = self.resolve(a, *p);
                        let v = if params > 1 { Val::Flat(v.flat()) } else { v };
                        out = self.join(out, v);
                    }
                }
                Origin::Whole(i, p) => {
                    if let Some(a) = args.get(*i) {
                        let v = self.resolve(a, *p);
                        let v = Val::Flat(v.flat().into_iter().map(frozen).collect());
                        out = self.join(out, v);
                    }
                }
            }
        }
        self.join(out, Val::Flat(srcs))
    }

    // ── One definition ─────────────────────────────────────────────────────

    fn analyse_def(&mut self, d: DefId) -> Summary {
        let dd = &self.data[&d];
        let (m, body, types, public_only) =
            (dd.module, dd.body.clone(), dd.types.clone(), dd.public_only);
        let body: &Body = &body;
        let root = body.root.expect("loaded with a root");
        let mut param_locals = HashMap::new();
        for (i, p) in body.params.iter().enumerate() {
            if let Pattern::Var(l) = &body.pats[*p] {
                param_locals.insert(*l, i);
            }
        }
        let mut cx = Cx {
            module: m,
            def: d,
            body,
            types: &types,
            facts: self.facts.remove(&d).unwrap_or_default(),
            unions: self.unions.clone(),
            env: HashMap::new(),
            letfns: HashMap::new(),
            let_bodies: HashMap::new(),
            param_locals,
            partials: HashMap::new(),
            inline_memo: HashMap::new(),
            summary: Summary::default(),
            public_only,
            depth: 0,
        };
        let request = self.request_params.get(&d).cloned().unwrap_or_default();
        for (i, p) in body.params.iter().enumerate() {
            let mut t: Taint = [Origin::Param(i, 0)].into_iter().collect();
            if request.contains(&i) {
                let range = body.pat_span(*p).map(|s| s.range).unwrap_or((0, 0));
                t.insert(self.source(Kind::Request, m, range));
            }
            self.bind(&mut cx, *p, &Val::of(t), false);
        }
        let r = self.eval(&mut cx, root);
        cx.summary.ret = r.capped();
        self.facts.insert(d, std::mem::take(&mut cx.facts));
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

    /// `v`, or nothing when the type of `e` cannot carry text.
    fn filter(&self, cx: &mut Cx, e: ExprId, v: Val) -> Val {
        let v = match cx.expr_facts(e) {
            Some(f) if !f.carries => return Val::default(),
            Some(f) if !f.shaped && !matches!(v, Val::Flat(_)) => Val::Flat(v.flat()),
            _ => v,
        };
        self.normal(v)
    }

    /// `v` with each taint in normal form ([`Engine::normalise`]).
    fn normal(&self, v: Val) -> Val {
        match v {
            Val::Flat(mut t) => {
                self.normalise(&mut t);
                Val::Flat(t)
            }
            other => other.map_taint(&mut |t| {
                let mut t = t.clone();
                self.normalise(&mut t);
                t
            }),
        }
    }

    /// Keep a taint small: a part of a parameter is dropped when a part that
    /// holds it is there too (`p` holds `p.name`), and more than
    /// [`MAX_PARTS`] parts of one parameter become the whole parameter. Both
    /// only widen the taint.
    fn normalise(&self, t: &mut Taint) {
        let mut by_param: BTreeMap<usize, Vec<u32>> = BTreeMap::new();
        for o in t.iter() {
            // A frozen part is left as it is: it cannot widen to a part
            // that a field read steps into.
            if let Origin::Param(i, p) = o {
                by_param.entry(*i).or_default().push(*p);
            }
        }
        if by_param.values().all(|parts| parts.len() < 2) {
            return;
        }
        for (i, parts) in by_param {
            if parts.len() < 2 {
                continue;
            }
            if parts.contains(&0) {
                for p in &parts {
                    t.remove(&Origin::Param(i, *p));
                }
                t.insert(Origin::Param(i, 0));
                continue;
            }
            // Too many parts: the data of the whole parameter, somewhere in
            // the value. Not `Param(i, 0)`, which a field read would step
            // into as if the value were the parameter itself.
            if parts.len() > MAX_PARTS {
                for p in &parts {
                    t.remove(&Origin::Param(i, *p));
                }
                t.insert(Origin::Whole(i, 0));
                continue;
            }
            for q in &parts {
                let qp = &self.projs[*q as usize];
                let held = parts.iter().any(|p| {
                    let pp = &self.projs[*p as usize];
                    p != q
                        && pp.segs.len() <= qp.segs.len()
                        && qp.segs.starts_with(&pp.segs)
                        && (!pp.no_secret || qp.no_secret)
                });
                if held {
                    t.remove(&Origin::Param(i, *q));
                }
            }
        }
    }

    /// Bind the locals of pattern `p` to the parts of `v` (each filtered by
    /// its type), and seed the payload of a page constructor.
    fn bind(&mut self, cx: &mut Cx, p: PatId, v: &Val, in_page: bool) {
        let body = cx.body;
        let range = body.pat_span(p).map(|s| s.range).unwrap_or((0, 0));
        match &body.pats[p] {
            Pattern::Var(l) => self.set_local(cx, *l, v.clone(), in_page, range),
            Pattern::Alias(q, l) => {
                self.set_local(cx, *l, v.clone(), in_page, range);
                self.bind(cx, *q, v, in_page);
            }
            Pattern::Record(fields) => {
                for (n, l) in fields.clone() {
                    let fv = self.project(v, &Seg::Field(n.as_str().to_string()));
                    self.set_local(cx, l, fv, in_page, range);
                }
            }
            Pattern::Tuple(xs) => {
                for (k, x) in xs.clone().into_iter().enumerate() {
                    let part = self.project(v, &Seg::Index(k));
                    self.bind(cx, x, &part, in_page);
                }
            }
            Pattern::List(xs) => {
                let all = Val::of(v.flat());
                for x in xs.clone() {
                    self.bind(cx, x, &all, in_page);
                }
            }
            Pattern::Cons(a, b) => {
                let (a, b) = (*a, *b);
                let all = Val::of(v.flat());
                self.bind(cx, a, &all, in_page);
                self.bind(cx, b, &all, in_page);
            }
            Pattern::Ctor { ctor, args, .. } => {
                let pg = in_page
                    || ctor
                        .as_ref()
                        .is_some_and(|c| self.page_ctors.contains(&c.def));
                let all = Val::of(v.flat());
                for x in args.clone() {
                    self.bind(cx, x, &all, pg);
                }
            }
            _ => {}
        }
    }

    fn set_local(&mut self, cx: &mut Cx, l: LocalId, v: Val, page: bool, range: (u32, u32)) {
        if !cx.local_carries(l) {
            cx.env.insert(l, Val::default());
            return;
        }
        let v = if page {
            let o = self.source(Kind::Page, cx.module, range);
            self.join(v, Val::of([o].into_iter().collect()))
        } else {
            v
        };
        cx.env.insert(l, v);
    }

    // ── Expressions ────────────────────────────────────────────────────────

    fn eval(&mut self, cx: &mut Cx, e: ExprId) -> Val {
        base::ensure_stack(|| {
            let v = self.eval_inner(cx, e);
            self.filter(cx, e, v)
        })
    }

    fn eval_inner(&mut self, cx: &mut Cx, e: ExprId) -> Val {
        let body = cx.body;
        match &body.exprs[e] {
            Expr::Int(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Chr(_)
            | Expr::Bool(_)
            | Expr::Unit
            | Expr::Accessor(_)
            | Expr::Error => Val::default(),
            Expr::Var(r) => self.eval_var(cx, r),
            Expr::List(xs) => {
                let mut t = Taint::new();
                for x in xs.clone() {
                    self.eval(cx, x).flat_into(&mut t);
                }
                Val::of(t)
            }
            Expr::Tuple(xs) => {
                let mut out = Vec::with_capacity(xs.len());
                for x in xs.clone() {
                    out.push(self.eval(cx, x));
                }
                Val::Tuple(out).capped()
            }
            Expr::Record(fields) => {
                let mut out = BTreeMap::new();
                for (n, x) in fields.clone() {
                    let fv = self.eval(cx, x);
                    self.record_field_sink(cx, e, n.as_str(), &fv.flat());
                    out.insert(n.as_str().to_string(), fv);
                }
                Val::Record(out, Taint::new()).capped()
            }
            Expr::Update { base, fields } => {
                let (base, fields) = (*base, fields.clone());
                let b = self.eval(cx, base);
                let (mut fs, rest) = match b {
                    Val::Record(fs, rest) => (fs, rest),
                    other => (BTreeMap::new(), other.flat()),
                };
                for (n, x) in fields {
                    let fv = self.eval(cx, x);
                    self.record_field_sink(cx, e, n.as_str(), &fv.flat());
                    fs.insert(n.as_str().to_string(), fv);
                }
                Val::Record(fs, rest).capped()
            }
            Expr::Negate(x) => {
                self.eval(cx, *x);
                Val::default()
            }
            Expr::Access(x, field) => {
                let (x, field) = (*x, field.clone());
                let v = self.eval(cx, x);
                // The `path` of an upload is the server's own temporary file.
                if field.as_str() == "path" && cx.types.expr(x).is_some_and(|ty| is_upload(&ty)) {
                    return Val::default();
                }
                self.project(&v, &Seg::Field(field.as_str().to_string()))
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
                let mut t = self.eval(cx, lhs).flat();
                self.eval(cx, rhs).flat_into(&mut t);
                Val::of(t)
            }
            Expr::If { arms, els } => {
                let (arms, els) = (arms.clone(), *els);
                let mut v = Val::default();
                for (c, x) in arms {
                    self.eval(cx, c);
                    let a = self.eval(cx, x);
                    v = self.join(v, a);
                }
                let a = self.eval(cx, els);
                self.join(v, a)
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
                        self.eval_lambda_like(cx, &f.params, f.body, &[], &[]);
                        continue;
                    }
                    let v = self.eval(cx, d.body);
                    match d.pat {
                        Some(p) => self.bind(cx, p, &v, false),
                        None => {
                            let partial = self.partial_stdlib(cx, d.body);
                            for (_, l) in &d.binders {
                                cx.let_bodies.insert(*l, d.body);
                                if let Some(p) = &partial {
                                    cx.partials.insert(*l, p.clone());
                                }
                                let keep = cx.local_carries(*l);
                                cx.env
                                    .insert(*l, if keep { v.clone() } else { Val::default() });
                            }
                        }
                    }
                }
                self.eval(cx, b)
            }
            Expr::Case { subject, branches } => {
                let (subject, branches) = (*subject, branches.clone());
                let s = self.eval(cx, subject);
                let mut v = Val::default();
                for br in branches {
                    self.bind(cx, br.pat, &s, false);
                    let a = self.eval(cx, br.body);
                    v = self.join(v, a);
                }
                v
            }
        }
    }

    fn eval_var(&mut self, cx: &mut Cx, r: &Res) -> Val {
        match r {
            Res::Local(l) => cx.env.get(l).cloned().unwrap_or_default(),
            Res::Def(d) => match self.db.def_loc(*d) {
                // A project value: the sources its summary carries (the
                // parameters of a function are not supplied here).
                Some(loc) if self.project.contains(&loc.module) => self
                    .summaries
                    .get(d)
                    .map(|s| s.ret.sources_only())
                    .unwrap_or_default(),
                _ => Val::default(),
            },
            _ => Val::default(),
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
        args: &[Val],
    ) -> Val {
        let positions = cx
            .types
            .expr(e)
            .map(|t| request_positions(&t))
            .unwrap_or_default();
        let mut args: Vec<Val> = (0..params.len())
            .map(|i| args.get(i).cloned().unwrap_or_default())
            .collect();
        for i in positions {
            if let Some(p) = params.get(i) {
                let range = cx.body.pat_span(*p).map(|s| s.range).unwrap_or((0, 0));
                let o = self.source(Kind::Request, cx.module, range);
                let a = std::mem::take(&mut args[i]);
                args[i] = self.join(a, Val::of([o].into_iter().collect()));
            }
        }
        self.eval_lambda_like(cx, params, b, &args, &[])
    }

    /// Bind `params` to `args` and evaluate `b`. A parameter bound by a name
    /// stands for its argument expression in `exprs`, to read a literal.
    fn eval_lambda_like(
        &mut self,
        cx: &mut Cx,
        params: &[PatId],
        b: ExprId,
        args: &[Val],
        exprs: &[ExprId],
    ) -> Val {
        for (i, p) in params.iter().enumerate() {
            let v = args.get(i).cloned().unwrap_or_default();
            if let Pattern::Var(l) = &cx.body.pats[*p] {
                match exprs.get(i) {
                    Some(x) => cx.let_bodies.insert(*l, *x),
                    None => cx.let_bodies.remove(l),
                };
            }
            self.bind(cx, *p, &v, false);
        }
        self.eval(cx, b)
    }

    // ── Calls ──────────────────────────────────────────────────────────────

    fn eval_call(&mut self, cx: &mut Cx, e: ExprId, head: ExprId, args: &[ExprId]) -> Val {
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
                    let vals: Vec<Val> = args.iter().map(|a| self.eval(cx, *a)).collect();
                    let range = body.expr_span(head).map(|s| s.range).unwrap_or((0, 0));
                    let name = format!("{}.{}", self.db.module_name(loc.module), loc.name.as_str());
                    return self.apply_summary(cx, d, &vals, Some(args), range, &name);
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
                    let vals: Vec<Val> = args.iter().map(|a| self.eval(cx, *a)).collect();
                    if cx.depth >= MAX_INLINE {
                        let mut t = Taint::new();
                        vals.iter().for_each(|v| v.flat_into(&mut t));
                        return Val::of(t);
                    }
                    let roots: Vec<ExprId> = args.iter().map(|a| root_expr(cx, *a)).collect();
                    let key = (e, vals.clone(), roots);
                    if let Some(r) = cx.inline_memo.get(&key) {
                        return r.clone();
                    }
                    cx.depth += 1;
                    let r = self.eval_lambda_like(cx, &f.params, f.body, &vals, args);
                    cx.depth -= 1;
                    cx.inline_memo.insert(key, r.clone());
                    return r;
                }
                let v = cx.env.get(&l).cloned().unwrap_or_default();
                let a = self.union_args(cx, args);
                self.join(v, a)
            }
            Expr::Lambda { params, body: b } => {
                let vals: Vec<Val> = args.iter().map(|a| self.eval(cx, *a)).collect();
                self.eval_lambda(cx, head, &params, b, &vals)
            }
            _ => {
                let mut t = self.eval(cx, head).flat();
                self.union_args(cx, args).flat_into(&mut t);
                Val::of(t)
            }
        }
    }

    fn union_args(&mut self, cx: &mut Cx, args: &[ExprId]) -> Val {
        let mut t = Taint::new();
        for a in args {
            self.eval(cx, *a).flat_into(&mut t);
        }
        Val::of(t)
    }

    /// The callee's summary applied to the arguments `args`, whose
    /// expressions are `exprs` when the call is written out.
    fn apply_summary(
        &mut self,
        cx: &mut Cx,
        callee: DefId,
        args: &[Val],
        exprs: Option<&[ExprId]>,
        call: (u32, u32),
        name: &str,
    ) -> Val {
        let Some(s) = self.summaries.get(&callee).cloned() else {
            return Val::default();
        };
        let out = self.subst(&s.ret, args);
        for ((o, site), via) in &s.sinks {
            let t = match o {
                Origin::Src(_) => [*o].into_iter().collect(),
                Origin::Param(i, p) | Origin::Whole(i, p) => {
                    let Some(a) = args.get(*i) else { continue };
                    self.resolve(a, *p).flat()
                }
            };
            if t.is_empty() {
                continue;
            }
            let mut site = site.clone();
            if let Some(j) = site.defer {
                site.defer = None;
                if let Some(x) = exprs.and_then(|xs| xs.get(j)) {
                    match self.local_path(cx, *x, 0) {
                        Lead::Local => continue,
                        Lead::Param(k) => site.defer = Some(k),
                        Lead::Other => {}
                    }
                }
            }
            let mut via = via.clone();
            let step = (cx.module, call, name.to_string());
            if via.len() < MAX_VIA && !via.contains(&step) {
                via.push(step);
            }
            self.reach(cx, &site, &t, &via);
        }
        out
    }

    /// Data `t` reaches `site`: a finding for each source the rule takes, and
    /// a summary entry for each parameter part (and each source, when the
    /// caller decides).
    fn reach(&mut self, cx: &mut Cx, site: &Site, t: &Taint, via: &Via) {
        for o in t {
            match o {
                Origin::Src(s) => {
                    if !accepts(site.rule, self.sources[*s].kind) {
                        continue;
                    }
                    if site.defer.is_some() {
                        cx.summary
                            .sinks
                            .entry((*o, site.clone()))
                            .or_insert_with(|| via.clone());
                    } else {
                        self.record(site, *s, via);
                    }
                }
                Origin::Param(..) | Origin::Whole(..) => {
                    cx.summary
                        .sinks
                        .entry((*o, site.clone()))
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
                defer: None,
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
        extra: &[Val],
    ) -> Val {
        let (module, name) = callee;
        let body = cx.body;
        if let Some(v) = self.fold_call(cx, (module, name), args) {
            // A fold that builds an effect is an effect, as below.
            if cx.expr_facts(e).is_some_and(|f| f.effect) {
                return Val::default();
            }
            return v;
        }
        // A container call keeps the shape of its data. Any other stdlib
        // function may give a part of a record to its function arguments and
        // return one, so there the data is flat.
        let keep = catalogue::keeps_shape(module);
        // The value arguments first. A function argument runs with their
        // taint.
        let mut vals: Vec<Option<Val>> = vec![None; args.len()];
        let mut values = Val::default();
        let mut value_args = Vec::new();
        // The shape stays only when the check follows each function
        // argument exactly: a lambda or a project function that takes every
        // argument the call gives it. A function value (`.inner`, a local
        // function, a curried lambda) may return any part of its input.
        let mut exact = true;
        for (i, a) in args.iter().enumerate() {
            if self.is_function_arg(cx, *a) {
                continue;
            }
            let v = self.eval(cx, *a);
            if cx.expr_facts(*a).is_none_or(|f| f.fun)
                && !matches!(body.exprs[*a], Expr::Var(Res::Ctor(_)))
            {
                exact = false;
            }
            values = self.join(values, v.clone());
            vals[i] = Some(v);
            value_args.push(*a);
        }
        // A partly applied function gets the data of the call that runs it.
        for x in extra {
            values = self.join(values, x.clone());
        }
        let given_values = if keep {
            values.clone()
        } else {
            Val::Flat(values.flat())
        };
        let mut gives_request: Option<bool> = (!extra.is_empty()).then_some(true);
        let mut results = Val::default();
        for (i, a) in args.iter().enumerate() {
            if vals[i].is_some() {
                continue;
            }
            let partial = self.partial_stdlib(cx, *a);
            let arity = match &body.exprs[*a] {
                _ if partial.is_some() => None,
                Expr::Lambda { params, .. } => Some(params.len()),
                Expr::Var(Res::Def(d)) => self.data.get(d).map(|x| x.params),
                _ => None,
            };
            let arrows = cx.types.expr(*a).map(|t| arrows(&t));
            if !matches!((arity, arrows), (Some(n), Some(k)) if n >= k) {
                exact = false;
            }
            let r = match body.exprs[*a].clone() {
                _ if partial.is_some() => {
                    // A stdlib function partly applied, or passed bare
                    // (`List.map (Db.execRaw db) xs`, `Task.andThen
                    // File.readFile`): it runs with the other arguments'
                    // taint as its missing argument.
                    let (h, m, n, hargs) = partial.expect("checked");
                    self.stdlib_call(
                        cx,
                        *a,
                        h,
                        (&m, &n),
                        &hargs,
                        std::slice::from_ref(&given_values),
                    )
                }
                Expr::Lambda { params, body: b } => {
                    let given = self.given_for(
                        cx,
                        *a,
                        params.len(),
                        &given_values,
                        &value_args,
                        &mut gives_request,
                    );
                    self.eval_lambda(cx, *a, &params, b, &given)
                }
                Expr::Var(Res::Def(d)) => {
                    let (n, label) = match self.db.def_loc(d) {
                        Some(l) => (
                            self.data.get(&d).map(|x| x.params).unwrap_or(0),
                            format!("{}.{}", self.db.module_name(l.module), l.name.as_str()),
                        ),
                        None => (0, String::new()),
                    };
                    let given = self.given_for(
                        cx,
                        *a,
                        n.max(1),
                        &given_values,
                        &value_args,
                        &mut gives_request,
                    );
                    let range = body.expr_span(*a).map(|s| s.range).unwrap_or((0, 0));
                    self.apply_summary(cx, d, &given, None, range, &label)
                }
                _ => self.eval(cx, *a),
            };
            results = self.join(results, r.clone());
            vals[i] = Some(r);
        }
        let mut taints: Vec<Taint> = vals
            .iter()
            .map(|v| v.as_ref().map(Val::flat).unwrap_or_default())
            .collect();
        taints.extend(extra.iter().map(Val::flat));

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
            if t.is_empty() {
                continue;
            }
            let defer = match self.condition(cx, &s, args) {
                Cond::Skip => continue,
                Cond::Fire => None,
                Cond::Defer(j) => Some(j),
            };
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
                defer,
            };
            let t = t.clone();
            self.reach(cx, &site, &t, &Vec::new());
        }

        // The result.
        let (rm, rn) = catalogue::REVEAL;
        if catalogue::same(module, name, rm, rn) {
            let range = body.expr_span(e).map(|x| x.range).unwrap_or((0, 0));
            return Val::of(
                [self.source(Kind::Secret, cx.module, range)]
                    .into_iter()
                    .collect(),
            );
        }
        if self
            .cat
            .sanitisers
            .iter()
            .any(|(m, n)| catalogue::same(module, name, m, n))
        {
            return Val::default();
        }
        let passthrough = matches!(module, "Sky.Core.Task" | "Task");
        if !passthrough && cx.expr_facts(e).is_some_and(|f| f.effect) {
            return Val::default();
        }
        // A part of a tuple.
        for (n, k) in [("first", 0), ("second", 1)] {
            if catalogue::same(module, name, "Sky.Core.Tuple", n) && args.len() == 1 {
                if let Some(Some(v)) = vals.first() {
                    let v = v.clone();
                    return self.project(&v, &Seg::Index(k));
                }
            }
        }
        // The arguments whose secret text is not in the result (the text
        // `String.replace` removes, the key of an HMAC).
        let mut out = Val::default();
        let all = vals.len() + extra.len();
        for i in 0..all {
            let v = match vals.get(i) {
                Some(v) => v.clone().unwrap_or_default(),
                None => extra[i - vals.len()].clone(),
            };
            let free = i < args.len()
                && self
                    .cat
                    .secret_free_args
                    .iter()
                    .any(|(m, n, at)| *at == i && catalogue::same(module, name, m, n));
            let v = if free { self.no_secret(&v) } else { v };
            out = self.join(out, v);
        }
        if !(keep && exact) {
            out = Val::Flat(out.flat());
        }
        if self
            .cat
            .digests
            .iter()
            .any(|(m, n)| catalogue::same(module, name, m, n))
        {
            return self.no_secret(&out);
        }
        out
    }

    /// What a function argument `a` of a stdlib call gets for each of its
    /// `n` parameters: the value arguments' data, except at a parameter of
    /// type `Request`, which only the HTTP runtime fills in, when no value
    /// argument can hold a request (`App.withRequest onRequest app`).
    fn given_for(
        &mut self,
        cx: &mut Cx,
        a: ExprId,
        n: usize,
        values: &Val,
        value_args: &[ExprId],
        gives_request: &mut Option<bool>,
    ) -> Vec<Val> {
        let mut fresh = cx
            .types
            .expr(a)
            .map(|t| request_positions(&t))
            .unwrap_or_default();
        if !fresh.is_empty() {
            let holds = *gives_request.get_or_insert_with(|| {
                value_args.iter().any(|x| {
                    cx.types
                        .expr(*x)
                        .is_none_or(|t| holds_request(&t, &self.unions, &mut Vec::new()))
                })
            });
            if holds {
                fresh.clear();
            }
        }
        (0..n)
            .map(|i| {
                if fresh.contains(&i) {
                    Val::default()
                } else {
                    values.clone()
                }
            })
            .collect()
    }

    /// `List.foldl f init xs` and the other folds, with `f` a lambda or a
    /// project function of the fold's arity: `f` runs with the collection's
    /// data at its element parameters and the accumulator's at its last one,
    /// until the accumulator stops growing. The result is the accumulator:
    /// `init` and what `f` returns. `None` for any other call.
    fn fold_call(&mut self, cx: &mut Cx, callee: (&str, &str), args: &[ExprId]) -> Option<Val> {
        let (module, name) = callee;
        let want = catalogue::FOLDS
            .iter()
            .find(|(m, n, _)| catalogue::same(module, name, m, n))
            .map(|(_, _, k)| *k)?;
        if args.len() != 3 {
            return None;
        }
        let body = cx.body;
        let f = args[0];
        let arity = match &body.exprs[f] {
            Expr::Lambda { params, .. } => params.len(),
            Expr::Var(Res::Def(d)) if self.data.contains_key(d) => self.data[d].params,
            _ => return None,
        };
        // A function of another arity (`\s -> String.append s`, a curried
        // helper) takes the default rule.
        if arity != want {
            return None;
        }
        let init = self.eval(cx, args[1]);
        let coll = self.eval(cx, args[2]);
        let elem = Val::Flat(coll.flat());
        let mut acc = init.clone();
        for _ in 0..MAX_VISITS {
            let mut given: Vec<Val> = (0..arity - 1).map(|_| elem.clone()).collect();
            given.push(acc.clone());
            let r = match body.exprs[f].clone() {
                Expr::Lambda { params, body: b } => self.eval_lambda(cx, f, &params, b, &given),
                Expr::Var(Res::Def(d)) => {
                    let label = self
                        .db
                        .def_loc(d)
                        .map(|l| format!("{}.{}", self.db.module_name(l.module), l.name.as_str()))
                        .unwrap_or_default();
                    let range = body.expr_span(f).map(|s| s.range).unwrap_or((0, 0));
                    self.apply_summary(cx, d, &given, None, range, &label)
                }
                _ => return None,
            };
            let next = self.join(acc.clone(), r);
            let next = self.normal(next.capped());
            if next == acc {
                return Some(acc);
            }
            acc = next;
        }
        // Still growing at the limit: all the data, with no shape.
        let all = self.join(acc, coll);
        Some(Val::Flat(all.flat()))
    }

    /// An argument that is a function: a lambda, or a project definition
    /// with parameters. It runs with the other arguments' taint.
    fn is_function_arg(&self, cx: &mut Cx, a: ExprId) -> bool {
        let body = cx.body;
        match &body.exprs[a] {
            Expr::Lambda { .. } => true,
            Expr::Var(Res::Def(d)) => {
                self.data.get(d).is_some_and(|x| x.params > 0)
                    || self.partial_stdlib(cx, a).is_some()
            }
            _ => self.partial_stdlib(cx, a).is_some(),
        }
    }

    /// `(head, module, name, args)` when `e` is a stdlib function applied to
    /// fewer arguments than it takes (its type is a function).
    fn partial_stdlib(
        &self,
        cx: &mut Cx,
        e: ExprId,
    ) -> Option<(ExprId, String, String, Vec<ExprId>)> {
        if !cx.expr_facts(e).is_some_and(|f| f.fun) {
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
                        let x = self.data.get(d)?;
                        if x.params > 0 {
                            return None;
                        }
                        let b: &Body = &x.body;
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
    fn condition(&self, cx: &Cx, s: &Sink, args: &[ExprId]) -> Cond {
        let fire = |b: bool| if b { Cond::Fire } else { Cond::Skip };
        match s.when {
            When::Always | When::EvenWhenPublicOnly => Cond::Fire,
            When::ShellLiteralAt(i) => match args.get(i).and_then(|a| self.literal(cx, *a, 0)) {
                Some(prog) if is_shell(&prog) => fire(
                    !args
                        .get(s.arg)
                        .is_some_and(|a| self.fixed_script(cx, &prog, *a)),
                ),
                _ => Cond::Skip,
            },
            When::ShellCommandAt(i) => {
                match args.get(i).and_then(|a| self.shell_command(cx, *a, 0)) {
                    Some(prog) => fire(
                        !args
                            .get(s.arg)
                            .is_some_and(|a| self.fixed_script(cx, &prog, *a)),
                    ),
                    None => Cond::Skip,
                }
            }
            When::NotLocalPath => match args.get(s.arg) {
                None => Cond::Fire,
                Some(a) => match self.local_path(cx, *a, 0) {
                    Lead::Local => Cond::Skip,
                    Lead::Param(j) => Cond::Defer(j),
                    Lead::Other => Cond::Fire,
                },
            },
        }
    }

    /// The argument list `e` of the interpreter `prog` starts with a fixed
    /// script (`[ "tools/convert.js", input ]`): the rest is argv to that
    /// script, not code. A shell flag first (`-c`, `-e`) is code, and so is
    /// any argument of a program that takes its first argument as code or as
    /// another program (`env`, `cmd`, `powershell`, …).
    fn fixed_script(&self, cx: &Cx, prog: &str, e: ExprId) -> bool {
        let base = prog
            .trim()
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if !catalogue::SCRIPT_FILE_INTERPRETERS.contains(&base.as_str()) {
            return false;
        }
        let mut e = e;
        for _ in 0..8 {
            match &cx.body.exprs[e] {
                Expr::List(xs) => {
                    return xs.first().is_some_and(|x| {
                        self.literal(cx, *x, 0).is_some_and(|s| {
                            !s.trim().is_empty() && !s.trim_start().starts_with('-')
                        })
                    });
                }
                Expr::Binop { op, lhs, .. } if op.as_str() == "++" => e = *lhs,
                Expr::Var(Res::Local(l)) => match cx.let_bodies.get(l) {
                    Some(b) => e = *b,
                    None => return false,
                },
                _ => return false,
            }
        }
        false
    }

    /// `e` is `Process.command <shell literal>`, perhaps with more builders
    /// applied (through `let` names): the program.
    fn shell_command(&self, cx: &Cx, e: ExprId, depth: usize) -> Option<String> {
        if depth > 8 {
            return None;
        }
        if let Expr::Var(Res::Local(l)) = &cx.body.exprs[e] {
            return cx
                .let_bodies
                .get(l)
                .and_then(|b| self.shell_command(cx, *b, depth + 1));
        }
        let (head, args) = flatten(cx.body, e)?;
        let (module, name) = match &cx.body.exprs[head] {
            Expr::Var(Res::Def(d)) => {
                let l = self.db.def_loc(*d)?;
                (
                    self.db.module_name(l.module).to_string(),
                    l.name.as_str().to_string(),
                )
            }
            Expr::Var(Res::Kernel { module, func }) => {
                (module.as_str().to_string(), func.as_str().to_string())
            }
            _ => return None,
        };
        if catalogue::same(&module, &name, "Sky.Core.Process", "command") {
            return args
                .first()
                .and_then(|a| self.literal(cx, *a, 0))
                .filter(|l| is_shell(l));
        }
        if !module.ends_with("Process") {
            return None;
        }
        args.last()
            .and_then(|a| self.shell_command(cx, *a, depth + 1))
    }

    /// The string literal `e` stands for: a literal, through `let` names and
    /// the parameters of a local function, or a top-level constant.
    fn literal(&self, cx: &Cx, e: ExprId, depth: usize) -> Option<String> {
        match &cx.body.exprs[e] {
            Expr::Str(s) => Some(s.to_string()),
            Expr::Var(Res::Local(l)) if depth < 8 => cx
                .let_bodies
                .get(l)
                .and_then(|b| self.literal(cx, *b, depth + 1)),
            Expr::Var(Res::Def(d)) => self.data.get(d).and_then(|x| x.literal.clone()),
            _ => None,
        }
    }

    /// How `e` starts: with a literal path on this site (`"/notes?id=" ++
    /// id`, a literal that starts with one `/` and is not `//` or `/\\`),
    /// or with a parameter of the definition.
    fn local_path(&self, cx: &Cx, e: ExprId, depth: usize) -> Lead {
        if depth > 8 {
            return Lead::Other;
        }
        let local = |s: &str| s.starts_with('/') && !s.starts_with("//") && !s.starts_with("/\\");
        match &cx.body.exprs[e] {
            Expr::Binop { op, lhs, .. } if op.as_str() == "++" => {
                self.local_path(cx, *lhs, depth + 1)
            }
            Expr::Str(s) => {
                if local(s.as_ref()) {
                    Lead::Local
                } else {
                    Lead::Other
                }
            }
            Expr::Var(Res::Local(l)) => match cx.let_bodies.get(l) {
                Some(b) => self.local_path(cx, *b, depth + 1),
                None => match cx.param_locals.get(l) {
                    Some(i) => Lead::Param(*i),
                    None => Lead::Other,
                },
            },
            Expr::Var(Res::Def(d)) => match self.data.get(d).and_then(|x| x.literal.as_deref()) {
                Some(s) if local(s) => Lead::Local,
                _ => Lead::Other,
            },
            _ => Lead::Other,
        }
    }

    fn ffi_call(
        &mut self,
        cx: &mut Cx,
        head: ExprId,
        package: &str,
        name: &str,
        args: &[ExprId],
    ) -> Val {
        let key = catalogue::package_key(package);
        let dangerous = self
            .cat
            .ffi_packages
            .iter()
            .any(|p| catalogue::package_key(p) == key);
        let taints: Vec<Taint> = args.iter().map(|a| self.eval(cx, *a).flat()).collect();
        if dangerous {
            let range = cx.body.expr_span(head).map(|x| x.range).unwrap_or((0, 0));
            let site = Site {
                rule: catalogue::FFI_UNTRUSTED_INPUT,
                what: "an argument",
                callee: format!("{package}.{name}"),
                module: cx.module,
                range,
                def: cx.def,
                defer: None,
            };
            for t in &taints {
                self.reach(cx, &site, t, &Vec::new());
            }
        }
        Val::default()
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

/// The message types of the page in `t`: `msg` of an `Html msg`, an
/// `Element msg` or an `Attribute msg`.
/// A `Cmd msg` or a `Sub msg` names the same message type: the update takes
/// it with the page's messages, and it shows where an unannotated view keeps
/// `msg` open. A view whose message type is still a type variable marks
/// `open` true.
fn msg_types(t: &Ty, out: &mut HashSet<String>, open: &mut bool, depth: usize) {
    if depth > 16 {
        return;
    }
    match t {
        Ty::App(n, args) => {
            if matches!(last(n.as_str()), "Cmd" | "Sub") {
                if let Some(Ty::App(m, _)) = args.first() {
                    out.insert(m.as_str().to_string());
                }
            }
            if matches!(last(n.as_str()), "Html" | "Element" | "Attribute") {
                match args.first() {
                    Some(Ty::App(m, _)) => {
                        out.insert(m.as_str().to_string());
                    }
                    Some(Ty::Var(_)) => *open = true,
                    _ => {}
                }
            }
            for a in args {
                msg_types(a, out, open, depth + 1);
            }
        }
        Ty::Fun(a, b) => {
            msg_types(a, out, open, depth + 1);
            msg_types(b, out, open, depth + 1);
        }
        Ty::Record(fs, _) => fs
            .iter()
            .for_each(|(_, x)| msg_types(x, out, open, depth + 1)),
        Ty::Tuple(xs) => xs.iter().for_each(|x| msg_types(x, out, open, depth + 1)),
        _ => {}
    }
}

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

/// Each custom type declared in the project, by its qualified name: its
/// type arguments as declared (`Pair a`: `[a]`) and the payload types of its
/// constructors.
type Unions = HashMap<String, (Vec<Ty>, Vec<Ty>)>;

/// The [`Unions`] of the modules of `project`. A stdlib type is left out:
/// many are opaque (`type Secret = Secret_OPAQUE`), with a constructor that
/// shows none of the data they hold. A bare name could meet a stdlib type of
/// the same name, so only a qualified one (`Main.Role`) is kept.
fn union_payloads(db: &dyn TyDb, project: &[ModuleId]) -> Unions {
    let world = db.type_world();
    let mut out: Unions = HashMap::new();
    for (def, scheme) in world.ctors_by_def().iter() {
        if !db
            .def_loc(*def)
            .is_some_and(|l| project.contains(&l.module))
        {
            continue;
        }
        let ty = scheme.to_ty();
        let mut t = &ty;
        let mut payload: Vec<Ty> = Vec::new();
        while let Ty::Fun(a, b) = t {
            payload.push((**a).clone());
            t = b;
        }
        if let Ty::App(name, vars) = t {
            if !name.as_str().contains('.') {
                continue;
            }
            let entry = out
                .entry(name.as_str().to_string())
                .or_insert_with(|| (vars.clone(), Vec::new()));
            entry.1.extend(payload);
        }
    }
    out
}

/// `t` with each type variable of `vars` replaced by the type at the same
/// position of `args`.
fn subst_ty(t: &Ty, vars: &[Ty], args: &[Ty]) -> Ty {
    base::ensure_stack(|| match t {
        Ty::Var(_) => vars
            .iter()
            .position(|v| v == t)
            .and_then(|i| args.get(i))
            .cloned()
            .unwrap_or_else(|| t.clone()),
        Ty::Fun(a, b) => Ty::Fun(
            Box::new(subst_ty(a, vars, args)),
            Box::new(subst_ty(b, vars, args)),
        ),
        Ty::App(n, xs) => Ty::App(
            n.clone(),
            xs.iter().map(|x| subst_ty(x, vars, args)).collect(),
        ),
        Ty::Record(fs, row) => Ty::Record(
            fs.iter()
                .map(|(n, x)| (n.clone(), subst_ty(x, vars, args)))
                .collect(),
            row.clone(),
        ),
        Ty::Tuple(xs) => Ty::Tuple(xs.iter().map(|x| subst_ty(x, vars, args)).collect()),
        Ty::Unit => Ty::Unit,
        Ty::Error => Ty::Error,
    })
}

/// Whether a value of type `t` can carry text. A custom type of the project
/// carries text when a payload of one of its constructors does (`type Role =
/// Viewer | Admin` does not); it is read before the names below, so a
/// project type named `Attribute` is judged by its own constructors. Any
/// other type not named here (a stdlib or kernel type, opaque or not)
/// carries text. The same type again on the walk adds nothing (a regular
/// recursion); the same type at other arguments (a nested recursion) stops
/// the walk and carries.
fn carries_in(t: &Ty, unions: &Unions, seen: &mut Vec<Ty>) -> bool {
    base::ensure_stack(|| match t {
        Ty::Unit => false,
        Ty::App(n, args) if unions.contains_key(n.as_str()) => {
            if seen.contains(t) {
                return false;
            }
            if seen.iter().any(|x| matches!(x, Ty::App(m, _) if m == n)) {
                return true;
            }
            let (vars, payload) = &unions[n.as_str()];
            seen.push(t.clone());
            let r = payload
                .iter()
                .any(|p| carries_in(&subst_ty(p, vars, args), unions, seen));
            seen.pop();
            r
        }
        Ty::App(n, args) => match last(n.as_str()) {
            "Int" | "Float" | "Bool" | "Char" | "Order" | "Error" | "Never" => false,
            // Typed views escape every text they hold. Raw HTML enters only
            // through `Html.raw`, which is a sink.
            "Html" | "Element" | "Attribute" => false,
            "String" => true,
            "Maybe" | "List" | "Result" | "Dict" | "Set" | "Array" | "Task" => {
                args.iter().any(|a| carries_in(a, unions, seen))
            }
            _ => true,
        },
        Ty::Record(fields, _) => fields.iter().any(|(_, t)| carries_in(t, unions, seen)),
        Ty::Tuple(xs) => xs.iter().any(|x| carries_in(x, unions, seen)),
        Ty::Fun(..) | Ty::Var(_) | Ty::Error => true,
    })
}

/// Whether a value of type `t` can hold a request record: in a type
/// argument, a field, a tuple, a function or the payload of a custom type of
/// the project. A type variable at the call cannot: the callee is generic in
/// it, so it cannot give a value of it to a parameter of type `Request`. No
/// stdlib opaque type holds a request today; a new one that does must be
/// named here.
fn holds_request(t: &Ty, unions: &Unions, seen: &mut Vec<Ty>) -> bool {
    base::ensure_stack(|| {
        if is_request(t) {
            return true;
        }
        match t {
            Ty::Var(_) | Ty::Unit => false,
            Ty::Error => true,
            Ty::App(n, xs) => {
                if xs.iter().any(|x| holds_request(x, unions, seen)) {
                    return true;
                }
                if seen.iter().any(|x| matches!(x, Ty::App(m, _) if m == n)) {
                    return !seen.contains(t);
                }
                match unions.get(n.as_str()) {
                    Some((vars, payload)) => {
                        seen.push(t.clone());
                        let r = payload
                            .iter()
                            .any(|p| holds_request(&subst_ty(p, vars, xs), unions, seen));
                        seen.pop();
                        r
                    }
                    None => false,
                }
            }
            Ty::Tuple(xs) => xs.iter().any(|x| holds_request(x, unions, seen)),
            Ty::Record(fs, _) => fs.iter().any(|(_, x)| holds_request(x, unions, seen)),
            Ty::Fun(a, b) => holds_request(a, unions, seen) || holds_request(b, unions, seen),
        }
    })
}

/// The number of arguments a function of type `t` takes before it returns
/// a value that is not a function.
fn arrows(t: &Ty) -> usize {
    let mut n = 0;
    let mut t = t;
    while let Ty::Fun(_, b) = t {
        n += 1;
        t = b;
    }
    n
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
            | Expr::Accessor(_)
            | Expr::Var(_)
            | Expr::Error => {}
        }
    })
}

/// Whether a value of type `t` keeps a shape: a tuple or a record, a `Task`,
/// `Maybe` or `Result` of one, or a type variable.
fn shaped(t: &Ty) -> bool {
    base::ensure_stack(|| match t {
        Ty::Tuple(_) | Ty::Record(..) | Ty::Var(_) | Ty::Error => true,
        Ty::App(n, args) => {
            matches!(last(n.as_str()), "Task" | "Maybe" | "Result")
                && args.last().is_some_and(shaped)
        }
        _ => false,
    })
}

/// The expression `e` stands for, through `let` names and the parameters of
/// a local function at the call being followed.
fn root_expr(cx: &Cx, e: ExprId) -> ExprId {
    let mut e = e;
    for _ in 0..8 {
        match &cx.body.exprs[e] {
            Expr::Var(Res::Local(l)) => match cx.let_bodies.get(l) {
                Some(b) => e = *b,
                None => break,
            },
            _ => break,
        }
    }
    e
}
