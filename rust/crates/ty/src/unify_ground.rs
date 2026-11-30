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
        match &node {
            GroundNode::App(_, xs) | GroundNode::Tuple(xs) => {
                for &x in xs {
                    self.parents[x] = Some(id)
                }
            }
            GroundNode::Fun(a, b) => {
                self.parents[*a] = Some(id);
                self.parents[*b] = Some(id)
            }
            GroundNode::Record(xs) => {
                for (_, x) in xs {
                    self.parents[*x] = Some(id)
                }
            }
            GroundNode::Unit => {}
        }
        self.nodes.push(node);
        self.parents.push(None);
        id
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
    pub(super) fn id(&self, node: usize) -> TyVarId {
        TyVarId(
            self.origin
                .0
                .checked_add(u32::try_from(node).expect("ground node limit"))
                .expect("ground ID limit"),
        )
    }
    pub(super) fn content(&self) -> Content {
        let flat = match &self.shape.nodes[self.node] {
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
