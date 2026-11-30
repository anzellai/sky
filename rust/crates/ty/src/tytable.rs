//! A hash-consed store of read-back [`Ty`] values — the compact backing of a
//! def's per-expression / per-local type table ([`crate::BodyTypes`]).
//!
//! # Why it exists
//!
//! [`Ty`] is an owned tree: an alias is expanded structurally and a record
//! carries every field inline. The typed table records one `Ty` per expression,
//! so a body whose expressions share large sub-types stores each copy again.
//! The pathological shape is a `Codec.object Ctor |> Codec.field … |> …`
//! pipeline over an N-field record: every step's type is an N-ary constructor
//! arrow over the fully expanded field types, and the pipeline has O(N) steps,
//! so the table grows as O(N × size(record)). A generated Sky.Spa `Shared`
//! module has one such pipeline per wire type. Measured on a real app's backend
//! leg: 35.8 M `Ty` nodes across 3,906 def tables, one codec def alone 645,098
//! nodes of which only 595 are distinct. The whole-program lowerer holds every
//! table at once (and the salsa `infer` memo holds them too), so the leg peaked
//! above 6 GB.
//!
//! Interning each distinct sub-tree once makes a table proportional to the
//! number of DISTINCT types in the body, not to the sum of their sizes. A read
//! rebuilds an owned `Ty` on demand, so every consumer still receives exactly
//! the value that was stored: the representation changes, the values do not.

use crate::Ty;
use base::Name;
use rustc_hash::FxHashMap;

mod sealed {
    /// A node reference of one kind of hash-consed table: [`super::TyRef`]
    /// for a def body table, `crate::declstore::SigRef` for the declaration
    /// store of a world. Sealed: only this crate makes references, so a
    /// reference can never be forged to point into another store.
    pub trait NodeRef: Copy + Eq + std::hash::Hash + std::fmt::Debug {
        #[doc(hidden)]
        fn from_index(i: u32) -> Self;
        #[doc(hidden)]
        fn index(self) -> usize;
        /// Count one owned node rebuilt from a table of this reference kind
        /// (`scheme_rebuild` or `body_rebuild`).
        #[doc(hidden)]
        fn note_rebuild();
    }
}
pub(crate) use sealed::NodeRef;

/// An index into a [`TyTable`].
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct TyRef(u32);

impl NodeRef for TyRef {
    fn from_index(i: u32) -> Self {
        TyRef(i)
    }
    fn index(self) -> usize {
        self.0 as usize
    }
    fn note_rebuild() {
        crate::counters::BODY_REBUILD_NODES.bump();
    }
}

/// One interned node. Children are references into the same table, so a
/// shared sub-tree is stored once.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(crate) enum TyNode<R = TyRef> {
    Var(Name),
    Fun(R, R),
    App(Name, Box<[R]>),
    Record(Box<[(Name, R)]>, Option<Name>),
    Tuple(Box<[R]>),
    Unit,
    Error,
}

impl<R: NodeRef> TyNode<R> {
    /// The node with every child reference mapped by `f`.
    pub(crate) fn map_refs<S>(&self, mut f: impl FnMut(R) -> S) -> TyNode<S> {
        match self {
            TyNode::Var(n) => TyNode::Var(n.clone()),
            TyNode::Fun(a, b) => {
                let a = f(*a);
                let b = f(*b);
                TyNode::Fun(a, b)
            }
            TyNode::App(n, xs) => TyNode::App(n.clone(), xs.iter().map(|x| f(*x)).collect()),
            TyNode::Record(fs, ext) => TyNode::Record(
                fs.iter().map(|(n, x)| (n.clone(), f(*x))).collect(),
                ext.clone(),
            ),
            TyNode::Tuple(xs) => TyNode::Tuple(xs.iter().map(|x| f(*x)).collect()),
            TyNode::Unit => TyNode::Unit,
            TyNode::Error => TyNode::Error,
        }
    }

    /// Payload units of this node: 1 + the number of children.
    fn payload_units(&self) -> u64 {
        1 + match self {
            TyNode::Var(_) | TyNode::Unit | TyNode::Error => 0,
            TyNode::Fun(..) => 2,
            TyNode::App(_, xs) | TyNode::Tuple(xs) => xs.len() as u64,
            TyNode::Record(fs, _) => fs.len() as u64,
        }
    }
}

/// One node of a table, seen from outside: [`Table::view`].
#[derive(Clone, Copy, Debug)]
pub enum View<'a, R> {
    Var(&'a Name),
    Fun(R, R),
    App(&'a Name, &'a [R]),
    /// The fields in the order the stored type has them, and the row
    /// extension. A body table stores read-back types, whose records are
    /// sorted by name; the declaration store of a world keeps a record in
    /// DECLARATION order (an alias's fields as written). A reader must not
    /// assume either order.
    Record(&'a [(Name, R)], Option<&'a Name>),
    Tuple(&'a [R]),
    Unit,
    Error,
}

/// A node of a [`TyTable`].
pub type TyView<'a> = View<'a, TyRef>;

/// A frozen, hash-consed set of types. Built with [`TableBuilder`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table<R> {
    nodes: Vec<TyNode<R>>,
}

/// A def body table: [`Table`] over [`TyRef`].
pub type TyTable = Table<TyRef>;

impl<R> Default for Table<R> {
    fn default() -> Self {
        Table { nodes: Vec::new() }
    }
}

#[allow(private_bounds)]
impl<R: NodeRef> Table<R> {
    /// Rebuild the owned type stored at `r`.
    pub fn get(&self, r: R) -> Ty {
        rebuild(&self.nodes, r)
    }

    /// The shape of the node at `r`, with its children as references — read a
    /// type one level at a time without rebuilding it.
    pub fn view(&self, r: R) -> View<'_, R> {
        match &self.nodes[r.index()] {
            TyNode::Var(n) => View::Var(n),
            TyNode::Fun(a, b) => View::Fun(*a, *b),
            TyNode::App(n, xs) => View::App(n, xs),
            TyNode::Record(fs, ext) => View::Record(fs, ext.as_ref()),
            TyNode::Tuple(xs) => View::Tuple(xs),
            TyNode::Unit => View::Unit,
            TyNode::Error => View::Error,
        }
    }

    /// The head constructor name when the type at `r` is a nominal
    /// application (`Ty::App(name, _)`), without rebuilding its arguments.
    pub fn app_name(&self, r: R) -> Option<&Name> {
        match &self.nodes[r.index()] {
            TyNode::App(n, _) => Some(n),
            _ => None,
        }
    }

    /// The reference of the `i`-th stored node (`i < node_count()`), to walk
    /// every node of a table.
    pub fn nth_ref(&self, i: usize) -> R {
        assert!(i < self.nodes.len(), "node index out of range");
        R::from_index(i as u32)
    }

    /// Payload units of the stored nodes: 1 + the number of children per
    /// node, summed (the census unit of #350; a shared sub-tree counts once).
    pub fn payload_units(&self) -> u64 {
        self.nodes.iter().map(TyNode::payload_units).sum()
    }

    /// Number of distinct nodes stored — the table's size measure.
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// The stored node at `r`.
    pub(crate) fn node(&self, r: R) -> &TyNode<R> {
        &self.nodes[r.index()]
    }

    /// Append `node` (no dedup: the caller keeps its own index) and return
    /// its reference.
    pub(crate) fn push_node(&mut self, node: TyNode<R>) -> R {
        let r =
            R::from_index(u32::try_from(self.nodes.len()).expect("fewer than 2^32 distinct types"));
        self.nodes.push(node);
        r
    }

    /// Every stored node with its reference, in storage order.
    pub(crate) fn iter_nodes(&self) -> impl Iterator<Item = (R, &TyNode<R>)> {
        self.nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (R::from_index(i as u32), n))
    }

    pub(crate) fn shrink_to_fit(&mut self) {
        self.nodes.shrink_to_fit();
    }
}

/// Rebuild the owned type at `r` from a node arena.
fn rebuild<R: NodeRef>(nodes: &[TyNode<R>], r: R) -> Ty {
    // A type is as deep as a curried constructor's arity (one arrow per field of
    // a record constructor): grow the stack on demand rather than overflow it.
    base::ensure_stack(|| rebuild_guarded(nodes, r))
}

fn rebuild_guarded<R: NodeRef>(nodes: &[TyNode<R>], r: R) -> Ty {
    R::note_rebuild();
    match &nodes[r.index()] {
        TyNode::Var(n) => Ty::Var(n.clone()),
        TyNode::Fun(a, b) => Ty::Fun(Box::new(rebuild(nodes, *a)), Box::new(rebuild(nodes, *b))),
        TyNode::App(n, xs) => Ty::App(n.clone(), xs.iter().map(|x| rebuild(nodes, *x)).collect()),
        TyNode::Record(fs, ext) => Ty::Record(
            fs.iter()
                .map(|(n, x)| (n.clone(), rebuild(nodes, *x)))
                .collect(),
            ext.clone(),
        ),
        TyNode::Tuple(xs) => Ty::Tuple(xs.iter().map(|x| rebuild(nodes, *x)).collect()),
        TyNode::Unit => Ty::Unit,
        TyNode::Error => Ty::Error,
    }
}

/// One def's recorded expression types as the checker's scans read them: by
/// expression, the LAST recorded type winning for an expression recorded more
/// than once (what collecting the push-ordered list into a `HashMap` gave). A
/// lookup rebuilds only the type asked for, so a scan that reads a few
/// expressions costs those, not the whole table.
pub struct ExprTypes<'t> {
    map: std::collections::HashMap<hir::ExprId, TyRef>,
    table: &'t TyTable,
}

impl<'t> ExprTypes<'t> {
    /// From the push-ordered recorded list (duplicates allowed, last wins).
    pub fn new(recorded: &[(hir::ExprId, TyRef)], table: &'t TyTable) -> Self {
        ExprTypes {
            map: recorded.iter().copied().collect(),
            table,
        }
    }

    /// The type recorded for `e`, rebuilt.
    pub fn get(&self, e: &hir::ExprId) -> Option<Ty> {
        self.map.get(e).map(|r| self.table.get(*r))
    }
}

/// Builds a [`Table`], sharing every structurally equal sub-tree.
pub struct TableBuilder<R> {
    /// The nodes stored so far: a table a reader may already walk
    /// ([`TableBuilder::table`]) while more nodes are added.
    table: Table<R>,
    // Fx, not SipHash: keys are small compiler-internal nodes (no untrusted
    // input to defend against), and hashing is this builder's hot path.
    index: FxHashMap<TyNode<R>, R>,
    /// The work counter each node offered is added to.
    counter: &'static crate::counters::Counter,
}

/// Builds a [`TyTable`].
pub type TyTableBuilder = TableBuilder<TyRef>;

impl<R> Default for TableBuilder<R> {
    fn default() -> Self {
        TableBuilder {
            table: Table::default(),
            index: FxHashMap::default(),
            counter: &crate::counters::INTERN_NODES,
        }
    }
}

#[allow(private_bounds)]
impl<R: NodeRef> TableBuilder<R> {
    pub fn new() -> Self {
        Self::default()
    }

    /// A builder whose nodes are counted in `counter`, not in
    /// `counters::INTERN_NODES` (the lowerer's Go-type memo keys,
    /// `counters::GOTY_KEY_NODES`).
    pub fn counted_by(counter: &'static crate::counters::Counter) -> Self {
        TableBuilder {
            counter,
            ..Self::default()
        }
    }

    /// Intern `t` (and every sub-tree of it) and return its reference.
    pub fn intern(&mut self, t: &Ty) -> R {
        // A type is as deep as a curried constructor's arity (one arrow per field of
        // a record constructor): grow the stack on demand rather than overflow it.
        base::ensure_stack(|| self.intern_guarded(t))
    }

    fn intern_guarded(&mut self, t: &Ty) -> R {
        let node = match t {
            Ty::Var(n) => TyNode::Var(n.clone()),
            Ty::Fun(a, b) => {
                let a = self.intern(a);
                let b = self.intern(b);
                TyNode::Fun(a, b)
            }
            Ty::App(n, xs) => TyNode::App(n.clone(), xs.iter().map(|x| self.intern(x)).collect()),
            Ty::Record(fs, ext) => TyNode::Record(
                fs.iter()
                    .map(|(n, x)| (n.clone(), self.intern(x)))
                    .collect(),
                ext.clone(),
            ),
            Ty::Tuple(xs) => TyNode::Tuple(xs.iter().map(|x| self.intern(x)).collect()),
            Ty::Unit => TyNode::Unit,
            Ty::Error => TyNode::Error,
        };
        self.intern_node(node)
    }

    /// Intern one node whose children are already interned in THIS builder.
    /// Structurally equal nodes get the same reference, so a type built node by
    /// node (read straight out of the union-find, `Infer::read_back_into`) is
    /// stored exactly as [`TableBuilder::intern`] stores the equal owned `Ty`.
    pub(crate) fn intern_node(&mut self, node: TyNode<R>) -> R {
        self.counter.bump();
        if let Some(r) = self.index.get(&node) {
            return *r;
        }
        let r = self.table.push_node(node.clone());
        self.index.insert(node, r);
        r
    }

    /// Rebuild the owned type at `r` from the nodes stored so far.
    pub(crate) fn get(&self, r: R) -> Ty {
        self.table.get(r)
    }

    /// The nodes stored so far, as a table: every reference this builder
    /// returned is valid in it, and stays valid (a node is never moved or
    /// changed, only added).
    pub(crate) fn table(&self) -> &Table<R> {
        &self.table
    }

    /// Freeze the table. The dedup index is dropped; only the nodes are kept.
    pub fn finish(self) -> Table<R> {
        let mut table = self.table;
        table.shrink_to_fit();
        table
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(fields: &[(&str, Ty)]) -> Ty {
        Ty::Record(
            fields
                .iter()
                .map(|(n, t)| (Name::new(n), t.clone()))
                .collect(),
            None,
        )
    }

    fn sample_types() -> Vec<Ty> {
        let int = Ty::app("Int", vec![]);
        let s = Ty::app("String", vec![]);
        let row = rec(&[("id", s.clone()), ("n", int.clone())]);
        vec![
            Ty::var("a"),
            Ty::Unit,
            Ty::Error,
            Ty::Fun(Box::new(int.clone()), Box::new(s.clone())),
            Ty::app("List", vec![row.clone()]),
            Ty::Tuple(vec![int.clone(), row.clone(), Ty::Unit]),
            Ty::Record(vec![(Name::new("x"), int.clone())], Some(Name::new("r"))),
            Ty::app("Dict", vec![s, Ty::app("Maybe", vec![row])]),
        ]
    }

    #[test]
    fn round_trips_every_shape() {
        let mut b = TyTableBuilder::new();
        let tys = sample_types();
        let refs: Vec<TyRef> = tys.iter().map(|t| b.intern(t)).collect();
        let table = b.finish();
        for (t, r) in tys.iter().zip(refs) {
            assert_eq!(&table.get(r), t);
        }
    }

    #[test]
    fn equal_subtrees_are_stored_once() {
        // N copies of a big record type, and N arrows over it: without sharing
        // this is O(N × size); with it the node count stays O(size + N).
        let big = rec(&(0..50)
            .map(|i| {
                (
                    format!("f{i}"),
                    Ty::app("List", vec![Ty::app("Int", vec![])]),
                )
            })
            .collect::<Vec<_>>()
            .iter()
            .map(|(n, t)| (n.as_str(), t.clone()))
            .collect::<Vec<_>>());
        let mut b = TyTableBuilder::new();
        let mut arrow = big.clone();
        let mut refs = Vec::new();
        for _ in 0..200 {
            arrow = Ty::Fun(Box::new(big.clone()), Box::new(arrow));
            refs.push((b.intern(&arrow), arrow.clone()));
        }
        let table = b.finish();
        // Int, List Int, Name-distinct record (1), and 200 arrows.
        assert!(table.node_count() <= 3 + 200 + 1, "{}", table.node_count());
        for (r, t) in refs {
            assert_eq!(table.get(r), t);
        }
    }

    #[test]
    fn app_name_reads_the_head_only() {
        let mut b = TyTableBuilder::new();
        let r = b.intern(&Ty::app("Maybe", vec![Ty::var("a")]));
        let v = b.intern(&Ty::var("a"));
        let t = b.finish();
        assert_eq!(t.app_name(r).map(Name::as_str), Some("Maybe"));
        assert_eq!(t.app_name(v), None);
    }
}
