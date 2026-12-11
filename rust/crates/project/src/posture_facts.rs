//! The program facts `sky audit --posture` reads (#401): the security
//! builders the app applies, the string literals it uses and whether it serves
//! HTTP, from the TYPE-CHECKED program, not from its text.
//!
//! The project is loaded as every analysis db is ([`crate::build::load_source_db`]),
//! its own modules are type-checked ([`ty::check_modules`], refused on a build
//! error, as `sky check` refuses), and the facts are read from the elaborated
//! HIR of the defs the program REACHES. The roots are the ones the lowerer's
//! dead-code pass keeps (`lower.rs`, `is_root`): `main` and `config` of the
//! entry module. A def nothing reaches from them is not in the binary, so a
//! builder in it sets nothing and is not read. A builder applied in a helper
//! that the app calls is read, wherever the helper is. A comment, a string
//! that holds a builder's name and an `import … exposing (withCsp)` are not
//! expressions, so they are never read.
//!
//! A builder is a reference to a STDLIB def (a module outside the project)
//! whose name is in the caller's list. Its argument is the source text of the
//! first argument expression (whitespace folded). When that argument is a
//! zero-parameter top-level value of the project (`policy = Csp.off`), its
//! body is read in its place. When it is a parameter of the enclosing def
//! (`harden p a = App.withCsp p a`), the argument of each reachable call of
//! that def is read in its place, one builder per call site.

use base::{DefId, ModuleId};
use hir::{Body, Expr, ExprId, Pattern, Res};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use ty::TyDb;

/// One builder application the program reaches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuilderUse {
    /// The builder's name (`withCsp`).
    pub name: String,
    /// The module that defines it (`Std.App`).
    pub module: String,
    /// The argument as written, whitespace folded. Empty when the builder is
    /// referenced with no argument (`|> App.withRpcErrorDetail`).
    pub arg: String,
}

/// What the reachable program says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProgramFacts {
    /// In source order (module load order, then position), so the last one of
    /// a name is the one written last.
    pub builders: Vec<BuilderUse>,
    /// Every string literal of the reachable project code.
    pub strings: Vec<String>,
    /// The program serves HTTP: it reaches `Std.App.app` / `web` / `run` /
    /// `serve`, `Std.Live.app` / `run`, `Std.Spa.app` or
    /// `Sky.Http.Server.listen`.
    pub web: bool,
}

const WEB_ENTRIES: &[(&str, &[&str])] = &[
    ("Std.App", &["app", "web", "run", "serve"]),
    ("Std.Live", &["app", "run"]),
    ("Std.Spa", &["app"]),
    ("Sky.Http.Server", &["listen"]),
];

/// Load, type-check and read the project at `project_dir`. `builders` names
/// the stdlib builders to report.
pub fn program_facts(
    repo_root: &Path,
    project_dir: &Path,
    builders: &[&str],
) -> Result<ProgramFacts, String> {
    let (db, entry, check_ids) = crate::build::load_source_db(repo_root, project_dir, None)?;
    let checked = ty::check_modules(&db, &check_ids);
    let errors = checked
        .diagnostics
        .iter()
        .filter(|d| crate::build::is_build_rejection(d))
        .count();
    if errors > 0 {
        return Err(format!(
            "the program does not type-check ({errors} error(s)): run `sky check` and fix it first. \
             The posture is read from the checked program."
        ));
    }
    let texts: BTreeMap<ModuleId, String> = check_ids
        .iter()
        .map(|m| (*m, db.source_file(*m).text(&db).to_string()))
        .collect();
    Ok(read_facts(&db, entry, &check_ids, &texts, builders))
}

/// A def's elaborated body, with the module it lives in.
fn body_of(db: &dyn TyDb, def: DefId) -> Option<(ModuleId, ty::ElaboratedBody)> {
    let loc = db.def_loc(def)?;
    let body = db.elaborated_body_of(loc.module, def)?;
    Some((loc.module, body))
}

fn read_facts(
    db: &dyn TyDb,
    entry: ModuleId,
    project: &[ModuleId],
    texts: &BTreeMap<ModuleId, String>,
    builders: &[&str],
) -> ProgramFacts {
    let in_project = |m: ModuleId| project.contains(&m);
    // The roots the lowerer keeps: `main` and `config` of the entry module.
    let mut work: Vec<DefId> = db
        .resolve(entry)
        .top_defs
        .iter()
        .filter(|td| matches!(td.name.as_str(), "main" | "config"))
        .map(|td| td.def)
        .collect();
    // Reachable project defs, through every resolved reference.
    let mut reached: Vec<DefId> = Vec::new();
    let mut seen: HashSet<DefId> = HashSet::new();
    let mut web = false;
    while let Some(def) = work.pop() {
        if !seen.insert(def) {
            continue;
        }
        let Some((m, body)) = body_of(db, def) else {
            continue;
        };
        if !in_project(m) {
            continue;
        }
        reached.push(def);
        let body: &Body = &body;
        let Some(root) = body.root else { continue };
        walk(body, root, &mut |e| {
            if let Expr::Var(Res::Def(d)) = &body.exprs[e] {
                if let Some(loc) = db.def_loc(*d) {
                    if in_project(loc.module) {
                        work.push(*d);
                    } else {
                        let module = db.module_name(loc.module);
                        let name = loc.name.as_str();
                        if WEB_ENTRIES
                            .iter()
                            .any(|(wm, names)| *wm == module && names.contains(&name))
                        {
                            web = true;
                        }
                    }
                }
            }
        });
    }
    let reached_set: HashSet<DefId> = reached.iter().copied().collect();

    // Builder uses and strings, keyed by (module order, position) for source
    // order.
    let mut uses: Vec<((usize, u32), BuilderUse)> = Vec::new();
    let mut strings: Vec<((usize, u32), String)> = Vec::new();
    let order = |m: ModuleId| project.iter().position(|x| *x == m).unwrap_or(usize::MAX);
    let cx = Cx {
        db,
        texts,
        project,
        reached: &reached_set,
    };
    for def in &reached {
        let Some((m, body)) = body_of(db, *def) else {
            continue;
        };
        let body: &Body = &body;
        let Some(root) = body.root else { continue };
        let mut sites: Vec<ExprId> = Vec::new();
        walk(body, root, &mut |e| sites.push(e));
        // The callee position of each call and pipe, so a builder that is the
        // head of a call is read once, with its argument.
        let mut as_callee: HashSet<ExprId> = HashSet::new();
        let mut applied: Vec<(ExprId, Option<ExprId>)> = Vec::new();
        for &e in &sites {
            match &body.exprs[e] {
                Expr::Call(f, args) => {
                    as_callee.insert(*f);
                    applied.push((*f, args.first().copied()));
                }
                Expr::Binop { op, lhs, rhs, .. } if op.as_str() == "<|" => {
                    as_callee.insert(*lhs);
                    applied.push((*lhs, Some(*rhs)));
                }
                _ => {}
            }
            if let Expr::Str(s) = &body.exprs[e] {
                let at = body.expr_span(e).map(|s| s.range.0).unwrap_or(0);
                strings.push(((order(m), at), s.to_string()));
            }
        }
        for &e in &sites {
            if !as_callee.contains(&e) {
                if let Some((name, module)) = cx.builder_name(body, e, builders) {
                    let at = body.expr_span(e).map(|s| s.range.0).unwrap_or(0);
                    uses.push((
                        (order(m), at),
                        BuilderUse {
                            name,
                            module,
                            arg: String::new(),
                        },
                    ));
                }
            }
        }
        for (f, arg) in applied {
            let Some((name, module)) = cx.builder_name(body, f, builders) else {
                continue;
            };
            let at = body.expr_span(f).map(|s| s.range.0).unwrap_or(0);
            let args = match arg {
                None => vec![String::new()],
                Some(a) => cx.arg_texts(*def, m, body, a),
            };
            for arg in args {
                uses.push((
                    (order(m), at),
                    BuilderUse {
                        name: name.clone(),
                        module: module.clone(),
                        arg,
                    },
                ));
            }
        }
    }
    uses.sort_by_key(|(k, _)| *k);
    strings.sort_by_key(|(k, _)| *k);
    ProgramFacts {
        builders: uses.into_iter().map(|(_, b)| b).collect(),
        strings: strings.into_iter().map(|(_, s)| s).collect(),
        web,
    }
}

struct Cx<'a> {
    db: &'a dyn TyDb,
    texts: &'a BTreeMap<ModuleId, String>,
    project: &'a [ModuleId],
    reached: &'a HashSet<DefId>,
}

impl Cx<'_> {
    /// `(name, module)` when `e` references a stdlib builder.
    fn builder_name(&self, body: &Body, e: ExprId, builders: &[&str]) -> Option<(String, String)> {
        let Expr::Var(Res::Def(d)) = &body.exprs[e] else {
            return None;
        };
        let loc = self.db.def_loc(*d)?;
        if self.project.contains(&loc.module) || !builders.contains(&loc.name.as_str()) {
            return None;
        }
        Some((
            loc.name.as_str().to_string(),
            self.db.module_name(loc.module).to_string(),
        ))
    }

    /// The source text of `e` in module `m`, whitespace folded.
    fn text(&self, m: ModuleId, body: &Body, e: ExprId) -> String {
        if let (Some(span), Some(src)) = (body.expr_span(e), self.texts.get(&m)) {
            let (a, b) = (span.range.0 as usize, span.range.1 as usize);
            if let Some(t) = src.get(a..b) {
                return t.split_whitespace().collect::<Vec<_>>().join(" ");
            }
        }
        match &body.exprs[e] {
            Expr::Bool(true) => "True".into(),
            Expr::Bool(false) => "False".into(),
            Expr::Int(n) => n.to_string(),
            Expr::Str(s) => format!("\"{s}\""),
            Expr::Var(Res::Ctor(c)) => self
                .db
                .def_loc(c.def)
                .map(|l| l.name.as_str().to_string())
                .unwrap_or_default(),
            Expr::Var(Res::Def(d)) => self
                .db
                .def_loc(*d)
                .map(|l| l.name.as_str().to_string())
                .unwrap_or_default(),
            _ => String::new(),
        }
    }

    /// The argument texts of a builder whose argument is `e` in the body of
    /// `owner`: one, or one per call site when `e` is a parameter of `owner`.
    fn arg_texts(&self, owner: DefId, m: ModuleId, body: &Body, e: ExprId) -> Vec<String> {
        self.arg_texts_at(owner, m, body, e, 0)
    }

    fn arg_texts_at(
        &self,
        owner: DefId,
        m: ModuleId,
        body: &Body,
        e: ExprId,
        depth: usize,
    ) -> Vec<String> {
        if depth < 8 {
            match &body.exprs[e] {
                // A project value with no parameters: read its body.
                Expr::Var(Res::Def(d)) => {
                    if let Some(loc) = self.db.def_loc(*d) {
                        if self.project.contains(&loc.module) {
                            if let Some(b) = self.db.elaborated_body_of(loc.module, *d) {
                                let b: &Body = &b;
                                if let (true, Some(root)) = (b.params.is_empty(), b.root) {
                                    return self.arg_texts_at(*d, loc.module, b, root, depth + 1);
                                }
                            }
                        }
                    }
                }
                // A parameter of the enclosing def: read each call site's
                // argument in its place.
                Expr::Var(Res::Local(l)) => {
                    if let Some(i) = body
                        .params
                        .iter()
                        .position(|p| matches!(body.pats[*p], Pattern::Var(v) if v == *l))
                    {
                        let mut out = Vec::new();
                        for caller in self.reached {
                            let Some((cm, cb)) = body_of(self.db, *caller) else {
                                continue;
                            };
                            let cb: &Body = &cb;
                            let Some(root) = cb.root else { continue };
                            let mut calls: Vec<ExprId> = Vec::new();
                            walk(cb, root, &mut |x| {
                                if let Expr::Call(f, args) = &cb.exprs[x] {
                                    if args.len() > i
                                        && matches!(cb.exprs[*f], Expr::Var(Res::Def(d)) if d == owner)
                                    {
                                        calls.push(args[i]);
                                    }
                                }
                            });
                            for a in calls {
                                out.extend(self.arg_texts_at(*caller, cm, cb, a, depth + 1));
                            }
                        }
                        if !out.is_empty() {
                            out.sort();
                            out.dedup();
                            return out;
                        }
                    }
                }
                _ => {}
            }
        }
        vec![self.text(m, body, e)]
    }
}

/// Visit `e` and every sub-expression of it.
fn walk(body: &Body, e: ExprId, f: &mut dyn FnMut(ExprId)) {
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
