//! Pattern usefulness (Maranget, "Warnings for pattern matching", JFP 2007):
//! the ONE exhaustiveness algorithm of the checker (doc 06 §"Exhaustiveness").
//!
//! A `case` is exhaustive when no value vector is missed by the matrix of its
//! arm patterns. [`missing`] answers that question for a whole matrix, at every
//! depth: a missing `Err e` under `Ok (Just v)`, a missing `( Save, Settings )`
//! in a `case ( msg, model.page )`, a missing `[]` next to `x :: xs`. When a
//! value is missed it returns WITNESSES, patterns that show a value no arm
//! takes, which the diagnostic prints.
//!
//! The constructor set of a column (its signature) comes from the type of the
//! constructors in it, never from a name:
//!
//! * a union: the members of the union the constructor's `CtorRef::type_`
//!   names (`World::union_members_by_def`, doc 13 D1). Only a constructor
//!   that carries no resolved union (a builtin known by name) falls back to
//!   the by-name tables.
//! * `Bool`: `True` and `False`. A list: `[]` and `::`. A tuple of n (and
//!   `()`): one constructor, a product. A record pattern binds fields and
//!   matches every record, so it is a wildcard here.
//! * a literal (Int, Float, String, Char): an infinite domain. Its column is
//!   complete only with a wildcard row.
//! * a constructor whose union is unknown: infinite, like a literal. A column
//!   of wildcards alone needs no signature and stays lenient.
//!
//! The search is bounded by a step budget ([`STEP_BUDGET`]). A match the
//! budget cannot prove is reported as too complex ([`Outcome::TooComplex`]):
//! the check fails closed and asks for a `_ ->` branch.
//!
//! Redundant (unreachable) arms are not reported: see doc 06.

use crate::sig::World;
use base::DefId;
use hir::{Body, PatId, Pattern};
use std::collections::HashMap;
use std::sync::Arc as Rc; // `Arc`: the wildcard is a `static`.

/// The most search steps one matrix may take (one step = one call, plus one
/// per row of each specialised matrix). Calibrated in v0.32.6: the largest
/// `case` in `apps/ledger` takes 51 steps, `apps/fieldbook` 71, `apps/relay`
/// 22, the largest in any example or `sky-bundled` app 303
/// (`64-app-native`), and the largest in the 1400-arm Sky.Spa app of the
/// build-memory gate (`xtask bench-gen --spa`) 18,211. A synthetic
/// `case ( msg, model.page )` that names all 100 x 30 pairs explicitly takes
/// 27,203 (the test below). The budget is about seventy times that, so only a
/// match no person writes reaches it, and such a match fails closed (doc 06
/// §"Exhaustiveness").
pub const STEP_BUDGET: u64 = 2_000_000;

/// The most witnesses one diagnostic lists.
const MAX_WITNESSES: usize = 5;

/// What a column's constructors are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A union with a known member list (name, arity), in declaration order.
    Union(Rc<Vec<(String, usize)>>),
    /// A constructor whose union is unknown: infinite.
    Unknown,
    Bool,
    List,
    Tuple(usize),
    /// A literal of one kind (`"Int"`, `"Float"`, `"String"`, `"Char"`).
    Lit(&'static str),
}

/// A pattern of the matrix, or a witness.
#[derive(Clone, Debug)]
pub(crate) enum Pat {
    Wild,
    Con {
        kind: Kind,
        /// The constructor's name (a union member, `True`, `[]`, `::`, the
        /// literal's text, or empty for a tuple).
        name: String,
        args: Vec<Pat>,
    },
}

static WILD: Pat = Pat::Wild;

impl Pat {
    fn is_wild(&self) -> bool {
        matches!(self, Pat::Wild)
    }
}

/// The result of an exhaustiveness question.
#[derive(Debug)]
pub enum Outcome {
    /// Every value is matched.
    Exhaustive,
    /// These values are not matched (at least one, at most [`MAX_WITNESSES`]),
    /// printed as Sky patterns. `open_union_hint` is set when a witness is the
    /// `Domain` member of `Sky.Core.Error.ErrorDetails`.
    Missing {
        witnesses: Vec<String>,
        open_union_hint: bool,
    },
    /// The search took more than [`STEP_BUDGET`] steps.
    TooComplex,
}

/// Lowers HIR patterns to [`Pat`], resolving each constructor's union once.
pub(crate) struct Lowerer<'a> {
    body: &'a Body,
    world: &'a World,
    by_def: HashMap<DefId, Rc<Vec<(String, usize)>>>,
    by_name: HashMap<String, Rc<Vec<(String, usize)>>>,
}

/// The bare name of a possibly qualified constructor (`Page.Home` → `Home`).
fn bare(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

impl<'a> Lowerer<'a> {
    pub(crate) fn new(body: &'a Body, world: &'a World) -> Self {
        Lowerer {
            body,
            world,
            by_def: HashMap::new(),
            by_name: HashMap::new(),
        }
    }

    /// Each member with its arity. The arity of a member is read from its
    /// constructor scheme; it only shapes a printed witness (`Leaf _`), since
    /// every constructor the search specialises on comes with its own pattern.
    fn with_arities(&self, members: &[String]) -> Rc<Vec<(String, usize)>> {
        Rc::new(
            members
                .iter()
                .map(|m| {
                    // Walk the stored scheme in place. `get_scheme` would
                    // rebuild the whole owned type of every member, once per
                    // `case` on the union: on the 1400-member `Msg` of the
                    // large Sky.Spa app that made `scheme_rebuild` grow
                    // faster than the program (#350 gate,
                    // `spa_split_front_end_memory`).
                    let arity = self
                        .world
                        .ctors()
                        .get(m.as_str())
                        .map(|s| {
                            let mut n = 0;
                            let mut t = s.ty();
                            while let crate::tytable::TyNode::Fun(_, r) = t.node() {
                                n += 1;
                                t = t.at(*r);
                            }
                            n
                        })
                        .unwrap_or(0);
                    (m.clone(), arity)
                })
                .collect(),
        )
    }

    fn union_kind(&mut self, ctor: Option<&hir::CtorRef>, name: &str) -> Kind {
        if let Some(cr) = ctor {
            if let Some(k) = self.by_def.get(&cr.type_) {
                return Kind::Union(k.clone());
            }
            if let Some(members) = self.world.union_members_by_def.get(&cr.type_) {
                let k = self.with_arities(members);
                self.by_def.insert(cr.type_, k.clone());
                return Kind::Union(k);
            }
        }
        // A builtin constructor (`Just`, `Ok`) can be known by name only.
        let n = bare(name);
        let Some(u) = self.world.ctor_union.get(n) else {
            return Kind::Unknown;
        };
        if let Some(k) = self.by_name.get(u) {
            return Kind::Union(k.clone());
        }
        match self.world.union_ctors.get(u) {
            Some(members) if members.iter().any(|m| m == n) => {
                let k = self.with_arities(members);
                self.by_name.insert(u.clone(), k.clone());
                Kind::Union(k)
            }
            _ => Kind::Unknown,
        }
    }

    pub(crate) fn lower(&mut self, p: PatId) -> Pat {
        let body = self.body;
        match &body.pats[p] {
            Pattern::Anything
            | Pattern::Var(_)
            | Pattern::Record(_)
            | Pattern::Unit
            | Pattern::Error => Pat::Wild,
            Pattern::Alias(inner, _) => self.lower(*inner),
            Pattern::Tuple(xs) => Pat::Con {
                kind: Kind::Tuple(xs.len()),
                name: String::new(),
                args: xs.iter().map(|&x| self.lower(x)).collect(),
            },
            Pattern::Ctor { ctor, name, args } => {
                let kind = self.union_kind(ctor.as_ref(), name.as_str());
                Pat::Con {
                    kind,
                    name: bare(name.as_str()).to_string(),
                    args: args.iter().map(|&a| self.lower(a)).collect(),
                }
            }
            Pattern::Bool(b) => Pat::Con {
                kind: Kind::Bool,
                name: if *b { "True" } else { "False" }.to_string(),
                args: Vec::new(),
            },
            Pattern::Int(i) => lit("Int", i.to_string()),
            Pattern::Float(f) => lit("Float", format!("{f:?}")),
            Pattern::Str(s) => lit("String", s.to_string()),
            Pattern::Chr(c) => lit("Char", c.to_string()),
            Pattern::List(xs) => {
                let mut acc = nil();
                for &x in xs.iter().rev() {
                    acc = cons(self.lower(x), acc);
                }
                acc
            }
            Pattern::Cons(h, t) => {
                let h = self.lower(*h);
                let t = self.lower(*t);
                cons(h, t)
            }
        }
    }
}

fn lit(kind: &'static str, text: String) -> Pat {
    Pat::Con {
        kind: Kind::Lit(kind),
        name: text,
        args: Vec::new(),
    }
}

fn nil() -> Pat {
    Pat::Con {
        kind: Kind::List,
        name: "[]".to_string(),
        args: Vec::new(),
    }
}

fn cons(h: Pat, t: Pat) -> Pat {
    Pat::Con {
        kind: Kind::List,
        name: "::".to_string(),
        args: vec![h, t],
    }
}

/// Is the one-column matrix of `arms` exhaustive? The patterns are the arms
/// of a `case` in order, or the single pattern of a binder.
pub fn check_arms(body: &Body, world: &World, arms: &[PatId]) -> Outcome {
    let mut low = Lowerer::new(body, world);
    let pats: Vec<Pat> = arms.iter().map(|&p| low.lower(p)).collect();
    check_pats(&pats, STEP_BUDGET)
}

/// [`check_arms`] over lowered patterns, with an explicit budget (tests).
pub(crate) fn check_pats(pats: &[Pat], budget: u64) -> Outcome {
    let rows: Vec<Vec<&Pat>> = pats.iter().map(|p| vec![p]).collect();
    let mut s = Search {
        steps: 0,
        budget,
        hint: false,
    };
    let r = s.missing(&rows, 1);
    match r {
        Err(TooComplex) => Outcome::TooComplex,
        Ok(ws) if ws.is_empty() => Outcome::Exhaustive,
        Ok(ws) => Outcome::Missing {
            witnesses: ws.iter().map(|w| render(&w[0], false)).collect(),
            open_union_hint: s.hint,
        },
    }
}

struct TooComplex;

struct Search {
    steps: u64,
    budget: u64,
    hint: bool,
}

/// The kind of a column, from its constructor heads. `None` when the
/// column holds wildcards only, or heads of two kinds (a type error, which
/// the type checker reports; the column is then not forced).
fn column_kind(rows: &[Vec<&Pat>]) -> Option<Option<Kind>> {
    let mut kind: Option<&Kind> = None;
    for r in rows {
        if let Pat::Con { kind: k, .. } = r[0] {
            match kind {
                None => kind = Some(k),
                // A resolved union wins over an unresolved head of the same
                // column, so its member list decides completeness.
                Some(Kind::Unknown) if matches!(k, Kind::Union(_)) => kind = Some(k),
                Some(prev) if same_kind(prev, k) => {}
                Some(_) => return None,
            }
        }
    }
    Some(kind.cloned())
}

fn same_kind(a: &Kind, b: &Kind) -> bool {
    match (a, b) {
        (Kind::Union(x), Kind::Union(y)) => Rc::ptr_eq(x, y) || x == y,
        // An unknown constructor next to a known one: one type, its union not
        // resolved for every arm. Treated as the same column.
        (Kind::Unknown, Kind::Union(_)) | (Kind::Union(_), Kind::Unknown) => true,
        _ => a == b,
    }
}

impl Search {
    fn tick(&mut self, n: usize) -> Result<(), TooComplex> {
        self.steps += n as u64 + 1;
        if self.steps > self.budget {
            Err(TooComplex)
        } else {
            Ok(())
        }
    }

    /// The value vectors of width `n` no row of `rows` matches (at most
    /// [`MAX_WITNESSES`]); empty when the matrix is exhaustive.
    fn missing(&mut self, rows: &[Vec<&Pat>], n: usize) -> Result<Vec<Vec<Pat>>, TooComplex> {
        self.tick(rows.len())?;
        if rows.is_empty() {
            return Ok(vec![vec![Pat::Wild; n]]);
        }
        if n == 0 || rows.iter().any(|r| r.iter().all(|p| p.is_wild())) {
            return Ok(Vec::new());
        }
        let Some(kind) = column_kind(rows) else {
            return Ok(Vec::new());
        };
        let Some(kind) = kind else {
            // Wildcards only in this column: drop it.
            let tails: Vec<Vec<&Pat>> = rows.iter().map(|r| r[1..].to_vec()).collect();
            return Ok(self
                .missing(&tails, n - 1)?
                .into_iter()
                .map(|w| prepend(Pat::Wild, w))
                .collect());
        };
        // The heads present in the column, with the arity and kind each was
        // first written with, and the rows each heads. Grouped in
        // one pass, so a union of k members costs O(rows), not O(k * rows).
        let mut present: HashMap<&str, (usize, &Kind)> = HashMap::new();
        let mut groups: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut wild: Vec<usize> = Vec::new();
        for (i, r) in rows.iter().enumerate() {
            match r[0] {
                Pat::Wild => wild.push(i),
                Pat::Con { name, args, kind } => {
                    present.entry(name.as_str()).or_insert((args.len(), kind));
                    groups.entry(name.as_str()).or_default().push(i);
                }
            }
        }
        // The complete signature, when the column's type is finite.
        let signature: Option<Vec<(String, usize)>> = match &kind {
            Kind::Union(ms) => Some(ms.as_ref().clone()),
            Kind::Bool => Some(vec![("True".into(), 0), ("False".into(), 0)]),
            Kind::List => Some(vec![("[]".into(), 0), ("::".into(), 2)]),
            Kind::Tuple(k) => Some(vec![(String::new(), *k)]),
            Kind::Unknown | Kind::Lit(_) => None,
        };
        let complete = signature
            .as_ref()
            .is_some_and(|sig| sig.iter().all(|(c, _)| groups.contains_key(c.as_str())));
        if complete {
            let mut out = Vec::new();
            for (c, _) in signature.as_ref().unwrap() {
                let (arity, ckind) = present[c.as_str()];
                let spec = specialise(rows, &groups[c.as_str()], &wild, arity);
                self.tick(spec.len())?;
                for w in self.missing(&spec, n - 1 + arity)? {
                    let (args, rest) = w.split_at(arity);
                    let head = Pat::Con {
                        kind: ckind.clone(),
                        name: c.clone(),
                        args: args.to_vec(),
                    };
                    out.push(prepend(head, rest.to_vec()));
                    if out.len() >= MAX_WITNESSES {
                        return Ok(out);
                    }
                }
            }
            return Ok(out);
        }
        // Incomplete: a value with a constructor no head names reaches only
        // the wildcard rows (the default matrix).
        let default: Vec<Vec<&Pat>> = rows
            .iter()
            .filter(|r| r[0].is_wild())
            .map(|r| r[1..].to_vec())
            .collect();
        let tails = self.missing(&default, n - 1)?;
        if tails.is_empty() {
            return Ok(Vec::new());
        }
        let unnamed: Vec<(String, usize)> = match &signature {
            Some(sig) => sig
                .iter()
                .filter(|(c, _)| !groups.contains_key(c.as_str()))
                .cloned()
                .collect(),
            None => Vec::new(),
        };
        if let Kind::Union(ms) = &kind {
            let all: Vec<String> = ms.iter().map(|(m, _)| m.clone()).collect();
            if unnamed.iter().any(|(m, _)| m == "Domain") && is_error_details(&all) {
                self.hint = true;
            }
        }
        let mut out = Vec::new();
        for w in tails {
            if unnamed.is_empty() {
                out.push(prepend(Pat::Wild, w));
            } else {
                for (m, arity) in &unnamed {
                    let head = Pat::Con {
                        kind: kind.clone(),
                        name: m.clone(),
                        args: vec![Pat::Wild; *arity],
                    };
                    out.push(prepend(head, w.clone()));
                    if out.len() >= MAX_WITNESSES {
                        return Ok(out);
                    }
                }
            }
            if out.len() >= MAX_WITNESSES {
                break;
            }
        }
        Ok(out)
    }
}

/// The specialised matrix for one constructor of `arity` arguments: the rows
/// `heads` (whose head is that constructor) give their arguments in front of
/// the rest, the rows `wild` give `arity` wildcards. Row order does not
/// change which values are missing.
fn specialise<'p>(
    rows: &[Vec<&'p Pat>],
    heads: &[usize],
    wild: &[usize],
    arity: usize,
) -> Vec<Vec<&'p Pat>> {
    let mut out = Vec::with_capacity(heads.len() + wild.len());
    for &i in heads {
        let r = &rows[i];
        if let Pat::Con { args, .. } = r[0] {
            // A pattern with the wrong number of arguments is `[E2007]`;
            // pad or cut it so the search stays well formed.
            let mut row: Vec<&Pat> = args.iter().take(arity).collect();
            while row.len() < arity {
                row.push(&WILD);
            }
            row.extend_from_slice(&r[1..]);
            out.push(row);
        }
    }
    for &i in wild {
        let r = &rows[i];
        let mut row: Vec<&Pat> = vec![&WILD; arity];
        row.extend_from_slice(&r[1..]);
        out.push(row);
    }
    out
}

fn prepend(p: Pat, mut rest: Vec<Pat>) -> Vec<Pat> {
    rest.insert(0, p);
    rest
}

/// The constructor members of `Sky.Core.Error.ErrorDetails`, before `Domain`.
/// Matched as a set (with `Domain`) so a same-named user union is not taken for
/// the stdlib one.
const ERROR_DETAILS_CORE: &[&str] = &[
    "FfiPanic",
    "TypeMismatch",
    "HttpStatus",
    "JsonDecode",
    "Custom",
];

fn is_error_details(all: &[String]) -> bool {
    all.iter().any(|c| c == "Domain")
        && ERROR_DETAILS_CORE
            .iter()
            .all(|c| all.iter().any(|a| a == c))
}

/// A witness as Sky source. `nested`: the pattern is an argument, so a
/// constructor with arguments or a cons is parenthesised.
fn render(p: &Pat, nested: bool) -> String {
    match p {
        Pat::Wild => "_".to_string(),
        Pat::Con { kind, name, args } => match kind {
            Kind::Tuple(0) => "()".to_string(),
            Kind::Tuple(_) => format!(
                "( {} )",
                args.iter()
                    .map(|a| render(a, false))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Kind::List if name == "[]" => "[]".to_string(),
            Kind::List => {
                if let Some(items) = list_items(p) {
                    return format!(
                        "[ {} ]",
                        items
                            .iter()
                            .map(|a| render(a, false))
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                }
                let s = format!("{} :: {}", render(&args[0], true), render(&args[1], false));
                if nested {
                    format!("({s})")
                } else {
                    s
                }
            }
            Kind::Lit("String") => format!("{name:?}"),
            Kind::Lit("Char") => format!("'{name}'"),
            _ if args.is_empty() => name.clone(),
            _ => {
                let s = format!(
                    "{} {}",
                    name,
                    args.iter()
                        .map(|a| render(a, true))
                        .collect::<Vec<_>>()
                        .join(" ")
                );
                if nested {
                    format!("({s})")
                } else {
                    s
                }
            }
        },
    }
}

/// The items of a cons chain that ends in `[]`.
fn list_items(p: &Pat) -> Option<Vec<&Pat>> {
    let mut items = Vec::new();
    let mut cur = p;
    loop {
        match cur {
            Pat::Con {
                kind: Kind::List,
                name,
                args,
            } => {
                if name == "[]" {
                    return Some(items);
                }
                items.push(&args[0]);
                cur = &args[1];
            }
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn union(ms: &[(&str, usize)]) -> Kind {
        Kind::Union(Rc::new(
            ms.iter().map(|(m, a)| (m.to_string(), *a)).collect(),
        ))
    }

    fn con(kind: &Kind, name: &str, args: Vec<Pat>) -> Pat {
        Pat::Con {
            kind: kind.clone(),
            name: name.to_string(),
            args,
        }
    }

    fn tuple(xs: Vec<Pat>) -> Pat {
        Pat::Con {
            kind: Kind::Tuple(xs.len()),
            name: String::new(),
            args: xs,
        }
    }

    fn witnesses(o: Outcome) -> Vec<String> {
        match o {
            Outcome::Missing { witnesses, .. } => witnesses,
            other => panic!("expected missing, got {other:?}"),
        }
    }

    #[test]
    fn nested_result_maybe_misses_ok_nothing() {
        let maybe = union(&[("Just", 1), ("Nothing", 0)]);
        let result = union(&[("Ok", 1), ("Err", 1)]);
        let arms = vec![
            con(&result, "Ok", vec![con(&maybe, "Just", vec![Pat::Wild])]),
            con(&result, "Err", vec![Pat::Wild]),
        ];
        assert_eq!(witnesses(check_pats(&arms, STEP_BUDGET)), ["Ok Nothing"]);
    }

    #[test]
    fn cons_only_misses_nil_and_list_is_complete() {
        let arms = vec![cons(Pat::Wild, Pat::Wild)];
        assert_eq!(witnesses(check_pats(&arms, STEP_BUDGET)), ["[]"]);
        let arms = vec![nil(), cons(Pat::Wild, Pat::Wild)];
        assert!(matches!(
            check_pats(&arms, STEP_BUDGET),
            Outcome::Exhaustive
        ));
        // `[ x ]` and `[]` miss a list of two or more.
        let arms = vec![nil(), cons(Pat::Wild, nil())];
        assert_eq!(witnesses(check_pats(&arms, STEP_BUDGET)), ["_ :: _ :: _"]);
    }

    #[test]
    fn literal_needs_a_default_row() {
        let arms = vec![lit("Int", "1".into()), lit("Int", "2".into())];
        assert_eq!(witnesses(check_pats(&arms, STEP_BUDGET)), ["_"]);
        let arms = vec![lit("Int", "1".into()), Pat::Wild];
        assert!(matches!(
            check_pats(&arms, STEP_BUDGET),
            Outcome::Exhaustive
        ));
    }

    #[test]
    fn unknown_union_is_infinite_only_when_named() {
        let arms = vec![con(&Kind::Unknown, "Foo", vec![])];
        assert_eq!(witnesses(check_pats(&arms, STEP_BUDGET)), ["_"]);
        let arms = vec![Pat::Wild];
        assert!(matches!(
            check_pats(&arms, STEP_BUDGET),
            Outcome::Exhaustive
        ));
    }

    #[test]
    fn tuple_pair_witness() {
        let b = Kind::Bool;
        let arms = vec![
            tuple(vec![con(&b, "True", vec![]), Pat::Wild]),
            tuple(vec![Pat::Wild, con(&b, "True", vec![])]),
        ];
        assert_eq!(
            witnesses(check_pats(&arms, STEP_BUDGET)),
            ["( False, False )"]
        );
    }

    /// A synthetic `case ( msg, model.page )` with 100 messages and 30 pages:
    /// one arm per message for page 0, one per page for message 0, and a
    /// per-message fallback. It is the calibration point of [`STEP_BUDGET`].
    #[test]
    fn a_100_by_30_message_page_match_fits_the_budget() {
        let msgs: Vec<(String, usize)> = (0..100).map(|i| (format!("M{i}"), 0)).collect();
        let pages: Vec<(String, usize)> = (0..30).map(|i| (format!("P{i}"), 1)).collect();
        let msg = Kind::Union(Rc::new(msgs.clone()));
        let page = Kind::Union(Rc::new(pages.clone()));
        let mut arms = Vec::new();
        for (m, _) in &msgs {
            for (p, _) in &pages {
                arms.push(tuple(vec![
                    con(&msg, m, vec![]),
                    con(&page, p, vec![Pat::Wild]),
                ]));
            }
        }
        let mut s = Search {
            steps: 0,
            budget: STEP_BUDGET,
            hint: false,
        };
        let rows: Vec<Vec<&Pat>> = arms.iter().map(|p| vec![p]).collect();
        assert!(s.missing(&rows, 1).ok().unwrap().is_empty());
        assert!(
            s.steps * 50 < STEP_BUDGET,
            "a 100 x 30 match took {} steps",
            s.steps
        );
        // Drop one cell: the witness names it.
        arms.remove(31);
        assert_eq!(witnesses(check_pats(&arms, STEP_BUDGET)), ["( M1, P1 _ )"]);
    }

    /// The `case msg of` of the synthetic large app the build-memory gate
    /// builds (`xtask bench-gen --spa`, 1400 arms): one arm per member costs
    /// steps in proportion to the arms, not to their square.
    #[test]
    fn a_1400_member_union_with_one_arm_each_is_linear() {
        let msgs: Vec<(String, usize)> = (0..1400).map(|i| (format!("M{i}"), 1)).collect();
        let msg = Kind::Union(Rc::new(msgs.clone()));
        let arms: Vec<Pat> = msgs
            .iter()
            .map(|(m, _)| con(&msg, m, vec![Pat::Wild]))
            .collect();
        let mut s = Search {
            steps: 0,
            budget: STEP_BUDGET,
            hint: false,
        };
        let rows: Vec<Vec<&Pat>> = arms.iter().map(|p| vec![p]).collect();
        assert!(s.missing(&rows, 1).ok().unwrap().is_empty());
        assert!(s.steps < 10_000, "1400 arms took {} steps", s.steps);
    }

    #[test]
    fn a_tiny_budget_fails_closed() {
        let b = Kind::Bool;
        let arms = vec![
            tuple(vec![con(&b, "True", vec![]), Pat::Wild]),
            tuple(vec![con(&b, "False", vec![]), Pat::Wild]),
        ];
        assert!(matches!(check_pats(&arms, 2), Outcome::TooComplex));
        assert!(matches!(
            check_pats(&arms, STEP_BUDGET),
            Outcome::Exhaustive
        ));
    }
}
