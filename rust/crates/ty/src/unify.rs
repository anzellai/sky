//! The arena union-find — the L3 centrepiece (doc 06 §"The arena union-find").
//!
//! Derivative work adapted from elm/compiler's `Type.UnionFind`, `Type.Type`,
//! and `Type.Occurs` (Copyright © 2012–present Evan Czaplicki, BSD-3-Clause).
//! See NOTICE.md at the repo root for the full attribution and licence text.
//!
//! Type-variable identity stops being a pointer (`UF.Point`, `UnionFind.hs:61`)
//! and becomes a dense integer index [`TyVarId`] into a `Vec` local to one
//! inference run (never a global — L1). `find` is path-compressed; `union` is by
//! rank; the occurs-check is a `HashSet<TyVarId>` of representatives.
//!
//! `Content` mirrors `Type.hs:51` **minus** the dead `_rank/_mark/_copy`
//! elm/compiler let-generalisation-pool machinery (doc 06 §"What we delete").
//! Rigid + Alias content are folded away here: aliases are expanded eagerly in
//! [`crate::sig`], and rigid annotation vars are instantiated flexibly (leniency
//! that only ever *accepts more* — safe under the accept-parity gate).

use crate::TyVarId;
use base::Name;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, OnceLock,
};

#[path = "unify_ground.rs"]
mod ground;
pub(crate) use ground::{
    current_shape_cache, GroundShape, InternedShapes, ShapeCache, MAX_GROUND_NODES,
};
#[cfg(test)]
pub(crate) use ground::{flat, SHAPE_NODES_PROBE};
pub use ground::{ground_shape_scope, GroundShapeScope};
use ground::{FrozenRef, FrozenView, Head};

/// The bounds a type variable can carry: Elm's four built-in super-vars
/// (`Type.hs:62`) plus `Encodable` (v0.27.0, B-1). NOT typeclasses (doc 03
/// §5): a fixed set, decided structurally.
///
/// A set of flags, closed upwards by [`SuperType::closure`]: a number is
/// comparable, and a comparable is encodable (every comparable shape is data
/// `Codec.auto` round-trips). `Number` and `Appendable` together are
/// unsatisfiable (no type is both).
///
/// **Qualified bounds (v0.27.0, C-11).** A bound survives generalisation by
/// its NAME: a scheme variable read back from a bounded variable is spelt
/// `<label><id>` (`comparable12`), and instantiation maps any variable whose
/// name starts with a label back to a bounded variable
/// ([`SuperType::from_var_name`]). So does a variable the user writes:
/// `largest : List comparable -> Maybe comparable`, as in Elm.
#[derive(Copy, Clone, PartialEq, Eq, Debug, Hash, Default)]
pub struct SuperType(u8);

#[allow(non_upper_case_globals)]
impl SuperType {
    /// `Int` or `Float`.
    pub const Number: SuperType = SuperType(1);
    /// Can be ordered (`<`, `compare`, `List.sort`, `Set`, …).
    pub const Comparable: SuperType = SuperType(2);
    /// `String` or `List a` (`++`).
    pub const Appendable: SuperType = SuperType(4);
    /// Comparable and appendable: `String` or `List comparable`.
    pub const CompAppend: SuperType = SuperType(2 | 4);
    /// Round-trips through `Codec.auto` (B-1): no function, `Secret`, key,
    /// crypto state or runtime handle anywhere inside.
    pub const Encodable: SuperType = SuperType(8);
    /// A Go value (`go@…`) or still undetermined: the type a Go FFI binding's
    /// non-empty interface parameter (`goi@…`) takes. A Sky value never
    /// implements a Go interface (`[E2013]`, v0.27.0).
    pub const GoValue: SuperType = SuperType(16);
    /// An integer LITERAL on the check path (v0.29.2). It is an `Int`,
    /// except that it may stand for a RIGID annotation variable that carries
    /// the `number` bound: `isPositive : number -> Bool; isPositive x = x > 0`
    /// (Elm's rule: a literal is a `number`). Anything else it meets turns it
    /// into `Int` first ([`UnionFind::default_int_literal`]), so every other
    /// program types exactly as when a literal was a concrete `Int` (`1 + 2.5`
    /// is still refused; a `Float` slot still needs `1.0`). One that nothing
    /// resolves reads back as `Int`.
    pub const IntLit: SuperType = SuperType(32);
    /// A `number` variable of a def's OWN annotation, on the LOWERING path
    /// only (v0.29.2). The lowering view infers a body without its
    /// annotation, so in `double : number -> number; double x = x * 2` the
    /// literal pinned `x` to `Int` and `double 2.5` truncated to `4`. When an
    /// annotation names a `number` variable, the body is inferred against it
    /// with this variable: it absorbs an `Int` (in a checked program only an
    /// integer literal can meet it, the checker refuses anything else), binds
    /// like a plain variable to any other type, and reads back as the type
    /// variable `number`, so the arithmetic lowers to the generic `rt.Mul`.
    pub const NumVar: SuperType = SuperType(64);

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
    pub fn has(self, o: SuperType) -> bool {
        self.0 & o.0 == o.0 && !o.is_empty()
    }
    pub fn union(self, o: SuperType) -> SuperType {
        SuperType(self.0 | o.0)
    }
    pub fn intersect(self, o: SuperType) -> SuperType {
        SuperType(self.0 & o.0)
    }
    pub fn minus(self, o: SuperType) -> SuperType {
        SuperType(self.0 & !o.0)
    }
    /// Close the set upwards: `IntLit ⇒ Number ⇒ Comparable ⇒ Encodable`.
    pub fn closure(self) -> SuperType {
        let mut b = self.0;
        if b & 32 != 0 {
            b |= 1;
        }
        if b & 1 != 0 {
            b |= 2;
        }
        if b & 2 != 0 {
            b |= 8;
        }
        SuperType(b)
    }
    /// Some type satisfies every bound in the set.
    pub fn is_satisfiable(self) -> bool {
        let orders = SuperType(1 | 2 | 4);
        !(self.has(SuperType::Number) && self.has(SuperType::Appendable))
            && !(self.has(SuperType::GoValue) && !self.intersect(orders).is_empty())
    }
    /// What the ELEMENTS of a container must satisfy for the container to
    /// satisfy `self` (a list is comparable when its elements are).
    pub fn for_elements(self) -> SuperType {
        self.closure()
            .intersect(SuperType::Comparable.union(SuperType::Encodable))
    }
    /// The variable-name prefix that spells this (closed) set.
    pub fn label(self) -> &'static str {
        let b = self.closure();
        if b.has(SuperType::GoValue) {
            "govalue"
        } else if b.has(SuperType::Number) {
            "number"
        } else if b.has(SuperType::CompAppend) {
            "compappend"
        } else if b.has(SuperType::Comparable) {
            "comparable"
        } else if b.has(SuperType::Appendable) && b.has(SuperType::Encodable) {
            "encappend"
        } else if b.has(SuperType::Appendable) {
            "appendable"
        } else {
            "encodable"
        }
    }
    /// The bound a variable NAME carries (Elm's rule: a prefix). `None` for
    /// an ordinary variable.
    pub fn from_var_name(name: &str) -> Option<SuperType> {
        const PREFIXES: [(&str, SuperType); 7] = [
            ("govalue", SuperType::GoValue),
            ("compappend", SuperType::CompAppend),
            ("comparable", SuperType::Comparable),
            ("appendable", SuperType::Appendable),
            ("encappend", SuperType(4 | 8)),
            ("encodable", SuperType::Encodable),
            ("number", SuperType::Number),
        ];
        PREFIXES
            .iter()
            .find(|(p, _)| name.starts_with(p))
            .map(|(_, b)| b.closure())
    }
    /// Is `name` a variable the unifier minted for a bounded variable
    /// (`comparable12`: a label followed by digits only)? Such a name is an
    /// inference artefact, like `t12`, and is shown as plain `comparable`.
    pub fn minted_label(name: &str) -> Option<&'static str> {
        [
            "govalue",
            "compappend",
            "comparable",
            "appendable",
            "encappend",
            "encodable",
            "number",
        ]
        .into_iter()
        .find(|p| {
            name.strip_prefix(p)
                .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
        })
    }
}

/// The descriptor a union-find root carries.
#[derive(Clone, Debug)]
pub enum Content {
    /// An unbound inference variable (`FlexVar`).
    Flex,
    /// A super-constrained flex var (`Number`/`Comparable`/…).
    FlexSuper(SuperType),
    /// A skolem — a rigid annotation quantifier (`Rigid(name)`). Introduced by
    /// the annotation gate ([`crate::infer::Infer::infer_def_against`]) when it
    /// skolemizes a declared scheme's quantifiers: a rigid BINDS a flex (so the
    /// body may stay polymorphic through it) but CLASHES with a concrete
    /// Structure or a different rigid (so a body that pins the quantifier to a
    /// concrete type is rejected — audit #5/#6).
    Rigid(Name),
    /// A resolved concrete shape.
    Structure(FlatTy),
    /// L7 recovery sentinel — unifies with anything, suppresses cascades.
    Error,
}

/// `Type.hs:71` FlatType, over [`TyVarId`] instead of `Variable`.
#[derive(Clone, Debug)]
pub enum FlatTy {
    /// Nominal application `Name a b …` (home folded into the name for
    /// accept-parity — see the report's honesty note).
    App(Name, Vec<TyVarId>),
    Fun(TyVarId, TyVarId),
    /// Row-polymorphic record: sorted fields + optional extension var.
    /// `ext = None` ⇒ closed; `ext = Some(v)` ⇒ open under row var `v`.
    Record(BTreeMap<Name, TyVarId>, Option<TyVarId>),
    Tuple(Vec<TyVarId>),
    Unit,
}

#[derive(Clone, Debug)]
enum Slot {
    Frozen {
        frozen: FrozenRef,
        rank: u32,
    },
    /// `hi` is the class's occurs bound (#350 C3b, see
    /// [`UnionFind::occurs`]): the level of a variable root, and for a
    /// structure a bound no less than the bound of any class it points to.
    /// [`UnionFind::write_slot`] sets it; a caller passes 0.
    Root {
        content: Content,
        rank: u32,
        hi: u32,
    },
    Link(TyVarId),
}

/// The children of a [`RootPayload::Settled`] content that may be above its
/// bound (#350 C11).
type Extra = [Option<TyVarId>; 2];

/// Private movement only; never returned by public content().
enum RootPayload {
    Ordinary(Content),
    /// A structure moved out of a settled root (#350 C11): every child's
    /// bound is at most the `u32`, the bound of the root it left, but for
    /// the listed children (a field an accessor added, its new row).
    Settled(Content, u32, Extra),
    Frozen(FrozenRef),
}

/// Local, one-use continuation capability. Never stored in UF, cloned,
/// returned, or passed through parameter unification/callbacks.
struct OwnedApplicationResult {
    result: TyVarId,
}

/// The logical ids frozen instances may take: all but the last 2^28. A
/// frozen instance takes its ids without storing them (#350 1d), so a large
/// ground type used many times can reach the end of the id space with
/// little memory. It is refused there (a diagnostic, [`ground_fits`]), and
/// the ids past this point stay for ordinary variables, each of which is a
/// stored slot: 2^28 of them is more memory than a build has, so the
/// ordinary id assert ([`Slots::push`]) is never reached.
const GROUND_ID_LIMIT: usize = u32::MAX as usize - (1 << 28);

/// May an instance of `nodes` nodes take the ids from `start`? Not when it
/// is empty, larger than [`MAX_GROUND_NODES`] or would pass
/// [`GROUND_ID_LIMIT`].
fn ground_fits(start: usize, nodes: usize) -> bool {
    nodes > 0
        && nodes <= MAX_GROUND_NODES
        && start
            .checked_add(nodes)
            .is_some_and(|end| end <= GROUND_ID_LIMIT)
}

/// One interval of logical IDs with no stored slot of their own.
///
/// `frozen: None`: intentionally unreachable IDs. No live UF edge,
/// obligation or recorded expression refers to an ID inside this interval.
///
/// `frozen: Some(shape)`: the interior nodes of ONE ground instance (#350,
/// cause 1, phase 1d): a frozen range. The instance's nodes `0..len` take the
/// logical IDs `start..=end`; node `i` is ID `start + i`. Only its root (the
/// last node, ID `end`) is stored. The interior IDs `start..end` are virtual:
/// each reads as the frozen node it stands for ([`Slots::view`]) and is
/// stored only when something writes it ([`Slots::get_mut`] thaws it into
/// [`Thawed`]). So a use of a ground type costs one slot, not one per node,
/// and the logical IDs (so every later ID and `t<id>` name) are unchanged.
#[derive(Clone, Debug)]
struct SkippedIds {
    start: usize,
    end: usize,
    /// Logical IDs with no dense slot before `start` (both kinds).
    before: usize,
    frozen: Option<Arc<GroundShape>>,
}

/// A vector in chunks of [`CHUNK`] shared copy-on-write (#350). A snapshot of
/// the union-find ([`UnionFind`]'s `Clone`) copies the chunk pointers, not
/// the elements, and the first write to a chunk a snapshot still shares
/// copies that one chunk. A store that is cloned and rolled back many times
/// (a trial unification) so costs the chunks it writes, not its size. Every
/// chunk but the last holds exactly [`CHUNK`] elements, so an index splits
/// into a chunk and an offset with a shift and a mask.
#[derive(Clone, Debug)]
struct CowVec<T> {
    chunks: Vec<Arc<Vec<T>>>,
    len: usize,
}

impl<T> Default for CowVec<T> {
    fn default() -> Self {
        CowVec {
            chunks: Vec::new(),
            len: 0,
        }
    }
}

/// Logical IDs per block of [`Slots::gap_index`]: 256.
const GAP_BLOCK_BITS: u32 = 8;
const GAP_BLOCK: usize = 1 << GAP_BLOCK_BITS;

const CHUNK_BITS: u32 = 14;
/// Elements per chunk: 16Ki.
const CHUNK: usize = 1 << CHUNK_BITS;

impl<T: Clone> CowVec<T> {
    fn len(&self) -> usize {
        self.len
    }

    /// The chunk to write `chunk` into, copied first if a snapshot shares it.
    /// Returns the elements copied (0 or the chunk's length).
    fn writable(&mut self, chunk: usize) -> (&mut Vec<T>, u64) {
        let arc = &mut self.chunks[chunk];
        let copied = if Arc::get_mut(arc).is_none() {
            arc.len() as u64
        } else {
            0
        };
        (Arc::make_mut(arc), copied)
    }

    /// Append one element. Returns the elements copied.
    fn push(&mut self, value: T) -> u64 {
        // A full (or no) last chunk starts a new one. A chunk grows like a
        // `Vec`, so a small store holds no more than it uses.
        if self.len & (CHUNK - 1) == 0 {
            self.chunks.push(Arc::new(Vec::new()));
        }
        let last = self.chunks.len() - 1;
        let (chunk, copied) = self.writable(last);
        chunk.push(value);
        self.len += 1;
        copied
    }

    #[inline]
    fn get(&self, index: usize) -> &T {
        assert!(index < self.len, "type-variable slot out of range");
        &self.chunks[index >> CHUNK_BITS][index & (CHUNK - 1)]
    }

    fn get_mut(&mut self, index: usize) -> (&mut T, u64) {
        assert!(index < self.len, "type-variable slot out of range");
        let (chunk, copied) = self.writable(index >> CHUNK_BITS);
        (&mut chunk[index & (CHUNK - 1)], copied)
    }

    fn first(&self) -> Option<&T> {
        (self.len > 0).then(|| self.get(0))
    }

    fn last(&self) -> Option<&T> {
        (self.len > 0).then(|| self.get(self.len - 1))
    }

    /// `slice::partition_point` over the whole vector: the elements are
    /// partitioned by `pred` (every `true` before every `false`). The
    /// reference [`Slots::gap`]'s block index is checked against (tests).
    #[cfg(test)]
    fn partition_point(&self, pred: impl Fn(&T) -> bool) -> usize {
        let chunk = self.chunks.partition_point(|c| c.last().is_some_and(&pred));
        if chunk == self.chunks.len() {
            return self.len;
        }
        (chunk << CHUNK_BITS) + self.chunks[chunk].partition_point(&pred)
    }
}

/// The virtual IDs of frozen ranges that have been written (#350 1d): each
/// holds its own slot from its first write on. The ID-to-slot map is
/// sharded by the ID's chunk and shared copy-on-write like the slots, so a
/// snapshot copies only the shards it writes.
#[derive(Clone, Debug, Default)]
struct Thawed {
    shards: Vec<Option<Arc<rustc_hash::FxHashMap<u32, u32>>>>,
    slots: CowVec<Slot>,
}

impl Thawed {
    fn index(&self, id: usize) -> Option<usize> {
        let shard = self.shards.get(id >> CHUNK_BITS)?.as_ref()?;
        shard.get(&(id as u32)).map(|&t| t as usize)
    }

    /// Store `slot` for the virtual `id`. Returns its index and the elements
    /// copied from shared chunks.
    fn insert(&mut self, id: usize, slot: Slot) -> (usize, u64) {
        let index = self.slots.len();
        let mut copied = self.slots.push(slot);
        let shard = id >> CHUNK_BITS;
        if self.shards.len() <= shard {
            self.shards.resize(shard + 1, None);
        }
        let map = self.shards[shard].get_or_insert_with(Default::default);
        if Arc::get_mut(map).is_none() {
            copied += map.len() as u64;
        }
        Arc::make_mut(map).insert(id as u32, u32::try_from(index).expect("UF slot limit"));
        (index, copied)
    }
}

/// Where a logical ID's slot lives.
enum Loc<'a> {
    Dense(usize),
    Thawed(usize),
    /// A virtual ID of a frozen range not written yet: node `node` of the
    /// range's instance.
    Virtual(&'a SkippedIds, usize),
}

/// A slot as a `&self` reader sees it (#350 1d). A virtual ID of a frozen
/// range has no stored slot: it reads as the frozen node it stands for, rank
/// 0 (an unwritten ID was never a union root).
#[derive(Clone, Copy)]
enum SlotView<'a> {
    Root(&'a Content, u32),
    Link(TyVarId),
    Frozen(FrozenView<'a>, u32),
}

impl<'a> SlotView<'a> {
    fn of(slot: &'a Slot) -> Self {
        match slot {
            Slot::Root { content, rank, .. } => SlotView::Root(content, *rank),
            Slot::Link(p) => SlotView::Link(*p),
            Slot::Frozen { frozen, rank } => SlotView::Frozen(frozen.view(), *rank),
        }
    }
}

/// Where the occurs check marks a root as visited.
#[derive(Clone, Copy)]
enum MarkAt {
    Dense(usize),
    Thawed(usize),
}

/// Logical IDs retain the original allocation sequence; only live slots occupy
/// storage. Indexing always translates a logical ID, never silently treating a
/// reserved hole as a different live variable. Most inference runs have no holes.
#[derive(Default, Debug)]
struct Slots {
    dense: CowVec<Slot>,
    skipped: CowVec<SkippedIds>,
    thawed: Thawed,
    logical_len: usize,
    skipped_len: usize,
    /// For each block of [`GAP_BLOCK`] logical IDs, the index in `skipped`
    /// of the first gap that ends after the block's first ID. [`Self::gap`]
    /// starts there and steps over the few gaps that end inside the block,
    /// so it costs O(1), not a binary search over every gap of the run
    /// (#350: a 12 000-field codec reads the 12 000 fields of its record at
    /// each of its 12 000 steps, a gap lookup or more per field, over tens
    /// of thousands of gaps). Shared copy-on-write like the slots.
    gap_index: CowVec<u32>,
    /// Slots this store has deep-copied, its snapshot history included
    /// (tests only; the process-wide figure is `UF_COPIED_SLOTS`).
    #[cfg(test)]
    copied: u64,
}

/// A snapshot shares every chunk (no slot is copied here, see [`CowVec`]).
impl Clone for Slots {
    fn clone(&self) -> Self {
        crate::counters::UF_CLONES.bump();
        Slots {
            dense: self.dense.clone(),
            skipped: self.skipped.clone(),
            thawed: self.thawed.clone(),
            logical_len: self.logical_len,
            skipped_len: self.skipped_len,
            gap_index: self.gap_index.clone(),
            #[cfg(test)]
            copied: self.copied,
        }
    }
}

impl Slots {
    fn len(&self) -> usize {
        self.logical_len
    }
    /// Slots held: dense ones and thawed virtual ones.
    fn stored_len(&self) -> usize {
        self.dense.len() + self.thawed.slots.len()
    }

    fn note_copied(&mut self, copied: u64) {
        if copied > 0 {
            crate::counters::UF_COPIED_SLOTS.add(copied);
        }
        #[cfg(test)]
        {
            self.copied += copied;
        }
    }

    /// The logical IDs grow to `new_len`: each block that starts in the new
    /// IDs gets `first_gap`, the index of the first gap that ends after it
    /// ([`Self::gap_index`]).
    fn grow_gap_index(&mut self, new_len: usize, first_gap: usize) {
        let blocks = |n: usize| n.div_ceil(GAP_BLOCK);
        for _ in blocks(self.logical_len)..blocks(new_len) {
            let _ = self.gap_index.push(first_gap as u32);
        }
    }

    fn push(&mut self, slot: Slot) {
        assert!(
            self.logical_len <= u32::MAX as usize,
            "type-variable ID limit exceeded"
        );
        let next = self
            .logical_len
            .checked_add(1)
            .expect("type-variable ID limit exceeded");
        crate::counters::UF_STORED_SLOTS.bump();
        let copied = self.dense.push(slot);
        self.note_copied(copied);
        crate::counters::UF_PEAK_SLOTS.note(self.stored_len() as u64);
        // A dense ID: the first gap to end after it is the next one pushed.
        self.grow_gap_index(next, self.skipped.len());
        self.logical_len = next;
    }

    /// One ground instance of `shape`: its interior nodes become a frozen
    /// range of virtual IDs and its root (the last node, postorder) the one
    /// stored slot. Returns the root's ID, or `None` (nothing allocated) when
    /// the instance does not fit ([`ground_fits`]): the caller reports a
    /// diagnostic.
    fn push_frozen(&mut self, shape: Arc<GroundShape>) -> Option<TyVarId> {
        let nodes = shape.len();
        let start = self.logical_len;
        if !ground_fits(start, nodes) {
            return None;
        }
        let end = start + nodes;
        let origin = TyVarId(start as u32);
        let interior = nodes - 1;
        if interior > 0 {
            self.grow_gap_index(start + interior, self.skipped.len());
            let copied = self.skipped.push(SkippedIds {
                start,
                end: start + interior,
                before: self.skipped_len,
                frozen: Some(shape.clone()),
            });
            let _ = copied;
            self.skipped_len += interior;
            self.logical_len += interior;
        }
        debug_assert_eq!(interior, shape.len() - 1, "the last node is the root");
        self.push(Slot::Frozen {
            frozen: FrozenRef::root(shape, origin),
            rank: 0,
        });
        Some(TyVarId((end - 1) as u32))
    }

    fn reserve_unreachable_ids(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        let end = self
            .logical_len
            .checked_add(count)
            .expect("type-variable ID limit exceeded");
        assert!(
            (end as u64) <= u32::MAX as u64 + 1,
            "type-variable ID limit exceeded"
        );
        let extend = self
            .skipped
            .last()
            .is_some_and(|last| last.end == self.logical_len && last.frozen.is_none());
        if extend {
            let at = self.skipped.len() - 1;
            self.grow_gap_index(end, at);
            self.skipped.get_mut(at).0.end = end;
        } else {
            self.grow_gap_index(end, self.skipped.len());
            self.skipped.push(SkippedIds {
                start: self.logical_len,
                end,
                before: self.skipped_len,
                frozen: None,
            });
        }
        self.skipped_len += count;
        self.logical_len = end;
    }

    /// The gap holding `id`, or the number of non-dense IDs before `id`.
    #[inline]
    fn gap(&self, id: usize) -> Result<&SkippedIds, usize> {
        let Some(first) = self.skipped.first() else {
            return Err(0);
        };
        if id < first.start {
            return Err(0);
        }
        let last = self.skipped.last().unwrap();
        if id >= last.end {
            return Err(self.skipped_len);
        }
        // `id < last.end <= logical_len`, so its block has an entry. The
        // first gap to end after `id` is at or after the block's entry and
        // at or before the next block's (the first to end after a later ID).
        let mut after = *self.gap_index.get(id >> GAP_BLOCK_BITS) as usize;
        while self.skipped.get(after).end <= id {
            after += 1;
        }
        let gap = self.skipped.get(after);
        if id < gap.start {
            Err(gap.before)
        } else {
            Ok(gap)
        }
    }

    fn is_live_id(&self, id: TyVarId) -> bool {
        let id = id.0 as usize;
        id < self.logical_len && !matches!(self.gap(id), Ok(gap) if gap.frozen.is_none())
    }

    #[inline]
    fn locate(&self, id: usize) -> Loc<'_> {
        assert!(id < self.logical_len, "type-variable ID out of range");
        match self.gap(id) {
            Err(before) => Loc::Dense(id - before),
            Ok(gap) => {
                assert!(
                    gap.frozen.is_some(),
                    "reserved unreachable type-variable ID was accessed"
                );
                match self.thawed.index(id) {
                    Some(t) => Loc::Thawed(t),
                    None => Loc::Virtual(gap, id - gap.start),
                }
            }
        }
    }

    #[inline]
    fn view(&self, id: usize) -> SlotView<'_> {
        match self.locate(id) {
            Loc::Dense(d) => SlotView::of(self.dense.get(d)),
            Loc::Thawed(t) => SlotView::of(self.thawed.slots.get(t)),
            Loc::Virtual(gap, node) => SlotView::Frozen(
                FrozenView::new(
                    gap.frozen.as_ref().unwrap(),
                    TyVarId(gap.start as u32),
                    node,
                ),
                0,
            ),
        }
    }

    /// The occurs bound of the root `id` (#350 C3b, see
    /// [`UnionFind::occurs`]). A frozen node holds no variable while the
    /// store is clean, so its bound is 0; an unwritten virtual ID is frozen.
    fn hi_at(&self, id: usize) -> u32 {
        let slot = match self.locate(id) {
            Loc::Dense(d) => self.dense.get(d),
            Loc::Thawed(t) => self.thawed.slots.get(t),
            Loc::Virtual(..) => return 0,
        };
        match slot {
            Slot::Root { hi, .. } => *hi,
            Slot::Frozen { .. } => 0,
            Slot::Link(_) => u32::MAX,
        }
    }

    /// The occurs bound of the class of `id` ([`Self::hi_at`] of its root),
    /// or `None` when `id` is not a live ID. One gap lookup per ID on the
    /// way to the root: the same answer as [`Self::is_live_id`], then
    /// following the links, then [`Self::hi_at`], which look `id` up three
    /// times (#350: a record's bound reads each of its fields).
    fn class_hi(&self, mut id: usize) -> Option<u32> {
        loop {
            if id >= self.logical_len {
                return None;
            }
            let slot = match self.gap(id) {
                Err(before) => self.dense.get(id - before),
                Ok(gap) => {
                    gap.frozen.as_ref()?;
                    match self.thawed.index(id) {
                        Some(t) => self.thawed.slots.get(t),
                        // An unwritten virtual ID is a frozen root.
                        None => return Some(0),
                    }
                }
            };
            match slot {
                Slot::Link(p) => id = p.0 as usize,
                Slot::Root { hi, .. } => return Some(*hi),
                Slot::Frozen { .. } => return Some(0),
            }
        }
    }

    /// Set the occurs bound of the root `id`. A frozen root keeps 0.
    fn set_hi(&mut self, id: usize, value: u32) {
        if matches!(self.locate(id), Loc::Virtual(..)) {
            return;
        }
        if let Slot::Root { hi, .. } = self.get_mut(id) {
            *hi = value;
        }
    }

    /// The slot of `id`, to write. A virtual ID is thawed first: it gets its
    /// own slot, the frozen node it stood for.
    fn get_mut(&mut self, id: usize) -> &mut Slot {
        let thaw = match self.locate(id) {
            Loc::Dense(d) => {
                let (slot, copied) = self.dense.get_mut(d);
                if copied > 0 {
                    crate::counters::UF_COPIED_SLOTS.add(copied);
                }
                #[cfg(test)]
                {
                    self.copied += copied;
                }
                return slot;
            }
            Loc::Thawed(t) => Err(t),
            Loc::Virtual(gap, node) => Ok(Slot::Frozen {
                frozen: FrozenRef::new(
                    gap.frozen.clone().unwrap(),
                    TyVarId(gap.start as u32),
                    node,
                ),
                rank: 0,
            }),
        };
        let t = match thaw {
            Err(t) => t,
            Ok(slot) => {
                crate::counters::UF_STORED_SLOTS.bump();
                crate::counters::UF_THAWED_SLOTS.bump();
                let (t, copied) = self.thawed.insert(id, slot);
                self.note_copied(copied);
                crate::counters::UF_PEAK_SLOTS.note(self.stored_len() as u64);
                t
            }
        };
        let (slot, copied) = self.thawed.slots.get_mut(t);
        if copied > 0 {
            crate::counters::UF_COPIED_SLOTS.add(copied);
        }
        #[cfg(test)]
        {
            self.copied += copied;
        }
        slot
    }

    /// The slot of `id` as an owned value: a virtual ID reads as the frozen
    /// node it stands for (tests only).
    #[cfg(test)]
    fn slot_for_test(&self, id: usize) -> Slot {
        match self.view(id) {
            SlotView::Root(content, rank) => Slot::Root {
                content: content.clone(),
                rank,
                hi: self.hi_at(id),
            },
            SlotView::Link(p) => Slot::Link(p),
            SlotView::Frozen(frozen, rank) => Slot::Frozen {
                frozen: frozen.to_ref(),
                rank,
            },
        }
    }

    /// The frozen node an interior ID of a frozen range was born as, written
    /// or not (#350 1c).
    fn frozen_home(&self, id: TyVarId) -> Option<FrozenView<'_>> {
        let id = id.0 as usize;
        if id >= self.logical_len {
            return None;
        }
        let gap = self.gap(id).ok()?;
        Some(FrozenView::new(
            gap.frozen.as_ref()?,
            TyVarId(gap.start as u32),
            id - gap.start,
        ))
    }

    /// Where the occurs check marks `id` (a root) visited; `None` for an
    /// unwritten virtual ID, a frozen node with no children to walk.
    fn mark_at(&self, id: usize) -> Option<MarkAt> {
        match self.locate(id) {
            Loc::Dense(d) => Some(MarkAt::Dense(d)),
            Loc::Thawed(t) => Some(MarkAt::Thawed(t)),
            Loc::Virtual(..) => None,
        }
    }
}

/// A unification mismatch — a value, never an exception (L7). Read back into a
/// diagnostic by the caller.
#[derive(Clone, Debug)]
pub struct Mismatch {
    pub message: String,
}

impl Mismatch {
    fn new(msg: impl Into<String>) -> Self {
        Mismatch {
            message: msg.into(),
        }
    }
}

/// Metadata-only capability state. A whole-UF snapshot is itself a latent
/// Record export: permanently disable authority in BOTH graph copies before
/// Clone returns. Never reactivate this flag on rollback or clear.
#[derive(Default)]
struct AccessorRowGrants {
    rows: HashSet<TyVarId>,
    snapshotted: OnceLock<Arc<AtomicBool>>,
}
impl Clone for AccessorRowGrants {
    fn clone(&self) -> Self {
        let flag = self
            .snapshotted
            .get_or_init(|| Arc::new(AtomicBool::new(false)));
        flag.store(true, Ordering::Release);
        Self {
            rows: HashSet::new(),
            snapshotted: OnceLock::from(flag.clone()),
        }
    }
}
impl AccessorRowGrants {
    fn disabled(&self) -> bool {
        self.snapshotted
            .get()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    }
    fn active(&self) -> bool {
        !self.rows.is_empty() && !self.disabled()
    }
    fn contains(&self, row: &TyVarId) -> bool {
        self.active() && self.rows.contains(row)
    }
    fn grant(&mut self, row: TyVarId) {
        if !self.disabled() {
            self.rows.insert(row);
        }
    }
    fn revoke(&mut self, row: TyVarId) {
        self.rows.remove(&row);
    }
    fn clear(&mut self) {
        self.rows = HashSet::new();
    }
}

/// The interior IDs of frozen nodes unified with an equal frozen node by
/// linking the two roots only (#350 1c, [`UnionFind::link_equal_ground`]).
/// Node by node, each interior node of the dropped side would have joined
/// the class of the matching node of the kept side, which is also a frozen
/// node of one instance (or that node read one level, its children still
/// frozen). Two equal sub-trees have the same postorder layout, so the
/// matching node is at the same offset in the kept side's run. The link
/// leaves the dropped interior out: nothing can reach it, because a frozen
/// node hands out no child IDs. A snapshot-held interior ID could still come
/// back, so the first exposure of one links it to its matching node
/// ([`UnionFind::redirect_merged`]): the class it joined node by node.
///
/// Each entry maps a dropped run `start..end` to the kept run starting at
/// `target`. Runs never overlap. The dropped side is a frozen node: its
/// interior IDs were never handed out, so none of them was dropped before
/// (a dropped interior ID is linked to its kept node at its first exposure,
/// and a frozen node inside a dropped run is never a root again), and no
/// dropped run lies inside it (a run inside it would be a frozen descendant
/// that was handed out, which needs the node to be read, so it is not frozen
/// any more). [`UnionFind::link_equal_ground`] still checks this before it
/// links: an overlap fails a debug build, and in a release build the two
/// sides unify node by node, which joins every class. Shared copy-on-write,
/// like the slots.
#[derive(Clone, Default)]
struct GroundMerges(Option<Arc<BTreeMap<u32, (u32, u32)>>>);

impl GroundMerges {
    fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    /// The kept ID matching `id`, if `id` is inside a dropped run.
    fn lookup(&self, id: u32) -> Option<TyVarId> {
        let map = self.0.as_ref()?;
        let (&start, &(end, target)) = map.range(..=id).next_back()?;
        (id < end).then(|| TyVarId(target + (id - start)))
    }

    /// Does `start..end` share an ID with a dropped run? Runs never
    /// overlap, so their ends rise with their starts: the last run that
    /// starts before `end` is the only one that can reach into the range.
    fn overlaps(&self, start: u32, end: u32) -> bool {
        let Some(map) = self.0.as_ref() else {
            return false;
        };
        start < end
            && map
                .range(..end)
                .next_back()
                .is_some_and(|(_, &(e, _))| e > start)
    }

    /// Record the dropped run `start..end`, matched to the kept run at
    /// `target`. The run must not overlap a recorded one
    /// ([`Self::overlaps`], checked by the caller before it links): an ID
    /// in two runs would join only one of the two kept classes, a class join
    /// lost.
    fn insert(&mut self, start: u32, end: u32, target: u32) {
        if start >= end {
            return;
        }
        debug_assert!(
            !self.overlaps(start, end),
            "dropped run {start}..{end} overlaps a recorded run"
        );
        let map = Arc::make_mut(self.0.get_or_insert_with(Default::default));
        map.insert(start, (end, target));
    }
}

/// The interior IDs of frozen instances that are no longer their own frozen
/// root (#350 C3b): an ID linked under another root, read one level into an
/// owned map, or holding another node's payload. A frozen node hands out its
/// child IDs since C3b (a field access reads the field's ID straight from
/// the descriptor), so a run may hold such an ID when a link would drop it,
/// and [`UnionFind::redirect_merged`] joins only an ID that is still its own
/// root. [`UnionFind::link_equal_ground`] never drops a run that holds one
/// of these IDs: it keeps that side, or it declines and the two sides unify
/// node by node, which joins every class. Monotonic, shared copy-on-write.
#[derive(Clone, Default)]
struct GroundUnowned(Option<Arc<BTreeSet<u32>>>);

impl GroundUnowned {
    fn insert(&mut self, id: u32) {
        if self.0.as_ref().is_some_and(|set| set.contains(&id)) {
            return;
        }
        Arc::make_mut(self.0.get_or_insert_with(Default::default)).insert(id);
    }

    /// Does `start..end` hold an ID that is not its own root?
    fn any_in(&self, start: u32, end: u32) -> bool {
        self.0
            .as_ref()
            .is_some_and(|set| start < end && set.range(start..end).next().is_some())
    }
}

#[cfg(test)]
thread_local! {
    /// Test seam: every union-find on this thread stores a ground instance
    /// node by node and unifies equal ground sub-trees node by node, as
    /// before #350 1d / 1c (the reference of the differential tests). Since
    /// C3b it also starts each union-find stale ([`UnionFind::ground_stale`]):
    /// no frozen node is read as a whole type, every one through its
    /// children, as node by node reads it.
    pub(crate) static FORCE_EAGER_GROUND: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    /// Test seam (#350 C3b): every union-find on this thread keeps its
    /// frozen ranges and links but starts stale, so a frozen node is always
    /// read through its children (the thaw path's reading) and never as its
    /// descriptor. The reference of the clean-mode differential.
    pub(crate) static FORCE_GROUND_STALE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    /// Test seam (#350 C3b): the occurs check on this thread walks the
    /// whole class, never pruning by the bounds. The reference of the
    /// bounds' differential tests.
    pub(crate) static FORCE_NO_OCCURS_PRUNE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    /// Test probe (#350 C11): children whose occurs bound a write read on
    /// this thread ([`UnionFind::content_hi`], [`UnionFind::settle_hi`], the
    /// listed children of a settled move, [`UnionFind::lower_hi`]).
    pub(crate) static HI_CHILD_READS: std::cell::Cell<u64> =
        const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn count_hi_read() {
    HI_CHILD_READS.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
thread_local! {
    /// Test probe: nodes the layout walk visited on this thread
    /// ([`UnionFind::has_layout`]).
    pub(crate) static LAYOUT_WALK_STEPS: std::cell::Cell<u64> =
        const { std::cell::Cell::new(0) };
}

/// The union-find store. Local to ONE inference run; never global (L1).
#[derive(Default, Clone)]
pub struct UnionFind {
    slots: Slots,
    accessor_rows: AccessorRowGrants,
    /// Presence guard only: false means this UF has NEVER allocated Frozen
    /// slots. Never reset on rewrite/thaw; this is not a per-root ground fact.
    ground_created: bool,
    /// Stale mode (#350 C3b). While false (clean mode) every frozen node's
    /// descriptor is its type, whatever was done to the IDs below it: every
    /// write in clean mode keeps the type of each class it writes (a
    /// variable bound, a class joined, a node read one level), and a write
    /// that could change the type of a class holding a frozen interior ID (a
    /// failed unify, an `Error` absorbed, a `number` variable absorbing an
    /// `Int`, a nominal name replaced by a differently spelt one) turns this
    /// on first ([`UnionFind::mark_ground_stale`]). From then on no frozen
    /// node is read as a whole type: read-back, the occurs check and the
    /// ground links read it through its children, as node by node does.
    /// Monotonic, carried by a clone. So a use of a ground type never thaws
    /// its frozen ancestors.
    ground_stale: bool,
    /// The occurs bounds may be below what a class reaches (#350 C3b): a
    /// unify failed half way, or a content held an ID that is not live.
    /// Monotonic, carried by a clone. While set, the occurs check walks the
    /// whole class, as before the bounds.
    hi_broken: bool,
    /// Set for the one write of a structure-structure union whose children
    /// the caller unifies next (see [`UnionFind::union_lazy`]): the write
    /// does not lower the kept content's children. Never set between calls.
    settle_deferred: bool,
    /// The roots an open [`UnionFind::union_lazy`] wrote (#350 C11): the
    /// only roots whose children may be above their bound. Every other root
    /// is settled, so its bound is no less than each child's, and binding a
    /// variable to its content needs no read of the children
    /// ([`UnionFind::take_payload`]).
    lazy_roots: LazyRoots,
    /// Interior runs of frozen nodes linked to an equal frozen node (#350 1c).
    ground_merges: GroundMerges,
    /// Interior IDs that are no longer their own frozen root (#350 C3b).
    ground_unowned: GroundUnowned,
    /// Monotonic graph-ingress deny: public Content has contained a future,
    /// self-at-birth, or reserved-hole child. Clones carry this history even
    /// after that edge is removed. Never infer ownership from newest ID alone.
    unproven_raw_edge: bool,
    /// Bound obligations the unifier cannot decide on its own (v0.27.0,
    /// C-11/B-1): a bounded variable met a nominal type (a custom type, an
    /// opaque stdlib type) or a record. Whether a custom type is comparable
    /// depends on its constructors, which only the nominal environment knows,
    /// and whether a record's row is closed is known only after solving. The
    /// checker drains these and decides them (`crate::obligations`).
    pub(crate) pending: Vec<(SuperType, TyVarId)>,
    /// Bounds a RIGID (annotation) variable was asked for that its name does
    /// not carry but that the checker infers instead of refusing: only
    /// `Encodable` (B-1). `persist : a -> Codec a; persist b = Codec.auto b`
    /// exports `encodable -> Codec encodable`, so the bound is carried to its
    /// callers. A missing `Comparable`/`Number`/`Appendable` is refused
    /// (Elm's rule).
    pub(crate) rigid_needs: Vec<(Name, SuperType)>,
    /// Bounds a RIGID variable was asked for that its name does not carry and
    /// that the checker refuses (`Comparable`/`Number`/`Appendable`). The
    /// refusal is DEFERRED to the end of the definition
    /// (`Infer::check_annotation_bounds`) and made only when the body raised
    /// no other error: `show : a -> String; show v = v ++ ">"` first meets
    /// `++` (an appendable) and then `">"` (a `String`), and the right advice
    /// is "write `String`", not "write `appendable`" (v0.29.2).
    pub(crate) rigid_missing: Vec<(Name, SuperType)>,
    /// Every integer-literal variable made since the last
    /// [`UnionFind::default_all_int_literals`] (`SuperType::IntLit`).
    int_literals: Vec<TyVarId>,
    /// Reused buffers of the occurs check (no type state: see
    /// [`OccursScratch`]).
    occurs_scratch: OccursScratch,
    /// The layout walks that failed in the current outermost
    /// [`UnionFind::unify`] (see [`LayoutMisses`]).
    layout_misses: LayoutMisses,
    /// Depth of nested [`UnionFind::unify`] calls.
    unify_depth: u32,
    /// True while unifying a function's PARAMETER (contravariant position).
    /// The unifier reads its first side as the actual value and its second as
    /// the declared type. Under a function's parameter the roles swap:
    /// `unify(callee, arg -> result)` meets the declared parameter on the
    /// first side and the argument on the second. A record clash reads this
    /// to name the missing and the unknown fields from the right side. It
    /// changes only the wording of a refusal, never what unifies.
    contravariant: bool,
    /// Record fields copied out by [`UnionFind::content`] (tests only): pins
    /// that binding a variable moves a structure instead of copying it.
    #[cfg(test)]
    record_copies: u64,
    #[cfg(test)]
    occurs_steps: u64,
    #[cfg(test)]
    ground_materializations: u64,
}

/// The roots written by the open [`UnionFind::union_lazy`] calls, in call
/// order, with a count per root (#350 C11). A [`UnionFind::settle_lazy`]
/// closes its own call's entry and any entry above it that a failed child
/// unify left open. An entry left open by a failure only makes a later bind
/// read the children, as before: it never claims a root is settled.
#[derive(Default, Clone)]
struct LazyRoots {
    stack: Vec<u32>,
    open: rustc_hash::FxHashMap<u32, u32>,
}

impl LazyRoots {
    fn push(&mut self, root: TyVarId) -> usize {
        self.stack.push(root.0);
        *self.open.entry(root.0).or_insert(0) += 1;
        self.stack.len() - 1
    }

    fn close(&mut self, token: usize) {
        while self.stack.len() > token {
            let r = self.stack.pop().expect("an open entry");
            if let Some(n) = self.open.get_mut(&r) {
                *n -= 1;
                if *n == 0 {
                    self.open.remove(&r);
                }
            }
        }
    }

    fn is_open(&self, root: TyVarId) -> bool {
        !self.open.is_empty() && self.open.contains_key(&root.0)
    }
}

/// The layout walks ([`UnionFind::has_layout`]) that failed during one
/// outermost [`UnionFind::unify`], by the class root walked and the frozen
/// node it was compared with. A failed link falls back to node by node,
/// which tries a link again on each pair of children, and each try walked
/// the child's whole class again: O(size x depth) for one unify. A child's
/// walk is part of its parent's, so the miss is read back instead.
///
/// A miss is a cache, not a fact: unions made between the two walks could in
/// principle make the second one pass. Reading it back can then only decline
/// a link, and a declined link unifies node by node, the reference that a
/// link must equal (the same classes and types). Cleared when an outermost
/// unify starts, and empty in a clone (no type state).
#[derive(Default)]
struct LayoutMisses(HashSet<(u32, usize, u32, usize)>);

impl Clone for LayoutMisses {
    fn clone(&self) -> Self {
        LayoutMisses::default()
    }
}

/// The occurs check's visited marks and work stack, kept between calls so a
/// check allocates nothing. A root is visited in the current call when its
/// mark equals `epoch`; each call bumps `epoch`, which clears every mark at
/// once. It holds no type information: a clone starts empty, and two stores
/// that differ only here behave identically.
#[derive(Default)]
struct OccursScratch {
    mark: Vec<u32>,
    /// Marks of thawed virtual IDs (#350 1d), by their thawed slot.
    mark_thawed: Vec<u32>,
    epoch: u32,
    stack: Vec<TyVarId>,
}

impl Clone for OccursScratch {
    fn clone(&self) -> Self {
        OccursScratch::default()
    }
}

/// How [`UnionFind::unify_vars`] first splits a pair of roots.
#[derive(Clone, Copy)]
enum Kind {
    Error,
    Flex,
    Other,
}

impl UnionFind {
    /// The variables this union-find holds: the allocation half of a checker
    /// run's step count (`Infer::over_budget`, `[E2017]`). The slots it
    /// stores, not its logical length: a frozen ground type is one slot
    /// however many interior IDs it reserves, so a large ground type (an
    /// alias up to the `[E2001]` size limit) costs one step, not its size.
    pub(crate) fn slot_count(&self) -> usize {
        self.slots.stored_len()
    }

    pub fn new() -> Self {
        UnionFind::default()
    }

    /// Number of variables allocated so far.
    #[cfg(test)]
    pub(crate) fn var_count(&self) -> usize {
        self.slots.len()
    }

    /// All descriptor nodes get the original logical IDs, in postorder, and
    /// only the root is returned at birth. Only the root is stored: the
    /// interior nodes are a frozen range of virtual IDs (#350 1d,
    /// [`SkippedIds`]), so an instance costs one slot whatever its size.
    ///
    /// `None` (nothing allocated) when the instance does not fit
    /// ([`ground_fits`]): the caller reports a diagnostic, never a panic.
    pub(crate) fn try_fresh_ground(&mut self, shape: Arc<GroundShape>) -> Option<TyVarId> {
        let nodes = shape.len();
        if !ground_fits(self.slots.len(), nodes) {
            return None;
        }
        self.ground_created = true;
        // Logical: the ids the instance takes, not slots stored (a frozen
        // range stores its root only).
        crate::counters::UF_FROZEN_SLOTS.add(nodes as u64);
        #[cfg(test)]
        if FORCE_GROUND_STALE.with(|f| f.get()) {
            self.mark_ground_stale();
        }
        #[cfg(test)]
        if FORCE_EAGER_GROUND.with(|f| f.get()) {
            self.mark_ground_stale();
            return Some(self.fresh_ground_eager(shape));
        }
        self.slots.push_frozen(shape)
    }

    /// Leave clean mode ([`Self::ground_stale`]) before a write that could
    /// change the type of a class holding a frozen interior ID. A store that
    /// never made a ground instance has no frozen node to protect.
    fn mark_ground_stale(&mut self) {
        if self.ground_created && !self.ground_stale {
            self.ground_stale = true;
            crate::counters::UF_GROUND_STALE.bump();
        }
    }

    /// Is a frozen node's descriptor its whole type ([`Self::ground_stale`])?
    fn trusts_ground(&self) -> bool {
        !self.ground_stale
    }

    /// Write `slot` to `id`. An interior ID of a frozen range that stops
    /// being its own frozen root is noted ([`GroundUnowned`]).
    /// Write the slot of the root `id`, keeping the occurs bounds (#350
    /// C3b, see [`Self::occurs`]): every bound is at least the bound of each
    /// class it points to, and a variable root's bound is its level.
    ///
    /// - A root's content: its bound becomes the smaller of its old bound
    ///   and the content's children's, and each child above it is lowered
    ///   to it ([`Self::lower_hi`]). The bound never rises, so every class
    ///   that points to the root keeps a bound no less than it. A variable
    ///   bound to a structure so lowers the structure to its level, as
    ///   OCaml's `update_level` does.
    /// - A link: the two classes are one, with the smaller bound, and the
    ///   kept content is lowered to it.
    /// - A frozen payload: bound 0, a frozen node holds no variable.
    ///
    /// The kept content of a [`Self::union_lazy`] is lowered by its caller
    /// once the children are unified.
    fn write_slot(&mut self, id: TyVarId, slot: Slot) {
        self.write_slot_known(id, slot, None)
    }

    /// [`Self::write_slot`], with `known` the bound of a structure moved
    /// out of a settled root and the children that may be above it
    /// ([`RootPayload::Settled`], #350 C11). No other child of the content
    /// is above that bound, so the new bound is the smaller of the root's
    /// and the largest of the bound and the listed children's. Only the
    /// listed children are lowered, unless the root's bound is below the
    /// known one (a variable older than the structure): then every child is
    /// read, as for new content. Binding a fresh variable or an accessor to
    /// a record of N fields so reads at most two children, where it read
    /// each of the N twice.
    fn write_slot_known(&mut self, id: TyVarId, slot: Slot, known: Option<(u32, Extra)>) {
        let own = matches!(&slot, Slot::Frozen { frozen, .. }
            if frozen.view().id(frozen.node) == id && !frozen.view().is_partial());
        if !own && self.ground_created {
            if let Ok(gap) = self.slots.gap(id.0 as usize) {
                if gap.frozen.is_some() {
                    self.ground_unowned.insert(id.0);
                }
            }
        }
        match slot {
            Slot::Root { content, rank, .. } => {
                let old = self.slots.hi_at(id.0 as usize);
                let (hi, every) = match known {
                    Some((k, extra)) => {
                        let mut top = k;
                        for x in extra.into_iter().flatten() {
                            #[cfg(test)]
                            count_hi_read();
                            match self.slots.class_hi(x.0 as usize) {
                                Some(h) => top = top.max(h),
                                None => {
                                    self.hi_broken = true;
                                    top = u32::MAX;
                                }
                            }
                        }
                        (old.min(top), old < k)
                    }
                    None => (old.min(self.content_hi(&content)), true),
                };
                *self.slots.get_mut(id.0 as usize) = Slot::Root { content, rank, hi };
                if !self.settle_deferred {
                    match known {
                        Some((_, extra)) if !every => {
                            let stack: Vec<TyVarId> = extra.into_iter().flatten().collect();
                            if !stack.is_empty() {
                                self.lower_hi(stack, hi);
                            }
                        }
                        _ => self.settle_hi(id),
                    }
                }
            }
            Slot::Link(target) => {
                let child_hi = self.slots.hi_at(id.0 as usize);
                *self.slots.get_mut(id.0 as usize) = Slot::Link(target);
                let root = self.root_raw(target);
                if child_hi < self.slots.hi_at(root.0 as usize) {
                    self.slots.set_hi(root.0 as usize, child_hi);
                    if !self.settle_deferred {
                        self.settle_hi(root);
                    }
                }
            }
            frozen @ Slot::Frozen { .. } => *self.slots.get_mut(id.0 as usize) = frozen,
        }
    }

    /// The occurs bound of new content: for a structure the largest bound of
    /// its children, for a variable none (`u32::MAX`, the caller keeps its
    /// level). A child that is not a live ID gives `u32::MAX` and turns the
    /// bounds off ([`Self::hi_broken`]).
    fn content_hi(&mut self, content: &Content) -> u32 {
        let Content::Structure(ft) = content else {
            return u32::MAX;
        };
        let mut hi = 0u32;
        let mut broken = false;
        let mut each = |uf: &Self, x: TyVarId| {
            #[cfg(test)]
            count_hi_read();
            match uf.slots.class_hi(x.0 as usize) {
                Some(h) => hi = hi.max(h),
                None => broken = true,
            }
        };
        match ft {
            FlatTy::App(_, xs) | FlatTy::Tuple(xs) => xs.iter().for_each(|&x| each(self, x)),
            FlatTy::Fun(a, b) => {
                each(self, *a);
                each(self, *b)
            }
            FlatTy::Record(fs, ext) => {
                fs.values().for_each(|&x| each(self, x));
                if let Some(x) = ext {
                    each(self, *x)
                }
            }
            FlatTy::Unit => {}
        }
        if broken {
            self.hi_broken = true;
            return u32::MAX;
        }
        hi
    }

    /// Lower every child of the root `root` whose bound is above `root`'s,
    /// and their children in turn ([`Self::lower_hi`]).
    fn settle_hi(&mut self, root: TyVarId) {
        let level = self.slots.hi_at(root.0 as usize);
        let mut stack = Vec::new();
        if let SlotView::Root(Content::Structure(ft), _) = self.slots.view(root.0 as usize) {
            let slots = &self.slots;
            let above = |x: &TyVarId| {
                #[cfg(test)]
                count_hi_read();
                slots.class_hi(x.0 as usize).is_some_and(|h| h > level)
            };
            match ft {
                FlatTy::App(_, xs) | FlatTy::Tuple(xs) => {
                    stack.extend(xs.iter().copied().filter(|x| above(x)))
                }
                FlatTy::Fun(a, b) => stack.extend([*a, *b].into_iter().filter(|x| above(x))),
                FlatTy::Record(fs, ext) => {
                    stack.extend(fs.values().copied().filter(|x| above(x)));
                    stack.extend(ext.iter().copied().filter(|x| above(x)));
                }
                FlatTy::Unit => {}
            }
        }
        if !stack.is_empty() {
            self.lower_hi(stack, level);
        }
    }

    /// Lower the bound of each class reachable from `stack` to `level`,
    /// stopping at a class already at or below it: a pruned walk, each step
    /// a class whose bound falls. Counted with the occurs check.
    fn lower_hi(&mut self, mut stack: Vec<TyVarId>, level: u32) {
        while let Some(x) = stack.pop() {
            #[cfg(test)]
            count_hi_read();
            if !self.slots.is_live_id(x) {
                continue;
            }
            let r = self.root_raw(x);
            if self.slots.hi_at(r.0 as usize) <= level {
                continue;
            }
            crate::counters::OCCURS_NODES.bump();
            self.slots.set_hi(r.0 as usize, level);
            if let SlotView::Root(Content::Structure(ft), _) = self.slots.view(r.0 as usize) {
                match ft {
                    FlatTy::App(_, xs) | FlatTy::Tuple(xs) => stack.extend(xs.iter().copied()),
                    FlatTy::Fun(a, b) => stack.extend([*a, *b]),
                    FlatTy::Record(fs, e) => {
                        stack.extend(fs.values().copied());
                        stack.extend(e.iter().copied());
                    }
                    FlatTy::Unit => {}
                }
            }
        }
    }

    /// [`Self::try_fresh_ground`] of a shape that fits (tests).
    #[cfg(test)]
    pub(crate) fn fresh_ground_constructor(&mut self, shape: Arc<GroundShape>) -> TyVarId {
        self.try_fresh_ground(shape)
            .expect("a test ground instance fits")
    }

    /// The reference of the differential tests: one stored frozen slot per
    /// node, as before #350 1d (tests only).
    #[cfg(test)]
    fn fresh_ground_eager(&mut self, shape: Arc<GroundShape>) -> TyVarId {
        let start = self.slots.len();
        let end = start
            .checked_add(shape.len())
            .expect("type-variable ID limit exceeded");
        assert!(
            end > start && end - 1 <= u32::MAX as usize,
            "type-variable ID limit exceeded"
        );
        let origin = TyVarId(start as u32);
        for node in 0..shape.len() {
            self.slots.push(Slot::Frozen {
                frozen: FrozenRef::new(shape.clone(), origin, node),
                rank: 0,
            });
        }
        TyVarId((end - 1) as u32)
    }

    /// A raw interior-ID use joins it to the class node by node gave it
    /// before anything reads it: an ID of a run a ground link dropped is
    /// linked to its kept node ([`Self::redirect_merged`]). Its frozen
    /// ancestors stay frozen (#350 C3b): in clean mode every write keeps the
    /// type of the classes below them, so each descriptor is still the type
    /// it stands for, and in stale mode no descriptor is read as a whole type
    /// ([`Self::ground_stale`]). So a use of an interior ID (a field read
    /// from a frozen `Model`) thaws nothing.
    fn expose_ground_id(&mut self, id: TyVarId) {
        if !self.ground_created || self.ground_merges.is_empty() || !self.slots.is_live_id(id) {
            return;
        }
        self.redirect_merged(id);
    }

    /// An interior ID of a frozen node that [`Self::link_equal_ground`]
    /// dropped joins the class of the matching node of the kept side, as a
    /// node-by-node unify would have made it, before anything reads it
    /// (see [`GroundMerges`]). Only an ID still its own frozen root, the
    /// node it was born as, is redirected; the kept node may itself be in a
    /// dropped run, so this follows the chain.
    fn redirect_merged(&mut self, id: TyVarId) {
        let mut cur = self.root_raw(id);
        loop {
            let own = matches!(self.slots.view(cur.0 as usize),
                SlotView::Frozen(f, _) if f.id(f.node) == cur && !f.is_partial());
            if !own {
                return;
            }
            let Some(target) = self.ground_merges.lookup(cur.0) else {
                return;
            };
            if self.root_raw(target) == cur {
                // Already one class (#350 C3b: a frozen node's child IDs are
                // handed out and a kept run may hold a dropped run, so two
                // runs can map onto each other): a link would be a cycle.
                // Each pass links one own root, so the loop ends.
                return;
            }
            self.write_slot(cur, Slot::Link(target));
            cur = self.root_raw(target);
        }
    }

    /// The root of `id`'s class as node-by-node unification would have made
    /// it: an interior ID of a dropped run is in its kept node's class
    /// ([`GroundMerges`]), before its first exposure links it there. Reads
    /// only.
    fn merged_root(&self, id: TyVarId) -> TyVarId {
        let mut cur = self.root_raw(id);
        if self.ground_merges.is_empty() {
            return cur;
        }
        // Since C3b a frozen node stays frozen above a dropped run of its
        // own, so a kept run may hold a dropped run and two runs may map
        // onto each other: a chain that comes back is one class.
        let mut seen: Vec<TyVarId> = Vec::new();
        loop {
            let own = matches!(self.slots.view(cur.0 as usize),
                SlotView::Frozen(f, _) if f.id(f.node) == cur && !f.is_partial());
            match self.ground_merges.lookup(cur.0) {
                Some(target) if own && !seen.contains(&cur) => {
                    seen.push(cur);
                    cur = self.root_raw(target)
                }
                _ => return cur,
            }
        }
    }

    /// The frozen node whose layout `x`'s class may have (#350 1c), without
    /// walking the class. The class has the layout of a frozen node when it
    /// is that node, or it holds an equal frozen node, or its content is that
    /// node read one level (each child in the class of that node's child ID)
    /// with each child's class again of that child's layout. Node by node, a
    /// unify with such a class pairs each node of the other side with the
    /// class of the matching ID of that node's run, so the run is the kept
    /// side of a link. Returns the node itself when the class root is frozen
    /// (`true`), else, for a node read one level, the node it was read from
    /// (`false`), which the walk [`Self::has_layout`] must still confirm.
    /// Reads only.
    fn layout_candidate(&self, x: TyVarId) -> Option<(FrozenView<'_>, bool)> {
        let r = self.root_raw(x);
        let flat = match self.slots.view(r.0 as usize) {
            SlotView::Frozen(f, _) if f.is_partial() => return None,
            SlotView::Frozen(f, _) => return Some((f, true)),
            SlotView::Root(Content::Structure(flat), _) => flat,
            _ => return None,
        };
        // The node it was read from: the parent of the home of a child born
        // in a frozen range.
        let child = crate::unify::flat_children(flat)
            .into_iter()
            .find_map(|c| self.slots.frozen_home(c))?;
        let node = FrozenView::new(child.shape, child.origin, child.parent()?);
        Some((node, false))
    }

    /// Does `x`'s class have the layout of frozen node `a` (see
    /// [`Self::layout_candidate`])? Reads only, apart from `misses`: with a
    /// set, a walk found there is answered `false` at once, and every walk
    /// that fails is added ([`LayoutMisses`]).
    fn has_layout(
        &self,
        x: TyVarId,
        a: FrozenView<'_>,
        misses: &mut Option<&mut HashSet<(u32, usize, u32, usize)>>,
    ) -> bool {
        let r = self.root_raw(x);
        let key = (r.0, Arc::as_ptr(a.shape) as usize, a.origin.0, a.node);
        if misses.as_ref().is_some_and(|m| m.contains(&key)) {
            return false;
        }
        let ok = self.has_layout_walk(x, a, misses);
        if !ok {
            if let Some(m) = misses.as_mut() {
                m.insert(key);
            }
        }
        ok
    }

    fn has_layout_walk(
        &self,
        x: TyVarId,
        a: FrozenView<'_>,
        misses: &mut Option<&mut HashSet<(u32, usize, u32, usize)>>,
    ) -> bool {
        #[cfg(test)]
        LAYOUT_WALK_STEPS.with(|c| c.set(c.get() + 1));
        base::ensure_stack(|| {
            let r = self.root_raw(x);
            let flat = match self.slots.view(r.0 as usize) {
                SlotView::Frozen(f, _) => return f.same_subtree(&a),
                SlotView::Root(Content::Structure(flat), _) => flat,
                _ => return false,
            };
            // The child is in the class of the matching ID of `a`'s run:
            // node by node pairs the other side's node with that class.
            // Child `i` of `a`, located in O(1) from `a` (#350 C2).
            let mut child = |c: TyVarId, i: usize| {
                let k = a.child_view(i);
                (c == a.id(k.node) || self.merged_root(c) == self.merged_root(a.id(k.node)))
                    && self.has_layout(c, k, misses)
            };
            let g = a.at();
            match (flat, g.head()) {
                (FlatTy::App(n, xs), Head::App(m)) => {
                    n == m
                        && xs.len() == g.arity()
                        && xs.iter().enumerate().all(|(i, &x)| child(x, i))
                }
                (FlatTy::Fun(p, q), Head::Fun) => child(*p, 0) && child(*q, 1),
                (FlatTy::Tuple(xs), Head::Tuple) => {
                    xs.len() == g.arity() && xs.iter().enumerate().all(|(i, &x)| child(x, i))
                }
                (FlatTy::Record(fs, None), Head::Record(names)) => {
                    fs.len() == names.len()
                        && names
                            .iter()
                            .enumerate()
                            .all(|(i, n)| fs.get(n).is_some_and(|&x| child(x, i)))
                }
                (FlatTy::Unit, Head::Unit) => true,
                _ => false,
            }
        })
    }

    /// The link [`Self::link_equal_ground`] makes, if `ra` and `rb` hold
    /// the same ground sub-tree: the root whose content the class keeps, and
    /// the dropped run `start..end` with the kept run's first ID. At least
    /// one root is frozen (`a_frozen`, `b_frozen`). Reads only,
    /// apart from `misses` ([`Self::has_layout`]).
    fn ground_link_plan(
        &self,
        ra: TyVarId,
        rb: TyVarId,
        (a_frozen, b_frozen): (bool, bool),
        misses: &mut Option<&mut HashSet<(u32, usize, u32, usize)>>,
    ) -> Option<(TyVarId, u32, u32, u32)> {
        let (fa, a_root_frozen) = self.layout_candidate(ra)?;
        let (fb, b_root_frozen) = self.layout_candidate(rb)?;
        if !fa.same_subtree(&fb) {
            return None;
        }
        if !(a_root_frozen || self.has_layout(ra, fa, misses))
            || !(b_root_frozen || self.has_layout(rb, fb, misses))
        {
            return None;
        }
        // The side whose content the class keeps; the other side's interior
        // is dropped. A side read one level is always kept (its child IDs
        // may be held). Of two frozen roots, `ra` is kept unless its
        // partner's run holds an ID that is not its own root (#350 C3b,
        // [`GroundUnowned`]): such a run is kept, and when both runs hold
        // one there is no link.
        let size = fa.size();
        let run = |f: FrozenView<'_>| (f.id(f.node + 1 - size).0, f.id(f.node).0);
        let droppable = |f: FrozenView<'_>| {
            let (start, end) = run(f);
            !self.ground_unowned.any_in(start, end) && !self.ground_merges.overlaps(start, end)
        };
        let (keep, kept, dropped) = if a_frozen && !b_frozen {
            (rb, fb, fa)
        } else if !a_frozen || droppable(fb) {
            (ra, fa, fb)
        } else {
            (rb, fb, fa)
        };
        if !droppable(dropped) {
            return None;
        }
        let (start, end) = run(dropped);
        let target = kept.id(kept.node + 1 - size).0;
        Some((keep, start, end, target))
    }

    /// Two roots holding the same ground sub-tree, each a frozen node or a
    /// frozen node read one level (#350 1c, [`Self::layout_candidate`]): link
    /// the roots instead of unifying node by node. Node by node would union
    /// every pair of nodes, each keeping its content (a ground type has no
    /// variable, so no bound, no obligation and no mismatch can arise),
    /// allocate nothing, and leave one side's content at the root. Here the
    /// class keeps `ra`'s content, or the content of the side read one level
    /// (its child IDs may be held), and the other side's interior IDs are a
    /// dropped run matched to the kept side's run (see [`GroundMerges`]).
    /// So a use of a ground type thaws nothing. Off once a raw edge is
    /// unproven (the interior IDs could then be held from outside).
    fn link_equal_ground(&mut self, ra: TyVarId, rb: TyVarId) -> bool {
        if self.unproven_raw_edge || !self.trusts_ground() {
            return false;
        }
        #[cfg(test)]
        if FORCE_EAGER_GROUND.with(|f| f.get()) {
            return false;
        }
        // The cheap checks first, the walk of a class read one level last
        // (#350): each side's candidate node, at least one side frozen, the
        // two candidates equal, and only then the walk, which confirms the
        // candidate of the side read one level.
        let a_frozen = matches!(self.slots.view(ra.0 as usize), SlotView::Frozen(..));
        let b_frozen = matches!(self.slots.view(rb.0 as usize), SlotView::Frozen(..));
        if !a_frozen && !b_frozen {
            // Both read one level: neither can drop its children.
            return false;
        }
        // A failed walk is remembered for the rest of the outermost unify
        // (see [`LayoutMisses`]).
        let mut set = std::mem::take(&mut self.layout_misses.0);
        let plan = {
            let mut misses = (self.unify_depth > 0).then_some(&mut set);
            self.ground_link_plan(ra, rb, (a_frozen, b_frozen), &mut misses)
        };
        self.layout_misses.0 = set;
        let Some((keep, start, end, target)) = plan else {
            return false;
        };
        if self.ground_merges.overlaps(start, end) {
            // Unreachable (see [`GroundMerges`]). Never a link that would
            // drop a class join: node by node joins every class.
            debug_assert!(false, "dropped run {start}..{end} overlaps a recorded run");
            return false;
        }
        self.ground_merges.insert(start, end, target);
        let payload = self.take_payload(keep);
        self.union_moved_payload(ra, rb, payload);
        crate::counters::UF_GROUND_LINKS.bump();
        true
    }

    /// Thaw ONE level at the existing representative, preserving its rank
    /// and all original child IDs. Never allocate new logical UF variables.
    fn materialize_ground(&mut self, root: TyVarId) {
        let replacement = match self.slots.view(root.0 as usize) {
            SlotView::Frozen(frozen, rank) => Some((frozen.content(), rank)),
            _ => None,
        };
        if let Some((Content::Structure(FlatTy::Record(fs, _)), _)) = &replacement {
            // A thawed record is a map of its field ids: a copy of the fields.
            crate::counters::RECORD_CLONES.add(fs.len() as u64);
        }
        if let Some((content, rank)) = replacement {
            self.write_slot(
                root,
                Slot::Root {
                    content,
                    rank,
                    hi: 0,
                },
            );
            #[cfg(test)]
            {
                self.ground_materializations += 1;
            }
        }
    }
    /// Scan ONLY new public graph ingress, never previously-published maps
    /// moved by row/function helpers. Fail closed without dereferencing invalid
    /// children, preserving the old ordinary-unifier panic timing.
    fn note_raw_children(&mut self, content: &Content) {
        if self.unproven_raw_edge {
            return;
        }
        let Content::Structure(flat) = content else {
            return;
        };
        let slots = &self.slots;
        let valid = |id: &TyVarId| slots.is_live_id(*id);
        self.unproven_raw_edge = !match flat {
            FlatTy::App(_, xs) | FlatTy::Tuple(xs) => xs.iter().all(valid),
            FlatTy::Fun(a, b) => valid(a) && valid(b),
            FlatTy::Record(fields, ext) => {
                fields.values().all(valid) && ext.as_ref().is_none_or(valid)
            }
            FlatTy::Unit => true,
        };
    }

    /// Public/raw Content can carry guessed or snapshot-held interior IDs.
    /// Expose each direct child before a new ordinary edge can be installed.
    fn expose_ground_children(&mut self, content: &Content) {
        if !self.ground_created {
            return;
        }
        if let Content::Structure(flat) = content {
            match flat {
                FlatTy::App(_, xs) | FlatTy::Tuple(xs) => {
                    for &x in xs {
                        self.expose_ground_id(x)
                    }
                }
                FlatTy::Fun(a, b) => {
                    self.expose_ground_id(*a);
                    self.expose_ground_id(*b)
                }
                FlatTy::Record(fs, ext) => {
                    for &x in fs.values() {
                        self.expose_ground_id(x)
                    }
                    if let Some(x) = ext {
                        self.expose_ground_id(*x)
                    }
                }
                FlatTy::Unit => {}
            }
        }
    }
    /// Live slots still frozen (tests only).
    #[cfg(test)]
    pub(crate) fn frozen_slots_for_test(&self) -> usize {
        (0..self.slots.len())
            .map(|i| TyVarId(i as u32))
            .filter(|id| self.slots.is_live_id(*id))
            .filter(|id| matches!(self.slots.view(id.0 as usize), SlotView::Frozen(..)))
            .count()
    }
    #[cfg(test)]
    pub(crate) fn occurs_steps_for_test(&self) -> u64 {
        self.occurs_steps
    }

    /// The new row never escapes its birth scope: only the complete function
    /// root is returned. No annotation, callback or owned content copy occurs
    /// between allocation and minting this singleton's authority.
    pub(crate) fn fresh_accessor(&mut self, field: Name) -> TyVarId {
        self.fresh_accessor_impl(field, true)
    }
    #[cfg(test)]
    pub(crate) fn fresh_accessor_reference(&mut self, field: Name) -> TyVarId {
        self.fresh_accessor_impl(field, false)
    }
    fn fresh_accessor_impl(&mut self, field: Name, grant: bool) -> TyVarId {
        let value = self.fresh_flex();
        let row = self.fresh_flex();
        let rec = self.fresh(Content::Structure(FlatTy::Record(
            BTreeMap::from([(field, value)]),
            Some(row),
        )));
        let function = self.fresh(Content::Structure(FlatTy::Fun(rec, value)));
        if grant && !self.unproven_raw_edge {
            self.accessor_rows.grant(row);
        }
        function
    }
    pub(crate) fn revoke_accessor_rows(&mut self) {
        self.accessor_rows.clear();
    }
    fn revoke_accessor_root(&mut self, id: TyVarId) {
        if !self.accessor_rows.active() {
            return;
        }
        let root = self.find(id);
        self.accessor_rows.revoke(id);
        self.accessor_rows.revoke(root);
    }
    fn revoke_accessor_owner(&mut self, id: TyVarId) {
        if !self.accessor_rows.active() {
            return;
        }
        let root = self.find(id);
        let row = match self.slots.view(root.0 as usize) {
            SlotView::Root(Content::Structure(FlatTy::Record(_, Some(row))), _) => Some(*row),
            _ => None,
        };
        if let Some(row) = row {
            self.revoke_accessor_root(row);
        }
    }
    /// New direct structural edges revoke before publication. A granted row
    /// cannot be a link: every link/mutation of that representative revokes it.
    fn revoke_accessor_children(&mut self, content: &Content) {
        if !self.accessor_rows.active() {
            return;
        }
        let Content::Structure(flat) = content else {
            return;
        };
        let rows = &mut self.accessor_rows;
        match flat {
            FlatTy::App(_, xs) | FlatTy::Tuple(xs) => {
                for x in xs {
                    rows.revoke(*x);
                }
            }
            FlatTy::Fun(a, b) => {
                rows.revoke(*a);
                rows.revoke(*b);
            }
            FlatTy::Record(fs, ext) => {
                for x in fs.values() {
                    rows.revoke(*x);
                }
                if let Some(ext) = ext {
                    rows.revoke(*ext);
                }
            }
            FlatTy::Unit => {}
        }
    }
    #[cfg(test)]
    pub(crate) fn record_copies_for_test(&self) -> u64 {
        self.record_copies
    }

    /// Allocate a fresh variable with the given content. Deterministic (L4):
    /// the id is the next logical index, drawn in constraint-generation order.
    pub fn fresh(&mut self, content: Content) -> TyVarId {
        assert!(
            self.slots.len() <= u32::MAX as usize,
            "type-variable ID limit exceeded"
        );
        self.slots
            .len()
            .checked_add(1)
            .expect("type-variable ID limit exceeded");
        self.note_raw_children(&content);
        self.expose_ground_children(&content);
        self.revoke_accessor_children(&content);
        let id = TyVarId(self.slots.len() as u32);
        let is_int_literal = matches!(&content, Content::FlexSuper(s) if s.has(SuperType::IntLit));
        // A variable's level is its ID: every class it can be part of is
        // newer than every class born before it (#350 C3b).
        let hi = match &content {
            Content::Structure(_) => self.content_hi(&content),
            _ => id.0,
        };
        self.slots.push(Slot::Root {
            content,
            rank: 0,
            hi,
        });
        if is_int_literal {
            self.int_literals.push(id);
        }
        id
    }

    #[inline]
    pub fn fresh_flex(&mut self) -> TyVarId {
        self.fresh(Content::Flex)
    }

    /// `repr` (`UnionFind.hs:47`) — path compression, by index.
    pub fn find(&mut self, v: TyVarId) -> TyVarId {
        self.expose_ground_id(v);
        self.find_raw(v)
    }

    /// Read-only ownership bookkeeping. Do not move path-compression earlier
    /// merely because a fresh Content publishes an already-ordinary child.
    fn root_raw(&self, mut v: TyVarId) -> TyVarId {
        while let SlotView::Link(parent) = self.slots.view(v.0 as usize) {
            v = parent;
        }
        v
    }

    /// Original path compression; called only AFTER ownership exposure.
    fn find_raw(&mut self, mut v: TyVarId) -> TyVarId {
        let root = {
            let mut r = v;
            while let SlotView::Link(p) = self.slots.view(r.0 as usize) {
                r = p;
            }
            r
        };
        while let SlotView::Link(p) = self.slots.view(v.0 as usize) {
            // A slot that already points at the root is not written: a write
            // copies a chunk a snapshot shares (see `Chunks`).
            if p != root {
                *self.slots.get_mut(v.0 as usize) = Slot::Link(root);
            }
            v = p;
        }
        root
    }

    fn rank(&self, root: TyVarId) -> u32 {
        match self.slots.view(root.0 as usize) {
            SlotView::Root(_, rank) | SlotView::Frozen(_, rank) => rank,
            SlotView::Link(_) => 0,
        }
    }

    /// Content of `v`'s representative (cloned — cheap, ids inside).
    ///
    /// A frozen root is read from its descriptor and stays frozen (#350
    /// C3b): the copy is the caller's, the class keeps the node whole, so
    /// read-back and the occurs check still read it in O(1).
    pub fn content(&mut self, v: TyVarId) -> Content {
        let r = self.find(v);
        // Revoke BEFORE an owned Record/row copy can be held across later
        // unification, even when this reader is internal to the unifier.
        self.revoke_accessor_owner(r);
        match self.slots.view(r.0 as usize) {
            SlotView::Root(content, _) => {
                if let Content::Structure(FlatTy::Record(fs, _)) = content {
                    crate::counters::RECORD_CLONES.add(fs.len() as u64);
                    #[cfg(test)]
                    {
                        self.record_copies += fs.len() as u64;
                    }
                }
                content.clone()
            }
            SlotView::Link(_) => Content::Flex,
            SlotView::Frozen(frozen, _) => {
                let content = frozen.content();
                if let Content::Structure(FlatTy::Record(fs, _)) = &content {
                    crate::counters::RECORD_CLONES.add(fs.len() as u64);
                    #[cfg(test)]
                    {
                        self.record_copies += fs.len() as u64;
                    }
                }
                content
            }
        }
    }

    /// The ground descriptor node a ROOT holds while it is frozen (#350
    /// 1d), while the store is clean (#350 C3b, [`Self::ground_stale`]).
    /// Read-back reads such a root straight from its descriptor: in clean
    /// mode every write kept the type of each class below it, so the
    /// descriptor is its type, and reading it so stores and thaws nothing.
    /// `None` in stale mode: read-back then reads the node one level.
    /// Returns the node's sub-descriptor.
    pub(crate) fn frozen_root(&self, root: TyVarId) -> Option<&std::sync::Arc<GroundShape>> {
        if !self.trusts_ground() {
            return None;
        }
        match self.slots.view(root.0 as usize) {
            SlotView::Frozen(f, _) if f.is_partial() => None,
            SlotView::Frozen(f, _) => Some(f.sub()),
            _ => None,
        }
    }

    /// Read only an application's head without cloning its child IDs or a
    /// different shape's record fields. Finding the root may path-compress.
    pub(crate) fn app_name(&mut self, v: TyVarId) -> Option<&Name> {
        let root = self.find(v);
        match self.slots.view(root.0 as usize) {
            SlotView::Root(Content::Structure(FlatTy::App(name, _)), _) => Some(name),
            SlotView::Frozen(frozen, _) => match frozen.at().head() {
                Head::App(name) => Some(name),
                _ => None,
            },
            _ => None,
        }
    }

    /// An application's name and its last argument, read in place: a frozen
    /// node is read from its descriptor and a record is never copied (#350
    /// C3b). `None` for any other content.
    pub(crate) fn app_last_arg(&mut self, v: TyVarId) -> Option<(Name, TyVarId)> {
        let root = self.find(v);
        // As `content`: a reader that takes child IDs out revokes first.
        self.revoke_accessor_owner(root);
        match self.slots.view(root.0 as usize) {
            SlotView::Root(Content::Structure(FlatTy::App(name, args)), _) => {
                args.last().map(|l| (name.clone(), *l))
            }
            SlotView::Frozen(frozen, _) => match frozen.at().head() {
                Head::App(name) => {
                    let at = frozen.at();
                    let n = at.arity();
                    (n > 0).then(|| (name.clone(), frozen.id(at.child(n - 1))))
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// Overwrite a root's content with no checks — builds the cyclic graphs
    /// the read-back tests need (the unifier only makes them through paths
    /// that are hard to drive from a test).
    #[cfg(test)]
    pub(crate) fn set_content_for_test(&mut self, v: TyVarId, content: Content) {
        // A raw rewrite can change any type (#350 C3b).
        self.mark_ground_stale();
        self.set_content(v, content);
    }

    /// Which of the three cases [`Self::unify_vars`] splits on a ROOT's
    /// content falls in, read in place (no copy of the content).
    fn kind(&self, root: TyVarId) -> Kind {
        match self.slots.view(root.0 as usize) {
            SlotView::Root(Content::Error, _) => Kind::Error,
            SlotView::Root(Content::Flex, _) | SlotView::Link(_) => Kind::Flex,
            SlotView::Root(..) | SlotView::Frozen(..) => Kind::Other,
        }
    }

    /// Move a ROOT's content out, leaving `Flex` behind. Only for a root that
    /// [`Self::union`] overwrites next, before anything reads it.
    fn take_content(&mut self, root: TyVarId) -> Content {
        self.revoke_accessor_root(root);
        self.materialize_ground(root);
        match self.slots.get_mut(root.0 as usize) {
            Slot::Root { content, .. } => std::mem::replace(content, Content::Flex),
            Slot::Link(_) => Content::Flex,
            Slot::Frozen { .. } => unreachable!("take_content materialized root"),
        }
    }

    /// The two Flex/Other arms move a private representation payload.
    /// Do not public-content thaw an entire constructor tail before occurs.
    fn take_payload(&mut self, root: TyVarId) -> RootPayload {
        self.revoke_accessor_root(root);
        let rank = self.rank(root);
        // The emptied root keeps its bound: the union next reads it.
        let hi = self.slots.hi_at(root.0 as usize);
        match std::mem::replace(
            self.slots.get_mut(root.0 as usize),
            Slot::Root {
                content: Content::Flex,
                rank,
                hi,
            },
        ) {
            // A settled structure's children are all at or below its bound
            // (#350 C11): the bind takes the bound and reads no child.
            Slot::Root {
                content: content @ Content::Structure(_),
                ..
            } if !self.lazy_roots.is_open(root) => RootPayload::Settled(content, hi, [None; 2]),
            Slot::Root { content, .. } => RootPayload::Ordinary(content),
            Slot::Frozen { frozen, .. } => RootPayload::Frozen(frozen),
            Slot::Link(_) => unreachable!("take root payload"),
        }
    }

    fn set_content(&mut self, v: TyVarId, content: Content) {
        self.note_raw_children(&content);
        self.expose_ground_children(&content);
        self.revoke_accessor_owner(v);
        self.revoke_accessor_root(v);
        self.revoke_accessor_children(&content);
        self.set_moved_record_content(v, content);
    }

    /// Only the direct fresh Access path uses this: move already-published
    /// fields plus its new fresh value/rest, with no new raw row aliases.
    fn set_moved_record_content(&mut self, v: TyVarId, content: Content) {
        self.revoke_accessor_owner(v);
        self.revoke_accessor_root(v);
        let r = self.find(v);
        let rank = self.rank(r);
        self.write_slot(
            r,
            Slot::Root {
                content,
                rank,
                hi: 0,
            },
        );
    }

    /// `union` by rank, carrying merged content (`UnionFind.hs:106`).
    fn union(&mut self, a: TyVarId, b: TyVarId, content: Content) {
        self.revoke_accessor_owner(a);
        self.revoke_accessor_owner(b);
        self.union_moved_content(a, b, content);
    }

    /// The two Flex/Structure arms call this immediately after take_content:
    /// the same edge moves within one logical class, without an owned copy or
    /// intervening callback. Other union callers revoke owners first.
    fn union_moved_content(&mut self, a: TyVarId, b: TyVarId, content: Content) {
        self.union_moved_payload(a, b, RootPayload::Ordinary(content));
    }
    fn union_moved_payload(&mut self, a: TyVarId, b: TyVarId, payload: RootPayload) {
        self.revoke_accessor_root(a);
        self.revoke_accessor_root(b);
        let (ra, rb) = (self.find(a), self.find(b));
        if ra == rb {
            let rank = self.rank(ra);
            match payload {
                RootPayload::Ordinary(content) | RootPayload::Settled(content, ..) => {
                    self.set_content(ra, content)
                }
                RootPayload::Frozen(frozen) => self.write_slot(ra, Slot::Frozen { frozen, rank }),
            }
            return;
        }
        let (rank_a, rank_b) = (self.rank(ra), self.rank(rb));
        let (root, child, mut rank) = if rank_a >= rank_b {
            (ra, rb, rank_a)
        } else {
            (rb, ra, rank_b)
        };
        if rank_a == rank_b {
            rank += 1;
        }
        // The root's old content is replaced next: only its bound falls here.
        let lazy = std::mem::replace(&mut self.settle_deferred, true);
        self.write_slot(child, Slot::Link(root));
        self.settle_deferred = lazy;
        let (slot, known) = match payload {
            RootPayload::Ordinary(content) => (
                Slot::Root {
                    content,
                    rank,
                    hi: 0,
                },
                None,
            ),
            RootPayload::Settled(content, k, extra) => (
                Slot::Root {
                    content,
                    rank,
                    hi: 0,
                },
                Some((k, extra)),
            ),
            RootPayload::Frozen(frozen) => (Slot::Frozen { frozen, rank }, None),
        };
        self.write_slot_known(root, slot, known);
    }

    /// [`Self::union`] of two structures whose children the caller unifies
    /// next, pair by pair (#350 C3b). The merged class takes the smaller
    /// bound of the two, and the kept content's children are not lowered to
    /// it here: the pairwise unify makes each child class no higher than
    /// both of its sides, and [`Self::settle_hi`] after it lowers any that
    /// is not. A failed child unify turns the bounds off. So a fresh
    /// variable of the kept side keeps its level while its partner is bound
    /// to it, and the occurs check of that bind stops at once.
    ///
    /// The merged root is open in [`Self::lazy_roots`] until the matching
    /// [`Self::settle_lazy`] (the returned token): a bind that moves its
    /// content reads the children, as it must while they may be above it.
    fn union_lazy(&mut self, a: TyVarId, b: TyVarId, content: Content) -> usize {
        let lazy = std::mem::replace(&mut self.settle_deferred, true);
        self.union(a, b, content);
        self.settle_deferred = lazy;
        let r = self.find(a);
        self.lazy_roots.push(r)
    }

    /// The end of a [`Self::union_lazy`]: lower the kept content's children
    /// to the class's bound, and close its entry in [`Self::lazy_roots`].
    fn settle_lazy(&mut self, a: TyVarId, token: usize) {
        let r = self.find(a);
        self.settle_hi(r);
        self.lazy_roots.close(token);
    }

    // ---- occurs check (Occurs.hs) ---------------------------------------

    /// Does `target`'s representative appear inside the structure reachable
    /// from `v` (other than at `v == target`)? Gates the Flex↔Structure merge
    /// that would otherwise build an infinite type.
    ///
    /// A reachability question, so the walk order does not matter: it runs on
    /// an explicit stack and reads each node's children in place (no copy of a
    /// record's field map per node, no recursion depth bound by the type's).
    ///
    /// The visited set and the stack are the reused [`OccursScratch`]: a mark
    /// per variable, valid for one call through the epoch. The walk visits
    /// the same nodes in the same order as a fresh set per call would.
    ///
    /// **Occurs bounds (#350 C3b).** Each root carries a bound `hi`
    /// ([`Slot::Root`]): a variable's level (its ID when born, lowered when
    /// it joins an older class) and, for a structure, a bound no less than
    /// that of each class it points to ([`Self::write_slot`] keeps this on
    /// every write). So every class reachable from a class has a bound no
    /// higher than its own, and a class whose bound is below the target's
    /// cannot reach the target: the walk does not enter it. Binding a fresh
    /// variable to an older structure (each `|> Codec.field` step binding
    /// the rest of a constructor's arrow chain) so stops at the first node
    /// instead of walking the chain. The bounds are used only while the
    /// store is clean (a frozen node holds no variable, bound 0) and no
    /// unify has failed ([`Self::hi_broken`]); else the whole class is
    /// walked, as before. A debug build checks each pruned answer against
    /// the whole walk.
    fn occurs(&mut self, v: TyVarId, target: TyVarId) -> bool {
        let target = self.find(target);
        let prune = self.prunes_occurs();
        let target_hi = self.slots.hi_at(target.0 as usize);
        let mut pruned = false;
        let mut sc = std::mem::take(&mut self.occurs_scratch);
        sc.epoch = sc.epoch.wrapping_add(1);
        if sc.epoch == 0 {
            // The epoch wrapped: old marks could equal a new one.
            sc.mark.iter_mut().for_each(|m| *m = 0);
            sc.mark_thawed.iter_mut().for_each(|m| *m = 0);
            sc.epoch = 1;
        }
        // The walk allocates no variable. A `find` may still thaw a virtual
        // ID of a frozen range (a new stored slot), so a mark past the end
        // grows the marks.
        if sc.mark.len() < self.slots.dense.len() {
            sc.mark.resize(self.slots.dense.len(), 0);
        }
        sc.stack.clear();
        sc.stack.push(v);
        let mut found = false;
        let mut steps = 0u64;
        while let Some(x) = sc.stack.pop() {
            crate::counters::OCCURS_NODES.bump();
            steps += 1;
            #[cfg(test)]
            {
                self.occurs_steps += 1;
            }
            let r = self.find(x);
            if r == target {
                found = true;
                break;
            }
            if prune && self.slots.hi_at(r.0 as usize) < target_hi {
                pruned = true;
                continue;
            }
            // A frozen node holds no variable while the store is clean: it has
            // no children to walk. A stale store walks them (see
            // `ground_stale`); an unwritten virtual ID is reached only
            // through its one parent, so it needs no mark.
            if !self.ground_stale {
                if let SlotView::Frozen(..) = self.slots.view(r.0 as usize) {
                    continue;
                }
            }
            let mark = match self.slots.mark_at(r.0 as usize) {
                None => {
                    if let SlotView::Frozen(f, _) = self.slots.view(r.0 as usize) {
                        sc.stack.extend(f.child_ids());
                    }
                    continue;
                }
                Some(MarkAt::Dense(d)) => {
                    if sc.mark.len() <= d {
                        sc.mark.resize(d + 1, 0);
                    }
                    &mut sc.mark[d]
                }
                Some(MarkAt::Thawed(t)) => {
                    if sc.mark_thawed.len() <= t {
                        sc.mark_thawed.resize(t + 1, 0);
                    }
                    &mut sc.mark_thawed[t]
                }
            };
            if *mark == sc.epoch {
                continue;
            }
            *mark = sc.epoch;
            if let SlotView::Frozen(f, _) = self.slots.view(r.0 as usize) {
                sc.stack.extend(f.child_ids());
            }
            if let SlotView::Root(Content::Structure(ft), _) = self.slots.view(r.0 as usize) {
                match ft {
                    FlatTy::App(_, args) => sc.stack.extend(args.iter().copied()),
                    FlatTy::Fun(a, b) => sc.stack.extend([*a, *b]),
                    FlatTy::Record(fs, e) => {
                        sc.stack.extend(fs.values().copied());
                        sc.stack.extend(e.iter().copied());
                    }
                    FlatTy::Tuple(xs) => sc.stack.extend(xs.iter().copied()),
                    FlatTy::Unit => {}
                }
            }
        }
        self.occurs_scratch = sc;
        if steps > crate::counters::OCCURS_WIDE_WALK {
            crate::counters::OCCURS_WIDE_NODES.add(steps);
        }
        #[cfg(debug_assertions)]
        if pruned && !found {
            assert!(
                !self.reaches_unpruned(v, target),
                "occurs bounds pruned a path from {v:?} to {target:?} (#350 C3b)"
            );
        }
        #[cfg(not(debug_assertions))]
        let _ = pruned;
        found
    }

    /// May [`Self::occurs`] prune by the bounds?
    fn prunes_occurs(&self) -> bool {
        #[cfg(test)]
        if FORCE_NO_OCCURS_PRUNE.with(|f| f.get()) {
            return false;
        }
        !self.hi_broken && !self.ground_stale && !self.unproven_raw_edge
    }

    /// The occurs walk without the bounds, reading only (debug builds): the
    /// oracle of each pruned answer. A frozen node is a leaf, as in the
    /// pruning walk, which runs only on a clean store.
    #[cfg(debug_assertions)]
    fn reaches_unpruned(&self, v: TyVarId, target: TyVarId) -> bool {
        let mut seen: rustc_hash::FxHashSet<u32> = Default::default();
        let mut stack = vec![v];
        while let Some(x) = stack.pop() {
            if !self.slots.is_live_id(x) {
                continue;
            }
            let r = self.merged_root(x);
            if r == target {
                return true;
            }
            if !seen.insert(r.0) {
                continue;
            }
            if let SlotView::Root(Content::Structure(ft), _) = self.slots.view(r.0 as usize) {
                stack.extend(flat_children(ft));
            }
        }
        false
    }

    // ---- unification (Unify.hs actuallyUnify) ---------------------------

    /// Unify `a` and `b`. Returns `Err(Mismatch)` on a genuine clash — the
    /// caller records a diagnostic and commits both vars to `Error` (L7).
    ///
    /// A curried function type is as deep as its arity (a record constructor
    /// with one argument per field), so the recursion through [`Self::unify_flat`]
    /// grows the stack on demand ([`base::ensure_stack`]).
    pub fn unify(&mut self, a: TyVarId, b: TyVarId) -> Result<(), Mismatch> {
        if self.unify_depth == 0 && !self.layout_misses.0.is_empty() {
            self.layout_misses.0.clear();
        }
        self.unify_depth += 1;
        let out = base::ensure_stack(|| self.unify_vars(a, b));
        self.unify_depth -= 1;
        if out.is_err() {
            // A failed unify may leave a class half merged (#350 C3b), and
            // a lazy union's kept content above its class's bound.
            self.mark_ground_stale();
            self.hi_broken = true;
        }
        out
    }

    /// Original pipeline allocation order, completed before b can escape.
    /// Scalar entry validation is eligibility ONLY: malformed roots follow
    /// ordinary allocation/unify/panic ordering, never eager refusal.
    pub(crate) fn unify_application(
        &mut self,
        function: TyVarId,
        argument: TyVarId,
    ) -> (TyVarId, Result<(), Mismatch>) {
        let eligible = !self.unproven_raw_edge
            && self.slots.is_live_id(function)
            && self.slots.is_live_id(argument);
        let result = self.fresh_flex();
        let wrapper = self.fresh(Content::Structure(FlatTy::Fun(argument, result)));
        let answer = if eligible && !self.unproven_raw_edge {
            base::ensure_stack(|| self.unify_owned_application(function, wrapper, result))
        } else {
            self.unify(function, wrapper)
        };
        (result, answer)
    }

    fn unify_owned_application(
        &mut self,
        function: TyVarId,
        wrapper: TyVarId,
        result: TyVarId,
    ) -> Result<(), Mismatch> {
        // Same initial metadata revocation/find order as ordinary unify_vars.
        self.revoke_accessor_root(function);
        self.revoke_accessor_root(wrapper);
        let ra = self.find(function);
        let rb = self.find(wrapper);
        if ra == rb {
            return self.unify(function, wrapper);
        }
        let is_fun = match self.slots.view(ra.0 as usize) {
            SlotView::Root(Content::Structure(FlatTy::Fun(..)), _) => true,
            SlotView::Frozen(frozen, _) => {
                matches!(frozen.at().head(), Head::Fun)
            }
            _ => false,
        };
        if !is_fun {
            return self.unify(function, wrapper);
        }
        // content materialises at most one level. The expected wrapper's
        // only b edge remains local and is removed by f1 publication below.
        let Content::Structure(f1 @ FlatTy::Fun(..)) = self.content(ra) else {
            unreachable!()
        };
        let Content::Structure(f2 @ FlatTy::Fun(_, r2)) = self.content(rb) else {
            unreachable!()
        };
        if r2 != result
            || rb != wrapper
            || !matches!(
                self.slots.view(result.0 as usize),
                SlotView::Root(Content::Flex, 0)
            )
        {
            return self.unify(function, wrapper);
        }
        self.unify_function_pair(ra, rb, f1, f2, Some(OwnedApplicationResult { result }))
    }

    /// Consume the local permit before any return binding. It is valid only
    /// for the untouched literal b after the top wrapper lost its sole edge;
    /// history denial guarantees no old graph could have predicted that ID.
    fn unify_owned_result(
        &mut self,
        value: TyVarId,
        result: TyVarId,
        permit: OwnedApplicationResult,
    ) -> Result<(), Mismatch> {
        if permit.result != result
            || self.unproven_raw_edge
            || !matches!(
                self.slots.view(result.0 as usize),
                SlotView::Root(Content::Flex, 0)
            )
        {
            return self.unify(value, result);
        }
        self.revoke_accessor_root(value);
        self.revoke_accessor_root(result);
        let ra = self.find(value);
        let rb = self.find(result);
        if ra != rb
            && rb == result
            && matches!(
                self.slots.view(rb.0 as usize),
                SlotView::Root(Content::Flex, 0)
            )
            && matches!(self.kind(ra), Kind::Other)
        {
            // Exactly the original Other/Flex move, minus its impossible
            // occurs search. No type content or logical allocation is elided.
            let payload = self.take_payload(ra);
            self.union_moved_payload(ra, rb, payload);
            Ok(())
        } else {
            self.unify(value, result)
        }
    }

    /// Shared with the unchanged ordinary Fun branch. f1 is published BEFORE
    /// contravariant parameters; their failure precedes all result binding.
    fn unify_function_pair(
        &mut self,
        ra: TyVarId,
        rb: TyVarId,
        f1: FlatTy,
        f2: FlatTy,
        owned: Option<OwnedApplicationResult>,
    ) -> Result<(), Mismatch> {
        let (FlatTy::Fun(a1, r1), FlatTy::Fun(a2, r2)) = (&f1, &f2) else {
            unreachable!()
        };
        let (a1, r1, a2, r2) = (*a1, *r1, *a2, *r2);
        let token = self.union_lazy(ra, rb, Content::Structure(f1));
        self.contravariant = !self.contravariant;
        let params = self.unify(a1, a2);
        self.contravariant = !self.contravariant;
        params?;
        match owned {
            Some(permit) if permit.result == r2 => self.unify_owned_result(r1, r2, permit)?,
            _ => self.unify(r1, r2)?,
        }
        self.settle_lazy(ra, token);
        Ok(())
    }

    fn unify_vars(&mut self, a: TyVarId, b: TyVarId) -> Result<(), Mismatch> {
        self.revoke_accessor_root(a);
        self.revoke_accessor_root(b);
        let ra = self.find(a);
        let rb = self.find(b);
        if ra == rb {
            return Ok(());
        }
        // The `Error` and `Flex` cases need no copy of either side: they read
        // the two contents by kind only, and a `Flex` side's partner content
        // MOVES into the merged root (`union` overwrites both slots, so the
        // emptied one is never read). Binding a variable to a large record
        // used to clone the record's field map, and the same map again for
        // the `Flex` side's copy of nothing.
        match (self.kind(ra), self.kind(rb)) {
            (Kind::Error, _) | (_, Kind::Error) => {
                // The other class becomes `Error` (#350 C3b).
                self.mark_ground_stale();
                self.union(ra, rb, Content::Error);
                return Ok(());
            }
            (Kind::Flex, Kind::Flex) => {
                self.union(ra, rb, Content::Flex);
                return Ok(());
            }
            (Kind::Flex, Kind::Other) => {
                if self.occurs(rb, ra) {
                    return self.infinite(ra, rb);
                }
                let other = self.take_payload(rb);
                self.union_moved_payload(ra, rb, other);
                return Ok(());
            }
            (Kind::Other, Kind::Flex) => {
                if self.occurs(ra, rb) {
                    return self.infinite(ra, rb);
                }
                let other = self.take_payload(ra);
                self.union_moved_payload(ra, rb, other);
                return Ok(());
            }
            (Kind::Other, Kind::Other) => {}
        }
        // Two equal ground sub-trees: link the roots (#350 1c).
        if self.link_equal_ground(ra, rb) {
            return Ok(());
        }
        // Consume before generic owned Record copies revoke the authority.
        if let Some(result) = self.unify_consumable_accessor_record(ra, rb) {
            return result;
        }
        // An open record against a frozen closed record (#350 C3b).
        if let Some(result) = self.unify_frozen_with_open_record(ra, rb) {
            return result;
        }
        // A frozen node met by a structure that is not frozen (a record
        // built by an update, a node read one level), a bounded variable, or
        // a frozen node it could not be linked to: when they unify, the class
        // is that ground type again, so its root takes the frozen payload
        // back (#350 C3b). The next unify of the class with an equal
        // frozen node is then a link, and read-back and the occurs check
        // read it whole, not one field at a time.
        let refreeze = if self.trusts_ground() {
            match (
                self.slots.view(ra.0 as usize),
                self.slots.view(rb.0 as usize),
            ) {
                (SlotView::Frozen(f, _), _) | (_, SlotView::Frozen(f, _)) => Some(f.to_ref()),
                _ => None,
            }
        } else {
            None
        };
        let out = self.unify_general(ra, rb);
        if let (Some(frozen), Ok(())) = (refreeze, &out) {
            if self.trusts_ground() {
                let r = self.root_raw(ra);
                let rank = self.rank(r);
                self.write_slot(r, Slot::Frozen { frozen, rank });
                crate::counters::UF_GROUND_REFROZEN.bump();
            }
        }
        out
    }

    /// The arms of [`Self::unify_vars`] for two roots that are neither
    /// `Error` nor `Flex` and not two equal ground sub-trees.
    fn unify_general(&mut self, ra: TyVarId, rb: TyVarId) -> Result<(), Mismatch> {
        // Both sides are rigid, bounded or structured: the arms below consume
        // owned copies (`unify_flat` / `satisfy` may read either root while
        // they run, so neither can be emptied first).
        let ca = self.content(ra);
        let cb = self.content(rb);
        match (ca, cb) {
            (Content::Error, _) | (_, Content::Error) | (Content::Flex, _) | (_, Content::Flex) => {
                unreachable!("Error and Flex roots are decided above")
            }
            // Two skolems unify only when they are the SAME quantifier
            // (`identity : a -> a` — the body's `x` and the declared result are
            // the same rigid `a`). Distinct skolems clash: the body makes two
            // variables one type (`coerce : a -> b; coerce x = x`). Every
            // quantifier of a top-level annotation is a skolem (v0.29.2).
            (Content::Rigid(n1), Content::Rigid(n2)) => {
                if n1 == n2 {
                    self.union(ra, rb, Content::Rigid(n1));
                    Ok(())
                } else {
                    Err(Mismatch::new(rigid_pair_message(n1.as_str(), n2.as_str())))
                }
            }
            // A skolem vs a BOUNDED flex (v0.27.0 qualified bounds): legal when
            // the skolem's own name carries the bound (`comparable` against
            // `<`), or when the only missing bound is `Encodable`, which the
            // checker infers and adds to the exported scheme. A missing
            // `Comparable`/`Number`/`Appendable` is Elm's "the annotation is
            // too general" error, worded with the fix.
            (Content::Rigid(n), Content::FlexSuper(s))
            | (Content::FlexSuper(s), Content::Rigid(n)) => {
                let have = SuperType::from_var_name(n.as_str()).unwrap_or_default();
                // An integer literal stands for a `number` variable (Elm's
                // rule). Against any other variable it is the `Int` it always
                // was, so the refusal names `Int`.
                if s.has(SuperType::IntLit) && !have.has(SuperType::Number) {
                    self.default_int_literal(ra);
                    self.default_int_literal(rb);
                    return self.unify_vars(ra, rb);
                }
                let s = s.minus(SuperType::IntLit);
                // A type variable given to a Go interface slot is left to the
                // wrapper's run-time assertion (`ffi_iface`): not a bound the
                // annotation must name.
                let missing = s.closure().minus(have.closure()).minus(SuperType::GoValue);
                if missing.is_empty() {
                    self.union(ra, rb, Content::Rigid(n));
                    Ok(())
                } else if missing == SuperType::Encodable {
                    self.rigid_needs.push((n.clone(), missing));
                    self.union(ra, rb, Content::Rigid(n));
                    Ok(())
                } else {
                    // Refused at the end of the definition, unless a clearer
                    // error (the body pins the variable to a type) comes first.
                    if missing.has(SuperType::Encodable) {
                        self.rigid_needs.push((n.clone(), SuperType::Encodable));
                    }
                    self.rigid_missing
                        .push((n.clone(), missing.minus(SuperType::Encodable)));
                    self.union(ra, rb, Content::Rigid(n));
                    Ok(())
                }
            }
            // A skolem vs ANYTHING concrete (Structure / FlexSuper) is a clash:
            // the body forced the declared quantifier to a specific type, so the
            // annotation is strictly more general than the body (audit #5/#6).
            // NOTE: this sits AFTER the Flex arms so a rigid still BINDS a plain
            // flex (the body may keep the quantifier polymorphic).
            (Content::Rigid(n), _) | (_, Content::Rigid(n)) => {
                let other = if matches!(self.content(ra), Content::Rigid(_)) {
                    rb
                } else {
                    ra
                };
                let shown = self.describe_advice(other);
                Err(Mismatch::new(rigid_concrete_message(n.as_str(), &shown)))
            }
            (Content::FlexSuper(s1), Content::FlexSuper(s2)) => {
                let s = s1.union(s2).closure();
                if s.is_satisfiable() {
                    self.union(ra, rb, Content::FlexSuper(s));
                    Ok(())
                } else if s.has(SuperType::IntLit) {
                    // A literal meets a bound no number has: it is the `Int`
                    // it always was, and the refusal names `Int`.
                    self.default_int_literal(ra);
                    self.default_int_literal(rb);
                    self.unify_vars(ra, rb)
                } else if s.has(SuperType::GoValue) {
                    Err(Mismatch::new(go_value_failure(
                        "a value that must be a number, appendable or comparable",
                    )))
                } else {
                    Err(Mismatch::new(
                        "no type is both a number and appendable (`++` needs a `String` or a `List`, \
                         arithmetic needs an `Int` or a `Float`)",
                    ))
                }
            }
            // Lowering only: an annotation's `number` variable absorbs the
            // `Int` of a literal and binds like a plain variable otherwise.
            (Content::FlexSuper(s), Content::Structure(ft))
            | (Content::Structure(ft), Content::FlexSuper(s))
                if s.has(SuperType::NumVar) =>
            {
                let is_int =
                    matches!(&ft, FlatTy::App(n, a) if n.as_str() == "Int" && a.is_empty());
                if is_int {
                    // The `Int` class reads back as `number` (#350 C3b).
                    self.mark_ground_stale();
                    self.union(ra, rb, Content::FlexSuper(s));
                } else {
                    self.union(ra, rb, Content::Structure(ft));
                }
                Ok(())
            }
            // A literal meets a concrete type: it is an `Int`, and the
            // structural unify words any clash exactly as it always did.
            (Content::FlexSuper(s), Content::Structure(_))
            | (Content::Structure(_), Content::FlexSuper(s))
                if s.has(SuperType::IntLit) =>
            {
                self.default_int_literal(ra);
                self.default_int_literal(rb);
                self.unify_vars(ra, rb)
            }
            (Content::FlexSuper(s), Content::Structure(ft))
            | (Content::Structure(ft), Content::FlexSuper(s)) => self.satisfy(ra, rb, s, ft),
            (Content::Structure(f1), Content::Structure(f2)) => self.unify_flat(ra, rb, f1, f2),
        }
    }

    /// A new root holding `frozen` (a partial record view, #350 C3b): one
    /// ID, as `fresh` of the same record content allocates.
    fn fresh_frozen(&mut self, frozen: FrozenRef) -> TyVarId {
        assert!(
            self.slots.len() <= u32::MAX as usize,
            "type-variable ID limit exceeded"
        );
        let id = TyVarId(self.slots.len() as u32);
        self.slots.push(Slot::Frozen { frozen, rank: 0 });
        id
    }

    /// After a failed unify, the merged root of a fast path that kept a
    /// frozen record (`frozen`) as the class's payload gets the record map
    /// the general path would have left there: the frozen record's fields,
    /// with `over` in place of the matching ones. Only while the root still
    /// holds that payload (a nested write since then is kept).
    fn unfreeze_merged(&mut self, at: TyVarId, frozen: &FrozenRef, over: BTreeMap<Name, TyVarId>) {
        let r = self.root_raw(at);
        let same = matches!(self.slots.view(r.0 as usize), SlotView::Frozen(f, _)
            if f.origin == frozen.origin && f.node == frozen.node && !f.is_partial());
        if !same {
            return;
        }
        let Content::Structure(FlatTy::Record(mut all, ext)) = frozen.view().content() else {
            unreachable!("a frozen record reads as a record")
        };
        crate::counters::RECORD_CLONES.add(all.len() as u64);
        all.extend(over);
        let rank = self.rank(r);
        self.write_slot(
            r,
            Slot::Root {
                content: Content::Structure(FlatTy::Record(all, ext)),
                rank,
                hi: 0,
            },
        );
    }

    /// An open record `{ fs | row }` against a frozen closed record in clean
    /// mode (#350 C3b): the general path, without reading the frozen record
    /// into a map. The class keeps the frozen node; each field of `fs` is
    /// unified with the record's field of that name, in name order, as the
    /// general path pairs them; and `row`, a plain variable, is bound to a
    /// partial view of the record without `fs` (one new ID, as the general
    /// path's record of the remaining fields). So binding `{ r | session }`
    /// to a frozen `Model` costs the fields of the open side, not the
    /// fields of `Model`. `None` (nothing done) when a field of `fs` is not
    /// in the record, the row is not a plain variable, or either side is
    /// anything else: the general path decides.
    fn unify_frozen_with_open_record(
        &mut self,
        ra: TyVarId,
        rb: TyVarId,
    ) -> Option<Result<(), Mismatch>> {
        if self.unproven_raw_edge || !self.trusts_ground() {
            return None;
        }
        let is_record =
            |f: &FrozenView<'_>| !f.is_partial() && matches!(f.at().head(), Head::Record(_));
        let frozen_is_a = match (
            self.slots.view(ra.0 as usize),
            self.slots.view(rb.0 as usize),
        ) {
            (
                SlotView::Frozen(f, _),
                SlotView::Root(Content::Structure(FlatTy::Record(_, Some(_))), _),
            ) if is_record(&f) => true,
            (
                SlotView::Root(Content::Structure(FlatTy::Record(_, Some(_))), _),
                SlotView::Frozen(f, _),
            ) if is_record(&f) => false,
            _ => return None,
        };
        let (fr, open) = if frozen_is_a { (ra, rb) } else { (rb, ra) };
        let SlotView::Root(Content::Structure(FlatTy::Record(fields, Some(row))), _) =
            self.slots.view(open.0 as usize)
        else {
            unreachable!("matched above")
        };
        let row = *row;
        let row_root = self.root_raw(row);
        if row_root == open
            || row_root == fr
            || !matches!(
                self.slots.view(row_root.0 as usize),
                SlotView::Root(Content::Flex, _)
            )
        {
            return None;
        }
        let SlotView::Frozen(f, _) = self.slots.view(fr.0 as usize) else {
            unreachable!("matched above")
        };
        let mut pairs = Vec::with_capacity(fields.len());
        let mut positions = Vec::with_capacity(fields.len());
        for (name, &v) in fields {
            let (fid, i) = f.record_field(name)?;
            pairs.push(if frozen_is_a { (fid, v) } else { (v, fid) });
            positions.push(i as u32);
        }
        let width = f.record_width();
        let frozen = f.to_ref();
        positions.sort_unstable();
        let partial = (width > fields.len()).then(|| f.without(positions));
        let over: BTreeMap<Name, TyVarId> = if frozen_is_a {
            BTreeMap::new()
        } else {
            fields.clone()
        };
        let values: Vec<TyVarId> = fields.values().copied().collect();
        // The general path's reads, in its order: both contents (each
        // revokes its owner), the open side's row, its field values.
        self.revoke_accessor_owner(ra);
        self.revoke_accessor_owner(rb);
        self.revoke_accessor_root(row);
        for v in values {
            self.expose_ground_id(v);
        }
        let row = self.find(row);
        self.revoke_accessor_root(row);
        crate::counters::RECORD_COMPARES.add(pairs.len() as u64);
        self.union_moved_payload(ra, rb, RootPayload::Frozen(frozen.clone()));
        for (a, b) in pairs {
            if let Err(error) = self.unify(a, b) {
                self.unfreeze_merged(ra, &frozen, over);
                return Some(Err(error));
            }
        }
        if let Some(partial) = partial {
            let rest = self.fresh_frozen(partial);
            let _ = self.unify(row, rest);
        }
        Some(Ok(()))
    }

    /// A bounded variable meets a concrete shape (`superMatches`, `Unify.hs:529`,
    /// made structural in v0.27.0). Containers pass the bound to their
    /// elements (a list is comparable when its elements are), so the check is
    /// complete for every shape the unifier can see. A nominal type other than
    /// the builtins, and a record (whose row is known closed only after
    /// solving), are recorded in [`UnionFind::pending`] for the checker.
    fn satisfy(
        &mut self,
        ra: TyVarId,
        rb: TyVarId,
        s: SuperType,
        ft: FlatTy,
    ) -> Result<(), Mismatch> {
        let s = s.closure();
        // A Go value: only a `go@` type (or a weak variable, one fixed type
        // chosen elsewhere) passes; every Sky shape fails. Any other bound on
        // the same variable is then decided as usual.
        if s.has(SuperType::GoValue) {
            let go = matches!(&ft, FlatTy::App(n, _)
                if crate::nominal::is_go_type(n.as_str())
                    || n.as_str().starts_with(crate::variance::WEAK_PREFIX));
            if !go {
                let what = self.describe_flat(&ft, 0);
                let shown = match &ft {
                    FlatTy::Fun(..) => format!("a function (`{what}`)"),
                    FlatTy::Record(..) => "a record".to_string(),
                    _ => format!("a Sky `{what}`"),
                };
                return Err(Mismatch::new(go_value_failure(&shown)));
            }
            let rest = s.minus(SuperType::GoValue);
            if rest.is_empty() {
                self.union(ra, rb, Content::Structure(ft));
                return Ok(());
            }
            return self.satisfy(ra, rb, rest, ft);
        }
        let elems = s.for_elements();
        let num = s.has(SuperType::Number);
        let app = s.has(SuperType::Appendable);
        let fail = |this: &mut Self, ft: &FlatTy| -> Result<(), Mismatch> {
            let what = this.describe_flat(ft, 0);
            Err(Mismatch::new(bound_failure(s, &what, ft)))
        };
        // Which children must carry `elems`, and whether the node itself is a
        // pending (nominal / record) obligation.
        let (children, pend): (Vec<TyVarId>, bool) = match &ft {
            FlatTy::Fun(..) => return fail(self, &ft),
            FlatTy::Unit => {
                if num || app {
                    return fail(self, &ft);
                }
                (Vec::new(), false)
            }
            FlatTy::Tuple(xs) => {
                if num || app {
                    return fail(self, &ft);
                }
                (xs.clone(), false)
            }
            FlatTy::Record(fs, _) => {
                if num || app {
                    return fail(self, &ft);
                }
                (fs.values().copied().collect(), true)
            }
            FlatTy::App(n, args) => match (n.as_str(), args.len()) {
                ("Int" | "Float", 0) => {
                    if app {
                        return fail(self, &ft);
                    }
                    (Vec::new(), false)
                }
                ("String", 0) => {
                    if num {
                        return fail(self, &ft);
                    }
                    (Vec::new(), false)
                }
                ("Char" | "Bool", 0) => {
                    if num || app {
                        return fail(self, &ft);
                    }
                    (Vec::new(), false)
                }
                ("List", 1) => {
                    if num {
                        return fail(self, &ft);
                    }
                    (args.clone(), false)
                }
                ("Maybe", 1) | ("Result", 2) => {
                    if num || app {
                        return fail(self, &ft);
                    }
                    (args.clone(), false)
                }
                // A `Dict` or a `Set` has no order (Elm's rule); both encode.
                ("Dict", 2) | ("Set", 1) => {
                    if num || app || s.has(SuperType::Comparable) {
                        return fail(self, &ft);
                    }
                    (args.clone(), false)
                }
                // A weak variable (C-2) is one fixed type chosen elsewhere.
                (w, _) if w.starts_with(crate::variance::WEAK_PREFIX) => (Vec::new(), false),
                _ => {
                    if num || app {
                        return fail(self, &ft);
                    }
                    (Vec::new(), true)
                }
            },
        };
        self.union(ra, rb, Content::Structure(ft));
        let root = self.find(ra);
        if pend && !elems.is_empty() {
            self.pending.push((elems, root));
        }
        if !elems.is_empty() {
            for c in children {
                let b = self.fresh(Content::FlexSuper(elems));
                self.unify(c, b)?;
            }
        }
        Ok(())
    }

    /// Turn an integer-literal variable ([`SuperType::IntLit`]) into the
    /// `Int` it is. A no-op on any other root. Its other bounds (`Number`,
    /// `Comparable`, `Encodable`) all hold for `Int`; a bound `Int` does not
    /// meet (`Appendable`, a Go value) fails the satisfiability check first,
    /// and the caller then refuses it against `Int`.
    pub(crate) fn default_int_literal(&mut self, v: TyVarId) {
        let r = self.find(v);
        let is_lit = matches!(
            self.slots.view(r.0 as usize),
            SlotView::Root(Content::FlexSuper(s), _) if s.has(SuperType::IntLit)
        );
        if is_lit {
            self.set_content(
                r,
                Content::Structure(FlatTy::App(Name::new("Int"), Vec::new())),
            );
        }
    }

    /// A validated local `number` annotation generalises its literal root as
    /// Number. Keep the bound, but remove the literal's default-to-Int marker
    /// before each call gets a fresh instance. Concrete Int results never
    /// enter this branch, and unannotated literals still default to Int.
    pub(crate) fn generalise_annotated_number_literal(&mut self, v: TyVarId) {
        let root = self.find(v);
        if let Content::FlexSuper(bound) = self.content(root) {
            if bound.has(SuperType::Number) && bound.has(SuperType::IntLit) {
                self.set_content(root, Content::FlexSuper(bound.minus(SuperType::IntLit)));
            }
        }
    }

    /// Default every integer literal that no rigid `number` variable
    /// absorbed to `Int`. Run at the end of a definition, before its types
    /// are read back.
    pub(crate) fn default_all_int_literals(&mut self) {
        for v in std::mem::take(&mut self.int_literals) {
            self.default_int_literal(v);
        }
    }

    /// Render `v` as a type the user can WRITE in an annotation (v0.29.2), for
    /// the "write `T` instead of `a`" advice. An unresolved variable gets a
    /// name of its own (`List x1`, not `List _`, which does not parse), a
    /// bounded one its bound (`number`), and a record its fields
    /// (`{ r1 | count : x1 }`, not `record`).
    pub(crate) fn describe_advice(&mut self, v: TyVarId) -> String {
        let mut names: HashMap<TyVarId, String> = HashMap::new();
        let mut counters = (0u32, 0u32);
        self.advice_var(v, 0, &mut names, &mut counters)
    }

    fn advice_var(
        &mut self,
        v: TyVarId,
        depth: u32,
        names: &mut HashMap<TyVarId, String>,
        counters: &mut (u32, u32),
    ) -> String {
        if depth > 8 {
            return "x0".to_string();
        }
        let r = self.find(v);
        match self.content(r) {
            Content::Rigid(n) => n.as_str().to_string(),
            Content::FlexSuper(s) if s.has(SuperType::IntLit) => "Int".to_string(),
            Content::FlexSuper(s) => names
                .entry(r)
                .or_insert_with(|| {
                    counters.0 += 1;
                    format!("{}{}", s.label(), counters.0)
                })
                .clone(),
            Content::Flex | Content::Error => names
                .entry(r)
                .or_insert_with(|| {
                    counters.0 += 1;
                    format!("x{}", counters.0)
                })
                .clone(),
            Content::Structure(ft) => {
                let paren = |s: String| {
                    if s.contains(' ') && !s.starts_with('{') && !s.starts_with('(') {
                        format!("({s})")
                    } else {
                        s
                    }
                };
                match ft {
                    FlatTy::App(n, args) => {
                        let head = crate::nominal::strip(n.as_str()).to_string();
                        let mut out = head;
                        for a in args {
                            let s = self.advice_var(a, depth + 1, names, counters);
                            out.push(' ');
                            out.push_str(&paren(s));
                        }
                        out
                    }
                    FlatTy::Fun(a, b) => {
                        let sa = self.advice_var(a, depth + 1, names, counters);
                        let sb = self.advice_var(b, depth + 1, names, counters);
                        let sa = if sa.contains("->") && !sa.starts_with('{') {
                            format!("({sa})")
                        } else {
                            sa
                        };
                        format!("{sa} -> {sb}")
                    }
                    FlatTy::Tuple(xs) => {
                        let parts: Vec<String> = xs
                            .into_iter()
                            .map(|x| self.advice_var(x, depth + 1, names, counters))
                            .collect();
                        format!("( {} )", parts.join(", "))
                    }
                    FlatTy::Unit => "()".to_string(),
                    FlatTy::Record(fs, ext) => {
                        let (fs, ext) = self.normalize_record(fs, ext);
                        let fields: Vec<String> = fs
                            .into_iter()
                            .map(|(k, t)| {
                                let s = self.advice_var(t, depth + 1, names, counters);
                                format!("{} : {s}", k.as_str())
                            })
                            .collect();
                        let row = ext.map(|e| {
                            let re = self.find(e);
                            match self.content(re) {
                                Content::Rigid(n) => n.as_str().to_string(),
                                _ => names
                                    .entry(re)
                                    .or_insert_with(|| {
                                        counters.1 += 1;
                                        format!("r{}", counters.1)
                                    })
                                    .clone(),
                            }
                        });
                        match (row, fields.is_empty()) {
                            (None, true) => "{}".to_string(),
                            (None, false) => format!("{{ {} }}", fields.join(", ")),
                            (Some(r), true) => format!("{{ {r} | }}"),
                            (Some(r), false) => format!("{{ {r} | {} }}", fields.join(", ")),
                        }
                    }
                }
            }
        }
    }

    /// Describe a variable for a bound diagnostic (`describe_var`, public to
    /// the checker's obligation pass).
    pub(crate) fn describe(&mut self, v: TyVarId) -> String {
        self.describe_var(v, 0)
    }

    fn infinite(&mut self, a: TyVarId, b: TyVarId) -> Result<(), Mismatch> {
        self.union(a, b, Content::Error);
        Err(Mismatch::new("infinite type (occurs check)"))
    }

    /// Render a resolved variable to a display string for diagnostics, walking
    /// the union-find so a nominal application shows its arguments (`Maybe Int`,
    /// not the head-only `Maybe`). Unresolved / flex vars render as `_`; nested
    /// multi-word applications parenthesise. Depth-bounded so a cyclic residue
    /// can't loop.
    fn describe_var(&mut self, v: TyVarId, depth: u32) -> String {
        if depth > 6 {
            return "…".to_string();
        }
        match self.content(v) {
            Content::Structure(ft) => self.describe_flat(&ft, depth),
            Content::Rigid(n) => n.as_str().to_string(),
            Content::Flex | Content::FlexSuper(_) | Content::Error => "_".to_string(),
        }
    }

    /// Like [`Self::describe_flat`] but keeps the module qualifier on the HEAD
    /// name. Used for one case only: a mismatch whose two sides share a base
    /// name, where the stripped form would read "`Shape` vs `Shape`" and the
    /// declaring module IS the error.
    fn describe_flat_qualified(&mut self, ft: &FlatTy, depth: u32) -> String {
        match ft {
            FlatTy::App(n, args) if args.is_empty() => n.as_str().to_string(),
            FlatTy::App(n, _) => {
                let bare = self.describe_flat(ft, depth);
                // Swap the (stripped) head for the qualified one, arguments
                // untouched — they are a separate question.
                let head = crate::nominal::strip(n.as_str());
                match bare.strip_prefix(head) {
                    Some(rest) => format!("{}{}", n.as_str(), rest),
                    None => bare,
                }
            }
            other => self.describe_flat(other, depth),
        }
    }

    fn describe_flat(&mut self, ft: &FlatTy, depth: u32) -> String {
        match ft {
            FlatTy::App(n, args) if args.is_empty() => {
                crate::nominal::strip(n.as_str()).to_string()
            }
            FlatTy::App(n, args) => {
                let parts: Vec<String> = args
                    .iter()
                    .map(|a| {
                        let s = self.describe_var(*a, depth + 1);
                        if s.contains(' ') {
                            format!("({s})")
                        } else {
                            s
                        }
                    })
                    .collect();
                format!("{} {}", crate::nominal::strip(n.as_str()), parts.join(" "))
            }
            FlatTy::Fun(a, r) => {
                let sa = self.describe_var(*a, depth + 1);
                let sr = self.describe_var(*r, depth + 1);
                format!("{sa} -> {sr}")
            }
            FlatTy::Tuple(xs) => {
                let parts: Vec<String> = xs
                    .iter()
                    .map(|x| self.describe_var(*x, depth + 1))
                    .collect();
                format!("({})", parts.join(", "))
            }
            FlatTy::Record(_, _) => "record".to_string(),
            FlatTy::Unit => "()".to_string(),
        }
    }

    fn unify_flat(
        &mut self,
        ra: TyVarId,
        rb: TyVarId,
        f1: FlatTy,
        f2: FlatTy,
    ) -> Result<(), Mismatch> {
        match (&f1, &f2) {
            (FlatTy::Unit, FlatTy::Unit) => {
                self.union(ra, rb, Content::Structure(FlatTy::Unit));
                Ok(())
            }
            (FlatTy::Fun(..), FlatTy::Fun(..)) => self.unify_function_pair(ra, rb, f1, f2, None),
            (FlatTy::Tuple(xs), FlatTy::Tuple(ys)) => {
                if xs.len() != ys.len() {
                    return Err(Mismatch::new(format!(
                        "tuple arity {} vs {}",
                        xs.len(),
                        ys.len()
                    )));
                }
                let pairs: Vec<(TyVarId, TyVarId)> =
                    xs.iter().copied().zip(ys.iter().copied()).collect();
                let token = self.union_lazy(ra, rb, Content::Structure(f1.clone()));
                for (x, y) in pairs {
                    self.unify(x, y)?;
                }
                self.settle_lazy(ra, token);
                Ok(())
            }
            (FlatTy::App(n1, a1), FlatTy::App(n2, a2)) => {
                // Nominal identity is `crate::nominal`'s call, not `==`. Two
                // same-named unions in DIFFERENT modules are different types —
                // the cross-module conflation that made `sky check` accept a
                // program which then panicked with `sky.Unreachable(case)`. A
                // BARE name means "declaring module unknown" and still matches,
                // so a resolution gap can never manufacture a rejection.
                if crate::nominal::same(n1.as_str(), n2.as_str()) && a1.len() == a2.len() {
                    let pairs: Vec<(TyVarId, TyVarId)> =
                        a1.iter().copied().zip(a2.iter().copied()).collect();
                    // Keep the QUALIFIED side as the representative so a
                    // confident identity propagates through inference variables
                    // instead of being erased by the first bare name it meets.
                    let winner =
                        if crate::nominal::most_specific(n1.as_str(), n2.as_str()) == n1.as_str() {
                            f1.clone()
                        } else {
                            f2.clone()
                        };
                    if n1 != n2 {
                        // One class takes the other's spelling (#350 C3b).
                        self.mark_ground_stale();
                    }
                    let token = self.union_lazy(ra, rb, Content::Structure(winner));
                    for (x, y) in pairs {
                        self.unify(x, y)?;
                    }
                    self.settle_lazy(ra, token);
                    Ok(())
                } else {
                    // Render the FULL applications (args included) — a head-only
                    // `Maybe` vs `String` hides that the mismatch is `Maybe Int`.
                    // Names print BARE (`nominal::strip`) so every pre-existing
                    // message is byte-identical — except when the two sides share
                    // a base, where the bare form would say the useless
                    // "`Shape` vs `Shape`" and the module is the whole point.
                    let same_base =
                        crate::nominal::base(n1.as_str()) == crate::nominal::base(n2.as_str());
                    let (d1, d2) = if same_base {
                        (
                            self.describe_flat_qualified(&f1, 0),
                            self.describe_flat_qualified(&f2, 0),
                        )
                    } else {
                        (self.describe_flat(&f1, 0), self.describe_flat(&f2, 0))
                    };
                    Err(Mismatch::new(format!("type mismatch: `{d1}` vs `{d2}`")))
                }
            }
            (FlatTy::Record(..), FlatTy::Record(..)) => {
                let (FlatTy::Record(fs1, e1), FlatTy::Record(fs2, e2)) = (f1, f2) else {
                    unreachable!("matched as two records above")
                };
                self.unify_records(ra, rb, fs1, e1, fs2, e2)
            }
            _ => {
                let (d1, d2) = (self.describe_flat(&f1, 0), self.describe_flat(&f2, 0));
                Err(Mismatch::new(format!("type mismatch: {d1} vs {d2}")))
            }
        }
    }

    /// Follow a record's extension chain, merging any ext var that has already
    /// resolved to a concrete `Record` into the field map. Returns the fully
    /// flattened field set plus the FINAL extension (`None` = genuinely closed;
    /// `Some(v)` = still open under a flex/unresolved row var `v`).
    ///
    /// The row-poly result-access bug: a generalised row-poly function like
    /// `bump : {age|ρ} -> {age|ρ}` shares ρ between its param and result. At a
    /// call `bump {name, age}`, unifying the param binds ρ to `Record({name})`,
    /// so the RESULT node reads as the NESTED `{age | {name}}`. Without
    /// flattening, `{age | {name}}` is treated as `{age | flex}` for the
    /// closed/open discipline (the ext var is `Some`, so "open"), and the
    /// row-carried `name` is invisible — field access on it, and the eventual
    /// generalised read-back, drop `name`. Flattening makes `{age | {name}}`
    /// behave as the closed `{age, name}` it really is.
    ///
    /// Bounded by a visited set so a recursive row (`ρ` resolving to a record
    /// whose ext is `ρ` again) terminates. Outer fields win over an inner
    /// ext-carried field of the same name (they are more specific).
    pub(crate) fn normalize_record(
        &mut self,
        mut fields: BTreeMap<Name, TyVarId>,
        ext: Option<TyVarId>,
    ) -> (BTreeMap<Name, TyVarId>, Option<TyVarId>) {
        // The supplied map can itself contain raw or snapshot-held interior
        // IDs; expose them before returning this owned normalized map.
        for &value in fields.values() {
            self.expose_ground_id(value);
        }
        let mut cur = ext;
        let mut seen = std::collections::HashSet::new();
        loop {
            match cur {
                None => return (fields, None),
                Some(e) => {
                    let r = self.find(e);
                    self.materialize_ground(r);
                    // The returned row/map is a raw-ID export, not just a read.
                    self.revoke_accessor_root(e);
                    if !seen.insert(r) {
                        return (fields, Some(r));
                    }
                    match self.slots.view(r.0 as usize) {
                        SlotView::Root(
                            Content::Structure(FlatTy::Record(fs_inner, ext_inner)),
                            _,
                        ) => {
                            crate::counters::RECORD_CLONES.add(fs_inner.len() as u64);
                            for (k, v) in fs_inner {
                                fields.entry(k.clone()).or_insert(*v);
                            }
                            cur = *ext_inner;
                        }
                        // Flex/super/rigid/error/non-record structure: the row is
                        // still open under `r` (or malformed — leave it to the
                        // caller's unify to clash). This preserves the exact
                        // pre-fix open/closed status for every case except a
                        // fully-resolved Record chain.
                        _ => return (fields, Some(r)),
                    }
                }
            }
        }
    }

    /// `unify(base, rec)` where `rec` is a constraint node built for a field
    /// access or a record update — `{ fields | row }` — and `rec` and `row`
    /// are FRESH: nothing but `rec` refers to `row`, and nothing refers to
    /// `rec`. For a singleton field access, the narrow open-record form below
    /// is tried first. Otherwise the base must be a closed record holding every
    /// field. Returns `None` when neither proof applies; the caller then runs
    /// the general `unify`.
    ///
    /// When it applies, the union-find ends in the state the general path
    /// leaves on every node reachable from a live variable, with the same
    /// variables allocated in the same order, and the same result:
    ///
    /// * `unify_records(base, rec)` links `rec` under `base`'s root and keeps
    ///   the base's content (a closed record whose fields include all of
    ///   `fields` is its own merge): [`UnionFind::link_fresh`];
    /// * it unifies each shared field pair in field order, stopping at the
    ///   first clash. With `fresh_values` (a field ACCESS: each value is a
    ///   fresh flex var referred to only by `rec`), that unify is a union in
    ///   which the field keeps its own content and the occurs check cannot
    ///   fire, so it is a link too; otherwise the general `unify` runs;
    /// * when the base has fields beyond `fields`, it binds `row` to a fresh
    ///   record of them. Nothing live refers to `row` (only `rec`'s content
    ///   did, and `rec` is now a link), so that record is never read: the fast
    ///   form allocates its variable, to keep later variable ids (and so the
    ///   `t<id>` names of read-back) identical, without copying the base's
    ///   field map into it or walking it for the occurs check.
    ///
    /// This turns a field access from O(size of the record) into O(log
    /// fields), and an update into O(updated fields) plus their unifications.
    pub(crate) fn unify_closed_record_fresh_row(
        &mut self,
        base: TyVarId,
        rec: TyVarId,
        row: TyVarId,
        fields: &BTreeMap<Name, TyVarId>,
        fresh_values: bool,
    ) -> Option<Result<(), Mismatch>> {
        // Only new constraint fields/row: never scan the growing base map.
        if !self.unproven_raw_edge {
            self.unproven_raw_edge = fields
                .values()
                .chain(std::iter::once(&row))
                .any(|id| !self.slots.is_live_id(*id));
        }
        if self.unproven_raw_edge {
            return None;
        }
        let ra = self.find(base);
        let rb = self.find(rec);
        if ra == rb {
            return None;
        }
        // A frozen record is read from its descriptor, never thawed into a
        // map (#350 C3b): its field IDs and its width are the descriptor's.
        // Reading them is right in both modes (a node's head and child IDs
        // never change while it is frozen).
        let frozen = match self.slots.view(ra.0 as usize) {
            SlotView::Frozen(f, _) => match f.at().head() {
                ground::Head::Record(_) => {
                    let mut vs = Vec::with_capacity(fields.len());
                    for n in fields.keys() {
                        vs.push(f.record_field(n)?.0);
                    }
                    Some((vs, f.record_width() > fields.len()))
                }
                _ => None,
            },
            _ => None,
        };
        if frozen.is_none() {
            self.materialize_ground(ra);
            if fresh_values {
                if let Some(result) = self.unify_open_record_fresh_access(ra, rb, row, fields) {
                    return Some(result);
                }
            }
        }
        let (field_vars, has_rest) = match (frozen, self.slots.view(ra.0 as usize)) {
            (Some(read), _) => read,
            (None, SlotView::Root(Content::Structure(FlatTy::Record(fs, None)), _)) => {
                let mut vs = Vec::with_capacity(fields.len());
                for n in fields.keys() {
                    vs.push(*fs.get(n)?);
                }
                (vs, fs.len() > fields.len())
            }
            _ => return None,
        };
        crate::counters::RECORD_COMPARES.add(fields.len() as u64);
        self.link_fresh(ra, rb);
        for (fv, (_, val)) in field_vars.into_iter().zip(fields.iter()) {
            if fresh_values {
                let r = self.find(fv);
                self.link_fresh(r, *val);
            } else if let Err(m) = self.unify(fv, *val) {
                return Some(Err(m));
            }
        }
        if has_rest {
            let rest = self.fresh(Content::Structure(FlatTy::Record(BTreeMap::new(), None)));
            // `union(row, rest, …)`: two rank-0 roots, `row` first.
            self.link_fresh(row, rest);
            self.set_content(
                row,
                Content::Structure(FlatTy::Record(BTreeMap::new(), None)),
            );
        }
        Some(Ok(()))
    }

    /// The caller proves that `rec`, `row`, and every value in `fields`
    /// were created after inferring `base` and have no other references. This
    /// narrower form admits only one fresh Access field and a direct, plain
    /// flexible base extension; bounded, rigid, resolved or malformed rows
    /// keep the general path. In particular this is not an arbitrary record
    /// merge or a first-class accessor application.
    ///
    /// The old extension remains live: a missing field binds it to that
    /// singleton over the fresh shared rest, exactly as `unify_records` does.
    /// Only the NEW constraint's extension loses its sole incoming edge when
    /// `rec` links to `base`; its potentially wide complement is unreachable.
    /// Preserve its allocation/link/rank sequence without copying that map.
    fn unify_open_record_fresh_access(
        &mut self,
        base: TyVarId,
        rec: TyVarId,
        row: TyVarId,
        fields: &BTreeMap<Name, TyVarId>,
    ) -> Option<Result<(), Mismatch>> {
        if fields.len() != 1 {
            return None;
        }
        let (field, &value) = fields.first_key_value()?;
        let (old_ext, existing, has_rest) = match self.slots.view(base.0 as usize) {
            SlotView::Root(Content::Structure(FlatTy::Record(fs, Some(ext))), _) => {
                let existing = fs.get(field).copied();
                (*ext, existing, fs.len() > usize::from(existing.is_some()))
            }
            _ => return None,
        };
        let old_ext = self.find(old_ext);
        if !matches!(self.kind(old_ext), Kind::Flex) {
            return None;
        }
        // Replacing this owner record's old extension ends any earlier grant.
        self.revoke_accessor_root(old_ext);
        // Both open rows allocate their shared rest before any child unifies.
        let rest = self.fresh_flex();
        let Content::Structure(FlatTy::Record(mut all, _)) = self.take_content(base) else {
            unreachable!("the base was inspected above, without an intervening unify")
        };
        if existing.is_none() {
            all.insert(field.clone(), value);
        }
        self.set_moved_record_content(base, Content::Structure(FlatTy::Record(all, Some(rest))));
        self.link_fresh(base, rec);
        crate::counters::RECORD_COMPARES.bump();
        if let Some(existing) = existing {
            // The value is fresh, so it cannot occur in an existing field.
            self.link_fresh(existing, value);
        } else {
            // This old row can have external aliases: preserve its constraint.
            let singleton = self.fresh(Content::Structure(FlatTy::Record(
                fields.clone(),
                Some(rest),
            )));
            let _ = self.unify(old_ext, singleton);
        }
        if has_rest {
            let complement = self.fresh(Content::Structure(FlatTy::Record(
                BTreeMap::new(),
                Some(rest),
            )));
            self.link_fresh(row, complement);
            self.set_content(
                row,
                Content::Structure(FlatTy::Record(BTreeMap::new(), Some(rest))),
            );
        }
        Some(Ok(()))
    }

    /// `union(root, child, <root's own content>)` for a `child` that is a
    /// rank-0 root distinct from `root`: `child` links under `root`, whose
    /// rank rises to 1 if it was 0 (union by rank). The content stays.
    fn link_fresh(&mut self, root: TyVarId, child: TyVarId) {
        // Root content is preserved; child content is discarded.
        self.revoke_accessor_owner(child);
        self.revoke_accessor_root(root);
        self.revoke_accessor_root(child);
        let root = self.find(root);
        let child = self.find(child);
        debug_assert_ne!(root, child);
        debug_assert_eq!(self.rank(child), 0, "link_fresh: child must be rank 0");
        if self.rank(root) == 0 {
            match self.slots.get_mut(root.0 as usize) {
                Slot::Root { rank, .. } | Slot::Frozen { rank, .. } => *rank = 1,
                Slot::Link(_) => unreachable!("fresh link root"),
            }
        }
        self.write_slot(child, Slot::Link(root));
    }

    /// Consume only the sole incoming row edge of a compiler-created
    /// singleton accessor. The partner is closed or has a literal plain Flex
    /// extension; all meaningful old-row constraints still run ordinarily.
    fn unify_consumable_accessor_record(
        &mut self,
        ra: TyVarId,
        rb: TyVarId,
    ) -> Option<Result<(), Mismatch>> {
        if self.unproven_raw_edge || !self.accessor_rows.active() {
            return None;
        }
        // A frozen closed base is read from its descriptor in clean mode
        // and keeps its frozen payload (#350 C3b): the accessor's field is
        // unified with the base's field, so the class is the base's type.
        let keep_frozen = self.trusts_ground();
        if !keep_frozen {
            self.materialize_ground(ra);
            self.materialize_ground(rb);
        }
        let owned = |root: TyVarId| -> Option<(Name, TyVarId, TyVarId)> {
            let SlotView::Root(Content::Structure(FlatTy::Record(fields, Some(row))), _) =
                self.slots.view(root.0 as usize)
            else {
                return None;
            };
            if fields.len() != 1 || !self.accessor_rows.contains(row) {
                return None;
            }
            if !matches!(
                self.slots.view(row.0 as usize),
                SlotView::Root(Content::Flex, 0)
            ) {
                return None;
            }
            let (field, value) = fields.first_key_value()?;
            Some((field.clone(), *value, *row))
        };
        let (accessor, base, field, value, row) = if let Some((f, v, r)) = owned(ra) {
            (ra, rb, f, v, r)
        } else if let Some((f, v, r)) = owned(rb) {
            (rb, ra, f, v, r)
        } else {
            return None;
        };
        let (base_value, base_only, old_ext) = match self.slots.view(base.0 as usize) {
            SlotView::Root(Content::Structure(FlatTy::Record(fields, ext)), _) => {
                let shared = fields.get(&field).copied();
                match ext {
                    None if shared.is_none() => return None,
                    Some(old)
                        if *old == row
                            || !matches!(
                                self.slots.view(old.0 as usize),
                                SlotView::Root(Content::Flex, _)
                            ) =>
                    {
                        return None
                    }
                    _ => {}
                }
                (shared, fields.len() - usize::from(shared.is_some()), *ext)
            }
            SlotView::Frozen(f, _) if keep_frozen && matches!(f.at().head(), Head::Record(_)) => {
                // Closed: the field must be there.
                let (shared, _) = f.record_field(&field)?;
                (Some(shared), f.record_width() - 1, None)
            }
            _ => return None,
        };
        let base_frozen = matches!(self.slots.view(base.0 as usize), SlotView::Frozen(..));
        // Consume before any fallible/reentrant work or owned Record copy.
        // The base's old extension remains semantically live, so revoke its
        // authority and retain its ordinary complement constraint below.
        self.accessor_rows.revoke(row);
        if let Some(old) = old_ext {
            self.revoke_accessor_root(old);
        }
        // General record merging allocates the shared rest BEFORE union and
        // all shared-field/complement constraints, even for existing fields.
        let rest = old_ext.map(|_| self.fresh_flex());
        let kept = if base_frozen {
            // The class keeps the base's frozen node: the merged record of
            // the general path is the base's fields with the accessor's
            // value at the shared field, which the unify below makes one
            // class with the base's field.
            let RootPayload::Frozen(frozen) = self.take_payload(base) else {
                unreachable!("the base was read frozen above, with no unify since")
            };
            self.revoke_accessor_owner(ra);
            self.revoke_accessor_owner(rb);
            self.union_moved_payload(ra, rb, RootPayload::Frozen(frozen.clone()));
            Some(frozen)
        } else {
            // A settled base's fields are all at or below its bound: only the
            // accessor's value and the new row can be above it (#350 C11).
            let base_hi =
                (!self.lazy_roots.is_open(base)).then(|| self.slots.hi_at(base.0 as usize));
            let Content::Structure(FlatTy::Record(mut all, _)) = self.take_content(base) else {
                unreachable!()
            };
            // The accessor's value is a field of the merged record unless the
            // base keeps its own (the accessor is the second side).
            let added = (accessor == ra || base_value.is_none()).then_some(value);
            if accessor == ra {
                all.insert(field.clone(), value);
            } else {
                all.entry(field.clone()).or_insert(value);
            }
            let content = Content::Structure(FlatTy::Record(all, rest));
            match base_hi {
                Some(k) => {
                    self.revoke_accessor_owner(ra);
                    self.revoke_accessor_owner(rb);
                    self.union_moved_payload(
                        ra,
                        rb,
                        RootPayload::Settled(content, k, [added, rest]),
                    );
                }
                None => self.union(ra, rb, content),
            }
            None
        };
        crate::counters::RECORD_COMPARES.bump();
        if let Some(other) = base_value {
            let pair = if accessor == ra {
                (value, other)
            } else {
                (other, value)
            };
            if let Err(error) = self.unify(pair.0, pair.1) {
                if let Some(frozen) = kept {
                    // The state the general path leaves: the merged record
                    // holds the accessor's value at the shared field.
                    let at = (accessor == ra).then(|| (field.clone(), value));
                    self.unfreeze_merged(ra, &frozen, at.into_iter().collect());
                }
                return Some(Err(error));
            }
        }
        // Mirror e1 then e2 exactly. Only the consumed row's complement is
        // dead; a new field's one-field old-row complement is meaningful and
        // must use ordinary unify, including its ignored-error graph state.
        if accessor == ra {
            self.bind_consumed_accessor_complement(row, base_only, rest);
            self.bind_accessor_base_complement(old_ext, base_value.is_none(), &field, value, rest);
        } else {
            self.bind_accessor_base_complement(old_ext, base_value.is_none(), &field, value, rest);
            self.bind_consumed_accessor_complement(row, base_only, rest);
        }
        Some(Ok(()))
    }

    /// Private post-consumption continuation only. No live graph edge reaches
    /// row; preserve the allocation/link/rank with an empty placeholder map.
    fn bind_consumed_accessor_complement(
        &mut self,
        row: TyVarId,
        fields: usize,
        rest: Option<TyVarId>,
    ) {
        if fields == 0 {
            return;
        }
        let complement = self.fresh(Content::Structure(FlatTy::Record(BTreeMap::new(), rest)));
        self.link_fresh(row, complement);
        self.set_content(
            row,
            Content::Structure(FlatTy::Record(BTreeMap::new(), rest)),
        );
    }

    /// This is intentionally NOT a fresh-link shortcut. The accessor's value
    /// can already alias the old row; occurs checks and ignored failures of
    /// the original generic record merge must still happen in original order.
    fn bind_accessor_base_complement(
        &mut self,
        old: Option<TyVarId>,
        missing: bool,
        field: &Name,
        value: TyVarId,
        rest: Option<TyVarId>,
    ) {
        if !missing {
            return;
        }
        if let Some(old) = old {
            let complement = self.fresh(Content::Structure(FlatTy::Record(
                BTreeMap::from([(field.clone(), value)]),
                rest,
            )));
            let _ = self.unify(old, complement);
        }
    }

    /// The number of nodes of `ty` when `v`'s graph, unfolded along `ty`, IS
    /// `ty`: at every node of `ty` the class there is a structure with the
    /// same shape (an identical nominal name, a closed record with the same
    /// field names, a tuple of the same width, a function, unit). `None` when
    /// any node differs, or when `ty` holds a type variable, an `Error` or an
    /// open record — the cases where unifying a fresh instance of `ty` with
    /// `v` could bind, rename, widen or allocate beyond one node per node of
    /// `ty`. The walk only reads (and compresses paths).
    ///
    /// A match is finite, as `ty` is: every leaf of `ty` matches only a class
    /// with no children, so a cyclic graph never matches.
    pub(crate) fn ground_instance_nodes(&mut self, v: TyVarId, ty: &crate::Ty) -> Option<usize> {
        // Elided instance IDs must truly be unreachable, including old edges
        // that could have predicted them before allocation/reservation.
        if self.unproven_raw_edge {
            return None;
        }
        use crate::Ty;
        let mut nodes = 0usize;
        let mut stack: Vec<(TyVarId, &Ty)> = vec![(v, ty)];
        while let Some((x, t)) = stack.pop() {
            nodes += 1;
            let r = self.find(x);
            // A frozen node is read from its descriptor, not thawed (#350
            // C3b): its head and child IDs, as reading it one level gives.
            let read;
            let ft = match self.slots.view(r.0 as usize) {
                SlotView::Frozen(f, _) => {
                    let Content::Structure(ft) = f.content() else {
                        unreachable!("a frozen node is a structure")
                    };
                    read = ft;
                    &read
                }
                SlotView::Root(Content::Structure(ft), _) => ft,
                _ => return None,
            };
            match (ft, t) {
                (FlatTy::App(n, args), Ty::App(m, targs))
                    if n == m && args.len() == targs.len() =>
                {
                    stack.extend(args.iter().copied().zip(targs.iter()));
                }
                (FlatTy::Fun(a, b), Ty::Fun(ta, tb)) => {
                    stack.push((*a, &**ta));
                    stack.push((*b, &**tb));
                }
                (FlatTy::Tuple(xs), Ty::Tuple(ts)) if xs.len() == ts.len() => {
                    stack.extend(xs.iter().copied().zip(ts.iter()));
                }
                (FlatTy::Unit, Ty::Unit) => {}
                (FlatTy::Record(fs, None), Ty::Record(tfs, None)) if fs.len() == tfs.len() => {
                    // A `Ty` record lists its fields in declaration order.
                    // Every name must be a field of the class, once: with
                    // equal lengths that makes the two name sets equal. (A
                    // repeated name would collapse in `ty_to_var`'s map and
                    // the unify would then clash, so it never matches.)
                    if !tfs.windows(2).all(|w| w[0].0 < w[1].0) {
                        let mut names: Vec<&Name> = tfs.iter().map(|(n, _)| n).collect();
                        names.sort_unstable();
                        if names.windows(2).any(|w| w[0] == w[1]) {
                            return None;
                        }
                    }
                    for (tk, tt) in tfs {
                        stack.push((*fs.get(tk)?, tt));
                    }
                }
                _ => return None,
            }
        }
        Some(nodes)
    }

    /// Reserve `n` logical variables nothing refers to, preserving every later
    /// ID/name without allocating phantom slots or occurs-check marks. The sole
    /// caller has proved that these are the elided ground instance's dead nodes.
    pub(crate) fn reserve_unreachable(&mut self, n: usize) {
        self.slots.reserve_unreachable_ids(n);
    }

    /// `unify_records` (`Unify.hs:468`) — the closed/open discipline.
    fn unify_records(
        &mut self,
        ra: TyVarId,
        rb: TyVarId,
        fs1: BTreeMap<Name, TyVarId>,
        e1: Option<TyVarId>,
        fs2: BTreeMap<Name, TyVarId>,
        e2: Option<TyVarId>,
    ) -> Result<(), Mismatch> {
        if let Some(row) = e1 {
            self.revoke_accessor_root(row);
        }
        if let Some(row) = e2 {
            self.revoke_accessor_root(row);
        }
        // Flatten any resolved-Record extension so the closed/open discipline
        // sees the record's true field set + true final extension. A no-op when
        // both ext vars are still flex (the common case at call time).
        let (fs1, e1) = self.normalize_record(fs1, e1);
        let (fs2, e2) = self.normalize_record(fs2, e2);
        crate::counters::RECORD_COMPARES.add((fs1.len() + fs2.len()) as u64);
        // shared fields unify pairwise
        let shared: Vec<(TyVarId, TyVarId)> = fs1
            .iter()
            .filter_map(|(k, v1)| fs2.get(k).map(|v2| (*v1, *v2)))
            .collect();
        let only1: BTreeMap<Name, TyVarId> = fs1
            .iter()
            .filter(|(k, _)| !fs2.contains_key(*k))
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        let only2: BTreeMap<Name, TyVarId> = fs2
            .iter()
            .filter(|(k, _)| !fs1.contains_key(*k))
            .map(|(k, v)| (k.clone(), *v))
            .collect();

        // A closed side forbids the other side introducing extras it lacks.
        // (extras1Illegal / extras2Illegal, Unify.hs:486). Runs unconditionally:
        // a closed record that lacks a field the other side carries is a genuine
        // field-presence clash the Haskell oracle rejects.
        // The first unify arg is the ACTUAL (body/literal), the second the
        // EXPECTED (declared) — `unify(v, expected)` threads a→side1, b→side2 —
        // except under a function's parameter, where the roles swap
        // (`contravariant`). So, with the sides put in actual/expected order:
        //   actual closed + fields only the expected has
        //     ⇒ the actual is MISSING those fields.
        //   expected closed + fields only the actual has
        //     ⇒ the actual has UNKNOWN fields not in the declared type.
        // When both hold, one message names both.
        let (act_only, act_closed, exp_only, exp_closed) = if self.contravariant {
            (&only2, e2.is_none(), &only1, e1.is_none())
        } else {
            (&only1, e1.is_none(), &only2, e2.is_none())
        };
        let missing = act_closed && !exp_only.is_empty();
        let unknown = exp_closed && !act_only.is_empty();
        match (missing, unknown) {
            (true, true) => {
                return Err(Mismatch::new(format!(
                    "{}, and has {}",
                    record_missing_msg(exp_only),
                    unknown_fields_phrase(act_only)
                )))
            }
            (true, false) => return Err(Mismatch::new(record_missing_msg(exp_only))),
            (false, true) => return Err(Mismatch::new(record_unknown_msg(act_only))),
            (false, false) => {}
        }

        // resolved combined field set + extension
        let mut all = fs1.clone();
        for (k, v) in &fs2 {
            all.entry(k.clone()).or_insert(*v);
        }
        let ext = match (e1, e2) {
            (None, _) | (_, None) => None,
            (Some(_), Some(_)) => Some(self.fresh_flex()),
        };
        let rigid1 = e1.and_then(|e| self.rigid_name(e));
        let rigid2 = e2.and_then(|e| self.rigid_name(e));
        let field_names: Vec<Name> = all.keys().cloned().collect();
        self.union(ra, rb, Content::Structure(FlatTy::Record(all, ext)));
        for (a, b) in shared {
            self.unify(a, b)?;
        }
        // A RIGID row (an annotation's `{ r | name : String }`, v0.29.2)
        // stands for whatever other fields a caller's record has, so it is
        // unified like any other rigid variable: each open side's row must
        // be exactly the other side's extra fields plus the shared rest, and a
        // closed side pins the row to nothing. A rigid row may not take a
        // field (`rec.age` on `{ r | name : String }`), become empty (a
        // closed record returned where `{ r | … }` is promised), or become a
        // different rigid row (`{ r | … } -> { s | … }` returning its
        // argument). Before v0.29.2 those links were dropped, and each such
        // program compiled and then failed at run time.
        if rigid1.is_some() || rigid2.is_some() {
            let rigid = (rigid1, rigid2);
            self.link_rigid_row(e1, &only2, ext, &rigid, &field_names)?;
            return self.link_rigid_row(e2, &only1, ext, &rigid, &field_names);
        }
        // connect an open side's row var to the extras it must absorb
        if let Some(row1) = e1 {
            if !only2.is_empty() {
                let rec = self.fresh(Content::Structure(FlatTy::Record(only2, ext)));
                let _ = self.unify(row1, rec);
            }
        }
        if let Some(row2) = e2 {
            if !only1.is_empty() {
                let rec = self.fresh(Content::Structure(FlatTy::Record(only1, ext)));
                let _ = self.unify(row2, rec);
            }
        }
        Ok(())
    }

    /// The name of `v`'s root when it is a rigid (annotation) variable.
    fn rigid_name(&mut self, v: TyVarId) -> Option<Name> {
        let r = self.find(v);
        match self.slots.view(r.0 as usize) {
            SlotView::Root(Content::Rigid(n), _) => Some(n.clone()),
            _ => None,
        }
    }

    /// Link one open side's row to what it must hold when a rigid row takes
    /// part (see [`Self::unify_records`]): the other side's `extras` over the
    /// shared rest `ext`, or the empty closed row when the merged record is
    /// closed. A refusal is worded for the rigid row.
    fn link_rigid_row(
        &mut self,
        row: Option<TyVarId>,
        extras: &BTreeMap<Name, TyVarId>,
        ext: Option<TyVarId>,
        rigid: &(Option<Name>, Option<Name>),
        fields: &[Name],
    ) -> Result<(), Mismatch> {
        let Some(row) = row else {
            // A closed side: the presence check above already compared its
            // fields with the other side's.
            return Ok(());
        };
        let target = match (extras.is_empty(), ext) {
            (true, Some(e)) => e,
            _ => self.fresh(Content::Structure(FlatTy::Record(extras.clone(), ext))),
        };
        if self.unify(row, target).is_ok() {
            return Ok(());
        }
        let names = |ns: &[&Name]| {
            ns.iter()
                .map(|n| format!("`{}`", n.as_str()))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let msg = match (rigid, ext) {
            // The merged record is closed: the rigid row would be nothing.
            ((Some(r), _), None) | ((None, Some(r)), None) => {
                let fs: Vec<&Name> = fields.iter().collect();
                rigid_row_closed_message(r.as_str(), &names(&fs))
            }
            // Two different rigid rows made one.
            ((Some(r1), Some(r2)), Some(_)) if r1 != r2 && extras.is_empty() => {
                rigid_row_pair_message(r1.as_str(), r2.as_str())
            }
            ((Some(r), _), Some(_)) | ((None, Some(r)), Some(_)) => {
                if extras.is_empty() {
                    // The row met another rigid row through a flexible one.
                    let other = match rigid {
                        (Some(a), Some(b)) if a == r => b.as_str().to_string(),
                        (Some(a), _) => a.as_str().to_string(),
                        (None, Some(b)) => b.as_str().to_string(),
                        _ => "another row".to_string(),
                    };
                    rigid_row_pair_message(r.as_str(), &other)
                } else {
                    let fs: Vec<&Name> = extras.keys().collect();
                    rigid_row_fields_message(r.as_str(), &names(&fs))
                }
            }
            ((None, None), _) => unreachable!("called only when a row is rigid"),
        };
        Err(Mismatch::new(msg))
    }
}

/// A rigid row variable was given fields its annotation does not list.
pub(crate) fn rigid_row_fields_message(row: &str, fields: &str) -> String {
    format!(
        "the type annotation says `{row}` stands for any other fields a record may have, but this \
         code needs the record to have {fields}, which the annotation does not list. A record type \
         `{{ {row} | … }}` promises only the fields it names: a caller may pass a record without \
         {fields}. Fix: add {fields} to the record type in the type annotation"
    )
}

/// A rigid row variable was made empty: a closed record where the
/// annotation promised `{ r | … }`.
pub(crate) fn rigid_row_closed_message(row: &str, fields: &str) -> String {
    format!(
        "the type annotation says `{row}` stands for any other fields a record may have, but this \
         code uses a record with exactly the fields {fields} there, so the other fields a caller's \
         record has would be lost. Fix: keep the caller's record and change it with an update \
         (`{{ rec | name = … }}`), or write a closed record type (no `{row} |`) in the type \
         annotation"
    )
}

/// Two different rigid row variables were made one set of fields.
pub(crate) fn rigid_row_pair_message(a: &str, b: &str) -> String {
    format!(
        "the type annotation says `{a}` and `{b}` can be different sets of record fields, but this \
         code makes them the same. Fix: write the same row variable in both record types of the \
         type annotation (for example `{{ {a} | … }}` twice), or change the code so it does not \
         pass one record where the other is promised"
    )
}

pub(crate) fn flat_children(ft: &FlatTy) -> Vec<TyVarId> {
    match ft {
        FlatTy::App(_, args) => args.clone(),
        FlatTy::Fun(a, b) => vec![*a, *b],
        FlatTy::Record(fs, e) => fs.values().copied().chain(e.iter().copied()).collect(),
        FlatTy::Tuple(xs) => xs.clone(),
        FlatTy::Unit => Vec::new(),
    }
}

fn record_missing_msg(missing: &BTreeMap<Name, TyVarId>) -> String {
    let names: Vec<&str> = missing.keys().map(Name::as_str).collect();
    format!("record is missing field(s): {}", names.join(", "))
}

fn record_unknown_msg(unknown: &BTreeMap<Name, TyVarId>) -> String {
    format!("record has {}", unknown_fields_phrase(unknown))
}

fn unknown_fields_phrase(unknown: &BTreeMap<Name, TyVarId>) -> String {
    let names: Vec<&str> = unknown.keys().map(Name::as_str).collect();
    format!(
        "unknown field(s) not in the declared type: {}",
        names.join(", ")
    )
}

/// The migration link for an ordering refused since v0.27.0.
pub(crate) const COMPARABLE_ANCHOR: &str = "docs/migration/v0.27.md#comparable-bound";
/// The migration link for a persisted value refused since v0.27.0.
pub(crate) const ENCODABLE_ANCHOR: &str = "docs/migration/v0.27.md#encodable-bound";

/// Why a shape fails a bound, worded for the user. `what` renders the shape.
pub(crate) fn bound_failure(s: SuperType, what: &str, ft: &FlatTy) -> String {
    let s = s.closure();
    let shown = match ft {
        FlatTy::Fun(..) => format!("a function (`{what}`)"),
        FlatTy::Record(..) => "a record".to_string(),
        _ => format!("`{what}`"),
    };
    if s.has(SuperType::Number) {
        format!("{shown} is not a number: this needs an `Int` or a `Float`")
    } else if s.has(SuperType::Appendable) {
        format!("{shown} cannot be appended with `++`: only a `String` or a `List` can")
    } else if s.has(SuperType::Comparable) {
        comparable_failure(&shown)
    } else {
        encodable_failure(&shown)
    }
}

/// The anchor every `[E2013]` message ends with; the checker keys the code on it.
pub(crate) const GO_INTERFACE_ANCHOR: &str = "docs/migration/v0.27.md#ffi-go-interface-params";

/// The Go-interface refusal (`[E2013]`), ending with the migration link.
pub(crate) fn go_value_failure(shown: &str) -> String {
    format!(
        "{shown} is given where a Go FFI binding needs a Go value that implements a Go \
         interface. Since v0.27.0 a Go interface parameter is checked: a Sky value never \
         implements a Go interface. Fix: pass a Go value that implements it (one a binding \
         returns). see {GO_INTERFACE_ANCHOR}"
    )
}

/// The `Comparable` refusal, ending with the migration link.
pub(crate) fn comparable_failure(shown: &str) -> String {
    format!(
        "{shown} cannot be ordered, so it cannot be used with `<`, `>`, `<=`, `>=`, \
         `compare`, `min`, `max`, `List.sort`, `List.sortBy` or a `Set`. Since v0.27.0 an \
         ordering needs a comparable type: `Int`, `Float`, `String`, `Char`, `Bool`, a `List`, \
         `Maybe`, `Result` or tuple of comparables, a record whose fields are comparable, or a \
         custom type whose constructors hold only comparable values. A function, a `Dict`, a \
         `Set`, a `Secret`, a key, a runtime handle and an opaque stdlib type have no order. \
         Fix: order by a comparable key instead, for example `List.sortBy .name items`. \
         See {COMPARABLE_ANCHOR}"
    )
}

/// The `Encodable` refusal, ending with the migration link.
pub(crate) fn encodable_failure(shown: &str) -> String {
    format!(
        "{shown} cannot be encoded, so it cannot be stored by `Codec.auto`, \
         `App.withDurable`, a `Std.Db.Table`, `Jobs.define`/`enqueue` or `Auth.signToken`. \
         Since v0.27.0 these need a type that round-trips as data: no function, `Secret`, \
         crypto key or state, or runtime handle (`Process`, `Watcher`, `Sync.Ref`, `Mutex`, \
         `Queue`, `WebSocket`, `WebSocketServer`, `StreamId`, `StreamWriter`, `Cache`, `Regex`) anywhere \
         inside, in either direction (a handle decoded from JSON would be forged). Fix: keep \
         that value out of the stored type, for example in a separate field of the model that \
         is not persisted, or store the data it is made from. See {ENCODABLE_ANCHOR}"
    )
}

/// The annotation is too general: its variable `var` stands for any type,
/// and the body uses it as the concrete type `shown` (v0.29.2: every variable
/// of a top-level annotation is rigid, argument-only ones included).
pub(crate) fn rigid_concrete_message(var: &str, shown: &str) -> String {
    format!(
        "the type annotation says `{var}` can be any type, but this code uses it as `{shown}`. \
         A type variable in an annotation stands for every type a caller may choose, so the \
         code must work for all of them. Fix: write `{shown}` instead of `{var}` in the type \
         annotation, or change the code so it does not depend on the type"
    )
}

/// The annotation is too general: two of its variables can be different
/// types, and the body makes them one type (`coerce : a -> b; coerce x = x`).
pub(crate) fn rigid_pair_message(a: &str, b: &str) -> String {
    format!(
        "the type annotation says `{a}` and `{b}` can be two different types, but this code \
         uses them as one type. A caller could choose two different types, and the value would \
         not be the type the annotation promises. Fix: write one variable for both (`{a}` in \
         place of `{b}`), or change the code so the two stay apart"
    )
}

/// Elm's "the annotation is too general" error for a rigid variable that the
/// body needs to be bounded (`largest : List a -> Maybe a` using `List.sort`).
pub(crate) fn rigid_bound_message(var: &str, missing: SuperType) -> String {
    let missing = missing.closure();
    if missing.has(SuperType::Comparable) && !missing.has(SuperType::Number) {
        format!(
            "the type annotation says `{var}` can be any type, but this code orders it \
             (`<`, `compare`, `min`, `max`, `List.sort`, `List.sortBy` or a `Set`), so it must \
             be a comparable type. Since v0.27.0 an ordering needs a comparable type, and a \
             type variable that is ordered must say so. Fix: write `comparable` instead of \
             `{var}` in the type annotation, for example \
             `largest : List comparable -> Maybe comparable`. See {COMPARABLE_ANCHOR}"
        )
    } else if missing.has(SuperType::Number) {
        format!(
            "the type annotation says `{var}` can be any type, but this code uses it as a \
             number. Fix: write `number` instead of `{var}` in the type annotation, or a \
             concrete `Int` or `Float`"
        )
    } else {
        format!(
            "the type annotation says `{var}` can be any type, but this code appends it with \
             `++`. Fix: write `appendable` instead of `{var}` in the type annotation, or a \
             concrete `String` or `List`"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unifies_flex_with_structure() {
        let mut uf = UnionFind::new();
        let a = uf.fresh_flex();
        let int = uf.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])));
        assert!(uf.unify(a, int).is_ok());
        assert!(
            matches!(uf.content(a), Content::Structure(FlatTy::App(n, _)) if n.as_str() == "Int")
        );
    }

    #[test]
    fn rejects_mismatched_apps() {
        let mut uf = UnionFind::new();
        let int = uf.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])));
        let s = uf.fresh(Content::Structure(FlatTy::App(Name::new("String"), vec![])));
        assert!(uf.unify(int, s).is_err());
    }

    /// Mismatch messages render the FULL application (arguments included), not
    /// the head-only constructor — `Maybe Int` vs `String`, and the nested
    /// `List (Maybe Int)` parenthesises.
    #[test]
    fn mismatch_message_keeps_type_arguments() {
        let mut uf = UnionFind::new();
        let int = uf.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])));
        let maybe_int = uf.fresh(Content::Structure(FlatTy::App(
            Name::new("Maybe"),
            vec![int],
        )));
        let s = uf.fresh(Content::Structure(FlatTy::App(Name::new("String"), vec![])));
        let err = uf.unify(maybe_int, s).unwrap_err();
        assert!(
            err.message.contains("Maybe Int") && err.message.contains("String"),
            "want full args, got: {}",
            err.message
        );

        // Nested application parenthesises: List (Maybe Int).
        let mut uf2 = UnionFind::new();
        let int2 = uf2.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])));
        let maybe2 = uf2.fresh(Content::Structure(FlatTy::App(
            Name::new("Maybe"),
            vec![int2],
        )));
        let list_maybe = uf2.fresh(Content::Structure(FlatTy::App(
            Name::new("List"),
            vec![maybe2],
        )));
        let plain_int = uf2.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])));
        let err2 = uf2.unify(list_maybe, plain_int).unwrap_err();
        assert!(
            err2.message.contains("List (Maybe Int)"),
            "want parenthesised nested app, got: {}",
            err2.message
        );
    }

    /// The self-host killer guard (self-host §7 R1-D2): two DISTINCT
    /// nominal/opaque types must NOT unify. The legacy `Unify.sky:99-100`
    /// `isOpaqueFfiType a && isOpaqueFfiType b -> Ok emptySub` made every pair
    /// of unrelated FFI types unify (`Customer` ≡ `Widget`). This unifier has NO
    /// such rule — `App(n1,..)` unifies with `App(n2,..)` only when `n1 == n2`.
    #[test]
    fn distinct_nominal_types_do_not_unify() {
        let mut uf = UnionFind::new();
        let customer = uf.fresh(Content::Structure(FlatTy::App(
            Name::new("Customer"),
            vec![],
        )));
        let widget = uf.fresh(Content::Structure(FlatTy::App(Name::new("Widget"), vec![])));
        assert!(
            uf.unify(customer, widget).is_err(),
            "distinct nominal types Customer and Widget must NOT unify (v0.7 hole)"
        );
    }

    #[test]
    fn occurs_check_rejects_infinite() {
        let mut uf = UnionFind::new();
        let a = uf.fresh_flex();
        let list_a = uf.fresh(Content::Structure(FlatTy::App(Name::new("List"), vec![a])));
        // a = List a  →  infinite
        assert!(uf.unify(a, list_a).is_err());
    }

    #[test]
    fn number_super_accepts_int_not_string() {
        let mut uf = UnionFind::new();
        let n = uf.fresh(Content::FlexSuper(SuperType::Number));
        let int = uf.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])));
        assert!(uf.unify(n, int).is_ok());
        let n2 = uf.fresh(Content::FlexSuper(SuperType::Number));
        let s = uf.fresh(Content::Structure(FlatTy::App(Name::new("String"), vec![])));
        assert!(uf.unify(n2, s).is_err());
    }

    #[test]
    fn closed_record_rejects_extra_field() {
        let mut uf = UnionFind::new();
        let int = uf.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])));
        let mut f1 = BTreeMap::new();
        f1.insert(Name::new("count"), int);
        let closed = uf.fresh(Content::Structure(FlatTy::Record(f1, None)));
        let int2 = uf.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])));
        let mut f2 = BTreeMap::new();
        f2.insert(Name::new("count"), int2);
        f2.insert(Name::new("extra"), int2);
        let other = uf.fresh(Content::Structure(FlatTy::Record(f2, None)));
        assert!(uf.unify(closed, other).is_err());
    }

    #[test]
    fn open_record_accepts_superset() {
        let mut uf = UnionFind::new();
        let int = uf.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])));
        // open {count: Int | rho}
        let row = uf.fresh_flex();
        let mut f1 = BTreeMap::new();
        f1.insert(Name::new("count"), int);
        let open = uf.fresh(Content::Structure(FlatTy::Record(f1, Some(row))));
        // closed {count: Int, name: String}
        let s = uf.fresh(Content::Structure(FlatTy::App(Name::new("String"), vec![])));
        let mut f2 = BTreeMap::new();
        f2.insert(Name::new("count"), int);
        f2.insert(Name::new("name"), s);
        let closed = uf.fresh(Content::Structure(FlatTy::Record(f2, None)));
        assert!(uf.unify(open, closed).is_ok());
    }

    #[test]
    fn rigid_binds_flex_but_clashes_concrete() {
        // A skolem BINDS a plain flex (body keeps the quantifier polymorphic:
        // `identity : a -> a`).
        let mut uf = UnionFind::new();
        let rigid = uf.fresh(Content::Rigid(Name::new("a")));
        let flex = uf.fresh_flex();
        assert!(uf.unify(rigid, flex).is_ok());
        assert!(matches!(uf.content(flex), Content::Rigid(n) if n.as_str() == "a"));

        // A skolem CLASHES with a concrete Structure (body pins the quantifier:
        // `f : a -> a; f n = n + 1` — audit #5).
        let mut uf = UnionFind::new();
        let rigid = uf.fresh(Content::Rigid(Name::new("a")));
        let int = uf.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])));
        assert!(uf.unify(rigid, int).is_err());

        // A skolem against a super-constrained flex whose bound its name does
        // not spell (`x = 5` forces Number — audit #6): the refusal is
        // DEFERRED to the end of the definition (`rigid_missing`), so a later,
        // clearer clash with a type can be reported instead (v0.29.2).
        let mut uf = UnionFind::new();
        let rigid = uf.fresh(Content::Rigid(Name::new("a")));
        let num = uf.fresh(Content::FlexSuper(SuperType::Number));
        assert!(uf.unify(rigid, num).is_ok());
        assert_eq!(uf.rigid_missing.len(), 1);
        assert!(uf.rigid_missing[0].1.has(SuperType::Number));
        // A skolem whose name spells the bound needs nothing.
        let mut uf = UnionFind::new();
        let rigid = uf.fresh(Content::Rigid(Name::new("number")));
        let num = uf.fresh(Content::FlexSuper(SuperType::Number));
        assert!(uf.unify(rigid, num).is_ok());
        assert!(uf.rigid_missing.is_empty());
    }

    #[test]
    fn distinct_rigids_clash_same_rigid_ok() {
        // Same skolem name unifies (both occurrences of `a` in `a -> a`).
        let mut uf = UnionFind::new();
        let a1 = uf.fresh(Content::Rigid(Name::new("a")));
        let a2 = uf.fresh(Content::Rigid(Name::new("a")));
        assert!(uf.unify(a1, a2).is_ok());
        // Distinct skolems clash at the primitive level (two distinct
        // result-position quantifiers forced together by the body).
        let mut uf = UnionFind::new();
        let a = uf.fresh(Content::Rigid(Name::new("a")));
        let b = uf.fresh(Content::Rigid(Name::new("b")));
        assert!(uf.unify(a, b).is_err());
    }
    fn record_of(uf: &mut UnionFind, n: usize) -> TyVarId {
        let int = uf.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])));
        let fields: BTreeMap<Name, TyVarId> =
            (0..n).map(|i| (Name::new(&format!("f{i}")), int)).collect();
        uf.fresh(Content::Structure(FlatTy::Record(fields, None)))
    }

    /// Binding a variable to a record moves the record into the merged root:
    /// no field map is copied, on either side of the pair, and the variable
    /// reads back the record.
    #[test]
    fn binding_a_variable_moves_the_structure() {
        for flex_first in [true, false] {
            let mut uf = UnionFind::new();
            let rec = record_of(&mut uf, 500);
            let a = uf.fresh_flex();
            let before = uf.record_copies;
            let res = if flex_first {
                uf.unify(a, rec)
            } else {
                uf.unify(rec, a)
            };
            assert!(res.is_ok());
            assert_eq!(uf.record_copies, before, "a record field map was copied");
            assert!(matches!(
                uf.content(a),
                Content::Structure(FlatTy::Record(fs, None)) if fs.len() == 500
            ));
            assert_eq!(uf.find(a), uf.find(rec));
        }
    }

    /// The occurs check still refuses an infinite type through the moving
    /// path, and commits both sides to `Error`.
    #[test]
    fn occurs_failure_still_commits_error() {
        let mut uf = UnionFind::new();
        let a = uf.fresh_flex();
        let list = uf.fresh(Content::Structure(FlatTy::App(Name::new("List"), vec![a])));
        assert!(uf.unify(a, list).is_err());
        assert!(matches!(uf.content(a), Content::Error));
        assert!(matches!(uf.content(list), Content::Error));
    }

    /// The occurs check's reused marks: each call sees only its own visits,
    /// across many calls and across a wrap of the epoch counter.
    #[test]
    fn occurs_marks_are_per_call() {
        let mut uf = UnionFind::new();
        let a = uf.fresh_flex();
        let b = uf.fresh_flex();
        let pair = uf.fresh(Content::Structure(FlatTy::Tuple(vec![a, a])));
        for _ in 0..3 {
            assert!(uf.occurs(pair, a));
            assert!(!uf.occurs(pair, b));
        }
        uf.occurs_scratch.epoch = u32::MAX - 1;
        for _ in 0..4 {
            assert!(uf.occurs(pair, a));
            assert!(!uf.occurs(pair, b));
        }
        assert!(uf.occurs_scratch.epoch >= 1);
        // A clone carries no marks and still answers the same.
        let mut c = uf.clone();
        assert!(c.occurs(pair, a));
        assert!(!c.occurs(pair, b));
    }
}

#[cfg(test)]
mod sparse_reservation_storage_tests {
    use super::*;

    /// The real D2 pattern reserves a wide ground record at each update.
    /// Count physical slots, independently of inference work counters.
    #[test]
    fn ground_reservations_preserve_ids_without_phantom_storage() {
        for width in [128usize, 256] {
            let mut uf = UnionFind::new();
            let reserved_per_update = 2 * width + 1;
            for update in 0..width {
                uf.reserve_unreachable(reserved_per_update);
                let actual = uf.fresh_flex();
                assert_eq!(
                    actual.0 as usize,
                    update * (reserved_per_update + 1) + reserved_per_update
                );
            }
            assert_eq!(uf.var_count(), width * (reserved_per_update + 1));
            assert_eq!(
                uf.slots.stored_len(),
                width,
                "unreachable reservations consumed physical UF slots"
            );
        }
    }
}

#[cfg(test)]
mod gap_index_tests {
    use super::*;
    use crate::Ty;

    /// [`Slots::gap`] reads the block index (#350). Over a random mix of
    /// dense IDs, frozen ranges of every size, unreachable reservations
    /// (the extended last gap included) and snapshots, it gives for every
    /// ID the gap, or the count before it, that a binary search over the
    /// gaps gives.
    #[test]
    fn the_gap_index_finds_the_binary_searchs_gap() {
        let mut seed = 0x51u64;
        let mut next = |n: usize| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((seed >> 33) % n as u64) as usize
        };
        let mut interner = ground::ShapeInterner::default();
        let mut shapes = Vec::new();
        for n in [1usize, 2, 3, 40, 300, 700] {
            let ty = (0..n).fold(Ty::App(Name::new("Int"), vec![]), |acc, _| {
                Ty::Fun(
                    Box::new(Ty::App(Name::new("String"), vec![])),
                    Box::new(acc),
                )
            });
            shapes.push(interner.from_ty(&ty).unwrap());
        }
        let mut uf = UnionFind::new();
        let mut snapshots = Vec::new();
        for _ in 0..3000 {
            match next(6) {
                0 | 1 => {
                    uf.fresh_flex();
                }
                2 | 3 => {
                    let shape = shapes[next(shapes.len())].clone();
                    uf.try_fresh_ground(shape).unwrap();
                }
                4 => uf.reserve_unreachable(1 + next(600)),
                _ => {
                    if next(4) == 0 {
                        snapshots.push(uf.clone());
                    }
                }
            }
        }
        snapshots.push(uf);
        let mut checked = 0usize;
        for uf in &snapshots {
            let slots = &uf.slots;
            for id in 0..slots.len() + 3 {
                let want: Result<usize, usize> = match slots.skipped.first() {
                    None => Err(0),
                    Some(first) if id < first.start => Err(0),
                    Some(_) if id >= slots.skipped.last().unwrap().end => Err(slots.skipped_len),
                    Some(_) => {
                        let after = slots.skipped.partition_point(|g| g.end <= id);
                        let g = slots.skipped.get(after);
                        if id < g.start {
                            Err(g.before)
                        } else {
                            Ok(g.start)
                        }
                    }
                };
                let got = slots.gap(id).map(|g| g.start);
                assert_eq!(got, want, "gap of id {id}");
                checked += 1;
            }
        }
        assert!(checked > 100_000, "ids checked: {checked}");
    }
}

#[cfg(test)]
mod sparse_reservation_equivalence_tests {
    use super::*;

    // Allocate the holes physically in the oracle, just as the original UF did.
    fn gap(sparse: &mut UnionFind, dense: &mut UnionFind, count: usize) {
        sparse.reserve_unreachable(count);
        for _ in 0..count {
            dense.fresh_flex();
        }
        assert_eq!(sparse.var_count(), dense.var_count());
    }
    fn fresh_pair(sparse: &mut UnionFind, dense: &mut UnionFind, content: Content) -> TyVarId {
        let id = sparse.fresh(content.clone());
        assert_eq!(id, dense.fresh(content));
        id
    }
    fn compare(sparse: &mut UnionFind, dense: &mut UnionFind, ids: &[TyVarId]) {
        assert_eq!(sparse.var_count(), dense.var_count());
        for &id in ids {
            let sr = sparse.find(id);
            let dr = dense.find(id);
            assert_eq!(sr, dr);
            assert_eq!(sparse.rank(sr), dense.rank(dr));
            assert_eq!(
                format!("{:?}", sparse.content(id)),
                format!("{:?}", dense.content(id))
            );
        }
    }
    #[test]
    fn reserved_ids_preserve_dense_unification_and_clone_results() {
        let mut sparse = UnionFind::new();
        let mut dense = UnionFind::new();
        let int = fresh_pair(
            &mut sparse,
            &mut dense,
            Content::Structure(FlatTy::App(Name::new("Int"), vec![])),
        );
        gap(&mut sparse, &mut dense, 4);
        gap(&mut sparse, &mut dense, 0);
        gap(&mut sparse, &mut dense, 7); // adjacent reservations coalesce
        let a = fresh_pair(&mut sparse, &mut dense, Content::Flex);
        let b = fresh_pair(&mut sparse, &mut dense, Content::Flex);
        gap(&mut sparse, &mut dense, 3);
        let tuple = fresh_pair(
            &mut sparse,
            &mut dense,
            Content::Structure(FlatTy::Tuple(vec![a, int])),
        );
        let row = fresh_pair(&mut sparse, &mut dense, Content::Flex);
        let open = fresh_pair(
            &mut sparse,
            &mut dense,
            Content::Structure(FlatTy::Record(
                BTreeMap::from([(Name::new("x"), a)]),
                Some(row),
            )),
        );
        gap(&mut sparse, &mut dense, 19);
        let closed = fresh_pair(
            &mut sparse,
            &mut dense,
            Content::Structure(FlatTy::Record(
                BTreeMap::from([(Name::new("x"), int), (Name::new("y"), b)]),
                None,
            )),
        );
        let fun = fresh_pair(
            &mut sparse,
            &mut dense,
            Content::Structure(FlatTy::Fun(tuple, open)),
        );
        let f = fresh_pair(&mut sparse, &mut dense, Content::Flex);
        let ids = [int, a, b, tuple, row, open, closed, fun, f];
        for (left, right) in [(a, int), (open, closed), (f, fun)] {
            assert_eq!(
                sparse.unify(left, right).is_ok(),
                dense.unify(left, right).is_ok()
            );
            compare(&mut sparse, &mut dense, &ids);
        }
        // Clones retain the exact sparse ID space and independent mutations.
        let mut sc = sparse.clone();
        let mut dc = dense.clone();
        gap(&mut sc, &mut dc, 11);
        let infinite = fresh_pair(&mut sc, &mut dc, Content::Flex);
        let list = fresh_pair(
            &mut sc,
            &mut dc,
            Content::Structure(FlatTy::App(Name::new("List"), vec![infinite])),
        );
        assert!(sc.unify(infinite, list).is_err());
        assert!(dc.unify(infinite, list).is_err());
        compare(&mut sc, &mut dc, &[infinite, list]);
        compare(&mut sparse, &mut dense, &ids);
    }

    #[test]
    fn sparse_occurs_marks_follow_live_slots_and_epoch_wrap() {
        let mut uf = UnionFind::new();
        uf.reserve_unreachable(1000);
        let a = uf.fresh_flex();
        uf.reserve_unreachable(2000);
        let b = uf.fresh_flex();
        let pair = uf.fresh(Content::Structure(FlatTy::Tuple(vec![a, a])));
        uf.occurs_scratch.epoch = u32::MAX - 1;
        for _ in 0..4 {
            assert!(uf.occurs(pair, a));
            assert!(!uf.occurs(pair, b));
        }
        assert_eq!(uf.occurs_scratch.mark.len(), 3);
        let mut clone = uf.clone();
        assert!(clone.occurs(pair, a));
        assert!(!clone.occurs(pair, b));
        assert_eq!(clone.occurs_scratch.mark.len(), 3);
    }

    /// A snapshot is cheap (#350): cloning the store shares its slots, and a
    /// write after the clone copies only the chunk it touches, in either
    /// copy. The original and the clone stay independent.
    #[test]
    fn a_snapshot_copies_only_the_chunks_written_after_it() {
        let mut uf = UnionFind::new();
        let vars: Vec<TyVarId> = (0..100_000).map(|_| uf.fresh_flex()).collect();
        let int = uf.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])));
        let before = uf.slots.copied;
        let mut snap = uf.clone();
        // One write in the clone and one in the original, far apart.
        snap.unify(vars[3], int).unwrap();
        uf.unify(vars[90_000], int).unwrap();
        let copied = (snap.slots.copied - before) + (uf.slots.copied - before);
        assert!(
            copied <= 4 * 16_384,
            "a snapshot and two writes copied {copied} slots of {}",
            uf.slots.stored_len()
        );
        // Each copy sees only its own write.
        assert!(matches!(uf.content(vars[3]), Content::Flex));
        assert!(matches!(snap.content(vars[90_000]), Content::Flex));
        assert!(matches!(
            snap.content(vars[3]),
            Content::Structure(FlatTy::App(..))
        ));
        assert!(matches!(
            uf.content(vars[90_000]),
            Content::Structure(FlatTy::App(..))
        ));
        // Rolling back to the snapshot drops the original's write.
        uf = snap;
        assert!(matches!(uf.content(vars[90_000]), Content::Flex));
    }

    #[test]
    fn logical_id_exhaustion_is_checked_before_storage_or_literal_publication() {
        let mut uf = UnionFind::new();
        uf.reserve_unreachable(u32::MAX as usize);
        if usize::BITS > 32 {
            // The final representable ID is valid on hosts that can store its
            // one-past count. This allocates exactly one physical slot.
            assert_eq!(uf.fresh_flex(), TyVarId(u32::MAX));
            assert_eq!(uf.slots.stored_len(), 1);
        }
        let count = uf.var_count();
        let stored = uf.slots.stored_len();
        let literals = uf.int_literals.len();
        let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            uf.fresh(Content::FlexSuper(SuperType::IntLit));
        }));
        assert!(rejected.is_err());
        assert_eq!(uf.var_count(), count);
        assert_eq!(uf.slots.stored_len(), stored);
        assert_eq!(uf.int_literals.len(), literals);
    }

    #[test]
    #[should_panic(expected = "reserved unreachable type-variable ID was accessed")]
    fn reserved_holes_cannot_alias_live_slots() {
        let mut uf = UnionFind::new();
        uf.fresh_flex();
        uf.reserve_unreachable(5);
        uf.fresh_flex();
        uf.content(TyVarId(3));
    }
}

#[cfg(test)]
mod open_access_consumption_tests {
    use super::*;

    fn access(uf: &mut UnionFind, base: TyVarId, field: &str, fast: bool) -> TyVarId {
        let value = uf.fresh_flex();
        let row = uf.fresh_flex();
        let fields = BTreeMap::from([(Name::new(field), value)]);
        let rec = uf.fresh(Content::Structure(FlatTy::Record(
            fields.clone(),
            Some(row),
        )));
        if fast {
            let result = uf
                .unify_closed_record_fresh_row(base, rec, row, &fields, true)
                .unwrap_or_else(|| uf.unify(base, rec));
            assert!(result.is_ok());
        } else {
            assert!(uf.unify(base, rec).is_ok());
        }
        // As in Infer::infer_expr_inner Access, only the extracted value is
        // published. The constraint and its new extension never escape.
        value
    }

    fn open(uf: &mut UnionFind, row_content: Content) -> (TyVarId, TyVarId) {
        let row = uf.fresh(row_content);
        let base = uf.fresh(Content::Structure(FlatTy::Record(
            BTreeMap::new(),
            Some(row),
        )));
        (base, row)
    }

    fn same(fast: &UnionFind, slow: &UnionFind, live: &[TyVarId]) {
        // Snapshot inspection must not change either tested inference run.
        let (mut fast, mut slow) = (fast.clone(), slow.clone());
        assert_eq!(fast.var_count(), slow.var_count());
        assert_eq!(format!("{:?}", fast.pending), format!("{:?}", slow.pending));
        assert_eq!(
            format!("{:?}", fast.rigid_needs),
            format!("{:?}", slow.rigid_needs)
        );
        assert_eq!(
            format!("{:?}", fast.rigid_missing),
            format!("{:?}", slow.rigid_missing)
        );
        for &id in live {
            let fr = fast.find(id);
            let sr = slow.find(id);
            assert_eq!(fr, sr, "representative of {id:?}");
            assert_eq!(fast.rank(fr), slow.rank(sr), "rank of {id:?}");
            assert_eq!(
                format!("{:?}", fast.content(id)),
                format!("{:?}", slow.content(id)),
                "content of {id:?}"
            );
        }
    }

    /// Test-only RED on the original implementation: all accesses succeed,
    /// but copying the accumulated open row causes this final assertion to fail.
    #[test]
    fn repeated_open_singleton_access_does_not_copy_accumulated_fields() {
        let mut uf = UnionFind::new();
        let (base, _) = open(&mut uf, Content::Flex);
        for i in 0..128 {
            access(&mut uf, base, &format!("f{i}"), true);
        }
        for i in 0..128 {
            access(&mut uf, base, &format!("f{i}"), true);
        }
        assert_eq!(uf.record_copies, 0, "open Access copied accumulated fields");
    }

    #[test]
    fn consumed_access_matches_live_dense_roots_aliases_and_late_resolution() {
        let mut fast = UnionFind::new();
        let mut slow = UnionFind::new();
        let (base, old_row) = open(&mut fast, Content::Flex);
        assert_eq!((base, old_row), open(&mut slow, Content::Flex));
        let alias = fast.fresh_flex();
        assert_eq!(alias, slow.fresh_flex());
        assert!(fast.unify(old_row, alias).is_ok());
        assert!(slow.unify(old_row, alias).is_ok());
        let mut live = vec![base, old_row, alias];
        // Missing and existing fields; the initial old extension has a live
        // external alias and must retain its singleton constraints and rank.
        for field in ["a", "b", "a", "c", "b", "d"] {
            let f = access(&mut fast, base, field, true);
            assert_eq!(f, access(&mut slow, base, field, false));
            live.push(f);
            let Content::Structure(FlatTy::Record(_, Some(ext))) = fast.content(base) else {
                panic!("open base")
            };
            live.push(ext);
            same(&fast, &slow, &live);
        }
        let ext = *live.last().unwrap();
        let int = fast.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])));
        assert_eq!(
            int,
            slow.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])))
        );
        let tail = fast.fresh(Content::Structure(FlatTy::Record(
            BTreeMap::from([(Name::new("tail"), int)]),
            None,
        )));
        assert_eq!(
            tail,
            slow.fresh(Content::Structure(FlatTy::Record(
                BTreeMap::from([(Name::new("tail"), int)]),
                None
            )))
        );
        assert!(fast.unify(ext, tail).is_ok());
        assert!(slow.unify(ext, tail).is_ok());
        live.extend([int, tail]);
        same(&fast, &slow, &live);
        // A resolved extension must fall back through normalization, retaining
        // the newly supplied field and eventually closing the full record.
        let f = access(&mut fast, base, "tail", true);
        assert_eq!(f, access(&mut slow, base, "tail", false));
        live.push(f);
        same(&fast, &slow, &live);
    }

    #[test]
    fn consumed_access_preserves_later_infinite_rigid_and_mismatch_errors() {
        for kind in 0..3 {
            let mut fast = UnionFind::new();
            let mut slow = UnionFind::new();
            let (base, row) = open(&mut fast, Content::Flex);
            assert_eq!((base, row), open(&mut slow, Content::Flex));
            let f = access(&mut fast, base, "a", true);
            assert_eq!(f, access(&mut slow, base, "a", false));
            let g = access(&mut fast, base, "a", true);
            assert_eq!(g, access(&mut slow, base, "a", false));
            let (left, right) = match kind {
                0 => (f, base), // {a : itself} must still fail occurs.
                1 => {
                    let rigid = fast.fresh(Content::Rigid(Name::new("r")));
                    assert_eq!(rigid, slow.fresh(Content::Rigid(Name::new("r"))));
                    (base, rigid)
                }
                _ => {
                    let int = fast.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])));
                    assert_eq!(
                        int,
                        slow.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])))
                    );
                    assert!(fast.unify(f, int).is_ok());
                    assert!(slow.unify(f, int).is_ok());
                    let string =
                        fast.fresh(Content::Structure(FlatTy::App(Name::new("String"), vec![])));
                    assert_eq!(
                        string,
                        slow.fresh(Content::Structure(FlatTy::App(Name::new("String"), vec![])))
                    );
                    (g, string)
                }
            };
            let fe = fast.unify(left, right).expect_err("same refusal").message;
            let se = slow.unify(left, right).expect_err("same refusal").message;
            assert_eq!(fe, se);
            same(&fast, &slow, &[base, row, f, g, left, right]);
        }
    }

    #[test]
    fn non_plain_and_resolved_rows_keep_the_general_path() {
        for content in [
            Content::Rigid(Name::new("r")),
            Content::FlexSuper(SuperType::Number),
            Content::Error,
            Content::Structure(FlatTy::Record(BTreeMap::new(), None)),
        ] {
            let mut uf = UnionFind::new();
            let (base, _) = open(&mut uf, content);
            let value = uf.fresh_flex();
            let row = uf.fresh_flex();
            let fields = BTreeMap::from([(Name::new("a"), value)]);
            let rec = uf.fresh(Content::Structure(FlatTy::Record(
                fields.clone(),
                Some(row),
            )));
            assert!(uf
                .unify_closed_record_fresh_row(base, rec, row, &fields, true)
                .is_none());
        }
    }
    #[test]
    fn held_old_content_and_raw_row_republication_preserve_late_constraints() {
        for existing in [false, true] {
            let (mut fast, mut slow) = (UnionFind::new(), UnionFind::new());
            let int = fast.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])));
            assert_eq!(
                int,
                slow.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])))
            );
            let old_row = fast.fresh_flex();
            assert_eq!(old_row, slow.fresh_flex());
            let base = fast.fresh(Content::Structure(FlatTy::Record(
                BTreeMap::from([(Name::new("a"), int)]),
                Some(old_row),
            )));
            assert_eq!(
                base,
                slow.fresh(Content::Structure(FlatTy::Record(
                    BTreeMap::from([(Name::new("a"), int)]),
                    Some(old_row)
                )))
            );
            let mut live = vec![base, old_row, int];
            // Give the base external aliases and rank2 using real unions.
            for _ in 0..2 {
                let a = fast.fresh_flex();
                assert_eq!(a, slow.fresh_flex());
                let b = fast.fresh_flex();
                assert_eq!(b, slow.fresh_flex());
                assert!(fast.unify(a, b).is_ok());
                assert!(slow.unify(a, b).is_ok());
                assert!(fast.unify(base, a).is_ok());
                assert!(slow.unify(base, a).is_ok());
                live.extend([a, b]);
            }
            // Hold an unpublished owned Content copy and a raw OLD row ID
            // across consumption. Neither may lose a later constraint.
            let held_fast = fast.content(base);
            let held_slow = slow.content(base);
            let value = access(&mut fast, base, if existing { "a" } else { "b" }, true);
            assert_eq!(
                value,
                access(&mut slow, base, if existing { "a" } else { "b" }, false)
            );
            live.push(value);
            same(&fast, &slow, &live);
            let published = fast.fresh(held_fast);
            assert_eq!(published, slow.fresh(held_slow));
            // Publish a SECOND raw incoming old-row edge only AFTER the fast
            // path. The new Access row is not this externally retained row.
            let raw = fast.fresh(Content::Structure(FlatTy::Record(
                BTreeMap::new(),
                Some(old_row),
            )));
            assert_eq!(
                raw,
                slow.fresh(Content::Structure(FlatTy::Record(
                    BTreeMap::new(),
                    Some(old_row)
                )))
            );
            let string = fast.fresh(Content::Structure(FlatTy::App(Name::new("String"), vec![])));
            assert_eq!(
                string,
                slow.fresh(Content::Structure(FlatTy::App(Name::new("String"), vec![])))
            );
            let mut tail_fields = BTreeMap::from([(Name::new("z"), string)]);
            if !existing {
                tail_fields.insert(Name::new("b"), string);
            }
            let tail = fast.fresh(Content::Structure(FlatTy::Record(
                tail_fields.clone(),
                None,
            )));
            assert_eq!(
                tail,
                slow.fresh(Content::Structure(FlatTy::Record(tail_fields, None)))
            );
            assert!(fast.unify(old_row, tail).is_ok());
            assert!(slow.unify(old_row, tail).is_ok());
            live.extend([published, raw, string, tail]);
            same(&fast, &slow, &live);
            for record in [published, raw] {
                let z = access(&mut fast, record, "z", true);
                assert_eq!(z, access(&mut slow, record, "z", false));
                live.push(z);
                assert_eq!(fast.find(z), fast.find(string));
                same(&fast, &slow, &live);
            }
            let boolean = fast.fresh(Content::Structure(FlatTy::App(Name::new("Bool"), vec![])));
            assert_eq!(
                boolean,
                slow.fresh(Content::Structure(FlatTy::App(Name::new("Bool"), vec![])))
            );
            let fe = fast
                .unify(value, boolean)
                .expect_err("late mismatch")
                .message;
            let se = slow
                .unify(value, boolean)
                .expect_err("late mismatch")
                .message;
            assert_eq!(fe, se);
            live.push(boolean);
            same(&fast, &slow, &live);
        }
    }

    #[test]
    fn multi_field_and_update_constraints_are_not_consumed_as_singleton_accesses() {
        for (count, fresh_values) in [(1usize, false), (2, true)] {
            let mut uf = UnionFind::new();
            let (base, _) = open(&mut uf, Content::Flex);
            let mut fields = BTreeMap::new();
            for i in 0..count {
                fields.insert(Name::new(&format!("f{i}")), uf.fresh_flex());
            }
            let row = uf.fresh_flex();
            let rec = uf.fresh(Content::Structure(FlatTy::Record(
                fields.clone(),
                Some(row),
            )));
            let before = uf.var_count();
            assert!(uf
                .unify_closed_record_fresh_row(base, rec, row, &fields, fresh_values)
                .is_none());
            assert_eq!(
                uf.var_count(),
                before,
                "refusal must not allocate shared rest/complements"
            );
            assert!(uf.unify(base, rec).is_ok());
        }
    }
}

#[cfg(test)]
mod accessor_export_tests {
    use super::*;

    fn accessor(uf: &mut UnionFind, fast: bool) -> (TyVarId, TyVarId, TyVarId) {
        let f = if fast {
            uf.fresh_accessor(Name::new("a"))
        } else {
            uf.fresh_accessor_reference(Name::new("a"))
        };
        let Content::Structure(FlatTy::Fun(rec, value)) = uf.content(f) else {
            panic!("function")
        };
        (f, rec, value)
    }
    fn closed(uf: &mut UnionFind, width: usize) -> TyVarId {
        let mut fields = BTreeMap::new();
        for i in 0..width {
            let value = uf.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])));
            fields.insert(
                Name::new(&if i == 0 {
                    "a".to_string()
                } else {
                    format!("extra{i}")
                }),
                value,
            );
        }
        uf.fresh(Content::Structure(FlatTy::Record(fields, None)))
    }
    fn close(
        uf: &mut UnionFind,
        rec: TyVarId,
        wide: TyVarId,
        reverse: bool,
    ) -> Result<(), Mismatch> {
        if reverse {
            uf.unify(wide, rec)
        } else {
            uf.unify(rec, wide)
        }
    }
    fn later_extra(uf: &mut UnionFind, record: TyVarId) -> Result<(), Mismatch> {
        let value = uf.fresh_flex();
        let row = uf.fresh_flex();
        let need = uf.fresh(Content::Structure(FlatTy::Record(
            BTreeMap::from([(Name::new("extra1"), value)]),
            Some(row),
        )));
        uf.unify(record, need)
    }
    fn state(uf: &mut UnionFind, roots: &[TyVarId], all_content: bool) -> String {
        let mut out = format!(
            "count={} pending={:?} needs={:?} missing={:?} literals={:?}",
            uf.var_count(),
            uf.pending,
            uf.rigid_needs,
            uf.rigid_missing,
            uf.int_literals
        );
        for i in 0..uf.var_count() {
            let id = TyVarId(i as u32);
            let root = uf.find(id);
            out.push_str(&format!("|{id:?}:{root:?}:{}", uf.rank(root)));
            if all_content || roots.contains(&id) {
                // Borrowed formatting exports no Content or row IDs.
                out.push_str(&format!(":{:?}", uf.slots.slot_for_test(root.0 as usize)));
            }
        }
        out
    }
    fn outcome(r: Result<(), Mismatch>) -> Result<(), String> {
        r.map_err(|e| e.message)
    }

    /// These use only the original UF API after factory construction. On the
    /// parked unsound prototype they lose the late extra field after closure.
    #[test]
    fn held_record_copy_republished_after_close_preserves_late_fields() {
        for reverse in [false, true] {
            let mut results = Vec::new();
            for fast in [true, false] {
                let mut uf = UnionFind::new();
                let (_, rec, _) = accessor(&mut uf, fast);
                let held = uf.content(rec);
                let wide = closed(&mut uf, 4);
                close(&mut uf, rec, wide, reverse).unwrap();
                let published = uf.fresh(held);
                later_extra(&mut uf, published).unwrap();
                results.push(state(&mut uf, &[], true));
            }
            assert_eq!(results[0], results[1]);
        }
    }
    #[test]
    fn snapshot_held_before_close_protects_source_and_snapshot() {
        for reverse in [false, true] {
            let mut results = Vec::new();
            for fast in [true, false] {
                let mut uf = UnionFind::new();
                let (_, rec, _) = accessor(&mut uf, fast);
                let mut snapshot = uf.clone();
                let wide = closed(&mut uf, 4);
                close(&mut uf, rec, wide, reverse).unwrap();
                let published = uf.fresh(snapshot.content(rec));
                later_extra(&mut uf, published).unwrap();
                results.push(state(&mut uf, &[], true));
                // Independently use the snapshot, not just original's side.
                let wide = closed(&mut snapshot, 4);
                close(&mut snapshot, rec, wide, reverse).unwrap();
                assert!(later_extra(&mut snapshot, rec).is_ok());
            }
            assert_eq!(results[0], results[1]);
        }
    }
    #[test]
    fn normalized_raw_row_republished_after_close_preserves_late_fields() {
        let mut results = Vec::new();
        for fast in [true, false] {
            let mut uf = UnionFind::new();
            let (_, rec, _) = accessor(&mut uf, fast);
            let (fields, row) = uf.normalize_record(BTreeMap::new(), Some(rec));
            assert!(row.is_some());
            let wide = closed(&mut uf, 4);
            close(&mut uf, rec, wide, false).unwrap();
            let published = uf.fresh(Content::Structure(FlatTy::Record(fields, row)));
            later_extra(&mut uf, published).unwrap();
            results.push(state(&mut uf, &[], true));
        }
        assert_eq!(results[0], results[1]);
    }
    #[test]
    fn unexported_accessor_preserves_all_ids_ranks_live_roots_and_failure_order() {
        for reverse in [false, true] {
            for field in [
                Content::Flex,
                Content::Rigid(Name::new("r")),
                Content::FlexSuper(SuperType::Number),
                Content::Error,
                Content::Structure(FlatTy::App(Name::new("String"), vec![])),
            ] {
                let mut runs = Vec::new();
                for fast in [true, false] {
                    let mut uf = UnionFind::new();
                    let (f, rec, value) = accessor(&mut uf, fast);
                    uf.set_content(value, field.clone());
                    // Structure-preserving owner movement through a Flex root.
                    let moved = uf.fresh_flex();
                    uf.unify(moved, rec).unwrap();
                    let wide = closed(&mut uf, 8);
                    let result = outcome(close(&mut uf, moved, wide, reverse));
                    let live = [f, rec, value, moved, wide];
                    runs.push((result, state(&mut uf, &live, false)));
                }
                assert_eq!(runs[0], runs[1], "reverse={reverse}, field={field:?}");
            }
        }
    }
    #[test]
    fn row_publication_mutation_and_generic_merge_revoke_before_late_constraints() {
        for mode in 0..4 {
            let mut runs = Vec::new();
            for fast in [true, false] {
                let mut uf = UnionFind::new();
                let (_, rec, _) = accessor(&mut uf, fast);
                // Real raw export, followed by each otherwise independent
                // mutation/publication route. Export itself must revoke first.
                let Content::Structure(FlatTy::Record(_, Some(row))) = uf.content(rec) else {
                    panic!("row")
                };
                let alias = match mode {
                    0 => uf.fresh(Content::Structure(FlatTy::Record(
                        BTreeMap::new(),
                        Some(row),
                    ))),
                    1 => {
                        let x = uf.fresh_flex();
                        uf.set_content(
                            x,
                            Content::Structure(FlatTy::Record(BTreeMap::new(), Some(row))),
                        );
                        x
                    }
                    2 => {
                        let x = uf.fresh_flex();
                        uf.unify(row, x).unwrap();
                        uf.fresh(Content::Structure(FlatTy::Record(BTreeMap::new(), Some(x))))
                    }
                    _ => {
                        let x = uf.fresh_flex();
                        uf.unify(x, row).unwrap();
                        uf.fresh(Content::Structure(FlatTy::Record(BTreeMap::new(), Some(x))))
                    }
                };
                let wide = closed(&mut uf, 4);
                close(&mut uf, rec, wide, false).unwrap();
                later_extra(&mut uf, alias).unwrap();
                let bad = uf.fresh(Content::Structure(FlatTy::Fun(row, row)));
                let result = outcome(uf.unify(row, bad));
                assert!(result.is_err());
                runs.push((result, state(&mut uf, &[], true)));
            }
            assert_eq!(runs[0], runs[1], "mode={mode}");
        }
    }
    #[test]
    fn snapshot_disable_survives_clear_rollback_and_new_factories() {
        fn send_sync<T: Send + Sync>() {}
        send_sync::<UnionFind>();
        let mut uf = UnionFind::new();
        let _ = accessor(&mut uf, true);
        let snapshot = uf.clone();
        for mut graph in [uf, snapshot] {
            graph.revoke_accessor_rows();
            let (_, rec, _) = accessor(&mut graph, true);
            assert!(
                graph.accessor_rows.disabled(),
                "snapshot disable survives clear/rollback"
            );
            assert!(
                !graph.accessor_rows.active(),
                "a new factory cannot mint after snapshot"
            );
            let held = graph.content(rec);
            let wide = closed(&mut graph, 4);
            close(&mut graph, rec, wide, false).unwrap();
            let alias = graph.fresh(held);
            later_extra(&mut graph, alias).unwrap();
            assert!(!graph.accessor_rows.active());
        }
    }
    #[test]
    fn unexported_wide_accessor_does_not_copy_dead_complement() {
        let mut copies = Vec::new();
        for fast in [true, false] {
            let mut uf = UnionFind::new();
            let (_, rec, _) = accessor(&mut uf, fast);
            let wide = closed(&mut uf, 128);
            close(&mut uf, rec, wide, false).unwrap();
            copies.push(uf.record_copies_for_test());
        }
        assert!(
            copies[0] * 2 < copies[1],
            "fast={} reference={}",
            copies[0],
            copies[1]
        );
    }
    #[test]
    fn raw_mutation_and_publication_each_withdraw_factory_authority() {
        for mode in 0..6 {
            let mut uf = UnionFind::new();
            let (_, rec, _) = accessor(&mut uf, true);
            // Test-only borrowed inspection isolates individual revocation
            // boundaries. No production factory exposes this raw row.
            let row = match &uf.slots.slot_for_test(rec.0 as usize) {
                Slot::Root {
                    content: Content::Structure(FlatTy::Record(_, Some(row))),
                    ..
                } => *row,
                _ => panic!("singleton"),
            };
            assert!(uf.accessor_rows.contains(&row));
            match mode {
                0 => {
                    uf.fresh(Content::Structure(FlatTy::Tuple(vec![row])));
                }
                1 => {
                    let x = uf.fresh_flex();
                    uf.set_content(x, Content::Structure(FlatTy::Fun(row, row)));
                }
                2 => {
                    uf.unify(row, row).unwrap();
                }
                3 => {
                    uf.set_content(row, Content::Flex);
                }
                4 => {
                    let x = uf.fresh_flex();
                    uf.unify(row, x).unwrap();
                }
                _ => {
                    let x = uf.fresh_flex();
                    uf.unify(x, row).unwrap();
                }
            }
            assert!(!uf.accessor_rows.contains(&row), "boundary {mode}");
        }
    }
    #[test]
    fn shared_field_occurs_failure_keeps_dense_publication_and_allocation_order() {
        for reverse in [false, true] {
            let mut runs = Vec::new();
            for fast in [true, false] {
                let mut uf = UnionFind::new();
                let (f, rec, value) = accessor(&mut uf, fast);
                let recursive = uf.fresh(Content::Structure(FlatTy::Fun(rec, value)));
                let other = uf.fresh_flex();
                let wide = uf.fresh(Content::Structure(FlatTy::Record(
                    BTreeMap::from([(Name::new("a"), recursive), (Name::new("extra1"), other)]),
                    None,
                )));
                let before = uf.var_count();
                let err = outcome(close(&mut uf, rec, wide, reverse));
                assert!(err.as_ref().is_err_and(|s| s.contains("infinite type")));
                assert_eq!(
                    uf.var_count(),
                    before,
                    "fallible shared field precedes complement allocation"
                );
                runs.push((
                    err,
                    state(&mut uf, &[f, rec, value, wide, recursive, other], true),
                ));
            }
            assert_eq!(runs[0], runs[1]);
        }
    }
    fn open_base(uf: &mut UnionFind, existing: bool) -> (TyVarId, TyVarId) {
        let row = uf.fresh_flex();
        let mut fields = BTreeMap::new();
        for name in if existing {
            vec!["a", "extra1", "other"]
        } else {
            vec!["extra1", "other"]
        } {
            let v = uf.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])));
            fields.insert(Name::new(name), v);
        }
        (
            uf.fresh(Content::Structure(FlatTy::Record(fields, Some(row)))),
            row,
        )
    }
    fn born_row(uf: &UnionFind, rec: TyVarId) -> TyVarId {
        match &uf.slots.slot_for_test(rec.0 as usize) {
            Slot::Root {
                content: Content::Structure(FlatTy::Record(_, Some(row))),
                ..
            } => *row,
            _ => panic!("new accessor record"),
        }
    }
    fn live_except(uf: &mut UnionFind, dead: &[TyVarId]) -> String {
        let dead: Vec<_> = dead.iter().map(|id| uf.find(*id)).collect();
        let live: Vec<_> = (0..uf.var_count())
            .map(|i| TyVarId(i as u32))
            .filter(|id| !dead.contains(&uf.find(*id)))
            .collect();
        state(uf, &live, false)
    }
    fn request(uf: &mut UnionFind, base: TyVarId, field: &str) -> Result<(), Mismatch> {
        let v = uf.fresh_flex();
        let row = uf.fresh_flex();
        let rec = uf.fresh(Content::Structure(FlatTy::Record(
            BTreeMap::from([(Name::new(field), v)]),
            Some(row),
        )));
        uf.unify(base, rec)
    }
    #[test]
    fn open_consumption_preserves_every_live_node_old_row_and_late_constraints() {
        for reverse in [false, true] {
            for existing in [false, true] {
                for ranked in [false, true] {
                    let mut runs = Vec::new();
                    for fast in [true, false] {
                        let mut uf = UnionFind::new();
                        let (base, old) = open_base(&mut uf, existing);
                        if ranked {
                            let alias = uf.fresh_flex();
                            uf.unify(old, alias).unwrap();
                        }
                        // This copy is deliberately held before the new accessor is
                        // born. Its OLD extension must retain ordinary constraints.
                        let held = uf.content(base);
                        let (_, rec, _) = accessor(&mut uf, fast);
                        let dead = born_row(&uf, rec);
                        let result = outcome(close(&mut uf, rec, base, reverse));
                        assert!(result.is_ok());
                        let before_late = live_except(&mut uf, &[dead]);
                        let alias = uf.fresh(held);
                        if !existing {
                            request(&mut uf, alias, "a").unwrap();
                        }
                        let need =
                            uf.fresh(Content::Structure(FlatTy::Record(BTreeMap::new(), None)));
                        let late = outcome(uf.unify(old, need));
                        runs.push((result, before_late, late, live_except(&mut uf, &[dead])));
                    }
                    assert_eq!(
                        runs[0], runs[1],
                        "reverse={reverse} existing={existing} ranked={ranked}"
                    );
                }
            }
        }
    }
    #[test]
    fn exported_open_accessor_rows_keep_held_copy_snapshot_and_normalized_aliases() {
        for mode in 0..3 {
            for reverse in [false, true] {
                let mut runs = Vec::new();
                for fast in [true, false] {
                    let mut uf = UnionFind::new();
                    let (base, _) = open_base(&mut uf, false);
                    let (_, rec, _) = accessor(&mut uf, fast);
                    let held = match mode {
                        0 => uf.content(rec),
                        1 => {
                            let mut snapshot = uf.clone();
                            snapshot.content(rec)
                        }
                        _ => {
                            let (fs, ext) = uf.normalize_record(BTreeMap::new(), Some(rec));
                            Content::Structure(FlatTy::Record(fs, ext))
                        }
                    };
                    close(&mut uf, rec, base, reverse).unwrap();
                    let alias = uf.fresh(held);
                    later_extra(&mut uf, alias).unwrap();
                    runs.push(state(&mut uf, &[], true));
                }
                assert_eq!(runs[0], runs[1], "mode={mode} reverse={reverse}");
            }
        }
    }
    #[test]
    fn open_shared_field_failure_publishes_rest_but_no_complements() {
        for reverse in [false, true] {
            let mut runs = Vec::new();
            for fast in [true, false] {
                let mut uf = UnionFind::new();
                let (base, _) = open_base(&mut uf, true);
                let (_, rec, value) = accessor(&mut uf, fast);
                uf.set_content(
                    value,
                    Content::Structure(FlatTy::App(Name::new("String"), vec![])),
                );
                let before = uf.var_count();
                let result = outcome(close(&mut uf, rec, base, reverse));
                assert!(result.is_err());
                assert_eq!(
                    uf.var_count(),
                    before + 1,
                    "only shared rest allocated before field failure"
                );
                runs.push((result, state(&mut uf, &[], true)));
            }
            assert_eq!(runs[0], runs[1]);
        }
    }
    #[test]
    fn open_old_row_occurs_failure_is_ignored_in_exact_complement_order() {
        for reverse in [false, true] {
            let mut runs = Vec::new();
            for fast in [true, false] {
                let mut uf = UnionFind::new();
                let (base, old) = open_base(&mut uf, false);
                let (_, rec, value) = accessor(&mut uf, fast);
                let dead = born_row(&uf, rec);
                // Preserve OLD as a literal plain-Flex root (rank1), while
                // making the meaningful old complement actually recursive.
                uf.unify(old, value).unwrap();
                let before = uf.var_count();
                let result = outcome(close(&mut uf, rec, base, reverse));
                assert!(
                    result.is_ok(),
                    "generic record merging ignores row complement errors"
                );
                assert_eq!(
                    uf.var_count(),
                    before + 3,
                    "rest and BOTH complements in e1/e2 order"
                );
                assert!(matches!(uf.content(old), Content::Error));
                runs.push((result, live_except(&mut uf, &[dead])));
            }
            assert_eq!(runs[0], runs[1], "reverse={reverse}");
        }
    }
    #[test]
    fn unsupported_open_extension_kinds_and_linked_roots_use_full_dense_fallback() {
        for mode in 0..5 {
            for reverse in [false, true] {
                let mut runs = Vec::new();
                for fast in [true, false] {
                    let mut uf = UnionFind::new();
                    let (base, old) = open_base(&mut uf, false);
                    match mode {
                        0 => uf.set_content(old, Content::Rigid(Name::new("r"))),
                        1 => uf.set_content(old, Content::FlexSuper(SuperType::Encodable)),
                        2 => uf.set_content(old, Content::Error),
                        3 => uf.set_content(
                            old,
                            Content::Structure(FlatTy::Record(BTreeMap::new(), None)),
                        ),
                        _ => {
                            let alias = uf.fresh_flex();
                            uf.unify(alias, old).unwrap();
                        }
                    }
                    let (_, rec, _) = accessor(&mut uf, fast);
                    let result = outcome(close(&mut uf, rec, base, reverse));
                    runs.push((result, state(&mut uf, &[], true)));
                }
                assert_eq!(runs[0], runs[1], "mode={mode} reverse={reverse}");
            }
        }
    }
    #[test]
    fn two_unexported_singleton_owners_keep_both_function_aliases_exact() {
        for reverse in [false, true] {
            let mut runs = Vec::new();
            for fast in [true, false] {
                let mut uf = UnionFind::new();
                let (f1, r1, _) = accessor(&mut uf, fast);
                let row1 = born_row(&uf, r1);
                let f2 = if fast {
                    uf.fresh_accessor(Name::new("other"))
                } else {
                    uf.fresh_accessor_reference(Name::new("other"))
                };
                let Content::Structure(FlatTy::Fun(r2, _)) = uf.content(f2) else {
                    panic!("function")
                };
                let row2 = born_row(&uf, r2);
                close(&mut uf, r1, r2, reverse).unwrap();
                // ra's singleton grant is selected first; the OTHER old row
                // stays in the full live-content oracle (never hide both).
                let dead = if reverse { row2 } else { row1 };
                runs.push(live_except(&mut uf, &[dead]));
                assert!(matches!(
                    uf.content(f1),
                    Content::Structure(FlatTy::Fun(_, _))
                ));
            }
            assert_eq!(runs[0], runs[1]);
        }
    }
}

#[cfg(test)]
mod ground_constructor_tests {
    use super::*;
    use crate::Ty;
    fn app(name: &str) -> Ty {
        Ty::App(Name::new(name), vec![])
    }
    fn fun(a: Ty, b: Ty) -> Ty {
        Ty::Fun(Box::new(a), Box::new(b))
    }
    fn sample() -> Ty {
        fun(
            app("Int"),
            fun(
                app("String"),
                Ty::Record(
                    vec![
                        (Name::new("a"), app("Int")),
                        (
                            Name::new("pair"),
                            Ty::Tuple(vec![app("Float"), app("Domain.Color")]),
                        ),
                    ],
                    None,
                ),
            ),
        )
    }
    fn eager(uf: &mut UnionFind, ty: &Ty) -> TyVarId {
        let flat = match ty {
            Ty::App(name, args) => {
                FlatTy::App(name.clone(), args.iter().map(|t| eager(uf, t)).collect())
            }
            Ty::Fun(a, b) => {
                let a = eager(uf, a);
                let b = eager(uf, b);
                FlatTy::Fun(a, b)
            }
            Ty::Record(fields, None) => FlatTy::Record(
                fields
                    .iter()
                    .map(|(n, t)| (n.clone(), eager(uf, t)))
                    .collect(),
                None,
            ),
            Ty::Tuple(xs) => FlatTy::Tuple(xs.iter().map(|t| eager(uf, t)).collect()),
            Ty::Unit => FlatTy::Unit,
            _ => panic!("non-ground test input"),
        };
        uf.fresh(Content::Structure(flat))
    }
    fn instance(uf: &mut UnionFind, ty: &Ty, fast: bool) -> TyVarId {
        if fast {
            uf.fresh_ground_constructor(GroundShape::constructor(ty).unwrap())
        } else {
            eager(uf, ty)
        }
    }
    fn ids(uf: &UnionFind) -> Vec<TyVarId> {
        (0..uf.var_count()).map(|i| TyVarId(i as u32)).collect()
    }
    fn snapshot(uf: &UnionFind, ids: &[TyVarId]) -> String {
        // Observing a separate snapshot must not thaw the measured SOURCE.
        let mut uf = uf.clone();
        for &id in ids {
            let _ = uf.content(id);
        }
        // Slots stored are not compared: a frozen node read here stays
        // frozen (#350 C3b), so the stored count is the representation's,
        // asserted by the tests that pin it, not a type fact.
        let mut out = format!(
            "count={} pending={:?} needs={:?} missing={:?} literals={:?}",
            uf.var_count(),
            uf.pending,
            uf.rigid_needs,
            uf.rigid_missing,
            uf.int_literals
        );
        for &id in ids {
            let root = uf.find(id);
            out.push_str(&format!(
                "|{id:?}:{root:?}:{}:{:?}",
                uf.rank(root),
                uf.content(id)
            ));
        }
        out
    }
    fn result(r: Result<(), Mismatch>) -> Result<(), String> {
        r.map_err(|e| e.message)
    }
    /// A field read, an open record and a failed field unify against a
    /// frozen closed record leave it frozen (#350 C3b): the access reads
    /// the field's id from the descriptor, the open record's row is a
    /// partial view of the record, and every class, type and error is the
    /// node-by-node build's.
    #[test]
    fn frozen_record_reads_rows_and_failures_thaw_nothing() {
        let ty = Ty::Record(
            vec![
                (Name::new("a"), app("Int")),
                (Name::new("b"), app("String")),
                (Name::new("c"), Ty::Unit),
            ],
            None,
        );
        for bad in [false, true] {
            let mut runs = Vec::new();
            for fast in [true, false] {
                let mut uf = UnionFind::new();
                let root = instance(&mut uf, &ty, fast);
                let val = uf.fresh_flex();
                let row = uf.fresh_flex();
                let fields = BTreeMap::from([(Name::new("a"), val)]);
                let rec = uf.fresh(Content::Structure(FlatTy::Record(
                    fields.clone(),
                    Some(row),
                )));
                let access = uf.unify_closed_record_fresh_row(root, rec, row, &fields, true);
                assert!(matches!(access, Some(Ok(()))));
                if fast {
                    assert!(matches!(
                        uf.slots.slot_for_test(uf.root_raw(root).0 as usize),
                        Slot::Frozen { .. }
                    ));
                }
                let v2 = if bad {
                    uf.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])))
                } else {
                    uf.fresh_flex()
                };
                let r2 = uf.fresh_flex();
                let open = uf.fresh(Content::Structure(FlatTy::Record(
                    BTreeMap::from([(Name::new("b"), v2)]),
                    Some(r2),
                )));
                let out = result(uf.unify(open, root));
                assert_eq!(out.is_err(), bad);
                if fast && !bad {
                    assert!(matches!(
                        uf.slots.slot_for_test(uf.root_raw(root).0 as usize),
                        Slot::Frozen { .. }
                    ));
                }
                // Every id's class and type (a kept frozen payload names its
                // own child ids, node by node the other side's: one class);
                // the row reads as the record without `b` in both builds.
                let mut uf = uf.clone();
                let state: Vec<(TyVarId, String)> = ids(&uf)
                    .into_iter()
                    .map(|id| (uf.find(id), uf.describe(id)))
                    .collect();
                runs.push((out, uf.var_count(), state));
            }
            assert_eq!(runs[0], runs[1], "bad {bad}");
        }
    }
    #[test]
    fn ground_factory_keeps_dense_live_ids_postorder_and_every_node() {
        let mut runs = Vec::new();
        for fast in [true, false] {
            let mut uf = UnionFind::new();
            let prefix = uf.fresh_flex();
            let root = instance(&mut uf, &sample(), fast);
            assert_eq!(root.0 as usize, uf.var_count() - 1);
            let next = uf.fresh_flex();
            assert_eq!(next.0, root.0 + 1);
            // Every node is a LIVE id, not a reserved hole, and only the
            // root is stored: the interior is a frozen range (#350 1d).
            assert!((0..uf.var_count()).all(|i| uf.slots.is_live_id(TyVarId(i as u32))));
            if fast {
                assert_eq!(uf.slots.stored_len(), 3, "prefix, root and next only");
            }
            assert_eq!(uf.rank(prefix), 0);
            runs.push(snapshot(&uf, &ids(&uf)));
        }
        assert_eq!(runs[0], runs[1]);
    }
    #[test]
    fn raw_interior_rewrite_thaws_ancestors_before_late_infinite_type() {
        let mut runs = Vec::new();
        for fast in [true, false] {
            let mut uf = UnionFind::new();
            let root = instance(&mut uf, &sample(), fast);
            let child = TyVarId(0);
            uf.set_content_for_test(child, Content::Flex);
            let error = result(uf.unify(child, root));
            assert!(error.as_ref().is_err_and(|e| e.contains("infinite type")));
            runs.push((error, snapshot(&uf, &ids(&uf))));
        }
        assert_eq!(runs[0], runs[1]);
    }
    #[test]
    fn private_payload_moves_keep_both_orientations_and_rank_winners() {
        for reverse in [false, true] {
            for ranked in [false, true] {
                let mut runs = Vec::new();
                for fast in [true, false] {
                    let mut uf = UnionFind::new();
                    let alias = uf.fresh_flex();
                    if ranked {
                        let other = uf.fresh_flex();
                        uf.unify(alias, other).unwrap();
                    }
                    let child = TyVarId(uf.var_count() as u32);
                    let root = instance(&mut uf, &sample(), fast);
                    if reverse {
                        uf.unify(root, alias).unwrap()
                    } else {
                        uf.unify(alias, root).unwrap()
                    }
                    uf.set_content_for_test(child, Content::Flex);
                    let error = result(uf.unify(child, alias));
                    assert!(error.is_err());
                    runs.push((error, snapshot(&uf, &ids(&uf))));
                }
                assert_eq!(runs[0], runs[1], "reverse={reverse} ranked={ranked}");
            }
        }
    }
    #[test]
    fn fresh_and_set_raw_child_publication_expose_before_semantic_rewrite() {
        for via_set in [false, true] {
            let mut runs = Vec::new();
            for fast in [true, false] {
                let mut uf = UnionFind::new();
                let root = instance(&mut uf, &sample(), fast);
                let raw = Content::Structure(FlatTy::Tuple(vec![TyVarId(0)]));
                let edge = if via_set {
                    let x = uf.fresh_flex();
                    uf.set_content_for_test(x, raw);
                    x
                } else {
                    uf.fresh(raw)
                };
                uf.set_content_for_test(TyVarId(0), Content::Flex);
                let error = result(uf.unify(TyVarId(0), edge));
                assert!(error.is_err());
                let other = result(uf.unify(TyVarId(0), root));
                runs.push((error, other, snapshot(&uf, &ids(&uf))));
            }
            assert_eq!(runs[0], runs[1], "via_set={via_set}");
        }
    }
    #[test]
    fn old_snapshot_content_republished_after_source_root_move_is_not_stale() {
        for reverse in [false, true] {
            let mut runs = Vec::new();
            for fast in [true, false] {
                let mut uf = UnionFind::new();
                let root = instance(&mut uf, &sample(), fast);
                let mut old = uf.clone();
                let moved = uf.fresh_flex();
                if reverse {
                    uf.unify(root, moved).unwrap()
                } else {
                    uf.unify(moved, root).unwrap()
                }
                let held = old.content(root);
                let alias = uf.fresh(held);
                uf.set_content_for_test(TyVarId(0), Content::Flex);
                let error = result(uf.unify(TyVarId(0), alias));
                assert!(error.is_err());
                // Old snapshot still has its own unchanged ground meaning.
                let fresh = old.fresh_flex();
                old.unify(fresh, root).unwrap();
                runs.push((error, snapshot(&uf, &ids(&uf)), snapshot(&old, &ids(&old))));
            }
            assert_eq!(runs[0], runs[1], "reverse={reverse}");
        }
    }
    #[test]
    fn failed_unify_ground_ancestor_counterexample_remains_an_occurs_error() {
        let mut runs = Vec::new();
        for fast in [true, false] {
            let mut uf = UnionFind::new();
            let ground = instance(&mut uf, &fun(app("Int"), app("Int")), fast);
            let parent = uf.fresh(Content::Structure(FlatTy::Tuple(vec![ground])));
            let b = uf.fresh_flex();
            let other = uf.fresh(Content::Structure(FlatTy::Fun(ground, b)));
            let first = result(uf.unify(other, ground));
            assert!(first.is_err());
            let later = result(uf.unify(b, parent));
            assert!(later.as_ref().is_err_and(|e| e.contains("infinite type")));
            runs.push((first, later, snapshot(&uf, &ids(&uf))));
        }
        assert_eq!(runs[0], runs[1]);
    }
    #[test]
    fn bounds_rigids_nominals_and_error_recovery_have_dense_failure_state() {
        for mode in 0..6 {
            let mut runs = Vec::new();
            for fast in [true, false] {
                let mut uf = UnionFind::new();
                let root = instance(&mut uf, &sample(), fast);
                let constraint = uf.fresh(match mode {
                    0 => Content::FlexSuper(SuperType::Number),
                    1 => Content::FlexSuper(SuperType::Encodable),
                    2 => Content::FlexSuper(SuperType::Comparable),
                    3 => Content::Rigid(Name::new("r")),
                    4 => Content::Error,
                    _ => Content::Structure(FlatTy::App(Name::new("Foreign.Other"), vec![])),
                });
                let error = result(uf.unify(root, constraint));
                assert_eq!(error.is_ok(), mode == 4);
                let b = uf.fresh_flex();
                let follow = result(uf.unify(b, root));
                runs.push((error, follow, snapshot(&uf, &ids(&uf))));
            }
            assert_eq!(runs[0], runs[1], "mode={mode}");
        }
    }
    #[test]
    fn normalizer_export_keeps_original_children_and_late_alias_occurs() {
        let ty = sample();
        let shape = GroundShape::constructor(&ty).unwrap();
        let record = shape
            .flat_for_test()
            .nodes
            .iter()
            .position(|n| matches!(n, flat::GroundNode::Record(_)))
            .unwrap();
        for raw_fields in [false, true] {
            let mut runs = Vec::new();
            for fast in [true, false] {
                let mut uf = UnionFind::new();
                let root = instance(&mut uf, &ty, fast);
                let (fields, ext) = if raw_fields {
                    uf.normalize_record(BTreeMap::from([(Name::new("a"), TyVarId(0))]), None)
                } else {
                    uf.normalize_record(BTreeMap::new(), Some(TyVarId(record as u32)))
                };
                // The frozen owner ancestor stays frozen (#350 C3b): a use of
                // an interior id thaws nothing. The late raw rewrite below
                // makes the store stale, so the ancestor is then read through
                // its children, and the result is node by node's.
                if fast {
                    assert!(matches!(
                        &uf.slots.slot_for_test(root.0 as usize),
                        Slot::Frozen { .. }
                    ));
                }
                assert!(ext.is_none());
                let child = fields[&Name::new("a")];
                let alias = uf.fresh(Content::Structure(FlatTy::Record(fields, ext)));
                uf.set_content_for_test(child, Content::Flex);
                let error = result(uf.unify(child, alias));
                assert!(error.is_err());
                runs.push((error, snapshot(&uf, &ids(&uf))));
            }
            assert_eq!(runs[0], runs[1], "raw_fields={raw_fields}");
        }
    }
    #[test]
    fn sparse_prefix_and_overflow_keep_live_children_and_reject_before_publication() {
        let shape = GroundShape::constructor(&sample()).unwrap();
        let mut runs = Vec::new();
        for fast in [true, false] {
            let mut uf = UnionFind::new();
            let first = uf.fresh_flex();
            uf.reserve_unreachable(100);
            let start = uf.var_count();
            let root = instance(&mut uf, &sample(), fast);
            let after = uf.fresh_flex();
            let mut live = vec![first];
            live.extend((start..uf.var_count()).map(|i| TyVarId(i as u32)));
            assert_eq!(after.0, root.0 + 1);
            if fast {
                assert_eq!(uf.slots.stored_len(), 3, "first, the root and after only");
            }
            assert!(live.iter().all(|&id| uf.slots.is_live_id(id)));
            runs.push(snapshot(&uf, &live));
        }
        assert_eq!(runs[0], runs[1]);
        let mut uf = UnionFind::new();
        uf.reserve_unreachable(u32::MAX as usize);
        let before = (uf.var_count(), uf.slots.stored_len(), uf.int_literals.len());
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || uf.fresh_ground_constructor(shape)
        ))
        .is_err());
        assert_eq!(
            before,
            (uf.var_count(), uf.slots.stored_len(), uf.int_literals.len())
        );
    }
    #[test]
    fn descriptors_refuse_vars_errors_open_rows_and_duplicate_record_fields() {
        for ty in [
            Ty::Var(Name::new("a")),
            Ty::Error,
            Ty::Record(vec![], Some(Name::new("r"))),
            Ty::Record(
                vec![
                    (Name::new("a"), app("Int")),
                    (Name::new("a"), app("String")),
                ],
                None,
            ),
        ] {
            assert!(GroundShape::constructor(&fun(ty, Ty::Unit)).is_none());
        }
        // A ground type of any shape has a descriptor (#350, P3).
        assert_eq!(GroundShape::constructor(&Ty::Unit).unwrap().len(), 1);
        assert_eq!(
            GroundShape::constructor(&Ty::Tuple(vec![app("Int"), Ty::Unit]))
                .unwrap()
                .len(),
            3
        );
    }
    /// #350 P3: a maximal ground sub-tree of ANY shape is one frozen
    /// instance. A random type (ground and open parts, error types, rigid,
    /// int-literal and plain variables, bare and qualified names, records
    /// with a field twice) is built node by node and with its maximal ground
    /// sub-trees frozen, then the same random operations run on both: unify
    /// any two ids (interior ids included), publish a fresh structure over
    /// raw ids, read a content, take a snapshot, roll back to it. Every result
    /// and the final state are equal.
    #[test]
    fn frozen_ground_subtrees_match_the_node_by_node_build_under_random_operations() {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 = self
                    .0
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                self.0 >> 33
            }
            fn below(&mut self, n: usize) -> usize {
                (self.next() % n as u64) as usize
            }
        }
        const NAMES: [&str; 5] = ["Int", "Basics.Int", "String", "Domain.Color", "Color"];
        const VARS: [&str; 4] = ["a", "b", "lit", "r"];
        fn gen(r: &mut Rng, depth: usize) -> Ty {
            if depth == 0 || r.below(3) == 0 {
                return match r.below(9) {
                    0 => Ty::Var(Name::new(VARS[r.below(VARS.len())])),
                    1 => Ty::Error,
                    2 => Ty::Unit,
                    _ => app(NAMES[r.below(NAMES.len())]),
                };
            }
            match r.below(5) {
                0 => fun(gen(r, depth - 1), gen(r, depth - 1)),
                1 => Ty::App(
                    Name::new(["List", "Maybe", "Dict", "Std.Db.Row"][r.below(4)]),
                    (0..1 + r.below(2)).map(|_| gen(r, depth - 1)).collect(),
                ),
                2 => Ty::Tuple((0..2 + r.below(2)).map(|_| gen(r, depth - 1)).collect()),
                _ => {
                    let n = 1 + r.below(4);
                    let twice = r.below(6) == 0;
                    let fields = (0..n)
                        .map(|i| {
                            let i = if twice && i == n - 1 { 0 } else { i };
                            (Name::new(&format!("f{i}")), gen(r, depth - 1))
                        })
                        .collect();
                    let ext = (r.below(4) == 0).then(|| Name::new("row"));
                    Ty::Record(fields, ext)
                }
            }
        }
        fn var(uf: &mut UnionFind, name: &str, vars: &mut BTreeMap<String, TyVarId>) -> TyVarId {
            if let Some(v) = vars.get(name) {
                return *v;
            }
            let v = uf.fresh(match name {
                "lit" => Content::FlexSuper(SuperType::IntLit),
                "r" => Content::Rigid(Name::new("r")),
                _ => Content::Flex,
            });
            vars.insert(name.to_string(), v);
            v
        }
        fn build(
            uf: &mut UnionFind,
            ty: &Ty,
            frozen: bool,
            vars: &mut BTreeMap<String, TyVarId>,
        ) -> TyVarId {
            if frozen {
                if let Some(shape) = GroundShape::constructor(ty) {
                    if shape.len() >= 2 {
                        return uf.fresh_ground_constructor(shape);
                    }
                }
            }
            let flat = match ty {
                Ty::Var(n) => return var(uf, n.as_str(), vars),
                Ty::Error => return uf.fresh(Content::Error),
                Ty::Unit => FlatTy::Unit,
                Ty::App(name, args) => FlatTy::App(
                    name.clone(),
                    args.iter().map(|t| build(uf, t, frozen, vars)).collect(),
                ),
                Ty::Fun(a, b) => {
                    let a = build(uf, a, frozen, vars);
                    let b = build(uf, b, frozen, vars);
                    FlatTy::Fun(a, b)
                }
                Ty::Tuple(xs) => {
                    FlatTy::Tuple(xs.iter().map(|t| build(uf, t, frozen, vars)).collect())
                }
                Ty::Record(fields, ext) => {
                    let mut map = BTreeMap::new();
                    for (n, t) in fields {
                        let v = build(uf, t, frozen, vars);
                        map.insert(n.clone(), v);
                    }
                    let ext = ext.as_ref().map(|e| var(uf, e.as_str(), vars));
                    FlatTy::Record(map, ext)
                }
            };
            uf.fresh(Content::Structure(flat))
        }
        let mut froze = 0usize;
        for seed in 0..400u64 {
            let mut runs = Vec::new();
            // The third run is node by node with the occurs check walking
            // whole classes, the reference of the occurs bounds (#350 C3b).
            for (frozen, whole_walk) in [(true, false), (false, false), (false, true)] {
                FORCE_NO_OCCURS_PRUNE.with(|f| f.set(whole_walk));
                let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
                let mut uf = UnionFind::new();
                let mut vars = BTreeMap::new();
                let mut roots = Vec::new();
                for _ in 0..1 + r.below(4) {
                    let ty = gen(&mut r, 4);
                    roots.push(build(&mut uf, &ty, frozen, &mut vars));
                }
                if frozen {
                    froze += uf.frozen_slots_for_test();
                }
                let mut log = Vec::new();
                let mut snap: Option<UnionFind> = None;
                for _ in 0..30 {
                    let n = uf.var_count();
                    let (x, y) = (TyVarId(r.below(n) as u32), TyVarId(r.below(n) as u32));
                    match r.below(10) {
                        0..=4 => log.push(format!("unify {:?}", result(uf.unify(x, y)))),
                        5 => snap = Some(uf.clone()),
                        6 => {
                            if let Some(s) = &snap {
                                uf = s.clone();
                                log.push("rollback".into());
                            }
                        }
                        7 => log.push(format!("content {:?}", uf.content(x))),
                        8 => {
                            let t = uf.fresh(Content::Structure(FlatTy::Tuple(vec![x, y])));
                            log.push(format!("tuple {t:?}"));
                        }
                        _ => {
                            let f = uf.fresh(Content::Structure(FlatTy::Fun(x, y)));
                            log.push(format!("fun {f:?} {:?}", result(uf.unify(f, x))));
                        }
                    }
                }
                FORCE_NO_OCCURS_PRUNE.with(|f| f.set(false));
                runs.push((roots, log, snapshot(&uf, &ids(&uf))));
            }
            assert_eq!(runs[0], runs[1], "seed {seed}");
            assert_eq!(runs[1], runs[2], "occurs bounds, seed {seed}");
        }
        assert!(froze > 400, "the random types froze only {froze} slots");
    }
    #[test]
    fn one_level_tails_bound_actual_occurs_and_materialization_work() {
        let width = 128usize;
        let mut ty = Ty::Record(
            (0..width)
                .map(|i| (Name::new(&format!("f{i}")), app("String")))
                .collect(),
            None,
        );
        for _ in 0..width {
            ty = fun(app("String"), ty);
        }
        let count = GroundShape::constructor(&ty).unwrap().len();
        let mut runs = Vec::new();
        for fast in [true, false] {
            // The reference walks whole classes, as before the occurs bounds.
            FORCE_NO_OCCURS_PRUNE.with(|f| f.set(!fast));
            let mut uf = UnionFind::new();
            let mut cur = instance(&mut uf, &ty, fast);
            let keep = uf.fresh(Content::Structure(FlatTy::Tuple(vec![cur])));
            for i in 0..width {
                let Content::Structure(FlatTy::Fun(_, tail)) = uf.content(cur) else {
                    panic!("function tail")
                };
                let b = uf.fresh_flex();
                if i % 2 == 0 {
                    uf.unify(b, tail).unwrap()
                } else {
                    uf.unify(tail, b).unwrap()
                }
                cur = b;
            }
            let work = (uf.occurs_steps, uf.ground_materializations);
            if fast {
                assert!(
                    work.1 <= count as u64,
                    "a descriptor node materializes at most once"
                );
                assert!(work.0 <= width as u64);
            }
            let state = snapshot(&uf, &ids(&uf));
            let _ = uf.content(keep);
            FORCE_NO_OCCURS_PRUNE.with(|f| f.set(false));
            runs.push((work, state));
        }
        assert_eq!(runs[0].1, runs[1].1);
        assert!(
            runs[0].0 .0 * 2 < runs[1].0 .0,
            "fast={:?} reference={:?}",
            runs[0].0,
            runs[1].0
        );
    }
    #[test]
    fn public_raw_child_failed_unify_cannot_leave_a_frozen_ancestor_ground() {
        let ty = fun(Ty::Unit, fun(app("Int"), app("Int")));
        let shape = GroundShape::constructor(&ty).unwrap();
        let nested = shape
            .flat_for_test()
            .nodes
            .iter()
            .position(|n| matches!(n, flat::GroundNode::Fun(..)))
            .unwrap();
        assert_ne!(nested, shape.len() - 1);
        let mut runs = Vec::new();
        for fast in [true, false] {
            let mut uf = UnionFind::new();
            let parent = instance(&mut uf, &ty, fast);
            let b = uf.fresh_flex();
            // Refers ONLY to the exposed root. The nested child remains
            // hidden until the raw unify below; no test setter is involved.
            let other = uf.fresh(Content::Structure(FlatTy::Fun(parent, b)));
            let first = result(uf.unify(other, TyVarId(nested as u32)));
            assert!(first.is_err());
            let later = result(uf.unify(b, parent));
            assert!(later.as_ref().is_err_and(|e| e.contains("infinite type")));
            runs.push((first, later, snapshot(&uf, &ids(&uf))));
        }
        assert_eq!(runs[0], runs[1]);
    }
}

#[cfg(test)]
mod forward_fresh_authority_tests {
    use super::*;
    fn int(uf: &mut UnionFind) -> TyVarId {
        uf.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])))
    }
    fn need_extra(uf: &mut UnionFind, record: TyVarId) -> Result<(), Mismatch> {
        let value = uf.fresh_flex();
        let row = uf.fresh_flex();
        let need = uf.fresh(Content::Structure(FlatTy::Record(
            BTreeMap::from([(Name::new("extra"), value)]),
            Some(row),
        )));
        uf.unify(record, need)
    }
    #[test]
    fn forward_accessor_row_keeps_preexisting_extra_field_alias() {
        for fast in [false, true] {
            let mut uf = UnionFind::new();
            // Original public fresh accepts this forward row without reading
            // it. Factory's value1,row2,record3,function4 make it live later.
            let alias = uf.fresh(Content::Structure(FlatTy::Record(
                BTreeMap::new(),
                Some(TyVarId(2)),
            )));
            let f = if fast {
                uf.fresh_accessor(Name::new("a"))
            } else {
                uf.fresh_accessor_reference(Name::new("a"))
            };
            let Content::Structure(FlatTy::Fun(rec, _)) = uf.content(f) else {
                panic!("accessor")
            };
            let a = int(&mut uf);
            let extra = int(&mut uf);
            let wide = uf.fresh(Content::Structure(FlatTy::Record(
                BTreeMap::from([(Name::new("a"), a), (Name::new("extra"), extra)]),
                None,
            )));
            uf.unify(rec, wide).unwrap();
            assert!(
                need_extra(&mut uf, alias).is_ok(),
                "forward row alias lost extra; fast={fast}"
            );
        }
    }
    #[test]
    fn forward_direct_access_row_keeps_preexisting_extra_field_alias() {
        for fast in [false, true] {
            let mut uf = UnionFind::new();
            let a = int(&mut uf);
            let base = uf.fresh(Content::Structure(FlatTy::Record(
                BTreeMap::from([(Name::new("a"), a), (Name::new("extra"), a)]),
                None,
            )));
            // Next allocations are value3,row4,constraint5.
            let alias = uf.fresh(Content::Structure(FlatTy::Record(
                BTreeMap::new(),
                Some(TyVarId(4)),
            )));
            let value = uf.fresh_flex();
            let row = uf.fresh_flex();
            let fields = BTreeMap::from([(Name::new("a"), value)]);
            let rec = uf.fresh(Content::Structure(FlatTy::Record(
                fields.clone(),
                Some(row),
            )));
            if fast {
                uf.unify_closed_record_fresh_row(base, rec, row, &fields, true)
                    .unwrap_or_else(|| uf.unify(base, rec))
                    .unwrap();
            } else {
                uf.unify(base, rec).unwrap();
            }
            assert!(
                need_extra(&mut uf, alias).is_ok(),
                "forward direct-access alias lost extra; fast={fast}"
            );
        }
    }
    #[test]
    fn forward_ground_instance_child_is_not_replaced_by_reserved_hole() {
        for fast in [false, true] {
            let mut uf = UnionFind::new();
            let a = int(&mut uf);
            let base = uf.fresh(Content::Structure(FlatTy::Record(
                BTreeMap::from([(Name::new("a"), a)]),
                None,
            )));
            let _watch = uf.fresh(Content::Structure(FlatTy::Tuple(vec![TyVarId(3)])));
            let ty = crate::Ty::Record(
                vec![(Name::new("a"), crate::Ty::App(Name::new("Int"), vec![]))],
                None,
            );
            let skipped = if fast {
                match uf.ground_instance_nodes(base, &ty) {
                    Some(n) => {
                        uf.reserve_unreachable(n);
                        true
                    }
                    None => false,
                }
            } else {
                false
            };
            if !skipped {
                let child = int(&mut uf);
                assert_eq!(child, TyVarId(3));
                let instance = uf.fresh(Content::Structure(FlatTy::Record(
                    BTreeMap::from([(Name::new("a"), child)]),
                    None,
                )));
                uf.unify(base, instance).unwrap();
            }
            assert!(
                matches!(uf.content(TyVarId(3)),Content::Structure(FlatTy::App(name,_)) if name.as_str()=="Int"),
                "forward watched child must remain live; fast={fast}"
            );
        }
    }
}

#[cfg(test)]
mod shared_fresh_authority_state_tests {
    use super::*;
    fn int(uf: &mut UnionFind) -> TyVarId {
        uf.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])))
    }
    fn request(uf: &mut UnionFind, base: TyVarId) -> Result<(), Mismatch> {
        let v = uf.fresh_flex();
        let row = uf.fresh_flex();
        let rec = uf.fresh(Content::Structure(FlatTy::Record(
            BTreeMap::from([(Name::new("extra"), v)]),
            Some(row),
        )));
        uf.unify(base, rec)
    }
    fn state(uf: &UnionFind, live: &[TyVarId]) -> String {
        let mut uf = uf.clone();
        let mut out=format!("count={} stored={} bad={} pending={:?} needs={:?} missing={:?} literals={:?} contra={}",
            uf.var_count(),uf.slots.stored_len(),uf.unproven_raw_edge,uf.pending,uf.rigid_needs,uf.rigid_missing,uf.int_literals,uf.contravariant);
        for &id in live {
            let r = uf.find(id);
            out.push_str(&format!(
                "|{id:?}:{r:?}:{}:{:?}",
                uf.rank(r),
                uf.content(id)
            ));
        }
        out
    }
    fn all(uf: &UnionFind) -> Vec<TyVarId> {
        (0..uf.var_count()).map(|i| TyVarId(i as u32)).collect()
    }
    #[test]
    fn every_public_edge_domain_and_setter_keeps_full_reference_state() {
        for domain in 0..5 {
            for via_set in [false, true] {
                let mut runs = Vec::new();
                for fast in [true, false] {
                    let mut uf = UnionFind::new();
                    let future = TyVarId(2);
                    let flat = match domain {
                        0 => FlatTy::App(Name::new("Box"), vec![future]),
                        1 => FlatTy::Tuple(vec![future]),
                        2 => FlatTy::Fun(future, future),
                        3 => FlatTy::Record(BTreeMap::from([(Name::new("child"), future)]), None),
                        _ => FlatTy::Record(BTreeMap::new(), Some(future)),
                    };
                    let ingress = if via_set {
                        let root = uf.fresh(Content::Structure(FlatTy::Unit));
                        uf.set_content_for_test(root, Content::Structure(flat));
                        root
                    } else {
                        uf.fresh(Content::Structure(flat))
                    };
                    assert_eq!(ingress, TyVarId(0));
                    let fun = if fast {
                        uf.fresh_accessor(Name::new("a"))
                    } else {
                        uf.fresh_accessor_reference(Name::new("a"))
                    };
                    let Content::Structure(FlatTy::Fun(rec, _)) = uf.content(fun) else {
                        panic!("function")
                    };
                    let a = int(&mut uf);
                    let extra = int(&mut uf);
                    let wide = uf.fresh(Content::Structure(FlatTy::Record(
                        BTreeMap::from([(Name::new("a"), a), (Name::new("extra"), extra)]),
                        None,
                    )));
                    uf.unify(rec, wide).unwrap();
                    request(&mut uf, future).unwrap();
                    runs.push(state(&uf, &all(&uf)));
                }
                assert_eq!(runs[0], runs[1], "domain={domain} via_set={via_set}");
            }
        }
    }
    #[test]
    fn denial_survives_discard_clone_and_two_preexisting_aliases() {
        for cloned in [false, true] {
            for fast in [true, false] {
                let mut runs = Vec::new();
                for direct in [fast, false] {
                    let mut uf = UnionFind::new();
                    let a = int(&mut uf);
                    let base = uf.fresh(Content::Structure(FlatTy::Record(
                        BTreeMap::from([(Name::new("a"), a), (Name::new("extra"), a)]),
                        None,
                    )));
                    let discarded = uf.fresh(Content::Structure(FlatTy::Record(
                        BTreeMap::new(),
                        Some(TyVarId(5)),
                    )));
                    let alias = uf.fresh(Content::Structure(FlatTy::Record(
                        BTreeMap::new(),
                        Some(TyVarId(5)),
                    )));
                    uf.set_content_for_test(discarded, Content::Structure(FlatTy::Unit));
                    if cloned {
                        uf = uf.clone();
                    }
                    let value = uf.fresh_flex();
                    let row = uf.fresh_flex();
                    assert_eq!(row, TyVarId(5));
                    let fields = BTreeMap::from([(Name::new("a"), value)]);
                    let rec = uf.fresh(Content::Structure(FlatTy::Record(
                        fields.clone(),
                        Some(row),
                    )));
                    if direct {
                        uf.unify_closed_record_fresh_row(base, rec, row, &fields, true)
                            .unwrap_or_else(|| uf.unify(base, rec))
                            .unwrap();
                    } else {
                        uf.unify(base, rec).unwrap();
                    }
                    request(&mut uf, alias).unwrap();
                    runs.push(state(&uf, &all(&uf)));
                }
                assert_eq!(runs[0], runs[1], "cloned={cloned} fast={fast}");
            }
        }
    }
    #[test]
    fn holes_are_not_eagerly_read_and_valid_sparse_prefix_keeps_authority() {
        let ty = crate::Ty::Record(
            vec![(Name::new("a"), crate::Ty::App(Name::new("Int"), vec![]))],
            None,
        );
        let mut uf = UnionFind::new();
        let a = int(&mut uf);
        let base = uf.fresh(Content::Structure(FlatTy::Record(
            BTreeMap::from([(Name::new("a"), a)]),
            None,
        )));
        uf.reserve_unreachable(2);
        assert_eq!(
            uf.ground_instance_nodes(base, &ty),
            Some(2),
            "a valid sparse prefix alone must not disable matching"
        );
        let watch = uf.fresh(Content::Structure(FlatTy::Tuple(vec![TyVarId(2)])));
        assert_eq!(uf.ground_instance_nodes(base, &ty), None);
        // Publication above must not panic. Ordinary use retains the exact old
        // sparse-hole failure, with no optimization silently swallowing it.
        let fresh = uf.fresh_flex();
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| uf.unify(fresh, watch)))
                .is_err()
        );
        let live = [a, base, watch, fresh];
        let _ = state(&uf, &live);
    }
    #[test]
    fn self_edge_is_deferred_and_overflow_precedes_ingress_metadata() {
        let mut uf = UnionFind::new();
        let self_node = uf.fresh(Content::Structure(FlatTy::Tuple(vec![TyVarId(0)])));
        assert_eq!(self_node, TyVarId(0));
        assert!(uf.unproven_raw_edge);
        let other = uf.fresh_flex();
        assert!(
            uf.unify(other, self_node).is_ok(),
            "ordinary finite visited-set behavior unchanged"
        );
        let mut exhausted = UnionFind::new();
        exhausted.reserve_unreachable(u32::MAX as usize);
        #[cfg(target_pointer_width = "64")]
        {
            exhausted.fresh(Content::Structure(FlatTy::Unit));
        }
        let before = (
            exhausted.var_count(),
            exhausted.slots.stored_len(),
            exhausted.int_literals.len(),
        );
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || exhausted.fresh(Content::Structure(FlatTy::Tuple(vec![TyVarId(0)])))
        ))
        .is_err());
        assert_eq!(
            before,
            (
                exhausted.var_count(),
                exhausted.slots.stored_len(),
                exhausted.int_literals.len()
            )
        );
        assert!(
            !exhausted.unproven_raw_edge,
            "failed allocation publishes no ingress authority change"
        );
    }
}

#[cfg(test)]
mod owned_application_tests {
    use super::*;
    fn app(uf: &mut UnionFind, name: &str) -> TyVarId {
        uf.fresh(Content::Structure(FlatTy::App(Name::new(name), vec![])))
    }
    fn ordinary(
        uf: &mut UnionFind,
        function: TyVarId,
        arg: TyVarId,
    ) -> (TyVarId, Result<(), Mismatch>) {
        let b = uf.fresh_flex();
        let expected = uf.fresh(Content::Structure(FlatTy::Fun(arg, b)));
        (b, uf.unify(function, expected))
    }
    fn apply(
        uf: &mut UnionFind,
        f: TyVarId,
        a: TyVarId,
        fast: bool,
    ) -> (TyVarId, Result<(), Mismatch>) {
        if fast {
            uf.unify_application(f, a)
        } else {
            ordinary(uf, f, a)
        }
    }
    fn outcome(r: Result<(), Mismatch>) -> Result<(), String> {
        r.map_err(|e| e.message)
    }
    fn state(uf: &UnionFind, live: &[TyVarId]) -> String {
        let mut uf = uf.clone();
        let mut out=format!("count={} stored={} bad={} pending={:?} needs={:?} missing={:?} literals={:?} contra={}",
            uf.var_count(),uf.slots.stored_len(),uf.unproven_raw_edge,uf.pending,uf.rigid_needs,uf.rigid_missing,uf.int_literals,uf.contravariant);
        for &id in live {
            let r = uf.find(id);
            out.push_str(&format!(
                "|{id:?}:{r:?}:{}:{:?}",
                uf.rank(r),
                uf.content(id)
            ));
        }
        out
    }
    fn all(uf: &UnionFind) -> Vec<TyVarId> {
        (0..uf.var_count()).map(|i| TyVarId(i as u32)).collect()
    }
    #[test]
    fn known_function_results_match_every_dense_node_rank_and_bound() {
        for kind in 0..8 {
            for wrong in [false, true] {
                for ranked in [false, true] {
                    let mut runs = Vec::new();
                    for fast in [true, false] {
                        let mut uf = UnionFind::new();
                        let param = app(&mut uf, "Int");
                        let result = match kind {
                            0 => uf.fresh_flex(),
                            1 => app(&mut uf, "Int"),
                            2 => uf.fresh(Content::Structure(FlatTy::Record(
                                BTreeMap::from([(Name::new("value"), param)]),
                                None,
                            ))),
                            3 => uf.fresh(Content::Structure(FlatTy::Fun(param, param))),
                            4 => uf.fresh(Content::Error),
                            5 => uf.fresh(Content::Rigid(Name::new("r"))),
                            6 => uf.fresh(Content::FlexSuper(SuperType::Number)),
                            _ => param,
                        };
                        let function = uf.fresh(Content::Structure(FlatTy::Fun(param, result)));
                        if ranked {
                            let alias = uf.fresh_flex();
                            uf.unify(alias, function).unwrap();
                        }
                        let arg = app(&mut uf, if wrong { "String" } else { "Int" });
                        let (b, answer) = apply(&mut uf, function, arg, fast);
                        let answer = outcome(answer);
                        assert_eq!(answer.is_err(), wrong);
                        runs.push((b, answer, state(&uf, &all(&uf))));
                    }
                    assert_eq!(
                        runs[0], runs[1],
                        "kind={kind} wrong={wrong} ranked={ranked}"
                    );
                }
            }
        }
    }
    #[test]
    fn record_argument_failure_keeps_contravariance_and_unbound_result() {
        for initial in [false, true] {
            let mut runs = Vec::new();
            for fast in [true, false] {
                let mut uf = UnionFind::new();
                uf.contravariant = initial;
                let int = app(&mut uf, "Int");
                let p = uf.fresh(Content::Structure(FlatTy::Record(
                    BTreeMap::from([(Name::new("need"), int)]),
                    None,
                )));
                let r = uf.fresh(Content::Structure(FlatTy::Record(
                    BTreeMap::from([(Name::new("out"), int)]),
                    None,
                )));
                let f = uf.fresh(Content::Structure(FlatTy::Fun(p, r)));
                let a = uf.fresh(Content::Structure(FlatTy::Record(
                    BTreeMap::from([(Name::new("other"), int)]),
                    None,
                )));
                let before = uf.var_count();
                let (b, result) = apply(&mut uf, f, a, fast);
                let result = outcome(result);
                assert!(result.is_err());
                assert_eq!(uf.var_count(), before + 2);
                assert!(matches!(uf.content(b), Content::Flex));
                assert_eq!(uf.contravariant, initial);
                runs.push((b, result, state(&uf, &all(&uf))));
            }
            assert_eq!(runs[0], runs[1]);
        }
    }
    #[test]
    fn function_argument_alias_and_existing_cycles_do_not_gain_a_false_result() {
        for mode in 0..4 {
            let mut runs = Vec::new();
            for fast in [true, false] {
                let mut uf = UnionFind::new();
                let p = uf.fresh_flex();
                let r = uf.fresh_flex();
                let f = uf.fresh(Content::Structure(FlatTy::Fun(p, r)));
                let arg = match mode {
                    0 => f,
                    1 => p,
                    2 => r,
                    _ => {
                        uf.set_content_for_test(r, Content::Structure(FlatTy::Fun(p, r)));
                        app(&mut uf, "Int")
                    }
                };
                let (b, result) = apply(&mut uf, f, arg, fast);
                runs.push((b, outcome(result), state(&uf, &all(&uf))));
            }
            assert_eq!(runs[0], runs[1], "mode={mode}");
        }
    }
    #[test]
    fn original_forward_result_id_must_still_report_infinite_type() {
        let mut runs = Vec::new();
        for fast in [false, true] {
            let mut uf = UnionFind::new();
            let unit = uf.fresh(Content::Structure(FlatTy::Unit));
            let tuple = uf.fresh(Content::Structure(FlatTy::Tuple(vec![TyVarId(3)])));
            let f = uf.fresh(Content::Structure(FlatTy::Fun(unit, tuple)));
            let (b, result) = apply(&mut uf, f, unit, fast);
            assert_eq!(b, TyVarId(3));
            let result = outcome(result);
            assert!(
                result.as_ref().is_err_and(|e| e.contains("infinite type")),
                "forward result silently accepted; fast={fast}"
            );
            runs.push((b, result, state(&uf, &all(&uf))));
        }
        assert_eq!(runs[0], runs[1]);
    }
    #[test]
    fn all_forward_edge_positions_setter_discard_and_clone_keep_error_state() {
        for domain in 0..5 {
            for via_set in [false, true] {
                for cloned in [false, true] {
                    let mut runs = Vec::new();
                    for fast in [true, false] {
                        let mut uf = UnionFind::new();
                        let unit = uf.fresh(Content::Structure(FlatTy::Unit));
                        let future = TyVarId(3);
                        let flat = match domain {
                            0 => FlatTy::Tuple(vec![future]),
                            1 => FlatTy::App(Name::new("Box"), vec![future]),
                            2 => FlatTy::Fun(unit, future),
                            3 => {
                                FlatTy::Record(BTreeMap::from([(Name::new("value"), future)]), None)
                            }
                            _ => FlatTy::Record(BTreeMap::new(), Some(future)),
                        };
                        let r = if via_set {
                            let x = uf.fresh(Content::Structure(FlatTy::Unit));
                            uf.set_content_for_test(x, Content::Structure(flat));
                            x
                        } else {
                            uf.fresh(Content::Structure(flat))
                        };
                        let f = uf.fresh(Content::Structure(FlatTy::Fun(unit, r)));
                        if cloned {
                            uf = uf.clone();
                        }
                        let (b, result) = apply(&mut uf, f, unit, fast);
                        let result = outcome(result);
                        assert!(result.is_err());
                        runs.push((b, result, state(&uf, &all(&uf))));
                    }
                    assert_eq!(
                        runs[0], runs[1],
                        "domain={domain} setter={via_set} clone={cloned}"
                    );
                }
            }
        }
        for fast in [false, true] {
            let mut uf = UnionFind::new();
            let unit = uf.fresh(Content::Structure(FlatTy::Unit));
            let gone = uf.fresh(Content::Structure(FlatTy::Tuple(vec![TyVarId(4)])));
            let kept = uf.fresh(Content::Structure(FlatTy::Tuple(vec![TyVarId(4)])));
            let f = uf.fresh(Content::Structure(FlatTy::Fun(unit, kept)));
            uf.set_content_for_test(gone, Content::Structure(FlatTy::Unit));
            uf = uf.clone();
            let (_, result) = apply(&mut uf, f, unit, fast);
            assert!(result.is_err(), "discard cannot clear another bad edge");
        }
    }
    #[test]
    fn reserved_holes_still_panic_at_ordinary_use_not_publication() {
        for ground_prefix in [false, true] {
            let mut runs = Vec::new();
            for fast in [true, false] {
                let mut uf = UnionFind::new();
                if ground_prefix {
                    let shape = GroundShape::constructor(&crate::Ty::Fun(
                        Box::new(crate::Ty::Unit),
                        Box::new(crate::Ty::Unit),
                    ))
                    .unwrap();
                    uf.fresh_ground_constructor(shape);
                }
                let prefix = uf.var_count();
                let unit = uf.fresh(Content::Structure(FlatTy::Unit));
                let hole = TyVarId(uf.var_count() as u32);
                uf.reserve_unreachable(1);
                // This must return normally, including when Frozen slots exist.
                let tuple = uf.fresh(Content::Structure(FlatTy::Tuple(vec![hole])));
                let f = uf.fresh(Content::Structure(FlatTy::Fun(unit, tuple)));
                let before = uf.var_count();
                let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    apply(&mut uf, f, unit, fast)
                }));
                assert!(panic.is_err());
                assert_eq!(uf.var_count(), before + 2);
                let live: Vec<_> = (0..uf.var_count())
                    .map(|i| TyVarId(i as u32))
                    .filter(|id| *id != hole)
                    .collect();
                assert_eq!(prefix, if ground_prefix { 3 } else { 0 });
                runs.push(state(&uf, &live));
            }
            assert_eq!(runs[0], runs[1], "ground prefix={ground_prefix}");
        }
    }
    #[test]
    fn malformed_scalar_entries_keep_original_allocations_success_and_panics() {
        for mode in 0..4 {
            let mut runs = Vec::new();
            for fast in [true, false] {
                let mut uf = UnionFind::new();
                let unit = uf.fresh(Content::Structure(FlatTy::Unit));
                let f = match mode {
                    0 => TyVarId(1),
                    1 => TyVarId(2),
                    2 => TyVarId(3),
                    _ => unit,
                };
                let a = if mode == 3 { TyVarId(1) } else { unit };
                let before = uf.var_count();
                let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    apply(&mut uf, f, a, fast)
                }));
                assert_eq!(uf.var_count(), before + 2);
                let result = match answer {
                    Ok((b, r)) => Some((b, outcome(r))),
                    Err(_) => None,
                };
                if mode == 1 {
                    assert!(result.as_ref().is_some_and(|(_, r)| r.is_ok()));
                }
                if mode == 2 {
                    assert!(result.is_none());
                }
                runs.push((result, state(&uf, &all(&uf))));
            }
            assert_eq!(runs[0], runs[1], "mode={mode}");
        }
        let mut runs = Vec::new();
        for fast in [true, false] {
            let mut uf = UnionFind::new();
            let param = uf.fresh_flex();
            let result = uf.fresh(Content::Structure(FlatTy::Record(
                BTreeMap::from([(Name::new("value"), param)]),
                None,
            )));
            let function = uf.fresh(Content::Structure(FlatTy::Fun(param, result)));
            // No forward Content was published: argument scalar alone predicts
            // private b. Ordinary argument unification aliases/touches it.
            let argument = TyVarId(uf.var_count() as u32);
            let (b, answer) = apply(&mut uf, function, argument, fast);
            let answer = outcome(answer);
            assert!(answer.as_ref().is_err_and(|e| e.contains("infinite type")));
            runs.push((b, answer, state(&uf, &all(&uf))));
        }
        assert_eq!(runs[0], runs[1]);
    }
    #[test]
    fn frozen_function_and_unknown_callee_keep_dense_identity() {
        for kind in 0..3 {
            let mut runs = Vec::new();
            for fast in [true, false] {
                let mut uf = UnionFind::new();
                let f = match kind {
                    0 => {
                        let shape = GroundShape::constructor(&crate::Ty::Fun(
                            Box::new(crate::Ty::Unit),
                            Box::new(crate::Ty::Unit),
                        ))
                        .unwrap();
                        uf.fresh_ground_constructor(shape)
                    }
                    1 => uf.fresh_flex(),
                    _ => uf.fresh(Content::Error),
                };
                let a = uf.fresh(Content::Structure(FlatTy::Unit));
                let (b, result) = apply(&mut uf, f, a, fast);
                runs.push((b, outcome(result), state(&uf, &all(&uf))));
            }
            assert_eq!(runs[0], runs[1], "kind={kind}");
        }
    }
    #[test]
    fn result_permit_removes_real_record_walk_and_never_survives_the_factory() {
        let mut runs = Vec::new();
        for fast in [true, false] {
            // The reference walks whole classes, as before the occurs bounds.
            FORCE_NO_OCCURS_PRUNE.with(|f| f.set(!fast));
            let mut uf = UnionFind::new();
            let unit = uf.fresh(Content::Structure(FlatTy::Unit));
            let mut fields = BTreeMap::new();
            let mut child = None;
            for i in 0..128 {
                let v = app(&mut uf, "Int");
                child.get_or_insert(v);
                fields.insert(Name::new(&format!("f{i}")), v);
            }
            let record = uf.fresh(Content::Structure(FlatTy::Record(fields, None)));
            let function = uf.fresh(Content::Structure(FlatTy::Fun(unit, record)));
            let before = uf.occurs_steps_for_test();
            let (first, a) = apply(&mut uf, function, unit, fast);
            a.unwrap();
            let (_, b) = apply(&mut uf, function, unit, fast);
            b.unwrap();
            let work = uf.occurs_steps_for_test() - before;
            let child = child.unwrap();
            uf.set_content_for_test(child, Content::Flex);
            // The old output is now ordinary/live. No saved result permit may
            // hide a subsequent cycle through a mutated record field.
            let later = outcome(uf.unify(child, first));
            assert!(later.as_ref().is_err_and(|e| e.contains("infinite type")));
            FORCE_NO_OCCURS_PRUNE.with(|f| f.set(false));
            runs.push((work, later, state(&uf, &all(&uf))));
        }
        assert_eq!(runs[0].1, runs[1].1);
        assert_eq!(runs[0].2, runs[1].2);
        assert_eq!(runs[0].0, 0);
        assert!(
            runs[1].0 >= 2 * 129,
            "ordinary real record visits: {}",
            runs[1].0
        );
    }
}

/// #350 1d / 1c: a ground instance is one stored slot and a frozen range of
/// virtual ids; two equal frozen nodes unify by linking their roots.
#[cfg(test)]
mod frozen_range_tests {
    use super::*;
    use crate::Ty;

    fn app(name: &str) -> Ty {
        Ty::App(Name::new(name), vec![])
    }
    fn fun(a: Ty, b: Ty) -> Ty {
        Ty::Fun(Box::new(a), Box::new(b))
    }
    /// `Int -> { a : List String, b : ( Float, Color ) }`: 8 nodes.
    fn sample() -> Ty {
        fun(
            app("Int"),
            Ty::Record(
                vec![
                    (
                        Name::new("a"),
                        Ty::App(Name::new("List"), vec![app("String")]),
                    ),
                    (
                        Name::new("b"),
                        Ty::Tuple(vec![app("Float"), app("Domain.Color")]),
                    ),
                ],
                None,
            ),
        )
    }
    fn shape() -> Arc<GroundShape> {
        GroundShape::constructor(&sample()).unwrap()
    }
    /// The type at `id`, read through `content` (which thaws), to a depth
    /// (random unifications can build cyclic graphs).
    fn read(uf: &mut UnionFind, id: TyVarId) -> String {
        read_to(uf, id, 8)
    }
    fn read_to(uf: &mut UnionFind, id: TyVarId, depth: usize) -> String {
        if depth == 0 {
            return "..".into();
        }
        let d = depth - 1;
        match uf.content(id) {
            Content::Structure(FlatTy::App(n, xs)) => {
                let xs: Vec<String> = xs.into_iter().map(|x| read_to(uf, x, d)).collect();
                format!("{}[{}]", n.as_str(), xs.join(","))
            }
            Content::Structure(FlatTy::Fun(a, b)) => {
                format!("({} -> {})", read_to(uf, a, d), read_to(uf, b, d))
            }
            Content::Structure(FlatTy::Record(fs, ext)) => {
                let fs: Vec<String> = fs
                    .into_iter()
                    .map(|(n, x)| format!("{}:{}", n.as_str(), read_to(uf, x, d)))
                    .collect();
                format!("{{{}|{:?}}}", fs.join(","), ext.is_some())
            }
            Content::Structure(FlatTy::Tuple(xs)) => {
                let xs: Vec<String> = xs.into_iter().map(|x| read_to(uf, x, d)).collect();
                format!("({})", xs.join(","))
            }
            other => format!("{other:?}"),
        }
    }
    /// Per id: its class (the smallest id in it) and its type. Ranks and
    /// representatives are left out: they choose a class's root only.
    fn classes(uf: &UnionFind) -> Vec<(u32, String)> {
        let mut uf = uf.clone();
        let n = uf.var_count();
        let roots: Vec<TyVarId> = (0..n).map(|i| uf.find(TyVarId(i as u32))).collect();
        let mut least: HashMap<TyVarId, u32> = HashMap::new();
        for (i, r) in roots.iter().enumerate() {
            least.entry(*r).or_insert(i as u32);
        }
        (0..n)
            .map(|i| (least[&roots[i]], read(&mut uf, TyVarId(i as u32))))
            .collect()
    }
    fn eager<R>(f: impl FnOnce() -> R) -> R {
        FORCE_EAGER_GROUND.with(|g| g.set(true));
        let out = f();
        FORCE_EAGER_GROUND.with(|g| g.set(false));
        out
    }

    #[test]
    fn an_instance_stores_its_root_only_and_reads_every_node() {
        let mut uf = UnionFind::new();
        let before = uf.fresh_flex();
        let root = uf.fresh_ground_constructor(shape());
        let after = uf.fresh_flex();
        assert_eq!((before.0, root.0, after.0), (0, 8, 9));
        // Logical ids are unchanged; storage is the root only.
        assert_eq!(uf.var_count(), 10);
        assert_eq!(uf.slots.stored_len(), 3);
        for i in 1..8usize {
            assert!(uf.slots.is_live_id(TyVarId(i as u32)));
            match uf.slots.view(i) {
                SlotView::Frozen(f, 0) => {
                    assert_eq!(f.origin, TyVarId(1));
                    assert_eq!(f.node, i - 1);
                }
                _ => panic!("id {i} is not a virtual frozen node"),
            }
        }
        // Every node reads as the node-by-node build does.
        let mut reference = eager(UnionFind::new);
        let _ = reference.fresh_flex();
        eager(|| reference.fresh_ground_constructor(shape()));
        let _ = reference.fresh_flex();
        assert_eq!(reference.slots.stored_len(), 10);
        assert_eq!(classes(&uf), classes(&reference));
    }

    #[test]
    fn a_write_thaws_only_the_virtual_id_it_writes() {
        let mut uf = UnionFind::new();
        let root = uf.fresh_ground_constructor(shape());
        // Reading the root materialises the stored root, no virtual id.
        let Content::Structure(FlatTy::Fun(int, _)) = uf.content(root) else {
            panic!("a function")
        };
        assert_eq!(uf.slots.stored_len(), 1);
        // Binding a variable to the `Int` child writes that child only.
        let v = uf.fresh_flex();
        uf.unify(v, int).unwrap();
        assert_eq!(uf.slots.stored_len(), 3, "the root, v and the thawed child");
        assert!(matches!(uf.slots.locate(int.0 as usize), Loc::Thawed(_)));
        let virtual_ids = (0..7usize)
            .filter(|&i| matches!(uf.slots.locate(i), Loc::Virtual(..)))
            .count();
        assert_eq!(virtual_ids, 6, "every other interior id stays virtual");
        assert_eq!(read(&mut uf, v), "Int[]");
    }

    #[test]
    fn a_snapshot_shares_the_range_and_a_rollback_drops_the_thaw() {
        let mut uf = UnionFind::new();
        let root = uf.fresh_ground_constructor(shape());
        let snap = uf.clone();
        let Content::Structure(FlatTy::Fun(int, _)) = uf.content(root) else {
            panic!("a function")
        };
        let v = uf.fresh_flex();
        uf.unify(int, v).unwrap();
        assert!(matches!(uf.slots.locate(int.0 as usize), Loc::Thawed(_)));
        // The snapshot never saw the write.
        assert_eq!(snap.slots.stored_len(), 1);
        assert!(matches!(
            snap.slots.locate(int.0 as usize),
            Loc::Virtual(..)
        ));
        assert!(matches!(
            snap.slots.view(root.0 as usize),
            SlotView::Frozen(..)
        ));
        // Rolled back, the store is the snapshot's.
        uf = snap.clone();
        assert_eq!(uf.var_count(), 8);
        assert_eq!(uf.slots.stored_len(), 1);
        assert_eq!(read(&mut uf, root), read(&mut snap.clone(), root));
    }

    #[test]
    fn occurs_walks_thawed_ids_and_skips_unwritten_ones() {
        for nodewise in [false, true] {
            let run = || {
                let mut uf = UnionFind::new();
                let root = uf.fresh_ground_constructor(shape());
                let f = uf.fresh_flex();
                // Thaw the record child and point it at `f`: `root` now holds `f`.
                let Content::Structure(FlatTy::Fun(_, rec)) = uf.content(root) else {
                    panic!("a function")
                };
                uf.set_content_for_test(rec, Content::Structure(FlatTy::Tuple(vec![f])));
                let cyclic = uf.unify(f, root).map_err(|m| m.message);
                // A second instance holds no variable: no infinite type.
                let other = uf.fresh_ground_constructor(shape());
                let g = uf.fresh_flex();
                let fine = uf.unify(g, other).map_err(|m| m.message);
                (cyclic, fine, uf.occurs_steps_for_test())
            };
            let (cyclic, fine, steps) = if nodewise { eager(run) } else { run() };
            assert!(
                cyclic.is_err_and(|m| m.contains("infinite")),
                "nodewise={nodewise}"
            );
            assert!(fine.is_ok(), "nodewise={nodewise}");
            assert!(steps > 0);
        }
    }

    #[test]
    fn equal_ground_roots_link_without_thawing_and_keep_every_type() {
        // The same descriptor twice, and an equal one built apart.
        let runs: Vec<_> = [false, true]
            .into_iter()
            .map(|nodewise| {
                let run = || {
                    let mut uf = UnionFind::new();
                    let a = uf.fresh_ground_constructor(shape());
                    let b = uf.fresh_ground_constructor(shape());
                    let c = uf.fresh_ground_constructor(shape());
                    uf.unify(a, b).unwrap();
                    uf.unify(c, a).unwrap();
                    let stored = uf.slots.stored_len();
                    (stored, classes(&uf))
                };
                if nodewise {
                    eager(run)
                } else {
                    run()
                }
            })
            .collect();
        assert_eq!(runs[0].0, 3, "three roots, no thaw");
        assert_eq!(runs[1].0, 24);
        assert_eq!(runs[0].1, runs[1].1, "the same classes and types");
    }

    #[test]
    fn an_equal_sub_tree_of_another_shape_links_and_a_different_one_unifies_nodewise() {
        let record = Ty::Record(
            vec![
                (
                    Name::new("a"),
                    Ty::App(Name::new("List"), vec![app("String")]),
                ),
                (
                    Name::new("b"),
                    Ty::Tuple(vec![app("Float"), app("Domain.Color")]),
                ),
            ],
            None,
        );
        let mut uf = UnionFind::new();
        let whole = uf.fresh_ground_constructor(shape());
        let part = uf.fresh_ground_constructor(GroundShape::constructor(&record).unwrap());
        let Content::Structure(FlatTy::Fun(_, rec)) = uf.content(whole) else {
            panic!("a function")
        };
        let before = uf.slots.stored_len();
        uf.unify(rec, part).unwrap();
        // `rec` was a virtual id: it is written (the union), nothing below it.
        assert_eq!(uf.slots.stored_len(), before + 1);
        assert_eq!(uf.find(rec), uf.find(part));
        // A bare `Color` is not `Domain.Color` here: node by node, and the
        // nominal rule still accepts it.
        let bare = Ty::Tuple(vec![app("Float"), app("Color")]);
        let tuple = uf.fresh_ground_constructor(GroundShape::constructor(&bare).unwrap());
        let Content::Structure(FlatTy::Record(fs, _)) = uf.content(part) else {
            panic!("a record")
        };
        assert!(uf.unify(fs[&Name::new("b")], tuple).is_ok());
    }

    #[test]
    fn a_held_interior_id_of_the_dropped_side_joins_the_kept_node() {
        let mut uf = UnionFind::new();
        let a = uf.fresh_ground_constructor(shape());
        let b = uf.fresh_ground_constructor(shape());
        // A snapshot hands out `b`'s children (its root is read there).
        let mut snap = uf.clone();
        let Content::Structure(FlatTy::Fun(b_int, b_rec)) = snap.content(b) else {
            panic!("a function")
        };
        drop(snap);
        // Here `b` is still frozen: the roots link.
        uf.unify(a, b).unwrap();
        let Content::Structure(FlatTy::Fun(a_int, a_rec)) = uf.content(a) else {
            panic!("a function")
        };
        // The held ids are the matching nodes of `a`'s class.
        assert_eq!(uf.find(b_int), uf.find(a_int));
        assert_eq!(uf.find(b_rec), uf.find(a_rec));
        // A clash on one is a clash on the other, as node by node.
        let s = uf.fresh(Content::Structure(FlatTy::App(Name::new("String"), vec![])));
        assert!(uf.unify(b_int, s).is_err());
        assert_eq!(read(&mut uf, a_int), "Int[]");
    }

    #[test]
    fn no_link_once_a_raw_edge_is_unproven() {
        let mut uf = UnionFind::new();
        let a = uf.fresh_ground_constructor(shape());
        // Publish content over a future id: the guessed-id deny.
        let future = TyVarId(uf.var_count() as u32 + 5);
        let _ = uf.fresh(Content::Structure(FlatTy::Tuple(vec![future])));
        assert!(uf.unproven_raw_edge);
        let b = uf.fresh_ground_constructor(shape());
        uf.unify(a, b).unwrap();
        // Node by node: no run of `b` was dropped.
        assert!(uf.ground_merges.is_empty());
    }

    /// Random ground types, built as ranges and node by node, then random
    /// unifies (roots, interior ids, fresh variables, `Error` variables,
    /// other instances), content reads, snapshots and rollbacks: every
    /// result and every id's class and type are equal.
    #[test]
    fn ranges_and_links_match_the_node_by_node_store_on_random_ground_shapes() {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 = self
                    .0
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                self.0 >> 33
            }
            fn below(&mut self, n: usize) -> usize {
                (self.next() % n as u64) as usize
            }
        }
        const NAMES: [&str; 4] = ["Int", "String", "Domain.Color", "Color"];
        fn gen(r: &mut Rng, depth: usize) -> Ty {
            if depth == 0 || r.below(3) == 0 {
                return if r.below(6) == 0 {
                    Ty::Unit
                } else {
                    app(NAMES[r.below(NAMES.len())])
                };
            }
            match r.below(4) {
                0 => fun(gen(r, depth - 1), gen(r, depth - 1)),
                1 => Ty::App(
                    Name::new(["List", "Maybe"][r.below(2)]),
                    vec![gen(r, depth - 1)],
                ),
                2 => Ty::Tuple((0..2).map(|_| gen(r, depth - 1)).collect()),
                _ => Ty::Record(
                    (0..1 + r.below(3))
                        .map(|i| (Name::new(&format!("f{i}")), gen(r, depth - 1)))
                        .collect(),
                    None,
                ),
            }
        }
        let mut links = 0usize;
        // `shared`: every instance's descriptor from ONE interner (#350 C2),
        // so equal sub-trees are one sub-descriptor at many offsets of many
        // instances; else a private interner per instance.
        // A failed unify makes a store stale (#350 C3b), which ends its
        // links, so the seeds are many enough to keep the links counted.
        for (seed, shared) in (0..1200u64).flat_map(|s| [(s, false), (s, true)]) {
            let mut r0 = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            // A few types, some repeated so equal shapes meet.
            let types: Vec<Ty> = (0..1 + r0.below(3)).map(|_| gen(&mut r0, 4)).collect();
            let mut runs = Vec::new();
            for nodewise in [false, true] {
                let run = || {
                    let mut r = Rng(seed | 1);
                    let mut uf = UnionFind::new();
                    let mut roots = Vec::new();
                    let mut interner = ground::ShapeInterner::default();
                    for _ in 0..2 + r.below(4) {
                        let ty = &types[r.below(types.len())];
                        let shape = if shared {
                            interner.from_ty(ty).unwrap()
                        } else {
                            GroundShape::constructor(ty).unwrap()
                        };
                        roots.push(uf.fresh_ground_constructor(shape));
                    }
                    let mut log = Vec::new();
                    let mut snap: Option<UnionFind> = None;
                    for _ in 0..25 {
                        let n = uf.var_count();
                        let pick = |r: &mut Rng| {
                            if r.below(2) == 0 {
                                roots[r.below(roots.len())]
                            } else {
                                TyVarId(r.below(n) as u32)
                            }
                        };
                        let (x, y) = (pick(&mut r), pick(&mut r));
                        match r.below(10) {
                            0..=3 => log.push(format!("unify {:?}", uf.unify(x, y).is_ok())),
                            4 => {
                                let v = uf.fresh_flex();
                                log.push(format!("bind {:?}", uf.unify(v, x).is_ok()));
                            }
                            5 => snap = Some(uf.clone()),
                            6 => {
                                if let Some(s) = &snap {
                                    uf = s.clone();
                                    log.push("rollback".into());
                                }
                            }
                            7 => log.push(format!("content {}", read(&mut uf.clone(), x))),
                            8 => {
                                let t = uf.fresh(Content::Structure(FlatTy::Tuple(vec![x, y])));
                                log.push(format!("tuple {t:?}"));
                            }
                            _ => {
                                // An `Error` meets a class: a linked root, a
                                // dropped interior id, anything.
                                let e = uf.fresh(Content::Error);
                                log.push(format!("error {:?}", uf.unify(x, e).is_ok()));
                            }
                        }
                    }
                    let links = uf.ground_merges.0.as_ref().map_or(0, |m| m.len());
                    (log, classes(&uf), uf.var_count(), links)
                };
                runs.push(if nodewise { eager(run) } else { run() });
            }
            links += runs[0].3;
            assert_eq!(
                (&runs[0].0, &runs[0].1, runs[0].2),
                (&runs[1].0, &runs[1].1, runs[1].2),
                "seed {seed} shared {shared}"
            );
        }
        assert!(
            links > 100,
            "the random operations linked only {links} times"
        );
    }
    /// An `Error` that meets a class holding a linked ground type, or a
    /// dropped interior id of one (held from a snapshot), gives what node by
    /// node gives: the same results, classes and types, also for a later
    /// unify with another instance.
    #[test]
    fn an_error_into_a_linked_class_or_a_dropped_interior_id_matches_node_by_node() {
        for scenario in 0..4 {
            let run = || {
                let mut uf = UnionFind::new();
                let a = uf.fresh_ground_constructor(shape());
                let b = uf.fresh_ground_constructor(shape());
                // A snapshot hands out `b`'s children.
                let mut snap = uf.clone();
                let Content::Structure(FlatTy::Fun(b_int, b_rec)) = snap.content(b) else {
                    panic!("a function")
                };
                drop(snap);
                let linked = uf.unify(a, b).is_ok();
                let dropped = !uf.ground_merges.is_empty();
                let e = uf.fresh(Content::Error);
                let errored = match scenario {
                    // Into the linked class, either side first.
                    0 => uf.unify(a, e).is_ok(),
                    1 => uf.unify(e, b).is_ok(),
                    // Into a dropped interior id of `b`.
                    2 => uf.unify(b_int, e).is_ok(),
                    _ => uf.unify(e, b_rec).is_ok(),
                };
                let c = uf.fresh_ground_constructor(shape());
                let later = uf.unify(c, a).is_ok();
                let reads = (read(&mut uf, a), read(&mut uf, b_int), read(&mut uf, b_rec));
                (
                    (linked, errored, later),
                    dropped,
                    reads,
                    classes(&uf),
                    uf.var_count(),
                )
            };
            let (l, e) = (run(), eager(run));
            assert!(l.1, "scenario {scenario}: the roots must link");
            assert!(!e.1, "scenario {scenario}: the reference links nothing");
            assert_eq!(
                (&l.0, &l.2, &l.3, l.4),
                (&e.0, &e.2, &e.3, e.4),
                "scenario {scenario}"
            );
        }
    }

    /// A link that fails deep in its walk (an `Error` at the bottom of a
    /// long curried chain read all the way down) falls back to node by
    /// node, which tries a link on each level again. Each try reads the
    /// miss of the first walk instead of walking the rest of the chain once
    /// more: the walk is linear in the chain, not quadratic, and the result
    /// is what node by node gives. Since #350 C3b the `Error` makes the store
    /// stale first, which ends links: the walk count is then 0, still under
    /// the bound, and the result is still node by node's.
    #[test]
    fn a_failed_deep_layout_walk_is_not_repeated_per_level() {
        let n = 200;
        let mut chain = app("Int");
        for _ in 0..n {
            chain = fun(app("Int"), chain);
        }
        let shape = GroundShape::constructor(&chain).unwrap();
        let run = || {
            let mut uf = UnionFind::new();
            let a = uf.fresh_ground_constructor(shape.clone());
            let mut cur = a;
            for _ in 0..n {
                let Content::Structure(FlatTy::Fun(_, r)) = uf.content(cur) else {
                    panic!("a function")
                };
                cur = r;
            }
            let e = uf.fresh(Content::Error);
            uf.unify(cur, e).unwrap();
            let b = uf.fresh_ground_constructor(shape.clone());
            LAYOUT_WALK_STEPS.with(|c| c.set(0));
            let ok = uf.unify(a, b).is_ok();
            let steps = LAYOUT_WALK_STEPS.with(|c| c.get());
            (ok, classes(&uf), uf.var_count(), steps)
        };
        let (l, e) = (run(), eager(run));
        assert_eq!((l.0, &l.1, l.2), (e.0, &e.1, e.2));
        // The `Error` at the bottom makes the store stale (#350 C3b): no
        // frozen node is linked any more, so there is no layout walk at all,
        // and the unify is node by node's.
        assert!(
            l.3 <= 2 * n as u64 + 10,
            "{} layout walk steps for a chain of {n}",
            l.3
        );
    }

    #[test]
    fn ground_merges_find_every_overlap() {
        let mut m = GroundMerges::default();
        assert!(!m.overlaps(0, 100));
        m.insert(10, 20, 100);
        m.insert(30, 40, 200);
        for (s, e, want) in [
            (0, 10, false),
            (0, 11, true),
            (19, 25, true),
            (20, 30, false),
            (5, 50, true),
            (12, 15, true),
            (35, 36, true),
            (40, 45, false),
            (15, 15, false),
        ] {
            assert_eq!(m.overlaps(s, e), want, "{s}..{e}");
        }
        assert_eq!(m.lookup(15), Some(TyVarId(105)));
        assert_eq!(m.lookup(20), None);
    }

    /// A dropped run that overlaps a recorded one would lose a class join:
    /// it fails a debug build instead of being skipped.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "overlaps a recorded run")]
    fn an_overlapping_dropped_run_fails_a_debug_build() {
        let mut m = GroundMerges::default();
        m.insert(10, 20, 100);
        m.insert(5, 25, 300);
    }
}

/// #350 C2: a ground descriptor is a DAG of hash-consed sub-descriptors.
/// Every offset reads, sizes, parents, compares and reads back as the flat
/// descriptor of before (the oracle, `ground::flat`), and an instance
/// unifies as the node-by-node build does.
#[cfg(test)]
mod ground_dag_tests {
    use super::ground::{flat::FlatShape, ShapeInterner};
    use super::*;
    use crate::Ty;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 33
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }
    fn app(name: &str) -> Ty {
        Ty::App(Name::new(name), vec![])
    }
    fn fun(a: Ty, b: Ty) -> Ty {
        Ty::Fun(Box::new(a), Box::new(b))
    }
    const NAMES: [&str; 4] = ["Int", "String", "Domain.Color", "Color"];
    /// A random ground type that often reuses a type made before it, so
    /// equal sub-trees sit at many offsets.
    fn gen(r: &mut Rng, depth: usize, pool: &mut Vec<Ty>) -> Ty {
        if !pool.is_empty() && r.below(3) == 0 {
            return pool[r.below(pool.len())].clone();
        }
        let t = if depth == 0 || r.below(4) == 0 {
            if r.below(6) == 0 {
                Ty::Unit
            } else {
                app(NAMES[r.below(NAMES.len())])
            }
        } else {
            match r.below(4) {
                0 => fun(gen(r, depth - 1, pool), gen(r, depth - 1, pool)),
                1 => Ty::App(
                    Name::new(["List", "Maybe", "Dict"][r.below(3)]),
                    (0..1 + r.below(2))
                        .map(|_| gen(r, depth - 1, pool))
                        .collect(),
                ),
                2 => Ty::Tuple(
                    (0..2 + r.below(2))
                        .map(|_| gen(r, depth - 1, pool))
                        .collect(),
                ),
                _ => {
                    // Field names in a random stored order.
                    let n = 1 + r.below(3);
                    let mut fields: Vec<(Name, Ty)> = (0..n)
                        .map(|i| (Name::new(&format!("f{i}")), gen(r, depth - 1, pool)))
                        .collect();
                    if r.below(2) == 0 {
                        fields.reverse();
                    }
                    Ty::Record(fields, None)
                }
            }
        };
        pool.push(t.clone());
        t
    }

    fn flat_content(f: &FlatShape, origin: u32, i: usize) -> Content {
        let id = |x: usize| TyVarId(origin + x as u32);
        Content::Structure(match &f.nodes[i] {
            flat::GroundNode::App(n, xs) => {
                FlatTy::App(n.clone(), xs.iter().map(|&x| id(x)).collect())
            }
            flat::GroundNode::Fun(a, b) => FlatTy::Fun(id(*a), id(*b)),
            flat::GroundNode::Record(fs) => {
                FlatTy::Record(fs.iter().map(|(n, x)| (n.clone(), id(*x))).collect(), None)
            }
            flat::GroundNode::Tuple(xs) => FlatTy::Tuple(xs.iter().map(|&x| id(x)).collect()),
            flat::GroundNode::Unit => FlatTy::Unit,
        })
    }

    /// A right-nested arrow chain of `n` arrows over `arg(i)`, ending in `last`.
    fn chain(n: usize, arg: &dyn Fn(usize) -> Ty, last: Ty) -> Ty {
        (0..n).rev().fold(last, |acc, i| fun(arg(i), acc))
    }

    /// Deep descriptors (#350): a node more than 32 levels high is located
    /// along its heavy path. At every offset of deep chains, a deep light
    /// child, chains shared in one DAG and wide nodes over deep children,
    /// the jump gives the node, its first offset and its parent that the
    /// level-by-level descent gives, and the flat oracle agrees.
    #[test]
    fn deep_descriptors_locate_as_the_level_by_level_descent() {
        let mut r = Rng(0x5eed);
        let mut pool = Vec::new();
        let small: Vec<Ty> = (0..8).map(|_| gen(&mut r, 3, &mut pool)).collect();
        let pick = |i: usize| small[i % small.len()].clone();
        let deep = chain(200, &pick, app("Int"));
        let record_last = Ty::Record(
            (0..40)
                .map(|i| (Name::new(&format!("f{i}")), pick(i + 3)))
                .collect(),
            None,
        );
        let types = vec![
            // A plain chain, and one whose arguments are themselves chains
            // (deep light children off the heavy path).
            chain(300, &|_| app("String"), record_last.clone()),
            chain(120, &|i| chain(40 + i % 7, &pick, app("Int")), app("Int")),
            // The same deep chain twice, at two places of one DAG.
            Ty::Tuple(vec![deep.clone(), app("Int"), deep.clone()]),
            // A heavy path that turns: the deepest child is not the last.
            fun(deep.clone(), app("Int")),
            Ty::App(
                Name::new("Dict"),
                vec![deep.clone(), chain(60, &pick, Ty::Unit)],
            ),
            Ty::Record(
                vec![
                    (Name::new("b"), chain(50, &pick, Ty::Unit)),
                    (Name::new("a"), deep.clone()),
                ],
                None,
            ),
        ];
        let mut interner = ShapeInterner::default();
        let mut checked = 0usize;
        for ty in &types {
            let oracle = FlatShape::from_ty(ty).unwrap();
            for dag in [
                interner.from_ty(ty).unwrap(),
                GroundShape::constructor(ty).unwrap(),
            ] {
                assert!(dag.height() > 32, "deep: {}", dag.height());
                for i in 0..dag.len() {
                    let (a, pa) = dag.locate(i);
                    let (b, pb) = dag.locate_by_levels(i);
                    assert!(Arc::ptr_eq(a.sub, b.sub), "node at {i}");
                    assert_eq!(a.base, b.base, "first offset at {i}");
                    assert_eq!(pa, pb, "parent at {i}");
                    assert_eq!(pa, oracle.parents[i], "oracle parent at {i}");
                    assert_eq!(a.size(), oracle.sizes[i], "oracle size at {i}");
                    checked += 1;
                }
            }
        }
        assert!(checked > 20_000, "offsets checked: {checked}");
    }

    /// Locating every id of a 12 000-arrow chain (the curried constructor of
    /// a 12 000-field codec, as `sky-lsp`'s `deep_expression` test checks)
    /// takes O(log) steps per id, not one per level: level by level it took
    /// about 72 million steps, which made that check run for minutes.
    #[test]
    fn a_deep_chain_is_located_in_few_steps_per_id() {
        let n = 12_000usize;
        let ty = chain(n, &|_| app("String"), app("Int"));
        let dag = ShapeInterner::default().from_ty(&ty).unwrap();
        ground::LOCATE_STEPS.with(|c| c.set(0));
        for i in 0..dag.len() {
            let _ = dag.locate(i);
        }
        let steps = ground::LOCATE_STEPS.with(|c| c.get());
        assert!(
            steps <= 4 * dag.len() as u64,
            "{steps} steps for {} ids",
            dag.len()
        );
    }

    /// Content, read-back type, interned table, size and parent at every
    /// offset: the DAG (one interner for all types, and a private one per
    /// type) equals the flat oracle built straight from the type.
    #[test]
    fn dag_descriptors_match_the_flat_oracle_at_every_offset() {
        let mut checked = 0usize;
        let mut shared_nodes = 0usize;
        for seed in 0..200u64 {
            let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let mut pool = Vec::new();
            let types: Vec<Ty> = (0..4).map(|_| gen(&mut r, 4, &mut pool)).collect();
            let mut interner = ShapeInterner::default();
            for ty in &types {
                let oracle = FlatShape::from_ty(ty).unwrap();
                for dag in [
                    interner.from_ty(ty).unwrap(),
                    GroundShape::constructor(ty).unwrap(),
                ] {
                    assert_eq!(dag.len(), oracle.nodes.len(), "{ty:?}");
                    assert_eq!(dag.flat_for_test(), oracle, "{ty:?}");
                    let origin = 7u32;
                    for i in 0..dag.len() {
                        let view = FrozenView::new(&dag, TyVarId(origin), i);
                        assert_eq!(
                            format!("{:?}", view.content()),
                            format!("{:?}", flat_content(&oracle, origin, i)),
                            "content at {i} of {ty:?}"
                        );
                        assert_eq!(view.size(), oracle.sizes[i], "size at {i}");
                        assert_eq!(view.parent(), oracle.parents[i], "parent at {i}");
                        assert_eq!(view.sub().to_ty(), oracle.to_ty(i), "to_ty at {i}");
                        let mut b1 = crate::tytable::TyTableBuilder::new();
                        let mut b2 = crate::tytable::TyTableBuilder::new();
                        let r1 = view.sub().intern_into(&mut b1);
                        let r2 = oracle.intern_into(i, &mut b2);
                        assert_eq!(r1, r2, "interned ref at {i}");
                        assert_eq!(b1.get(r1), b2.get(r2), "interned type at {i}");
                        assert_eq!(b1.finish().node_count(), b2.finish().node_count());
                        checked += 1;
                    }
                }
            }
            // The one interner shares: fewer distinct nodes than offsets.
            shared_nodes += interner.len_for_test();
        }
        assert!(checked > 5000, "offsets checked: {checked}");
        assert!(
            shared_nodes < checked / 2,
            "{shared_nodes} nodes for {checked} offsets"
        );
    }

    /// `same_subtree` on the DAG answers what the flat oracle answers, on
    /// random pairs of offsets of random instances, a shared sub-descriptor
    /// at different offsets included.
    #[test]
    fn same_subtree_matches_the_flat_oracle_on_random_pairs() {
        let (mut equal, mut shared_at_two_offsets) = (0usize, 0usize);
        for seed in 0..200u64 {
            let mut r = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D) | 1);
            let mut pool = Vec::new();
            let types: Vec<Ty> = (0..3).map(|_| gen(&mut r, 4, &mut pool)).collect();
            let mut interner = ShapeInterner::default();
            let dags: Vec<Arc<GroundShape>> = types
                .iter()
                .enumerate()
                .map(|(k, t)| {
                    if k == 2 {
                        GroundShape::constructor(t).unwrap()
                    } else {
                        interner.from_ty(t).unwrap()
                    }
                })
                .collect();
            let flats: Vec<FlatShape> = types
                .iter()
                .map(|t| FlatShape::from_ty(t).unwrap())
                .collect();
            for _ in 0..200 {
                let (x, y) = (r.below(3), r.below(3));
                let (i, j) = (r.below(dags[x].len()), r.below(dags[y].len()));
                let a = FrozenView::new(&dags[x], TyVarId(0), i);
                let b = FrozenView::new(&dags[y], TyVarId(1000), j);
                let want = flats[x].same_subtree(i, &flats[y], j);
                assert_eq!(a.same_subtree(&b), want, "seed {seed}: {x}@{i} vs {y}@{j}");
                equal += want as usize;
                if want && Arc::ptr_eq(a.sub(), b.sub()) && (x, i) != (y, j) {
                    shared_at_two_offsets += 1;
                }
            }
        }
        assert!(equal > 1000, "equal pairs: {equal}");
        assert!(
            shared_at_two_offsets > 100,
            "shared pairs: {shared_at_two_offsets}"
        );
    }

    /// The hash-cons key is the exact node: one record in two field orders,
    /// and a bare and a qualified name, are not one descriptor and do not
    /// compare equal (the flat oracle says the same).
    #[test]
    fn field_order_and_name_spelling_are_part_of_the_key() {
        let ab = Ty::Record(
            vec![
                (Name::new("a"), app("Int")),
                (Name::new("b"), app("String")),
            ],
            None,
        );
        let ba = Ty::Record(
            vec![
                (Name::new("b"), app("String")),
                (Name::new("a"), app("Int")),
            ],
            None,
        );
        let mut interner = ShapeInterner::default();
        let (x, y) = (
            interner.from_ty(&ab).unwrap(),
            interner.from_ty(&ba).unwrap(),
        );
        assert!(!Arc::ptr_eq(&x, &y));
        assert!(!GroundShape::same_tree(&x, &y));
        let (fx, fy) = (
            FlatShape::from_ty(&ab).unwrap(),
            FlatShape::from_ty(&ba).unwrap(),
        );
        assert!(!fx.same_subtree(2, &fy, 2));
        // Read back, both are the record sorted by name.
        assert_eq!(x.to_ty(), y.to_ty());
        let bare = interner.from_ty(&app("Int")).unwrap();
        let qual = interner.from_ty(&app("Basics.Int")).unwrap();
        assert!(!Arc::ptr_eq(&bare, &qual) && !GroundShape::same_tree(&bare, &qual));
        // The same record again is the same descriptor.
        assert!(Arc::ptr_eq(&x, &interner.from_ty(&ab).unwrap()));
        // And `ab` / `ba` in two instances do not link: they unify node by
        // node (fields matched by name), as before.
        for nodewise in [false, true] {
            let run = || {
                let mut uf = UnionFind::new();
                let p = uf.fresh_ground_constructor(x.clone());
                let q = uf.fresh_ground_constructor(y.clone());
                let ok = uf.unify(p, q).is_ok();
                (ok, uf.ground_merges.is_empty())
            };
            let (ok, no_links) = if nodewise {
                FORCE_EAGER_GROUND.with(|g| g.set(true));
                let o = run();
                FORCE_EAGER_GROUND.with(|g| g.set(false));
                o
            } else {
                run()
            };
            assert!(ok && no_links, "nodewise {nodewise}");
        }
    }

    /// A sub-descriptor that sits at two offsets of one instance: a deep
    /// interior id of its second copy is exposed (read, so its ancestors
    /// thaw), then two equal parents link. Every class and type equals the
    /// node-by-node build.
    #[test]
    fn an_exposed_deep_id_of_a_shared_sub_descriptor_then_a_link_matches_node_by_node() {
        // S = { a : List (Maybe Int), b : ( Int, String ) }, T = ( S, S ).
        let s = Ty::Record(
            vec![
                (
                    Name::new("a"),
                    Ty::App(
                        Name::new("List"),
                        vec![Ty::App(Name::new("Maybe"), vec![app("Int")])],
                    ),
                ),
                (Name::new("b"), Ty::Tuple(vec![app("Int"), app("String")])),
            ],
            None,
        );
        let t = Ty::Tuple(vec![s.clone(), s]);
        let mut interner = ShapeInterner::default();
        let shape = interner.from_ty(&t).unwrap();
        let (left, right) = {
            let root = shape.at(shape.len() - 1);
            (root.child_at(0), root.child_at(1))
        };
        assert!(
            Arc::ptr_eq(left.sub, right.sub),
            "one sub-descriptor at two offsets"
        );
        assert_ne!(left.base, right.base);
        // The `Maybe Int` inside the second copy: offset base + 2.
        let deep = right.base + 1;
        for depth_pick in [deep, right.base, right.offset(), left.base + 1] {
            let run = || {
                let mut uf = UnionFind::new();
                let a = uf.fresh_ground_constructor(shape.clone());
                let origin = a.0 + 1 - shape.len() as u32;
                let id = TyVarId(origin + depth_pick as u32);
                // Expose it: a write through a fresh variable.
                let v = uf.fresh_flex();
                let bound = uf.unify(v, id).is_ok();
                let b = uf.fresh_ground_constructor(shape.clone());
                let linked = uf.unify(a, b).is_ok();
                let c = uf.fresh_ground_constructor(shape.clone());
                let later = uf.unify(c, b).is_ok();
                ((bound, linked, later), classes(&uf), uf.var_count())
            };
            let l = run();
            FORCE_EAGER_GROUND.with(|g| g.set(true));
            let e = run();
            FORCE_EAGER_GROUND.with(|g| g.set(false));
            assert_eq!(l, e, "exposed offset {depth_pick}");
        }
    }

    fn classes(uf: &UnionFind) -> Vec<(u32, String)> {
        let mut uf = uf.clone();
        let n = uf.var_count();
        let roots: Vec<TyVarId> = (0..n).map(|i| uf.find(TyVarId(i as u32))).collect();
        let mut least: HashMap<TyVarId, u32> = HashMap::new();
        for (i, r) in roots.iter().enumerate() {
            least.entry(*r).or_insert(i as u32);
        }
        (0..n)
            .map(|i| (least[&roots[i]], read(&mut uf, TyVarId(i as u32), 8)))
            .collect()
    }
    fn read(uf: &mut UnionFind, id: TyVarId, depth: usize) -> String {
        if depth == 0 {
            return "…".into();
        }
        match uf.content(id) {
            Content::Structure(FlatTy::App(n, xs)) => format!(
                "{}[{}]",
                n.as_str(),
                xs.iter()
                    .map(|&x| read(uf, x, depth - 1))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            Content::Structure(FlatTy::Fun(a, b)) => {
                format!("({}->{})", read(uf, a, depth - 1), read(uf, b, depth - 1))
            }
            Content::Structure(FlatTy::Record(fs, ext)) => format!(
                "{{{}{}}}",
                fs.iter()
                    .map(|(n, &x)| format!("{}:{}", n.as_str(), read(uf, x, depth - 1)))
                    .collect::<Vec<_>>()
                    .join(","),
                if ext.is_some() { "|.." } else { "" }
            ),
            Content::Structure(FlatTy::Tuple(xs)) => format!(
                "({})",
                xs.iter()
                    .map(|&x| read(uf, x, depth - 1))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            Content::Structure(FlatTy::Unit) => "()".into(),
            other => format!("{other:?}"),
        }
    }

    /// An instance larger than [`MAX_GROUND_NODES`] is refused (the caller
    /// reports a diagnostic), allocating nothing: never a panic.
    #[test]
    fn an_instance_past_the_ground_limit_is_refused_not_a_panic() {
        // A doubling chain: T0 = Int, Tk = ( Tk-1, Tk-1 ). 2^(k+1) - 1 nodes,
        // k + 1 descriptor nodes.
        let mut interner = ShapeInterner::default();
        let mut t = interner.from_ty(&app("Int")).unwrap();
        let mut ty_small = app("Int");
        for k in 1..=40 {
            t = interner
                .node_for_test(super::ground::Head::Tuple, vec![t.clone(), t])
                .unwrap();
            if k <= 3 {
                ty_small = Ty::Tuple(vec![ty_small.clone(), ty_small]);
            }
        }
        assert_eq!(t.len(), (1usize << 41) - 1);
        assert_eq!(interner.len_for_test(), 41);
        let mut uf = UnionFind::new();
        let before = uf.var_count();
        assert!(uf.try_fresh_ground(t).is_none());
        assert_eq!(uf.var_count(), before, "nothing allocated");
        // A small one still fits, and its descriptor is the flat oracle's.
        let small = interner.from_ty(&ty_small).unwrap();
        assert_eq!(
            small.flat_for_test(),
            FlatShape::from_ty(&ty_small).unwrap()
        );
        assert!(uf.try_fresh_ground(small).is_some());
    }
}

/// #350 C3b: the occurs bounds. A fresh variable bound to the rest of an
/// older arrow chain whose parameters are variables (the generated Sky.Spa
/// wire codec's constructor lambda, `\w0 … wN -> { … }`, applied field by
/// field) stops at the chain's first node; a real cycle is still refused.
#[cfg(test)]
mod occurs_bound_tests {
    use super::*;

    fn chain(uf: &mut UnionFind, width: usize) -> TyVarId {
        let params: Vec<TyVarId> = (0..width).map(|_| uf.fresh_flex()).collect();
        let fields = params
            .iter()
            .enumerate()
            .map(|(i, p)| (Name::new(&format!("f{i}")), *p))
            .collect();
        let mut cur = uf.fresh(Content::Structure(FlatTy::Record(fields, None)));
        for p in params.iter().rev() {
            cur = uf.fresh(Content::Structure(FlatTy::Fun(*p, cur)));
        }
        cur
    }

    /// Each step: `field`'s fresh `f -> b` unified with the remaining chain.
    fn steps(whole_walk: bool, width: usize) -> (u64, String) {
        FORCE_NO_OCCURS_PRUNE.with(|f| f.set(whole_walk));
        let mut uf = UnionFind::new();
        let mut cur = chain(&mut uf, width);
        let before = uf.occurs_steps_for_test();
        for i in 0..width {
            let f = uf.fresh_flex();
            let b = uf.fresh_flex();
            let step = uf.fresh(Content::Structure(FlatTy::Fun(f, b)));
            if i % 2 == 0 {
                uf.unify(step, cur).unwrap();
            } else {
                uf.unify(cur, step).unwrap();
            }
            let s = uf.fresh(Content::Structure(FlatTy::App(Name::new("String"), vec![])));
            uf.unify(f, s).unwrap();
            cur = b;
        }
        let work = uf.occurs_steps_for_test() - before;
        FORCE_NO_OCCURS_PRUNE.with(|f| f.set(false));
        (work, uf.describe(cur))
    }

    #[test]
    fn a_fresh_tail_bound_to_an_older_chain_stops_at_once() {
        let width = 400;
        let (bounded, a) = steps(false, width);
        let (whole, b) = steps(true, width);
        assert_eq!(a, b);
        assert!(
            whole >= (width * (width - 1) / 2) as u64,
            "whole walks: {whole}"
        );
        assert!(bounded <= 8 * width as u64, "bounded walks: {bounded}");
    }

    /// A record of `width` fields (one a variable `x` older than it), bound
    /// `width` times to a fresh variable and read `width` times by a fresh
    /// accessor `.fI` applied as `rec -> out`, as a record codec's steps do.
    /// Returns the bound reads, the record's type, and whether binding `x`
    /// to the record is still refused (a cycle through the record).
    fn wide_record_binds(whole_walk: bool, width: usize) -> (u64, String, bool) {
        FORCE_NO_OCCURS_PRUNE.with(|f| f.set(whole_walk));
        let mut uf = UnionFind::new();
        let x = uf.fresh_flex();
        let mut fields: BTreeMap<Name, TyVarId> = (1..width)
            .map(|i| {
                let int = uf.fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])));
                (Name::new(&format!("f{i}")), int)
            })
            .collect();
        fields.insert(Name::new("f0"), x);
        let rec = uf.fresh(Content::Structure(FlatTy::Record(fields, None)));
        HI_CHILD_READS.with(|c| c.set(0));
        for i in 0..width {
            let v = uf.fresh_flex();
            if i % 2 == 0 {
                uf.unify(v, rec).unwrap();
            } else {
                uf.unify(rec, v).unwrap();
            }
            let accessor = uf.fresh_accessor(Name::new(&format!("f{i}")));
            let out = uf.fresh_flex();
            let applied = uf.fresh(Content::Structure(FlatTy::Fun(rec, out)));
            uf.unify(accessor, applied).unwrap();
        }
        let reads = HI_CHILD_READS.with(|c| c.get());
        let shown = uf.describe(rec);
        let cycle = uf.unify(x, rec).is_err();
        FORCE_NO_OCCURS_PRUNE.with(|f| f.set(false));
        (reads, shown, cycle)
    }

    /// #350 C11: binding a variable to a settled record, or unifying an
    /// accessor with it, reads the bounds of at most the accessor's value
    /// and row, never each field. Before, each of the `width` binds read
    /// every field twice (`content_hi`, `settle_hi`): 2 * width^2 reads,
    /// 8 000 000 at width 2000, and the 12 000-field codec of `sky-lsp`'s
    /// `deep_expression` took 10 s. The answers equal the whole walk's.
    #[test]
    fn binding_a_wide_record_reads_no_field_per_bind() {
        let width = 2000;
        let (reads, a, cycle_a) = wide_record_binds(false, width);
        let (_, b, cycle_b) = wide_record_binds(true, width);
        assert_eq!(a, b);
        assert!(cycle_a && cycle_b, "binding x to its own record is refused");
        assert!(
            reads <= 16 * width as u64,
            "bound reads: {reads} for {width} binds of a {width}-field record"
        );
    }

    #[test]
    fn a_cycle_through_an_older_class_is_still_refused() {
        // x is older than the structure that holds it: the bound of the
        // structure is x's level, so the walk enters it and finds x.
        let mut uf = UnionFind::new();
        let x = uf.fresh_flex();
        let list = uf.fresh(Content::Structure(FlatTy::App(Name::new("List"), vec![x])));
        let pair = uf.fresh(Content::Structure(FlatTy::Tuple(vec![list, list])));
        assert!(uf.unify(x, pair).is_err());
        // A fresh variable joined with an older one takes the older level,
        // so a structure holding the older one is entered too.
        let mut uf = UnionFind::new();
        let old = uf.fresh_flex();
        let holder = uf.fresh(Content::Structure(FlatTy::App(
            Name::new("List"),
            vec![old],
        )));
        let fresh = uf.fresh_flex();
        uf.unify(fresh, old).unwrap();
        assert!(uf.unify(fresh, holder).is_err());
        // A fresh variable bound into an older structure lowers its level,
        // so a later bind of that variable sees the older structure.
        let mut uf = UnionFind::new();
        let y = uf.fresh_flex();
        let holder = uf.fresh(Content::Structure(FlatTy::App(Name::new("Maybe"), vec![y])));
        let z = uf.fresh_flex();
        let zl = uf.fresh(Content::Structure(FlatTy::App(Name::new("List"), vec![z])));
        uf.unify(y, zl).unwrap();
        assert!(uf.unify(z, holder).is_err());
    }
}
