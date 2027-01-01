#![forbid(unsafe_code)]
//! `ty` — HM inference, arena union-find, generalisation, exhaustiveness, the
//! per-def type table (doc 02, doc 06).
//!
//! M3. The interned/canonical [`Ty`] is what flows on schemes, what a region/def
//! maps to, and what read-back produces; [`TyVarId`] (in [`unify`]) is the
//! transient union-find variable used only during one inference run. The four
//! load-bearing soundness behaviours from `Sky.Type.*` are reproduced: the
//! wildcard-`any` per-occurrence gate ([`is_polymorphic`]), records + row
//! polymorphism ([`unify::UnionFind::unify`]), the FFI interface-satisfaction
//! axiom (folded into nominal `App` unify + the implements map in [`sig`]), and
//! exhaustiveness ([`exhaustive`]).

use base::Name;

mod bind;
mod check;
pub mod codec_elem;
pub mod counters;
mod db;
mod declstore;
pub mod dictkey;
pub mod encodable;
mod eq_check;
mod exhaustive;
pub mod ffi_iface;
pub mod ffi_sig;
pub mod form_submit;
mod infer;
pub mod nominal;
pub mod numeric;
mod obligations;
pub mod origin_literal;
pub mod pubsub_topic;
pub mod re2_syntax;
pub mod reject_corpus;
mod retained_body;
pub mod session_state;
pub mod shared;
mod sig;
mod sigspine;
mod sql_param_check;
pub mod stdlib_bodies;
pub mod tytable;
mod unify;
mod usefulness;
pub mod variance;

pub use bind::{
    bind_calls, body_has_bind, candidate_and_thens, compute_bind_elaboration, elaborate_body,
    elaborate_with, elaborated_bodies, unchosen_bind, BindElaboration, ElaboratedBody,
};
pub use check::{
    check_modules, check_modules_with_world, check_modules_with_world_without_report_types,
    undefined_types, BodyTableIntake, BodyTypes, CheckOutput, DefType, SigHead, TypeErrorKind,
    TypeMemo, Typer,
};
pub use db::{
    compute_body_types, compute_body_types_elaborated, compute_body_types_into,
    compute_body_types_transient, compute_body_types_with, TyDb,
};
pub use declstore::{SchemeView, SigView, Sigs};
pub use infer::RecordOverlay;
pub use infer::{set_step_budget, step_budget, DEFAULT_STEP_BUDGET, STEPS_PER_EXPR};
pub use sig::{
    body_updates_a_param, caller_param_records, callsite_param_records_for, declared_param_record,
    direct_callees, fold_param_records, record_alias_fields, update_base_defs, variant_arg_types,
    variant_arg_types_qualified, wants_callsite_harvest, CallerParamRecords, ParamRecordSeen,
    World, WorldDecls,
};
pub use sigspine::{SigPart, SigSpine, SigSpines};
// The one irrefutability check (v0.32.0): every binder position, including the
// bind lines of a `let` block, calls it.
pub use exhaustive::{check_binder, first_refutable, Binder};
pub use unify::{ground_shape_scope, GroundShapeScope, SuperType, UnionFind};

/// An arena-allocated type-variable id. Replaces `UF.Point` pointer identity
/// with a plain integer compared by `==` (doc 06, L3).
#[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct TyVarId(pub u32);

/// A canonical / read-back type — what flows on schemes and out of inference.
/// Mirrors `Sky.AST.Canonical.Type`. `Var("any")` is the per-occurrence
/// wildcard (see [`is_polymorphic`]).
#[derive(Eq, Debug)]
pub enum Ty {
    /// A quantifier / rigid type-variable *name* at the canonical level.
    Var(Name),
    /// `a -> b`.
    Fun(Box<Ty>, Box<Ty>),
    /// Nominal application `Name a b …` (home folded into the name for
    /// accept-parity).
    App(Name, Vec<Ty>),
    /// Row-polymorphic record: sorted fields + optional extension var name.
    Record(Vec<(Name, Ty)>, Option<Name>),
    Tuple(Vec<Ty>),
    Unit,
    /// L7 error-recovery sentinel. Unifies with anything, suppresses cascades.
    Error,
}

// A type is as deep as a curried constructor is wide: a record of n fields has
// a constructor `f0 -> f1 -> … -> R` with n arrows, and a generated codec
// carries it. Derived clone, equality, hashing and drop recurse once per arrow,
// and the derived clone of a 12,000-field codec's constructor overflowed a
// 2 MiB LSP worker. Each level goes through `base::ensure_stack` instead. The
// impls follow the derived ones exactly (same fields, same order, the same
// variant index hashed as `isize`).
impl Clone for Ty {
    fn clone(&self) -> Self {
        base::ensure_stack(|| match self {
            Ty::Var(n) => Ty::Var(n.clone()),
            Ty::Fun(a, b) => Ty::Fun(a.clone(), b.clone()),
            Ty::App(n, xs) => Ty::App(n.clone(), xs.clone()),
            Ty::Record(fs, r) => Ty::Record(fs.clone(), r.clone()),
            Ty::Tuple(xs) => Ty::Tuple(xs.clone()),
            Ty::Unit => Ty::Unit,
            Ty::Error => Ty::Error,
        })
    }
}

impl PartialEq for Ty {
    fn eq(&self, other: &Self) -> bool {
        base::ensure_stack(|| match (self, other) {
            (Ty::Var(a), Ty::Var(b)) => a == b,
            (Ty::Fun(a1, b1), Ty::Fun(a2, b2)) => a1 == a2 && b1 == b2,
            (Ty::App(n1, x1), Ty::App(n2, x2)) => n1 == n2 && x1 == x2,
            (Ty::Record(f1, r1), Ty::Record(f2, r2)) => f1 == f2 && r1 == r2,
            (Ty::Tuple(x1), Ty::Tuple(x2)) => x1 == x2,
            (Ty::Unit, Ty::Unit) | (Ty::Error, Ty::Error) => true,
            _ => false,
        })
    }
}

impl std::hash::Hash for Ty {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        base::ensure_stack(|| match self {
            Ty::Var(n) => {
                0isize.hash(state);
                n.hash(state);
            }
            Ty::Fun(a, b) => {
                1isize.hash(state);
                a.hash(state);
                b.hash(state);
            }
            Ty::App(n, xs) => {
                2isize.hash(state);
                n.hash(state);
                xs.hash(state);
            }
            Ty::Record(fs, r) => {
                3isize.hash(state);
                fs.hash(state);
                r.hash(state);
            }
            Ty::Tuple(xs) => {
                4isize.hash(state);
                xs.hash(state);
            }
            Ty::Unit => 5isize.hash(state),
            Ty::Error => 6isize.hash(state),
        })
    }
}

impl Drop for Ty {
    fn drop(&mut self) {
        // Move the children out and drop them inside the guard: the drop glue
        // that runs after this function then finds only leaves.
        match self {
            Ty::Fun(a, b) => {
                let a = std::mem::replace(&mut **a, Ty::Unit);
                let b = std::mem::replace(&mut **b, Ty::Unit);
                base::ensure_stack(move || drop((a, b)));
            }
            Ty::App(_, xs) | Ty::Tuple(xs) if !xs.is_empty() => {
                let xs = std::mem::take(xs);
                base::ensure_stack(move || drop(xs));
            }
            Ty::Record(fs, _) if !fs.is_empty() => {
                let fs = std::mem::take(fs);
                base::ensure_stack(move || drop(fs));
            }
            _ => {}
        }
    }
}

impl Ty {
    /// Split `a -> b` into `(a, b)`, or give the type back. `Ty` has a `Drop`
    /// impl, so a pattern cannot move an arrow's sides out of it; this does.
    pub fn into_fun(mut self) -> Result<(Ty, Ty), Ty> {
        match &mut self {
            Ty::Fun(a, b) => Ok((
                std::mem::replace(&mut **a, Ty::Unit),
                std::mem::replace(&mut **b, Ty::Unit),
            )),
            _ => Err(self),
        }
    }

    /// The elements of a tuple, or the type back (see [`Ty::into_fun`]).
    pub fn into_tuple(mut self) -> Result<Vec<Ty>, Ty> {
        match &mut self {
            Ty::Tuple(xs) => Ok(std::mem::take(xs)),
            _ => Err(self),
        }
    }

    pub fn app(name: &str, args: Vec<Ty>) -> Ty {
        Ty::App(Name::new(name), args)
    }
    pub fn var(name: &str) -> Ty {
        Ty::Var(Name::new(name))
    }

    /// Replace each type variable by its binding in `sub`, the row variable of
    /// an extensible record included. This is the ONE substitution every
    /// alias / constructor instantiation goes through.
    ///
    /// A record's row variable is a type variable like any other: in
    /// `type alias Named r = { r | name : String }`, `Named { age : Int }` is
    /// `{ name : String, age : Int }`. When the row variable is bound to
    /// - a record, its fields are appended after the record's own (a field the
    ///   record already names keeps the record's type) and its own row variable
    ///   (if any) becomes the result's,
    /// - a type variable, that variable becomes the row variable,
    /// - anything else (an unexpanded name, an error), the row is left as it was.
    ///
    /// The earlier per-site copies kept `ext` unchanged, so the argument's
    /// fields were dropped (`Named { count : Int }` lost `count`).
    pub fn subst_vars<F>(&self, sub: &F) -> Ty
    where
        F: Fn(&str) -> Option<Ty>,
    {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| match self {
            Ty::Var(n) => sub(n.as_str()).unwrap_or_else(|| self.clone()),
            Ty::Fun(a, b) => Ty::Fun(Box::new(a.subst_vars(sub)), Box::new(b.subst_vars(sub))),
            Ty::App(n, xs) => Ty::App(n.clone(), xs.iter().map(|x| x.subst_vars(sub)).collect()),
            Ty::Tuple(xs) => Ty::Tuple(xs.iter().map(|x| x.subst_vars(sub)).collect()),
            Ty::Record(fs, ext) => {
                let mut fields: Vec<(Name, Ty)> = fs
                    .iter()
                    .map(|(n, t)| (n.clone(), t.subst_vars(sub)))
                    .collect();
                let ext = match ext {
                    None => None,
                    Some(e) => match sub(e.as_str()) {
                        None => Some(e.clone()),
                        Some(bound) => match &bound {
                            Ty::Var(v) => Some(v.clone()),
                            Ty::Record(more, more_ext) => {
                                for (n, t) in more {
                                    if !fields.iter().any(|(m, _)| m == n) {
                                        fields.push((n.clone(), t.clone()));
                                    }
                                }
                                more_ext.clone()
                            }
                            _ => Some(e.clone()),
                        },
                    },
                };
                Ty::Record(fields, ext)
            }
            Ty::Unit | Ty::Error => self.clone(),
        })
    }

    /// Free type-variable names, in first-seen order (deterministic, L4).
    pub fn free_vars(&self) -> Vec<Name> {
        let mut out = Vec::new();
        self.free_vars_into(&mut out);
        out
    }

    fn free_vars_into(&self, out: &mut Vec<Name>) {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| match self {
            Ty::Var(n) => {
                if !out.contains(n) {
                    out.push(n.clone());
                }
            }
            Ty::Fun(a, b) => {
                a.free_vars_into(out);
                b.free_vars_into(out);
            }
            Ty::App(_, args) | Ty::Tuple(args) => {
                for a in args {
                    a.free_vars_into(out);
                }
            }
            Ty::Record(fields, ext) => {
                for (_, t) in fields {
                    t.free_vars_into(out);
                }
                if let Some(e) = ext {
                    if !out.contains(e) {
                        out.push(e.clone());
                    }
                }
            }
            Ty::Unit | Ty::Error => {}
        })
    }

    /// A compact rendering for spot-checks / hover (not the emission form).
    pub fn render(&self) -> String {
        self.render_mapped(&std::collections::HashMap::new())
    }

    /// Like [`render`](Self::render), but with internal inference-variable names
    /// (`t42`, `r7` — assigned during unification) remapped to clean sequential
    /// names (`a`, `b`, …) for display in hover / diagnostics. User-written
    /// annotation vars (`msg`, `model`, `a`) are kept verbatim, and generated
    /// names never collide with a kept one. This is what turns a hover of
    /// `main : t30` into `main : a` and `{ r61 | count : Int }` into
    /// `{ a | count : Int }`.
    pub fn render_pretty(&self) -> String {
        self.render_pretty_avoiding(&std::collections::HashSet::new())
    }

    /// Like [`render_pretty`](Self::render_pretty), but a generated name is
    /// never one of `avoid` (the names in scope where a message points, so
    /// a type variable does not read as a value of the program).
    pub fn render_pretty_avoiding(&self, avoid: &std::collections::HashSet<String>) -> String {
        let mut kept = std::collections::HashSet::new();
        self.for_each_var(&mut |n| {
            if !is_internal_var(n) {
                kept.insert(n.to_string());
            }
        });
        let mut map: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let mut counter = 0usize;
        let mut used: std::collections::HashSet<String> = kept.clone();
        used.extend(avoid.iter().cloned());
        self.for_each_var(&mut |n| {
            if is_internal_var(n) && !map.contains_key(n) {
                // A minted bounded variable (`comparable12`) shows as its
                // label (`comparable`, then `comparable1`, …), so the bound
                // stays visible in hover and diagnostics.
                let clean = if let Some(label) = unify::SuperType::minted_label(n) {
                    let mut i = 0usize;
                    loop {
                        let cand = if i == 0 {
                            label.to_string()
                        } else {
                            format!("{label}{i}")
                        };
                        i += 1;
                        if !used.contains(&cand) {
                            break cand;
                        }
                    }
                } else {
                    loop {
                        let cand = display_var_name(counter);
                        counter += 1;
                        if !used.contains(&cand) {
                            break cand;
                        }
                    }
                };
                used.insert(clean.clone());
                map.insert(n.to_string(), clean);
            }
        });
        self.render_mapped(&map)
    }

    /// Visit every type/row variable name in first-appearance order.
    fn for_each_var(&self, f: &mut dyn FnMut(&str)) {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| match self {
            Ty::Var(n) => f(n.as_str()),
            Ty::Unit | Ty::Error => {}
            Ty::Fun(a, b) => {
                a.for_each_var(f);
                b.for_each_var(f);
            }
            Ty::App(_, args) | Ty::Tuple(args) => {
                for a in args {
                    a.for_each_var(f);
                }
            }
            Ty::Record(fields, ext) => {
                if let Some(e) = ext {
                    f(e.as_str());
                }
                for (_, t) in fields {
                    t.for_each_var(f);
                }
            }
        })
    }

    fn render_mapped(&self, map: &std::collections::HashMap<String, String>) -> String {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| {
            let sub = |n: &Name| -> String {
                map.get(n.as_str())
                    .cloned()
                    .unwrap_or_else(|| n.as_str().to_string())
            };
            match self {
                Ty::Var(n) => sub(n),
                Ty::Unit => "()".to_string(),
                Ty::Error => "?".to_string(),
                Ty::Fun(a, b) => {
                    let lhs = match a.as_ref() {
                        Ty::Fun(_, _) => format!("({})", a.render_mapped(map)),
                        _ => a.render_mapped(map),
                    };
                    format!("{lhs} -> {}", b.render_mapped(map))
                }
                // Print the BARE name: a module qualifier is an internal identity
                // device (`crate::nominal`), not something a signature should carry.
                // Keeps every rendered signature, snapshot and oracle message
                // byte-identical to before unions became module-qualified.
                Ty::App(n, args) if args.is_empty() => nominal::strip(n.as_str()).to_string(),
                Ty::App(n, args) => {
                    let parts: Vec<String> = args
                        .iter()
                        .map(|a| match a {
                            Ty::App(_, xs) if !xs.is_empty() => {
                                format!("({})", a.render_mapped(map))
                            }
                            Ty::Fun(_, _) => format!("({})", a.render_mapped(map)),
                            _ => a.render_mapped(map),
                        })
                        .collect();
                    format!("{} {}", nominal::strip(n.as_str()), parts.join(" "))
                }
                Ty::Tuple(xs) => {
                    let parts: Vec<String> = xs.iter().map(|t| t.render_mapped(map)).collect();
                    format!("( {} )", parts.join(", "))
                }
                Ty::Record(fields, ext) => {
                    let parts: Vec<String> = fields
                        .iter()
                        .map(|(n, t)| format!("{} : {}", n.as_str(), t.render_mapped(map)))
                        .collect();
                    match ext {
                        Some(e) => format!("{{ {} | {} }}", sub(e), parts.join(", ")),
                        None => format!("{{ {} }}", parts.join(", ")),
                    }
                }
            }
        })
    }
}

/// A variable name is *internal* (an inference artefact worth hiding in hover)
/// when it is `t`/`r` followed by only digits — the shape the unifier mints.
/// User annotation vars (`msg`, `a`, `model`) never match.
fn is_internal_var(n: &str) -> bool {
    let mut chars = n.chars();
    (matches!(chars.next(), Some('t') | Some('r'))
        && !n[1..].is_empty()
        && n[1..].chars().all(|c| c.is_ascii_digit()))
        || unify::SuperType::minted_label(n).is_some()
}

/// The nth display var name: `a`, `b`, … `z`, `a1`, `b1`, …
fn display_var_name(i: usize) -> String {
    let letter = (b'a' + (i % 26) as u8) as char;
    let suffix = i / 26;
    if suffix == 0 {
        letter.to_string()
    } else {
        format!("{letter}{suffix}")
    }
}

/// A HM type scheme: quantified vars + body. Generalisation is via annotations
/// (Sky does not rank-generalise), so `vars` are the annotation's free vars
/// minus `"any"` (doc 06 §"Generalisation & instantiation").
///
/// `PartialEq`/`Eq` are load-bearing for salsa **backdating** of the
/// `type_world` tracked query (Stage D-2): a body-only edit re-executes
/// `World::build` but the resulting schemes are value-equal, so salsa backdates
/// the world and dependent `infer(DefId)` queries validate from memo instead of
/// re-executing. See `skydb::type_world_query`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scheme {
    pub vars: Vec<Name>,
    pub ty: Ty,
}

impl Scheme {
    /// A monomorphic scheme (no quantifiers).
    pub fn mono(ty: Ty) -> Self {
        Scheme {
            vars: Vec::new(),
            ty,
        }
    }

    /// Generalise a type over its free vars (except `"any"`).
    pub fn generalize(ty: Ty) -> Self {
        let vars = ty
            .free_vars()
            .into_iter()
            .filter(|v| v.as_str() != "any")
            .collect();
        Scheme { vars, ty }
    }
}

/// The one true polymorphism predicate (doc 06 §"Wildcard-`any`, per
/// occurrence"). Do NOT replace with `!free.is_empty()`: a `Cfg -> msg` whose
/// only free var is `any` is **not** polymorphic — treating it as polymorphic
/// diverges body↔caller vars under per-call-site re-instantiation and accepts
/// wrong return types.
pub fn is_polymorphic(free: &[Name]) -> bool {
    free.iter().any(|n| n.as_str() != "any")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_any_gate() {
        // StrictHmArityGateSpec wa-a / wp-a.
        assert!(!is_polymorphic(&[Name::new("any")]));
        assert!(is_polymorphic(&[Name::new("msg")]));
        assert!(!is_polymorphic(&[]));
        assert!(is_polymorphic(&[Name::new("any"), Name::new("a")]));
    }

    #[test]
    fn free_vars_dedup_ordered() {
        let t = Ty::Fun(
            Box::new(Ty::var("a")),
            Box::new(Ty::app("List", vec![Ty::var("b"), Ty::var("a")])),
        );
        let fvs: Vec<String> = t
            .free_vars()
            .iter()
            .map(|n| n.as_str().to_string())
            .collect();
        assert_eq!(fvs, vec!["a", "b"]);
    }

    #[test]
    fn renders_function_type() {
        let t = Ty::Fun(Box::new(Ty::app("Int", vec![])), Box::new(Ty::Unit));
        assert_eq!(t.render(), "Int -> ()");
    }

    #[test]
    fn render_pretty_normalises_internal_vars_keeps_user_vars() {
        // Internal inference vars (t30 / r61) → clean a, b, …; the first internal
        // var seen is `a`.
        let t = Ty::Fun(
            Box::new(Ty::Var(Name::from("t30"))),
            Box::new(Ty::Var(Name::from("t30"))),
        );
        assert_eq!(t.render(), "t30 -> t30");
        assert_eq!(t.render_pretty(), "a -> a");

        // A user annotation var (`msg`) is kept; the internal row var is renamed
        // and skips the kept name.
        let rec = Ty::Record(
            vec![(Name::from("count"), Ty::app("Int", vec![]))],
            Some(Name::from("r61")),
        );
        let t2 = Ty::Fun(Box::new(Ty::Var(Name::from("msg"))), Box::new(rec));
        assert_eq!(t2.render_pretty(), "msg -> { a | count : Int }");
    }
}
