//! **`[E2020]` — the rules of `Std.Session` state (#374).**
//!
//! An app keeps server-only data for each session in one typed record,
//! declared once with `App.withSessionState st` (or `Live.withSessionState`)
//! and read and written by server code with `Session.get st` and
//! `Session.update f st`. The record never goes to the browser. The checker
//! keeps that true on every target, because the model and every `Msg` reach
//! the browser on a client target (`web:app` and the other Sky.Spa targets):
//!
//! * the state type (aliases expanded) and `Session.State` itself never
//!   appear in the model, in a payload of a `Msg` constructor, or in the
//!   payload of a pub/sub topic;
//! * the app declares the state once: a second `withSessionState` is refused;
//! * `Session.get` / `Session.update` take the handle the app declared: a
//!   call on another handle, or a call in a program with no
//!   `withSessionState`, is refused (it could only fail with `NoSession`).
//!
//! A state type that is a plain value (`Int`, `String`, `List String`) is
//! not looked for in the model, because the same type there says nothing
//! about where its value came from. `Session.State` itself is always
//! refused. The stdlib's own bodies are not scanned.

use crate::sig::World;
use crate::{Scheme, Ty};
use base::{DefId, Span};
use hir::{Body, Expr, ExprId, Res, SkyDb};
use std::collections::HashMap;

/// One `withSessionState st app` site.
#[derive(Clone, Debug)]
pub struct Registration {
    /// `s` of `Session.State s`.
    pub state: Ty,
    /// The model and the Msg type of the app the builder is applied to.
    pub model: Option<Ty>,
    pub msg: Option<Ty>,
    /// The handle, when it is a top-level name (`basket`).
    pub handle: Option<DefId>,
    pub handle_name: Option<String>,
    pub module: String,
    pub def_name: String,
    pub span: Option<Span>,
}

/// One `Session.get` / `Session.update` site.
#[derive(Clone, Debug)]
pub struct Use {
    pub func: String,
    /// `s` of the `Session.State s` the call takes.
    pub state: Option<Ty>,
    pub handle: Option<DefId>,
    pub handle_name: Option<String>,
    pub module: String,
    pub def_name: String,
    pub span: Option<Span>,
}

/// A pub/sub payload type that a typed topic (`Topic a`) names.
#[derive(Clone, Debug)]
pub struct TopicUse {
    pub payload: Ty,
    pub module: String,
    pub def_name: String,
    pub span: Option<Span>,
}

/// Everything the scan of the program's bodies collects.
#[derive(Default, Debug)]
pub struct SessionScan {
    pub regs: Vec<Registration>,
    pub uses: Vec<Use>,
    pub topics: Vec<TopicUse>,
}

/// One `[E2020]` finding.
#[derive(Clone, Debug)]
pub struct Finding {
    pub module: String,
    pub span: Option<Span>,
    pub message: String,
    pub label: &'static str,
}

const DOC: &str = "See docs/errors/E2020-session-state.md";

fn is_builder(module: &str, func: &str) -> bool {
    func == "withSessionState" && (module == "Std.App" || module == "Std.Live")
}

fn is_session_call(module: &str, func: &str) -> bool {
    module == "Std.Session" && (func == "get" || func == "update")
}

/// `Std.Session.State` (the opaque handle type), by its folded name.
fn is_state_handle(name: &str) -> bool {
    name == "Std.Session.State" || name == "Session.State"
}

/// The `s` of a `Session.State s`.
fn state_arg(t: &Ty) -> Option<Ty> {
    match t {
        Ty::App(n, args) if is_state_handle(n.as_str()) && args.len() == 1 => Some(args[0].clone()),
        _ => None,
    }
}

/// The parameter types of a function type, in order.
fn params(t: &Ty) -> Vec<Ty> {
    let mut out = Vec::new();
    let mut cur = t;
    while let Ty::Fun(a, b) = cur {
        out.push((**a).clone());
        cur = b;
    }
    out
}

/// The model and Msg types of a `Std.App` `App f s page model msg key` or a
/// `Std.Live` `AppConfig model msg`.
fn model_and_msg(app: &Ty) -> (Option<Ty>, Option<Ty>) {
    match app {
        Ty::App(n, args) => {
            let tail = crate::nominal::base(n.as_str());
            if tail == "App" && args.len() == 6 {
                (Some(args[3].clone()), Some(args[4].clone()))
            } else if tail == "AppConfig" && args.len() == 2 {
                (Some(args[0].clone()), Some(args[1].clone()))
            } else {
                (None, None)
            }
        }
        _ => (None, None),
    }
}

fn top_def(body: &Body, e: ExprId) -> Option<DefId> {
    match &body.exprs[e] {
        Expr::Var(Res::Def(d)) => Some(*d),
        _ => None,
    }
}

/// Collect the session state sites of one body.
pub fn scan_body(
    body: &Body,
    expr_ty: &crate::tytable::ExprTypes<'_>,
    sky: &dyn SkyDb,
    module: &str,
    def_name: &str,
    out: &mut SessionScan,
) {
    if module.starts_with("Std.") || module.starts_with("Sky.") {
        return;
    }
    let apps = crate::form_submit::applications(body);
    let name_of = |d: DefId| sky.def_loc(d).map(|l| l.name.as_str().to_string());
    for (eid, expr) in body.exprs.iter() {
        let Expr::Var(res @ Res::Def(_)) = expr else {
            continue;
        };
        let Some((m, f)) = crate::form_submit::callee_name(&Expr::Var(res.clone()), sky) else {
            continue;
        };
        let span = body.expr_span(eid);
        if is_builder(&m, &f) {
            let Some(t) = expr_ty.get(&eid) else { continue };
            let ps = params(&t);
            let Some(state) = ps.first().and_then(state_arg) else {
                continue;
            };
            let (model, msg) = ps.get(1).map(model_and_msg).unwrap_or((None, None));
            let handle = apps
                .iter()
                .find(|(callee, args, _)| *callee == eid && !args.is_empty())
                .and_then(|(_, args, _)| top_def(body, args[0]));
            out.regs.push(Registration {
                state,
                model,
                msg,
                handle,
                handle_name: handle.and_then(name_of),
                module: module.to_string(),
                def_name: def_name.to_string(),
                span,
            });
            continue;
        }
        if is_session_call(&m, &f) {
            let t = expr_ty.get(&eid);
            let ps = t.as_ref().map(params).unwrap_or_default();
            // `get st` takes the handle first, `update f st` second.
            let at = if f == "get" { 0 } else { 1 };
            let state = ps.get(at).and_then(state_arg);
            let handle_expr = if at == 0 {
                apps.iter()
                    .find(|(callee, args, _)| *callee == eid && !args.is_empty())
                    .map(|(_, args, _)| args[0])
            } else {
                apps.iter().find_map(|(callee, args, _)| {
                    if *callee == eid && args.len() >= 2 {
                        return Some(args[1]);
                    }
                    // `st |> Session.update f`: the callee is `Session.update f`.
                    match &body.exprs[*callee] {
                        Expr::Call(inner, inner_args)
                            if *inner == eid && inner_args.len() == 1 && !args.is_empty() =>
                        {
                            Some(args[0])
                        }
                        _ => None,
                    }
                })
            };
            let handle = handle_expr.and_then(|h| top_def(body, h));
            out.uses.push(Use {
                func: f,
                state,
                handle,
                handle_name: handle.and_then(name_of),
                module: module.to_string(),
                def_name: def_name.to_string(),
                span,
            });
            continue;
        }
        // A typed topic (`PubSub.topicFamily`, `Cmd.publishTo`,
        // `Sub.subscribeTo`): the payload type is part of the topic's type.
        let pubsub = matches!(m.as_str(), "Std.PubSub" | "Std.Cmd" | "Std.Sub");
        if pubsub {
            if let Some(t) = expr_ty.get(&eid) {
                let mut payloads = Vec::new();
                topic_payloads(&t, &mut payloads);
                for p in payloads {
                    out.topics.push(TopicUse {
                        payload: p,
                        module: module.to_string(),
                        def_name: def_name.to_string(),
                        span,
                    });
                }
            }
        }
    }
}

/// Every `a` of a `Topic a` / `TopicFamily k a` inside `t`.
fn topic_payloads(t: &Ty, out: &mut Vec<Ty>) {
    base::ensure_stack(|| match t {
        Ty::App(n, args) => {
            let tail = crate::nominal::base(n.as_str());
            if n.as_str().starts_with("Std.PubSub") && (tail == "Topic" || tail == "TopicFamily") {
                if let Some(last) = args.last() {
                    out.push(last.clone());
                }
            }
            for a in args {
                topic_payloads(a, out);
            }
        }
        Ty::Fun(a, b) => {
            topic_payloads(a, out);
            topic_payloads(b, out);
        }
        Ty::Record(fs, _) => fs.iter().for_each(|(_, x)| topic_payloads(x, out)),
        Ty::Tuple(xs) => xs.iter().for_each(|x| topic_payloads(x, out)),
        _ => {}
    })
}

/// `t` with every record's fields in name order, so two spellings of one
/// record compare equal (a constructor's payload keeps its source order).
fn norm(t: &Ty) -> Ty {
    base::ensure_stack(|| match t {
        Ty::Record(fs, row) => {
            let mut fs: Vec<_> = fs.iter().map(|(n, x)| (n.clone(), norm(x))).collect();
            fs.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
            Ty::Record(fs, row.clone())
        }
        Ty::App(n, args) => Ty::App(n.clone(), args.iter().map(norm).collect()),
        Ty::Fun(a, b) => Ty::Fun(Box::new(norm(a)), Box::new(norm(b))),
        Ty::Tuple(xs) => Ty::Tuple(xs.iter().map(norm).collect()),
        other => other.clone(),
    })
}

/// A state type that identifies the state: a record, or a type of the
/// program's own. A plain value type (`Int`, `List String`) does not.
fn distinctive(t: &Ty) -> bool {
    match t {
        Ty::Record(..) => true,
        Ty::Tuple(xs) => xs.iter().any(distinctive),
        Ty::App(n, args) => {
            let n = n.as_str();
            let builtin = n.starts_with("Std.")
                || n.starts_with("Sky.")
                || matches!(
                    crate::nominal::base(n),
                    "Int"
                        | "Float"
                        | "String"
                        | "Bool"
                        | "Char"
                        | "List"
                        | "Maybe"
                        | "Dict"
                        | "Set"
                        | "Result"
                        | "Array"
                );
            !builtin || args.iter().any(distinctive)
        }
        _ => false,
    }
}

/// Is `t` itself the session state `state`, or a `Session.State` handle? Not
/// recursive: the caller walks the type (the Sky.Spa split's never-on-wire
/// set walks it with the program's union payloads). A plain state type
/// (`Int`) matches only the handle (see the module doc).
pub fn is_state_type(t: &Ty, state: &Ty) -> bool {
    if let Ty::App(n, _) = t {
        if is_state_handle(n.as_str()) {
            return true;
        }
    }
    distinctive(state)
        && std::mem::discriminant(t) == std::mem::discriminant(state)
        && norm(t) == norm(state)
}

/// Finds the state inside a type, through the payloads of the program's own
/// unions.
struct Finder<'a> {
    world: &'a World,
    sky: &'a dyn SkyDb,
    state: &'a Ty,
    distinctive: bool,
    unions: HashMap<String, Vec<(String, Scheme)>>,
}

impl<'a> Finder<'a> {
    fn ctors(&mut self, name: &str) -> Vec<(String, Scheme)> {
        if let Some(c) = self.unions.get(name) {
            return c.clone();
        }
        let c = crate::obligations::union_ctors(self.world, self.sky, name);
        self.unions.insert(name.to_string(), c.clone());
        c
    }

    /// The rendering of the part of `t` that is the state, when there is one.
    fn find(&mut self, t: &Ty, seen: &mut Vec<String>) -> Option<String> {
        base::ensure_stack(|| {
            if self.distinctive
                && std::mem::discriminant(t) == std::mem::discriminant(self.state)
                && norm(t) == *self.state
            {
                return Some(self.state.render_pretty());
            }
            match t {
                Ty::App(n, args) => {
                    if is_state_handle(n.as_str()) {
                        return Some(t.render_pretty());
                    }
                    for a in args {
                        if let Some(r) = self.find(a, seen) {
                            return Some(r);
                        }
                    }
                    let name = n.as_str().to_string();
                    if name.starts_with("Std.") || name.starts_with("Sky.") {
                        return None;
                    }
                    if seen.contains(&name) {
                        return None;
                    }
                    seen.push(name.clone());
                    for (_, s) in self.ctors(&name) {
                        for p in params(&s.ty) {
                            if let Some(r) = self.find(&p, seen) {
                                return Some(r);
                            }
                        }
                    }
                    None
                }
                Ty::Record(fs, _) => fs.iter().find_map(|(_, x)| self.find(x, seen)),
                Ty::Tuple(xs) => xs.iter().find_map(|x| self.find(x, seen)),
                // A function is not data that crosses the wire.
                _ => None,
            }
        })
    }
}

fn shown(name: &Option<String>) -> String {
    name.as_ref()
        .map(|n| format!("`{n}`"))
        .unwrap_or_else(|| "the declared handle".to_string())
}

/// Decide the rules over the whole program. `topic_sites` are the literal
/// pub/sub topics of `[E2011]` (their payload types).
pub(crate) fn findings(
    scan: &SessionScan,
    topic_sites: &[crate::pubsub_topic::TopicSite],
    world: &World,
    sky: &dyn SkyDb,
) -> Vec<Finding> {
    let mut out = Vec::new();
    // Exactly one declaration.
    if let Some(first) = scan.regs.first() {
        for extra in scan.regs.iter().skip(1) {
            out.push(Finding {
                module: extra.module.clone(),
                span: extra.span,
                label: "a second session state",
                message: format!(
                    "[{}] the app declares its session state more than once \
                     (`withSessionState` is also used in `{}` in {}). An app has one session \
                     state: put every server-only value in one record type and declare it \
                     with one `withSessionState`. {DOC}",
                    extra.def_name, first.def_name, first.module
                ),
            });
        }
    }
    // Every Session call takes the declared handle.
    for u in &scan.uses {
        let Some(reg) = scan.regs.first() else {
            out.push(Finding {
                module: u.module.clone(),
                span: u.span,
                label: "no session state is declared",
                message: format!(
                    "[{}] `Session.{}` is used, but the app declares no session state, so the \
                     call could only fail with `NoSession`. Declare the state once on the app: \
                     `|> App.withSessionState {}` (or `Live.withSessionState` on a hand-written \
                     Sky.Live app). {DOC}",
                    u.def_name,
                    u.func,
                    u.handle_name.as_deref().unwrap_or("st")
                ),
            });
            continue;
        };
        let other_def = match (u.handle, reg.handle) {
            (Some(a), Some(b)) => a != b,
            _ => false,
        };
        // A handle of another state type. A type variable (a helper that
        // takes any handle) is decided at its callers.
        let other_ty = match &u.state {
            Some(s) => s.free_vars().is_empty() && norm(s) != norm(&reg.state),
            None => false,
        };
        if other_def || other_ty {
            out.push(Finding {
                module: u.module.clone(),
                span: u.span,
                label: "this handle is not the declared session state",
                message: format!(
                    "[{}] `Session.{}` takes {}, but the app declares {} with \
                     `withSessionState`. Only the declared state is stored. Use {} here. {DOC}",
                    u.def_name,
                    u.func,
                    shown(&u.handle_name),
                    shown(&reg.handle_name),
                    shown(&reg.handle_name),
                ),
            });
        }
    }
    // The state never in the model, a Msg payload or a topic payload.
    for reg in &scan.regs {
        let mut finder = Finder {
            world,
            sky,
            state: &norm(&reg.state),
            distinctive: distinctive(&reg.state),
            unions: HashMap::new(),
        };
        let state_name = reg.state.render_pretty();
        if let Some(model) = &reg.model {
            if let Some(hit) = finder.find(model, &mut Vec::new()) {
                out.push(Finding {
                    module: reg.module.clone(),
                    span: reg.span,
                    label: "the session state is declared here",
                    message: format!(
                        "[{}] the model holds the session state (`{hit}`). The model goes to \
                         the browser on a client target (`web:app`), so the state would too. \
                         Keep `{state_name}` out of the model: read it in a server branch with \
                         `Session.get` and put only what the page shows in the model. {DOC}",
                        reg.def_name
                    ),
                });
            }
        }
        if let Some(Ty::App(msg_name, _)) = &reg.msg {
            let mut seen = vec![msg_name.as_str().to_string()];
            for (ctor, s) in finder.ctors(msg_name.as_str()) {
                let hit = params(&s.ty).iter().find_map(|p| finder.find(p, &mut seen));
                if let Some(hit) = hit {
                    out.push(Finding {
                        module: reg.module.clone(),
                        span: reg.span,
                        label: "the session state is declared here",
                        message: format!(
                            "[{}] the Msg constructor `{ctor}` carries the session state \
                             (`{hit}`). A Msg goes to the browser on a client target \
                             (`web:app`), so the state would too. Give `{ctor}` only what the \
                             page needs: map the task first, for example \
                             `Session.update f st |> Task.map summary`. {DOC}",
                            reg.def_name
                        ),
                    });
                }
            }
        }
        let literal = topic_sites
            .iter()
            .map(|s| (&s.ty, &s.module, &s.def_name, s.span));
        let typed = scan
            .topics
            .iter()
            .map(|s| (&s.payload, &s.module, &s.def_name, s.span));
        for (payload, module, def_name, span) in literal.chain(typed) {
            if let Some(hit) = finder.find(payload, &mut Vec::new()) {
                out.push(Finding {
                    module: module.clone(),
                    span,
                    label: "this topic carries the session state",
                    message: format!(
                        "[{def_name}] a pub/sub topic carries the session state (`{hit}`). A \
                         topic's payload reaches every subscriber, the browser included. \
                         Publish only what the subscribers need, never `{state_name}`. {DOC}"
                    ),
                });
            }
        }
    }
    // One finding per place and text.
    let mut seen: Vec<(String, Option<Span>, String)> = Vec::new();
    out.retain(|f| {
        let key = (f.module.clone(), f.span, f.message.clone());
        if seen.contains(&key) {
            false
        } else {
            seen.push(key);
            true
        }
    });
    out
}
