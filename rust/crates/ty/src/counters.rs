//! Work counters for the type layer's size-sensitive loops.
//!
//! Each counter counts the nodes one loop visits: a read-back frame, an occurs
//! check step, a record field copied or unified, an owned type node rebuilt
//! from a scheme store or a [`crate::tytable::TyTable`], a ground descriptor
//! node allocated, a `Dict`-key walk step, a node interned,
//! and a node mapped to a Go type by the lowerer. They exist so a test can pin
//! how the work GROWS with the size of a program: a loop that is linear in the
//! program doubles when the program doubles, a quadratic one quadruples
//! (`rust/crates/skydb/tests/typed_table_growth.rs`).
//!
//! The counters never change what the compiler computes. They are process-wide
//! relaxed atomics, so a reader on another thread sees a consistent total once
//! the work has finished. `sky build` with `SKY_TIMINGS=1` prints them as a
//! note under the phase table.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use base::DefId;
use rustc_hash::FxHashMap;

/// One monotonic work counter.
pub struct Counter(AtomicU64);

impl Counter {
    const fn new() -> Self {
        Counter(AtomicU64::new(0))
    }

    /// Add `n` units of work.
    #[inline]
    pub fn add(&self, n: u64) {
        self.0.fetch_add(n, Ordering::Relaxed);
    }

    /// Add one unit of work.
    #[inline]
    pub fn bump(&self) {
        self.add(1);
    }

    fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// `Infer::read_back_*` frames (one per union-find node read back).
pub static READBACK_NODES: Counter = Counter::new();
/// `UnionFind::occurs` steps, and the classes whose occurs bound
/// `UnionFind::lower_hi` lowers (#350 C3b).
pub static OCCURS_NODES: Counter = Counter::new();
/// The steps of the occurs checks that each walked more than
/// [`OCCURS_WIDE_WALK`] nodes (#350 C3b): the walks whose size grows with the
/// program. A frozen ground node is one step, and a class whose occurs bound
/// is below the target's is not entered, so the curried constructor of the
/// generated Sky.Spa whole-model wire codec (`SpaCodec_.object (\w0 … wN ->
/// { … }) |> SpaCodec_.field …`, each step binding a fresh variable to the
/// rest of an N-arrow chain) is one step per bind. Included in
/// [`OCCURS_NODES`].
pub static OCCURS_WIDE_NODES: Counter = Counter::new();
/// The walk size past which an occurs check counts as wide
/// ([`OCCURS_WIDE_NODES`]).
pub const OCCURS_WIDE_WALK: u64 = 64;
/// Record fields copied into an owned field map by the unifier: a `content`
/// clone of a record, the fields `normalize_record` folds in from a row, and
/// a frozen record thawed into a map of its field ids (#350 C3: the copies,
/// split from the compares).
pub static RECORD_CLONES: Counter = Counter::new();
/// Record fields compared or linked by the unifier: the field pairs of
/// `unify_records`, the fields of a record access linked into a closed
/// record, a field an open-row access merges.
pub static RECORD_COMPARES: Counter = Counter::new();
/// Owned `Ty` nodes rebuilt from a declaration scheme store
/// (`DeclStore::get`, a `SigView::to_ty`): the scheme side of the owned
/// rebuilds (#350, cause 3).
pub static SCHEME_REBUILD_NODES: Counter = Counter::new();
/// Owned `Ty` nodes rebuilt from a body type table (`TyTable::get` of a
/// [`crate::BodyTypes`] or any other `TyRef` table).
pub static BODY_REBUILD_NODES: Counter = Counter::new();
/// Nodes of the owned types rebuilt from a body table (or derived from
/// one: a numeric shape applied, a row-polymorphic lambda erased) that
/// the lowerer keeps for the whole lowering in its per-def caches (#350 C4).
/// The rest of `body_rebuild` is transient: rebuilt for one use and dropped.
pub static BODY_REBUILD_RETAINED: Counter = Counter::new();
/// `dictkey::walk` steps (the `[E2008]` scan).
pub static DICTKEY_NODES: Counter = Counter::new();
/// Nodes offered to a type table: a body or check table (`TyTableBuilder`)
/// or a world's declaration store (`DeclStore`).
pub static INTERN_NODES: Counter = Counter::new();
/// Nodes offered to the lowerer's Go-type memo keys (`lower::goty`'s
/// `GotyCache`, a `TyTableBuilder` counted here, not in [`INTERN_NODES`]):
/// the lowerer's work, not the type layer's (#350 C3 splits it out).
pub static GOTY_KEY_NODES: Counter = Counter::new();
/// Sky type nodes mapped to a Go type by the lowerer (`goty`).
pub static GOTY_NODES: Counter = Counter::new();
/// Union-find slots stored (`Slots::push`): every type variable a unifier
/// allocates storage for, in every inference run. A ground type copied into
/// the union-find stores one slot per node, so this counts the cost of #350
/// cause 1 (`rust/crates/sky/tests/spa_split_front_end_memory.rs`).
pub static UF_STORED_SLOTS: Counter = Counter::new();
/// Whole union-find snapshots taken (`UnionFind::clone`): the checker clones
/// the store before a trial it may roll back.
pub static UF_CLONES: Counter = Counter::new();
/// Union-find slots deep-copied: by a snapshot, or by the first write to a
/// slot that a snapshot still shares. A snapshot that copied every slot made
/// this the size of the store times the number of snapshots (#350).
pub static UF_COPIED_SLOTS: Counter = Counter::new();
/// Logical ids of frozen ground instances: the expanded nodes of each
/// ground instance a union-find takes (#350, cause 1). A LOGICAL count, not
/// storage: since 1d an instance stores its root only (its interior ids are
/// a frozen range of virtual ids), so this grows with the uses of ground
/// types times their size while the slots stored (`uf_slots`,
/// `uf_peak_slots`) do not.
pub static UF_FROZEN_SLOTS: Counter = Counter::new();
/// Payload units (1 + the number of children) of the ground descriptor
/// nodes allocated, cumulative (#350 C2). A descriptor is a DAG hash-consed
/// per check and per lowering, so a sub-tree shared by many signatures (a
/// `Model` inside N distinct `ModelN -> { outK : String }`) is allocated
/// once, not once per signature.
pub static GROUND_SHAPE_NODES: Counter = Counter::new();
/// Virtual IDs of a frozen range given their own slot by a write (#350 1d):
/// what a ground instance stores beyond its one root slot.
pub static UF_THAWED_SLOTS: Counter = Counter::new();
/// Two frozen nodes holding equal ground sub-trees, unified by linking their
/// roots instead of node by node (#350 1c).
pub static UF_GROUND_LINKS: Counter = Counter::new();
/// Union-finds that left clean mode (#350 C3b): a write that could change
/// the type of a class holding a frozen interior ID (a failed unify, an
/// `Error` absorbed, a `number` variable taking an `Int`, a nominal name
/// spelt two ways), after which no frozen node is read as a whole type.
pub static UF_GROUND_STALE: Counter = Counter::new();
/// Classes given their frozen payload back after a structure unified with a
/// frozen node (#350 C3b), so the next use of the class reads it whole.
pub static UF_GROUND_REFROZEN: Counter = Counter::new();

/// Payload units (1 + the number of children, per node: a record of n fields
/// is n + 1) of the hash-consed scheme store held by the declaration core of
/// each world built ([`crate::sig::WorldDecls::payload_units`], added once at
/// the end of every `World::extend_decls`; a sub-tree two schemes share counts
/// once). It grew about N² on the large Sky.Spa app while every scheme was an
/// owned tree; the store makes it linear (#350, cause 3).
pub static DECL_NODES: Counter = Counter::new();
/// Payload units of the hash-consed table of each def body table built
/// ([`crate::BodyTypes`]).
pub static BODY_TABLE_NODES: Counter = Counter::new();
/// Payload units of the owned types the lowerer builds from a world
/// signature: each declared signature it reads is rebuilt from the world's
/// scheme store (with its numeric shape applied, if any).
pub static SIG_MATERIALISED_NODES: Counter = Counter::new();
/// Executions of the lowering-path body inference of one def
/// (`compute_body_types`, the body of the salsa `infer` query).
pub static INFER_RUNS: Counter = Counter::new();
/// The most union-find slots one store has held: the peak per-def
/// union-find size. A gauge, cleared by [`reset_peaks`].
pub static UF_PEAK_SLOTS: Peak = Peak::new();
/// The most steps one checker run (one `Infer`) has taken: read-back frames,
/// unify calls, instantiation nodes and union-find variables
/// (`Infer::over_budget`). The default `[E2017]` budget is ten times the
/// largest value measured over the corpus and the Layer-2 apps. A gauge,
/// cleared by [`reset_peaks`].
pub static INFER_PEAK_STEPS: Peak = Peak::new();

/// A process-wide maximum, cleared by [`reset_peaks`].
pub struct Peak(AtomicU64);

impl Peak {
    const fn new() -> Self {
        Peak(AtomicU64::new(0))
    }

    /// Record a value; the peak keeps the largest.
    #[inline]
    pub fn note(&self, v: u64) {
        self.0.fetch_max(v, Ordering::Relaxed);
    }

    fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    fn clear(&self) {
        self.0.store(0, Ordering::Relaxed);
    }
}

/// Executions of the body inference per def, kept only while a test asks for
/// it ([`track_infer_per_def`]): a long-lived process (the LSP) keeps no map.
/// Keyed by `DefId`, which names a def within ONE database: a test resets it
/// ([`reset_peaks`]) before it measures another database.
static INFER_TALLY: Mutex<Option<FxHashMap<DefId, u32>>> = Mutex::new(None);

/// Start (or stop) counting body inference executions per def.
pub fn track_infer_per_def(on: bool) {
    let mut t = INFER_TALLY.lock().unwrap_or_else(|e| e.into_inner());
    *t = on.then(FxHashMap::default);
}

/// Note one body inference of `def` ([`INFER_RUNS`] and, when tracked, the
/// per-def tally).
pub fn note_infer(def: DefId) {
    INFER_RUNS.bump();
    let mut t = INFER_TALLY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(map) = t.as_mut() {
        *map.entry(def).or_insert(0) += 1;
    }
}

fn infer_max_per_def() -> u64 {
    let t = INFER_TALLY.lock().unwrap_or_else(|e| e.into_inner());
    t.as_ref()
        .and_then(|m| m.values().max().copied())
        .unwrap_or(0) as u64
}

/// Clear the gauges ([`UF_PEAK_SLOTS`] and the per-def inference tally),
/// so the next [`snapshot`] reports the peaks of the work since.
pub fn reset_peaks() {
    UF_PEAK_SLOTS.clear();
    INFER_PEAK_STEPS.clear();
    let mut t = INFER_TALLY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(map) = t.as_mut() {
        map.clear();
    }
}

/// Note an owned type the lowerer keeps for the whole lowering
/// ([`BODY_REBUILD_RETAINED`], in nodes).
pub fn note_retained(t: &crate::Ty) {
    fn nodes(t: &crate::Ty) -> u64 {
        base::ensure_stack(|| {
            use crate::Ty;
            1 + match t {
                Ty::Var(_) | Ty::Unit | Ty::Error => 0,
                Ty::Fun(a, b) => nodes(a) + nodes(b),
                Ty::App(_, xs) | Ty::Tuple(xs) => xs.iter().map(nodes).sum(),
                Ty::Record(fs, _) => fs.iter().map(|(_, x)| nodes(x)).sum(),
            }
        })
    }
    BODY_REBUILD_RETAINED.add(nodes(t));
}

/// Payload units of a type tree: 1 + the number of children, summed over its
/// nodes (the census unit of #350, defined in v0.32.5 P0).
pub fn payload_units(t: &crate::Ty) -> u64 {
    base::ensure_stack(|| {
        use crate::Ty;
        match t {
            Ty::Var(_) | Ty::Unit | Ty::Error => 1,
            Ty::Fun(a, b) => 3 + payload_units(a) + payload_units(b),
            Ty::App(_, xs) | Ty::Tuple(xs) => {
                1 + xs.len() as u64 + xs.iter().map(payload_units).sum::<u64>()
            }
            Ty::Record(fs, _) => {
                1 + fs.len() as u64 + fs.iter().map(|(_, x)| payload_units(x)).sum::<u64>()
            }
        }
    })
}

/// A point-in-time copy of every counter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub readback_nodes: u64,
    pub occurs_nodes: u64,
    pub occurs_wide_nodes: u64,
    pub record_clones: u64,
    pub record_compares: u64,
    pub scheme_rebuild_nodes: u64,
    pub body_rebuild_nodes: u64,
    pub body_rebuild_retained: u64,
    pub dictkey_nodes: u64,
    pub intern_nodes: u64,
    pub goty_key_nodes: u64,
    pub goty_nodes: u64,
    pub uf_stored_slots: u64,
    pub uf_clones: u64,
    pub uf_copied_slots: u64,
    pub uf_frozen_slots: u64,
    pub uf_thawed_slots: u64,
    pub uf_ground_links: u64,
    pub uf_ground_stale: u64,
    pub uf_ground_refrozen: u64,
    pub ground_shape_nodes: u64,
    pub decl_nodes: u64,
    pub body_table_nodes: u64,
    pub sig_materialised_nodes: u64,
    pub infer_runs: u64,
    /// A gauge: the peak since the last [`reset_peaks`].
    pub uf_peak_slots: u64,
    /// A gauge: the most executions of one def's body inference since the
    /// last [`reset_peaks`] (0 unless [`track_infer_per_def`] is on).
    pub infer_max_per_def: u64,
    pub infer_peak_steps: u64,
}

impl Snapshot {
    /// The counters as `(name, value)` pairs, in a fixed order.
    pub fn fields(&self) -> [(&'static str, u64); 30] {
        [
            ("readback", self.readback_nodes),
            ("occurs", self.occurs_nodes),
            ("occurs_wide", self.occurs_wide_nodes),
            // Derived: the occurs steps of the walks of at most
            // `OCCURS_WIDE_WALK` nodes.
            ("occurs_narrow", self.occurs_nodes - self.occurs_wide_nodes),
            ("record_clones", self.record_clones),
            ("record_compares", self.record_compares),
            ("scheme_rebuild", self.scheme_rebuild_nodes),
            ("body_rebuild", self.body_rebuild_nodes),
            // The owned types the lowerer keeps across defs (#350 C4), and
            // the rest (derived: rebuilt for one use and dropped), in nodes.
            ("body_rebuild_retained", self.body_rebuild_retained),
            (
                "body_rebuild_transient",
                self.body_rebuild_nodes
                    .saturating_sub(self.body_rebuild_retained),
            ),
            ("dictkey", self.dictkey_nodes),
            ("intern", self.intern_nodes),
            ("goty_keys", self.goty_key_nodes),
            ("goty", self.goty_nodes),
            ("uf_slots", self.uf_stored_slots),
            ("uf_clones", self.uf_clones),
            ("uf_copied", self.uf_copied_slots),
            ("uf_frozen", self.uf_frozen_slots),
            ("uf_thawed", self.uf_thawed_slots),
            ("uf_ground_links", self.uf_ground_links),
            ("uf_ground_stale", self.uf_ground_stale),
            ("uf_ground_refrozen", self.uf_ground_refrozen),
            ("ground_shape_nodes", self.ground_shape_nodes),
            ("decl_nodes", self.decl_nodes),
            ("body_table_nodes", self.body_table_nodes),
            ("sig_materialised_nodes", self.sig_materialised_nodes),
            ("infer_runs", self.infer_runs),
            ("uf_peak_slots", self.uf_peak_slots),
            ("infer_max_per_def", self.infer_max_per_def),
            ("infer_peak_steps", self.infer_peak_steps),
        ]
    }

    /// `self - earlier`, counter by counter. A gauge (`uf_peak_slots`,
    /// `infer_max_per_def`) keeps `self`'s value: clear it with
    /// [`reset_peaks`] where the measured work starts.
    pub fn since(&self, earlier: &Snapshot) -> Snapshot {
        Snapshot {
            readback_nodes: self.readback_nodes - earlier.readback_nodes,
            occurs_nodes: self.occurs_nodes - earlier.occurs_nodes,
            occurs_wide_nodes: self.occurs_wide_nodes - earlier.occurs_wide_nodes,
            record_clones: self.record_clones - earlier.record_clones,
            record_compares: self.record_compares - earlier.record_compares,
            scheme_rebuild_nodes: self.scheme_rebuild_nodes - earlier.scheme_rebuild_nodes,
            body_rebuild_nodes: self.body_rebuild_nodes - earlier.body_rebuild_nodes,
            body_rebuild_retained: self.body_rebuild_retained - earlier.body_rebuild_retained,
            dictkey_nodes: self.dictkey_nodes - earlier.dictkey_nodes,
            intern_nodes: self.intern_nodes - earlier.intern_nodes,
            goty_key_nodes: self.goty_key_nodes - earlier.goty_key_nodes,
            goty_nodes: self.goty_nodes - earlier.goty_nodes,
            uf_stored_slots: self.uf_stored_slots - earlier.uf_stored_slots,
            uf_clones: self.uf_clones - earlier.uf_clones,
            uf_copied_slots: self.uf_copied_slots - earlier.uf_copied_slots,
            uf_frozen_slots: self.uf_frozen_slots - earlier.uf_frozen_slots,
            uf_thawed_slots: self.uf_thawed_slots - earlier.uf_thawed_slots,
            uf_ground_links: self.uf_ground_links - earlier.uf_ground_links,
            uf_ground_stale: self.uf_ground_stale - earlier.uf_ground_stale,
            uf_ground_refrozen: self.uf_ground_refrozen - earlier.uf_ground_refrozen,
            ground_shape_nodes: self.ground_shape_nodes - earlier.ground_shape_nodes,
            decl_nodes: self.decl_nodes - earlier.decl_nodes,
            body_table_nodes: self.body_table_nodes - earlier.body_table_nodes,
            sig_materialised_nodes: self.sig_materialised_nodes - earlier.sig_materialised_nodes,
            infer_runs: self.infer_runs - earlier.infer_runs,
            uf_peak_slots: self.uf_peak_slots,
            infer_max_per_def: self.infer_max_per_def,
            infer_peak_steps: self.infer_peak_steps,
        }
    }
}

impl std::fmt::Display for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let parts: Vec<String> = self
            .fields()
            .iter()
            .map(|(n, v)| format!("{n}={v}"))
            .collect();
        f.write_str(&parts.join(" "))
    }
}

/// Read every counter.
pub fn snapshot() -> Snapshot {
    Snapshot {
        readback_nodes: READBACK_NODES.get(),
        occurs_nodes: OCCURS_NODES.get(),
        occurs_wide_nodes: OCCURS_WIDE_NODES.get(),
        record_clones: RECORD_CLONES.get(),
        record_compares: RECORD_COMPARES.get(),
        scheme_rebuild_nodes: SCHEME_REBUILD_NODES.get(),
        body_rebuild_nodes: BODY_REBUILD_NODES.get(),
        body_rebuild_retained: BODY_REBUILD_RETAINED.get(),
        dictkey_nodes: DICTKEY_NODES.get(),
        intern_nodes: INTERN_NODES.get(),
        goty_key_nodes: GOTY_KEY_NODES.get(),
        goty_nodes: GOTY_NODES.get(),
        uf_stored_slots: UF_STORED_SLOTS.get(),
        uf_clones: UF_CLONES.get(),
        uf_copied_slots: UF_COPIED_SLOTS.get(),
        uf_frozen_slots: UF_FROZEN_SLOTS.get(),
        uf_thawed_slots: UF_THAWED_SLOTS.get(),
        uf_ground_links: UF_GROUND_LINKS.get(),
        uf_ground_stale: UF_GROUND_STALE.get(),
        uf_ground_refrozen: UF_GROUND_REFROZEN.get(),
        ground_shape_nodes: GROUND_SHAPE_NODES.get(),
        decl_nodes: DECL_NODES.get(),
        body_table_nodes: BODY_TABLE_NODES.get(),
        sig_materialised_nodes: SIG_MATERIALISED_NODES.get(),
        infer_runs: INFER_RUNS.get(),
        uf_peak_slots: UF_PEAK_SLOTS.get(),
        infer_max_per_def: infer_max_per_def(),
        infer_peak_steps: INFER_PEAK_STEPS.get(),
    }
}
