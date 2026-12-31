//! The start-up check of `Origin.fromEnv` (v0.35.6,
//! `sky-stdlib/Sky/Core/Http/Origin.sky`).
//!
//! A top-level value is a lazy CAF, so a variable that `Origin.fromEnv` reads
//! would otherwise be read only at the first request that uses it. The build
//! collects every `Origin.fromEnv` whose argument is a string literal or a
//! zero-parameter `String` constant of the project, in the modules the entry
//! reaches, and `main` calls `rt.OriginCheckEnv(names...)` before it serves
//! anything (`LowerConfig.origin_envs`, `lower_main`). A name computed at run
//! time is checked when it is first read instead.

use crate::security::engine::flatten;
use base::{DefId, ModuleId};
use hir::{Body, Expr, ExprId, Res};
use std::collections::BTreeSet;
use ty::TyDb;

/// `Some(true)` when `head` is `Sky.Core.Http.Origin.fromEnv` (required),
/// `Some(false)` for `fromEnvOr` (optional: it has a fallback).
fn from_env_kind(db: &dyn TyDb, body: &Body, head: ExprId) -> Option<bool> {
    match &body.exprs[head] {
        Expr::Var(Res::Def(d)) => db.def_loc(*d).and_then(|l| {
            if db.module_name(l.module) != "Sky.Core.Http.Origin" {
                return None;
            }
            match l.name.as_str() {
                "fromEnv" => Some(true),
                "fromEnvOr" => Some(false),
                _ => None,
            }
        }),
        _ => None,
    }
}

/// The text of `e` when it is a non-empty literal or a zero-parameter
/// constant of `project` whose body is one.
fn literal(db: &dyn TyDb, project: &[ModuleId], body: &Body, e: ExprId) -> Option<String> {
    match &body.exprs[e] {
        Expr::Str(s) if !s.is_empty() => Some(s.to_string()),
        Expr::Var(Res::Def(d)) => constant(db, project, *d),
        _ => None,
    }
}

fn constant(db: &dyn TyDb, project: &[ModuleId], d: DefId) -> Option<String> {
    let loc = db.def_loc(d)?;
    if !project.contains(&loc.module) {
        return None;
    }
    let b = db.elaborated_body_of(loc.module, d)?;
    let b: &Body = &b;
    if !b.params.is_empty() {
        return None;
    }
    match &b.exprs[b.root?] {
        Expr::Str(s) if !s.is_empty() => Some(s.to_string()),
        _ => None,
    }
}

/// Every `Origin.fromEnv "<literal>"` (required) and
/// `Origin.fromEnvOr "<literal>"` (optional) in `modules` (each a module of
/// `project`): `(module, top-level definition, variable, required)`, sorted.
/// The lowering keeps the ones of the definitions it emits.
pub fn startup_names(
    db: &dyn TyDb,
    project: &[ModuleId],
    modules: &[ModuleId],
) -> Vec<(String, String, String, bool)> {
    let mut out = BTreeSet::new();
    let mut defs = BTreeSet::new();
    for m in modules {
        for td in &db.resolve(*m).top_defs {
            if !defs.insert(td.def) {
                continue;
            }
            let Some(body) = db.elaborated_body_of(*m, td.def) else {
                continue;
            };
            let body: &Body = &body;
            for (e, _) in body.exprs.iter() {
                let Some((head, args)) = flatten(body, e) else {
                    continue;
                };
                let Some(req) = from_env_kind(db, body, head) else {
                    continue;
                };
                if let Some(name) = args.first().and_then(|a| literal(db, project, body, *a)) {
                    out.insert((
                        db.module_name(*m).to_string(),
                        td.name.as_str().to_string(),
                        name,
                        req,
                    ));
                }
            }
        }
    }
    out.into_iter().collect()
}
