//! **`[E2022]` — a `Secret` passed as a SQL parameter (#535).**
//!
//! `Db.exec`, `Db.query`, `Db.queryDecode` and `Db.unsafeFindWhere` take
//! their parameters as `List a`, `Db.findOneByField` / `findManyByField` take
//! the value as `a`, and the `Std.Db.Table` lookups take it as `p`, so HM accepts a `Secret` there. A `Secret` redacts itself,
//! so the driver bound its redacted text: the statement matched no row and
//! returned `Ok`, a silent wrong answer. The fix the stdlib rules ask for is
//! to reveal the text at the one call that needs it
//! (`Db.exec db sql [ Secret.reveal token ]`), or to store and look up a
//! digest.
//!
//! The check runs after solving, like `[E2018]` (`eq_check.rs`), and uses its
//! secret search (inside tuples, records, type arguments and the constructors
//! of a custom type):
//!
//! * A call of a sink ([`SINKS`]) whose argument in the parameter slot holds a
//!   `Secret` or a `Std.Crypto` secret key is refused, in a direct call and in
//!   a `|>` / `<|` pipeline.
//! * A function's parameter that is passed on to a parameter slot of a sink
//!   or of another such function, as a bare reference or inside a list or
//!   tuple literal or a constructor payload there (`[ tok ]`, `[ Just tok ]`),
//!   marks that parameter. A call of the function then checks the argument in that
//!   position, so a helper `run db sql ps = Db.exec db sql ps` called with
//!   `[ token ]` is refused too.
//!
//! Not seen here, and refused only by the runtime: a let-bound helper, a
//! partial application (`List.map (Db.exec db sql) lists`), a point-free
//! helper (`run db = Db.exec db "…"`), and a `Std.Db.Table` row record with a
//! `Secret` field.
//!
//! The runtime refuses a `Secret` bound as a SQL parameter as well
//! (`runtime-go/rt/secret.go`, `Secret.Value`), so a shape this check cannot
//! see (a helper used as a value, a list built through a generic function)
//! is an `Err`, never a silent wrong answer.

use crate::eq_check::{as_local, callee_name, calls, param_local, secret_in, Nominals, Unsafe};
use crate::sig::World;
use base::{DefId, Span};
use hir::{Body, Expr, LocalId, Res};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// The stdlib functions that bind a value as a SQL parameter: (module, name,
/// index of the parameter argument).
const SINKS: &[(&str, &str, usize)] = &[
    ("Std.Db", "exec", 2),
    ("Std.Db", "query", 2),
    ("Std.Db", "queryDecode", 2),
    ("Std.Db", "unsafeFindWhere", 3),
    ("Std.Db", "findOneByField", 3),
    ("Std.Db", "findManyByField", 3),
    ("Std.Db.Table", "select", 3),
    ("Std.Db.Table", "findBy", 3),
    ("Std.Db.Table", "update", 3),
    ("Std.Db.Table", "delete", 3),
];

/// One refused SQL parameter.
#[derive(Clone, Debug)]
pub struct SqlFinding {
    pub def_name: String,
    pub span: Option<Span>,
    /// The function the parameter reaches (`Db.exec`, a helper).
    pub op: String,
    /// The secret type's printed name (`Secret`, `Sign.SecretKey`).
    pub secret: String,
}

#[derive(Default)]
pub struct SqlScan {
    pub found: Vec<SqlFinding>,
    /// Per def: which parameters reach a SQL parameter slot (memo).
    masks: HashMap<DefId, Rc<Vec<bool>>>,
    /// Defs whose mask is being computed (recursion reads an empty mask).
    busy: HashSet<DefId>,
    /// Per nominal name: does a constructor hold a secret (memo).
    nominal_secret: HashMap<String, Option<String>>,
}

/// The sink mask of `def`, when it is one of [`SINKS`].
fn sink_mask(def: DefId, sky: &dyn hir::SkyDb) -> Option<Vec<bool>> {
    let loc = sky.def_loc(def)?;
    let module = sky.module_name(loc.module);
    let (_, _, i) = SINKS
        .iter()
        .find(|(m, n, _)| *m == module && *n == loc.name.as_str())?;
    let mut mask = vec![false; i + 1];
    mask[*i] = true;
    Some(mask)
}

/// The locals an argument in a SQL parameter slot binds: the argument itself,
/// or an element of a list or tuple literal it is (`[ tok ]`, `[ ( 1, tok ) ]`),
/// or the payload of a constructor call in one (`[ Just tok ]`).
fn slot_locals(body: &Body, e: hir::ExprId) -> Vec<LocalId> {
    base::ensure_stack(|| match &body.exprs[e] {
        Expr::List(xs) | Expr::Tuple(xs) => xs.iter().flat_map(|x| slot_locals(body, *x)).collect(),
        Expr::Call(f, args) if matches!(&body.exprs[*f], Expr::Var(Res::Ctor(..))) => {
            args.iter().flat_map(|x| slot_locals(body, *x)).collect()
        }
        _ => as_local(body, e).into_iter().collect(),
    })
}

/// Which parameters of the top-level def `def` reach a SQL parameter slot.
fn def_mask(def: DefId, db: &dyn crate::TyDb, scan: &mut SqlScan) -> Rc<Vec<bool>> {
    if let Some(m) = scan.masks.get(&def) {
        return m.clone();
    }
    let sky = db.as_sky_db();
    if let Some(m) = sink_mask(def, sky) {
        let m = Rc::new(m);
        scan.masks.insert(def, m.clone());
        return m;
    }
    // A project module cannot take the `Std.` or `Sky.` prefix (the loader
    // reserves them for the stdlib), so the prefix names the stdlib.
    // A stdlib function other than a sink never passes its own parameter to
    // a SQL slot, so its body is not read: reading the bodies of every stdlib
    // function an app calls put the `shared-world` gate over its budget.
    let in_stdlib = sky.def_loc(def).is_some_and(|loc| {
        let m = sky.module_name(loc.module);
        m.starts_with("Std.") || m.starts_with("Sky.")
    });
    if in_stdlib || !scan.busy.insert(def) {
        let m = Rc::new(Vec::new());
        if in_stdlib {
            scan.masks.insert(def, m.clone());
        }
        return m;
    }
    let mask = (|| {
        let loc = sky.def_loc(def)?;
        if loc.kind != hir::DefKind::Value {
            return None;
        }
        let elaborated = db.elaborated_body_of(loc.module, def)?;
        let body: &Body = &elaborated;
        let root = body.root?;
        let params: Vec<Option<LocalId>> = if !body.params.is_empty() {
            body.params.iter().map(|p| param_local(body, *p)).collect()
        } else {
            match &body.exprs[root] {
                Expr::Lambda { params, .. } => {
                    params.iter().map(|p| param_local(body, *p)).collect()
                }
                // `run = Db.exec`: the alias has the target's mask.
                Expr::Var(Res::Def(d)) => {
                    let d = *d;
                    return Some((*def_mask(d, db, scan)).clone());
                }
                _ => return None,
            }
        };
        if params.is_empty() {
            return None;
        }
        let mut reaching: HashSet<LocalId> = HashSet::new();
        for (f, args, _) in calls(body) {
            let Expr::Var(Res::Def(d)) = &body.exprs[f] else {
                continue;
            };
            let m = def_mask(*d, db, scan);
            for (i, a) in args.iter().enumerate() {
                if m.get(i).copied().unwrap_or(false) {
                    reaching.extend(slot_locals(body, *a));
                }
            }
        }
        Some(
            params
                .iter()
                .map(|p| p.is_some_and(|p| reaching.contains(&p)))
                .collect(),
        )
    })()
    .unwrap_or_default();
    scan.busy.remove(&def);
    let mask = Rc::new(mask);
    scan.masks.insert(def, mask.clone());
    mask
}

/// Collect the refused SQL parameters of one body.
pub fn scan_body(
    body: &Body,
    expr_ty: &crate::tytable::ExprTypes<'_>,
    world: &World,
    db: &dyn crate::TyDb,
    def_name: &str,
    out: &mut SqlScan,
) {
    let sky = db.as_sky_db();
    let mut memo = std::mem::take(&mut out.nominal_secret);
    let mut found: Vec<SqlFinding> = Vec::new();
    for (f, args, _) in calls(body) {
        let Expr::Var(Res::Def(d)) = &body.exprs[f] else {
            continue;
        };
        let mask = def_mask(*d, db, out);
        if !mask.iter().any(|m| *m) {
            continue;
        }
        for (i, a) in args.iter().enumerate() {
            if !mask.get(i).copied().unwrap_or(false) {
                continue;
            }
            // Only an argument in a SQL slot has its type rebuilt: reading
            // every argument's type made the check grow faster than the
            // program on a large Sky.Spa app (#350 gate,
            // `spa_split_front_end_memory`).
            let Some(t) = expr_ty.get(a) else { continue };
            let mut cx = Nominals {
                world,
                sky,
                memo: &mut memo,
            };
            if let Some(Unsafe::Secret(secret)) = secret_in(&t, &mut cx) {
                found.push(SqlFinding {
                    def_name: def_name.to_string(),
                    span: body.expr_span(*a),
                    op: callee_name(body, f, sky),
                    secret,
                });
                break;
            }
        }
    }
    out.found.extend(found);
    out.nominal_secret = memo;
}

pub fn message(f: &SqlFinding) -> String {
    if f.secret != "Secret" {
        return format!(
            "`{}` binds a `{}` as a SQL parameter. A key redacts itself, so the database \
             would compare or store the redacted text, with no error. Store the key as a \
             sealed value (`Crypto.xchachaSeal`) or its digest, never the key itself. See \
             docs/errors/E2022-secret-sql-parameter.md",
            f.op, f.secret
        );
    }
    format!(
        "`{}` binds a `{}` as a SQL parameter. A `{}` redacts itself, so the database \
         would compare the redacted text and match no row, with no error. Pass the \
         text at this one call with `Secret.reveal`, for example \
         `Db.exec db sql [ Secret.reveal token ]`, or store a digest of the secret \
         (`Crypto.sha256 (Secret.reveal token)`) and look the row up by it. See \
         docs/errors/E2022-secret-sql-parameter.md",
        f.op, f.secret, f.secret
    )
}

pub fn suggestion() -> String {
    "Pass `Secret.reveal secret` at the call that needs the text, or look the row up by a \
     digest of the secret."
        .to_string()
}
