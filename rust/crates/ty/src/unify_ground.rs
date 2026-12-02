//! Private immutable ground descriptors (#350, cause 1).
//!
//! A descriptor is a DAG: each node owns its children as shared
//! sub-descriptors, so a `Model` record inside N distinct signatures is one
//! sub-descriptor, not N copies. The ids an instance takes are still the flat
//! postorder offsets of the EXPANDED tree (node `i` of an instance is the
//! logical id `origin + i`), exactly the ids the node-by-node build gives, so
//! a node is found by its offset ([`GroundShape::locate`]): `ends[i]` is the
//! number of flat nodes in the first `i + 1` children, and the node itself is
//! the last offset. A node's parent is computed from the path `locate`
//! walks, never stored on a sub-descriptor (a sub-descriptor sits at many
//! offsets, under many parents).
//!
//! Sub-descriptors are hash-consed by their exact node ([`ShapeInterner`]):
//! the head as written (a bare and a qualified name are two heads, record
//! fields in their stored order, no normalisation) and the identity of each
//! child. Offsets are NOT UF ids. Instance origin is separate layout and
//! ownership metadata on [`FrozenRef`].
use super::{Content, FlatTy};
use crate::{Ty, TyVarId};
use base::Name;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

/// The largest ground instance (expanded nodes) a union-find takes. A type
/// whose expansion is larger (an alias chain that doubles at each step) is a
/// diagnostic, never a panic and never an allocation of that size: reading
/// it back would build the expanded tree.
pub(crate) const MAX_GROUND_NODES: usize = 1 << 24;

/// The head of one descriptor node: what a node is, without its children.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Head {
    App(Name),
    Fun,
    /// Field names in their stored order; child `i` is field `i`.
    Record(Box<[Name]>),
    Tuple,
    Unit,
}

/// One descriptor node and, through its children, the whole ground type.
#[derive(Debug)]
pub(crate) struct GroundShape {
    head: Head,
    kids: Box<[Arc<GroundShape>]>,
    /// `ends[i]`: flat nodes in `kids[..=i]`, so child `i` takes the flat
    /// offsets `ends[i - 1]..ends[i]` (from 0 for the first) and its root is
    /// `ends[i] - 1`.
    ends: Box<[usize]>,
    /// Flat nodes in the expanded tree, this node included.
    len: usize,
    /// A record's field positions sorted by name (#350 C3b), so a field
    /// access finds a field of a frozen record without reading the record
    /// into a map. Empty for any other head.
    by_name: Box<[u32]>,
    /// Levels in the deepest path down from this node, this node included
    /// (a leaf is 1).
    height: u32,
    /// The heavy path down from this node (see [`Hop`]), built on the first
    /// [`GroundShape::locate`] that starts a descent here, and only when the
    /// node is more than [`SPINE_MIN_HEIGHT`] levels high.
    spine: OnceLock<Box<[Hop]>>,
}

#[cfg(test)]
thread_local! {
    /// Steps [`GroundShape::locate`] took on this thread (tests).
    pub(crate) static LOCATE_STEPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A descriptor this many levels high, or less, is located by plain
/// descent; a higher one gets a [`Hop`] spine.
const SPINE_MIN_HEIGHT: u32 = 32;

/// One node of a descriptor node's heavy path: from the node, each step goes
/// to the highest child (the first one of equal height). `base` is the flat
/// offset of the node's first sub-tree node and `parent` the flat offset of
/// its parent, both relative to the first node of the path's head. The
/// sub-trees of a path are nested ranges, so [`GroundShape::locate`] finds
/// the deepest one holding an offset with one binary search instead of one
/// step per level. A refrozen arrow chain (the curried constructor of a
/// 12 000-field codec) is a descriptor 12 000 levels deep: located level by
/// level, a walk down its ids cost the square of the chain.
#[derive(Debug)]
struct Hop {
    sub: Arc<GroundShape>,
    base: usize,
    parent: usize,
}

impl Drop for GroundShape {
    /// Drop the descriptor DAG with an explicit stack. A refrozen arrow chain
    /// (a 12 000-field codec constructor) is a descriptor as deep as the
    /// chain, and the drop glue would recurse once per level.
    fn drop(&mut self) {
        let mut stack: Vec<Arc<GroundShape>> = std::mem::take(&mut self.kids).into_vec();
        // A spine holds the nodes of its path too: they are released here,
        // with the children, not by the drop glue one level at a time.
        if let Some(spine) = self.spine.take() {
            stack.extend(spine.into_vec().into_iter().map(|h| h.sub));
        }
        while let Some(kid) = stack.pop() {
            if let Some(mut inner) = Arc::into_inner(kid) {
                stack.extend(std::mem::take(&mut inner.kids).into_vec());
                if let Some(spine) = inner.spine.take() {
                    stack.extend(spine.into_vec().into_iter().map(|h| h.sub));
                }
            }
        }
    }
}

/// A located node: the sub-descriptor rooted at it, and the flat offset of
/// that sub-descriptor's first node in the instance's root descriptor.
#[derive(Clone, Copy, Debug)]
pub(super) struct At<'a> {
    pub(super) sub: &'a Arc<GroundShape>,
    pub(super) base: usize,
}

impl<'a> At<'a> {
    pub(super) fn head(&self) -> &'a Head {
        &self.sub.head
    }
    pub(super) fn arity(&self) -> usize {
        self.sub.kids.len()
    }
    /// The flat offset of child `i`.
    pub(super) fn child(&self, i: usize) -> usize {
        self.base + self.sub.ends[i] - 1
    }
    /// Child `i`, located, in O(1).
    pub(super) fn child_at(&self, i: usize) -> At<'a> {
        At {
            sub: &self.sub.kids[i],
            base: self.base + if i == 0 { 0 } else { self.sub.ends[i - 1] },
        }
    }
    /// The flat offset of this node (the last of its sub-tree).
    pub(super) fn offset(&self) -> usize {
        self.base + self.sub.len - 1
    }
    /// Flat nodes in this node's sub-tree, itself included.
    pub(super) fn size(&self) -> usize {
        self.sub.len
    }
    /// The position of field `name` of a record node, in O(log fields)
    /// (#350 C3b). `None` for a missing field or another head.
    pub(super) fn field(&self, name: &Name) -> Option<usize> {
        let Head::Record(names) = &self.sub.head else {
            return None;
        };
        let by_name = &self.sub.by_name;
        let at = by_name
            .binary_search_by(|&i| names[i as usize].as_str().cmp(name.as_str()))
            .ok()?;
        let i = by_name[at] as usize;
        (names[i] == *name).then_some(i)
    }
}

impl GroundShape {
    /// Flat nodes in the descriptor (the ids an instance takes).
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// The node at flat offset `flat`, and its parent's flat offset, found
    /// by walking down from the root. A node more than
    /// [`SPINE_MIN_HEIGHT`] levels high jumps along its heavy path
    /// ([`Hop`]) with one binary search, so a lookup costs O(log² nodes)
    /// on a deep descriptor, not one step per level.
    pub(super) fn locate(self: &Arc<Self>, flat: usize) -> (At<'_>, Option<usize>) {
        assert!(flat < self.len, "ground node offset out of range");
        let mut at = At { sub: self, base: 0 };
        let mut parent = None;
        // Whether `at` heads a heavy path here: it is the root or a light
        // child. A node reached by a jump is on its head's path already, and
        // the offset is in none of its path's deeper nodes.
        let mut head = true;
        loop {
            #[cfg(test)]
            LOCATE_STEPS.with(|c| c.set(c.get() + 1));
            let root = at.offset();
            if flat == root {
                return (at, parent);
            }
            let rel = flat - at.base;
            if head && at.sub.height > SPINE_MIN_HEIGHT {
                let spine = at.sub.spine();
                let k = spine.partition_point(|h| rel >= h.base && rel < h.base + h.sub.len);
                if k > 0 {
                    let h = &spine[k - 1];
                    parent = Some(at.base + h.parent);
                    at = At {
                        sub: &h.sub,
                        base: at.base + h.base,
                    };
                    head = false;
                    continue;
                }
            }
            let i = at.sub.ends.partition_point(|&e| e <= rel);
            parent = Some(root);
            at = at.child_at(i);
            head = true;
        }
    }

    /// The node at flat offset `flat` and its parent's, one level at a time
    /// (the reference [`Self::locate`] must equal; tests).
    #[cfg(test)]
    pub(super) fn locate_by_levels(self: &Arc<Self>, flat: usize) -> (At<'_>, Option<usize>) {
        assert!(flat < self.len, "ground node offset out of range");
        let mut at = At { sub: self, base: 0 };
        let mut parent = None;
        loop {
            let root = at.offset();
            if flat == root {
                return (at, parent);
            }
            let rel = flat - at.base;
            let i = at.sub.ends.partition_point(|&e| e <= rel);
            parent = Some(root);
            at = at.child_at(i);
        }
    }

    /// This node's heavy path ([`Hop`]), built once.
    fn spine(&self) -> &[Hop] {
        self.spine.get_or_init(|| {
            let mut hops = Vec::with_capacity(self.height as usize);
            let mut cur: &GroundShape = self;
            let mut base = 0usize;
            while !cur.kids.is_empty() {
                let mut i = 0;
                for (j, k) in cur.kids.iter().enumerate() {
                    if k.height > cur.kids[i].height {
                        i = j;
                    }
                }
                let child_base = base + if i == 0 { 0 } else { cur.ends[i - 1] };
                hops.push(Hop {
                    sub: cur.kids[i].clone(),
                    base: child_base,
                    parent: base + cur.len - 1,
                });
                cur = &cur.kids[i];
                base = child_base;
            }
            hops.into_boxed_slice()
        })
    }

    /// Levels in the deepest path down from this node (tests).
    #[cfg(test)]
    pub(crate) fn height(&self) -> u32 {
        self.height
    }

    /// The node at flat offset `flat`.
    pub(super) fn at(self: &Arc<Self>, flat: usize) -> At<'_> {
        self.locate(flat).0
    }

    /// The descriptor of a ground type of any shape (#350: a maximal ground
    /// sub-tree, not only a constructor's function type), or `None` when the
    /// type holds a variable, the error type, an open row or a record with a
    /// field twice. Built with a private interner: equal sub-trees of `ty`
    /// are still one sub-descriptor (tests; inference builds through its
    /// [`ShapeCache`]).
    #[cfg(test)]
    pub(crate) fn constructor(ty: &Ty) -> Option<Arc<Self>> {
        ShapeInterner::default().from_ty(ty)
    }

    /// Do this sub-descriptor and `other` hold the same ground type, node for
    /// node (#350 1c)? Names compare exactly (a bare and a qualified name are
    /// not equal here) and record fields in their stored order: `false` only
    /// means the caller unifies node by node, as before. One interner gives
    /// equal sub-trees one descriptor, so the pointer test answers at once.
    pub(super) fn same_tree(a: &Arc<GroundShape>, b: &Arc<GroundShape>) -> bool {
        base::ensure_stack(|| {
            Arc::ptr_eq(a, b)
                || (a.len == b.len
                    && a.head == b.head
                    && a.kids.len() == b.kids.len()
                    && a.kids
                        .iter()
                        .zip(b.kids.iter())
                        .all(|(x, y)| Self::same_tree(x, y)))
        })
    }

    /// The ground type of this sub-descriptor as read-back builds it (#350
    /// 1d): record fields sorted by name. Read straight from the
    /// descriptor, so a read of a frozen node stores and thaws nothing.
    pub(crate) fn to_ty(&self) -> Ty {
        base::ensure_stack(|| match &self.head {
            Head::App(name) => Ty::App(name.clone(), self.kids.iter().map(|k| k.to_ty()).collect()),
            Head::Fun => Ty::Fun(
                Box::new(self.kids[0].to_ty()),
                Box::new(self.kids[1].to_ty()),
            ),
            Head::Record(names) => {
                let mut fields: Vec<(Name, Ty)> = names
                    .iter()
                    .zip(self.kids.iter())
                    .map(|(n, k)| (n.clone(), k.to_ty()))
                    .collect();
                fields.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
                Ty::Record(fields, None)
            }
            Head::Tuple => Ty::Tuple(self.kids.iter().map(|k| k.to_ty()).collect()),
            Head::Unit => Ty::Unit,
        })
    }

    /// [`GroundShape::to_ty`] interned node by node into `b`, in the order
    /// read-back interns a node-by-node type: children first, a record's
    /// fields in name order. The unmemoised reference of
    /// [`GroundShape::intern_memo`] (tests).
    #[cfg(test)]
    pub(crate) fn intern_into(
        &self,
        b: &mut crate::tytable::TyTableBuilder,
    ) -> crate::tytable::TyRef {
        use crate::tytable::TyNode;
        base::ensure_stack(|| {
            let node = match &self.head {
                Head::App(name) => TyNode::App(
                    name.clone(),
                    self.kids.iter().map(|k| k.intern_into(b)).collect(),
                ),
                Head::Fun => {
                    let x = self.kids[0].intern_into(b);
                    let y = self.kids[1].intern_into(b);
                    TyNode::Fun(x, y)
                }
                Head::Record(names) => {
                    // Read in the union-find's field order (a `BTreeMap` by
                    // `Name`), then sorted by spelling, as read-back does.
                    let mut by_name: Vec<(&Name, &Arc<GroundShape>)> =
                        names.iter().zip(self.kids.iter()).collect();
                    by_name.sort_by(|a, b| a.0.cmp(b.0));
                    let mut fields: Vec<(Name, crate::tytable::TyRef)> = by_name
                        .into_iter()
                        .map(|(n, k)| (n.clone(), k.intern_into(b)))
                        .collect();
                    fields.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
                    TyNode::Record(fields.into_boxed_slice(), None)
                }
                Head::Tuple => TyNode::Tuple(self.kids.iter().map(|k| k.intern_into(b)).collect()),
                Head::Unit => TyNode::Unit,
            };
            b.intern_node(node)
        })
    }
}

/// The table references of the descriptors already interned into one
/// builder ([`GroundShape::intern_memo`]), keyed by descriptor address. Each
/// entry holds the descriptor, so an address in a key is never reused while
/// the memo lives (#350 C3).
pub(crate) type InternedShapes =
    HashMap<usize, (Arc<GroundShape>, crate::tytable::TyRef), rustc_hash::FxBuildHasher>;

impl GroundShape {
    /// [`GroundShape::intern_into`], each descriptor node interned once per
    /// builder: a node `memo` already holds is not walked again. A
    /// descriptor is immutable, so the reference stored for it is the one a
    /// fresh walk would give; a node interned again is a hit in the builder,
    /// so the builder's numbering is the one the unmemoised walk gives too.
    /// Linear in the distinct descriptor nodes, not in the expanded tree
    /// (#350 C3: a `Model` read back from N defs into one table is walked
    /// once, not N times).
    pub(crate) fn intern_memo(
        self: &Arc<Self>,
        b: &mut crate::tytable::TyTableBuilder,
        memo: &mut InternedShapes,
    ) -> crate::tytable::TyRef {
        use crate::tytable::TyNode;
        let key = Arc::as_ptr(self) as usize;
        if let Some((_, r)) = memo.get(&key) {
            return *r;
        }
        let r = base::ensure_stack(|| {
            let node = match &self.head {
                Head::App(name) => TyNode::App(
                    name.clone(),
                    self.kids.iter().map(|k| k.intern_memo(b, memo)).collect(),
                ),
                Head::Fun => {
                    let x = self.kids[0].intern_memo(b, memo);
                    let y = self.kids[1].intern_memo(b, memo);
                    TyNode::Fun(x, y)
                }
                Head::Record(names) => {
                    // The order `intern_into` interns the fields in.
                    let mut by_name: Vec<(&Name, &Arc<GroundShape>)> =
                        names.iter().zip(self.kids.iter()).collect();
                    by_name.sort_by(|a, b| a.0.cmp(b.0));
                    let mut fields: Vec<(Name, crate::tytable::TyRef)> = by_name
                        .into_iter()
                        .map(|(n, k)| (n.clone(), k.intern_memo(b, memo)))
                        .collect();
                    fields.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
                    TyNode::Record(fields.into_boxed_slice(), None)
                }
                Head::Tuple => {
                    TyNode::Tuple(self.kids.iter().map(|k| k.intern_memo(b, memo)).collect())
                }
                Head::Unit => TyNode::Unit,
            };
            b.intern_node(node)
        });
        memo.insert(key, (self.clone(), r));
        r
    }
}

/// The hash-cons table of descriptor nodes: one node per exact
/// `(head, children)`, the children by identity. It holds every node it
/// made, so a child's address in a key is never reused while the table
/// lives.
#[derive(Default)]
pub(crate) struct ShapeInterner {
    nodes: HashMap<(Head, Box<[usize]>), Arc<GroundShape>, rustc_hash::FxBuildHasher>,
}

impl ShapeInterner {
    /// The node `head` over `kids`: the stored one, or a new one.
    fn node(&mut self, head: Head, kids: Vec<Arc<GroundShape>>) -> Option<Arc<GroundShape>> {
        let key: Box<[usize]> = kids.iter().map(|k| Arc::as_ptr(k) as usize).collect();
        let key = (head, key);
        if let Some(s) = self.nodes.get(&key) {
            return Some(s.clone());
        }
        let mut ends = Vec::with_capacity(kids.len());
        let mut len: usize = 0;
        for k in &kids {
            len = len.checked_add(k.len)?;
            ends.push(len);
        }
        let len = len.checked_add(1)?;
        let height = 1 + kids.iter().map(|k| k.height).max().unwrap_or(0);
        crate::counters::GROUND_SHAPE_NODES.add(1 + kids.len() as u64);
        #[cfg(test)]
        SHAPE_NODES_PROBE.with(|c| c.set(c.get() + 1 + kids.len() as u64));
        let by_name = match &key.0 {
            Head::Record(names) => {
                let mut ix: Vec<u32> = (0..names.len() as u32).collect();
                ix.sort_by(|&a, &b| names[a as usize].as_str().cmp(names[b as usize].as_str()));
                ix.into_boxed_slice()
            }
            _ => Box::default(),
        };
        let shape = Arc::new(GroundShape {
            head: key.0.clone(),
            kids: kids.into_boxed_slice(),
            ends: ends.into_boxed_slice(),
            len,
            by_name,
            height,
            spine: OnceLock::new(),
        });
        self.nodes.insert(key, shape.clone());
        Some(shape)
    }

    /// Distinct nodes held (tests).
    #[cfg(test)]
    pub(crate) fn len_for_test(&self) -> usize {
        self.nodes.len()
    }

    /// [`Self::node`] (tests).
    #[cfg(test)]
    pub(super) fn node_for_test(
        &mut self,
        head: Head,
        kids: Vec<Arc<GroundShape>>,
    ) -> Option<Arc<GroundShape>> {
        self.node(head, kids)
    }

    /// The descriptor of the owned ground type `ty` ([`GroundShape::constructor`]).
    pub(crate) fn from_ty(&mut self, ty: &Ty) -> Option<Arc<GroundShape>> {
        base::ensure_stack(|| {
            let (head, kids) = match ty {
                Ty::Var(_) | Ty::Error | Ty::Record(_, Some(_)) => return None,
                Ty::App(name, args) => (
                    Head::App(name.clone()),
                    args.iter()
                        .map(|t| self.from_ty(t))
                        .collect::<Option<Vec<_>>>()?,
                ),
                Ty::Fun(a, b) => (Head::Fun, vec![self.from_ty(a)?, self.from_ty(b)?]),
                Ty::Record(fields, None) => {
                    let mut seen = HashSet::new();
                    let mut names = Vec::with_capacity(fields.len());
                    let mut kids = Vec::with_capacity(fields.len());
                    for (name, ty) in fields {
                        if !seen.insert(name) {
                            return None;
                        }
                        names.push(name.clone());
                        kids.push(self.from_ty(ty)?);
                    }
                    (Head::Record(names.into_boxed_slice()), kids)
                }
                Ty::Tuple(xs) => (
                    Head::Tuple,
                    xs.iter()
                        .map(|t| self.from_ty(t))
                        .collect::<Option<Vec<_>>>()?,
                ),
                Ty::Unit => (Head::Unit, Vec::new()),
            };
            self.node(head, kids)
        })
    }
}

/// The descriptors of one check or one lowering ([`ground_shape_scope`]),
/// or of one inference run when no scope is open: the hash-cons table, and
/// the descriptor of each ground declaration-store node of a PINNED world.
/// A [`crate::declstore::SigKey`] names a node by its store's address, so a
/// key is only kept for a store this cache keeps alive ([`Self::pin`]): its
/// address cannot be reused while the cache lives. Never stored in a query
/// output; dropped with the scope.
#[derive(Default)]
pub(crate) struct ShapeCache {
    interner: ShapeInterner,
    by_sig: HashMap<crate::declstore::SigKey, Arc<GroundShape>>,
    /// The declaration cores whose stores' keys `by_sig` may hold.
    pins: Vec<Arc<crate::sig::WorldDecls>>,
    pinned_stores: HashSet<usize>,
}

impl ShapeCache {
    /// Keep `decls` (and so its store's address) alive for this cache's
    /// life, so `by_sig` may key its nodes.
    fn pin(&mut self, decls: &Arc<crate::sig::WorldDecls>) {
        if self.pinned_stores.insert(decls.sigs.store.address()) {
            self.pins.push(decls.clone());
        }
    }

    pub(crate) fn interner(&mut self) -> &mut ShapeInterner {
        &mut self.interner
    }

    /// The descriptor of the store node `v` ([`GroundShape::from_sig`]):
    /// from `local` (this inference run's memo, which borrows the world for
    /// its life), from `by_sig` for a pinned store, else built through the
    /// interner. Every ground node visited is memoised, so a sub-tree shared
    /// by many signatures is walked once per run (and once per scope for a
    /// pinned store).
    pub(crate) fn from_sig(
        &mut self,
        v: crate::SigView<'_>,
        local: &mut HashMap<crate::declstore::SigKey, Arc<GroundShape>>,
    ) -> Option<Arc<GroundShape>> {
        use crate::tytable::TyNode;
        base::ensure_stack(|| {
            let key = v.key();
            if let Some(s) = local.get(&key) {
                return Some(s.clone());
            }
            let pinned = self.pinned_stores.contains(&key.store());
            if pinned {
                if let Some(s) = self.by_sig.get(&key) {
                    local.insert(key, s.clone());
                    return Some(s.clone());
                }
            }
            let (head, kids) = match v.node() {
                TyNode::Var(_) | TyNode::Error | TyNode::Record(_, Some(_)) => return None,
                TyNode::App(name, args) => (
                    Head::App(name.clone()),
                    args.iter()
                        .map(|t| self.from_sig(v.at(*t), local))
                        .collect::<Option<Vec<_>>>()?,
                ),
                TyNode::Fun(a, b) => (
                    Head::Fun,
                    vec![
                        self.from_sig(v.at(*a), local)?,
                        self.from_sig(v.at(*b), local)?,
                    ],
                ),
                TyNode::Record(fields, None) => {
                    let mut seen = HashSet::new();
                    let mut names = Vec::with_capacity(fields.len());
                    let mut kids = Vec::with_capacity(fields.len());
                    for (name, ty) in fields.iter() {
                        if !seen.insert(name) {
                            return None;
                        }
                        names.push(name.clone());
                        kids.push(self.from_sig(v.at(*ty), local)?);
                    }
                    (Head::Record(names.into_boxed_slice()), kids)
                }
                TyNode::Tuple(xs) => (
                    Head::Tuple,
                    xs.iter()
                        .map(|t| self.from_sig(v.at(*t), local))
                        .collect::<Option<Vec<_>>>()?,
                ),
                TyNode::Unit => (Head::Unit, Vec::new()),
            };
            let shape = self.interner.node(head, kids)?;
            local.insert(key, shape.clone());
            if pinned {
                self.by_sig.insert(key, shape.clone());
            }
            Some(shape)
        })
    }
}

#[cfg(test)]
thread_local! {
    /// Test probe: [`crate::counters::GROUND_SHAPE_NODES`] of this thread
    /// only (the process-wide counter sees every test thread).
    pub(crate) static SHAPE_NODES_PROBE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

thread_local! {
    /// The open [`ground_shape_scope`] of this thread, if any.
    static SCOPE: RefCell<Option<Rc<RefCell<ShapeCache>>>> = const { RefCell::new(None) };
}

/// One descriptor cache for every inference run on this thread while it
/// lives (#350 cause 1): a check or a one-shot lowering opens it, so a
/// ground sub-tree shared by many defs' signatures is one descriptor for the
/// whole check, built once. Caller-owned: dropping the guard drops the cache
/// (an inner guard on the same thread joins the outer cache and only pins
/// its world). The descriptors are private to the union-find of each run and
/// never reach a query output, and an equal descriptor from any cache gives
/// the same ids, types and errors, so a run's result does not depend on
/// whether a scope is open.
pub struct GroundShapeScope {
    owner: bool,
}

/// Open a [`GroundShapeScope`] for inference against `world`.
pub fn ground_shape_scope(world: &crate::sig::World) -> GroundShapeScope {
    SCOPE.with(|s| {
        let mut s = s.borrow_mut();
        match s.as_ref() {
            Some(cache) => {
                cache.borrow_mut().pin(world.decls_arc());
                GroundShapeScope { owner: false }
            }
            None => {
                let mut cache = ShapeCache::default();
                cache.pin(world.decls_arc());
                *s = Some(Rc::new(RefCell::new(cache)));
                GroundShapeScope { owner: true }
            }
        }
    })
}

impl Drop for GroundShapeScope {
    fn drop(&mut self) {
        if self.owner {
            SCOPE.with(|s| *s.borrow_mut() = None);
        }
    }
}

/// The cache an inference run uses: the open scope's, else its own.
pub(crate) fn current_shape_cache() -> Rc<RefCell<ShapeCache>> {
    SCOPE
        .with(|s| s.borrow().clone())
        .unwrap_or_else(|| Rc::new(RefCell::new(ShapeCache::default())))
}

#[derive(Clone)]
pub(super) struct FrozenRef {
    /// The instance's root descriptor.
    pub(super) shape: Arc<GroundShape>,
    pub(super) origin: TyVarId,
    /// The flat offset of this node in `shape`.
    pub(super) node: usize,
    /// The node located ([`GroundShape::locate`]): its sub-descriptor and
    /// the flat offset of that sub-descriptor's first node.
    sub: Arc<GroundShape>,
    base: usize,
    /// A record node without some of its fields (#350 C3b): the sorted
    /// field positions left out. The row of an open record unified with a
    /// frozen closed record is the record without the open record's fields;
    /// it is this view of the record's node, so binding the row copies no
    /// field. `None` for the node itself.
    minus: Option<Arc<[u32]>>,
}
impl std::fmt::Debug for FrozenRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrozenRef")
            .field("origin", &self.origin)
            .field("node", &self.node)
            .finish()
    }
}
impl FrozenRef {
    /// Node `node` (a flat offset) of the instance of `shape` at `origin`.
    pub(super) fn new(shape: Arc<GroundShape>, origin: TyVarId, node: usize) -> Self {
        let (sub, base) = {
            let at = shape.at(node);
            (at.sub.clone(), at.base)
        };
        FrozenRef {
            shape,
            origin,
            node,
            sub,
            base,
            minus: None,
        }
    }
    /// The root node of the instance of `shape` at `origin`.
    pub(super) fn root(shape: Arc<GroundShape>, origin: TyVarId) -> Self {
        FrozenRef {
            node: shape.len() - 1,
            sub: shape.clone(),
            base: 0,
            shape,
            origin,
            minus: None,
        }
    }
    pub(super) fn view(&self) -> FrozenView<'_> {
        FrozenView {
            shape: &self.shape,
            origin: self.origin,
            node: self.node,
            at: At {
                sub: &self.sub,
                base: self.base,
            },
            minus: self.minus.as_deref(),
        }
    }
}

/// A frozen node as a reader sees it: borrowed from a stored
/// [`FrozenRef`] or from the frozen range a virtual ID belongs to (#350 1d).
/// `node` is the flat offset in the instance's root descriptor `shape`;
/// `at` is that node located.
#[derive(Clone, Copy)]
pub(super) struct FrozenView<'a> {
    pub(super) shape: &'a Arc<GroundShape>,
    pub(super) origin: TyVarId,
    pub(super) node: usize,
    at: At<'a>,
    /// See [`FrozenRef`]'s `minus`.
    minus: Option<&'a [u32]>,
}
impl<'a> FrozenView<'a> {
    /// Node `node` (a flat offset) of the instance of `shape` at `origin`.
    pub(super) fn new(shape: &'a Arc<GroundShape>, origin: TyVarId, node: usize) -> Self {
        FrozenView {
            shape,
            origin,
            node,
            at: shape.at(node),
            minus: None,
        }
    }
    /// Is this a record node without some of its fields (#350 C3b)? Such a
    /// view is not a descriptor node: it is never linked, never read as a
    /// descriptor, and never its own root.
    pub(super) fn is_partial(&self) -> bool {
        self.minus.is_some()
    }
    fn left_out(&self, i: usize) -> bool {
        self.minus
            .is_some_and(|m| m.binary_search(&(i as u32)).is_ok())
    }
    /// The child IDs of this node (a partial record's remaining fields).
    pub(super) fn child_ids(&self) -> impl Iterator<Item = TyVarId> + '_ {
        let at = self.at;
        (0..at.arity())
            .filter(move |&i| !self.left_out(i))
            .map(move |i| self.id(at.child(i)))
    }
    /// The fields of this record node (a partial record's remaining ones).
    pub(super) fn record_width(&self) -> usize {
        self.at.arity() - self.minus.map_or(0, |m| m.len())
    }
    /// This record node without the fields at the sorted `positions`
    /// (#350 C3b).
    pub(super) fn without(&self, positions: Vec<u32>) -> FrozenRef {
        debug_assert!(matches!(self.at.head(), Head::Record(_)));
        debug_assert!(
            self.minus.is_none(),
            "a partial record is not narrowed again"
        );
        debug_assert!(positions.windows(2).all(|w| w[0] < w[1]));
        let mut r = self.to_ref();
        r.minus = Some(positions.into());
        r
    }
    /// The logical id of flat offset `node` of this instance.
    pub(super) fn id(&self, node: usize) -> TyVarId {
        // The instance's ids were reserved when it was made, so they fit.
        TyVarId(self.origin.0 + node as u32)
    }
    /// The node, located.
    pub(super) fn at(&self) -> At<'a> {
        self.at
    }
    /// Child `i` of this node, as a view (O(1)).
    pub(super) fn child_view(&self, i: usize) -> FrozenView<'a> {
        let at = self.at.child_at(i);
        FrozenView {
            shape: self.shape,
            origin: self.origin,
            node: at.offset(),
            at,
            minus: None,
        }
    }
    /// Flat nodes in this node's sub-tree, itself included.
    pub(super) fn size(&self) -> usize {
        self.at.size()
    }
    /// The flat offset of this node's parent in the instance, from the path
    /// that locates it (#350 C2: a sub-descriptor has no parent of its own).
    pub(super) fn parent(&self) -> Option<usize> {
        self.shape.locate(self.node).1
    }
    /// Same ground sub-tree as `other`'s node (#350 1c).
    pub(super) fn same_subtree(&self, other: &FrozenView<'_>) -> bool {
        !self.is_partial()
            && !other.is_partial()
            && GroundShape::same_tree(self.at.sub, other.at.sub)
    }
    /// The ID of field `name` of this record node, and its position
    /// (#350 C3b): read from the descriptor, nothing stored.
    pub(super) fn record_field(&self, name: &Name) -> Option<(TyVarId, usize)> {
        let i = self.at.field(name)?;
        if self.left_out(i) {
            return None;
        }
        Some((self.id(self.at.child(i)), i))
    }
    /// The located node's sub-descriptor.
    pub(super) fn sub(&self) -> &'a Arc<GroundShape> {
        self.at.sub
    }
    pub(super) fn to_ref(self) -> FrozenRef {
        FrozenRef {
            shape: self.shape.clone(),
            origin: self.origin,
            node: self.node,
            sub: self.at.sub.clone(),
            base: self.at.base,
            minus: self.minus.map(Arc::from),
        }
    }
    pub(super) fn content(&self) -> Content {
        let at = self.at;
        let kids = || (0..at.arity()).map(|i| self.id(at.child(i)));
        let flat = match at.head() {
            Head::App(name) => FlatTy::App(name.clone(), kids().collect()),
            Head::Fun => FlatTy::Fun(self.id(at.child(0)), self.id(at.child(1))),
            Head::Record(names) => FlatTy::Record(
                names
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| !self.left_out(*i))
                    .map(|(i, name)| (name.clone(), self.id(at.child(i))))
                    .collect::<BTreeMap<_, _>>(),
                None,
            ),
            Head::Tuple => FlatTy::Tuple(kids().collect()),
            Head::Unit => FlatTy::Unit,
        };
        Content::Structure(flat)
    }
}

/// The flat descriptor of before #350 C2: one node per expanded node, in
/// postorder, with stored parents and sub-tree sizes. Kept as the oracle
/// the DAG descriptor is tested against at every offset.
#[cfg(test)]
pub(crate) mod flat {
    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    pub(crate) enum GroundNode {
        App(Name, Vec<usize>),
        Fun(usize, usize),
        Record(Vec<(Name, usize)>),
        Tuple(Vec<usize>),
        Unit,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub(crate) struct FlatShape {
        pub(crate) nodes: Vec<GroundNode>,
        pub(crate) parents: Vec<Option<usize>>,
        pub(crate) sizes: Vec<usize>,
    }

    impl FlatShape {
        /// The old `GroundShape::constructor`, from an owned type.
        pub(crate) fn from_ty(ty: &Ty) -> Option<Self> {
            let mut s = FlatShape {
                nodes: Vec::new(),
                parents: Vec::new(),
                sizes: Vec::new(),
            };
            s.add(ty)?;
            Some(s)
        }
        fn add(&mut self, ty: &Ty) -> Option<usize> {
            let node = match ty {
                Ty::Var(_) | Ty::Error | Ty::Record(_, Some(_)) => return None,
                Ty::App(name, args) => GroundNode::App(
                    name.clone(),
                    args.iter()
                        .map(|t| self.add(t))
                        .collect::<Option<Vec<_>>>()?,
                ),
                Ty::Fun(a, b) => GroundNode::Fun(self.add(a)?, self.add(b)?),
                Ty::Record(fields, None) => {
                    let mut seen = HashSet::new();
                    let mut result = Vec::new();
                    for (name, ty) in fields {
                        if !seen.insert(name) {
                            return None;
                        }
                        result.push((name.clone(), self.add(ty)?));
                    }
                    GroundNode::Record(result)
                }
                Ty::Tuple(xs) => {
                    GroundNode::Tuple(xs.iter().map(|t| self.add(t)).collect::<Option<Vec<_>>>()?)
                }
                Ty::Unit => GroundNode::Unit,
            };
            let id = self.nodes.len();
            let mut size = 1;
            let kids: Vec<usize> = match &node {
                GroundNode::App(_, xs) | GroundNode::Tuple(xs) => xs.clone(),
                GroundNode::Fun(a, b) => vec![*a, *b],
                GroundNode::Record(fs) => fs.iter().map(|(_, x)| *x).collect(),
                GroundNode::Unit => vec![],
            };
            for x in kids {
                self.parents[x] = Some(id);
                size += self.sizes[x];
            }
            self.nodes.push(node);
            self.parents.push(None);
            self.sizes.push(size);
            Some(id)
        }

        /// The old `GroundShape::same_subtree`: the two runs compared
        /// pairwise, each child at the same offset from its run's start.
        pub(crate) fn same_subtree(&self, a: usize, other: &FlatShape, b: usize) -> bool {
            let size = self.sizes[a];
            if size != other.sizes[b] {
                return false;
            }
            let (a0, b0) = (a + 1 - size, b + 1 - size);
            let child = |x: usize, y: usize| x - a0 == y - b0;
            (0..size).all(|j| match (&self.nodes[a0 + j], &other.nodes[b0 + j]) {
                (GroundNode::App(n, xs), GroundNode::App(m, ys)) => {
                    n == m && xs.len() == ys.len() && xs.iter().zip(ys).all(|(&x, &y)| child(x, y))
                }
                (GroundNode::Fun(x1, x2), GroundNode::Fun(y1, y2)) => {
                    child(*x1, *y1) && child(*x2, *y2)
                }
                (GroundNode::Record(xs), GroundNode::Record(ys)) => {
                    xs.len() == ys.len()
                        && xs
                            .iter()
                            .zip(ys)
                            .all(|((n, x), (m, y))| n == m && child(*x, *y))
                }
                (GroundNode::Tuple(xs), GroundNode::Tuple(ys)) => {
                    xs.len() == ys.len() && xs.iter().zip(ys).all(|(&x, &y)| child(x, y))
                }
                (GroundNode::Unit, GroundNode::Unit) => true,
                _ => false,
            })
        }

        /// The old `GroundShape::to_ty`.
        pub(crate) fn to_ty(&self, n: usize) -> Ty {
            match &self.nodes[n] {
                GroundNode::App(name, xs) => {
                    Ty::App(name.clone(), xs.iter().map(|&x| self.to_ty(x)).collect())
                }
                GroundNode::Fun(a, b) => {
                    Ty::Fun(Box::new(self.to_ty(*a)), Box::new(self.to_ty(*b)))
                }
                GroundNode::Record(fs) => {
                    let mut fields: Vec<(Name, Ty)> = fs
                        .iter()
                        .map(|(n, x)| (n.clone(), self.to_ty(*x)))
                        .collect();
                    fields.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
                    Ty::Record(fields, None)
                }
                GroundNode::Tuple(xs) => Ty::Tuple(xs.iter().map(|&x| self.to_ty(x)).collect()),
                GroundNode::Unit => Ty::Unit,
            }
        }

        /// The old `GroundShape::intern_into`.
        pub(crate) fn intern_into(
            &self,
            n: usize,
            b: &mut crate::tytable::TyTableBuilder,
        ) -> crate::tytable::TyRef {
            use crate::tytable::TyNode;
            let node = match &self.nodes[n] {
                GroundNode::App(name, xs) => TyNode::App(
                    name.clone(),
                    xs.iter().map(|&x| self.intern_into(x, b)).collect(),
                ),
                GroundNode::Fun(x, y) => {
                    let x = self.intern_into(*x, b);
                    let y = self.intern_into(*y, b);
                    TyNode::Fun(x, y)
                }
                GroundNode::Record(fs) => {
                    let mut by_name: Vec<&(Name, usize)> = fs.iter().collect();
                    by_name.sort_by(|a, b| a.0.cmp(&b.0));
                    let mut fields: Vec<(Name, crate::tytable::TyRef)> = by_name
                        .into_iter()
                        .map(|(n, x)| (n.clone(), self.intern_into(*x, b)))
                        .collect();
                    fields.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
                    TyNode::Record(fields.into_boxed_slice(), None)
                }
                GroundNode::Tuple(xs) => {
                    TyNode::Tuple(xs.iter().map(|&x| self.intern_into(x, b)).collect())
                }
                GroundNode::Unit => TyNode::Unit,
            };
            b.intern_node(node)
        }
    }

    impl GroundShape {
        /// This DAG descriptor expanded node by node (the oracle's form).
        pub(crate) fn flat_for_test(self: &Arc<Self>) -> FlatShape {
            let mut s = FlatShape {
                nodes: Vec::new(),
                parents: Vec::new(),
                sizes: Vec::new(),
            };
            for i in 0..self.len() {
                let (at, parent) = self.locate(i);
                let kids: Vec<usize> = (0..at.arity()).map(|j| at.child(j)).collect();
                let node = match at.head() {
                    Head::App(n) => GroundNode::App(n.clone(), kids),
                    Head::Fun => GroundNode::Fun(kids[0], kids[1]),
                    Head::Record(names) => {
                        GroundNode::Record(names.iter().cloned().zip(kids).collect())
                    }
                    Head::Tuple => GroundNode::Tuple(kids),
                    Head::Unit => GroundNode::Unit,
                };
                s.nodes.push(node);
                s.parents.push(parent);
                s.sizes.push(at.size());
            }
            s
        }
    }
}
