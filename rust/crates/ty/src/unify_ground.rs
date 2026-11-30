//! Private immutable ground constructor descriptors. Node indices are NOT UF
//! IDs. Instance origin is separate layout/ownership metadata on FrozenRef.
use super::{Content, FlatTy};
use crate::{Ty, TyVarId};
use base::Name;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

#[derive(Debug)]
pub(super) enum GroundNode {
    App(Name, Vec<usize>),
    Fun(usize, usize),
    Record(Vec<(Name, usize)>),
    Tuple(Vec<usize>),
    Unit,
}
#[derive(Debug)]
pub(crate) struct GroundShape {
    pub(super) nodes: Vec<GroundNode>,
    pub(super) parents: Vec<Option<usize>>,
    /// Nodes in each node's sub-tree, itself included. In postorder the
    /// sub-tree of node `n` is the nodes `n + 1 - sizes[n] ..= n`.
    pub(super) sizes: Vec<usize>,
}
impl GroundShape {
    /// Nodes in the descriptor (the ids an instance takes).
    pub(crate) fn len(&self) -> usize {
        self.nodes.len()
    }
    /// The descriptor of a ground type of any shape (#350: a maximal ground
    /// sub-tree, not only a constructor's function type), or `None` when the
    /// type holds a variable, the error type, an open row or a record with a
    /// field twice.
    pub(crate) fn constructor(ty: &Ty) -> Option<Arc<Self>> {
        let mut shape = Self {
            nodes: Vec::new(),
            parents: Vec::new(),
            sizes: Vec::new(),
        };
        shape.add(ty)?;
        Some(Arc::new(shape))
    }
    /// [`GroundShape::constructor`] of the type a declaration store holds at
    /// `v` (#350 P2c). The store shares sub-trees; the descriptor expands
    /// them, node for node in the postorder `constructor` gives the owned
    /// type, so an instance takes the same ids either way.
    pub(crate) fn from_sig(v: crate::SigView<'_>) -> Option<Arc<Self>> {
        let mut shape = Self {
            nodes: Vec::new(),
            parents: Vec::new(),
            sizes: Vec::new(),
        };
        shape.add_sig(v)?;
        Some(Arc::new(shape))
    }
    fn add_sig(&mut self, v: crate::SigView<'_>) -> Option<usize> {
        use crate::tytable::TyNode;
        base::ensure_stack(|| {
            let node = match v.node() {
                TyNode::Var(_) | TyNode::Error | TyNode::Record(_, Some(_)) => return None,
                TyNode::App(name, args) => GroundNode::App(
                    name.clone(),
                    args.iter()
                        .map(|t| self.add_sig(v.at(*t)))
                        .collect::<Option<Vec<_>>>()?,
                ),
                TyNode::Fun(a, b) => {
                    GroundNode::Fun(self.add_sig(v.at(*a))?, self.add_sig(v.at(*b))?)
                }
                TyNode::Record(fields, None) => {
                    let mut seen = HashSet::new();
                    let mut result = Vec::with_capacity(fields.len());
                    for (name, ty) in fields.iter() {
                        if !seen.insert(name) {
                            return None;
                        }
                        result.push((name.clone(), self.add_sig(v.at(*ty))?));
                    }
                    GroundNode::Record(result)
                }
                TyNode::Tuple(xs) => GroundNode::Tuple(
                    xs.iter()
                        .map(|t| self.add_sig(v.at(*t)))
                        .collect::<Option<Vec<_>>>()?,
                ),
                TyNode::Unit => GroundNode::Unit,
            };
            Some(self.push(node))
        })
    }
    fn add(&mut self, ty: &Ty) -> Option<usize> {
        base::ensure_stack(|| {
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
                    let mut result = Vec::with_capacity(fields.len());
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
            Some(self.push(node))
        })
    }
    /// Store `node` (its children already stored) and point them at it.
    fn push(&mut self, node: GroundNode) -> usize {
        let id = self.nodes.len();
        let mut size = 1;
        node.for_each_child(|x| {
            self.parents[x] = Some(id);
            size += self.sizes[x];
        });
        self.nodes.push(node);
        self.parents.push(None);
        self.sizes.push(size);
        id
    }

    /// Do node `a` of `self` and node `b` of `other` hold the same ground
    /// type, node for node (#350 1c)? Equal sub-trees have equal sizes and
    /// the same postorder layout, so this compares the two runs of nodes
    /// pairwise, with each child at the same offset from its run's start.
    /// Names compare exactly (a bare and a qualified name are not equal
    /// here) and record fields in their stored order: `false` only means
    /// the caller unifies node by node, as before.
    pub(super) fn same_subtree(&self, a: usize, other: &GroundShape, b: usize) -> bool {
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
}

impl GroundShape {
    /// The ground type at node `n` as read-back builds it (#350 1d): record
    /// fields sorted by name. Read straight from the descriptor, so a read
    /// of a frozen node stores and thaws nothing.
    pub(crate) fn to_ty(&self, n: usize) -> Ty {
        base::ensure_stack(|| match &self.nodes[n] {
            GroundNode::App(name, xs) => {
                Ty::App(name.clone(), xs.iter().map(|&x| self.to_ty(x)).collect())
            }
            GroundNode::Fun(a, b) => Ty::Fun(Box::new(self.to_ty(*a)), Box::new(self.to_ty(*b))),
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
        })
    }

    /// [`GroundShape::to_ty`] interned node by node into `b`, in the order
    /// read-back interns a node-by-node type: children first, a record's
    /// fields in name order.
    pub(crate) fn intern_into(
        &self,
        n: usize,
        b: &mut crate::tytable::TyTableBuilder,
    ) -> crate::tytable::TyRef {
        use crate::tytable::TyNode;
        base::ensure_stack(|| {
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
                    // Read in the union-find's field order (a `BTreeMap` by
                    // `Name`), then sorted by spelling, as read-back does.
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
        })
    }
}

impl GroundNode {
    fn for_each_child(&self, mut f: impl FnMut(usize)) {
        match self {
            GroundNode::App(_, xs) | GroundNode::Tuple(xs) => xs.iter().for_each(|&x| f(x)),
            GroundNode::Fun(a, b) => {
                f(*a);
                f(*b)
            }
            GroundNode::Record(xs) => xs.iter().for_each(|(_, x)| f(*x)),
            GroundNode::Unit => {}
        }
    }
}
#[derive(Clone)]
pub(super) struct FrozenRef {
    pub(super) shape: Arc<GroundShape>,
    pub(super) origin: TyVarId,
    pub(super) node: usize,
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
    pub(super) fn view(&self) -> FrozenView<'_> {
        FrozenView {
            shape: &self.shape,
            origin: self.origin,
            node: self.node,
        }
    }
}

/// A frozen node as a reader sees it: borrowed from a stored
/// [`FrozenRef`] or from the frozen range a virtual ID belongs to (#350 1d).
#[derive(Clone, Copy)]
pub(super) struct FrozenView<'a> {
    pub(super) shape: &'a Arc<GroundShape>,
    pub(super) origin: TyVarId,
    pub(super) node: usize,
}
impl<'a> FrozenView<'a> {
    pub(super) fn id(&self, node: usize) -> TyVarId {
        TyVarId(
            self.origin
                .0
                .checked_add(u32::try_from(node).expect("ground node limit"))
                .expect("ground ID limit"),
        )
    }
    /// Same ground sub-tree as `other`'s node (#350 1c).
    pub(super) fn same_subtree(&self, other: &FrozenView<'_>) -> bool {
        (Arc::ptr_eq(self.shape, other.shape) && self.node == other.node)
            || self.shape.same_subtree(self.node, other.shape, other.node)
    }
    pub(super) fn ground(&self) -> &'a GroundNode {
        &self.shape.nodes[self.node]
    }
    #[cfg(test)]
    pub(super) fn to_ref(self) -> FrozenRef {
        FrozenRef {
            shape: self.shape.clone(),
            origin: self.origin,
            node: self.node,
        }
    }
    pub(super) fn content(&self) -> Content {
        let flat = match self.ground() {
            GroundNode::App(name, args) => {
                FlatTy::App(name.clone(), args.iter().map(|&n| self.id(n)).collect())
            }
            GroundNode::Fun(a, b) => FlatTy::Fun(self.id(*a), self.id(*b)),
            GroundNode::Record(fields) => FlatTy::Record(
                fields
                    .iter()
                    .map(|(name, node)| (name.clone(), self.id(*node)))
                    .collect::<BTreeMap<_, _>>(),
                None,
            ),
            GroundNode::Tuple(xs) => FlatTy::Tuple(xs.iter().map(|&n| self.id(n)).collect()),
            GroundNode::Unit => FlatTy::Unit,
        };
        Content::Structure(flat)
    }
}
