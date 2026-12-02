//! The declaration store of a world (#350, cause 3).
//!
//! # Why it exists
//!
//! A world holds one scheme per declared value, kernel function and
//! constructor. As owned trees, every scheme that mentions a record alias
//! carries its own expanded copy of the record, so a program with N record
//! constructors over a model of N fields held about N² nodes. Here every
//! scheme is a [`SchemeRef`] into one hash-consed [`DeclStore`]: a sub-tree
//! that two schemes share is stored once, and the world grows with the number
//! of DISTINCT types it declares.
//!
//! # The rules that keep it sound
//!
//! * A [`SigRef`] never leaves this crate, has no public constructor and no
//!   order. It is only meaningful together with the store it came from, so
//!   every read goes through a [`SchemeView`] or [`SigView`] that borrows that
//!   store.
//! * Equality is structural. Two views are equal when the types they spell
//!   are equal, whichever stores hold them. A canonical store (see
//!   [`DeclStore::canonicalize`]) numbers its nodes as a function of the
//!   channel values alone, so two canonical stores with equal values have
//!   equal node arrays and equal maps: the fast path of the world's
//!   equality, which backs salsa backdating of `type_world_query`.
//! * The store is written only while a world that owns its declaration core
//!   is built (`World::extend_decls`), and canonicalised as the last step.

use crate::tytable::{NodeRef, Table, TyNode};
use crate::{Scheme, Ty};
use base::Name;
use rustc_hash::{FxHashMap, FxHashSet};
use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;

/// A node of a [`DeclStore`]. Private to the type layer: see the module doc.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub(crate) struct SigRef(u32);

impl NodeRef for SigRef {
    fn from_index(i: u32) -> Self {
        SigRef(i)
    }
    fn index(self) -> usize {
        self.0 as usize
    }
    fn note_rebuild() {
        crate::counters::SCHEME_REBUILD_NODES.bump();
    }
}

/// A hash-consed store of declared types.
#[derive(Default, Debug)]
pub(crate) struct DeclStore {
    table: Table<SigRef>,
    /// Per node: the TREE node count of the sub-tree rooted there when it is
    /// ground (no variable, no error type, no open row, no record with a field
    /// twice: the rule of `infer::ground_mask`), else 0. `Unit` is 1. A count
    /// past `u32::MAX` is held as `u32::MAX`.
    /// Computed bottom-up when the node is stored.
    ground: Vec<u32>,
    /// Per node: an application named `any` is at or under it. Derived from
    /// the nodes like `ground` (#350 C5), so a ground node read as a type
    /// with no variable ([`SigView::is_ground_strict`]) needs no walk.
    any_app: Vec<bool>,
    /// The dedup index, present while the store is written. Dropped by
    /// [`DeclStore::canonicalize`] and by a clone, rebuilt on the next write.
    index: Option<FxHashMap<TyNode<SigRef>, SigRef>>,
    /// The store is canonical: written by [`DeclStore::canonicalize`] and not
    /// changed since (no node interned, no channel entry written).
    canonical: bool,
}

impl Clone for DeclStore {
    fn clone(&self) -> Self {
        // A fork writes rarely; it rebuilds the index on its first write.
        DeclStore {
            table: self.table.clone(),
            ground: self.ground.clone(),
            any_app: self.any_app.clone(),
            index: None,
            canonical: self.canonical,
        }
    }
}

impl DeclStore {
    /// This store's address: with a node reference, the identity of a node
    /// across the stores of one world ([`SigKey`]).
    pub(crate) fn address(&self) -> usize {
        self as *const DeclStore as usize
    }

    /// Rebuild the owned type stored at `r`.
    pub(crate) fn get(&self, r: SigRef) -> Ty {
        self.table.get(r)
    }

    /// The node stored at `r`.
    pub(crate) fn node(&self, r: SigRef) -> &TyNode<SigRef> {
        self.table.node(r)
    }

    /// The tree node count of `r` when it is ground, else 0.
    pub(crate) fn ground(&self, r: SigRef) -> u32 {
        self.ground[r.index()]
    }

    /// Payload units (1 + children, per node) of the stored nodes.
    pub(crate) fn payload_units(&self) -> u64 {
        self.table.payload_units()
    }

    /// Number of distinct nodes stored.
    pub(crate) fn node_count(&self) -> usize {
        self.table.node_count()
    }

    /// Do the two stores hold the same nodes in the same order? Equality of
    /// two CANONICAL stores (see [`DeclStore::canonicalize`]).
    pub(crate) fn same_nodes(&self, other: &DeclStore) -> bool {
        self.table == other.table
    }

    pub(crate) fn is_canonical(&self) -> bool {
        self.canonical
    }

    /// A channel entry changed: the numbering is no longer canonical.
    fn touch(&mut self) {
        self.canonical = false;
    }

    fn index_mut(&mut self) -> &mut FxHashMap<TyNode<SigRef>, SigRef> {
        if self.index.is_none() {
            let mut index = FxHashMap::default();
            index.reserve(self.table.node_count());
            for (r, n) in self.table.iter_nodes() {
                index.entry(n.clone()).or_insert(r);
            }
            self.index = Some(index);
        }
        self.index.as_mut().expect("index built above")
    }

    /// Intern `t` and every sub-tree of it.
    pub(crate) fn intern(&mut self, t: &Ty) -> SigRef {
        base::ensure_stack(|| self.intern_guarded(t))
    }

    fn intern_guarded(&mut self, t: &Ty) -> SigRef {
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

    /// Intern one node whose children are already in this store.
    pub(crate) fn intern_node(&mut self, node: TyNode<SigRef>) -> SigRef {
        crate::counters::INTERN_NODES.bump();
        self.canonical = false;
        if let Some(r) = self.index_mut().get(&node) {
            return *r;
        }
        let g = self.ground_of(&node);
        let a = self.any_app_of(&node);
        let r = self.table.push_node(node.clone());
        self.ground.push(g);
        self.any_app.push(a);
        self.index_mut().insert(node, r);
        r
    }

    /// Is an application named `any` at `node` or under it?
    fn any_app_of(&self, node: &TyNode<SigRef>) -> bool {
        let kid = |x: &SigRef| self.any_app[x.index()];
        match node {
            TyNode::Var(_) | TyNode::Error | TyNode::Unit => false,
            TyNode::Fun(a, b) => kid(a) || kid(b),
            TyNode::App(n, xs) => n.as_str() == "any" || xs.iter().any(kid),
            TyNode::Tuple(xs) => xs.iter().any(kid),
            TyNode::Record(fs, _) => fs.iter().any(|(_, x)| kid(x)),
        }
    }

    /// The ground count of a new node from its children's.
    fn ground_of(&self, node: &TyNode<SigRef>) -> u32 {
        let sum = |xs: &mut dyn Iterator<Item = SigRef>| -> u32 {
            let mut total: u32 = 1;
            for x in xs {
                let g = self.ground[x.index()];
                if g == 0 {
                    return 0;
                }
                // A count past `u32::MAX` (an alias chain that doubles at
                // each step) stays at `u32::MAX`: "ground, too large to
                // count". An instance of it is a diagnostic
                // (`unify_ground::MAX_GROUND_NODES`), never a panic.
                total = total.saturating_add(g);
            }
            total
        };
        match node {
            TyNode::Var(_) | TyNode::Error => 0,
            TyNode::Unit => 1,
            TyNode::Fun(a, b) => sum(&mut [*a, *b].into_iter()),
            TyNode::App(_, xs) | TyNode::Tuple(xs) => sum(&mut xs.iter().copied()),
            TyNode::Record(fs, ext) => {
                let mut seen = FxHashSet::default();
                if ext.is_some() || !fs.iter().all(|(n, _)| seen.insert(n)) {
                    return 0;
                }
                sum(&mut fs.iter().map(|(_, x)| *x))
            }
        }
    }

    /// Renumber the store canonically and drop every node no channel reaches.
    ///
    /// `walk` must hand every live reference to the remapping function, in an
    /// order that depends on the channel VALUES only (fixed channel order,
    /// keys sorted), and store back the reference it returns. Each node is
    /// numbered at its first visit in postorder (children left to right), so
    /// the resulting node array and references are a function of the walked
    /// values: two stores with the same channel values canonicalise to equal
    /// arrays. Nodes an overwrite orphaned are dropped. The dedup index is
    /// dropped too; a later write rebuilds it.
    pub(crate) fn canonicalize(&mut self, walk: impl FnOnce(&mut dyn FnMut(SigRef) -> SigRef)) {
        let old = std::mem::take(self);
        let mut memo: Vec<Option<SigRef>> = vec![None; old.node_count()];
        let mut new = DeclStore::default();
        walk(&mut |r| new.copy_from(&old, r, &mut memo));
        new.index = None;
        new.table.shrink_to_fit();
        new.ground.shrink_to_fit();
        new.any_app.shrink_to_fit();
        new.canonical = true;
        *self = new;
    }

    fn copy_from(&mut self, old: &DeclStore, r: SigRef, memo: &mut [Option<SigRef>]) -> SigRef {
        if let Some(n) = memo[r.index()] {
            return n;
        }
        let n = base::ensure_stack(|| {
            let node = old.node(r).map_refs(|c| self.copy_from(old, c, memo));
            self.intern_node(node)
        });
        memo[r.index()] = Some(n);
        n
    }

    /// Is the type at `r` structurally equal to `t`?
    pub(crate) fn eq_ty(&self, r: SigRef, t: &Ty) -> bool {
        base::ensure_stack(|| match (self.node(r), t) {
            (TyNode::Var(a), Ty::Var(b)) => a == b,
            (TyNode::Fun(a, b), Ty::Fun(x, y)) => self.eq_ty(*a, x) && self.eq_ty(*b, y),
            (TyNode::App(n, xs), Ty::App(m, ys)) => {
                n == m && xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| self.eq_ty(*x, y))
            }
            (TyNode::Record(fs, e), Ty::Record(gs, f)) => {
                e == f
                    && fs.len() == gs.len()
                    && fs
                        .iter()
                        .zip(gs)
                        .all(|((n, x), (m, y))| n == m && self.eq_ty(*x, y))
            }
            (TyNode::Tuple(xs), Ty::Tuple(ys)) => {
                xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| self.eq_ty(*x, y))
            }
            (TyNode::Unit, Ty::Unit) | (TyNode::Error, Ty::Error) => true,
            _ => false,
        })
    }
}

/// Pairs of nodes already proven equal by [`deep_eq`], so a walk over shared
/// sub-trees stays linear in the number of distinct pairs.
#[derive(Default)]
pub(crate) struct EqMemo(FxHashSet<(SigRef, SigRef)>);

/// Are the type at `a` in `sa` and the type at `b` in `sb` structurally equal?
pub(crate) fn deep_eq(
    sa: &DeclStore,
    a: SigRef,
    sb: &DeclStore,
    b: SigRef,
    memo: &mut EqMemo,
) -> bool {
    if std::ptr::eq(sa, sb) && a == b {
        return true;
    }
    if memo.0.contains(&(a, b)) {
        return true;
    }
    let eq = base::ensure_stack(|| {
        let kids = |xs: &[SigRef], ys: &[SigRef], memo: &mut EqMemo| {
            xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(ys)
                    .all(|(x, y)| deep_eq(sa, *x, sb, *y, memo))
        };
        match (sa.node(a), sb.node(b)) {
            (TyNode::Var(x), TyNode::Var(y)) => x == y,
            (TyNode::Fun(a1, b1), TyNode::Fun(a2, b2)) => {
                deep_eq(sa, *a1, sb, *a2, memo) && deep_eq(sa, *b1, sb, *b2, memo)
            }
            (TyNode::App(n, xs), TyNode::App(m, ys)) => n == m && kids(xs, ys, memo),
            (TyNode::Tuple(xs), TyNode::Tuple(ys)) => kids(xs, ys, memo),
            (TyNode::Record(fs, e), TyNode::Record(gs, f)) => {
                e == f
                    && fs.len() == gs.len()
                    && fs
                        .iter()
                        .zip(gs.iter())
                        .all(|((n, x), (m, y))| n == m && deep_eq(sa, *x, sb, *y, memo))
            }
            (TyNode::Unit, TyNode::Unit) | (TyNode::Error, TyNode::Error) => true,
            _ => false,
        }
    });
    if eq {
        memo.0.insert((a, b));
    }
    eq
}

/// The identity of a stored node across the stores of one world
/// ([`SigView::key`]). Private to the type layer, never stored in a query
/// output.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub(crate) struct SigKey(usize, SigRef);

impl SigKey {
    /// The address of the store this key's node lives in
    /// ([`DeclStore::address`]).
    pub(crate) fn store(&self) -> usize {
        self.0
    }
}

/// One stored scheme: its quantified variables and its type in the store.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct SchemeRef {
    vars: Box<[Name]>,
    ty: SigRef,
}

impl SchemeRef {
    /// The scheme of the stored type `ty`, generalised as
    /// [`Scheme::generalize`] generalises the owned type: every free variable
    /// but the `any` wildcard, in first-seen order. Linear in the distinct
    /// nodes under `ty`: a node already walked adds no variable.
    pub(crate) fn generalize(store: &DeclStore, ty: SigRef) -> Self {
        fn walk(store: &DeclStore, r: SigRef, seen: &mut FxHashSet<SigRef>, out: &mut Vec<Name>) {
            if !seen.insert(r) {
                return;
            }
            let push = |n: &Name, out: &mut Vec<Name>| {
                if !out.contains(n) {
                    out.push(n.clone());
                }
            };
            base::ensure_stack(|| match store.node(r) {
                TyNode::Var(n) => push(n, out),
                TyNode::Fun(a, b) => {
                    walk(store, *a, seen, out);
                    walk(store, *b, seen, out);
                }
                TyNode::App(_, xs) | TyNode::Tuple(xs) => {
                    for x in xs.iter() {
                        walk(store, *x, seen, out);
                    }
                }
                TyNode::Record(fs, ext) => {
                    for (_, x) in fs.iter() {
                        walk(store, *x, seen, out);
                    }
                    if let Some(e) = ext {
                        push(e, out);
                    }
                }
                TyNode::Unit | TyNode::Error => {}
            })
        }
        let mut vars = Vec::new();
        walk(store, ty, &mut FxHashSet::default(), &mut vars);
        vars.retain(|v| v.as_str() != "any");
        #[cfg(test)]
        if crate::sig::FORCE_OWNED_EXPANSION.with(|f| f.get()) {
            // The reference: the owned generalisation.
            vars = Scheme::generalize(store.get(ty)).vars;
        }
        SchemeRef {
            vars: vars.into_boxed_slice(),
            ty,
        }
    }
}

/// One scheme channel of a world: a map from a key to a [`SchemeRef`] into the
/// store of the set it belongs to. Read through [`Channel::view`].
#[derive(Clone, Debug)]
pub struct Channel<K> {
    map: HashMap<K, SchemeRef>,
}

impl<K> Default for Channel<K> {
    fn default() -> Self {
        Channel {
            map: HashMap::new(),
        }
    }
}

impl<K: Eq + Hash + Clone + Ord> Channel<K> {
    /// Store `scheme` at `k`, replacing what was there.
    pub(crate) fn insert(&mut self, store: &mut DeclStore, k: K, scheme: &Scheme) {
        let ty = store.intern(&scheme.ty);
        store.touch();
        self.map.insert(
            k,
            SchemeRef {
                vars: scheme.vars.clone().into_boxed_slice(),
                ty,
            },
        );
    }

    /// Store a scheme already in `store` at `k`, replacing what was there.
    pub(crate) fn insert_ref(&mut self, store: &mut DeclStore, k: K, scheme: SchemeRef) {
        store.touch();
        self.map.insert(k, scheme);
    }

    /// [`Channel::insert_ref`] unless `k` already has a scheme.
    pub(crate) fn insert_ref_if_absent(&mut self, store: &mut DeclStore, k: K, scheme: SchemeRef) {
        if !self.map.contains_key(&k) {
            self.insert_ref(store, k, scheme);
        }
    }

    /// Store the scheme `make` gives at `k` unless `k` already has one.
    pub(crate) fn insert_if_absent(
        &mut self,
        store: &mut DeclStore,
        k: K,
        make: impl FnOnce() -> Scheme,
    ) {
        if !self.map.contains_key(&k) {
            self.insert(store, k, &make());
        }
    }

    /// Read this channel through the store it belongs to.
    pub(crate) fn view<'w>(&'w self, store: &'w DeclStore) -> Sigs<'w, K> {
        Sigs {
            map: &self.map,
            store,
        }
    }

    /// Hand every entry's reference to `f` in sorted key order and store back
    /// what it returns ([`DeclStore::canonicalize`]).
    pub(crate) fn remap(&mut self, f: &mut dyn FnMut(SigRef) -> SigRef) {
        let mut keys: Vec<K> = self.map.keys().cloned().collect();
        keys.sort_unstable();
        for k in keys {
            let s = self.map.get_mut(&k).expect("key listed above");
            s.ty = f(s.ty);
        }
    }

    /// The raw map, for the canonical fast path of equality.
    pub(crate) fn raw(&self) -> &HashMap<K, SchemeRef> {
        &self.map
    }

    /// Payload units of the entries' trees as owned types would hold them
    /// (each entry counted in full). For tests that compare the two forms.
    #[cfg(test)]
    pub(crate) fn tree_units(&self, store: &DeclStore) -> u64 {
        self.map
            .values()
            .map(|s| crate::counters::payload_units(&store.get(s.ty)))
            .sum()
    }
}

/// Are two channels, each read through its own store, equal as values?
pub(crate) fn channel_eq<K: Eq + Hash>(
    sa: &DeclStore,
    a: &Channel<K>,
    sb: &DeclStore,
    b: &Channel<K>,
    memo: &mut EqMemo,
) -> bool {
    a.map.len() == b.map.len()
        && a.map.iter().all(|(k, x)| {
            b.map
                .get(k)
                .is_some_and(|y| x.vars == y.vars && deep_eq(sa, x.ty, sb, y.ty, memo))
        })
}

/// A channel read through its store: a map from a key to a [`SchemeView`].
#[derive(Clone, Copy)]
pub struct Sigs<'w, K> {
    map: &'w HashMap<K, SchemeRef>,
    store: &'w DeclStore,
}

impl<'w, K: Eq + Hash> Sigs<'w, K> {
    /// The scheme stored at `k`.
    pub fn get<Q>(&self, k: &Q) -> Option<SchemeView<'w>>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let store = self.store;
        self.map.get(k).map(|s| SchemeView {
            vars: &s.vars,
            ty: SigView { store, r: s.ty },
        })
    }

    /// The scheme stored at `k`, rebuilt as an owned [`Scheme`].
    pub fn get_scheme<Q>(&self, k: &Q) -> Option<Scheme>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.get(k).map(|s| s.to_scheme())
    }

    pub fn contains_key<Q>(&self, k: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.map.contains_key(k)
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Every entry, in map order (unordered).
    pub fn iter(&self) -> impl Iterator<Item = (&'w K, SchemeView<'w>)> + 'w {
        let store = self.store;
        self.map.iter().map(move |(k, s)| {
            (
                k,
                SchemeView {
                    vars: &s.vars,
                    ty: SigView { store, r: s.ty },
                },
            )
        })
    }

    /// Every key, in map order (unordered).
    pub fn keys(&self) -> impl Iterator<Item = &'w K> + 'w {
        self.map.keys()
    }
}

/// A stored scheme, borrowed from its world.
#[derive(Clone, Copy)]
pub struct SchemeView<'w> {
    vars: &'w [Name],
    ty: SigView<'w>,
}

impl<'w> SchemeView<'w> {
    /// The quantified variables.
    pub fn vars(&self) -> &'w [Name] {
        self.vars
    }

    /// The scheme's type, as a view into the store.
    pub fn ty(&self) -> SigView<'w> {
        self.ty
    }

    /// The scheme rebuilt as an owned [`Scheme`].
    pub fn to_scheme(&self) -> Scheme {
        Scheme {
            vars: self.vars.to_vec(),
            ty: self.ty.to_ty(),
        }
    }

    /// The scheme's type rebuilt as an owned [`Ty`].
    pub fn to_ty(&self) -> Ty {
        self.ty.to_ty()
    }

    /// Is this the scheme `s`, structurally?
    pub fn eq_scheme(&self, s: &Scheme) -> bool {
        self.vars == s.vars.as_slice() && self.ty.eq_ty(&s.ty)
    }
}

impl PartialEq for SchemeView<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.vars == other.vars && self.ty == other.ty
    }
}

impl std::fmt::Debug for SchemeView<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.to_scheme().fmt(f)
    }
}

/// A stored type, borrowed from its world.
#[derive(Clone, Copy)]
pub struct SigView<'w> {
    store: &'w DeclStore,
    r: SigRef,
}

impl<'w> SigView<'w> {
    /// The type rebuilt as an owned [`Ty`].
    pub fn to_ty(&self) -> Ty {
        self.store.get(self.r)
    }

    /// Is this the type `t`, structurally?
    pub fn eq_ty(&self, t: &Ty) -> bool {
        self.store.eq_ty(self.r, t)
    }

    /// The node at this type, with its children as references.
    pub(crate) fn node(&self) -> &'w TyNode<SigRef> {
        self.store.node(self.r)
    }

    /// A child reference of this node, as a view.
    pub(crate) fn at(&self, r: SigRef) -> SigView<'w> {
        SigView {
            store: self.store,
            r,
        }
    }

    /// The tree node count of this type when it is ground (the rule of
    /// `infer::ground_mask`), else 0.
    pub(crate) fn ground(&self) -> u32 {
        self.store.ground(self.r)
    }

    /// Does the type hold the `any` wildcard (a variable named `any`, or a
    /// record row named `any`)? [`crate::infer::ty_contains_any`] of
    /// [`SigView::to_ty`], without the rebuild: a ground node holds no
    /// variable, and a node shared within the type is walked once (#350 C5).
    pub(crate) fn contains_any(&self) -> bool {
        self.any_node(&mut FxHashSet::default(), &|n: &Name| n.as_str() == "any")
    }

    /// Does the type hold a variable (or record row) whose name passes `f`?
    /// Walks each distinct node under this one once and skips ground nodes.
    pub(crate) fn any_var(&self, f: &dyn Fn(&Name) -> bool) -> bool {
        self.any_node(&mut FxHashSet::default(), f)
    }

    fn any_node(&self, seen: &mut FxHashSet<SigRef>, f: &dyn Fn(&Name) -> bool) -> bool {
        if self.ground() > 0 || !seen.insert(self.r) {
            return false;
        }
        base::ensure_stack(|| match self.node() {
            TyNode::Var(n) => f(n),
            TyNode::Fun(a, b) => self.at(*a).any_node(seen, f) || self.at(*b).any_node(seen, f),
            TyNode::App(_, xs) | TyNode::Tuple(xs) => {
                xs.iter().any(|x| self.at(*x).any_node(seen, f))
            }
            TyNode::Record(fs, ext) => {
                ext.as_ref().is_some_and(f) || fs.iter().any(|(_, x)| self.at(*x).any_node(seen, f))
            }
            TyNode::Unit | TyNode::Error => false,
        })
    }

    /// Is the type free of variables, error types, open rows and
    /// applications named `any` (the `is_ground` rule of the lowering's
    /// annotation pins, `db::pin_param_types`)? A node the store counts as
    /// ground with no `any` application under it answers at once; the rest is
    /// walked, each distinct node once (#350 C5).
    pub(crate) fn is_ground_strict(&self) -> bool {
        self.strict(&mut FxHashMap::default())
    }

    fn strict(&self, memo: &mut FxHashMap<SigRef, bool>) -> bool {
        if self.ground() > 0 && !self.store.any_app[self.r.index()] {
            return true;
        }
        if let Some(&g) = memo.get(&self.r) {
            return g;
        }
        let g = base::ensure_stack(|| match self.node() {
            TyNode::Var(_) | TyNode::Error => false,
            TyNode::Fun(a, b) => self.at(*a).strict(memo) && self.at(*b).strict(memo),
            TyNode::App(n, xs) => {
                n.as_str() != "any" && xs.iter().all(|x| self.at(*x).strict(memo))
            }
            TyNode::Tuple(xs) => xs.iter().all(|x| self.at(*x).strict(memo)),
            TyNode::Record(fs, ext) => {
                ext.is_none() && fs.iter().all(|(_, x)| self.at(*x).strict(memo))
            }
            TyNode::Unit => true,
        });
        memo.insert(self.r, g);
        g
    }

    /// The argument and result of a function type, as views.
    pub(crate) fn split_fun(&self) -> Option<(SigView<'w>, SigView<'w>)> {
        match self.node() {
            TyNode::Fun(a, b) => Some((self.at(*a), self.at(*b))),
            _ => None,
        }
    }

    /// The identity of this node: its store and its reference. Two views
    /// with one key spell one type. A cache keyed by it must not outlive the
    /// store (an `Infer` run borrows its world for its whole life).
    pub(crate) fn key(&self) -> SigKey {
        SigKey(self.store.address(), self.r)
    }
}

impl PartialEq for SigView<'_> {
    fn eq(&self, other: &Self) -> bool {
        deep_eq(
            self.store,
            self.r,
            other.store,
            other.r,
            &mut EqMemo::default(),
        )
    }
}

impl std::fmt::Debug for SigView<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.to_ty().fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small deterministic generator (no external crate).
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 33
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// A random type over a small alphabet, so sub-trees repeat: shared
    /// records, repeated `any`, quantified variables inside shared sub-trees,
    /// records with a field twice and open rows.
    fn gen(rng: &mut Lcg, depth: u32, pool: &[Ty]) -> Ty {
        if depth == 0 || rng.below(4) == 0 {
            return match rng.below(8) {
                0 => Ty::var("a"),
                7 => Ty::var("comparable"),
                1 => Ty::var("any"),
                2 => Ty::Unit,
                3 => Ty::Error,
                4 => Ty::app("Int", vec![]),
                5 if !pool.is_empty() => pool[rng.below(pool.len() as u64) as usize].clone(),
                _ => Ty::var("b"),
            };
        }
        match rng.below(6) {
            0 => Ty::Fun(
                Box::new(gen(rng, depth - 1, pool)),
                Box::new(gen(rng, depth - 1, pool)),
            ),
            1 => Ty::app("List", vec![gen(rng, depth - 1, pool)]),
            2 => Ty::Tuple(
                (0..rng.below(3) + 1)
                    .map(|_| gen(rng, depth - 1, pool))
                    .collect(),
            ),
            3 => {
                let n = rng.below(4) as usize;
                let names = ["x", "y", "z", "x"];
                Ty::Record(
                    (0..n)
                        .map(|i| (Name::new(names[i]), gen(rng, depth - 1, pool)))
                        .collect(),
                    (rng.below(3) == 0).then(|| Name::new("r")),
                )
            }
            4 if !pool.is_empty() => pool[rng.below(pool.len() as u64) as usize].clone(),
            _ => Ty::app(
                "Dict",
                vec![gen(rng, depth - 1, pool), gen(rng, depth - 1, pool)],
            ),
        }
    }

    fn scheme(t: Ty) -> Scheme {
        Scheme::generalize(t)
    }

    /// One store with two channels, canonicalised in a fixed order.
    #[derive(Clone, Default)]
    struct Set {
        store: DeclStore,
        a: Channel<u32>,
        b: Channel<String>,
    }
    impl Set {
        fn canonicalize(&mut self) {
            let (a, b) = (&mut self.a, &mut self.b);
            self.store.canonicalize(|f| {
                a.remap(f);
                b.remap(f);
            });
        }
    }

    fn tree_ground(t: &Ty) -> u32 {
        crate::infer::ground_mask(t)[0]
    }

    /// The view readers of #350 C5 answer what the owned readers answer on
    /// the rebuilt type: `contains_any` is `infer::ty_contains_any`,
    /// `is_ground_strict` is the lowering pin's `db::is_ground` (an
    /// application named `any` included), `any_var` sees every free variable
    /// and row, and `split_fun` is `Ty::into_fun`.
    #[test]
    fn view_readers_match_the_owned_readers() {
        for seed in 0..300u64 {
            let mut rng = Lcg(seed * 104729 + 3);
            let pool: Vec<Ty> = (0..4).map(|_| gen(&mut rng, 3, &[])).collect();
            let mut t = gen(&mut rng, 5, &pool);
            if rng.below(4) == 0 {
                t = Ty::Fun(Box::new(Ty::app("any", vec![t.clone()])), Box::new(t));
            }
            let mut store = DeclStore::default();
            let r = store.intern(&t);
            let v = SigView { store: &store, r };
            assert_eq!(
                v.contains_any(),
                crate::infer::ty_contains_any(&t),
                "seed {seed}"
            );
            assert_eq!(
                v.is_ground_strict(),
                crate::db::is_ground(&t),
                "seed {seed}"
            );
            let free = t.free_vars();
            for name in ["a", "b", "r", "comparable", "any"] {
                assert_eq!(
                    v.any_var(&|n: &Name| n.as_str() == name),
                    free.iter().any(|n| n.as_str() == name),
                    "seed {seed} var {name}"
                );
            }
            match (v.split_fun(), t.clone().into_fun()) {
                (Some((a, b)), Ok((x, y))) => {
                    assert_eq!(a.to_ty(), x);
                    assert_eq!(b.to_ty(), y);
                }
                (None, Err(_)) => {}
                _ => panic!("seed {seed}: split_fun differs"),
            }
        }
    }

    #[test]
    fn canonical_stores_are_a_function_of_the_values() {
        for seed in 0..40u64 {
            let mut rng = Lcg(seed * 7919 + 1);
            let pool: Vec<Ty> = (0..4).map(|_| gen(&mut rng, 3, &[])).collect();
            // Final values, plus overwritten values to leave orphans.
            let finals: Vec<(u32, Ty)> = (0..20).map(|k| (k, gen(&mut rng, 5, &pool))).collect();
            let strs: Vec<(String, Ty)> = (0..10)
                .map(|k| (format!("k{k}"), gen(&mut rng, 5, &pool)))
                .collect();
            let junk: Vec<(u32, Ty)> = (0..15)
                .map(|_| (rng.below(20) as u32, gen(&mut rng, 5, &pool)))
                .collect();

            let build = |order: &mut Lcg| {
                let mut s = Set::default();
                // Junk first (overwritten later), then the finals, shuffled.
                let mut ops: Vec<usize> = (0..finals.len()).collect();
                for i in (1..ops.len()).rev() {
                    ops.swap(i, order.below(i as u64 + 1) as usize);
                }
                for (k, t) in &junk {
                    s.a.insert(&mut s.store, *k, &scheme(t.clone()));
                }
                let mut sops: Vec<usize> = (0..strs.len()).collect();
                for i in (1..sops.len()).rev() {
                    sops.swap(i, order.below(i as u64 + 1) as usize);
                }
                for &i in &sops {
                    let (k, t) = &strs[i];
                    s.b.insert(&mut s.store, k.clone(), &scheme(t.clone()));
                }
                for &i in &ops {
                    let (k, t) = &finals[i];
                    s.a.insert(&mut s.store, *k, &scheme(t.clone()));
                }
                s
            };
            let mut one = build(&mut Lcg(seed + 100));
            let mut two = build(&mut Lcg(seed + 200));
            // Before canonicalising: equal values, structurally.
            let mut memo = EqMemo::default();
            assert!(channel_eq(
                &one.store, &one.a, &two.store, &two.a, &mut memo
            ));
            one.canonicalize();
            two.canonicalize();
            assert_eq!(one.store.table, two.store.table, "seed {seed}");
            assert_eq!(one.a.raw(), two.a.raw(), "seed {seed}");
            assert_eq!(one.b.raw(), two.b.raw(), "seed {seed}");
            // Rebuilding gives back exactly what was inserted, and the ground
            // counts agree with the tree rule.
            for (k, t) in &finals {
                let v = one.a.view(&one.store).get(k).expect("inserted");
                assert_eq!(v.to_ty(), *t);
                assert!(v.eq_scheme(&scheme(t.clone())));
                assert_eq!(one.store.ground(v.ty.r), tree_ground(t), "seed {seed}");
            }
            for (k, t) in &strs {
                let v = one.b.view(&one.store).get(k.as_str()).expect("inserted");
                assert_eq!(v.to_ty(), *t);
            }
            // Orphans are gone: every node is reachable, so the store is no
            // larger than the distinct sub-trees of the final values.
            let mut fresh = Set::default();
            for (k, t) in &finals {
                fresh.a.insert(&mut fresh.store, *k, &scheme(t.clone()));
            }
            for (k, t) in &strs {
                fresh
                    .b
                    .insert(&mut fresh.store, k.clone(), &scheme(t.clone()));
            }
            assert_eq!(fresh.store.node_count(), one.store.node_count());
            // Sharing: never larger than the owned trees.
            assert!(
                one.store.payload_units()
                    <= one.a.tree_units(&one.store) + one.b.tree_units(&one.store)
            );
            // Canonicalising twice changes nothing.
            let before = one.store.table.clone();
            one.canonicalize();
            assert_eq!(before, one.store.table);
        }
    }

    /// Everything an instantiation leaves in the union-find: the variable
    /// count, the root, and the read-back of EVERY variable by id (so the ids
    /// are allocated in the same order, not only the same root type).
    fn instance_dump(inf: &mut crate::infer::Infer<'_>, root: crate::TyVarId) -> String {
        let n = inf.uf.var_count();
        let mut out = format!("vars={n} root={root:?} {}\n", inf.read_back(root).render());
        for i in 0..n {
            let t = inf.read_back(crate::TyVarId(i as u32));
            out.push_str(&format!("{i}: {}\n", t.render()));
        }
        out
    }

    /// #350 P2c: instantiating a scheme from the store gives the run the
    /// owned instantiation gives: the same variables, in the same id order,
    /// with the same contents. Random schemes over a small alphabet, so
    /// sub-trees repeat: a repeated `any` inside a shared sub-tree (fresh per
    /// occurrence), shared sub-trees with quantified and bounded variables,
    /// unquantified free variables, ground sub-trees shared between schemes
    /// (the descriptor cache), quantifier orders shuffled, open rows, records
    /// with a field twice, and kernel spines with `()` parameters (relaxed).
    #[test]
    fn view_instantiation_is_the_owned_instantiation() {
        let mut db = hir::SourceDb::new();
        db.add_module(
            "Main",
            syntax::parse("module Main exposing (x)\n\nx = 1\n", base::FileId(0)),
        );
        let world = crate::sig::World::build(&db);
        let mut checked = 0usize;
        for seed in 0..60u64 {
            let mut rng = Lcg(seed * 104729 + 3);
            let mut pool: Vec<Ty> = (0..4).map(|_| gen(&mut rng, 3, &[])).collect();
            // Ground records and functions to share, and a spine with `()`.
            pool.push(Ty::Record(
                vec![
                    (Name::new("x"), Ty::app("Int", vec![])),
                    (
                        Name::new("y"),
                        Ty::app("List", vec![Ty::app("String", vec![])]),
                    ),
                ],
                None,
            ));
            pool.push(Ty::app("Maybe", vec![Ty::var("number"), Ty::var("any")]));
            let mut set = Set::default();
            let mut types = Vec::new();
            for k in 0..12u32 {
                let mut t = gen(&mut rng, 5, &pool);
                if rng.below(3) == 0 {
                    t = Ty::Fun(
                        Box::new(Ty::Unit),
                        Box::new(Ty::Fun(
                            Box::new(t.clone()),
                            Box::new(Ty::Fun(Box::new(Ty::Unit), Box::new(t))),
                        )),
                    );
                }
                let mut sc = scheme(t);
                // Shuffle the quantifiers, sometimes leave one free.
                for i in (1..sc.vars.len()).rev() {
                    sc.vars.swap(i, rng.below(i as u64 + 1) as usize);
                }
                if !sc.vars.is_empty() && rng.below(3) == 0 {
                    sc.vars.pop();
                }
                set.a.insert(&mut set.store, k, &sc);
                types.push((k, sc));
            }
            set.canonicalize();
            for use_inferred in [false, true] {
                for relax in [false, true] {
                    // One run each, instantiating every scheme twice, so the
                    // second instance of a ground sub-tree hits the cache.
                    let mut by_view =
                        crate::infer::Infer::new(&world, &db).with_inferred(use_inferred);
                    let mut by_owned =
                        crate::infer::Infer::new(&world, &db).with_inferred(use_inferred);
                    by_owned.owned_schemes = true;
                    for _ in 0..2 {
                        for (k, sc) in &types {
                            let v = set.a.view(&set.store).get(k).expect("stored");
                            assert!(v.eq_scheme(sc));
                            let a = by_view.instantiate_sig(v, relax);
                            let b = by_owned.instantiate_sig(v, relax);
                            assert_eq!(a, b, "seed {seed} key {k}");
                            checked += 1;
                        }
                    }
                    let (ra, rb) = (
                        crate::TyVarId(by_view.uf.var_count() as u32 - 1),
                        crate::TyVarId(by_owned.uf.var_count() as u32 - 1),
                    );
                    assert_eq!(
                        instance_dump(&mut by_view, ra),
                        instance_dump(&mut by_owned, rb),
                        "seed {seed} relax {relax} inferred {use_inferred}"
                    );
                }
            }
        }
        assert!(checked > 1000);
    }

    #[test]
    fn a_fork_writes_without_disturbing_its_base() {
        let mut base = Set::default();
        let rec = Ty::Record(vec![(Name::new("x"), Ty::app("Int", vec![]))], None);
        base.a.insert(&mut base.store, 1, &scheme(rec.clone()));
        base.canonicalize();
        let mut fork = base.clone();
        assert!(fork.store.index.is_none());
        let f = Ty::Fun(Box::new(rec.clone()), Box::new(rec.clone()));
        fork.a.insert(&mut fork.store, 2, &scheme(f.clone()));
        // The fork's index was rebuilt over the base nodes: the record is
        // shared, not stored twice.
        assert_eq!(fork.store.node_count(), base.store.node_count() + 1);
        assert_eq!(base.a.view(&base.store).len(), 1);
        assert_eq!(fork.a.view(&fork.store).get(&2).map(|s| s.to_ty()), Some(f));
        assert!(!fork.store.is_canonical());
        assert!(base.store.is_canonical());
    }

    #[test]
    fn views_compare_by_structure_across_stores() {
        let mut one = Set::default();
        let mut two = Set::default();
        let t = Ty::Fun(Box::new(Ty::var("a")), Box::new(Ty::app("Int", vec![])));
        // Different numbering: `two` interns an unrelated type first.
        two.a
            .insert(&mut two.store, 9, &scheme(Ty::app("String", vec![])));
        one.a.insert(&mut one.store, 1, &scheme(t.clone()));
        two.a.insert(&mut two.store, 1, &scheme(t));
        let x = one.a.view(&one.store).get(&1).unwrap();
        let y = two.a.view(&two.store).get(&1).unwrap();
        assert_ne!(x.ty.r, y.ty.r);
        assert_eq!(x, y);
        let z = two.a.view(&two.store).get(&9).unwrap();
        assert_ne!(x, z);
    }
}
