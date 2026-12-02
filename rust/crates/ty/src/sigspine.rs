//! The lowerer's view of declared signatures (#350, cause 3, P2d).
//!
//! # Why it exists
//!
//! The lowerer reads a def's declared signature as a spine: the parameter
//! type of every arrow of the signature, and the type after the last arrow.
//! The first parameters, one per value parameter of the def, are the def's
//! own parameters; the arrows after them are the type the def returns.
//! Rebuilding the whole signature as an owned tree for each def copied every
//! shared sub-tree once per def, so a program whose N signatures each take an
//! N-field `Model` materialised about N² nodes. Here a [`SigSpines`]
//! materialises each distinct stored node it is asked for ONCE per lowering
//! and hands out the same [`Arc`] to every def that names it: a `Model`
//! parameter is one allocation for the whole program.
//!
//! Every arrow is split, not only the def's own parameters: a point-free def
//! (`stampK = \m -> { outK = … }`, `stampK : Model -> { outK : String }`)
//! has no value parameter, and its returned type `Model -> { outK : String
//! }` is a different node per def. Materialised whole, it would copy `Model`
//! once per def. Split, its `Model` is the shared part and only the small
//! `{ outK : String }` is the def's own. A reader that needs the returned
//! type as one [`Ty`] rebuilds it from the parts ([`SigSpine::result`]) and
//! drops it after use.
//!
//! A part is also split at a tuple and at a type application
//! ([`SigPart`]): a result `( Model, { outK : String } )` (or a parameter
//! `Maybe ( Model, Int )`) is a different stored node per def, and
//! materialised whole it would copy `Model` once per def. Split, the tuple
//! and the application are a few nodes of the part, and `Model` is the shared
//! leaf. The lowerer maps a part to its Go type from its leaves
//! (`lower::goty`), so a split part is never rebuilt to be lowered (#350 C4).
//!
//! # The bound
//!
//! The parts of a spine are disjoint sub-trees of the scheme (the spine's
//! arrow nodes are not materialised), so one def never materialises more
//! than its scheme's own tree, and the memo only removes repeats. The
//! lowering therefore never materialises more than the owned schemes of the
//! defs it reads, which is what v0.32.4's owned world held for them. A
//! numeric shape rewrites the signature as a whole: that def's signature is
//! rebuilt once, owned, and split into its spine without a copy.

use crate::declstore::SigKey;
use crate::numeric::NumericShape;
use crate::sig::World;
use crate::tytable::TyNode;
use crate::{Name, SigView, Ty};
use base::DefId;
use rustc_hash::FxHashMap;
use std::borrow::Cow;
use std::sync::Arc;

/// One part of a spine: a sub-tree materialised once per stored node for
/// the whole lowering, or a tuple or a type application of parts. A part
/// whose node is neither (a record, a variable, a function inside a tuple)
/// is one shared leaf.
#[derive(Clone, Debug)]
pub enum SigPart {
    /// One materialised stored node, shared by every def that names it.
    Shared(Arc<Ty>),
    /// A tuple of parts.
    Tuple(Box<[SigPart]>),
    /// A type application of parts (`Maybe Model`, `Cmd Msg`).
    App(Name, Box<[SigPart]>),
}

impl SigPart {
    /// The type. Borrowed for a leaf; a split part is rebuilt from its
    /// parts, a copy the caller should drop after use.
    pub fn ty(&self) -> Cow<'_, Ty> {
        match self {
            SigPart::Shared(t) => Cow::Borrowed(&**t),
            _ => Cow::Owned(self.rebuild()),
        }
    }

    fn rebuild(&self) -> Ty {
        base::ensure_stack(|| match self {
            SigPart::Shared(t) => (**t).clone(),
            SigPart::Tuple(xs) => Ty::Tuple(xs.iter().map(SigPart::rebuild).collect()),
            SigPart::App(n, xs) => Ty::App(n.clone(), xs.iter().map(SigPart::rebuild).collect()),
        })
    }

    /// The nominal name at the head of the type, without rebuilding it.
    pub fn app_name(&self) -> Option<&Name> {
        match self {
            SigPart::App(n, _) => Some(n),
            SigPart::Shared(t) => match &**t {
                Ty::App(n, _) => Some(n),
                _ => None,
            },
            SigPart::Tuple(_) => None,
        }
    }

    /// Whether the type is a bare type variable.
    pub fn is_var(&self) -> bool {
        matches!(self, SigPart::Shared(t) if matches!(&**t, Ty::Var(_)))
    }

    /// The leaf, when the part is one.
    pub fn shared(&self) -> Option<&Arc<Ty>> {
        match self {
            SigPart::Shared(t) => Some(t),
            _ => None,
        }
    }
}

/// Structural: a split part equals the same type held as one leaf.
impl PartialEq for SigPart {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (SigPart::Shared(a), SigPart::Shared(b)) => Arc::ptr_eq(a, b) || a == b,
            (SigPart::Tuple(a), SigPart::Tuple(b)) => a == b,
            (SigPart::App(n, a), SigPart::App(m, b)) => n == m && a == b,
            _ => *self.ty() == *other.ty(),
        }
    }
}
impl Eq for SigPart {}

/// One def's declared signature as the lowerer reads it.
#[derive(Clone, Debug)]
pub struct SigSpine {
    /// The parameter type of every arrow of the signature, in order.
    arrows: Vec<SigPart>,
    /// The def's value parameters that the signature has arrows for: the
    /// first `arity` entries of `arrows` are the def's own parameters.
    arity: usize,
    /// The type after the last arrow (never a function).
    last: SigPart,
}

impl SigSpine {
    /// The types of the def's value parameters, in order: the first `arity`
    /// arrows of the signature ([`SigSpines::value_spine`]).
    pub fn params(&self) -> &[SigPart] {
        &self.arrows[..self.arity]
    }

    /// The number of arrows of the whole signature.
    pub fn arrows(&self) -> usize {
        self.arrows.len()
    }

    /// The parameter types of the arrows after the def's value parameters:
    /// the arrows of the type the def returns.
    pub fn result_params(&self) -> &[SigPart] {
        &self.arrows[self.arity..]
    }

    /// The type after the last arrow of the signature (never a function).
    pub fn last(&self) -> &SigPart {
        &self.last
    }

    /// Whether the type after the def's value parameters is a function.
    pub fn result_is_fun(&self) -> bool {
        self.arity < self.arrows.len()
    }

    /// The type after the def's value parameters: the signature after
    /// `params().len()` arrows. For a def with no parameter it is the whole
    /// signature. Borrowed when it has no arrow; else rebuilt from the parts,
    /// a copy the caller should drop after use.
    pub fn result(&self) -> Cow<'_, Ty> {
        rebuild(self.result_params(), &self.last)
    }

    /// The nominal name at the head of the type after the def's value
    /// parameters, without rebuilding it: `None` when that type is a
    /// function or not a nominal application.
    pub fn result_app_name(&self) -> Option<&crate::Name> {
        if self.result_is_fun() {
            return None;
        }
        self.last.app_name()
    }

    /// Split an owned signature into its spine, moving the parts (no copy).
    fn from_owned(ty: Ty, arity: usize) -> SigSpine {
        let mut arrows = Vec::new();
        let mut cur = ty;
        loop {
            match cur.into_fun() {
                Ok((a, b)) => {
                    arrows.push(SigPart::Shared(Arc::new(a)));
                    cur = b;
                }
                Err(other) => {
                    cur = other;
                    break;
                }
            }
        }
        SigSpine {
            arity: arity.min(arrows.len()),
            arrows,
            last: SigPart::Shared(Arc::new(cur)),
        }
    }
}

/// `p0 -> p1 -> … -> last`, borrowed when there is no arrow and `last` is a
/// leaf.
fn rebuild<'a>(params: &[SigPart], last: &'a SigPart) -> Cow<'a, Ty> {
    if params.is_empty() {
        return last.ty();
    }
    let mut t = last.ty().into_owned();
    for p in params.iter().rev() {
        t = Ty::Fun(Box::new(p.ty().into_owned()), Box::new(t));
    }
    Cow::Owned(t)
}

/// The declared signatures of one world, materialised for one lowering. Pins
/// the world: the memo keys name nodes of its stores.
pub struct SigSpines {
    world: Arc<World>,
    memo: FxHashMap<SigKey, Arc<Ty>>,
    units: u64,
}

impl SigSpines {
    pub fn new(world: Arc<World>) -> Self {
        SigSpines {
            world,
            memo: FxHashMap::default(),
            units: 0,
        }
    }

    /// The declared signature of `def` read as a spine of `arity` parameters
    /// (the def's value-parameter count), with the def's numeric shape
    /// applied. `None` when the def has no declared signature.
    pub fn value_spine(
        &mut self,
        def: DefId,
        arity: usize,
        shape: &NumericShape,
    ) -> Option<SigSpine> {
        let SigSpines { world, memo, units } = self;
        let s = world.value_sigs().get(&def)?;
        if !matches!(shape, NumericShape::None) {
            let built = shape.apply(&s.to_ty());
            count(units, &built);
            return Some(SigSpine::from_owned(built, arity));
        }
        // Every arrow's parameter and the type after the last arrow, each
        // one shared node of the store: never a whole function type, whose
        // node may be the def's own and whose parameters are shared.
        let mut arrows = Vec::new();
        let mut cur = s.ty();
        while let TyNode::Fun(a, b) = cur.node() {
            arrows.push(part(memo, units, cur.at(*a)));
            cur = cur.at(*b);
        }
        let last = part(memo, units, cur);
        Some(SigSpine {
            arity: arity.min(arrows.len()),
            arrows,
            last,
        })
    }

    /// Payload units materialised so far (also added to
    /// `counters::SIG_MATERIALISED_NODES`).
    pub fn materialised_units(&self) -> u64 {
        self.units
    }
}

fn count(units: &mut u64, t: &Ty) {
    let u = crate::counters::payload_units(t);
    *units += u;
    crate::counters::SIG_MATERIALISED_NODES.add(u);
}

/// The part at `v`: split at a tuple and at an application with arguments,
/// a leaf materialised once per stored node otherwise.
fn part(memo: &mut FxHashMap<SigKey, Arc<Ty>>, units: &mut u64, v: SigView<'_>) -> SigPart {
    base::ensure_stack(|| match v.node() {
        TyNode::Tuple(xs) => {
            SigPart::Tuple(xs.iter().map(|x| part(memo, units, v.at(*x))).collect())
        }
        TyNode::App(n, xs) if !xs.is_empty() => SigPart::App(
            n.clone(),
            xs.iter().map(|x| part(memo, units, v.at(*x))).collect(),
        ),
        _ => SigPart::Shared(materialise(memo, units, v)),
    })
}

/// The owned type at `v`, built once per stored node.
fn materialise(memo: &mut FxHashMap<SigKey, Arc<Ty>>, units: &mut u64, v: SigView<'_>) -> Arc<Ty> {
    memo.entry(v.key())
        .or_insert_with(|| {
            let t = v.to_ty();
            count(units, &t);
            Arc::new(t)
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::counters::payload_units;

    /// A program whose `n` defs each take an `n`-field `Model`, in several
    /// signature shapes: shared parameters and results, a partial arity, a
    /// distinct result per def, a point-free def (no value parameter, so the
    /// whole signature is the type after its parameters), a numeric shape
    /// candidate.
    fn source(n: usize) -> String {
        let fields: Vec<String> = (0..n).map(|i| format!("f{i} : Int")).collect();
        let mut out = format!(
            "module Main exposing (..)\n\ntype alias Model =\n    {{ {} }}\n\n",
            fields.join(", ")
        );
        for i in 0..n {
            out.push_str(&format!(
                "keep{i} : Model -> Model\nkeep{i} m =\n    m\n\n\
                 stamp{i} : Model -> {{ out{i} : String }}\nstamp{i} m =\n    {{ out{i} = \"x\" }}\n\n\
                 pair{i} : Int -> Model -> ( Model, List Model )\npair{i} k m =\n    ( m, [ m ] )\n\n\
                 curried{i} : Model -> Model -> Model\ncurried{i} a =\n    \\b -> b\n\n\
                 pointFree{i} : Model -> {{ pf{i} : String }}\npointFree{i} =\n    \\m -> {{ pf{i} = \"x\" }}\n\n"
            ));
        }
        out.push_str("main =\n    keep0\n");
        out
    }

    fn world(n: usize) -> (Arc<World>, hir::SourceDb) {
        let mut db = hir::SourceDb::new();
        db.add_module("Main", syntax::parse(&source(n), base::FileId(0)));
        let w = World::build(&db);
        (Arc::new(w), db)
    }

    fn peel(t: &Ty, n: usize) -> (Vec<&Ty>, &Ty) {
        let mut ps = Vec::new();
        let mut cur = t;
        while ps.len() < n {
            match cur {
                Ty::Fun(a, b) => {
                    ps.push(&**a);
                    cur = b;
                }
                _ => break,
            }
        }
        (ps, cur)
    }

    /// Spines equal the owned signature read in parts, at every arity; the
    /// lowering materialises no more than the owned schemes it reads (what
    /// v0.32.4's owned world held for them); and the work is linear in the
    /// program, where a rebuild per def is quadratic.
    #[test]
    fn spines_equal_the_owned_signature_and_stay_linear() {
        let mut units_at = Vec::new();
        for n in [8usize, 32, 56] {
            let (w, _db) = world(n);
            let mut spines = SigSpines::new(Arc::clone(&w));
            let mut owned_units = 0u64;
            let mut defs: Vec<DefId> = w.value_sigs().keys().copied().collect();
            defs.sort();
            assert!(defs.len() >= 5 * n);
            let mut arity_spines = Vec::new();
            for (i, d) in defs.iter().enumerate() {
                let whole = w.value_sigs().get(d).unwrap().to_ty();
                owned_units += payload_units(&whole);
                // The arity a def's body gives: its arrows, one more
                // (defensive), or for a two-arrow signature one fewer (a
                // curried body: `curriedK a = \b -> b`, whose tail
                // `Model -> Model` all the curried defs share; `pairK`'s tail
                // is shared the same way).
                let arrows = peel(&whole, usize::MAX).0.len();
                //
                // A one-arrow def read at arity 0 is a point-free def
                // (`pointFreeK = \m -> …`): its whole signature is the type
                // after its parameters, and the `Model` in it must still be
                // the shared one.
                let arity = match i % 3 {
                    0 if arrows == 2 => 1,
                    1 => arrows + 1,
                    2 if arrows == 1 => 0,
                    _ => arrows,
                };
                let spine = spines
                    .value_spine(*d, arity, &NumericShape::None)
                    .expect("declared");
                let (ps, rest) = peel(&whole, arity);
                let got: Vec<Ty> = spine.params().iter().map(|p| p.ty().into_owned()).collect();
                assert_eq!(got.iter().collect::<Vec<_>>(), ps);
                assert_eq!(&*spine.result(), rest);
                assert_eq!(spine.result_is_fun(), matches!(rest, Ty::Fun(..)));
                assert_eq!(spine.arrows(), arrows);
                arity_spines.push(spine);
            }
            assert!(
                spines.materialised_units() <= owned_units,
                "materialised {} > owned {owned_units}",
                spines.materialised_units()
            );
            units_at.push(spines.materialised_units() as f64);
            // A numeric shape is rebuilt per def, owned, and still equal.
            let d = defs[0];
            let s = spines
                .value_spine(d, 1, &NumericShape::Float)
                .expect("declared");
            let whole = NumericShape::Float.apply(&w.value_sigs().get(&d).unwrap().to_ty());
            let (ps, rest) = peel(&whole, 1);
            assert_eq!(
                s.params()
                    .iter()
                    .map(|p| p.ty().into_owned())
                    .collect::<Vec<_>>(),
                ps.into_iter().cloned().collect::<Vec<_>>()
            );
            assert_eq!(&*s.result(), rest);
        }
        // (x(56) - x(8)) / (x(32) - x(8)) is 2 for linear work, about 4.5
        // for quadratic.
        let r = (units_at[2] - units_at[0]) / (units_at[1] - units_at[0]);
        assert!(r <= 2.3, "materialised units grow {r:.2}x: {units_at:?}");
    }
}
